//! The messages a session carries over the transport (`link`).
//!
//! - `link::VIDEO`: one message per encoded frame, a [`VideoHeader`] and the
//!   frame's Annex-B bitstream.
//! - `link::CONTROL`: [`Ctl`] messages, a tag byte then the body.
//! - `link::AUDIO`: `audio::AudioChunk`.
//!
//! Client to host, `link::VIDEO` carries its camera (one H.264 access unit
//! per message, Annex-B, parameter sets with every IDR, always
//! `CAMERA_WIDTH`×`CAMERA_HEIGHT`) and `link::AUDIO` its microphone
//! (`audio::RATE`, mono, 16-bit samples, up to `audio::MIC_MAX` a message).

use crate::input::{InputBatch, InputEvent};
use crate::wire::{Reader, WireError, Writer};

/// Largest clipboard text sent: it has to fit the control channel's ring.
pub const CLIPBOARD_MAX: usize = 2 << 20;

pub const CAMERA_WIDTH: usize = 1280;
pub const CAMERA_HEIGHT: usize = 720;

pub const VIDEO_HEADER_LEN: usize = 26;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoHeader {
    pub frame_id: u32,
    pub width: u16,
    pub height: u16,
    /// The frame references nothing: decoding can start here.
    pub idr: bool,
    /// When DWM presented the image (host clock, µs).
    pub capture_us: u64,
    /// After `capture_us`.
    pub encode_start_off_us: u32,
    pub encode_end_off_us: u32,
}

impl VideoHeader {
    pub fn write(&self) -> [u8; VIDEO_HEADER_LEN] {
        let mut b = [0u8; VIDEO_HEADER_LEN];
        let mut w = Writer::new(&mut b);
        let _ = w.u32(self.frame_id);
        let _ = w.u16(self.width);
        let _ = w.u16(self.height);
        let _ = w.u8(if self.idr { 3 } else { 1 });
        let _ = w.u8(0);
        let _ = w.u64(self.capture_us);
        let _ = w.u32(self.encode_start_off_us);
        let _ = w.u32(self.encode_end_off_us);
        b
    }

