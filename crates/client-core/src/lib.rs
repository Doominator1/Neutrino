//! Neutrino client core: the session (transport, clock sync, control
//! channel, audio) behind a small C ABI for the macOS app (see
//! `include/neutrino.h`).
//!
//! Two threads:
//! - **net-rx** receives every datagram, feeds the stream transport and
//!   drives its repair timers, and handles the control and audio channels.
//! - **video** takes one whole frame at a time off the video channel and
//!   hands it to the app's frame callback, which decodes and presents it.
//!   When frames have queued up behind it and a complete keyframe is among
//!   them, it skips straight to that keyframe.
//!
//! Input, the clipboard, the microphone and the camera are sent straight
//! from the app's threads.

pub mod annexb;
pub mod audio;

use audio::AudioRing;
use core::ffi::{c_char, c_void, CStr};
use neutrino_proto::audio::{AudioChunk, MIC_MAX};
use neutrino_proto::channel::{Channel, Cipher};
use neutrino_proto::control::{
    decode, Bye, ByeReason, Hello, MaxBitrate, Ping, Pong, Reject, RejectReason, StreamConfig, Welcome,
    SILENCE_TIMEOUT_US,
};
use neutrino_proto::input::{InputEvent, KeyState, MouseButton, PadState, Scancode, JUMP, PADS};
use neutrino_proto::link::{Link, AUDIO, CONTROL, VIDEO};
use neutrino_proto::login::{Login, Started, ANSWER};
use neutrino_proto::session::Session;
use neutrino_proto::stream::{Ctl, VideoHeader, CLIPBOARD_MAX, VIDEO_HEADER_LEN};
use neutrino_proto::transfer::{self, Copied, Progress, Received, Source, State, Transfers};
use std::ffi::OsStr;
use std::os::fd::FromRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use neutrino_proto::{camera, now_us, ClockSync, Header, PacketType, MAX_PACKET};
use std::collections::VecDeque;
use std::ffi::CString;
use std::io::ErrorKind;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Clock pings, stats and config changes.
const TICK_US: u64 = 100_000;
/// Input waits this long at most for room on the control channel.
const INPUT_WAIT: Duration = Duration::from_millis(50);
/// A camera frame is only encoded with fewer chunks than this on their way:
/// about a tenth of a second of it.
const CAMERA_BACKLOG: u32 = 40;
const CLIPBOARD_WAIT: Duration = Duration::from_secs(1);
/// Clipboard transfers up to this size aren't worth a notice.
const QUIET_BYTES: u64 = 20_000_000;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NeutrinoConfig {
    pub width: u16,
    pub height: u16,
    pub refresh_hz: u16,
    pub hide_screen: u8,
    pub mute_host: u8,
    /// 0: dynamic, 65535: unlimited, otherwise Mbps.
    pub max_mbps: u16,
    pub minimize_all: u8,
    pub mic: u8,
    pub camera: u8,
}

impl From<NeutrinoConfig> for StreamConfig {
    fn from(c: NeutrinoConfig) -> Self {
        StreamConfig {
            width: c.width,
            height: c.height,
            refresh_hz: c.refresh_hz,
            hide_screen: c.hide_screen != 0,
            mute_host: c.mute_host != 0,
            max_bitrate: MaxBitrate::from_wire(c.max_mbps),
            minimize_all: c.minimize_all != 0,
            mic: c.mic != 0,
            camera: c.camera != 0,
        }
    }
}

impl From<StreamConfig> for NeutrinoConfig {
    fn from(c: StreamConfig) -> Self {
        NeutrinoConfig {
            width: c.width,
            height: c.height,
            refresh_hz: c.refresh_hz,
            hide_screen: c.hide_screen as u8,
            mute_host: c.mute_host as u8,
            max_mbps: c.max_bitrate.to_wire(),
            minimize_all: c.minimize_all as u8,
            mic: c.mic as u8,
            camera: c.camera as u8,
        }
    }
}

/// One access unit, valid only during the callback.
#[repr(C)]
pub struct NeutrinoFrame {
    /// Length-prefixed (4-byte big-endian) NAL units, without parameter sets.
    pub data: *const u8,
    pub len: usize,
    /// Parameter sets, present on IDR frames (null otherwise).
    pub vps: *const u8,
    pub vps_len: usize,
    pub sps: *const u8,
    pub sps_len: usize,
    pub pps: *const u8,
    pub pps_len: usize,
    pub frame_id: u32,
    pub idr: u8,
    /// 1 once the clock offset is known; the host timestamps below are 0
    /// until then.
    pub synced: u8,
    /// All µs on the client clock (`neutrino_now_us`).
    pub capture_us: u64,
    pub encode_start_us: u64,
    pub encode_end_us: u64,
    /// When the frame's last chunk arrived.
    pub rx_us: u64,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct NeutrinoStats {
    pub frames: u64,
    /// Frames dropped to catch up to a newer keyframe.
    pub frames_skipped: u64,
    /// Times the decoder lost its state and asked for an IDR.
    pub decoder_resets: u64,
    /// Chunks the host had to send again, and duplicates received.
    pub resent: u64,
    pub duplicates: u64,
    /// Lowest round trip in the clock window, µs (-1 = unknown).
    pub rtt_us: i64,
    /// Input event → injected on the host, µs, median of recent samples
    /// (-1 = unknown).
    pub input_us: i64,
    /// Input event → the first picture the host made after it, µs, median
    /// of recent samples; half a round trip before there are any (-1 =
    /// unknown). With the time from there to the screen, this is the whole
    /// way from a click to seeing it.
    pub picture_us: i64,
    pub input_messages: u64,
    /// How long sound is held now to even out its arrival, ms.
    pub sound_ms: u32,
}

/// One input event from the app. `kind`: 1 mouse move (`x`, `y` = dx, dy
/// device counts), 2 button (`button` 1..=5, `down`), 3 wheel (`y` vertical,
/// `x` horizontal, 1/120 notches), 4 key (`scancode` set-1 with 0xE0 prefix
/// for extended keys, `down`), 5 lock states (`down` Caps Lock, `button`
/// Num Lock, each 0 or 1).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NeutrinoInput {
    pub kind: u8,
    pub down: u8,
    pub button: u8,
    pub reserved: u8,
    pub scancode: u16,
    pub x: i16,
    pub y: i16,
}

/// A gamepad's whole state, as XInput has it: button bits, triggers 0..=255,
/// sticks positive up and right.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NeutrinoPad {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
}

const LATENCY_SAMPLES: usize = 16;

/// Sends input from whatever thread the app's input arrives on.
struct InputTx {
    session: Option<Arc<Session>>,
    held: KeyState,
    msg: Vec<u8>,
    latency: [u64; LATENCY_SAMPLES],
    latency_len: usize,
    latency_next: usize,
    messages: u64,
}

impl Default for InputTx {
    fn default() -> Self {
        Self {
            session: None,
            held: KeyState::default(),
            msg: Vec::with_capacity(512),
            latency: [0; LATENCY_SAMPLES],
            latency_len: 0,
            latency_next: 0,
            messages: 0,
        }
    }
}

impl InputTx {
    /// Returns the mouse movement in it that couldn't be sent.
    fn send(&mut self, events: &[InputEvent]) -> (i32, i32) {
        let Some(s) = &self.session else { return movement(events) };
        let mut lost = (0, 0);
        for chunk in events.chunks(64) {
            if Ctl::write_input(now_us(), chunk, &mut self.msg).is_ok()
                && s.send(CONTROL, &[&self.msg], INPUT_WAIT).is_ok()
            {
                self.messages += 1;
            } else {
                let (dx, dy) = movement(chunk);
                lost = (lost.0 + dx, lost.1 + dy);
            }
        }
        for e in events {
            self.held.apply(e);
        }
        lost
    }

