//! The Android client's native half, called from `dev.neutrino.client.Native`.
//!
//! The client core does the networking. Frames go from its video thread
//! straight into a hardware decoder that renders to the stream's Surface
//! (`video`), its audio into an AAudio stream (`audio`); Java gets events,
//! the host's clipboard and stats, and sends input and settings.
#![cfg(target_os = "android")]

mod audio;
mod video;

use jni::objects::{GlobalRef, JByteArray, JClass, JIntArray, JLongArray, JObject, JObjectArray, JShortArray, JString, JValue};
use jni::sys::{jboolean, jfloat, jint, jlong, jstring};
use jni::{JNIEnv, JavaVM};
use neutrino_client_core::*;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// One connection, owned by the Java side through its handle.
struct App {
    vm: JavaVM,
    listener: GlobalRef,
    client: AtomicPtr<NeutrinoClient>,
    video: video::Video,
    audio: Mutex<Option<audio::Audio>>,
    /// The stream's audio level, f32 bits.
    volume: Arc<AtomicU32>,
}

impl App {
    /// Runs `f` with a JNI env on whatever thread this is (attached for
    /// good: these are the core's own threads). Local references made in
    /// `f` must be deleted there, since this thread never returns to Java.
    fn java(&self, f: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<()>) {
        let Ok(mut env) = self.vm.attach_current_thread_as_daemon() else { return };
        if f(&mut env, self.listener.as_obj()).is_err() {
            let _ = env.exception_clear();
        }
    }
}

/// `a` in ms, 0 the default: client video, client audio, host video, host audio.
fn set_buffers(c: *const NeutrinoClient, env: &JNIEnv, a: &JIntArray) {
    let mut b = [0; 4];
    let _ = env.get_int_array_region(a, 0, &mut b);
    let [client_video, client_audio, host_video, host_audio] = b.map(|ms| ms as u16);
    unsafe { neutrino_set_buffers(c, client_video, client_audio, host_video, host_audio) };
}

fn config(c: &[i32; 9]) -> NeutrinoConfig {
    NeutrinoConfig {
        width: c[0] as u16,
        height: c[1] as u16,
        refresh_hz: c[2] as u16,
        hide_screen: c[3] as u8,
        mute_host: c[4] as u8,
        max_mbps: c[5] as u16,
        minimize_all: c[6] as u8,
        mic: c[7] as u8,
        camera: c[8] as u8,
    }
}

fn read_config(env: &mut JNIEnv, a: &JIntArray) -> NeutrinoConfig {
    let mut c = [0i32; 9];
    let _ = env.get_int_array_region(a, 0, &mut c);
    config(&c)
}

extern "C" fn on_frame(ctx: *mut c_void, f: *const NeutrinoFrame) -> u8 {
    let app = unsafe { &*(ctx as *const App) };
    app.video.decode(unsafe { &*f }) as u8
}

extern "C" fn on_event(ctx: *mut c_void, kind: i32, cfg: *const NeutrinoConfig, msg: *const c_char) {
    let app = unsafe { &*(ctx as *const App) };
    let (w, h, hz) = match unsafe { cfg.as_ref() } {
        Some(c) => (c.width as i32, c.height as i32, c.refresh_hz as i32),
        None => (0, 0, 0),
    };
    if kind == NEUTRINO_CONNECTED || kind == NEUTRINO_RECONFIGURED {
        app.video.set_size(w as u32, h as u32);
    }
    if kind == NEUTRINO_CONNECTED {
        let client = app.client.load(Ordering::Acquire);
        if !client.is_null() {
            *app.audio.lock().unwrap() = audio::Audio::start(client, Arc::clone(&app.volume));
        }
    }
    let text = if msg.is_null() { String::new() } else { unsafe { CStr::from_ptr(msg) }.to_string_lossy().into_owned() };
    app.java(|env, l| {
        let s = env.new_string(&text)?;
        let r = env.call_method(l, "onEvent", "(IIIILjava/lang/String;)V", &[
            JValue::Int(kind),
            JValue::Int(w),
            JValue::Int(h),
            JValue::Int(hz),
            JValue::Object(&s),
        ]);
        env.delete_local_ref(s)?;
        r.map(drop)
    });
}

extern "C" fn on_clipboard(ctx: *mut c_void, text: *const u8, len: usize) {
    let app = unsafe { &*(ctx as *const App) };
    let s = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(text, len) }).into_owned();
    app.java(|env, l| {
        let j = env.new_string(&s)?;
        let r = env.call_method(l, "onClipboard", "(Ljava/lang/String;)V", &[JValue::Object(&j)]);
        env.delete_local_ref(j)?;
        r.map(drop)
    });
}

