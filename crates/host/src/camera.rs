//! The client's camera, as a camera on this PC ("Neutrino Camera"): H.264
//! from the client, decoded into the shared memory that the camera's DLL
//! (`neutrino-camera`, run by Windows' camera service) shows apps.
//!
//! The camera exists while the client offers one; the client only films
//! while an app here asks for pictures.

use crate::error::Context;
use crate::timer::{Event, Timer};
use crate::{clock, config, ipc, Error, Result};
use neutrino_camera::frame::{self, Writer, HEIGHT, WIDTH};
use neutrino_proto::camera::Playout;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, IMFMediaType, IMFSample, IMFTransform, IMFVirtualCamera, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFCreateVirtualCamera, MFMediaType_Video, MFStartup, MFVideoFormat_H264,
    MFVideoFormat_NV12, MFVirtualCameraAccess_AllUsers, MFVirtualCameraLifetime_Session,
    MFVirtualCameraType_SoftwareCameraSource, MFSTARTUP_NOSOCKET, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_VERSION,
};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Registry::{RegDeleteTreeW, RegSetKeyValueW, HKEY_LOCAL_MACHINE, REG_SZ};

pub const DLL: &str = "neutrino_camera.dll";
/// How often to look whether an app asks for pictures, and how long after
/// it last did the client stops filming.
const LOOK: Duration = Duration::from_millis(50);
const HOLD: Duration = Duration::from_secs(1);
/// Waiting for a message can take this much too long; the rest of the way to
/// a frame's time goes by a precise timer.
const COARSE_US: u64 = 20_000;

enum Msg {
    On(bool),
    Buffer(u16),
    /// And when it arrived.
    Frame(Vec<u8>, u64),
}

/// The session's camera; dropping it takes the camera away.
pub struct Camera {
    tx: Option<Sender<Msg>>,
    thread: Option<JoinHandle<()>>,
}

impl Camera {
    /// `wanted` hears when apps start and stop using the camera, `trouble`
    /// why it doesn't work.
    pub fn start(
        wanted: impl FnMut(bool) + Send + 'static,
        trouble: impl FnMut(String) + Send + 'static,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("camera".into())
            .spawn(move || run(&rx, wanted, trouble))
            .map_err(|e| Error(format!("spawning the camera thread: {e}")))?;
        Ok(Self {
            tx: Some(tx),
            thread: Some(thread),
        })
    }

    pub fn set(&self, on: bool) {
        self.send(Msg::On(on));
    }

    /// How long to hold frames so they show evenly; 0 shows them as they come.
    pub fn buffer(&self, ms: u16) {
        self.send(Msg::Buffer(ms));
    }

    /// The next frame from the client.
    pub fn push(&self, frame: &[u8]) {
        self.send(Msg::Frame(frame.to_vec(), clock::now_us()));
    }

    fn send(&self, m: Msg) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(m);
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(rx: &Receiver<Msg>, mut wanted: impl FnMut(bool), mut trouble: impl FnMut(String)) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut live: Option<Virtual> = None;
    let mut in_use = false;
    let mut playout = Playout::default();
    let precise = Timer::new().and_then(|t| Ok((t, Event::new()?)));
    loop {
        let mut wait = LOOK;
        if let Some(due) = playout.due() {
            let us = due.saturating_sub(clock::now_us());
            wait = wait.min(Duration::from_micros(us.saturating_sub(COARSE_US)));
            if let (1..=COARSE_US, Ok((timer, never))) = (us, &precise) {
                timer.wait_or(us as f64, never);
            }
        }
        let m = match rx.recv_timeout(wait) {
            Err(RecvTimeoutError::Disconnected) => return,
            m => m.ok(),
        };
        match m {
            Some(Msg::On(true)) if live.is_none() => match Virtual::plug_in() {
                Ok(v) => {
                    crate::engine::log("camera: on");
                    live = Some(v);
                }
                Err(e) => trouble(format!("The camera doesn't work on this PC: {e}.")),
            },
            Some(Msg::On(false)) => {
                if live.take().is_some() {
                    crate::engine::log("camera: off");
                }
            }
            // What's still on its way once no app is watching isn't shown to
            // the next one.
            Some(Msg::Frame(f, at)) if in_use => playout.push(&f, at),
            Some(Msg::Buffer(ms)) => playout.set_hold(ms),
            _ => {}
        }
        while let Some(f) = playout.next(clock::now_us()) {
            if let Some(Err(e)) = live.as_mut().map(|v| v.show(&f)) {
                live = None;
                trouble(format!("The camera stopped on this PC: {e}."));
            }
        }
        let now = live.as_mut().is_some_and(Virtual::in_use);
        if now != in_use {
            in_use = now;
            playout.clear();
            crate::engine::log(if now { "camera: in use" } else { "camera: not in use" });
            if let (false, Some(v)) = (now, &live) {
                v.memory.write(frame::black);
            }
            wanted(now);
        }
    }
}