    /// Key and button ups for everything held.
    fn release_all(&mut self) {
        let mut ups: Vec<InputEvent> = self
            .held
            .pressed_keys()
            .map(|scancode| InputEvent::Key {
                scancode,
                down: false,
            })
            .collect();
        ups.extend(self.held.pressed_buttons().map(|button| InputEvent::Button {
            button,
            down: false,
        }));
        if !ups.is_empty() {
            self.send(&ups);
        }
    }

    /// How long the input took to get there, µs.
    fn on_injected(&mut self, client_ts_us: u64, inject_us: u64, clock: &ClockSync) -> Option<u64> {
        let took = clock.host_to_client(inject_us)?.checked_sub(client_ts_us)?;
        self.latency[self.latency_next] = took;
        self.latency_next = (self.latency_next + 1) % LATENCY_SAMPLES;
        self.latency_len = (self.latency_len + 1).min(LATENCY_SAMPLES);
        Some(took)
    }

    fn median_latency(&self) -> i64 {
        if self.latency_len == 0 {
            return -1;
        }
        let mut v = self.latency;
        let v = &mut v[..self.latency_len];
        v.sort_unstable();
        v[v.len() / 2] as i64
    }
}

/// The pointer, drawn here instead of into the picture: where the host last
/// had it, plus the mouse movement that hadn't reached the host by then. It
/// moves at once, and every word from the host sets it exactly right, except
/// from before a jump that's still on its way there.
struct LocalPointer {
    cb: NeutrinoCallbacks,
    on: bool,
    size: (i32, i32),
    /// Every mouse movement sent, added up (wrapping).
    sent: (i32, i32),
    /// The hotspot, and what had been injected of `sent`.
    host: Option<((i32, i32), (i32, i32))>,
}

impl LocalPointer {
    fn set_on(&mut self, on: bool) {
        self.on = on;
        self.host = None;
        self.show();
    }

    fn input(&mut self, events: &[InputEvent]) {
        for e in events {
            self.count(e.movement());
            if let (InputEvent::MouseAt { x, y }, Some(_)) = (e, self.host) {
                let at = |v: u16, size: i32| (v as i64 * size as i64 >> 16) as i32;
                self.host = Some(((at(*x, self.size.0), at(*y, self.size.1)), self.sent));
            }
        }
        if self.host.is_some() {
            self.show();
        }
    }

    fn count(&mut self, (dx, dy): (i32, i32)) {
        self.sent = (self.sent.0.wrapping_add(dx), self.sent.1.wrapping_add(dy));
    }

    /// Movement that never went out: the host's next word says where it is.
    fn lost(&mut self, (dx, dy): (i32, i32)) {
        self.count((dx.wrapping_neg(), dy.wrapping_neg()));
        self.host = None;
        self.show();
    }

    fn host_at(&mut self, x: i32, y: i32, visible: bool, moved: (i32, i32)) {
        let jumping = self.sent.0.wrapping_sub(moved.0) > JUMP / 2;
        if self.on && !jumping {
            self.host = visible.then_some(((x, y), moved));
            self.show();
        }
    }

    fn at(&self) -> Option<(i32, i32)> {
        let ((x, y), moved) = self.host?;
        let ahead = (self.sent.0.wrapping_sub(moved.0), self.sent.1.wrapping_sub(moved.1));
        Some((
            x.saturating_add(ahead.0).clamp(0, (self.size.0 - 1).max(0)),
            y.saturating_add(ahead.1).clamp(0, (self.size.1 - 1).max(0)),
        ))
    }

    fn show(&self) {
        let (x, y) = self.at().unwrap_or_default();
        (self.cb.pointer)(self.cb.ctx, x, y, self.host.is_some() as u8);
    }
}

/// Pairs input with the first picture the host made after it. Both arrive
/// here with the host's times, in either order.
#[derive(Default)]
struct Reaction {
    /// Injected (host clock), with how long it took to get there, µs.
    waiting: VecDeque<(u64, u64)>,
    /// When the latest pictures were made (host clock).
    pictures: VecDeque<u64>,
    took: VecDeque<u64>,
}

impl Reaction {
    const KEPT: usize = 64;
    /// Input with no picture for this long changed nothing on screen.
    const NOTHING_US: u64 = 100_000;

    fn injected(&mut self, inject_us: u64, way_us: u64) {
        match self.pictures.iter().find(|p| **p > inject_us) {
            Some(&p) => self.sample(p - inject_us, way_us),
            None => keep(&mut self.waiting, (inject_us, way_us), Self::KEPT),
        }
    }

    fn picture(&mut self, at_us: u64) {
        while let Some(&(inject_us, way_us)) = self.waiting.front().filter(|w| w.0 < at_us) {
            self.waiting.pop_front();
            self.sample(at_us - inject_us, way_us);
        }
        keep(&mut self.pictures, at_us, Self::KEPT);
    }

    fn sample(&mut self, wait_us: u64, way_us: u64) {
        if wait_us <= Self::NOTHING_US {
            keep(&mut self.took, way_us + wait_us, Self::KEPT);
        }
    }

    fn median(&self) -> Option<i64> {
        let mut v: Vec<u64> = self.took.iter().copied().collect();
        v.sort_unstable();
        v.get(v.len() / 2).map(|t| *t as i64)
    }
}

fn keep<T>(q: &mut VecDeque<T>, v: T, most: usize) {
    if q.len() == most {
        q.pop_front();
    }
    q.push_back(v);
}

/// The mouse movement in `events`, added up.
fn movement(events: &[InputEvent]) -> (i32, i32) {
    events.iter().map(InputEvent::movement).fold((0, 0), |(x, y), (dx, dy)| (x.wrapping_add(dx), y.wrapping_add(dy)))
}

fn to_event(i: &NeutrinoInput) -> Option<InputEvent> {
    Some(match i.kind {
        1 => InputEvent::MouseRel { dx: i.x, dy: i.y },
        6 => InputEvent::MouseAt { x: i.x as u16, y: i.y as u16 },
        2 => InputEvent::Button {
            button: match i.button {
                1 => MouseButton::Left,
                2 => MouseButton::Right,
                3 => MouseButton::Middle,
                4 => MouseButton::X1,
                5 => MouseButton::X2,
                _ => return None,
            },
            down: i.down != 0,
        },
        3 => InputEvent::Wheel { v: i.y, h: i.x },
        4 => InputEvent::Key {
            scancode: Scancode::from_raw(i.scancode).ok()?,
            down: i.down != 0,
        },
        5 => InputEvent::Locks {
            caps: i.down != 0,
            num: i.button != 0,
        },
        _ => return None,
    })
}

pub const NEUTRINO_CONNECTED: i32 = 1;
pub const NEUTRINO_DISCONNECTED: i32 = 2;
pub const NEUTRINO_ERROR: i32 = 3;
/// The stream now runs a new config (after `neutrino_reconfigure`).
pub const NEUTRINO_RECONFIGURED: i32 = 4;
/// Something the host can't do; the message says what, for the user.
pub const NEUTRINO_NOTICE: i32 = 5;
/// An app on the host started or stopped using the microphone or camera:
/// only send them in between.
pub const NEUTRINO_MIC_WANTED: i32 = 6;
pub const NEUTRINO_MIC_UNWANTED: i32 = 7;
pub const NEUTRINO_CAMERA_WANTED: i32 = 8;
pub const NEUTRINO_CAMERA_UNWANTED: i32 = 9;
/// Errors about the password: none was given, it's wrong, or the host asks
/// for none while one was given.
pub const NEUTRINO_PASSWORD_NEEDED: i32 = 10;
pub const NEUTRINO_PASSWORD_WRONG: i32 = 11;
pub const NEUTRINO_NO_PASSWORD: i32 = 12;

