//! What the host plays, for the client: the sound of every app but this one,
//! taken before it reaches an output device, so neither the device's volume
//! nor its mute changes what the client hears. Windows hands it over in the
//! wire format (`neutrino_proto::audio`: 48 kHz stereo 16-bit), and it goes
//! out in 5ms chunks as they fill.
//!
//! While a session asks for it, the host's speakers are muted, re-muted if
//! anything unmutes them, and restored at the end. A change of default device
//! (headphones plugged in) is followed at once.

use crate::timer::Event;
use crate::Result;
use neutrino_proto::audio::{CHANNELS, CHUNK_FRAMES, RATE};
use std::sync::atomic::{AtomicBool, Ordering};
use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;
use windows::core::{implement, Interface, Ref, GUID, HRESULT};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient,
    IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, BLOB, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::System::Variant::VT_BLOB;

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUBTYPE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

/// Captures until dropped (which also restores the speakers).
pub struct Audio {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Audio {
    /// Starts capturing. `on_chunk` gets each 5ms of interleaved stereo
    /// samples; `mute` says whether the host's speakers should be muted;
    /// `log` reports device trouble (capture retries every second).
    pub fn start(
        mute: Arc<AtomicBool>,
        mut on_chunk: impl FnMut(&[i16]) + Send + 'static,
        log: impl Fn(String) + Send + 'static,
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let s = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let _ = crate::priority::raise_thread();
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                let mut speakers = Speakers::default();
                while !s.load(Ordering::Relaxed) {
                    if let Err(e) = capture(&s, &mute, &mut speakers, &mut on_chunk) {
                        log(format!("audio: {e}"));
                        std::thread::sleep(std::time::Duration::from_secs(1));
                    }
                }
                speakers.restore();
            })
            .map_err(|e| crate::Error(format!("spawning the audio thread: {e}")))?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The speakers we muted, to unmute exactly those at the end.
#[derive(Default)]
struct Speakers {
    muted: Option<(String, IAudioEndpointVolume)>,
}

impl Speakers {
    /// Mutes the default device if `want` (and it isn't already), and
    /// restores one that no longer should be.
    fn apply(&mut self, want: bool) -> Result<()> {
        if !want {
            self.restore();
            return Ok(());
        }
        let (device, id) = default_device()?;
        if self.muted.as_ref().is_some_and(|(was, _)| *was != id) {
            self.restore();
        }
        let v: IAudioEndpointVolume = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|e| crate::Error(format!("speaker volume: {e}")))?;
        if !unsafe { v.GetMute() }.map(|m| m.as_bool()).unwrap_or(true) {
            unsafe { v.SetMute(true, core::ptr::null()) }
                .map_err(|e| crate::Error(format!("muting the speakers: {e}")))?;
            // The user's own mute is theirs.
            if self.muted.is_none() {
                self.muted = Some((id, v));
            }
        }
        Ok(())
    }

    fn restore(&mut self) {
        if let Some((_, v)) = self.muted.take() {
            unsafe {
                let _ = v.SetMute(false, core::ptr::null());
            }
        }
    }
}

fn default_device() -> Result<(IMMDevice, String)> {
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| crate::Error(format!("audio devices: {e}")))?;
        let d = e
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| crate::Error(format!("no audio output: {e}")))?;
        let id = d.GetId().map_err(|e| crate::Error(e.to_string()))?;
        let s = id.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id.0 as _));
        Ok((d, s))
    }
}

/// How a format holds one sample.
#[derive(Clone, Copy)]
pub enum Sample {
    F32,
    I16,
    I32,
}

/// Hears that the capture is ready.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Ready(Arc<Event>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Ready_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        self.0.set();
        Ok(())
    }
}

