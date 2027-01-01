//! The camera as Media Foundation sees it: a live source with one video
//! stream, 1280×720 NV12 at 30 fps.
//!
//! An app's requests for a picture queue up; the stream's own thread
//! answers each one as soon as the host has a new picture, or with the last
//! one again if none comes for a while, so an app never waits on a camera
//! that stopped sending.

use crate::activate::attributes;
use crate::frame::{black, Reader, BYTES, FPS, HEIGHT, WIDTH};
use core::ffi::c_void;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use windows::Win32::Foundation::{ERROR_SET_NOT_FOUND, E_INVALIDARG, E_POINTER};
use windows::Win32::Media::KernelStreaming::{
    IKsControl, IKsControl_Impl, KSCAMERAPROFILE_Legacy, KSIDENTIFIER, PINNAME_VIDEO_CAPTURE,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows_core::{implement, w, ComObject, IUnknown, Interface, Ref, Result, GUID, HRESULT};

/// The last picture is shown again after this long without a new one.
const REPEAT_MS: u32 = 100;
const STREAM_ID: u32 = 0;

fn shut_down() -> windows_core::Error {
    MF_E_SHUTDOWN.into()
}

/// Two u32s in one attribute, as sizes and ratios are stored.
fn pair(a: u32, b: u32) -> u64 {
    (a as u64) << 32 | b as u64
}

/// Reports "no such property": the camera has no controls.
fn no_property() -> Result<()> {
    Err(HRESULT::from_win32(ERROR_SET_NOT_FOUND.0).into())
}

macro_rules! ks_control {
    ($t:ty) => {
        impl IKsControl_Impl for $t {
            fn KsProperty(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> Result<()> {
                no_property()
            }
            fn KsMethod(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> Result<()> {
                no_property()
            }
            fn KsEvent(&self, _: *const KSIDENTIFIER, _: u32, _: *mut c_void, _: u32, _: *mut u32) -> Result<()> {
                no_property()
            }
        }
    };
}

/// Both objects hand their events to a queue Windows provides.
macro_rules! event_generator {
    ($t:ty) => {
        impl IMFMediaEventGenerator_Impl for $t {
            fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
                // Can wait: not under a lock.
                let q = self.events()?;
                unsafe { q.GetEvent(flags.0) }
            }
            fn BeginGetEvent(&self, callback: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
                unsafe { self.events()?.BeginGetEvent(callback.as_ref(), state.as_ref()) }
            }
            fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
                unsafe { self.events()?.EndGetEvent(result.as_ref()) }
            }
            fn QueueEvent(&self, met: u32, ty: *const GUID, status: HRESULT, value: *const PROPVARIANT) -> Result<()> {
                unsafe { self.events()?.QueueEventParamVar(met, ty, status, value) }
            }
        }
    };
}

// ---- the source

#[implement(IMFMediaSourceEx, IMFGetService, IKsControl, IMFSampleAllocatorControl)]
pub struct Source {
    items: IMFAttributes,
    live: Mutex<Option<Live>>,
}

/// What a source has until it's shut down.
struct Live {
    events: IMFMediaEventQueue,
    description: IMFPresentationDescriptor,
    stream: ComObject<Stream>,
}

impl Source {
    /// `given`: what Windows set on the activation object.
    pub fn create(given: &IMFAttributes) -> Result<IMFMediaSourceEx> {
        let items = attributes()?;
        unsafe {
            given.CopyAllItems(&items)?;
            let profile = MFCreateSensorProfile(&KSCAMERAPROFILE_Legacy, 0, None)?;
            profile.AddProfileFilter(STREAM_ID, w!("((RES==;FRT<=30,1;SUT==))"))?;
            let profiles = MFCreateSensorProfileCollection()?;
            profiles.AddProfile(&profile)?;
            items.SetUnknown(&MF_DEVICEMFT_SENSORPROFILE_COLLECTION, &profiles)?;
        }
        let stream = ComObject::new(Stream::new()?);
        let events = unsafe { MFCreateEventQueue()? };
        let description = unsafe { MFCreatePresentationDescriptor(Some(&[Some(stream.description.clone())]))? };
        let source = ComObject::new(Source {
            items,
            live: Mutex::new(Some(Live {
                events,
                description,
                stream: stream.clone(),
            })),
        });
        let source: IMFMediaSourceEx = source.into_interface();
        stream.lock().source = Some(source.cast()?);
        Ok(source)
    }

    fn lock(&self) -> MutexGuard<'_, Option<Live>> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn events(&self) -> Result<IMFMediaEventQueue> {
        self.lock().as_ref().map(|l| l.events.clone()).ok_or_else(shut_down)
    }

    fn stream(&self) -> Result<ComObject<Stream>> {
        self.lock().as_ref().map(|l| l.stream.clone()).ok_or_else(shut_down)
    }
}