/// Returns 1 once the frame is decoded, 0 if the decoder couldn't use it
/// (the stream then restarts from an IDR).
pub type FrameFn = extern "C" fn(ctx: *mut c_void, frame: *const NeutrinoFrame) -> u8;
/// UTF-8 text the host put on its clipboard (`\n` line endings), valid only
/// during the call.
pub type ClipboardFn = extern "C" fn(ctx: *mut c_void, text: *const u8, len: usize);
/// A PNG the host put on its clipboard, valid only during the call.
pub type ClipboardImageFn = extern "C" fn(ctx: *mut c_void, png: *const u8, len: usize);
/// Files and folders the host put on its clipboard: `count` paths of copies
/// here, valid only during the call. They stay until two later copies.
pub type ClipboardFilesFn = extern "C" fn(ctx: *mut c_void, paths: *const *const c_char, count: usize);
/// How hard gamepad `index` shakes from now on: its strong and weak motor,
/// 0 for still.
pub type RumbleFn = extern "C" fn(ctx: *mut c_void, index: u8, strong: u8, weak: u8);
/// What the pointer looks like: `width`×`height` premultiplied BGRA, valid
/// only during the call.
pub type PointerShapeFn =
    extern "C" fn(ctx: *mut c_void, bgra: *const u8, width: u16, height: u16, hot_x: u16, hot_y: u16);
/// Where the pointer's hotspot is in the picture, stream pixels; hidden with
/// `visible` 0. Comes from the thread that sent the input or a client one,
/// never two at once.
pub type PointerFn = extern "C" fn(ctx: *mut c_void, x: i32, y: i32, visible: u8);
/// `config` is set for CONNECTED and RECONFIGURED (the stream the host
/// actually sends).
pub type EventFn =
    extern "C" fn(ctx: *mut c_void, kind: i32, config: *const NeutrinoConfig, msg: *const c_char);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct NeutrinoCallbacks {
    pub frame: FrameFn,
    pub event: EventFn,
    pub clipboard: ClipboardFn,
    pub clipboard_image: ClipboardImageFn,
    pub clipboard_files: ClipboardFilesFn,
    pub rumble: RumbleFn,
    pub pointer_shape: PointerShapeFn,
    pub pointer: PointerFn,
    pub ctx: *mut c_void,
}
// The app promises its callbacks and ctx are safe to call from our threads.
unsafe impl Send for NeutrinoCallbacks {}
unsafe impl Sync for NeutrinoCallbacks {}

impl NeutrinoCallbacks {
    fn event(&self, kind: i32, config: Option<StreamConfig>, msg: &str) {
        let msg = CString::new(msg.replace('\0', " ")).unwrap_or_default();
        let cfg = config.map(NeutrinoConfig::from);
        let cfg_ptr = cfg.as_ref().map_or(core::ptr::null(), |c| c as *const _);
        (self.event)(self.ctx, kind, cfg_ptr, msg.as_ptr());
    }
}

pub struct NeutrinoClient {
    stop: Arc<AtomicBool>,
    stats: Arc<Mutex<NeutrinoStats>>,
    input: Arc<Mutex<InputTx>>,
    session: Arc<Mutex<Option<Arc<Session>>>>,
    want: Arc<Mutex<Want>>,
    audio: Arc<AudioRing>,
    picture_ms: Arc<AtomicU32>,
    /// Camera and microphone buffers for the host, ms.
    host_buffers: Arc<Mutex<(u16, u16)>>,
    pointer: Arc<Mutex<LocalPointer>>,
    /// While connected.
    transfers: Arc<Mutex<Option<Transfers>>>,
    thread: Option<JoinHandle<()>>,
}

/// Fills `left` and `right` (`frames` each, 48 kHz) with the host's audio,
/// or silence while buffering. Call from the audio output's realtime
/// callback: it never blocks.
///
/// # Safety
/// `client` must be live; `left` and `right` must hold `frames` floats.
#[no_mangle]
pub unsafe extern "C" fn neutrino_audio_read(
    client: *const NeutrinoClient,
    left: *mut f32,
    right: *mut f32,
    frames: usize,
) {
    if client.is_null() || left.is_null() || right.is_null() {
        return;
    }
    let (l, r) = unsafe {
        (
            core::slice::from_raw_parts_mut(left, frames),
            core::slice::from_raw_parts_mut(right, frames),
        )
    };
    unsafe { &*client }.audio.read(l, r, now_us());
}

/// How long each side holds what the other sends to even out its arrival, ms:
/// here the host's video and audio, on the host this client's camera and
/// microphone. 0, the default, shows pictures as they come and holds sound
/// for as long as it lately needed. Any thread, any time.
///
/// # Safety
/// `client` must be live.
#[no_mangle]
pub unsafe extern "C" fn neutrino_set_buffers(
    client: *const NeutrinoClient,
    client_video_ms: u16,
    client_audio_ms: u16,
    host_video_ms: u16,
    host_audio_ms: u16,
) {
    if client.is_null() {
        return;
    }
    let c = unsafe { &*client };
    c.picture_ms.store(client_video_ms as u32, Ordering::Relaxed);
    c.audio.set_delay(client_audio_ms as u32);
    *c.host_buffers.lock().unwrap() = (host_video_ms, host_audio_ms);
}

/// Whether the app draws the pointer itself, from the `pointer` callbacks,
/// so it moves without waiting for the host's picture. Off by default. Any
/// thread, any time.
///
/// # Safety
/// `client` must be live.
#[no_mangle]
pub unsafe extern "C" fn neutrino_set_local_pointer(client: *const NeutrinoClient, on: u8) {
    if client.is_null() {
        return;
    }
    let mut p = unsafe { &*client }.pointer.lock().unwrap();
    if p.on != (on != 0) {
        p.set_on(on != 0);
    }
}

/// The stream config the app wants, and which change of it this is.
#[derive(Clone, Copy)]
struct Want {
    request: u16,
    config: StreamConfig,
}

/// Changes the stream config without reconnecting: the host swaps its
/// display, capture and encoder inside the session, the last frame stays up
/// until the new stream's first, and `RECONFIGURED` reports the result. Any
/// thread, any time (also while still connecting).
///
/// # Safety
/// `client` must be live.
#[no_mangle]
pub unsafe extern "C" fn neutrino_reconfigure(client: *const NeutrinoClient, config: NeutrinoConfig) {
    if client.is_null() {
        return;
    }
    let mut w = unsafe { &*client }.want.lock().unwrap();
    w.request = w.request.wrapping_add(1);
    w.config = config.into();
}

/// One thing copied: a file or folder at `path`, or an open file as `fd`
/// (`path` null; the client closes it) called `name`.
#[repr(C)]
pub struct NeutrinoFile {
    pub path: *const c_char,
    pub name: *const c_char,
    pub fd: i32,
}

/// Images and files between the clipboards, as the app hears of them.
struct ClipboardEvents(NeutrinoCallbacks);

impl transfer::Events for ClipboardEvents {
    fn received(&self, what: Received) {
        let cb = &self.0;
        match what {
            Received::Image(png) => (cb.clipboard_image)(cb.ctx, png.as_ptr(), png.len()),
            Received::Files(paths) => {
                let paths: Vec<CString> =
                    paths.into_iter().filter_map(|p| CString::new(p.into_os_string().into_vec()).ok()).collect();
                let paths: Vec<*const c_char> = paths.iter().map(|p| p.as_ptr()).collect();
                (cb.clipboard_files)(cb.ctx, paths.as_ptr(), paths.len());
            }
        }
    }

