//! The streaming host: one UDP port, one client at a time.
//!
//! Two threads:
//! - **net-rx** receives every datagram. It answers PING, feeds the stream
//!   transport (`proto::session`) and drives its repair timers, and handles
//!   the control channel on the spot: input is injected the moment it
//!   arrives. HELLO, decoder resets and BYE go to the video thread.
//! - **video** idles until a HELLO. Then it plugs in the client's virtual
//!   display, opens capture + NVENC, replies WELCOME with the real stream
//!   size, and runs capture → draw the pointer in → gate → encode → send
//!   (a pointer move alone is a new frame), one whole frame per
//!   message. Congestion control (`proto::rate`) sets the bitrate from the
//!   transport's own counters, once per frame; a frame the link can't take
//!   yet is skipped before it's encoded.
//!
//! Audio and the clipboard send from their own threads, and the client's
//! microphone, camera and gamepads (`Devices`) are played on theirs.

use crate::audio::Audio;
use crate::camera::Camera;
use crate::capture::{Acquired, Capture};
use crate::clipboard::{Clip, Clipboard, Listen};
use crate::user::UserToken;
use crate::compose::Compositor;
use crate::display::Layout;
use crate::inject::Injector;
use crate::internet::Internet;
use crate::ipc;
use crate::mic::Mic;
use crate::minfps::MinFrameRate;
use crate::nvenc::{Encoder, Settings};
use crate::pad::Pads;
use crate::vdd::VirtualDisplay;
use crate::{clock, config, gpu, priority, Error, Result};
use neutrino_proto::audio::{AudioChunk, CHUNK_FRAMES};
use neutrino_proto::channel::Channel;
use neutrino_proto::control::{
    decode, Bye, ByeReason, Hello, Ping, Pong, Reject, RejectReason, Setup, StreamConfig, Welcome,
    SILENCE_TIMEOUT_US,
};
use neutrino_proto::door::{Door, Lock};
use neutrino_proto::input::InputEvent;
use neutrino_proto::link::{Link, AUDIO, CONTROL, VIDEO};
use neutrino_proto::login::{Account, Login, MIN_PASSWORD};
use neutrino_proto::rate::{backlog_limit, ceiling, Change, Congestion, ENCODER_MAX_MBPS};
use neutrino_proto::session::Session;
use neutrino_proto::stream::{Ctl, VideoHeader, CLIPBOARD_MAX};
use neutrino_proto::transfer::{self, Copied, Received, Source, State, Transfers};
use neutrino_proto::wire::Writer;
use neutrino_proto::{parse, PacketType, MAX_PACKET, VERSION};
use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The client is gone after this long without a datagram (it pings every
/// 100ms).
const CLIENT_TIMEOUT_US: f64 = SILENCE_TIMEOUT_US as f64;
const TIMED_OUT: &str = "timed out";
/// INPUT_INJECTED goes back at most this often.
const INJECTED_EVERY_US: f64 = 50_000.0;
/// Waits on room in the control channel (clipboard).
const CONTROL_WAIT: Duration = Duration::from_secs(1);

/// A client's HELLO: which of its config changes, and the config.
#[derive(Clone, Copy)]
struct Request {
    id: u16,
    config: StreamConfig,
}

enum Cmd {
    /// A valid HELLO. Starts a session; from the current client, a new
    /// request reconfigures it in place and a repeated one re-sends WELCOME.
    Hello { channel: Arc<Channel>, request: Request },
    /// The client's decoder lost its state: the next frame is an IDR.
    DecoderReset,
    Bye,
    /// The service asked the engine to exit (cleanly).
    Quit,
}

/// Named event the service sets to stop the engine cleanly.
pub const STOP_EVENT: &str = "Global\\NeutrinoEngineStop";

/// The client's own devices, as devices on this PC while a session runs.
struct Devices {
    mic: Mic,
    camera: Camera,
    pads: Pads,
}

impl Devices {
    /// The client hears when its microphone and camera are used; what can't
    /// work here is logged and told to its user.
    fn start(session: &Arc<Session>) -> Result<Self> {
        let tell = || {
            let session = Arc::clone(session);
            move |c: Ctl| {
                let mut msg = Vec::new();
                c.write(&mut msg);
                let _ = session.send(CONTROL, &[&msg], CONTROL_WAIT);
            }
        };
        let trouble = || {
            let tell = tell();
            move |what: String| {
                log(&what);
                tell(Ctl::Notice(&what));
            }
        };
        let (mic, camera, rumble) = (tell(), tell(), tell());
        Ok(Self {
            mic: Mic::start(move |on| mic(Ctl::MicWanted(on)), trouble())?,
            camera: Camera::start(move |on| camera(Ctl::CameraWanted(on)), trouble())?,
            pads: Pads::start(
                move |index, strong, weak| rumble(Ctl::Rumble { index, strong, weak }),
                trouble(),
            )?,
        })
    }

    fn switch(&self, was: &StreamConfig, now: &StreamConfig) {
        if now.mic != was.mic {
            self.mic.set(now.mic);
        }
        if now.camera != was.camera {
            self.camera.set(now.camera);
        }
    }

    fn buffer(&self, (camera_ms, mic_ms): (u16, u16)) {
        self.camera.buffer(camera_ms);
        self.mic.buffer(mic_ms);
    }
}

struct Shared {
    sock: UdpSocket,
    port: u16,
    /// What the tray shows (see `ipc`).
    status: Arc<ipc::Status>,
    /// QPC ticks of the last datagram from the current client.
    last_rx: AtomicI64,
    /// The current session (set by the video thread).
    session: Mutex<Option<Arc<Session>>>,
    /// Used by net-rx per input message, by the repeat thread, and by the
    /// video thread at session start and end.
    injector: Mutex<Injector>,
    /// Wakes the key-repeat thread when the repeat key changes.
    repeat_wake: crate::timer::Event,
    /// Input events injected (for the per-second log).
    input_events: AtomicU64,
    clipboard: std::sync::OnceLock<Clipboard>,
    /// The session's images and files on the clipboard. None with no user
    /// signed in, whose files they'd be.
    transfers: Mutex<Option<Transfers>>,
    /// The current session's (set while it streams).
    devices: Mutex<Option<Devices>>,
    /// How long they hold the camera and microphone, as the client last said.
    buffers: Mutex<(u16, u16)>,
    /// The client draws the pointer.
    local_pointer: std::sync::atomic::AtomicBool,
    /// The session wants the host's speakers muted.
    mute_host: Arc<std::sync::atomic::AtomicBool>,
    /// The session wants every host window minimized when it ends.
    minimize_all: std::sync::atomic::AtomicBool,
    /// Audio chunks sent and their peak level (0..=32767), for the log.
    audio_chunks: AtomicU32,
    audio_peak: AtomicU32,
    /// What the video loop is inside of (a `Phase`) and since when (QPC
    /// ticks), so net-rx can name the call a stalled loop is stuck in.
    phase: AtomicU32,
    phase_since: AtomicI64,
}

/// The calls the video loop can sit in for long.
#[derive(Clone, Copy)]
#[repr(u32)]
enum Phase {
    Idle,
    Acquire,
    Pointer,
    Compose,
    Encode,
    Send,
    Recover,
}

impl Phase {
    const NAMES: [&'static str; 7] = ["between sessions", "capture acquire", "pointer read", "pointer draw", "encode", "send", "display recovery"];
}

/// The video loop isn't in any call once `run_session` returns, by any path.
struct IdleOnDrop<'a>(&'a Shared);

impl Drop for IdleOnDrop<'_> {
    fn drop(&mut self) {
        self.0.enter(Phase::Idle);
    }
}

