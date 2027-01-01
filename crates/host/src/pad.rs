//! The client's gamepads, plugged in here as Xbox 360 controllers through
//! the ViGEm bus driver, driven directly with its IOCTLs.
//!
//! Its own thread: plugging one in takes Windows up to a second, which
//! input can't wait for. Each gamepad has another that waits for games to
//! make it rumble.

use crate::device::Device;
use crate::timer::Event;
use crate::Result;
use neutrino_proto::input::{PadState, PADS};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use windows::core::GUID;

const BUS_GUID: GUID = GUID::from_u128(0x96e42b22_f5e9_42f8_b043_ed0f932f014f);
const IOCTL_PLUG_IN: u32 = code(0x801);
const IOCTL_UNPLUG: u32 = code(0x802);
const IOCTL_CHECK_VERSION: u32 = code(0x803);
const IOCTL_WAIT_READY: u32 = code(0x804);
const IOCTL_REPORT: u32 = code(0xA02);
/// Answered when a game next sets the motors. Needs read access as well.
const IOCTL_RUMBLE: u32 = code(0xA01) | 1 << 14;

const BUS_VERSION: u32 = 1;
const XBOX_360_WIRED: u32 = 0;
const VENDOR: u16 = 0x045E;
const PRODUCT: u16 = 0x028E;

const REPORT_TRIES: u32 = 300;
const REPORT_RETRY: Duration = Duration::from_millis(10);

/// CTL_CODE(FILE_DEVICE_BUSENUM, function, METHOD_BUFFERED, FILE_WRITE_DATA)
const fn code(function: u32) -> u32 {
    0x2A << 16 | 2 << 14 | function << 2
}

/// Gamepad `index`: its state, or None once it's gone.
type Update = (u8, Option<PadState>);

/// Hears gamepad `index`'s strong and weak motor whenever a game changes them.
type OnRumble = Arc<dyn Fn(u8, u8, u8) + Send + Sync>;

/// The session's gamepads; dropping it unplugs them.
pub struct Pads {
    tx: Option<Sender<Update>>,
    thread: Option<JoinHandle<()>>,
}

impl Pads {
    /// `trouble` hears, once, why gamepads don't work.
    pub fn start(
        rumble: impl Fn(u8, u8, u8) + Send + Sync + 'static,
        trouble: impl FnMut(String) + Send + 'static,
    ) -> Result<Self> {
        let rumble: OnRumble = Arc::new(rumble);
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("pads".into())
            .spawn(move || {
                let _ = crate::priority::raise_thread();
                run(&rx, &rumble, trouble)
            })
            .map_err(|e| crate::Error(format!("spawning the gamepad thread: {e}")))?;
        Ok(Self {
            tx: Some(tx),
            thread: Some(thread),
        })
    }

    pub fn set(&self, index: u8, state: Option<PadState>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send((index, state));
        }
    }
}