    fn progress(&self, p: Progress) {
        let what = if p.image { "image" } else { "files" };
        let text = match (p.state, p.sending) {
            (State::Moving { bytes }, sending) => {
                let percent = bytes * 100 / p.total.max(1);
                let way = if sending { "Copying to the host" } else { "Copying from the host" };
                format!("{way}: {percent}% of {} MB", p.total.div_ceil(1_000_000))
            }
            (State::Done, true) => format!("The {what} can be pasted on the host"),
            (State::Done, false) => format!("The host's {what} can be pasted here"),
            (State::TooBig, _) => "Too big to copy to the host (at most 1 GB)".into(),
            (State::Failed, true) => format!("Couldn't copy the {what} to the host"),
            (State::Failed, false) => format!("Couldn't copy the host's {what}"),
        };
        // Small ones are simply there.
        if p.total > QUIET_BYTES || p.state == State::Failed {
            self.0.event(NEUTRINO_NOTICE, None, &text);
        }
    }
}

/// # Safety
/// `client` must be null or live.
unsafe fn copied(client: *const NeutrinoClient, what: Copied) {
    if let Some(c) = unsafe { client.as_ref() } {
        if let Some(t) = &*c.transfers.lock().unwrap() {
            t.copied(what);
        }
    }
}

/// Puts a PNG on the host's clipboard. Any thread; returns at once.
///
/// # Safety
/// `client` must be live; `png` must point to `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn neutrino_set_clipboard_image(client: *const NeutrinoClient, png: *const u8, len: usize) {
    if !png.is_null() {
        unsafe { copied(client, Copied::Image(core::slice::from_raw_parts(png, len).to_vec())) };
    }
}

/// Puts files and folders on the host's clipboard. Any thread; returns at
/// once.
///
/// # Safety
/// `client` must be live; `files` must point to `count` items with valid
/// strings.
#[no_mangle]
pub unsafe extern "C" fn neutrino_set_clipboard_files(
    client: *const NeutrinoClient,
    files: *const NeutrinoFile,
    count: usize,
) {
    if files.is_null() {
        return;
    }
    let source = |f: &NeutrinoFile| unsafe {
        if f.path.is_null() {
            let name = CStr::from_ptr(f.name).to_string_lossy().into_owned();
            Source::Open { name, file: std::fs::File::from_raw_fd(f.fd) }
        } else {
            Source::Path(OsStr::from_bytes(CStr::from_ptr(f.path).to_bytes()).into())
        }
    };
    let files = unsafe { core::slice::from_raw_parts(files, count) }.iter().map(source).collect();
    unsafe { copied(client, Copied::Files(files)) };
}

/// Puts `text` (UTF-8, `\n` line endings) on the host's clipboard. Any
/// thread; dropped before the session is established.
///
/// # Safety
/// `client` must be live; `text` must point to `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn neutrino_set_clipboard(client: *const NeutrinoClient, text: *const u8, len: usize) {
    if client.is_null() || text.is_null() || len > CLIPBOARD_MAX {
        return;
    }
    let Ok(s) = core::str::from_utf8(unsafe { core::slice::from_raw_parts(text, len) }) else {
        return;
    };
    let client = unsafe { &*client };
    let Some(session) = client.session.lock().unwrap().clone() else {
        return;
    };
    if let Some(t) = &*client.transfers.lock().unwrap() {
        t.superseded();
    }
    let mut msg = Vec::with_capacity(len + 1);
    Ctl::Clipboard(s).write(&mut msg);
    let _ = session.send(CONTROL, &[&msg], CLIPBOARD_WAIT);
}

/// Sends input events to the host right away, reliably and in order. Safe
/// to call from any thread. Events before the session is established are
/// dropped.
///
/// # Safety
/// `client` must be live; `events` must point to `count` items.
#[no_mangle]
pub unsafe extern "C" fn neutrino_send_input(client: *const NeutrinoClient, events: *const NeutrinoInput, count: usize) {
    if client.is_null() || events.is_null() || count == 0 {
        return;
    }
    let raw = unsafe { core::slice::from_raw_parts(events, count) };
    let evs: Vec<InputEvent> = raw.iter().filter_map(to_event).collect();
    let c = unsafe { &*client };
    // The pointer here first: it doesn't wait for the network.
    if movement(&evs) != (0, 0) {
        c.pointer.lock().unwrap().input(&evs);
    }
    let lost = c.input.lock().unwrap().send(&evs);
    if lost != (0, 0) {
        c.pointer.lock().unwrap().lost(lost);
    }
}

/// Gamepad `index` (0..=3) changed: its state, or null once it's gone. Only
/// send changes. Any thread.
///
/// # Safety
/// `client` must be live; `state` must be null or point to a `NeutrinoPad`.
#[no_mangle]
pub unsafe extern "C" fn neutrino_send_pad(client: *const NeutrinoClient, index: u8, state: *const NeutrinoPad) {
    if client.is_null() || index as usize >= PADS {
        return;
    }
    let event = match unsafe { state.as_ref() } {
        Some(p) => InputEvent::Pad {
            index,
            state: PadState {
                buttons: p.buttons,
                left_trigger: p.left_trigger,
                right_trigger: p.right_trigger,
                left_x: p.left_x,
                left_y: p.left_y,
                right_x: p.right_x,
                right_y: p.right_y,
            },
        },
        None => InputEvent::PadGone { index },
    };
    unsafe { &*client }.input.lock().unwrap().send(&[event]);
}

/// The microphone's next samples: 48 kHz mono. Never blocks; dropped while
/// the link can't take them. Send them while NEUTRINO_MIC_WANTED holds.
///
/// # Safety
/// `client` must be live; `samples` must point to `count` items.
#[no_mangle]
pub unsafe extern "C" fn neutrino_send_mic(client: *const NeutrinoClient, samples: *const i16, count: usize) {
    if client.is_null() || samples.is_null() {
        return;
    }
    let Some(session) = unsafe { &*client }.session.lock().unwrap().clone() else {
        return;
    };
    let samples = unsafe { core::slice::from_raw_parts(samples, count) };
    let mut msg = Vec::with_capacity(MIC_MAX * 2);
    for part in samples.chunks(MIC_MAX) {
        msg.clear();
        msg.extend(part.iter().flat_map(|s| s.to_le_bytes()));
        let _ = session.try_send(AUDIO, &[&msg]);
    }
}

/// Whether to encode the camera's next frame: 0 while earlier ones are
/// still on their way (or there's no session), so they never pile up.
///
/// # Safety
/// `client` must be live.
#[no_mangle]
pub unsafe extern "C" fn neutrino_camera_ready(client: *const NeutrinoClient) -> u8 {
    if client.is_null() {
        return 0;
    }
    match &*unsafe { &*client }.session.lock().unwrap() {
        Some(s) => (s.with(|l| l.outstanding(VIDEO)) < CAMERA_BACKLOG) as u8,
        None => 0,
    }
}

/// The camera's next frame: one H.264 access unit, 1280×720, Annex-B, with
/// the parameter sets on every IDR. Returns 0 if it couldn't be sent: the
/// next one must be an IDR. Send them once the stream's config has
/// `camera`.
///
/// # Safety
/// `client` must be live; `data` must point to `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn neutrino_send_camera(client: *const NeutrinoClient, data: *const u8, len: usize) -> u8 {
    if client.is_null() || data.is_null() {
        return 0;
    }
    let c = unsafe { &*client };
    let Some(session) = c.session.lock().unwrap().clone() else {
        return 0;
    };
    let data = unsafe { core::slice::from_raw_parts(data, len) };
    let held = c.host_buffers.lock().unwrap().0 > 0;
    let stamp = held.then(|| camera::stamp(now_us()));
    session.try_send(VIDEO, &[data, stamp.as_ref().map_or(&[], |s| s)]).is_ok() as u8
}