impl Shared {
    fn enter(&self, p: Phase) {
        self.phase.store(p as u32, Ordering::Relaxed);
        self.phase_since.store(clock::ticks(), Ordering::Relaxed);
    }

    fn session(&self) -> Option<Arc<Session>> {
        self.session.lock().unwrap().clone()
    }

    fn switch_devices(&self, was: &StreamConfig, now: &StreamConfig) {
        if let Some(d) = &*self.devices.lock().unwrap() {
            d.switch(was, now);
        }
    }
}

pub(crate) fn log(msg: impl AsRef<str>) {
    let t = clock::now_us() as f64 / 1e6;
    println!("[{t:>10.3}] {}", msg.as_ref());
}

pub fn run(config: config::Config) -> Result<()> {
    let port = config.port;
    let lock = match config::load_account()? {
        _ if !config.password => Lock::Open,
        Some(a) => Lock::Password(Box::new(a)),
        None => Lock::NotSetUp,
    };
    let protected = matches!(lock, Lock::Password(_));
    let idle = if matches!(lock, Lock::NotSetUp) { format!("setup {port}") } else { format!("ready {port}") };
    priority::set_dpi_awareness()?;
    log(priority::raise_process()?);

    let sock = {
        use socket2::{Domain, Protocol, Socket, Type};
        let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).ctx_io("socket")?;
        // Room for a keyframe burst. The OS may clamp; that's fine.
        let _ = s.set_send_buffer_size(8 << 20);
        let _ = s.set_recv_buffer_size(4 << 20);
        let addr: SocketAddr = ([0, 0, 0, 0], port).into();
        s.bind(&addr.into())
            .map_err(|e| Error(format!("binding UDP port {port}: {e}")))?;
        UdpSocket::from(s)
    };
    // net-rx drives the transport's timers between datagrams.
    sock.set_read_timeout(Some(Duration::from_millis(5)))
        .ctx_io("set_read_timeout")?;
    let shared = Arc::new(Shared {
        sock,
        port,
        status: Arc::new(ipc::Status::new(idle)),
        last_rx: AtomicI64::new(0),
        session: Mutex::new(None),
        injector: Mutex::new(Injector::new()),
        repeat_wake: crate::timer::Event::new()?,
        input_events: AtomicU64::new(0),
        clipboard: std::sync::OnceLock::new(),
        transfers: Mutex::new(None),
        devices: Mutex::new(None),
        buffers: Mutex::new((0, 0)),
        local_pointer: std::sync::atomic::AtomicBool::new(false),
        mute_host: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        minimize_all: std::sync::atomic::AtomicBool::new(false),
        audio_chunks: AtomicU32::new(0),
        audio_peak: AtomicU32::new(0),
        phase: AtomicU32::new(Phase::Idle as u32),
        phase_since: AtomicI64::new(0),
    });
    let clip_sh = Arc::clone(&shared);
    let clipboard = Clipboard::start(Listen::TextAndImages, move |clip| on_local_clipboard(&clip_sh, clip))?;
    let _ = shared.clipboard.set(clipboard);
    log(format!("listening on UDP {port} (protocol v{VERSION})"));
    log(crate::firewall::ensure_rule(port, protected)?);
    if let Err(e) = crate::mic::restore_default() {
        log(format!("restoring the default microphone: {e}"));
    }

    log(shared.injector.lock().unwrap().load_typematic());
    let rep_sh = Arc::clone(&shared);
    let timer = crate::timer::Timer::new()?;
    std::thread::Builder::new()
        .name("key-repeat".into())
        .spawn(move || key_repeat(&rep_sh, &timer))
        .map_err(|e| Error(format!("spawning key-repeat: {e}")))?;

    let status = Arc::clone(&shared.status);
    std::thread::Builder::new()
        .name("ipc".into())
        .spawn(move || {
            if let Err(e) = ipc::serve(status) {
                log(format!("tray pipe: {e}"));
            }
        })
        .map_err(|e| Error(format!("spawning ipc: {e}")))?;
    let sh = Arc::clone(&shared);
    std::thread::Builder::new()
        .name("ipc-control".into())
        .spawn(move || {
            if let Err(e) = ipc::serve_control(|req| control(&sh, req)) {
                log(format!("control pipe: {e}"));
            }
        })
        .map_err(|e| Error(format!("spawning ipc-control: {e}")))?;

    // Never open to the internet without a password.
    let _internet = Internet::start(Arc::clone(&shared.status), port, config.upnp && protected)?;

    let (tx, rx) = mpsc::channel();
    watch_stop_event(tx.clone());
    let net = Arc::clone(&shared);
    let door = Door::new(shared.sock.try_clone().ctx_io("cloning the socket")?, lock);
    std::thread::Builder::new()
        .name("net-rx".into())
        .spawn(move || {
            let _ = priority::raise_thread();
            net_rx(&net, door, &tx)
        })
        .map_err(|e| Error(format!("spawning net-rx: {e}")))?;

    // The video thread is this thread.
    log(priority::raise_thread()?);
    video(&shared, &rx);
    Ok(())
}

