//! Hardware HEVC decode straight to the stream's Surface (NDK MediaCodec).
//!
//! The core's video thread queues each access unit as it arrives; an
//! output thread renders every decoded frame the moment it's ready, and
//! when several are ready at once only the newest is shown. The codec is
//! made at the first IDR (its parameter sets are its configuration), and
//! again whenever they or the Surface change; a frame it can't take makes
//! the core ask the host for an IDR.

use jni::objects::JObject;
use jni::JNIEnv;
use neutrino_client_core::{neutrino_now_us, NeutrinoFrame};
use std::collections::VecDeque;
use std::ffi::{c_void, CString};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

#[repr(C)]
struct BufferInfo {
    offset: i32,
    size: i32,
    presentation_time_us: i64,
    flags: u32,
}

type Codec = c_void;
type Format = c_void;
type Window = c_void;

#[link(name = "mediandk")]
unsafe extern "C" {
    fn AMediaCodec_createDecoderByType(mime: *const std::ffi::c_char) -> *mut Codec;
    fn AMediaCodec_configure(c: *mut Codec, f: *const Format, w: *mut Window, crypto: *mut c_void, flags: u32) -> i32;
    fn AMediaCodec_start(c: *mut Codec) -> i32;
    fn AMediaCodec_stop(c: *mut Codec) -> i32;
    fn AMediaCodec_delete(c: *mut Codec) -> i32;
    fn AMediaCodec_dequeueInputBuffer(c: *mut Codec, timeout_us: i64) -> isize;
    fn AMediaCodec_getInputBuffer(c: *mut Codec, idx: usize, size: *mut usize) -> *mut u8;
    fn AMediaCodec_queueInputBuffer(c: *mut Codec, idx: usize, off: i64, size: usize, time: u64, flags: u32) -> i32;
    fn AMediaCodec_dequeueOutputBuffer(c: *mut Codec, info: *mut BufferInfo, timeout_us: i64) -> isize;
    fn AMediaCodec_releaseOutputBuffer(c: *mut Codec, idx: usize, render: bool) -> i32;
    fn AMediaFormat_new() -> *mut Format;
    fn AMediaFormat_delete(f: *mut Format) -> i32;
    fn AMediaFormat_setString(f: *mut Format, name: *const std::ffi::c_char, value: *const std::ffi::c_char);
    fn AMediaFormat_setInt32(f: *mut Format, name: *const std::ffi::c_char, value: i32);
    fn AMediaFormat_setBuffer(f: *mut Format, name: *const std::ffi::c_char, data: *const c_void, size: usize);
}

#[link(name = "android")]
unsafe extern "C" {
    fn ANativeWindow_fromSurface(env: *mut jni::sys::JNIEnv, surface: jni::sys::jobject) -> *mut Window;
    fn ANativeWindow_release(w: *mut Window);
}

/// Hears when a frame reached the screen: its timestamp (µs), and the time
/// it was shown (ns, the system's monotonic clock).
type OnRendered = extern "C" fn(*mut Codec, *mut c_void, i64, i64);
type SetOnRendered = unsafe extern "C" fn(*mut Codec, OnRendered, *mut c_void) -> i32;

/// In the NDK from Android 13 on.
fn set_on_rendered() -> Option<SetOnRendered> {
    let f = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"AMediaCodec_setOnFrameRenderedCallback".as_ptr()) };
    (!f.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, SetOnRendered>(f) })
}

extern "C" fn on_rendered(_: *mut Codec, stats: *mut c_void, pts_us: i64, at_ns: i64) {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    let ago_us = (now.tv_sec as i64 * 1_000_000_000 + now.tv_nsec as i64 - at_ns) / 1000;
    // Some phones give the frame's own timestamp back instead.
    if (0..1_000_000).contains(&ago_us) {
        let stats = unsafe { &*(stats as *const Stats) };
        stats.told.store(true, Ordering::Relaxed);
        stats.shown_at(pts_us, neutrino_now_us() as i64 - ago_us);
    }
}

/// A raw pointer the threads share; its owner keeps it alive.
#[derive(Clone, Copy)]
struct Ptr(*mut c_void);
unsafe impl Send for Ptr {}
unsafe impl Sync for Ptr {}

const MIME: &str = "video/hevc";
/// How long the video thread waits for a free input buffer before the
/// frame counts as undecodable.
const INPUT_WAIT_US: i64 = 50_000;

struct Running {
    codec: Ptr,
    params: Vec<u8>,
    size: (u32, u32),
    surface_gen: u32,
    stop: Arc<AtomicBool>,
    output: Option<JoinHandle<()>>,
    /// The codec's callback uses it.
    _stats: Arc<Stats>,
}

