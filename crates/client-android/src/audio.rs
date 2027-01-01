//! The host's audio through AAudio: a low-latency float stream whose
//! callback pulls straight from the client core's buffer (which keeps the
//! delay small and steady). The device's own buffer is a small one
//! that grows whenever it ran dry. When the output device goes away (headphones
//! unplugged, Bluetooth switched), the stream is opened again on the new
//! default device.

use neutrino_client_core::{neutrino_audio_read, NeutrinoClient};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

type Builder = c_void;
type Stream = c_void;
type DataCallback = extern "C" fn(*mut Stream, *mut c_void, *mut c_void, i32) -> i32;
type ErrorCallback = extern "C" fn(*mut Stream, *mut c_void, i32);

#[link(name = "aaudio")]
unsafe extern "C" {
    fn AAudio_createStreamBuilder(b: *mut *mut Builder) -> i32;
    fn AAudioStreamBuilder_setFormat(b: *mut Builder, f: i32);
    fn AAudioStreamBuilder_setChannelCount(b: *mut Builder, n: i32);
    fn AAudioStreamBuilder_setSampleRate(b: *mut Builder, r: i32);
    fn AAudioStreamBuilder_setPerformanceMode(b: *mut Builder, m: i32);
    fn AAudioStreamBuilder_setUsage(b: *mut Builder, u: i32);
    fn AAudioStreamBuilder_setDataCallback(b: *mut Builder, cb: DataCallback, user: *mut c_void);
    fn AAudioStreamBuilder_setErrorCallback(b: *mut Builder, cb: ErrorCallback, user: *mut c_void);
    fn AAudioStreamBuilder_openStream(b: *mut Builder, s: *mut *mut Stream) -> i32;
    fn AAudioStreamBuilder_delete(b: *mut Builder) -> i32;
    fn AAudioStream_requestStart(s: *mut Stream) -> i32;
    fn AAudioStream_close(s: *mut Stream) -> i32;
    fn AAudioStream_getFramesPerBurst(s: *mut Stream) -> i32;
    fn AAudioStream_getBufferSizeInFrames(s: *mut Stream) -> i32;
    fn AAudioStream_setBufferSizeInFrames(s: *mut Stream, n: i32) -> i32;
    fn AAudioStream_getXRunCount(s: *mut Stream) -> i32;
}

const FORMAT_FLOAT: i32 = 2;
const PERFORMANCE_LOW_LATENCY: i32 = 12;
const USAGE_GAME: i32 = 14;
const ERROR_DISCONNECTED: i32 = -899;
/// How far the buffer grows, in frames (40 ms).
const GROWS_TO: i32 = 1920;
/// Frames per pull; a callback asking for more is served in pieces.
const CHUNK: usize = 1024;

struct Shared {
    client: *const NeutrinoClient,
    volume: Arc<AtomicU32>,
    /// Times the stream ran dry, as last seen by the callback.
    dry: AtomicI32,
    /// Planar scratch, used only by the callback thread.
    left: std::cell::UnsafeCell<[f32; CHUNK]>,
    right: std::cell::UnsafeCell<[f32; CHUNK]>,
    stream: Mutex<Option<StreamPtr>>,
    closed: AtomicBool,
}
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

#[derive(Clone, Copy)]
struct StreamPtr(*mut Stream);
unsafe impl Send for StreamPtr {}

pub struct Audio(Arc<Shared>);

impl Audio {
    pub fn start(client: *const NeutrinoClient, volume: Arc<AtomicU32>) -> Option<Self> {
        let sh = Arc::new(Shared {
            client,
            volume,
            dry: AtomicI32::new(0),
            left: std::cell::UnsafeCell::new([0.0; CHUNK]),
            right: std::cell::UnsafeCell::new([0.0; CHUNK]),
            stream: Mutex::new(None),
            closed: AtomicBool::new(false),
        });
        let ok = open(&sh, &mut sh.stream.lock().unwrap());
        ok.then_some(Self(sh))
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        let mut stream = self.0.stream.lock().unwrap();
        self.0.closed.store(true, Ordering::Relaxed);
        if let Some(s) = stream.take() {
            unsafe { AAudioStream_close(s.0) };
        }
    }
}