event_generator!(Source_Impl);
ks_control!(Source_Impl);

impl IMFMediaSource_Impl for Source_Impl {
    fn GetCharacteristics(&self) -> Result<u32> {
        Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
    }

    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        let live = self.lock();
        unsafe { live.as_ref().ok_or_else(shut_down)?.description.Clone() }
    }

    fn Start(
        &self,
        chosen: Ref<IMFPresentationDescriptor>,
        time_format: *const GUID,
        _from: *const PROPVARIANT,
    ) -> Result<()> {
        let chosen = chosen.ok()?;
        if !time_format.is_null() && unsafe { *time_format } != GUID::zeroed() {
            return Err(E_INVALIDARG.into());
        }
        let guard = self.lock();
        let live = guard.as_ref().ok_or_else(shut_down)?;
        unsafe {
            let mut on = Default::default();
            let mut want = None;
            chosen.GetStreamDescriptorByIndex(0, &mut on, &mut want)?;
            let running = live.stream.lock().worker.is_some();
            if on.as_bool() {
                let kind = want.ok_or(E_POINTER)?.GetMediaTypeHandler()?.GetCurrentMediaType()?;
                live.description.SelectStream(0)?;
                let what = if running { MEUpdatedStream } else { MENewStream };
                let stream: IUnknown = live.stream.to_interface();
                live.events
                    .QueueEventParamUnk(what.0 as u32, &GUID::zeroed(), HRESULT(0), &stream)?;
                live.stream.start(&kind)?;
            } else {
                live.description.DeselectStream(0)?;
                if running {
                    live.stream.stop()?;
                }
            }
            let now = PROPVARIANT::from(MFGetSystemTime());
            live.events
                .QueueEventParamVar(MESourceStarted.0 as u32, &GUID::zeroed(), HRESULT(0), &now)
        }
    }

    fn Stop(&self) -> Result<()> {
        let guard = self.lock();
        let live = guard.as_ref().ok_or_else(shut_down)?;
        live.stream.stop()?;
        unsafe {
            live.description.DeselectStream(0)?;
            let now = PROPVARIANT::from(MFGetSystemTime());
            live.events
                .QueueEventParamVar(MESourceStopped.0 as u32, &GUID::zeroed(), HRESULT(0), &now)
        }
    }

    fn Pause(&self) -> Result<()> {
        Err(MF_E_INVALID_STATE_TRANSITION.into())
    }

    fn Shutdown(&self) -> Result<()> {
        let live = self.lock().take().ok_or_else(shut_down)?;
        live.stream.shut_down();
        unsafe { live.events.Shutdown() }
    }
}

impl IMFMediaSourceEx_Impl for Source_Impl {
    fn GetSourceAttributes(&self) -> Result<IMFAttributes> {
        Ok(self.items.clone())
    }