impl Running {
    fn new(window: Ptr, params: Vec<u8>, size: (u32, u32), surface_gen: u32, stats: Arc<Stats>) -> Option<Self> {
        let mime = CString::new(MIME).unwrap();
        let codec = unsafe { AMediaCodec_createDecoderByType(mime.as_ptr()) };
        if codec.is_null() {
            return None;
        }
        let f = unsafe { AMediaFormat_new() };
        let key = |k: &str| CString::new(k).unwrap();
        unsafe {
            AMediaFormat_setString(f, key("mime").as_ptr(), mime.as_ptr());
            AMediaFormat_setInt32(f, key("width").as_ptr(), size.0 as i32);
            AMediaFormat_setInt32(f, key("height").as_ptr(), size.1 as i32);
            // Room for any frame, keyframes included.
            AMediaFormat_setInt32(f, key("max-input-size").as_ptr(), (size.0 * size.1) as i32);
            AMediaFormat_setBuffer(f, key("csd-0").as_ptr(), params.as_ptr() as *const c_void, params.len());
            // Output each frame as soon as it's decoded, at realtime priority;
            // the vendor keys are the same request for decoders that predate
            // the standard one.
            for k in ["low-latency", "vendor.qti-ext-dec-low-latency.enable", "vendor.rtc-ext-dec-low-latency.enable"] {
                AMediaFormat_setInt32(f, key(k).as_ptr(), 1);
            }
            AMediaFormat_setInt32(f, key("priority").as_ptr(), 0);
        }
        if let Some(set) = set_on_rendered() {
            unsafe { set(codec, on_rendered, Arc::as_ptr(&stats) as *mut c_void) };
        }
        let ok = unsafe { AMediaCodec_configure(codec, f, window.0, std::ptr::null_mut(), 0) } == 0
            && unsafe { AMediaCodec_start(codec) } == 0;
        unsafe { AMediaFormat_delete(f) };
        if !ok {
            unsafe { AMediaCodec_delete(codec) };
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (c, s, out) = (Ptr(codec), Arc::clone(&stop), Arc::clone(&stats));
        let output = std::thread::Builder::new()
            .name("decode-out".into())
            .spawn(move || render(c, &s, &out))
            .ok();
        Some(Self { codec: Ptr(codec), params, size, surface_gen, stop, output, _stats: stats })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.output.take() {
            let _ = t.join();
        }
        unsafe {
            AMediaCodec_stop(self.codec.0);
            AMediaCodec_delete(self.codec.0);
        }
    }
}

/// Renders decoded frames as they come; of several ready at once, only the
/// newest. Unless the codec says when each reached the screen, the moment
/// it's handed over has to do.
fn render(c: Ptr, stop: &AtomicBool, stats: &Stats) {
    let mut info = BufferInfo { offset: 0, size: 0, presentation_time_us: 0, flags: 0 };
    while !stop.load(Ordering::Relaxed) {
        let mut idx = unsafe { AMediaCodec_dequeueOutputBuffer(c.0, &mut info, 20_000) };
        if idx < 0 {
            continue; // try again, format or buffers changed
        }
        let mut pts = info.presentation_time_us;
        loop {
            let next = unsafe { AMediaCodec_dequeueOutputBuffer(c.0, &mut info, 0) };
            if next < 0 {
                break;
            }
            unsafe { AMediaCodec_releaseOutputBuffer(c.0, idx as usize, false) };
            idx = next;
            pts = info.presentation_time_us;
        }
        unsafe { AMediaCodec_releaseOutputBuffer(c.0, idx as usize, true) };
        stats.shown.fetch_add(1, Ordering::Relaxed);
        if !stats.told.load(Ordering::Relaxed) {
            stats.shown_at(pts, neutrino_now_us() as i64);
        }
    }
}

#[derive(Default)]
struct Stats {
    synced: AtomicBool,
    /// The codec says when frames reached the screen.
    told: AtomicBool,
    shown: AtomicI64,
    bytes: AtomicI64,
    /// Host capture → on screen of the latest frames, µs.
    latency_us: Mutex<VecDeque<i64>>,
    network_us: AtomicI64,
}

const LATENCY_SAMPLES: usize = 120;

impl Stats {
    /// `pts_us` is the host capture time (client clock) once synced.
    fn shown_at(&self, pts_us: i64, at_us: i64) {
        if !self.synced.load(Ordering::Relaxed) {
            return;
        }
        let mut l = self.latency_us.lock().unwrap();
        if l.len() == LATENCY_SAMPLES {
            l.pop_front();
        }
        l.push_back(at_us - pts_us);
    }

    /// The median, -1 before the first.
    fn latency(&self) -> i64 {
        let mut v: Vec<i64> = self.latency_us.lock().unwrap().iter().copied().collect();
        v.sort_unstable();
        v.get(v.len() / 2).copied().unwrap_or(-1)
    }
}

pub struct VideoStats {
    pub shown: i64,
    pub bytes: i64,
    pub latency_us: i64,
    pub network_us: i64,
}

#[derive(Default)]
struct Surface {
    window: Option<Ptr>,
    gen: u32,
}

pub struct Video {
    surface: Mutex<Surface>,
    running: Mutex<Option<Running>>,
    width: AtomicU32,
    height: AtomicU32,
    stats: Arc<Stats>,
}

impl Default for Video {
    fn default() -> Self {
        let stats = Arc::new(Stats::default());
        stats.network_us.store(-1, Ordering::Relaxed);
        Self {
            surface: Mutex::default(),
            running: Mutex::default(),
            width: AtomicU32::new(0),
            height: AtomicU32::new(0),
            stats,
        }
    }
}

impl Video {
    /// The stream's real size (from CONNECTED / RECONFIGURED).
    pub fn set_size(&self, w: u32, h: u32) {
        self.width.store(w, Ordering::Relaxed);
        self.height.store(h, Ordering::Relaxed);
    }