/// The sound of every app but this one (which plays the client's microphone).
fn every_app() -> Result<IAudioClient> {
    let failed = |e| crate::Error(format!("app sound: {e}"));
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: unsafe { GetCurrentProcessId() },
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // Points at `params`, so it must not free what it holds.
    let mut v = ManuallyDrop::new(PROPVARIANT::default());
    unsafe {
        let v = &mut *v.Anonymous.Anonymous;
        v.vt = VT_BLOB;
        v.Anonymous.blob = BLOB {
            cbSize: size_of_val(&params) as u32,
            pBlobData: &raw mut params as *mut u8,
        };
    }
    let ready = Arc::new(Event::new()?);
    let handler: IActivateAudioInterfaceCompletionHandler = Ready(Arc::clone(&ready)).into();
    let (mut result, mut client) = (HRESULT(0), None);
    unsafe {
        let op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*v),
            &handler,
        )
        .map_err(failed)?;
        ready.wait_ms(5000);
        op.GetActivateResult(&mut result, &mut client).map_err(failed)?;
    }
    result.ok().map_err(failed)?;
    client.ok_or_else(|| crate::Error("app sound: nothing to capture".into()))?.cast().map_err(failed)
}

/// Captures until stopped.
fn capture(
    stop: &AtomicBool,
    mute: &AtomicBool,
    speakers: &mut Speakers,
    on_chunk: &mut impl FnMut(&[i16]),
) -> Result<()> {
    let client = every_app()?;
    let block = (CHANNELS * size_of::<i16>()) as u16;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * block as u32,
        nBlockAlign: block,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let event = Event::new()?;
    let cap: IAudioCaptureClient = unsafe {
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                100_000, // 10ms of buffer, in 100ns units
                0,
                &format,
                None,
            )
            .map_err(|e| crate::Error(format!("loopback: {e}")))?;
        client.SetEventHandle(event.handle()).map_err(|e| crate::Error(e.to_string()))?;
        client.GetService().map_err(|e| crate::Error(e.to_string()))?
    };
    unsafe { client.Start() }.map_err(|e| crate::Error(format!("loopback start: {e}")))?;
    let mut chunk: Vec<i16> = Vec::with_capacity(CHUNK_FRAMES * CHANNELS * 2);
    let mut last_check: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        // Keep the speakers as asked. Without any there's nothing to mute.
        if last_check.is_none_or(|t| t.elapsed().as_millis() >= 250) {
            last_check = Some(Instant::now());
            let _ = speakers.apply(mute.load(Ordering::Relaxed));
        }
        event.wait_ms(100);
        loop {
            let mut data = core::ptr::null_mut();
            let (mut frames, mut flags) = (0u32, 0u32);
            if unsafe { cap.GetNextPacketSize() }.map_err(|e| crate::Error(format!("loopback read: {e}")))? == 0 {
                break;
            }
            unsafe { cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }
                .map_err(|e| crate::Error(format!("loopback read: {e}")))?;
            let samples = frames as usize * CHANNELS;
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                chunk.resize(chunk.len() + samples, 0);
            } else {
                chunk.extend_from_slice(unsafe { core::slice::from_raw_parts(data as *const i16, samples) });
            }
            unsafe { cap.ReleaseBuffer(frames) }.map_err(|e| crate::Error(e.to_string()))?;
            while chunk.len() >= CHUNK_FRAMES * CHANNELS {
                on_chunk(&chunk[..CHUNK_FRAMES * CHANNELS]);
                chunk.drain(..CHUNK_FRAMES * CHANNELS);
            }
        }
    }
    unsafe {
        let _ = client.Stop();
    }
    Ok(())
}

/// (rate, channels, sample type) of a WASAPI format.
pub unsafe fn describe(fmt: *const WAVEFORMATEX) -> Result<(u32, usize, Sample)> {
    let f = unsafe { &*fmt };
    let tag = match f.wFormatTag {
        WAVE_FORMAT_EXTENSIBLE => {
            let x = unsafe { &*(fmt as *const WAVEFORMATEXTENSIBLE) };
            let sub = x.SubFormat;
            if sub == SUBTYPE_FLOAT {
                WAVE_FORMAT_IEEE_FLOAT
            } else if sub == SUBTYPE_PCM {
                WAVE_FORMAT_PCM
            } else {
                0
            }
        }
        t => t,
    };
    let sample = match (tag, f.wBitsPerSample) {
        (WAVE_FORMAT_IEEE_FLOAT, 32) => Sample::F32,
        (WAVE_FORMAT_PCM, 16) => Sample::I16,
        (WAVE_FORMAT_PCM, 32) => Sample::I32,
        (t, b) => {
            return Err(crate::Error(format!(
                "unsupported audio format (tag {t}, {b} bits)"
            )))
        }
    };
    Ok((f.nSamplesPerSec, f.nChannels as usize, sample))
}