extern "C" fn on_clipboard_image(ctx: *mut c_void, png: *const u8, len: usize) {
    let app = unsafe { &*(ctx as *const App) };
    let png = unsafe { std::slice::from_raw_parts(png, len) };
    app.java(|env, l| {
        let j = env.byte_array_from_slice(png)?;
        let r = env.call_method(l, "onClipboardImage", "([B)V", &[JValue::Object(&j)]);
        env.delete_local_ref(j)?;
        r.map(drop)
    });
}

extern "C" fn on_clipboard_files(ctx: *mut c_void, paths: *const *const c_char, count: usize) {
    let app = unsafe { &*(ctx as *const App) };
    let paths = unsafe { std::slice::from_raw_parts(paths, count) };
    app.java(|env, l| {
        let a = env.new_object_array(count as i32, "java/lang/String", JObject::null())?;
        for (i, &p) in paths.iter().enumerate() {
            let s = env.new_string(unsafe { CStr::from_ptr(p) }.to_string_lossy())?;
            env.set_object_array_element(&a, i as i32, &s)?;
            env.delete_local_ref(s)?;
        }
        let r = env.call_method(l, "onClipboardFiles", "([Ljava/lang/String;)V", &[JValue::Object(&a)]);
        env.delete_local_ref(a)?;
        r.map(drop)
    });
}

extern "C" fn on_rumble(ctx: *mut c_void, index: u8, strong: u8, weak: u8) {
    let app = unsafe { &*(ctx as *const App) };
    app.java(|env, l| {
        let args = [index, strong, weak].map(|v| JValue::Int(v.into()));
        env.call_method(l, "onRumble", "(III)V", &args).map(drop)
    });
}

extern "C" fn on_pointer_shape(ctx: *mut c_void, bgra: *const u8, width: u16, height: u16, hot_x: u16, hot_y: u16) {
    let app = unsafe { &*(ctx as *const App) };
    let mut rgba = unsafe { std::slice::from_raw_parts(bgra, width as usize * height as usize * 4) }.to_vec();
    rgba.chunks_exact_mut(4).for_each(|px| px.swap(0, 2));
    app.java(|env, l| {
        let image = env.byte_array_from_slice(&rgba)?;
        let [w, h, x, y] = [width, height, hot_x, hot_y].map(|v| JValue::Int(v.into()));
        let r = env.call_method(l, "onPointerShape", "([BIIII)V", &[JValue::Object(&image), w, h, x, y]);
        env.delete_local_ref(image)?;
        r.map(drop)
    });
}

extern "C" fn on_pointer(ctx: *mut c_void, x: i32, y: i32, visible: u8) {
    let app = unsafe { &*(ctx as *const App) };
    app.java(|env, l| {
        let args = [JValue::Int(x), JValue::Int(y), JValue::Bool(visible)];
        env.call_method(l, "onPointer", "(IIZ)V", &args).map(drop)
    });
}

fn app<'a>(h: jlong) -> Option<&'a App> {
    unsafe { (h as *const App).as_ref() }
}

fn client(h: jlong) -> *const NeutrinoClient {
    app(h).map_or(std::ptr::null(), |a| a.client.load(Ordering::Acquire))
}

/// A Java string that may be null.
fn optional(env: &mut JNIEnv, s: &JString) -> Result<Option<CString>, ()> {
    if s.is_null() {
        return Ok(None);
    }
    let s: String = env.get_string(s).map_err(|_| ())?.into();
    CString::new(s).map(Some).map_err(|_| ())
}

fn pointer(s: &Option<CString>) -> *const c_char {
    s.as_ref().map_or(std::ptr::null(), |s| s.as_ptr())
}

/// Whether the host takes the password: null if so, or the event and the
/// message, a space between them.
#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_check<'l>(
    mut env: JNIEnv<'l>,
    _: JClass<'l>,
    host: JString<'l>,
    port: jint,
    password: JString<'l>,
) -> jstring {
    let mut msg = [0u8; 300];
    let kind = match (optional(&mut env, &host), optional(&mut env, &password)) {
        (Ok(Some(host)), Ok(password)) => unsafe {
            neutrino_check(host.as_ptr(), port as u16, pointer(&password), msg.as_mut_ptr().cast(), msg.len())
        },
        _ => NEUTRINO_ERROR,
    };
    if kind == 0 {
        return std::ptr::null_mut();
    }
    let why = CStr::from_bytes_until_nul(&msg).unwrap_or_default().to_string_lossy();
    env.new_string(format!("{kind} {why}")).map_or(std::ptr::null_mut(), |s| s.into_raw())
}