    pub fn set_surface(&self, env: &JNIEnv, surface: &JObject) {
        let window = if surface.is_null() {
            None
        } else {
            let w = unsafe { ANativeWindow_fromSurface(env.get_raw(), surface.as_raw()) };
            (!w.is_null()).then_some(Ptr(w))
        };
        let mut s = self.surface.lock().unwrap();
        // The codec draws into the old window: stop it before letting go.
        if s.window.is_some() {
            *self.running.lock().unwrap() = None;
        }
        if let Some(old) = s.window.take() {
            unsafe { ANativeWindow_release(old.0) };
        }
        s.window = window;
        s.gen = s.gen.wrapping_add(1);
    }

    pub fn close(&self) {
        *self.running.lock().unwrap() = None;
        if let Some(w) = self.surface.lock().unwrap().window.take() {
            unsafe { ANativeWindow_release(w.0) };
        }
    }

    pub fn stats(&self) -> VideoStats {
        VideoStats {
            shown: self.stats.shown.load(Ordering::Relaxed),
            bytes: self.stats.bytes.load(Ordering::Relaxed),
            latency_us: self.stats.latency(),
            network_us: self.stats.network_us.load(Ordering::Relaxed),
        }
    }

    /// The core's video thread: true once `f` is queued for decode (or
    /// there's no Surface to show it on), false if the codec can't use it.
    ///
    /// A codec that failed once is done: the IDR this asks for gets a new
    /// one.
    pub fn decode(&self, f: &NeutrinoFrame) -> bool {
        let ok = self.queue(f);
        if !ok {
            *self.running.lock().unwrap() = None;
        }
        ok
    }

    fn queue(&self, f: &NeutrinoFrame) -> bool {
        self.stats.bytes.fetch_add(f.len as i64, Ordering::Relaxed);
        self.stats.synced.store(f.synced != 0, Ordering::Relaxed);
        if f.synced != 0 {
            self.stats.network_us.store(f.rx_us as i64 - f.encode_end_us as i64, Ordering::Relaxed);
        }
        let (window, gen) = {
            let s = self.surface.lock().unwrap();
            (s.window, s.gen)
        };
        let mut running = self.running.lock().unwrap();
        let Some(window) = window else {
            *running = None;
            return true;
        };
        let size = (self.width.load(Ordering::Relaxed), self.height.load(Ordering::Relaxed));
        if f.idr != 0 && !f.vps.is_null() {
            let mut params = Vec::new();
            for (p, n) in [(f.vps, f.vps_len), (f.sps, f.sps_len), (f.pps, f.pps_len)] {
                params.extend_from_slice(&[0, 0, 0, 1]);
                params.extend_from_slice(unsafe { std::slice::from_raw_parts(p, n) });
            }
            let same = running
                .as_ref()
                .is_some_and(|r| r.params == params && r.size == size && r.surface_gen == gen);
            if !same {
                *running = None;
                *running = Running::new(window, params, size, gen, Arc::clone(&self.stats));
            }
        } else if running.as_ref().is_some_and(|r| r.surface_gen != gen) {
            *running = None;
        }
        let Some(r) = running.as_ref() else {
            return false;
        };
        let c = r.codec.0;
        let idx = unsafe { AMediaCodec_dequeueInputBuffer(c, INPUT_WAIT_US) };
        if idx < 0 {
            return false;
        }
        let mut cap = 0usize;
        let buf = unsafe { AMediaCodec_getInputBuffer(c, idx as usize, &mut cap) };
        if buf.is_null() || cap < f.len {
            return false;
        }
        // Length prefixes → start codes (both 4 bytes), in place in the copy.
        let out = unsafe { std::slice::from_raw_parts_mut(buf, f.len) };
        out.copy_from_slice(unsafe { std::slice::from_raw_parts(f.data, f.len) });
        let mut i = 0;
        while i + 4 <= out.len() {
            let n = u32::from_be_bytes([out[i], out[i + 1], out[i + 2], out[i + 3]]) as usize;
            out[i..i + 4].copy_from_slice(&[0, 0, 0, 1]);
            i += 4 + n;
        }
        let pts = if f.synced != 0 { f.capture_us } else { f.rx_us };
        unsafe { AMediaCodec_queueInputBuffer(c, idx as usize, 0, f.len, pts, 0) == 0 }
    }
}