impl Drop for Pads {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(rx: &Receiver<Update>, rumble: &OnRumble, mut trouble: impl FnMut(String)) {
    // Opened by the first gamepad. Closing it unplugs what's left on it.
    let mut bus = None;
    let mut failed = false;
    for (index, state) in rx {
        if bus.is_none() && !failed && state.is_some() {
            match Bus::open(Arc::clone(rumble)) {
                Ok(b) => bus = Some(b),
                Err(e) => {
                    failed = true;
                    trouble(format!("Gamepads don't work on this PC: {e}."));
                }
            }
        }
        let Some(b) = &mut bus else { continue };
        if let Err(e) = b.set(index as usize, state) {
            bus = None;
            failed = true;
            trouble(format!("The gamepad stopped working on this PC: {e}."));
        }
    }
}

/// Passes on what games do with one gamepad's motors until dropped.
struct Rumble {
    stop: Arc<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Rumble {
    fn start(dev: Arc<Device>, serial: u32, index: u8, on_rumble: OnRumble) -> Result<Self> {
        let stop = Arc::new(Event::new()?);
        let stopped = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("rumble".into())
            .spawn(move || {
                let mut last = (0, 0);
                loop {
                    // Size, serial number, the two motors, the player light.
                    let mut b = [0u8; 12];
                    b[0] = 12;
                    b[4..8].copy_from_slice(&serial.to_le_bytes());
                    match dev.ioctl_until(IOCTL_RUMBLE, &mut b, &stopped) {
                        Ok(true) if (b[8], b[9]) != last => {
                            last = (b[8], b[9]);
                            on_rumble(index, b[8], b[9]);
                        }
                        Ok(true) => {}
                        Ok(false) => return,
                        Err(e) => return crate::engine::log(format!("gamepad {index}: rumble stopped: {e}")),
                    }
                }
            })
            .map_err(|e| crate::Error(format!("spawning the rumble thread: {e}")))?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Rumble {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Bus {
    dev: Arc<Device>,
    on_rumble: OnRumble,
    /// Each gamepad's serial number on the bus while plugged in.
    plugged: [Option<(u32, Rumble)>; PADS],
}

impl Bus {
    fn open(on_rumble: OnRumble) -> Result<Self> {
        let dev = Arc::new(Device::open("ViGEmBus", &BUS_GUID)?);
        request(&dev, IOCTL_CHECK_VERSION, &BUS_VERSION.to_le_bytes())?;
        Ok(Self {
            dev,
            on_rumble,
            plugged: Default::default(),
        })
    }

    fn set(&mut self, i: usize, state: Option<PadState>) -> Result<()> {
        let Some(p) = state else {
            return match self.plugged[i].take() {
                Some((serial, _)) => request(&self.dev, IOCTL_UNPLUG, &serial.to_le_bytes()),
                None => Ok(()),
            };
        };
        let serial = match &self.plugged[i] {
            Some((s, _)) => *s,
            None => self.plug_in(i)?,
        };
        let mut b = Vec::with_capacity(16);
        b.extend(serial.to_le_bytes());
        b.extend(p.buttons.to_le_bytes());
        b.extend([p.left_trigger, p.right_trigger]);
        for v in [p.left_x, p.left_y, p.right_x, p.right_y] {
            b.extend(v.to_le_bytes());
        }
        // Refused until Windows starts reading the gamepad, a moment after
        // it's plugged in.
        let mut tries = 0;
        loop {
            match request(&self.dev, IOCTL_REPORT, &b) {
                Err(_) if tries < REPORT_TRIES => tries += 1,
                r => return r,
            }
            std::thread::sleep(REPORT_RETRY);
        }
    }

    /// Takes the first serial number no one else (Steam, another program)
    /// uses.
    fn plug_in(&mut self, i: usize) -> Result<u32> {
        let mut last = Ok(());
        for serial in 1..=64u32 {
            let mut b = Vec::with_capacity(12);
            b.extend(serial.to_le_bytes());
            b.extend(XBOX_360_WIRED.to_le_bytes());
            b.extend(VENDOR.to_le_bytes());
            b.extend(PRODUCT.to_le_bytes());
            last = request(&self.dev, IOCTL_PLUG_IN, &b);
            if last.is_ok() {
                request(&self.dev, IOCTL_WAIT_READY, &serial.to_le_bytes())?;
                let rumble = Rumble::start(Arc::clone(&self.dev), serial, i as u8, Arc::clone(&self.on_rumble))?;
                self.plugged[i] = Some((serial, rumble));
                return Ok(serial);
            }
        }
        last.map(|_| 0)
    }
}

/// Every request starts with its own size.
fn request(dev: &Device, code: u32, body: &[u8]) -> Result<()> {
    let mut b = Vec::with_capacity(4 + body.len());
    b.extend((4 + body.len() as u32).to_le_bytes());
    b.extend(body);
    dev.ioctl(code, &b, &mut [])
}