/// Releases every key and button the host holds for us (capture released).
///
/// # Safety
/// `client` must be live.
#[no_mangle]
pub unsafe extern "C" fn neutrino_release_all(client: *const NeutrinoClient) {
    if client.is_null() {
        return;
    }
    unsafe { &*client }.input.lock().unwrap().release_all();
}

/// Monotonic µs; the clock every timestamp in `NeutrinoFrame` uses.
#[no_mangle]
pub extern "C" fn neutrino_now_us() -> u64 {
    now_us()
}

/// Asks the host whether it takes `password`, or with null, whether it takes
/// us without one. Starts no session. Blocks up to a few seconds. Returns 0
/// if so, or the event `neutrino_connect` would fail with, its message in
/// `msg`.
///
/// # Safety
/// `host` must be a valid NUL-terminated string, `password` one or null, and
/// `msg` have room for `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn neutrino_check(
    host: *const c_char,
    port: u16,
    password: *const c_char,
    msg: *mut c_char,
    len: usize,
) -> i32 {
    let text = |p: *const c_char| (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned());
    let Err(e) = check(&text(host).unwrap_or_default(), port, text(password).as_deref()) else {
        return 0;
    };
    if len > 0 {
        let mut n = e.why.len().min(len - 1);
        while !e.why.is_char_boundary(n) {
            n -= 1;
        }
        unsafe {
            core::ptr::copy_nonoverlapping(e.why.as_ptr(), msg.cast(), n);
            *msg.add(n) = 0;
        }
    }
    e.event
}

/// Starts connecting in the background. Events, frames and the pointer
/// arrive on the client's own threads. Files the host copies are kept in
/// `clipboard_dir`. Without a password (null) the connection isn't encrypted.
/// Returns null only for invalid arguments.
///
/// # Safety
/// `host` and `clipboard_dir` must be valid NUL-terminated strings, `password`
/// one or null. `callbacks.ctx` must stay valid until `neutrino_disconnect` returns.
#[no_mangle]
pub unsafe extern "C" fn neutrino_connect(
    host: *const c_char,
    port: u16,
    password: *const c_char,
    config: NeutrinoConfig,
    clipboard_dir: *const c_char,
    callbacks: NeutrinoCallbacks,
) -> *mut NeutrinoClient {
    if host.is_null() || clipboard_dir.is_null() {
        return core::ptr::null_mut();
    }
    let clipboard_dir = OsStr::from_bytes(unsafe { CStr::from_ptr(clipboard_dir) }.to_bytes()).into();
    let host = unsafe { CStr::from_ptr(host) }.to_string_lossy().into_owned();
    let password =
        (!password.is_null()).then(|| unsafe { CStr::from_ptr(password) }.to_string_lossy().into_owned());
    let client = NeutrinoClient {
        stop: Arc::new(AtomicBool::new(false)),
        stats: Arc::new(Mutex::new(NeutrinoStats {
            rtt_us: -1,
            input_us: -1,
            picture_us: -1,
            ..Default::default()
        })),
        input: Arc::new(Mutex::new(InputTx::default())),
        session: Arc::new(Mutex::new(None)),
        want: Arc::new(Mutex::new(Want {
            request: 0,
            config: config.into(),
        })),
        audio: Arc::new(AudioRing::default()),
        picture_ms: Arc::default(),
        host_buffers: Arc::default(),
        pointer: Arc::new(Mutex::new(LocalPointer {
            cb: callbacks,
            on: false,
            size: (0, 0),
            sent: (0, 0),
            host: None,
        })),
        transfers: Arc::default(),
        thread: None,
    };
    let sh = Shared {
        stop: Arc::clone(&client.stop),
        stats: Arc::clone(&client.stats),
        input: Arc::clone(&client.input),
        session: Arc::clone(&client.session),
        want: Arc::clone(&client.want),
        audio: Arc::clone(&client.audio),
        picture_ms: Arc::clone(&client.picture_ms),
        host_buffers: Arc::clone(&client.host_buffers),
        pointer: Arc::clone(&client.pointer),
        transfers: Arc::clone(&client.transfers),
        clipboard_dir,
        reaction: Arc::default(),
    };
    let thread = std::thread::Builder::new()
        .name("net-rx".into())
        .spawn(move || {
            raise_priority();
            if let Err(e) = run(&host, port, password.as_deref(), callbacks, &sh) {
                callbacks.event(e.event, None, &e.why);
            }
        })
        .ok();
    Box::into_raw(Box::new(NeutrinoClient { thread, ..client }))
}

/// Sends BYE, stops the threads and frees the client. No callbacks run
/// after this returns.
///
/// # Safety
/// `client` must come from `neutrino_connect` and not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn neutrino_disconnect(client: *mut NeutrinoClient) {
    if client.is_null() {
        return;
    }
    let mut c = unsafe { Box::from_raw(client) };
    c.stop.store(true, Ordering::Relaxed);
    if let Some(t) = c.thread.take() {
        let _ = t.join();
    }
}

/// # Safety
/// `client` must be live; `out` must be writable.
#[no_mangle]
pub unsafe extern "C" fn neutrino_get_stats(client: *const NeutrinoClient, out: *mut NeutrinoStats) {
    if client.is_null() || out.is_null() {
        return;
    }
    let s = *unsafe { &*client }.stats.lock().unwrap();
    unsafe { *out = s };
}

/// The receive and video threads do the latency-critical work: ask for
/// user-interactive QoS so they aren't parked on an efficiency core.
fn raise_priority() {
    #[cfg(target_os = "macos")]
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
    // The calling thread (Linux: a task), at Android's urgent-display level.
    #[cfg(target_os = "android")]
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, -8);
    }
}

fn socket() -> Result<UdpSocket, String> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).map_err(|e| format!("socket: {e}"))?;
    // Room for a keyframe burst while the receive thread is busy.
    let _ = s.set_recv_buffer_size(8 << 20);
    let any: SocketAddr = ([0, 0, 0, 0], 0).into();
    s.bind(&any.into()).map_err(|e| format!("bind: {e}"))?;
    Ok(s.into())
}

/// What net-rx shares with the app's threads.
struct Shared {
    stop: Arc<AtomicBool>,
    stats: Arc<Mutex<NeutrinoStats>>,
    input: Arc<Mutex<InputTx>>,
    session: Arc<Mutex<Option<Arc<Session>>>>,
    want: Arc<Mutex<Want>>,
    audio: Arc<AudioRing>,
    picture_ms: Arc<AtomicU32>,
    host_buffers: Arc<Mutex<(u16, u16)>>,
    pointer: Arc<Mutex<LocalPointer>>,
    transfers: Arc<Mutex<Option<Transfers>>>,
    clipboard_dir: PathBuf,
    reaction: Arc<Mutex<Reaction>>,
}

/// Counters the video thread keeps.
#[derive(Default)]
struct VideoCounts {
    frames: u64,
    skipped: u64,
    resets: u64,
}

/// Why a session didn't start or ended: the event the app gets.
struct Failed {
    event: i32,
    why: String,
}

impl<T: Into<String>> From<T> for Failed {
    fn from(why: T) -> Self {
        Failed { event: NEUTRINO_ERROR, why: why.into() }
    }
}

fn password_needed() -> Failed {
    Failed { event: NEUTRINO_PASSWORD_NEEDED, why: "Enter the host's password.".into() }
}