/// The PC's clipboard changed: send it to the client, if there is one.
fn on_local_clipboard(sh: &Shared, clip: Clip) {
    let Some(s) = sh.session() else { return };
    let copied = match clip {
        Clip::Text(t) => return send_text(sh, &s, &t),
        Clip::Image(png) => Copied::Image(png),
        Clip::Files(paths) => Copied::Files(paths.into_iter().map(Source::Path).collect()),
    };
    if let Some(t) = &*sh.transfers.lock().unwrap() {
        t.copied(copied);
    }
}

fn send_text(sh: &Shared, s: &Session, text: &str) {
    if let Some(t) = &*sh.transfers.lock().unwrap() {
        t.superseded();
    }
    if text.len() > CLIPBOARD_MAX {
        log(format!(
            "clipboard: {} KB is over the {} KB limit, not sent",
            text.len() / 1024,
            CLIPBOARD_MAX / 1024
        ));
        return;
    }
    let mut msg = Vec::new();
    Ctl::Clipboard(text).write(&mut msg);
    if s.send(CONTROL, &[&msg], CONTROL_WAIT).is_err() {
        log("clipboard: the control channel stayed full, not sent");
    }
}

/// In the user's temp folder.
const RECEIVED_DIR: &str = "Neutrino clipboard";

/// Images and files for the clipboard, as the signed-in user: files are
/// read and written with that user's rights, never the engine's own.
struct ClipboardEvents {
    sh: Arc<Shared>,
    user: UserToken,
}

impl transfer::Events for ClipboardEvents {
    fn enter(&self) -> bool {
        self.user.impersonate().map_err(|e| log(format!("clipboard: no images or files: {e}"))).is_ok()
    }

    fn received(&self, what: Received) {
        if let Some(c) = self.sh.clipboard.get() {
            c.set(match what {
                Received::Image(png) => Clip::Image(png),
                Received::Files(paths) => Clip::Files(paths),
            });
        }
    }

    fn progress(&self, p: transfer::Progress) {
        let (way, what) = (if p.sending { "sending" } else { "receiving" }, if p.image { "an image" } else { "files" });
        match p.state {
            State::Moving { .. } => {}
            State::Done => log(format!("clipboard: {way} {what} done, {} KB", p.total / 1024)),
            State::TooBig => log(format!("clipboard: {what} not sent, {} MB is too much", p.total >> 20)),
            State::Failed => log(format!("clipboard: {way} {what} failed")),
        }
    }
}

fn start_transfers(sh: &Arc<Shared>, session: &Arc<Session>) -> Option<Transfers> {
    let user = UserToken::of_session().ok()?;
    let dir = match user.temp_dir() {
        Ok(d) => d.join(RECEIVED_DIR),
        Err(e) => {
            log(format!("clipboard: no images or files: {e}"));
            return None;
        }
    };
    let events = ClipboardEvents { sh: Arc::clone(sh), user };
    Transfers::start(Arc::clone(session), dir, events)
        .map_err(|e| log(format!("clipboard: no images or files: {e}")))
        .ok()
}

/// The tray's requests (see `ipc`): the reply, and what to do once it's sent.
fn control(sh: &Shared, req: &str) -> (String, Option<fn()>) {
    if let Some(("files", paths)) = req.split_once(' ') {
        let paths: Vec<PathBuf> = paths.lines().map(PathBuf::from).collect();
        // Not the ones that just came from the client.
        if !paths.iter().all(|p| p.components().any(|c| c.as_os_str() == RECEIVED_DIR)) {
            on_local_clipboard(sh, Clip::Files(paths));
        }
        return ("ok".into(), None);
    }
    let r = match req.split_once(' ') {
        Some(("startup", v @ ("on" | "off"))) => {
            crate::service::set_starts_at_boot(v == "on").map(|()| (format!("start at startup: {v}"), None))
        }
        Some(("port", v)) => change_port(v).map(|p| (format!("changing the port to {p}"), Some(stop as fn()))),
        Some(("upnp", v @ ("on" | "off"))) => {
            change(|c| c.upnp = v == "on").map(|()| (format!("UPnP: {v}"), Some(stop as fn())))
        }
        Some(("protect", v @ ("on" | "off"))) => {
            change(|c| c.password = v == "on").map(|()| (format!("password: {v}"), Some(stop as fn())))
        }
        Some(("password", new)) => change_password(new).map(|()| ("new password".into(), Some(stop as fn()))),
        _ => Err(Error("unknown request".into())),
    };
    match r {
        Ok((done, then)) => {
            log(done);
            ("ok".into(), then)
        }
        Err(e) => (format!("error {e}"), None),
    }
}

/// Saves a port that's free to use, for the engine's next start.
fn change_port(v: &str) -> Result<u16> {
    let port = v
        .parse()
        .ok()
        .filter(|&p: &u16| p != 0)
        .ok_or_else(|| Error("The port is a number from 1 to 65535.".into()))?;
    if port != config::load_or_create()?.port {
        UdpSocket::bind(("0.0.0.0", port)).map_err(|e| Error(format!("Port {port} can't be used: {e}")))?;
        change(|c| c.port = port)?;
    }
    Ok(port)
}

fn change(how: impl FnOnce(&mut config::Config)) -> Result<()> {
    let mut c = config::load_or_create()?;
    how(&mut c);
    config::save(&c)
}

/// A new password, asked for from now on.
fn change_password(new: &str) -> Result<()> {
    if new.chars().count() < MIN_PASSWORD {
        return Err(Error(format!("The password needs at least {MIN_PASSWORD} characters.")));
    }
    let account = Account::new(new).ok_or_else(|| Error("That password can't be used.".into()))?;
    config::save_account(&account)?;
    change(|c| c.password = true)
}

/// Ends the engine cleanly; the service starts it again.
fn stop() {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
    let name: Vec<u16> = STOP_EVENT.encode_utf16().chain(Some(0)).collect();
    unsafe {
        if let Ok(e) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr())) {
            let _ = SetEvent(e);
            let _ = CloseHandle(e);
        }
    }
}