struct Virtual {
    camera: IMFVirtualCamera,
    memory: Writer,
    decoder: Decoder,
    /// When an app last asked for a picture.
    asked: Option<Instant>,
}

impl Virtual {
    fn plug_in() -> Result<Self> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.ctx("MFStartup")?;
        let class = register()?;
        let memory = Writer::create(&ipc::security(frame::MEMORY_SDDL)?, &ipc::security(frame::EVENT_SDDL)?)
            .ctx("camera memory")?;
        let decoder = Decoder::new()?;
        let camera = unsafe {
            MFCreateVirtualCamera(
                MFVirtualCameraType_SoftwareCameraSource,
                MFVirtualCameraLifetime_Session,
                MFVirtualCameraAccess_AllUsers,
                w!("Neutrino Camera"),
                &HSTRING::from(class),
                None,
            )
        }
        .ctx("MFCreateVirtualCamera")?;
        unsafe { camera.Start(None) }.ctx("starting the virtual camera")?;
        Ok(Self {
            camera,
            memory,
            decoder,
            asked: None,
        })
    }

    fn in_use(&mut self) -> bool {
        if self.memory.asked() {
            self.asked = Some(Instant::now());
        }
        self.asked.is_some_and(|t| t.elapsed() < HOLD)
    }

    fn show(&mut self, access_unit: &[u8]) -> Result<()> {
        self.decoder.decode(access_unit, &self.memory)
    }
}

impl Drop for Virtual {
    fn drop(&mut self) {
        let _ = unsafe { self.camera.Remove() };
    }
}

/// Puts the DLL where Windows' camera service can read it (it can't read a
/// user's folders) and registers its class. Returns the class id.
fn register() -> Result<String> {
    let from = std::env::current_exe()
        .map_err(|e| Error(format!("finding neutrino.exe: {e}")))?
        .with_file_name(DLL);
    let to = config::dir().join(DLL);
    let new = std::fs::read(&from).map_err(|e| Error(format!("reading {}: {e}", from.display())))?;
    if std::fs::read(&to).ok().as_ref() != Some(&new) {
        // The camera service keeps the old one open, but lets it be renamed.
        let old = to.with_extension("old");
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(&to, &old);
        std::fs::write(&to, &new).map_err(|e| Error(format!("writing {}: {e}", to.display())))?;
    }
    let class = class();
    let key = HSTRING::from(format!("{CLASSES}\\{class}\\InprocServer32"));
    for (name, value) in [("", to.display().to_string()), ("ThreadingModel", "Both".into())] {
        let v: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
        unsafe {
            RegSetKeyValueW(
                HKEY_LOCAL_MACHINE,
                &key,
                &HSTRING::from(name),
                REG_SZ.0,
                Some(v.as_ptr() as _),
                (v.len() * 2) as u32,
            )
        }
        .ok()
        .ctx("registering the camera")?;
    }
    Ok(class)
}

const CLASSES: &str = "Software\\Classes\\CLSID";

fn class() -> String {
    format!("{{{:?}}}", neutrino_camera::CLSID)
}

/// Undoes `register`, if it was ever done.
pub fn unregister() -> Result<()> {
    let r = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(format!("{CLASSES}\\{}", class()))) };
    if r == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    r.ok().ctx("unregistering the camera")
}

/// Windows' own H.264 decoder, one picture out per access unit in.
struct Decoder {
    mft: IMFTransform,
    out: IMFSample,
    /// Row length and rows of the decoded picture, once known.
    layout: Option<(usize, usize)>,
}