#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_connect<'l>(
    mut env: JNIEnv<'l>,
    _: JClass<'l>,
    host: JString<'l>,
    port: jint,
    password: JString<'l>,
    cfg: JIntArray<'l>,
    volume: jfloat,
    buffers: JIntArray<'l>,
    clipboard_dir: JString<'l>,
    listener: JObject<'l>,
) -> jlong {
    let (Ok(vm), Ok(listener), Ok(host)) = (env.get_java_vm(), env.new_global_ref(listener), env.get_string(&host))
    else {
        return 0;
    };
    let host: String = host.into();
    let Ok(dir) = env.get_string(&clipboard_dir).map(String::from) else { return 0 };
    let Ok(password) = optional(&mut env, &password) else { return 0 };
    let config = read_config(&mut env, &cfg);
    let app = Box::into_raw(Box::new(App {
        vm,
        listener,
        client: AtomicPtr::new(std::ptr::null_mut()),
        video: video::Video::default(),
        audio: Mutex::new(None),
        volume: Arc::new(AtomicU32::new(volume.to_bits())),
    }));
    let callbacks = NeutrinoCallbacks {
        frame: on_frame,
        event: on_event,
        clipboard: on_clipboard,
        clipboard_image: on_clipboard_image,
        clipboard_files: on_clipboard_files,
        rumble: on_rumble,
        pointer_shape: on_pointer_shape,
        pointer: on_pointer,
        ctx: app as *mut c_void,
    };
    let (Ok(host), Ok(dir)) = (CString::new(host), CString::new(dir)) else { return 0 };
    let c = unsafe { neutrino_connect(host.as_ptr(), port as u16, pointer(&password), config, dir.as_ptr(), callbacks) };
    set_buffers(c, &env, &buffers);
    unsafe { &*app }.client.store(c, Ordering::Release);
    app as jlong
}

/// Changes the stream in place: same session, no reconnect.
#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_reconfigure(mut env: JNIEnv, _: JClass, h: jlong, cfg: JIntArray) {
    let c = client(h);
    if !c.is_null() {
        unsafe { neutrino_reconfigure(c, read_config(&mut env, &cfg)) };
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_setBuffers(env: JNIEnv, _: JClass, h: jlong, buffers: JIntArray) {
    let c = client(h);
    if !c.is_null() {
        set_buffers(c, &env, &buffers);
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_setLocalPointer(_: JNIEnv, _: JClass, h: jlong, on: jboolean) {
    let c = client(h);
    if !c.is_null() {
        unsafe { neutrino_set_local_pointer(c, on) };
    }
}

/// Ends the connection and frees everything; the handle is dead after.
#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_disconnect(_: JNIEnv, _: JClass, h: jlong) {
    if h == 0 {
        return;
    }
    let app = unsafe { Box::from_raw(h as *mut App) };
    // Audio pulls from the client: stop it first.
    *app.audio.lock().unwrap() = None;
    unsafe { neutrino_disconnect(app.client.swap(std::ptr::null_mut(), Ordering::AcqRel)) };
    app.video.close();
}

/// The Surface frames are drawn to, or null while there is none.
#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_setSurface(env: JNIEnv, _: JClass, h: jlong, surface: JObject) {
    if let Some(a) = app(h) {
        a.video.set_surface(&env, &surface);
    }
}

/// Events packed 6 ints each: kind, down, button, scancode, x, y (see
/// `NeutrinoInput`).
#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_sendInput(env: JNIEnv, _: JClass, h: jlong, ev: JIntArray) {
    let c = client(h);
    let n = env.get_array_length(&ev).unwrap_or(0) as usize;
    if c.is_null() || n < 6 {
        return;
    }
    let mut raw = vec![0i32; n];
    let _ = env.get_int_array_region(&ev, 0, &mut raw);
    let events: Vec<NeutrinoInput> = raw
        .chunks_exact(6)
        .map(|e| NeutrinoInput {
            kind: e[0] as u8,
            down: e[1] as u8,
            button: e[2] as u8,
            reserved: 0,
            scancode: e[3] as u16,
            x: e[4] as i16,
            y: e[5] as i16,
        })
        .collect();
    unsafe { neutrino_send_input(c, events.as_ptr(), events.len()) };
}

/// Gamepad `index`: buttons, left and right trigger, left x and y, right x
/// and y, or null once it's gone.
#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_sendPad(env: JNIEnv, _: JClass, h: jlong, index: jint, state: JIntArray) {
    let c = client(h);
    if c.is_null() {
        return;
    }
    if state.is_null() {
        unsafe { neutrino_send_pad(c, index as u8, std::ptr::null()) };
        return;
    }
    let mut s = [0i32; 7];
    if env.get_int_array_region(&state, 0, &mut s).is_err() {
        return;
    }
    let pad = NeutrinoPad {
        buttons: s[0] as u16,
        left_trigger: s[1] as u8,
        right_trigger: s[2] as u8,
        left_x: s[3] as i16,
        left_y: s[4] as i16,
        right_x: s[5] as i16,
        right_y: s[6] as i16,
    };
    unsafe { neutrino_send_pad(c, index as u8, &pad) };
}

