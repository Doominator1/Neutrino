//! NVENC HEVC encoder on a D3D11 device.
//!
//! One configuration, no alternatives: HEVC Main, P1, ultra-low-latency
//! tuning, IPPP with infinite GOP (IDRs only when asked for), CBR at the
//! target with peaks to 1.2× and a VBV of two frames, so no single frame
//! (a scene change) can be much bigger than two average ones. A frame that
//! never reached the client is invalidated as a reference: the next frame
//! predicts from an older one instead of needing a keyframe.
//! Input is the duplication texture itself, ARGB, converted to YUV inside
//! NVENC. Whole frames, read with a blocking lock. The bitrate changes live,
//! without a keyframe.

pub mod sys;

use crate::error::fail;
use crate::Result;
use std::collections::HashMap;
use core::ffi::{c_void, CStr};
use core::ptr;
use sys::*;
use windows::core::{s, w, Interface};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

// ---- constants the header defines as macros or `static const` -------------

const fn struct_ver(v: u32) -> u32 {
    NVENCAPI_VERSION | (v << 16) | (0x7 << 28)
}
const FUNCTION_LIST_VER: u32 = struct_ver(2);
const OPEN_SESSION_EX_VER: u32 = struct_ver(1);
const CAPS_PARAM_VER: u32 = struct_ver(1);
const PRESET_CONFIG_VER: u32 = struct_ver(4) | (1 << 31);
const CONFIG_VER: u32 = struct_ver(8) | (1 << 31);
const INITIALIZE_PARAMS_VER: u32 = struct_ver(6) | (1 << 31);
const CREATE_BITSTREAM_BUFFER_VER: u32 = struct_ver(1);
const REGISTER_RESOURCE_VER: u32 = struct_ver(4);
const MAP_INPUT_RESOURCE_VER: u32 = struct_ver(4);
const PIC_PARAMS_VER: u32 = struct_ver(6) | (1 << 31);
const LOCK_BITSTREAM_VER: u32 = struct_ver(1) | (1 << 31);
const RECONFIGURE_PARAMS_VER: u32 = struct_ver(1) | (1 << 31);
const INFINITE_GOPLENGTH: u32 = 0xffff_ffff;

const fn guid(d1: u32, d2: u16, d3: u16, d4: [u8; 8]) -> GUID {
    GUID {
        Data1: d1,
        Data2: d2,
        Data3: d3,
        Data4: d4,
    }
}
const CODEC_HEVC: GUID = guid(
    0x790cdc88,
    0x4522,
    0x4d7b,
    [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03],
);
const HEVC_PROFILE_MAIN: GUID = guid(
    0xb514c39a,
    0xb55b,
    0x40fa,
    [0x87, 0x8f, 0xf1, 0x25, 0x3b, 0x4d, 0xfd, 0xec],
);
const PRESET_P1: GUID = guid(
    0xfc0a8d3e,
    0x45f8,
    0x4cf8,
    [0x80, 0xc7, 0x29, 0x88, 0x71, 0x59, 0x0e, 0xbf],
);

/// Duplication textures registered at once: DWM rotates through a few.
const MAX_REGISTERED: usize = 8;

// ---- status handling -------------------------------------------------------