fn refused(body: &[u8]) -> Failed {
    match decode::<Reject>(body).map(|r| r.reason) {
        Ok(RejectReason::PasswordNeeded) => password_needed(),
        Ok(RejectReason::NoPassword) => Failed {
            event: NEUTRINO_NO_PASSWORD,
            why: "The host no longer asks for a password, so the connection wouldn't be encrypted. To connect \
                  anyway, remove it from your saved hosts first."
                .into(),
        },
        Ok(RejectReason::NotSetUp) => "The host has no password yet. Choose one on it first.".into(),
        Ok(RejectReason::TooManyTries) => "Too many wrong passwords. Try again in a minute.".into(),
        Ok(RejectReason::BadConfig) | Err(_) => "The host can't stream with these settings.".into(),
    }
}

/// The next datagram from the host within the socket's timeout.
fn receive<'a>(
    sock: &UdpSocket,
    peer: SocketAddr,
    channel: &Channel,
    buf: &'a mut [u8],
) -> Option<(Header, &'a [u8])> {
    let (n, from) = sock.recv_from(buf).ok()?;
    if from != peer {
        return None;
    }
    channel.open(&mut buf[..n]).ok()
}

/// A socket, and the host's address.
fn reach(host: &str, port: u16) -> Result<(UdpSocket, SocketAddr), Failed> {
    let peer = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("resolving {host}: {e}"))?
        .find(|a| a.is_ipv4())
        .ok_or_else(|| format!("{host} has no IPv4 address"))?;
    let sock = socket()?;
    sock.set_read_timeout(Some(Duration::from_millis(100)))
        .map_err(|e| e.to_string())?;
    Ok((sock, peer))
}

fn way(sock: &UdpSocket, peer: SocketAddr, cipher: Option<Cipher>) -> Result<Channel, Failed> {
    Ok(Channel::new(sock.try_clone().map_err(|e| e.to_string())?, peer, cipher))
}

fn silent(peer: SocketAddr) -> Failed {
    format!("No answer from {peer}. Is Neutrino running on the host, and can it be reached on UDP {}?", peer.port()).into()
}

/// START every 100ms until the ANSWER, which only makes sense of the right
/// password. None once `stop` is set.
fn log_in(
    sock: &UdpSocket,
    peer: SocketAddr,
    password: &str,
    stop: &AtomicBool,
) -> Result<Option<(Cipher, Login)>, Failed> {
    let (login, start) = Started::new(password).ok_or("That password can't be used.")?;
    let plain = way(sock, peer, None)?;
    let mut buf = [0u8; MAX_PACKET];
    let t0 = now_us();
    let mut asked = 0;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let now = now_us();
        if now - t0 > 3_000_000 {
            return Err(silent(peer));
        }
        if now - asked >= 100_000 {
            asked = now;
            plain.say(0, &start);
        }
        let Some((h, body)) = receive(sock, peer, &plain, &mut buf) else {
            continue;
        };
        match h.ty {
            PacketType::Reject => return Err(refused(body)),
            PacketType::Login => {
                let Some(answer) = decode::<Login>(body).ok().filter(|l| l.step == ANSWER) else {
                    continue;
                };
                return login.finish(&answer.data).map(Some).ok_or_else(|| Failed {
                    event: NEUTRINO_PASSWORD_WRONG,
                    why: "Wrong password.".into(),
                });
            }
            _ => {}
        }
    }
}

/// Whether the host takes `password`, or takes us without one.
fn check(host: &str, port: u16, password: Option<&str>) -> Result<(), Failed> {
    let (sock, peer) = reach(host, port)?;
    // Without one, the host's answer to any login says whether it wants one.
    let r = log_in(&sock, peer, password.unwrap_or_default(), &AtomicBool::new(false));
    match (r, password) {
        (Ok(_), Some(_)) => Ok(()),
        (Ok(_) | Err(Failed { event: NEUTRINO_PASSWORD_WRONG, .. }), None) => Err(password_needed()),
        (Err(Failed { event: NEUTRINO_NO_PASSWORD, .. }), None) => Ok(()),
        (Err(e), _) => Err(e),
    }
}