trait IoCtx<T> {
    fn ctx_io(self, what: &str) -> Result<T>;
}
impl<T> IoCtx<T> for std::io::Result<T> {
    fn ctx_io(self, what: &str) -> Result<T> {
        self.map_err(|e| Error(format!("{what}: {e}")))
    }
}

/// The injector's typematic clock: sleeps on a high-resolution timer until
/// the held key's next repeat, or until the repeat key changes.
fn key_repeat(sh: &Shared, timer: &crate::timer::Timer) {
    loop {
        let due = sh.injector.lock().unwrap().repeat_due();
        match due {
            None => sh.repeat_wake.wait(),
            Some(t) => {
                let now = clock::ticks();
                if now >= t {
                    sh.injector.lock().unwrap().fire_repeat(now);
                } else {
                    timer.wait_or(clock::us(t - now), &sh.repeat_wake);
                }
            }
        }
    }
}

fn net_rx(sh: &Shared, mut door: Door, tx: &Sender<Cmd>) {
    let mut buf = [0u8; MAX_PACKET];
    let mut msg = Vec::with_capacity(64 << 10);
    let mut reply = Vec::new();
    let mut last_injected = 0i64;
    let injected_every = clock::from_us(INJECTED_EVERY_US);
    let mut stall_logged = 0i64;
    loop {
        let got = sh.sock.recv_from(&mut buf);
        let session = sh.session();
        if let Some(s) = &session {
            s.tick();
            // A video loop parked in one call for over 2s: say which, then
            // again every 10s.
            let (p, since) = (sh.phase.load(Ordering::Relaxed) as usize, sh.phase_since.load(Ordering::Relaxed));
            let stuck = clock::us(clock::ticks() - since) / 1e6;
            if p != Phase::Idle as usize && stuck > 2.0 && clock::us(clock::ticks() - stall_logged) > 10e6 {
                stall_logged = clock::ticks();
                log(format!("video loop stuck in {} for {stuck:.0}s", Phase::NAMES[p]));
            }
        }
        let Ok((n, from)) = got else { continue };
        let rx_us = clock::now_us();
        let datagram = &mut buf[..n];
        let Ok((h, body)) = parse(datagram) else {
            continue;
        };
        if h.ty == PacketType::Login {
            if let Ok(login) = decode::<Login>(body) {
                door.login(from, login);
            }
            continue;
        }
        let current = session.as_ref().map(|s| s.channel()).filter(|c| c.peer() == from);
        let channel = match door.channel(from).or_else(|| current.cloned()) {
            Some(c) => c,
            None if h.ty == PacketType::Hello => match door.knock(from) {
                Some(c) => c,
                None => continue,
            },
            None => continue,
        };
        let Ok((h, body)) = channel.open(datagram) else {
            continue;
        };
        if h.ty == PacketType::Hello {
            match decode::<Hello>(body) {
                Ok(hello) => {
                    sh.last_rx.store(clock::ticks(), Ordering::Relaxed);
                    // Here and setting up: the client waits for WELCOME.
                    channel.say(0, &Setup);
                    let _ = tx.send(Cmd::Hello {
                        channel,
                        request: Request {
                            id: hello.request,
                            config: hello.config,
                        },
                    });
                }
                Err(_) => channel.say(0, &Reject { reason: RejectReason::BadConfig }),
            }
            continue;
        }
        // Everything else must belong to the current session and client.
        let Some(s) = session else { continue };
        if h.session != s.id || !Arc::ptr_eq(&channel, s.channel()) {
            continue;
        }
        sh.last_rx.store(clock::ticks(), Ordering::Relaxed);
        match h.ty {
            PacketType::Ping => {
                if let Ok(p) = decode::<Ping>(body) {
                    channel.say(
                        s.id,
                        &Pong {
                            client_ts_us: p.client_ts_us,
                            host_rx_us: rx_us,
                            host_tx_us: clock::now_us(),
                        },
                    );
                }
            }
            PacketType::Link => {
                s.on_packet(body);
                while s.try_read(AUDIO, &mut msg) {
                    if let Some(d) = &*sh.devices.lock().unwrap() {
                        d.mic.push(&msg);
                    }
                }
                while s.try_read(VIDEO, &mut msg) {
                    if let Some(d) = &*sh.devices.lock().unwrap() {
                        d.camera.push(&msg);
                    }
                }
                while s.try_read(CONTROL, &mut msg) {
                    match Ctl::read(&msg) {
                        Ok(Ctl::Input(batch)) => {
                            sh.input_events
                                .fetch_add(batch.len() as u64, Ordering::Relaxed);
                            if sh.injector.lock().unwrap().inject(batch.iter()) {
                                sh.repeat_wake.set();
                            }
                            for e in batch.iter() {
                                let (index, state) = match e {
                                    InputEvent::Pad { index, state } => (index, Some(state)),
                                    InputEvent::PadGone { index } => (index, None),
                                    _ => continue,
                                };
                                if let Some(d) = &*sh.devices.lock().unwrap() {
                                    d.pads.set(index, state);
                                }
                            }
                            let now = clock::ticks();
                            if now - last_injected > injected_every {
                                last_injected = now;
                                Ctl::InputInjected {
                                    client_ts_us: batch.client_ts_us,
                                    inject_us: clock::ticks_to_us(now),
                                }
                                .write(&mut reply);
                                let _ = s.try_send(CONTROL, &[&reply]);
                            }
                        }
                        Ok(Ctl::Clipboard(t)) => {
                            if let Some(tr) = &*sh.transfers.lock().unwrap() {
                                tr.superseded();
                            }
                            if let Some(cb) = sh.clipboard.get() {
                                cb.set(Clip::Text(t.to_owned()));
                            }
                        }
                        Ok(Ctl::DecoderReset) => {
                            let _ = tx.send(Cmd::DecoderReset);
                        }
                        Ok(Ctl::Offer { id, image, bytes }) => {
                            if let Some(t) = &*sh.transfers.lock().unwrap() {
                                t.offered(id, image, bytes);
                            }
                        }
                        Ok(Ctl::Take(id)) => {
                            if let Some(t) = &*sh.transfers.lock().unwrap() {
                                t.taken(id);
                            }
                        }
                        Ok(Ctl::LocalPointer(on)) => sh.local_pointer.store(on, Ordering::Relaxed),
                        Ok(Ctl::Buffers { camera_ms, mic_ms }) => {
                            let devices = sh.devices.lock().unwrap();
                            *sh.buffers.lock().unwrap() = (camera_ms, mic_ms);
                            if let Some(d) = &*devices {
                                d.buffer((camera_ms, mic_ms));
                            }
                        }
                        Ok(other) => log(format!("unexpected control message from the client: {other:?}")),
                        Err(e) => log(format!("bad control message from the client: {e}")),
                    }
                }
            }
            PacketType::Bye => {
                let _ = tx.send(Cmd::Bye);
            }
            _ => {}
        }
    }
}