impl Decoder {
    fn new() -> Result<Self> {
        unsafe {
            let mft: IMFTransform =
                CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER).ctx("the H.264 decoder")?;
            mft.GetAttributes()
                .and_then(|a| a.SetUINT32(&MF_LOW_LATENCY, 1))
                .ctx("decoder low latency")?;
            let t = MFCreateMediaType().ctx("MFCreateMediaType")?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ctx("camera type")?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).ctx("camera type")?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, (WIDTH as u64) << 32 | HEIGHT as u64)
                .ctx("camera type")?;
            mft.SetInputType(0, &t, 0).ctx("decoder input")?;
            let mut d = Self {
                mft,
                out: MFCreateSample().ctx("MFCreateSample")?,
                layout: None,
            };
            d.set_output()?;
            d.mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .ctx("decoder start")?;
            d.mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .ctx("decoder start")?;
            Ok(d)
        }
    }

    /// Asks for NV12, and makes the buffer it's decoded into.
    fn set_output(&mut self) -> Result<()> {
        unsafe {
            let mut i = 0;
            let t: IMFMediaType = loop {
                let t = self.mft.GetOutputAvailableType(0, i).ctx("decoder NV12 output")?;
                if t.GetGUID(&MF_MT_SUBTYPE) == Ok(MFVideoFormat_NV12) {
                    break t;
                }
                i += 1;
            };
            self.mft.SetOutputType(0, &t, 0).ctx("decoder output")?;
            let size = t.GetUINT64(&MF_MT_FRAME_SIZE).ctx("decoded size")?;
            let (w, h) = ((size >> 32) as usize, size as u32 as usize);
            let stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(w, |s| s as usize);
            if w < WIDTH || h < HEIGHT || stride < w {
                return Err(Error(format!("the client's camera is {w}x{h}")));
            }
            self.layout = Some((stride, h));
            let need = self.mft.GetOutputStreamInfo(0).ctx("decoder output size")?.cbSize;
            self.out.RemoveAllBuffers().ctx("decoder buffer")?;
            self.out
                .AddBuffer(&MFCreateMemoryBuffer(need).ctx("decoder buffer")?)
                .ctx("decoder buffer")
        }
    }

    fn decode(&mut self, access_unit: &[u8], to: &Writer) -> Result<()> {
        unsafe {
            let buf = MFCreateMemoryBuffer(access_unit.len() as u32).ctx("camera frame")?;
            let mut p = core::ptr::null_mut();
            buf.Lock(&mut p, None, None).ctx("camera frame")?;
            core::ptr::copy_nonoverlapping(access_unit.as_ptr(), p, access_unit.len());
            buf.Unlock().ctx("camera frame")?;
            buf.SetCurrentLength(access_unit.len() as u32).ctx("camera frame")?;
            let sample = MFCreateSample().ctx("camera frame")?;
            sample.AddBuffer(&buf).ctx("camera frame")?;
            self.mft.ProcessInput(0, &sample, 0).ctx("decoding")?;
            loop {
                // The decoder adds to what the buffer holds.
                self.out
                    .GetBufferByIndex(0)
                    .and_then(|b| b.SetCurrentLength(0))
                    .ctx("decoder buffer")?;
                let mut out = [MFT_OUTPUT_DATA_BUFFER {
                    pSample: core::mem::ManuallyDrop::new(Some(self.out.clone())),
                    ..Default::default()
                }];
                let mut status = 0;
                let r = self.mft.ProcessOutput(0, &mut out, &mut status);
                let [o] = out;
                drop(core::mem::ManuallyDrop::into_inner(o.pSample));
                drop(core::mem::ManuallyDrop::into_inner(o.pEvents));
                match r {
                    Ok(()) => self.show(to)?,
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.set_output()?,
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(e) => return Err(e).ctx("decoding"),
                }
            }
        }
    }

    /// Copies the decoded picture to the shared memory, rows packed.
    fn show(&self, to: &Writer) -> Result<()> {
        let Some((stride, rows)) = self.layout else {
            return Ok(());
        };
        unsafe {
            let buf = self.out.GetBufferByIndex(0).ctx("decoded frame")?;
            let (mut p, mut len) = (core::ptr::null_mut(), 0);
            buf.Lock(&mut p, None, Some(&mut len)).ctx("decoded frame")?;
            let picture = core::slice::from_raw_parts(p, len as usize);
            if picture.len() >= stride * rows * 3 / 2 {
                let (luma, chroma) = picture.split_at(stride * rows);
                to.write(|out| {
                    let (l, c) = out.split_at_mut(WIDTH * HEIGHT);
                    for (to, from) in l.chunks_exact_mut(WIDTH).zip(luma.chunks_exact(stride)) {
                        to.copy_from_slice(&from[..WIDTH]);
                    }
                    for (to, from) in c.chunks_exact_mut(WIDTH).zip(chroma.chunks_exact(stride)) {
                        to.copy_from_slice(&from[..WIDTH]);
                    }
                });
            }
            buf.Unlock().ctx("decoded frame")
        }
    }
}