fn run(host: &str, port: u16, password: Option<&str>, cb: NeutrinoCallbacks, sh: &Shared) -> Result<(), Failed> {
    sh.want
        .lock()
        .unwrap()
        .config
        .validate()
        .map_err(|e| format!("config: {e}"))?;
    let t0 = now_us();
    let (sock, peer) = reach(host, port)?;
    let mut buf = [0u8; MAX_PACKET];
    let plain = way(&sock, peer, None)?;
    // With a password, nothing unsealed counts once logged in.
    let (cipher, finish) = match password {
        None => (None, None),
        Some(password) => match log_in(&sock, peer, password, &sh.stop)? {
            Some((cipher, finish)) => (Some(cipher), Some(finish)),
            None => return Ok(()),
        },
    };
    let channel = Arc::new(way(&sock, peer, cipher)?);

    // Connect: HELLO every 100ms until WELCOME. The host answers each one
    // with SETUP while it sets the stream up (a virtual display can take
    // seconds on a slow CPU), so the wait is as long as it keeps answering.
    let asked = now_us();
    let mut answered: Option<u64> = None;
    let (id, actual) = loop {
        if sh.stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let now = now_us();
        match answered {
            None if now - asked > 3_000_000 => return Err(silent(peer)),
            Some(at) if now - at > SILENCE_TIMEOUT_US => {
                return Err("The host stopped answering while it was setting up the stream.".into());
            }
            Some(_) if now - asked > 30_000_000 => {
                return Err("The host took over 30 seconds to set up the stream.".into());
            }
            _ => {}
        }
        let want = *sh.want.lock().unwrap();
        if let (Some(finish), None) = (&finish, answered) {
            plain.say(0, finish);
        }
        channel.say(0, &Hello { request: want.request, config: want.config });
        let deadline = now_us() + 100_000;
        let mut got = None;
        while now_us() < deadline {
            let Some((h, body)) = receive(&sock, peer, &channel, &mut buf) else {
                continue;
            };
            match h.ty {
                PacketType::Welcome => {
                    if let Ok(w) = decode::<Welcome>(body) {
                        if w.request == want.request {
                            got = Some((h.session, w.config));
                            break;
                        }
                    }
                }
                PacketType::Setup => answered = Some(now_us()),
                PacketType::Bye => {
                    if let Ok(b) = decode::<Bye>(body) {
                        return Err(format!("The host ended the session: {}.", b.reason.describe()).into());
                    }
                }
                PacketType::Reject => return Err(refused(body)),
                _ => {}
            }
        }
        if let Some(g) = got {
            break g;
        }
    };
    let session = Arc::new(Session::new(Arc::clone(&channel), id));
    sh.input.lock().unwrap().session = Some(Arc::clone(&session));
    *sh.session.lock().unwrap() = Some(Arc::clone(&session));
    sh.pointer.lock().unwrap().size = (actual.width as i32, actual.height as i32);
    *sh.transfers.lock().unwrap() =
        Transfers::start(Arc::clone(&session), sh.clipboard_dir.clone(), ClipboardEvents(cb)).ok();
    cb.event(
        NEUTRINO_CONNECTED,
        Some(actual),
        &format!("connected in {:.0}ms", (now_us() - t0) as f64 / 1000.0),
    );

    let clock = Arc::new(Mutex::new(ClockSync::new()));
    let video_stop = Arc::new(AtomicBool::new(false));
    let counts = Arc::new(Mutex::new(VideoCounts::default()));
    let video = {
        let (session, clock, stop, counts, hold, reaction) = (
            Arc::clone(&session),
            Arc::clone(&clock),
            Arc::clone(&video_stop),
            Arc::clone(&counts),
            Arc::clone(&sh.picture_ms),
            Arc::clone(&sh.reaction),
        );
        std::thread::Builder::new()
            .name("video".into())
            .spawn(move || {
                raise_priority();
                video_loop(&session, &clock, &stop, &counts, &hold, &reaction, cb)
            })
            .map_err(|e| format!("spawning video: {e}"))?
    };

    sock.set_read_timeout(Some(Duration::from_millis(5)))
        .map_err(|e| e.to_string())?;
    let mut msg = Vec::with_capacity(64 << 10);
    let mut last_tick = 0u64;
    let mut last_heard = now_us();
    // The request the stream currently runs.
    let mut running = sh.want.lock().unwrap().request;
    // The buffers the host has.
    let mut buffers = (0, 0);
    let mut local_pointer = false;

    let result = loop {
        if sh.stop.load(Ordering::Relaxed) {
            break Ok(());
        }
        let now = now_us();
        if now - last_heard > SILENCE_TIMEOUT_US {
            break Err("Lost the connection: nothing arrived from the host for 10 seconds.".to_string());
        }
        if now - last_tick >= TICK_US {
            last_tick = now;
            channel.say(id, &Ping { client_ts_us: now });
            let mut st = sh.stats.lock().unwrap();
            let c = counts.lock().unwrap();
            let l = session.with(|l| l.stats());
            st.frames = c.frames;
            st.frames_skipped = c.skipped;
            st.decoder_resets = c.resets;
            st.resent = l.resent;
            st.duplicates = l.duplicates;
            st.rtt_us = clock.lock().unwrap().rtt_us().map_or(-1, |v| v as i64);
            let tx = sh.input.lock().unwrap();
            st.sound_ms = sh.audio.delay_ms();
            st.input_us = tx.median_latency();
            let half_way = if st.rtt_us < 0 { -1 } else { st.rtt_us / 2 };
            st.picture_us = sh.reaction.lock().unwrap().median().unwrap_or(half_way);
            st.input_messages = tx.messages;
            drop((st, c, tx));
            let wanted = *sh.host_buffers.lock().unwrap();
            if wanted != buffers {
                let (camera_ms, mic_ms) = wanted;
                Ctl::Buffers { camera_ms, mic_ms }.write(&mut msg);
                if session.try_send(CONTROL, &[&msg]).is_ok() {
                    buffers = wanted;
                }
            }
            let wanted = sh.pointer.lock().unwrap().on;
            if wanted != local_pointer {
                Ctl::LocalPointer(wanted).write(&mut msg);
                if session.try_send(CONTROL, &[&msg]).is_ok() {
                    local_pointer = wanted;
                }
            }
            let want = *sh.want.lock().unwrap();
            if want.request != running {
                channel.say(id, &Hello { request: want.request, config: want.config });
            }
        }
        let got = sock.recv_from(&mut buf);
        session.tick();
        let (n, from) = match got {
            Ok(r) => r,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
            Err(e) => break Err(format!("recv: {e}")),
        };
        let rx_us = now_us();
        if from != peer {
            continue;
        }
        let Ok((h, body)) = channel.open(&mut buf[..n]) else {
            continue;
        };
        if h.session != id {
            continue;
        }
        last_heard = rx_us;
        match h.ty {
            PacketType::Link => {
                session.on_packet(body);
                while session.try_read(AUDIO, &mut msg) {
                    if let Ok(c) = AudioChunk::read(&msg) {
                        sh.audio.push(&c, rx_us);
                    }
                }
                while session.try_read(CONTROL, &mut msg) {
                    match Ctl::read(&msg) {
                        Ok(Ctl::Clipboard(t)) => {
                            if let Some(tr) = &*sh.transfers.lock().unwrap() {
                                tr.superseded();
                            }
                            (cb.clipboard)(cb.ctx, t.as_ptr(), t.len())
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
                        Ok(Ctl::Notice(t)) => cb.event(NEUTRINO_NOTICE, None, t),
                        Ok(Ctl::MicWanted(on)) => {
                            cb.event(if on { NEUTRINO_MIC_WANTED } else { NEUTRINO_MIC_UNWANTED }, None, "")
                        }
                        Ok(Ctl::CameraWanted(on)) => {
                            cb.event(if on { NEUTRINO_CAMERA_WANTED } else { NEUTRINO_CAMERA_UNWANTED }, None, "")
                        }
                        Ok(Ctl::InputInjected {
                            client_ts_us,
                            inject_us,
                        }) => {
                            let c = clock.lock().unwrap();
                            let way = sh.input.lock().unwrap().on_injected(client_ts_us, inject_us, &c);
                            if let Some(way_us) = way {
                                sh.reaction.lock().unwrap().injected(inject_us, way_us);
                            }
                        }
                        Ok(Ctl::PointerShape {
                            width,
                            height,
                            hot_x,
                            hot_y,
                            image,
                        }) => (cb.pointer_shape)(cb.ctx, image.as_ptr(), width, height, hot_x, hot_y),
                        Ok(Ctl::PointerAt { x, y, visible, moved }) => {
                            sh.pointer.lock().unwrap().host_at(x, y, visible, moved)
                        }
                        Ok(Ctl::Rumble { index, strong, weak }) => (cb.rumble)(cb.ctx, index, strong, weak),
                        Ok(_) | Err(_) => {}
                    }
                }
            }
            PacketType::Pong => {
                if let Ok(p) = decode::<Pong>(body) {
                    clock
                        .lock()
                        .unwrap()
                        .add(p.client_ts_us, p.host_rx_us, p.host_tx_us, rx_us);
                }
            }
            PacketType::Welcome => {
                if let Ok(w) = decode::<Welcome>(body) {
                    if w.request == sh.want.lock().unwrap().request && w.request != running {
                        running = w.request;
                        sh.pointer.lock().unwrap().size = (w.config.width as i32, w.config.height as i32);
                        cb.event(NEUTRINO_RECONFIGURED, Some(w.config), "reconfigured");
                    }
                }
            }
            PacketType::Bye => {
                break match decode::<Bye>(body).map(|b| b.reason) {
                    Ok(ByeReason::Left) | Err(_) => Ok(()),
                    Ok(r) => Err(format!("The host ended the session: {}.", r.describe())),
                };
            }
            _ => {}
        }
    };

    let transfers = sh.transfers.lock().unwrap().take();
    drop(transfers);
    sh.input.lock().unwrap().release_all();
    // Let the releases reach the host before saying goodbye.
    for _ in 0..20 {
        if session.with(|l| l.outstanding(CONTROL)) == 0 {
            break;
        }
        session.tick();
        if let Ok((n, _)) = sock.recv_from(&mut buf) {
            if let Ok((h, body)) = channel.open(&mut buf[..n]) {
                if h.ty == PacketType::Link && h.session == id {
                    session.on_packet(body);
                }
            }
        }
    }
    sh.input.lock().unwrap().session = None;
    *sh.session.lock().unwrap() = None;
    video_stop.store(true, Ordering::Relaxed);
    session.wake();
    let _ = video.join();
    for _ in 0..3 {
        channel.say(id, &Bye { reason: ByeReason::Left });
    }
    match result {
        Ok(()) => {
            cb.event(NEUTRINO_DISCONNECTED, None, "disconnected");
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

/// When frames have queued up, skips to the first complete
/// keyframe among them: everything before it is history.
fn skip_to_keyframe(link: &mut Link) -> u64 {
    let ready = link.ready(VIDEO);
    if ready < 2 {
        return 0;
    }
    for k in 1..ready {
        let idr = link
            .peek(VIDEO, k)
            .and_then(|m| VideoHeader::read(m).ok())
            .is_some_and(|h| h.idr);
        if idr {
            link.skip(VIDEO, k);
            return k as u64;
        }
    }
    0
}

fn video_loop(
    session: &Session,
    clock: &Mutex<ClockSync>,
    stop: &AtomicBool,
    counts: &Mutex<VideoCounts>,
    hold_ms: &AtomicU32,
    reaction: &Mutex<Reaction>,
    cb: NeutrinoCallbacks,
) {
    let mut msg = Vec::with_capacity(4 << 20);
    let mut au = Vec::with_capacity(4 << 20);
    let mut reset_msg = Vec::new();
    // Frames are dropped until an IDR after the decoder lost its state.
    let mut need_idr = true;
    // Held frames wait in line; only one that's behind may skip ahead.
    let mut behind = true;
    while !stop.load(Ordering::Relaxed) {
        let mut skipped = 0;
        if !session.read(VIDEO, &mut msg, Duration::from_millis(100), |l| {
            if behind {
                skipped = skip_to_keyframe(l)
            }
        }) {
            continue;
        }
        let rx_us = session.with(|l| l.received_at_us(VIDEO));
        if skipped > 0 {
            counts.lock().unwrap().skipped += skipped;
        }
        let Ok(h) = VideoHeader::read(&msg) else {
            continue;
        };
        if need_idr && !h.idr {
            continue;
        }
        reaction.lock().unwrap().picture(h.capture_us);
        let data = &msg[VIDEO_HEADER_LEN..];
        let ps = annexb::to_length_prefixed(data, &mut au);
        let (offset, rtt) = {
            let c = clock.lock().unwrap();
            (c.offset_us(), c.rtt_us().unwrap_or(0))
        };
        let to_client = |t: u64| offset.map_or(0, |o| (t as i64 - o).max(0) as u64);
        let hold = hold_ms.load(Ordering::Relaxed) as u64 * 1000;
        behind = hold == 0 || offset.is_none();
        if !behind {
            let arrives = to_client(h.capture_us + h.encode_end_off_us as u64) + rtt / 2;
            let early = (arrives + hold).saturating_sub(now_us()).min(hold);
            behind = early == 0;
            std::thread::sleep(Duration::from_micros(early));
        }
        let part = |r: Option<(usize, usize)>| match r {
            Some((s, e)) => (data[s..].as_ptr(), e - s),
            None => (core::ptr::null(), 0),
        };
        let (vps, vps_len) = part(ps.vps);
        let (sps, sps_len) = part(ps.sps);
        let (pps, pps_len) = part(ps.pps);
        let frame = NeutrinoFrame {
            data: au.as_ptr(),
            len: au.len(),
            vps,
            vps_len,
            sps,
            sps_len,
            pps,
            pps_len,
            frame_id: h.frame_id,
            idr: h.idr as u8,
            synced: offset.is_some() as u8,
            capture_us: to_client(h.capture_us),
            encode_start_us: to_client(h.capture_us + h.encode_start_off_us as u64),
            encode_end_us: to_client(h.capture_us + h.encode_end_off_us as u64),
            rx_us,
        };
        if (cb.frame)(cb.ctx, &frame) == 0 {
            need_idr = true;
            counts.lock().unwrap().resets += 1;
            Ctl::DecoderReset.write(&mut reset_msg);
            let _ = session.send(CONTROL, &[&reset_msg], Duration::from_millis(100));
        } else {
            need_idr = false;
            counts.lock().unwrap().frames += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" fn no_frame(_: *mut c_void, _: *const NeutrinoFrame) -> u8 {
        0
    }
    extern "C" fn no_event(_: *mut c_void, _: i32, _: *const NeutrinoConfig, _: *const c_char) {}
    extern "C" fn no_text(_: *mut c_void, _: *const u8, _: usize) {}
    extern "C" fn no_files(_: *mut c_void, _: *const *const c_char, _: usize) {}
    extern "C" fn no_rumble(_: *mut c_void, _: u8, _: u8, _: u8) {}
    extern "C" fn no_shape(_: *mut c_void, _: *const u8, _: u16, _: u16, _: u16, _: u16) {}
    extern "C" fn no_pointer(_: *mut c_void, _: i32, _: i32, _: u8) {}

    /// Every position on the way is right: a mouse moving steadily while the
    /// host is always several movements behind.
    #[test]
    fn local_pointer_never_drifts() {
        let mut p = LocalPointer {
            cb: NeutrinoCallbacks {
                frame: no_frame,
                event: no_event,
                clipboard: no_text,
                clipboard_image: no_text,
                clipboard_files: no_files,
                rumble: no_rumble,
                pointer_shape: no_shape,
                pointer: no_pointer,
                ctx: core::ptr::null_mut(),
            },
            on: true,
            size: (1920, 1080),
            sent: (0, 0),
            host: None,
        };
        let rel = |dx: i32, dy: i32| [InputEvent::MouseRel { dx: dx as i16, dy: dy as i16 }];
        p.input(&rel(5, 5));
        assert_eq!(p.at(), None);
        p.host_at(100, 100, true, (0, 0));
        assert_eq!(p.at(), Some((105, 105)));
        let mut on_the_way = VecDeque::from([(5, 5)]);
        let (mut host, mut injected) = ((100, 100), (0, 0));
        for i in 0..2000 {
            let (dx, dy) = ((i % 7) - 2, 1 - (i % 3));
            p.input(&rel(dx, dy));
            on_the_way.push_back((dx, dy));
            if on_the_way.len() > 9 {
                let (dx, dy) = on_the_way.pop_front().unwrap();
                injected = (injected.0 + dx, injected.1 + dy);
                host = ((host.0 + dx).clamp(0, 1919), (host.1 + dy).clamp(0, 1079));
                p.host_at(host.0, host.1, true, injected);
            }
            let truth = on_the_way.iter().fold(host, |h, d| (h.0 + d.0, h.1 + d.1));
            assert_eq!(p.at(), Some((truth.0.clamp(0, 1919), truth.1.clamp(0, 1079))));
        }
        // A jump shows at once, and stays through news from before it.
        let sent = p.sent;
        p.input(&[InputEvent::MouseAt { x: 32768, y: 65535 }]);
        p.input(&rel(3, -4));
        assert_eq!(p.at(), Some((963, 1075)));
        p.host_at(7, 7, true, injected);
        p.host_at(9, 9, true, sent);
        assert_eq!(p.at(), Some((963, 1075)));
        let injected = (sent.0 + JUMP, sent.1);
        p.host_at(960, 1079, true, injected);
        assert_eq!(p.at(), Some((963, 1075)));
        // Not where it was sent to: something on the host holds it.
        p.host_at(500, 500, true, (injected.0 + 3, injected.1 - 4));
        assert_eq!(p.at(), Some((500, 500)));
        // A game takes the pointer away.
        p.host_at(0, 0, false, injected);
        assert_eq!(p.at(), None);
    }

    #[test]
    fn reaction_pairs_input_with_the_next_picture() {
        let mut r = Reaction::default();
        assert_eq!(r.median(), None);
        r.picture(1_000);
        // The input's news comes first, then the picture made after it.
        r.injected(5_000, 700);
        assert_eq!(r.median(), None);
        r.picture(5_000);
        assert_eq!(r.median(), None);
        r.picture(9_000);
        assert_eq!(r.median(), Some(4_700));
    }

    #[test]
    fn reaction_takes_the_first_picture_after_late_news() {
        let mut r = Reaction::default();
        for t in [1_000, 5_000, 9_000] {
            r.picture(t);
        }
        r.injected(3_000, 500);
        assert_eq!(r.median(), Some(2_500));
    }

    #[test]
    fn reaction_ignores_input_that_changed_nothing() {
        let mut r = Reaction::default();
        r.injected(1_000, 500);
        r.picture(900_000);
        assert_eq!(r.median(), None);
    }
}