    /// Reads the header at the start of a video message.
    pub fn read(msg: &[u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(msg);
        let frame_id = r.u32()?;
        let width = r.u16()?;
        let height = r.u16()?;
        let idr = match r.u8()? {
            1 => false,
            3 => true,
            _ => return Err(WireError::Invalid("frame type")),
        };
        let _flags = r.u8()?;
        Ok(Self {
            frame_id,
            width,
            height,
            idr,
            capture_us: r.u64()?,
            encode_start_off_us: r.u32()?,
            encode_end_off_us: r.u32()?,
        })
    }
}

const TAG_INPUT: u8 = 1;
const TAG_CLIPBOARD: u8 = 2;
const TAG_DECODER_RESET: u8 = 3;
const TAG_INPUT_INJECTED: u8 = 4;
const TAG_NOTICE: u8 = 5;
const TAG_MIC_WANTED: u8 = 6;
const TAG_CAMERA_WANTED: u8 = 7;
const TAG_BUFFERS: u8 = 8;
const TAG_RUMBLE: u8 = 9;
const TAG_LOCAL_POINTER: u8 = 10;
const TAG_POINTER_SHAPE: u8 = 11;
const TAG_POINTER_AT: u8 = 12;
const TAG_OFFER: u8 = 13;
const TAG_TAKE: u8 = 14;

/// A control-channel message.
#[derive(Debug, Clone, Copy)]
pub enum Ctl<'a> {
    /// Client → host: input events, injected the moment they arrive.
    Input(InputBatch<'a>),
    /// Both ways: clipboard text (UTF-8, `\n` line endings).
    Clipboard(&'a str),
    /// Client → host: the decoder lost its state; the next frame must be
    /// an IDR.
    DecoderReset,
    /// Host → client: when the input sent at `client_ts_us` was injected.
    InputInjected { client_ts_us: u64, inject_us: u64 },
    /// Host → client: something the user asked for that the host can't do,
    /// in words for them.
    Notice(&'a str),
    /// Host → client: whether an app on the host is using the client's
    /// microphone, or camera; it's only sent while one is.
    MicWanted(bool),
    CameraWanted(bool),
    /// Client → host: how long the host holds the client's camera and
    /// microphone to even out their arrival, ms. 0: frames show as they
    /// come, sound waits as long as it lately needed.
    Buffers { camera_ms: u16, mic_ms: u16 },
    /// Host → client: how hard gamepad `index` shakes from now on: its
    /// strong (low) and weak (high) motor, 0 for still.
    Rumble { index: u8, strong: u8, weak: u8 },
    /// Client → host: whether the client draws the pointer. The host then
    /// leaves it out of the picture and sends the next two instead.
    LocalPointer(bool),
    /// Host → client: what the pointer looks like, premultiplied BGRA.
    PointerShape {
        width: u16,
        height: u16,
        hot_x: u16,
        hot_y: u16,
        image: &'a [u8],
    },
    /// Host → client: where the pointer's hotspot was in the picture once
    /// mouse movements adding up to `moved` (wrapping) had been injected.
    PointerAt {
        x: i32,
        y: i32,
        visible: bool,
        moved: (i32, i32),
    },
    /// Both ways: an image or files were copied, `bytes` in all (`transfer`).
    Offer { id: u32, image: bool, bytes: u64 },
    /// Both ways: send what that offer was for.
    Take(u32),
}

impl<'a> Ctl<'a> {
    pub fn read(msg: &'a [u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(msg);
        let m = match r.u8()? {
            TAG_INPUT => Ctl::Input(InputBatch::decode(r.rest())?),
            TAG_CLIPBOARD => Ctl::Clipboard(
                core::str::from_utf8(r.rest()).map_err(|_| WireError::Invalid("clipboard utf-8"))?,
            ),
            TAG_DECODER_RESET => Ctl::DecoderReset,
            TAG_INPUT_INJECTED => Ctl::InputInjected {
                client_ts_us: r.u64()?,
                inject_us: r.u64()?,
            },
            TAG_NOTICE => {
                Ctl::Notice(core::str::from_utf8(r.rest()).map_err(|_| WireError::Invalid("notice utf-8"))?)
            }
            TAG_MIC_WANTED => Ctl::MicWanted(r.u8()? != 0),
            TAG_CAMERA_WANTED => Ctl::CameraWanted(r.u8()? != 0),
            TAG_BUFFERS => Ctl::Buffers {
                camera_ms: r.u16()?,
                mic_ms: r.u16()?,
            },
            TAG_RUMBLE => Ctl::Rumble {
                index: crate::input::read_pad(&mut r)?,
                strong: r.u8()?,
                weak: r.u8()?,
            },
            TAG_LOCAL_POINTER => Ctl::LocalPointer(r.u8()? != 0),
            TAG_POINTER_SHAPE => {
                let (width, height, hot_x, hot_y) = (r.u16()?, r.u16()?, r.u16()?, r.u16()?);
                let image = r.rest();
                if image.is_empty() || image.len() != width as usize * height as usize * 4 {
                    return Err(WireError::Invalid("pointer shape"));
                }
                Ctl::PointerShape {
                    width,
                    height,
                    hot_x,
                    hot_y,
                    image,
                }
            }
            TAG_POINTER_AT => Ctl::PointerAt {
                x: r.i32()?,
                y: r.i32()?,
                visible: r.u8()? != 0,
                moved: (r.i32()?, r.i32()?),
            },
            TAG_OFFER => Ctl::Offer {
                id: r.u32()?,
                image: r.u8()? != 0,
                bytes: r.u64()?,
            },
            TAG_TAKE => Ctl::Take(r.u32()?),
            _ => return Err(WireError::Invalid("control tag")),
        };
        r.finish()?;
        Ok(m)
    }

    /// Encodes into `out` (replacing its contents).
    pub fn write(&self, out: &mut Vec<u8>) {
        out.clear();
        match *self {
            Ctl::Input(_) => unreachable!("use Ctl::write_input"),
            Ctl::Clipboard(t) => {
                out.push(TAG_CLIPBOARD);
                out.extend_from_slice(t.as_bytes());
            }
            Ctl::DecoderReset => out.push(TAG_DECODER_RESET),
            Ctl::MicWanted(on) => out.extend([TAG_MIC_WANTED, on as u8]),
            Ctl::CameraWanted(on) => out.extend([TAG_CAMERA_WANTED, on as u8]),
            Ctl::Buffers { camera_ms, mic_ms } => {
                out.push(TAG_BUFFERS);
                out.extend_from_slice(&camera_ms.to_le_bytes());
                out.extend_from_slice(&mic_ms.to_le_bytes());
            }
            Ctl::Offer { id, image, bytes } => {
                out.push(TAG_OFFER);
                out.extend(id.to_le_bytes());
                out.push(image as u8);
                out.extend(bytes.to_le_bytes());
            }
            Ctl::Take(id) => {
                out.push(TAG_TAKE);
                out.extend(id.to_le_bytes());
            }
            Ctl::LocalPointer(on) => out.extend([TAG_LOCAL_POINTER, on as u8]),
            Ctl::PointerShape {
                width,
                height,
                hot_x,
                hot_y,
                image,
            } => {
                out.push(TAG_POINTER_SHAPE);
                out.extend([width, height, hot_x, hot_y].iter().flat_map(|v| v.to_le_bytes()));
                out.extend_from_slice(image);
            }
            Ctl::PointerAt { x, y, visible, moved } => {
                out.push(TAG_POINTER_AT);
                out.extend([x, y].iter().flat_map(|v| v.to_le_bytes()));
                out.push(visible as u8);
                out.extend([moved.0, moved.1].iter().flat_map(|v| v.to_le_bytes()));
            }
            Ctl::Rumble { index, strong, weak } => out.extend([TAG_RUMBLE, index, strong, weak]),
            Ctl::Notice(t) => {
                out.push(TAG_NOTICE);
                out.extend_from_slice(t.as_bytes());
            }
            Ctl::InputInjected {
                client_ts_us,
                inject_us,
            } => {
                out.push(TAG_INPUT_INJECTED);
                out.extend_from_slice(&client_ts_us.to_le_bytes());
                out.extend_from_slice(&inject_us.to_le_bytes());
            }
        }
    }

    /// Encodes `Ctl::Input` with these events.
    pub fn write_input(client_ts_us: u64, events: &[InputEvent], out: &mut Vec<u8>) -> Result<(), WireError> {
        out.clear();
        out.resize(1 + 9 + events.len() * InputEvent::MAX_LEN, 0);
        out[0] = TAG_INPUT;
        let n = {
            let mut w = Writer::new(&mut out[1..]);
            crate::input::write_batch(client_ts_us, events, &mut w)?;
            w.len()
        };
        out.truncate(1 + n);
        Ok(())
    }
}
