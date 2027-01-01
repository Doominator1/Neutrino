//! The client's microphone, as a microphone on this PC: the "Steam
//! Streaming Microphone" (a driver Steam installs), which records what's
//! played into its other end.
//!
//! While the client offers its microphone, that one is the PC's default, so
//! apps pick it up by themselves (the client only records while one does); the user's own default is back after. What
//! it was is also kept in a file, so a crash can't lose it.
//!
//! The driver only stays in tune played exclusively, in the very format its
//! recording end runs at, and only in blocks of `BLOCK_MS`. The client's
//! clock and the driver's differ slightly: playing a touch faster or slower
//! keeps the samples waiting here at their target, which starts low and
//! rises each time the network's jitter runs them dry, or is what the client
//! set.

use crate::audio::{describe, Sample};
use crate::error::Context;
use crate::{config, engine, Error, Result};
use neutrino_proto::audio::RATE;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{IUnknown, Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_DeviceInterface_FriendlyName;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eMultimedia, eRender, AudioSessionStateActive, EDataFlow, ERole,
    IAudioClient, IAudioRenderClient, IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, PKEY_AudioEngine_DeviceFormat,
    AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, DEVICE_STATE_ACTIVE, WAVEFORMATEX,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

const DRIVER: &str = "Steam Streaming Microphone";
const BLOCK_MS: usize = 30;
const MS: usize = RATE as usize / 1000;
const BLOCK: usize = BLOCK_MS * MS;
/// Samples waiting beyond the block about to be taken: at first, more each
/// time they run dry (much more: an app hears every time), and at most.
const SPARE: usize = 20 * MS;
const SPARE_STEP: usize = 45 * MS;
const SPARE_MAX: usize = 150 * MS;
/// This far over the target (a burst after a stall), the oldest go.
const EXCESS: usize = 80 * MS;
/// The most the speed is changed by to hold the target: well under what can
/// be heard.
const TRIM: f64 = 0.003;

/// The driver sometimes settles into taking blocks a few percent too slowly,
/// and what records from it then crackles until it's started again: how many
/// blocks its pace is taken over, and how much longer they may take.
const PACE_BLOCKS: u32 = 100;
const PACE_SLOW: f64 = 1.02;

/// How often to look whether an app is recording, and how long after none
/// is the client stops.
const LOOK: Duration = Duration::from_millis(100);
const HOLD: Duration = Duration::from_secs(1);

const ROLES: [ERole; 3] = [eConsole, eMultimedia, eCommunications];

#[derive(Default)]
struct State {
    on: bool,
    quit: bool,
    /// What the client wants waiting, 0 for as little as works.
    buffer_ms: u16,
    samples: VecDeque<i16>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn on(&self) -> bool {
        let s = self.lock();
        s.on && !s.quit
    }
}

/// The session's microphone; dropping it turns it off.
pub struct Mic {
    sh: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Mic {
    /// `wanted` hears when apps start and stop recording, `trouble` why the
    /// microphone doesn't work.
    pub fn start(
        mut wanted: impl FnMut(bool) + Send + 'static,
        mut trouble: impl FnMut(String) + Send + 'static,
    ) -> Result<Self> {
        let sh = Arc::new(Shared::default());
        let s = Arc::clone(&sh);
        let thread = std::thread::Builder::new()
            .name("mic".into())
            .spawn(move || {
                let _ = crate::priority::raise_thread();
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                loop {
                    {
                        let mut g = s.lock();
                        while !g.on && !g.quit {
                            g = s.changed.wait(g).unwrap_or_else(|e| e.into_inner());
                        }
                        if g.quit {
                            return;
                        }
                    }
                    if let Err(e) = play(&s, &mut wanted) {
                        trouble(format!("The microphone doesn't work on this PC: {e}."));
                        s.lock().on = false;
                    }
                }
            })
            .map_err(|e| Error(format!("spawning the microphone thread: {e}")))?;
        Ok(Self {
            sh,
            thread: Some(thread),
        })
    }

    pub fn set(&self, on: bool) {
        self.sh.lock().on = on;
        self.sh.changed.notify_one();
    }

    /// How long to hold the client's sound; 0 finds out what's needed.
    pub fn buffer(&self, ms: u16) {
        self.sh.lock().buffer_ms = ms;
    }

    /// Samples from the client, 16-bit little-endian.
    pub fn push(&self, bytes: &[u8]) {
        let mut s = self.sh.lock();
        if s.on {
            s.samples
                .extend(bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
        }
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        self.sh.lock().quit = true;
        self.sh.changed.notify_one();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Tells `wanted` whether any app records from the microphone, until `done`.
fn watch(done: &AtomicBool, in_use: &AtomicBool, wanted: &mut impl FnMut(bool)) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mic = find(&devices()?, eCapture)?.ok_or_else(|| Error("the microphone is gone".into()))?;
    let sessions: IAudioSessionManager2 = unsafe { mic.Activate(CLSCTX_ALL, None) }.ctx("microphone sessions")?;
    let recording = || -> windows::core::Result<bool> {
        unsafe {
            let all = sessions.GetSessionEnumerator()?;
            for i in 0..all.GetCount()? {
                if all.GetSession(i)?.GetState()? == AudioSessionStateActive {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    };
    let mut last: Option<Instant> = None;
    let mut told = false;
    let r = loop {
        if done.load(Ordering::Relaxed) {
            break Ok(());
        }
        match recording() {
            Ok(true) => last = Some(Instant::now()),
            Ok(false) => {}
            Err(e) => break Err(e).ctx("microphone sessions"),
        }
        let now = last.is_some_and(|t| t.elapsed() < HOLD);
        if now != told {
            told = now;
            engine::log(if now { "microphone: in use" } else { "microphone: not in use" });
            in_use.store(now, Ordering::Relaxed);
            wanted(now);
        }
        std::thread::sleep(LOOK);
    };
    if told {
        in_use.store(false, Ordering::Relaxed);
        wanted(false);
    }
    r
}

/// Plays what the client sends into the driver until turned off.
fn play(sh: &Shared, wanted: &mut (impl FnMut(bool) + Send)) -> Result<()> {
    let devices = devices()?;
    let not_there = || {
        Error(format!(
            "it needs the \"{DRIVER}\" driver, which Steam installs with Remote Play"
        ))
    };
    let input = find(&devices, eRender)?.ok_or_else(not_there)?;
    let output = find(&devices, eCapture)?.ok_or_else(not_there)?;
    let store = unsafe { output.OpenPropertyStore(STGM_READ) }.ctx("microphone properties")?;
    let format = unsafe { store.GetValue(&PKEY_AudioEngine_DeviceFormat) }.ctx("microphone format")?;
    // The property is a WAVEFORMATEX in a blob, valid as long as `format`.
    let format = unsafe {
        let v = &format.Anonymous.Anonymous.Anonymous.blob;
        if v.pBlobData.is_null() || (v.cbSize as usize) < size_of::<WAVEFORMATEX>() {
            return Err(Error("the microphone has no format".into()));
        }
        v.pBlobData as *const WAVEFORMATEX
    };
    let (rate, channels, sample) = unsafe { describe(format) }?;

    let client: IAudioClient = unsafe { input.Activate(CLSCTX_ALL, None) }.ctx("IAudioClient")?;
    let block = BLOCK_MS as i64 * 10_000; // in 100ns units
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_EXCLUSIVE,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            block,
            block,
            format,
            None,
        )
    }
    .ctx("opening the microphone")?;
    let event = unsafe { CreateEventW(None, false, false, None) }.ctx("microphone event")?;
    let r = (|| -> Result<()> {
        unsafe { client.SetEventHandle(event) }.ctx("microphone event")?;
        let render: IAudioRenderClient = unsafe { client.GetService() }.ctx("IAudioRenderClient")?;
        let frames = unsafe { client.GetBufferSize() }.ctx("microphone buffer")?;
        let mut feed = Feed::new(rate);
        let mut out = vec![0i16; frames as usize];
        let put = |out: &[i16]| -> Result<()> {
            unsafe {
                let p = render.GetBuffer(frames).ctx("microphone buffer")?;
                write(p, out, channels, sample);
                render.ReleaseBuffer(frames, 0).ctx("microphone buffer")
            }
        };
        put(&out)?;
        sh.lock().samples.clear();
        unsafe { client.Start() }.ctx("starting the microphone")?;
        let _default = AsDefault::take(&devices, &output)?;
        engine::log(format!("microphone: on ({rate} Hz)"));
        let (done, in_use) = (AtomicBool::new(false), AtomicBool::new(false));
        let block = Duration::from_secs_f64(f64::from(frames) / f64::from(rate));
        let (mut since, mut blocks) = (Instant::now(), 0);
        std::thread::scope(|s| {
            let watcher = s.spawn(|| watch(&done, &in_use, wanted));
            let mut was = false;
            let mut turn = || -> Result<()> {
                if watcher.is_finished() {
                    return Err(Error("can't tell whether apps are recording".into()));
                }
                if unsafe { WaitForSingleObject(event, 1000) }.0 != 0 {
                    return Err(Error("the driver stopped".into()));
                }
                blocks += 1;
                if blocks == PACE_BLOCKS {
                    if since.elapsed() > (block * PACE_BLOCKS).mul_f64(PACE_SLOW) {
                        engine::log("microphone: the driver ran slow, restarting it");
                        unsafe {
                            client.Stop().ctx("restarting the microphone")?;
                            client.Reset().ctx("restarting the microphone")?;
                            out.fill(0);
                            put(&out)?;
                            client.Start().ctx("restarting the microphone")?;
                        }
                    }
                    (since, blocks) = (Instant::now(), 0);
                }
                let now = in_use.load(Ordering::Relaxed);
                let mut g = sh.lock();
                feed.hold(g.buffer_ms);
                if now != was {
                    was = now;
                    feed.playing = false;
                    g.samples.clear();
                }
                if now {
                    feed.next(&mut g.samples, &mut out);
                } else {
                    out.fill(0);
                }
                drop(g);
                put(&out)
            };
            let mut r = Ok(());
            while r.is_ok() && sh.on() {
                r = turn();
            }
            done.store(true, Ordering::Relaxed);
            // Why the watcher stopped says more than that it did.
            watcher.join().unwrap_or_else(|_| Err(Error("the watcher failed".into())))?;
            r
        })?;
        let _ = unsafe { client.Stop() };
        engine::log(format!(
            "microphone: off (ran dry {} times, {} ms kept waiting)",
            feed.dry,
            feed.target / MS
        ));
        Ok(())
    })();
    unsafe {
        let _ = CloseHandle(event);
    }
    r
}

/// Takes waiting samples at the driver's rate.
struct Feed {
    step: f64,
    /// Where the next output sample falls, in input samples past the first
    /// one waiting.
    pos: f64,
    /// Samples waiting before each block, smoothed.
    level: f64,
    target: usize,
    /// The target set by the client in ms, 0 if it's found here.
    set_ms: u16,
    playing: bool,
    /// Times they ran dry.
    dry: u32,
}

impl Feed {
    fn new(rate: u32) -> Self {
        Self {
            step: RATE as f64 / rate as f64,
            pos: 0.0,
            level: 0.0,
            target: BLOCK + SPARE,
            set_ms: 0,
            playing: false,
            dry: 0,
        }
    }

    fn hold(&mut self, ms: u16) {
        if ms == self.set_ms {
            return;
        }
        self.set_ms = ms;
        self.target = BLOCK + if ms == 0 { SPARE } else { ms as usize * MS };
        self.playing = false;
    }

    fn next(&mut self, waiting: &mut VecDeque<i16>, out: &mut [i16]) {
        if waiting.len() > self.target + EXCESS {
            waiting.drain(..waiting.len() - self.target);
            self.level = self.target as f64;
        }
        if !self.playing {
            if waiting.len() < self.target {
                out.fill(0);
                return;
            }
            self.playing = true;
            self.pos = 0.0;
            self.level = waiting.len() as f64;
        }
        self.level += (waiting.len() as f64 - self.level) / 32.0;
        let off = (self.level - self.target as f64) / (20 * MS) as f64;
        let step = self.step * (1.0 + (off * TRIM).clamp(-TRIM, TRIM));
        for o in out.iter_mut() {
            let i = self.pos as usize;
            let (Some(&a), Some(&b)) = (waiting.get(i), waiting.get(i + 1)) else {
                // Ran dry: silence until there's enough again.
                *o = 0;
                if self.playing {
                    self.playing = false;
                    self.dry += 1;
                    if self.set_ms == 0 {
                        self.target = (self.target + SPARE_STEP).min(BLOCK + SPARE_MAX);
                    }
                }
                continue;
            };
            let t = self.pos.fract();
            *o = (a as f64 + (b as f64 - a as f64) * t).round() as i16;
            self.pos += step;
        }
        let used = (self.pos as usize).min(waiting.len());
        waiting.drain(..used);
        self.pos -= used as f64;
    }
}

unsafe fn write(to: *mut u8, samples: &[i16], channels: usize, kind: Sample) {
    for (i, &s) in samples.iter().enumerate() {
        for c in 0..channels {
            let k = i * channels + c;
            unsafe {
                match kind {
                    Sample::F32 => *(to as *mut f32).add(k) = s as f32 / 32768.0,
                    Sample::I16 => *(to as *mut i16).add(k) = s,
                    Sample::I32 => *(to as *mut i32).add(k) = (s as i32) << 16,
                }
            }
        }
    }
}

fn devices() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ctx("audio devices")
}

/// The driver's endpoint in that direction.
fn find(devices: &IMMDeviceEnumerator, flow: EDataFlow) -> Result<Option<IMMDevice>> {
    unsafe {
        let all = devices
            .EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)
            .ctx("audio devices")?;
        for i in 0..all.GetCount().ctx("audio devices")? {
            let d = all.Item(i).ctx("audio devices")?;
            let name = d
                .OpenPropertyStore(STGM_READ)
                .and_then(|p| p.GetValue(&PKEY_DeviceInterface_FriendlyName));
            if name.is_ok_and(|n| n.to_string() == DRIVER) {
                return Ok(Some(d));
            }
        }
    }
    Ok(None)
}

fn id(d: &IMMDevice) -> Result<String> {
    unsafe {
        let p = d.GetId().ctx("audio device id")?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        Ok(s)
    }
}

/// While it lives, the client's microphone is the PC's default one.
struct AsDefault;

/// The user's own default microphones, one id per line and role.
fn saved() -> std::path::PathBuf {
    config::dir().join("microphone")
}

impl AsDefault {
    fn take(devices: &IMMDeviceEnumerator, mic: &IMMDevice) -> Result<Self> {
        let ours = id(mic)?;
        let mut before = String::new();
        for role in ROLES {
            // None: no microphone of the user's own, nothing to go back to.
            let was = unsafe { devices.GetDefaultAudioEndpoint(eCapture, role) }
                .ok()
                .and_then(|d| id(&d).ok())
                .filter(|i| *i != ours)
                .unwrap_or_default();
            before += &format!("{was}\n");
        }
        std::fs::write(saved(), before).map_err(|e| Error(format!("writing {}: {e}", saved().display())))?;
        let taken = Self;
        for role in ROLES {
            set_default(&ours, role)?;
        }
        Ok(taken)
    }
}

impl Drop for AsDefault {
    fn drop(&mut self) {
        if let Err(e) = restore_default() {
            engine::log(format!("microphone: {e}"));
        }
    }
}

/// Puts the user's own default microphones back where ours still is the
/// default (at the end, or on start after a crash).
pub fn restore_default() -> Result<()> {
    let Ok(before) = std::fs::read_to_string(saved()) else {
        return Ok(());
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let devices = devices()?;
    if let Some(ours) = find(&devices, eCapture)?.map(|d| id(&d)).transpose()? {
        for (role, was) in ROLES.into_iter().zip(before.lines()) {
            let now = unsafe { devices.GetDefaultAudioEndpoint(eCapture, role) }.ctx("default microphone")?;
            if !was.is_empty() && id(&now)? == ours {
                set_default(was, role)?;
            }
        }
    }
    let _ = std::fs::remove_file(saved());
    Ok(())
}

/// What Windows' own sound settings call; it has no public interface.
fn set_default(device: &str, role: ERole) -> Result<()> {
    const POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    const IPOLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
    /// `SetDefaultEndpoint`'s place in the interface.
    const SET_DEFAULT_ENDPOINT: usize = 13;
    type SetDefaultEndpoint = unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT;

    let name: Vec<u16> = device.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let any: IUnknown = CoCreateInstance(&POLICY_CONFIG, None, CLSCTX_ALL).ctx("sound settings")?;
        let mut p = core::ptr::null_mut();
        any.query(&IPOLICY_CONFIG, &mut p).ok().ctx("sound settings")?;
        let policy = IUnknown::from_raw(p);
        let methods = *(policy.as_raw() as *const *const *const c_void);
        let f: SetDefaultEndpoint = core::mem::transmute(*methods.add(SET_DEFAULT_ENDPOINT));
        f(policy.as_raw(), PCWSTR(name.as_ptr()), role)
            .ok()
            .ctx("changing the default microphone")
    }
}