/// When run by the service, exit cleanly once it sets the stop event.
fn watch_stop_event(tx: Sender<Cmd>) {
    use windows::core::PCWSTR;
    use windows::Win32::System::Threading::{
        OpenEventW, WaitForSingleObject, INFINITE, SYNCHRONIZATION_SYNCHRONIZE,
    };
    let name: Vec<u16> = STOP_EVENT.encode_utf16().chain(Some(0)).collect();
    let Ok(ev) = (unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) })
    else {
        return; // not started by the service
    };
    let ev = ev.0 as isize;
    let _ = std::thread::Builder::new()
        .name("stop-watch".into())
        .spawn(move || {
            unsafe { WaitForSingleObject(windows::Win32::Foundation::HANDLE(ev as _), INFINITE) };
            let _ = tx.send(Cmd::Quit);
        });
}

/// Idles until a HELLO, streams until the client leaves, repeats.
fn video(sh: &Arc<Shared>, rx: &Receiver<Cmd>) {
    let mut next: Option<(Arc<Channel>, Request)> = None;
    loop {
        let (channel, request) = match next.take() {
            Some(s) => s,
            None => match rx.recv() {
                Ok(Cmd::Hello { channel, request }) => (channel, request),
                Ok(Cmd::Quit) | Err(_) => {
                    log("stopping");
                    return;
                }
                Ok(_) => continue,
            },
        };
        let id = (clock::ticks() as u16) | 1;
        let peer = channel.peer();
        let session = Arc::new(Session::new(Arc::clone(&channel), id));
        *sh.buffers.lock().unwrap() = (0, 0);
        sh.local_pointer.store(false, Ordering::Relaxed);
        sh.injector.lock().unwrap().moved = (0, 0);
        *sh.session.lock().unwrap() = Some(Arc::clone(&session));
        *sh.transfers.lock().unwrap() = start_transfers(sh, &session);
        log(format!("{peer}: connecting (session {id:04x})"));
        sh.status.set(format!("connecting {peer}"));
        let mut quit = false;
        let reason = match stream(sh, rx, &session, request) {
            Ok(End::NewClient(p, r)) => {
                next = Some((p, r));
                ByeReason::Replaced
            }
            Ok(End::Left(why)) => {
                log(format!("{peer}: {why}"));
                if why == TIMED_OUT { ByeReason::TimedOut } else { ByeReason::Left }
            }
            Ok(End::Quit) => {
                quit = true;
                ByeReason::HostStopping
            }
            Err(e) => {
                log(format!("{peer}: stream error: {e}"));
                ByeReason::HostError
            }
        };
        *sh.session.lock().unwrap() = None;
        let transfers = sh.transfers.lock().unwrap().take();
        drop(transfers);
        session.wake();
        sh.status.set(format!("ready {}", sh.port));
        {
            let mut inj = sh.injector.lock().unwrap();
            inj.release_all();
            inj.restore_mouse();
        }
        sh.repeat_wake.set();
        for _ in 0..3 {
            channel.say(id, &Bye { reason });
        }
        let devices = sh.devices.lock().unwrap().take();
        drop(devices);
        if next.is_none() && !quit && sh.minimize_all.load(Ordering::Relaxed) {
            minimize_all(sh);
        }
        if quit {
            log(format!("{peer}: host stopping"));
            return;
        }
        // Drop commands that belonged to the old session.
        while let Ok(c) = rx.try_recv() {
            match c {
                Cmd::Hello { channel: c, request } if !Arc::ptr_eq(&c, &channel) => next = Some((c, request)),
                Cmd::Quit => {
                    log("stopping");
                    return;
                }
                _ => {}
            }
        }
    }
}