    fn GetStreamAttributes(&self, id: u32) -> Result<IMFAttributes> {
        if id != STREAM_ID {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        Ok(self.stream()?.items.clone())
    }

    /// Pictures are made in ordinary memory: no GPU to share.
    fn SetD3DManager(&self, _manager: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }
}

impl IMFGetService_Impl for Source_Impl {
    fn GetService(&self, _service: *const GUID, _iid: *const GUID, _out: *mut *mut c_void) -> Result<()> {
        Err(MF_E_UNSUPPORTED_SERVICE.into())
    }
}

impl IMFSampleAllocatorControl_Impl for Source_Impl {
    fn SetDefaultAllocator(&self, id: u32, allocator: Ref<IUnknown>) -> Result<()> {
        if id != STREAM_ID {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        let a: IMFVideoSampleAllocator = allocator.ok()?.cast()?;
        self.stream()?.lock().allocator = Some(a);
        Ok(())
    }

    fn GetAllocatorUsage(&self, id: u32, input: *mut u32, usage: *mut MFSampleAllocatorUsage) -> Result<()> {
        if input.is_null() || usage.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *input = id;
            *usage = MFSampleAllocatorUsage_UsesProvidedAllocator;
        }
        Ok(())
    }
}

// ---- its stream

#[implement(IMFMediaStream2, IKsControl)]
pub struct Stream {
    items: IMFAttributes,
    description: IMFStreamDescriptor,
    state: Mutex<StreamState>,
}

struct StreamState {
    events: Option<IMFMediaEventQueue>,
    source: Option<IMFMediaSource>,
    /// Makes the buffers Windows can pass between processes.
    allocator: Option<IMFVideoSampleAllocator>,
    worker: Option<Arc<Requests>>,
}

impl Stream {
    fn new() -> Result<Self> {
        let items = attributes()?;
        let description = unsafe {
            items.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
            items.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, STREAM_ID)?;
            items.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
            items.SetUINT32(&MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES, MFFrameSourceTypes_Color.0 as u32)?;

            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, pair(WIDTH as u32, HEIGHT as u32))?;
            t.SetUINT64(&MF_MT_FRAME_RATE, pair(FPS, 1))?;
            t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
            t.SetUINT32(&MF_MT_DEFAULT_STRIDE, WIDTH as u32)?;
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
            t.SetUINT32(&MF_MT_FIXED_SIZE_SAMPLES, 1)?;
            t.SetUINT32(&MF_MT_SAMPLE_SIZE, BYTES as u32)?;
            t.SetUINT32(&MF_MT_AVG_BITRATE, BYTES as u32 * 8 * FPS)?;
            t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            let d = MFCreateStreamDescriptor(STREAM_ID, &[Some(t.clone())])?;
            d.GetMediaTypeHandler()?.SetCurrentMediaType(&t)?;
            d
        };
        Ok(Self {
            items,
            description,
            state: Mutex::new(StreamState {
                events: Some(unsafe { MFCreateEventQueue()? }),
                source: None,
                allocator: None,
                worker: None,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, StreamState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn events(&self) -> Result<IMFMediaEventQueue> {
        self.lock().events.clone().ok_or_else(shut_down)
    }

    fn start(&self, kind: &IMFMediaType) -> Result<()> {
        let mut s = self.lock();
        let events = s.events.clone().ok_or_else(shut_down)?;
        if s.worker.is_none() {
            let allocator = s.allocator.clone().ok_or(MF_E_NOT_INITIALIZED)?;
            unsafe { allocator.InitializeSampleAllocator(10, kind)? };
            let requests = Arc::new(Requests::default());
            let job = Job {
                requests: Arc::clone(&requests),
                events: events.clone(),
                allocator,
            };
            std::thread::Builder::new()
                .name("neutrino-camera".into())
                .spawn(move || job.run())
                .map_err(|_| MF_E_NOT_INITIALIZED)?;
            s.worker = Some(requests);
        }
        unsafe { events.QueueEventParamVar(MEStreamStarted.0 as u32, &GUID::zeroed(), HRESULT(0), core::ptr::null()) }
    }

    fn stop(&self) -> Result<()> {
        let mut s = self.lock();
        let events = s.events.clone().ok_or_else(shut_down)?;
        if let Some(r) = s.worker.take() {
            r.close();
        }
        unsafe { events.QueueEventParamVar(MEStreamStopped.0 as u32, &GUID::zeroed(), HRESULT(0), core::ptr::null()) }
    }

    fn shut_down(&self) {
        let mut s = self.lock();
        if let Some(r) = s.worker.take() {
            r.close();
        }
        if let Some(e) = s.events.take() {
            let _ = unsafe { e.Shutdown() };
        }
        s.source = None;
        s.allocator = None;
    }
}

event_generator!(Stream_Impl);
ks_control!(Stream_Impl);

impl IMFMediaStream_Impl for Stream_Impl {
    fn GetMediaSource(&self) -> Result<IMFMediaSource> {
        self.lock().source.clone().ok_or_else(shut_down)
    }

    fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
        Ok(self.description.clone())
    }

    fn RequestSample(&self, token: Ref<IUnknown>) -> Result<()> {
        let s = self.lock();
        if s.events.is_none() {
            return Err(shut_down());
        }
        match &s.worker {
            Some(r) => {
                r.add(token.cloned());
                Ok(())
            }
            None => Err(MF_E_MEDIA_SOURCE_WRONGSTATE.into()),
        }
    }
}

impl IMFMediaStream2_Impl for Stream_Impl {
    fn SetStreamState(&self, state: MF_STREAM_STATE) -> Result<()> {
        let running = self.lock().worker.is_some();
        match state {
            MF_STREAM_STATE_RUNNING if !running => {
                let kind = unsafe { self.description.GetMediaTypeHandler()?.GetCurrentMediaType()? };
                self.start(&kind)
            }
            MF_STREAM_STATE_STOPPED if running => self.stop(),
            MF_STREAM_STATE_RUNNING | MF_STREAM_STATE_STOPPED => Ok(()),
            _ => Err(MF_E_INVALID_STATE_TRANSITION.into()),
        }
    }

    fn GetStreamState(&self) -> Result<MF_STREAM_STATE> {
        Ok(if self.lock().worker.is_some() {
            MF_STREAM_STATE_RUNNING
        } else {
            MF_STREAM_STATE_STOPPED
        })
    }
}

// ---- answering requests

/// Requests for a picture, each with the token to give back with it.
#[derive(Default)]
struct Requests {
    waiting: Mutex<Waiting>,
    changed: Condvar,
}

#[derive(Default)]
struct Waiting {
    tokens: VecDeque<Option<IUnknown>>,
    closed: bool,
}

// Media Foundation's objects are free-threaded.
unsafe impl Send for Waiting {}

impl Requests {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn add(&self, token: Option<IUnknown>) {
        self.lock().tokens.push_back(token);
        self.changed.notify_one();
    }

    fn close(&self) {
        self.lock().closed = true;
        self.changed.notify_one();
    }

    fn closed(&self) -> bool {
        self.lock().closed
    }

    /// The next request, or None once closed.
    fn next(&self) -> Option<Option<IUnknown>> {
        let mut w = self.lock();
        loop {
            if w.closed {
                return None;
            }
            if let Some(t) = w.tokens.pop_front() {
                return Some(t);
            }
            w = self.changed.wait(w).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct Job {
    requests: Arc<Requests>,
    events: IMFMediaEventQueue,
    allocator: IMFVideoSampleAllocator,
}
unsafe impl Send for Job {}

impl Job {
    fn run(self) {
        let mut picture = vec![0u8; BYTES];
        let mut spare = vec![0u8; BYTES];
        black(&mut picture);
        let mut reader = None;
        while let Some(token) = self.requests.next() {
            if reader.is_none() {
                reader = Reader::open().ok();
            }
            match &reader {
                Some(r) => {
                    r.ask();
                    r.wait(REPEAT_MS);
                    if r.read(&mut spare) {
                        core::mem::swap(&mut picture, &mut spare);
                    }
                }
                None => std::thread::sleep(std::time::Duration::from_millis(REPEAT_MS as u64)),
            }
            if self.requests.closed() {
                break;
            }
            if self.answer(&picture, token).is_err() && self.requests.closed() {
                break;
            }
        }
        let _ = unsafe { self.allocator.UninitializeSampleAllocator() };
    }

    fn answer(&self, picture: &[u8], token: Option<IUnknown>) -> Result<()> {
        unsafe {
            // Every buffer is with an app: one comes back shortly.
            let sample = loop {
                match self.allocator.AllocateSample() {
                    Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY && !self.requests.closed() => {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    r => break r?,
                }
            };
            sample.SetSampleTime(MFGetSystemTime())?;
            sample.SetSampleDuration(10_000_000 / FPS as i64)?;
            copy(picture, &sample.GetBufferByIndex(0)?)?;
            if let Some(t) = token {
                sample.SetUnknown(&MFSampleExtension_Token, &t)?;
            }
            self.events
                .QueueEventParamUnk(MEMediaSample.0 as u32, &GUID::zeroed(), HRESULT(0), &sample)
        }
    }
}

/// Copies a packed NV12 picture into a buffer with its own row length.
unsafe fn copy(picture: &[u8], buffer: &IMFMediaBuffer) -> Result<()> {
    unsafe {
        let b: IMF2DBuffer2 = buffer.cast()?;
        let (mut row, mut pitch) = (core::ptr::null_mut(), 0i32);
        let (mut start, mut len) = (core::ptr::null_mut(), 0u32);
        b.Lock2DSize(MF2DBuffer_LockFlags_Write, &mut row, &mut pitch, &mut start, &mut len)?;
        // The chroma rows follow the luma rows at the same pitch.
        for (i, line) in picture.chunks_exact(WIDTH).enumerate() {
            core::ptr::copy_nonoverlapping(line.as_ptr(), row.offset(i as isize * pitch as isize), WIDTH);
        }
        b.Unlock2D()?;
        buffer.SetCurrentLength(b.GetContiguousLength()?)
    }
}