fn status_name(s: NVENCSTATUS) -> &'static str {
    match s {
        NV_ENC_SUCCESS => "SUCCESS",
        NV_ENC_ERR_NO_ENCODE_DEVICE => "NO_ENCODE_DEVICE",
        NV_ENC_ERR_UNSUPPORTED_DEVICE => "UNSUPPORTED_DEVICE",
        NV_ENC_ERR_INVALID_ENCODERDEVICE => "INVALID_ENCODERDEVICE",
        NV_ENC_ERR_INVALID_DEVICE => "INVALID_DEVICE",
        NV_ENC_ERR_DEVICE_NOT_EXIST => "DEVICE_NOT_EXIST",
        NV_ENC_ERR_INVALID_PTR => "INVALID_PTR",
        NV_ENC_ERR_INVALID_EVENT => "INVALID_EVENT",
        NV_ENC_ERR_INVALID_PARAM => "INVALID_PARAM",
        NV_ENC_ERR_INVALID_CALL => "INVALID_CALL",
        NV_ENC_ERR_OUT_OF_MEMORY => "OUT_OF_MEMORY",
        NV_ENC_ERR_ENCODER_NOT_INITIALIZED => "ENCODER_NOT_INITIALIZED",
        NV_ENC_ERR_UNSUPPORTED_PARAM => "UNSUPPORTED_PARAM",
        NV_ENC_ERR_LOCK_BUSY => "LOCK_BUSY",
        NV_ENC_ERR_NOT_ENOUGH_BUFFER => "NOT_ENOUGH_BUFFER",
        NV_ENC_ERR_INVALID_VERSION => "INVALID_VERSION",
        NV_ENC_ERR_MAP_FAILED => "MAP_FAILED",
        NV_ENC_ERR_NEED_MORE_INPUT => "NEED_MORE_INPUT",
        NV_ENC_ERR_ENCODER_BUSY => "ENCODER_BUSY",
        NV_ENC_ERR_EVENT_NOT_REGISTERD => "EVENT_NOT_REGISTERED",
        NV_ENC_ERR_GENERIC => "GENERIC",
        NV_ENC_ERR_INCOMPATIBLE_CLIENT_KEY => "INCOMPATIBLE_CLIENT_KEY",
        NV_ENC_ERR_UNIMPLEMENTED => "UNIMPLEMENTED",
        NV_ENC_ERR_RESOURCE_REGISTER_FAILED => "RESOURCE_REGISTER_FAILED",
        NV_ENC_ERR_RESOURCE_NOT_REGISTERED => "RESOURCE_NOT_REGISTERED",
        NV_ENC_ERR_RESOURCE_NOT_MAPPED => "RESOURCE_NOT_MAPPED",
        NV_ENC_ERR_NEED_MORE_OUTPUT => "NEED_MORE_OUTPUT",
        _ => "UNKNOWN",
    }
}

/// Calls an entry of the function list. Every entry we use is checked for
/// null once at load time.
macro_rules! nv {
    ($api:expr, $f:ident ( $($arg:expr),* $(,)? )) => {
        unsafe { ($api.$f.unwrap())($($arg),*) }
    };
}

// ---- library loading -------------------------------------------------------

type CreateInstanceFn = unsafe extern "system" fn(*mut NV_ENCODE_API_FUNCTION_LIST) -> NVENCSTATUS;
type MaxVersionFn = unsafe extern "system" fn(*mut u32) -> NVENCSTATUS;

fn load_api() -> Result<(HMODULE, NV_ENCODE_API_FUNCTION_LIST)> {
    let lib = unsafe { LoadLibraryW(w!("nvEncodeAPI64.dll")) }.map_err(|e| {
        crate::Error(format!(
            "loading nvEncodeAPI64.dll: {e}. Is the NVIDIA driver installed?"
        ))
    })?;
    let (Some(max_ver), Some(create)) = (
        unsafe { GetProcAddress(lib, s!("NvEncodeAPIGetMaxSupportedVersion")) },
        unsafe { GetProcAddress(lib, s!("NvEncodeAPICreateInstance")) },
    ) else {
        return fail("nvEncodeAPI64.dll is missing its entry points");
    };
    let max_ver: MaxVersionFn = unsafe { core::mem::transmute(max_ver) };
    let create: CreateInstanceFn = unsafe { core::mem::transmute(create) };

    let mut v = 0u32;
    let st = unsafe { max_ver(&mut v) };
    if st != NV_ENC_SUCCESS {
        return fail(format!(
            "NvEncodeAPIGetMaxSupportedVersion: {}",
            status_name(st)
        ));
    }
    let (drv_major, drv_minor) = (v >> 4, v & 0xF);
    if (drv_major, drv_minor) < (NVENCAPI_MAJOR_VERSION, NVENCAPI_MINOR_VERSION) {
        return fail(format!(
            "the NVIDIA driver supports NVENC API {drv_major}.{drv_minor}, Neutrino needs {NVENCAPI_MAJOR_VERSION}.{NVENCAPI_MINOR_VERSION} \
             (driver 531.61 or newer). Update the driver."
        ));
    }

    let mut api = NV_ENCODE_API_FUNCTION_LIST {
        version: FUNCTION_LIST_VER,
        ..Default::default()
    };
    let st = unsafe { create(&mut api) };
    if st != NV_ENC_SUCCESS {
        return fail(format!("NvEncodeAPICreateInstance: {}", status_name(st)));
    }
    let used = [
        api.nvEncOpenEncodeSessionEx.is_some(),
        api.nvEncGetEncodeCaps.is_some(),
        api.nvEncGetEncodePresetConfigEx.is_some(),
        api.nvEncInitializeEncoder.is_some(),
        api.nvEncCreateBitstreamBuffer.is_some(),
        api.nvEncDestroyBitstreamBuffer.is_some(),
        api.nvEncRegisterResource.is_some(),
        api.nvEncUnregisterResource.is_some(),
        api.nvEncMapInputResource.is_some(),
        api.nvEncUnmapInputResource.is_some(),
        api.nvEncEncodePicture.is_some(),
        api.nvEncLockBitstream.is_some(),
        api.nvEncUnlockBitstream.is_some(),
        api.nvEncReconfigureEncoder.is_some(),
        api.nvEncInvalidateRefFrames.is_some(),
        api.nvEncDestroyEncoder.is_some(),
        api.nvEncGetLastErrorString.is_some(),
    ];
    if used.contains(&false) {
        return fail("NVENC function list is incomplete");
    }
    Ok((lib, api))
}