enum End {
    Left(&'static str),
    NewClient(Arc<Channel>, Request),
    Quit,
}

/// How one stream config's run ended.
enum Step {
    End(End),
    /// The same client asked for a different stream config.
    Reconfigure(Request),
}

/// The display or its capture failed (the driver unplugged it or crashed,
/// Windows didn't take the layout): the session carries on with a new
/// display, unless this many in a row didn't last `STEADY_US`.
const MAX_REPLUGS: u32 = 3;
const STEADY_US: f64 = 10e6;

/// What carries over when a session is reconfigured, so the client sees one
/// continuous stream: frame ids and the congestion state.
struct Continuity {
    frame_id: u32,
    cc: Congestion,
}

/// One session. Its virtual display exists exactly while the session
/// runs, and Windows' own layout is back once it ends. A reconfiguration
/// swaps capture and encoder inside the session (the client keeps its
/// connection, input and clipboard; the stream picks up with an IDR): the
/// display just changes mode when it already offers the new one, or is
/// replaced by one that does, without restoring the user's layout between.
fn stream(sh: &Arc<Shared>, rx: &Receiver<Cmd>, session: &Arc<Session>, mut request: Request) -> Result<End> {
    let peer = session.channel().peer();
    log(sh.injector.lock().unwrap().apply_one_to_one()?);
    crate::desktop::attach_input()?;
    sh.mute_host.store(request.config.mute_host, Ordering::Relaxed);
    sh.minimize_all.store(request.config.minimize_all, Ordering::Relaxed);
    let audio_sh = Arc::clone(sh);
    let audio_session = Arc::clone(session);
    let mut audio_seq = 0u32;
    let mut audio_buf = vec![0u8; AudioChunk::LEN];
    let _audio = Audio::start(
        Arc::clone(&sh.mute_host),
        move |samples| {
            let mut chunk = AudioChunk {
                seq: audio_seq,
                samples: [0; CHUNK_FRAMES * 2],
            };
            chunk.samples.copy_from_slice(samples);
            audio_seq = audio_seq.wrapping_add(1);
            if chunk.write(&mut Writer::new(&mut audio_buf)).is_ok() {
                let _ = audio_session.try_send(AUDIO, &[&audio_buf]);
            }
            let peak = samples.iter().map(|s| s.unsigned_abs() as u32).max().unwrap_or(0);
            audio_sh.audio_chunks.fetch_add(1, Ordering::Relaxed);
            audio_sh.audio_peak.fetch_max(peak, Ordering::Relaxed);
        },
        log,
    )?;
    let devices = Devices::start(session)?;
    {
        let mut slot = sh.devices.lock().unwrap();
        devices.buffer(*sh.buffers.lock().unwrap());
        *slot = Some(devices);
    }
    let mut devices_were = StreamConfig {
        mic: false,
        camera: false,
        ..request.config
    };
    let mut cont = Continuity {
        frame_id: 1,
        cc: Congestion::new(0, clock::now_us(), ENCODER_MAX_MBPS),
    };
    let mut vd: Option<VirtualDisplay> = None;
    let mut was_hidden = false;
    let mut replugs = 0;
    // Read while the host's own screen is still on: hidden, it has no mode.
    let host_size = crate::display::host_size();
    let end = loop {
        let t0 = clock::ticks();
        let requested = request.config;
        sh.mute_host.store(requested.mute_host, Ordering::Relaxed);
        sh.minimize_all.store(requested.minimize_all, Ordering::Relaxed);
        sh.switch_devices(&devices_were, &requested);
        devices_were = requested;
        let (width, height) = if requested.width == 0 {
            host_size.as_ref().map_err(|e| Error(e.0.clone()))?.to_owned()
        } else {
            (requested.width as u32, requested.height as u32)
        };
        let hz = requested.refresh_hz as u32;
        let reuse = match &vd {
            Some(v) if was_hidden => crate::display::offers(v.target(), width, height, hz)?,
            _ => false,
        };
        if reuse {
            log(format!("{peer}: same virtual display, new mode"));
        } else {
            // Unplug the old one first: one virtual display at a time.
            drop(vd.take());
            let v = match VirtualDisplay::add(width, height, hz) {
                Ok(v) => v,
                Err(e) => break Err(e),
            };
            log(format!("{peer}: virtual display {}", v.target()));
            vd = Some(v);
        }
        let target = vd.as_ref().map_or(0, VirtualDisplay::target);
        let layout = Layout {
            target,
            width,
            height,
            hz,
            hide_screen: requested.hide_screen,
        };
        match run_session(sh, rx, session, request, &layout, t0, &mut cont) {
            Ok(Step::Reconfigure(next)) => {
                log(format!("{peer}: reconfiguring (request {})", next.id));
                was_hidden = layout.hide_screen;
                request = next;
                continue;
            }
            Ok(Step::End(end)) => break Ok(end),
            Err(e) => {
                if clock::us(clock::ticks() - t0) > STEADY_US {
                    replugs = 0;
                }
                if replugs == MAX_REPLUGS {
                    break Err(e);
                }
                replugs += 1;
                log(format!("{peer}: {e}; plugging in a new virtual display"));
                // Not reused: a fresh display.
                was_hidden = false;
            }
        }
    };
    if let Some(v) = vd {
        let target = v.target();
        drop(v);
        if let Err(e) = crate::display::restore(target) {
            log(format!("{peer}: {e}"));
        }
    }
    end
}

#[derive(Default)]
struct Window {
    frames: u32,
    bytes: u64,
    /// Images dropped by the frame gate, and frames skipped for backlog.
    gated: u32,
    dormant: u32,
    /// Frames sent for a pointer change alone.
    pointer: u32,
    /// Frames the video channel couldn't take after encoding.
    full: u32,
    idrs: u32,
    cuts: u32,
    timeouts: u32,
    /// present → sent, µs, summed for the average.
    sent_after_present_us: u64,
    max_sent_after_present_us: u64,
}

/// The source gate: new images faster than `fps` are dropped, never
/// delayed. After a frame goes out the next may come at 70% of the
/// interval, so frames that DWM delivers a little early aren't lost.
struct Gate {
    interval: i64,
    last_sent: i64,
    dropped_last: bool,
}

impl Gate {
    fn pass(&mut self, now: i64) -> bool {
        let window = if self.dropped_last {
            self.interval
        } else {
            self.interval * 7 / 10
        };
        if now - self.last_sent < window {
            self.dropped_last = true;
            return false;
        }
        self.last_sent = now;
        self.dropped_last = false;
        true
    }
}

#[allow(clippy::too_many_arguments)]
fn run_session(
    sh: &Shared,
    rx: &Receiver<Cmd>,
    session: &Session,
    mut request: Request,
    layout: &Layout,
    t0: i64,
    cont: &mut Continuity,
) -> Result<Step> {
    let _idle = IdleOnDrop(sh);
    sh.enter(Phase::Idle);
    let peer = session.channel().peer();
    let requested = request.config;
    let (w, h) = (layout.width, layout.height);
    let name = layout.apply()?;
    let g = gpu::open_output(&name, w, h)?;
    let mut cap = Capture::new(g.output.clone(), g.device.clone(), g.width, g.height)?;
    let (rn, rd) = cap.refresh;
    if rd == 0 || rn == 0 {
        return Err(Error("the display reports no refresh rate".into()));
    }
    let fps = ((rn as f64 / rd as f64).round() as u32).max(1);
    let desktop = unsafe { g.output.GetDesc() }
        .map_err(|e| Error(format!("IDXGIOutput::GetDesc: {e}")))?
        .DesktopCoordinates;
    let mut minfps = MinFrameRate::start(desktop)?;
    let config = StreamConfig {
        width: g.width as u16,
        height: g.height as u16,
        refresh_hz: fps as u16,
        ..requested
    };
    let cc = &mut cont.cc;
    cc.set_max(ceiling(request.config.max_bitrate, g.width, g.height, fps));
    let mut enc = Encoder::new(
        &g.device,
        Settings {
            width: g.width,
            height: g.height,
            fps,
            mbps: cc.mbps(),
        },
    )?;

    let screen = if layout.hide_screen {
        "hidden"
    } else {
        "mirrored"
    };
    sh.status
        .set(format!("streaming {peer} {w}x{h}@{fps} {screen}"));
    let mut welcome = Welcome {
        request: request.id,
        config,
    };
    session.channel().say(session.id, &welcome);
    log(format!(
        "{peer}: streaming {name} {}x{} @ {fps}Hz, screen {screen}, {:.1} Mbps (max {:.1}) ({:.0}ms setup)",
        g.width,
        g.height,
        cc.mbps(),
        cc.max(),
        clock::us(clock::ticks() - t0) / 1000.0
    ));

    let mut frame_id = cont.frame_id;
    let mut force_idr = true;
    let mut win = Window::default();
    let mut win_start = clock::ticks();
    let mut gate = Gate {
        interval: clock::from_us(1e6 / fps as f64),
        last_sent: 0,
        dropped_last: false,
    };
    let acquire_ms = (1000 / fps).max(1);
    let mut limit = backlog_limit(cc.max());
    let mut last_chunks = 1u32;
    let mut comp = Compositor::new(&g.device, g.width, g.height)?;
    // Nothing to send until the first desktop image arrives.
    let mut have_image = false;
    let mut unsent = false;
    // `unsent` includes a new desktop image.
    let mut fresh = false;
    let timeout_ticks = clock::from_us(CLIENT_TIMEOUT_US);
    // The client draws the pointer, and where it was last told it is.
    let mut local_pointer = false;
    let mut told = None;
    let mut pointer_msg = Vec::new();

    loop {
        loop {
            match rx.try_recv() {
                Ok(Cmd::DecoderReset) => {
                    // A still screen has no next image to wait for.
                    force_idr = true;
                    unsent = have_image;
                }
                Ok(Cmd::Hello { channel, request: r }) => {
                    if !Arc::ptr_eq(&channel, session.channel()) {
                        return Ok(Step::End(End::NewClient(channel, r)));
                    }
                    if r.id != request.id {
                        if !r.config.same_video(&request.config) {
                            return Ok(Step::Reconfigure(r));
                        }
                        // Nothing here needs a new display or encoder.
                        sh.mute_host.store(r.config.mute_host, Ordering::Relaxed);
                        sh.minimize_all.store(r.config.minimize_all, Ordering::Relaxed);
                        sh.switch_devices(&request.config, &r.config);
                        let max = ceiling(r.config.max_bitrate, g.width, g.height, fps);
                        if max != cc.max() {
                            cc.set_max(max);
                            limit = backlog_limit(max);
                            enc.set_bitrate(cc.mbps())?;
                            log(format!("{peer}: max bitrate {max:.1} Mbps, now {:.1}", cc.mbps()));
                        }
                        request = r;
                        welcome = Welcome {
                            request: r.id,
                            config: StreamConfig {
                                mute_host: r.config.mute_host,
                                max_bitrate: r.config.max_bitrate,
                                minimize_all: r.config.minimize_all,
                                mic: r.config.mic,
                                camera: r.config.camera,
                                ..welcome.config
                            },
                        };
                    }
                    // The client hasn't seen WELCOME yet.
                    session.channel().say(session.id, &welcome);
                }
                Ok(Cmd::Bye) => return Ok(Step::End(End::Left("disconnected"))),
                Ok(Cmd::Quit) => return Ok(Step::End(End::Quit)),
                Err(_) => break,
            }
        }
        if clock::ticks() - sh.last_rx.load(Ordering::Relaxed) > timeout_ticks {
            return Ok(Step::End(End::Left(TIMED_OUT)));
        }

        sh.enter(Phase::Acquire);
        let acquired = cap.acquire(acquire_ms)?;
        let present = match acquired {
            Acquired::Frame { present_ticks } => {
                if let Some(t) = cap.texture() {
                    comp.set_desktop(&g.context, t);
                }
                have_image = true;
                unsent = true;
                fresh = true;
                present_ticks
            }
            Acquired::Pointer => clock::ticks(),
            Acquired::Timeout => {
                minfps.kick();
                win.timeouts += 1;
                report(&mut win, &mut win_start, session, cc, sh);
                clock::ticks()
            }
            Acquired::AccessLost => {
                let t = clock::ticks();
                enc.unregister_all();
                sh.enter(Phase::Recover);
                recover(layout, &mut cap, &g)?;
                // Its window may not have survived the change.
                minfps = MinFrameRate::start(desktop)?;
                log(format!(
                    "capture: the display changed, recovered in {:.1}ms",
                    clock::us(clock::ticks() - t) / 1000.0
                ));
                continue;
            }
        };
        sh.enter(Phase::Pointer);
        let local = sh.local_pointer.load(Ordering::Relaxed);
        if local != local_pointer {
            local_pointer = local;
            told = None;
            cap.pointer.shape_dirty = true;
            // The picture gains or loses the pointer.
            unsent = have_image;
        }
        if local {
            // Together, so no movement lands in between.
            let moved = {
                let injector = sh.injector.lock().unwrap();
                cap.poll_pointer();
                injector.moved
            };
            let p = &mut cap.pointer;
            p.pos_dirty = false;
            // What doesn't fit now goes on the next pass.
            if p.shape_dirty && p.width > 0 {
                Ctl::PointerShape {
                    width: p.width,
                    height: p.height,
                    hot_x: p.hot_x as u16,
                    hot_y: p.hot_y as u16,
                    image: &p.image(),
                }
                .write(&mut pointer_msg);
                p.shape_dirty = session.try_send(CONTROL, &[&pointer_msg]).is_err();
            }
            let at = (p.x + p.hot_x, p.y + p.hot_y, p.visible, moved);
            if told != Some(at) {
                let (x, y, visible, moved) = at;
                Ctl::PointerAt { x, y, visible, moved }.write(&mut pointer_msg);
                if session.try_send(CONTROL, &[&pointer_msg]).is_ok() {
                    told = Some(at);
                }
            }
        } else {
            cap.poll_pointer();
        }
        let p = &mut cap.pointer;
        if p.shape_dirty && !local {
            p.shape_dirty = false;
            comp.set_shape(&g.device, p)?;
            unsent = true;
        }
        if p.pos_dirty {
            p.pos_dirty = false;
            unsent = true;
        }
        if !unsent {
            continue;
        }
        if !gate.pass(clock::ticks()) {
            win.gated += 1;
            continue;
        }
        if session.with(|l| l.outstanding(VIDEO)) + last_chunks > limit {
            win.dormant += 1;
            continue;
        }
        unsent = false;
        if !fresh {
            win.pointer += 1;
        }
        fresh = false;
        sh.enter(Phase::Compose);
        let tex = comp.compose(&g.context, (!local).then_some(&cap.pointer)).clone();
        sh.enter(Phase::Encode);
        let idr = force_idr;
        let encode_start = clock::ticks();
        let data = enc.encode(&tex, frame_id as u64, idr)?;
        let encode_end = clock::ticks();
        let header = VideoHeader {
            frame_id,
            width: g.width as u16,
            height: g.height as u16,
            idr,
            capture_us: clock::ticks_to_us(present),
            encode_start_off_us: clock::us(encode_start - present) as u32,
            encode_end_off_us: clock::us(encode_end - present) as u32,
        }
        .write();
        last_chunks = Link::chunks(header.len() + data.len());
        win.bytes += data.len() as u64;
        sh.enter(Phase::Send);
        // A frame the channel can't take is dropped. The encoder stops
        // referencing it, so the next frame still decodes; a dropped IDR is
        // simply asked for again.
        if session.try_send(VIDEO, &[&header, data]).is_err() {
            if !idr {
                enc.invalidate(frame_id as u64)?;
            }
            win.full += 1;
        } else {
            force_idr = false;
            win.frames += 1;
            if idr {
                win.idrs += 1;
            }
        }
        frame_id = frame_id.wrapping_add(1);
        cont.frame_id = frame_id;

        let (outstanding, late, sent) =
            session.with(|l| (l.outstanding(VIDEO), l.late(VIDEO), l.bytes_sent(VIDEO)));
        if let Some(change) = cc.on_frame(outstanding, late, sent, clock::now_us()) {
            if let Change::Cut { outstanding, late } = change {
                win.cuts += 1;
                log(format!(
                    "{peer}: congestion ({late} of {outstanding} chunks late, rtt {:.1}ms): {:.1} Mbps",
                    session.with(|l| l.stats().rtt_us) as f64 / 1000.0,
                    cc.mbps()
                ));
            }
            enc.set_bitrate(cc.mbps())?;
        }
        let sent_after = clock::us(clock::ticks() - present) as u64;
        win.sent_after_present_us += sent_after;
        win.max_sent_after_present_us = win.max_sent_after_present_us.max(sent_after);
        report(&mut win, &mut win_start, session, cc, sh);
    }
}

/// Minimizes every window on the host (Win+M), once its own displays are
/// back: with the screen hidden, the virtual display has just been removed
/// and Windows takes a moment to turn the real ones on again.
fn minimize_all(sh: &Shared) {
    let t0 = clock::ticks();
    while crate::display::host_size().is_err() && clock::us(clock::ticks() - t0) < 10e6 {
        std::thread::sleep(Duration::from_millis(100));
    }
    sh.injector.lock().unwrap().minimize_all();
    log("minimized all windows");
}

/// How long Windows gets to settle after a try at putting the layout back.
const SETTLE_US: f64 = 300e3;
/// After this long without capture, a new display is the quicker way.
const RECOVER_US: f64 = 5e6;

/// After DXGI_ERROR_ACCESS_LOST: a desktop switch (UAC, lock screen), or
/// Windows changed the topology itself (a monitor came, went or fell
/// asleep). Puts the layout back right away, while the monitors are the ones
/// it's off for: saved for them, Windows keeps it by itself the next time.
/// Then reopens capture on a fresh output object. An error means it needs a new display.
fn recover(layout: &Layout, cap: &mut Capture, g: &gpu::Gpu) -> Result<()> {
    let since = |t: i64| clock::us(clock::ticks() - t);
    let t0 = clock::ticks();
    let (mut gone, mut laid_out) = (None, None);
    loop {
        let attempt = (|| -> Result<()> {
            crate::desktop::attach_input()?;
            if !layout.holds()? {
                if laid_out.is_some_and(|t| since(t) < SETTLE_US) {
                    return Err(Error("Windows keeps changing the display layout".into()));
                }
                let r = layout.apply();
                laid_out = Some(clock::ticks());
                r?;
            }
            cap.reopen_on(gpu::find_output(g.luid, &layout.name()?, g.width, g.height)?)
        })();
        let Err(e) = attempt else { return Ok(()) };
        // Unplugged for half a second: it isn't coming back by itself.
        if crate::display::present(layout.target)? {
            gone = None;
        } else if since(*gone.get_or_insert(clock::ticks())) > 500e3 {
            return Err(Error("the virtual display was unplugged".into()));
        }
        if since(t0) > RECOVER_US {
            return Err(e);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// One log line per second while streaming.
fn report(win: &mut Window, start: &mut i64, session: &Session, cc: &Congestion, sh: &Shared) {
    let now = clock::ticks();
    let secs = clock::us(now - *start) / 1e6;
    if secs < 1.0 {
        return;
    }
    let avg = if win.frames > 0 {
        win.sent_after_present_us as f64 / win.frames as f64 / 1000.0
    } else {
        0.0
    };
    let (stats, outstanding) = session.with(|l| (l.stats(), l.outstanding(VIDEO)));
    log(format!(
        "{}: {:.0} fps {:.1}/{:.1} Mbps, {:.1} KB/frame, present→sent {avg:.2}ms avg {:.2} max, rtt {:.1}ms, resent {} dup {}, backlog {outstanding}, gated {} dormant {} pointer {} full {} idr {} cuts {} timeouts {}, input {}, audio {} peak {}%",
        session.channel().peer(),
        win.frames as f64 / secs,
        win.bytes as f64 * 8.0 / secs / 1e6,
        cc.mbps(),
        win.bytes as f64 / win.frames.max(1) as f64 / 1024.0,
        win.max_sent_after_present_us as f64 / 1000.0,
        stats.rtt_us as f64 / 1000.0,
        stats.resent,
        stats.duplicates,
        win.gated,
        win.dormant,
        win.pointer,
        win.full,
        win.idrs,
        win.cuts,
        win.timeouts,
        sh.input_events.swap(0, Ordering::Relaxed),
        sh.audio_chunks.swap(0, Ordering::Relaxed),
        sh.audio_peak.swap(0, Ordering::Relaxed) * 100 / 32767,
    ));
    *win = Window::default();
    *start = now;
}