/// The microphone's next `n` samples, 48 kHz mono.
#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_sendMic(env: JNIEnv, _: JClass, h: jlong, samples: JShortArray, n: jint) {
    let c = client(h);
    let mut s = vec![0i16; n.max(0) as usize];
    if !c.is_null() && env.get_short_array_region(&samples, 0, &mut s).is_ok() {
        unsafe { neutrino_send_mic(c, s.as_ptr(), s.len()) };
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_cameraReady(_: JNIEnv, _: JClass, h: jlong) -> jboolean {
    unsafe { neutrino_camera_ready(client(h)) }
}

#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_sendCamera(env: JNIEnv, _: JClass, h: jlong, frame: JByteArray) -> jboolean {
    match env.convert_byte_array(&frame) {
        Ok(f) => unsafe { neutrino_send_camera(client(h), f.as_ptr(), f.len()) },
        Err(_) => 0,
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_releaseAll(_: JNIEnv, _: JClass, h: jlong) {
    let c = client(h);
    if !c.is_null() {
        unsafe { neutrino_release_all(c) };
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_setClipboard(mut env: JNIEnv, _: JClass, h: jlong, text: JString) {
    let c = client(h);
    let Ok(s) = env.get_string(&text) else { return };
    let s: String = s.into();
    if !c.is_null() {
        unsafe { neutrino_set_clipboard(c, s.as_ptr(), s.len()) };
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_setClipboardImage(env: JNIEnv, _: JClass, h: jlong, png: JByteArray) {
    let c = client(h);
    if let (false, Ok(p)) = (c.is_null(), env.convert_byte_array(&png)) {
        unsafe { neutrino_set_clipboard_image(c, p.as_ptr(), p.len()) };
    }
}

/// Open files and their names. The descriptors are closed here.
#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_setClipboardFiles(
    mut env: JNIEnv,
    _: JClass,
    h: jlong,
    names: JObjectArray,
    fds: JIntArray,
) {
    let c = client(h);
    let mut fd = vec![0i32; env.get_array_length(&fds).unwrap_or(0) as usize];
    let _ = env.get_int_array_region(&fds, 0, &mut fd);
    let names: Vec<CString> = (0..fd.len())
        .map(|i| {
            let name = env.get_object_array_element(&names, i as i32).map(JString::from);
            let name = name.and_then(|n| env.get_string(&n).map(String::from));
            CString::new(name.unwrap_or_default()).unwrap_or_default()
        })
        .collect();
    let files: Vec<NeutrinoFile> = names
        .iter()
        .zip(fd)
        .map(|(name, fd)| NeutrinoFile { path: std::ptr::null(), name: name.as_ptr(), fd })
        .collect();
    unsafe { neutrino_set_clipboard_files(c, files.as_ptr(), files.len()) };
}

#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_setVolume(_: JNIEnv, _: JClass, h: jlong, v: jfloat) {
    if let Some(a) = app(h) {
        a.volume.store(v.to_bits(), Ordering::Relaxed);
    }
}

/// Fills `out` (14 longs): frames, skipped, decoder resets, resent,
/// duplicates, rtt µs, input µs, input messages (from the core), then
/// frames shown, bytes received, latency µs (host capture → on screen, -1
/// until the clocks are synced), network µs (-1 likewise), audio buffer ms,
/// input event → the first picture after it µs.
#[no_mangle]
pub extern "system" fn Java_dev_neutrino_client_Native_stats(env: JNIEnv, _: JClass, h: jlong, out: JLongArray) {
    let Some(a) = app(h) else { return };
    let c = a.client.load(Ordering::Acquire);
    let mut s = NeutrinoStats::default();
    if !c.is_null() {
        unsafe { neutrino_get_stats(c, &mut s) };
    }
    let v = a.video.stats();
    let vals: [i64; 14] = [
        s.frames as i64,
        s.frames_skipped as i64,
        s.decoder_resets as i64,
        s.resent as i64,
        s.duplicates as i64,
        s.rtt_us,
        s.input_us,
        s.input_messages as i64,
        v.shown,
        v.bytes,
        v.latency_us,
        v.network_us,
        s.sound_ms as i64,
        s.picture_us,
    ];
    let _ = env.set_long_array_region(&out, 0, &vals);
}