// ---- encoder ---------------------------------------------------------------

/// Reference frames kept, so up to this many frames in a row can be
/// invalidated before the encoder has to fall back on intra coding.
const DPB_FRAMES: u32 = 4;

fn set_rate(rc: &mut NV_ENC_RC_PARAMS, mbps: f64, fps: u32) {
    let bits = (mbps * 1e6) as u32;
    rc.averageBitRate = bits;
    rc.maxBitRate = (bits as f64 * 1.2) as u32;
    rc.vbvBufferSize = bits / fps.max(1) * 2;
    rc.vbvInitialDelay = rc.vbvBufferSize;
}

#[derive(Debug, Clone, Copy)]
pub struct Settings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Starting bitrate.
    pub mbps: f64,
}

pub struct Encoder {
    api: NV_ENCODE_API_FUNCTION_LIST,
    enc: *mut c_void,
    _lib: HMODULE,
    settings: Settings,
    /// Kept for `nvEncReconfigureEncoder`; `init.encodeConfig` points at `config`.
    config: Box<NV_ENC_CONFIG>,
    init: NV_ENC_INITIALIZE_PARAMS,
    bitstream: NV_ENC_OUTPUT_PTR,
    /// Registered duplication textures, by their COM pointer.
    registered: HashMap<usize, NV_ENC_REGISTERED_PTR>,
    out: Vec<u8>,
    frame_idx: u32,
}

// The encoder session is owned and used by one thread at a time.
unsafe impl Send for Encoder {}

impl Encoder {
    /// Opens an NVENC session on `device`, verifies the hardware supports
    /// everything Neutrino relies on, and initializes the one configuration.
    pub fn new(device: &ID3D11Device, settings: Settings) -> Result<Self> {
        let (lib, api) = load_api()?;

        let mut open = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
            version: OPEN_SESSION_EX_VER,
            deviceType: NV_ENC_DEVICE_TYPE_DIRECTX,
            device: device.as_raw(),
            apiVersion: NVENCAPI_VERSION,
            ..Default::default()
        };
        let mut enc = ptr::null_mut();
        let st = nv!(api, nvEncOpenEncodeSessionEx(&mut open, &mut enc));
        if st != NV_ENC_SUCCESS {
            return fail(format!(
                "nvEncOpenEncodeSessionEx: {} (consumer GPUs allow a limited number of concurrent sessions)",
                status_name(st)
            ));
        }

        let mut e = Self {
            api,
            enc,
            _lib: lib,
            settings,
            config: Box::default(),
            init: NV_ENC_INITIALIZE_PARAMS::default(),
            bitstream: ptr::null_mut(),
            registered: HashMap::new(),
            out: Vec::with_capacity(4 << 20),
            frame_idx: 0,
        };
        e.check_caps()?;
        e.initialize()?;