/// Opens and starts a stream into `slot` (the locked `sh.stream`).
fn open(sh: &Arc<Shared>, slot: &mut Option<StreamPtr>) -> bool {
    let user = Arc::as_ptr(sh) as *mut c_void;
    let mut b = std::ptr::null_mut();
    if unsafe { AAudio_createStreamBuilder(&mut b) } != 0 {
        return false;
    }
    let mut s = std::ptr::null_mut();
    let ok = unsafe {
        AAudioStreamBuilder_setFormat(b, FORMAT_FLOAT);
        AAudioStreamBuilder_setChannelCount(b, 2);
        AAudioStreamBuilder_setSampleRate(b, 48_000);
        AAudioStreamBuilder_setPerformanceMode(b, PERFORMANCE_LOW_LATENCY);
        AAudioStreamBuilder_setUsage(b, USAGE_GAME);
        AAudioStreamBuilder_setDataCallback(b, data, user);
        AAudioStreamBuilder_setErrorCallback(b, error, user);
        let r = AAudioStreamBuilder_openStream(b, &mut s);
        AAudioStreamBuilder_delete(b);
        r == 0
    };
    if !ok {
        return false;
    }
    unsafe {
        // Two bursts are the least that can work.
        AAudioStream_setBufferSizeInFrames(s, AAudioStream_getFramesPerBurst(s) * 2);
        sh.dry.store(0, Ordering::Relaxed);
        AAudioStream_requestStart(s);
    }
    *slot = Some(StreamPtr(s));
    true
}

extern "C" fn data(stream: *mut Stream, user: *mut c_void, out: *mut c_void, frames: i32) -> i32 {
    let sh = unsafe { &*(user as *const Shared) };
    let dry = unsafe { AAudioStream_getXRunCount(stream) };
    if sh.dry.swap(dry, Ordering::Relaxed) < dry {
        unsafe {
            let more = AAudioStream_getBufferSizeInFrames(stream) + AAudioStream_getFramesPerBurst(stream);
            if more <= GROWS_TO {
                AAudioStream_setBufferSizeInFrames(stream, more);
            }
        }
    }
    let out = unsafe { std::slice::from_raw_parts_mut(out as *mut f32, frames as usize * 2) };
    let vol = f32::from_bits(sh.volume.load(Ordering::Relaxed));
    let (l, r) = unsafe { (&mut *sh.left.get(), &mut *sh.right.get()) };
    for piece in out.chunks_mut(CHUNK * 2) {
        let n = piece.len() / 2;
        unsafe { neutrino_audio_read(sh.client, l.as_mut_ptr(), r.as_mut_ptr(), n) };
        for i in 0..n {
            piece[2 * i] = l[i] * vol;
            piece[2 * i + 1] = r[i] * vol;
        }
    }
    0 // AAUDIO_CALLBACK_RESULT_CONTINUE
}

/// The device went away: reopen on the new default, off the callback thread.
extern "C" fn error(_: *mut Stream, user: *mut c_void, err: i32) {
    if err != ERROR_DISCONNECTED {
        return;
    }
    let sh = unsafe { &*(user as *const Shared) };
    let Some(sh) = upgrade(sh) else { return };
    std::thread::spawn(move || {
        // Under the lock: a stream is never opened after `Audio` is dropped.
        let mut slot = sh.stream.lock().unwrap();
        if let Some(s) = slot.take() {
            unsafe { AAudioStream_close(s.0) };
        }
        if !sh.closed.load(Ordering::Relaxed) {
            open(&sh, &mut slot);
        }
    });
}

/// A new strong reference from the callback's borrowed one.
fn upgrade(sh: &Shared) -> Option<Arc<Shared>> {
    let p = sh as *const Shared;
    unsafe {
        Arc::increment_strong_count(p);
        Some(Arc::from_raw(p))
    }
}