        let mut bb = NV_ENC_CREATE_BITSTREAM_BUFFER {
            version: CREATE_BITSTREAM_BUFFER_VER,
            ..Default::default()
        };
        e.check(
            "nvEncCreateBitstreamBuffer",
            nv!(e.api, nvEncCreateBitstreamBuffer(e.enc, &mut bb)),
        )?;
        e.bitstream = bb.bitstreamBuffer;
        Ok(e)
    }

    fn check(&self, what: &str, st: NVENCSTATUS) -> Result<()> {
        if st == NV_ENC_SUCCESS {
            return Ok(());
        }
        let detail = nv!(self.api, nvEncGetLastErrorString(self.enc));
        let detail = if detail.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(detail) }
                .to_string_lossy()
                .into_owned()
        };
        fail(format!("{what}: {} {detail}", status_name(st)))
    }

    fn cap(&self, which: NV_ENC_CAPS) -> Result<i32> {
        let mut p = NV_ENC_CAPS_PARAM {
            version: CAPS_PARAM_VER,
            capsToQuery: which,
            ..Default::default()
        };
        let mut v = 0i32;
        self.check(
            "nvEncGetEncodeCaps",
            nv!(
                self.api,
                nvEncGetEncodeCaps(self.enc, CODEC_HEVC, &mut p, &mut v)
            ),
        )?;
        Ok(v)
    }

    fn check_caps(&self) -> Result<()> {
        let s = &self.settings;
        if self.cap(NV_ENC_CAPS_SUPPORT_DYN_BITRATE_CHANGE)? == 0 {
            return fail("this GPU's HEVC encoder lacks dynamic bitrate change");
        }
        let (mw, mh) = (
            self.cap(NV_ENC_CAPS_WIDTH_MAX)?,
            self.cap(NV_ENC_CAPS_HEIGHT_MAX)?,
        );
        if s.width as i32 > mw || s.height as i32 > mh {
            return fail(format!(
                "{}x{} exceeds the HEVC encoder's {mw}x{mh}",
                s.width, s.height
            ));
        }
        Ok(())
    }

    fn initialize(&mut self) -> Result<()> {
        let s = self.settings;

        let mut preset = NV_ENC_PRESET_CONFIG {
            version: PRESET_CONFIG_VER,
            presetCfg: NV_ENC_CONFIG {
                version: CONFIG_VER,
                ..Default::default()
            },
            ..Default::default()
        };
        self.check(
            "nvEncGetEncodePresetConfigEx",
            nv!(
                self.api,
                nvEncGetEncodePresetConfigEx(
                    self.enc,
                    CODEC_HEVC,
                    PRESET_P1,
                    NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY,
                    &mut preset
                )
            ),
        )?;

        let mut cfg = preset.presetCfg;
        cfg.version = CONFIG_VER;
        cfg.profileGUID = HEVC_PROFILE_MAIN;
        cfg.gopLength = INFINITE_GOPLENGTH;
        cfg.frameIntervalP = 1;

        let rc = &mut cfg.rcParams;
        rc.rateControlMode = NV_ENC_PARAMS_RC_CBR;
        set_rate(rc, s.mbps, s.fps);
        rc.multiPass = NV_ENC_MULTI_PASS_DISABLED;
        rc.set_enableLookahead(0);

        let hevc = unsafe { &mut cfg.encodeCodecConfig.hevcConfig };
        hevc.level = NV_ENC_LEVEL_AUTOSELECT as u32;
        hevc.tier = NV_ENC_TIER_HEVC_MAIN as u32;
        hevc.idrPeriod = INFINITE_GOPLENGTH;
        hevc.set_chromaFormatIDC(1);
        hevc.set_pixelBitDepthMinus8(0);
        hevc.set_repeatSPSPPS(1);
        hevc.set_outputAUD(0);
        hevc.set_enableIntraRefresh(0);
        hevc.maxNumRefFramesInDPB = DPB_FRAMES;
        // BT.709 limited range, the client's decode matrix.
        let vui = &mut hevc.hevcVUIParameters;
        vui.videoSignalTypePresentFlag = 1;
        vui.videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
        vui.videoFullRangeFlag = 0;
        vui.colourDescriptionPresentFlag = 1;
        vui.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
        vui.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
        vui.colourMatrix = NV_ENC_VUI_MATRIX_COEFFS_BT709;

        let init = NV_ENC_INITIALIZE_PARAMS {
            version: INITIALIZE_PARAMS_VER,
            encodeGUID: CODEC_HEVC,
            presetGUID: PRESET_P1,
            encodeWidth: s.width,
            encodeHeight: s.height,
            darWidth: s.width,
            darHeight: s.height,
            frameRateNum: s.fps,
            frameRateDen: 1,
            enableEncodeAsync: 0,
            enablePTD: 1,
            maxEncodeWidth: s.width,
            maxEncodeHeight: s.height,
            tuningInfo: NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY,
            ..Default::default()
        };
        *self.config = cfg;
        self.init = init;
        self.init.encodeConfig = &mut *self.config;
        let st = nv!(self.api, nvEncInitializeEncoder(self.enc, &mut self.init));
        self.check("nvEncInitializeEncoder", st)
    }

    /// Changes the bitrate from the next frame on. No keyframe, no reset.
    pub fn set_bitrate(&mut self, mbps: f64) -> Result<()> {
        set_rate(&mut self.config.rcParams, mbps, self.settings.fps);
        let mut p = NV_ENC_RECONFIGURE_PARAMS {
            version: RECONFIGURE_PARAMS_VER,
            reInitEncodeParams: self.init,
            ..Default::default()
        };
        self.check(
            "nvEncReconfigureEncoder",
            nv!(self.api, nvEncReconfigureEncoder(self.enc, &mut p)),
        )
    }

    /// The frame encoded with `timestamp` never reached the client: stop
    /// predicting from it.
    pub fn invalidate(&mut self, timestamp: u64) -> Result<()> {
        self.check(
            "nvEncInvalidateRefFrames",
            nv!(self.api, nvEncInvalidateRefFrames(self.enc, timestamp)),
        )
    }

    fn input(&mut self, tex: &ID3D11Texture2D) -> Result<NV_ENC_REGISTERED_PTR> {
        let key = tex.as_raw() as usize;
        if let Some(&r) = self.registered.get(&key) {
            return Ok(r);
        }
        if self.registered.len() >= MAX_REGISTERED {
            self.unregister_all();
        }
        let mut r = NV_ENC_REGISTER_RESOURCE {
            version: REGISTER_RESOURCE_VER,
            resourceType: NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX,
            width: self.settings.width,
            height: self.settings.height,
            pitch: 0,
            subResourceIndex: 0,
            resourceToRegister: tex.as_raw(),
            bufferFormat: NV_ENC_BUFFER_FORMAT_ARGB,
            bufferUsage: NV_ENC_INPUT_IMAGE,
            ..Default::default()
        };
        self.check(
            "nvEncRegisterResource (duplication texture)",
            nv!(self.api, nvEncRegisterResource(self.enc, &mut r)),
        )?;
        self.registered.insert(key, r.registeredResource);
        Ok(r.registeredResource)
    }

    /// Forgets every registered texture (the duplication was reopened).
    pub fn unregister_all(&mut self) {
        for (_, r) in self.registered.drain() {
            nv!(self.api, nvEncUnregisterResource(self.enc, r));
        }
    }

    /// Encodes `tex` (a duplication frame, held until this returns) and
    /// returns the whole frame's bitstream.
    pub fn encode(&mut self, tex: &ID3D11Texture2D, timestamp: u64, force_idr: bool) -> Result<&[u8]> {
        let input = self.input(tex)?;
        let mut map = NV_ENC_MAP_INPUT_RESOURCE {
            version: MAP_INPUT_RESOURCE_VER,
            registeredResource: input,
            ..Default::default()
        };
        self.check(
            "nvEncMapInputResource",
            nv!(self.api, nvEncMapInputResource(self.enc, &mut map)),
        )?;

        let mut pic = NV_ENC_PIC_PARAMS {
            version: PIC_PARAMS_VER,
            inputWidth: self.settings.width,
            inputHeight: self.settings.height,
            inputPitch: self.settings.width,
            encodePicFlags: if force_idr {
                (NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS) as u32
            } else {
                0
            },
            frameIdx: self.frame_idx,
            inputTimeStamp: timestamp,
            inputBuffer: map.mappedResource,
            outputBitstream: self.bitstream,
            bufferFmt: map.mappedBufferFmt,
            pictureStruct: NV_ENC_PIC_STRUCT_FRAME,
            ..Default::default()
        };
        self.frame_idx = self.frame_idx.wrapping_add(1);
        let result = (|| {
            self.check(
                "nvEncEncodePicture",
                nv!(self.api, nvEncEncodePicture(self.enc, &mut pic)),
            )?;
            let mut lock = NV_ENC_LOCK_BITSTREAM {
                version: LOCK_BITSTREAM_VER,
                outputBitstream: self.bitstream,
                ..Default::default()
            };
            self.check(
                "nvEncLockBitstream",
                nv!(self.api, nvEncLockBitstream(self.enc, &mut lock)),
            )?;
            let data = unsafe {
                core::slice::from_raw_parts(
                    lock.bitstreamBufferPtr as *const u8,
                    lock.bitstreamSizeInBytes as usize,
                )
            };
            self.out.clear();
            self.out.extend_from_slice(data);
            self.check(
                "nvEncUnlockBitstream",
                nv!(self.api, nvEncUnlockBitstream(self.enc, self.bitstream)),
            )
        })();
        let st = nv!(
            self.api,
            nvEncUnmapInputResource(self.enc, map.mappedResource)
        );
        result?;
        self.check("nvEncUnmapInputResource", st)?;
        Ok(&self.out)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.unregister_all();
        if !self.bitstream.is_null() {
            nv!(
                self.api,
                nvEncDestroyBitstreamBuffer(self.enc, self.bitstream)
            );
        }
        nv!(self.api, nvEncDestroyEncoder(self.enc));
    }
}
