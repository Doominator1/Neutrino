//! Audio: what the host plays, as raw PCM (no codec, so no codec delay).
//!
//! One fixed format on the wire: 48 kHz, stereo, 16-bit little-endian,
//! interleaved, in 5ms chunks of 240 frames (960 bytes), one message each
//! on the `link::AUDIO` channel, numbered so the client keeps time.

use crate::wire::{Reader, WireError, Writer};

pub const RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// Frames per chunk (5ms).
pub const CHUNK_FRAMES: usize = 240;
pub const CHUNK_BYTES: usize = CHUNK_FRAMES * CHANNELS * 2;
/// Microphone samples in one message at most (20ms).
pub const MIC_MAX: usize = 960;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioChunk {
    /// Chunk number, counting up by one per 5ms of audio played.
    pub seq: u32,
    /// `CHUNK_FRAMES` interleaved stereo frames.
    pub samples: [i16; CHUNK_FRAMES * CHANNELS],
}

impl AudioChunk {
    pub const LEN: usize = 4 + CHUNK_BYTES;

    pub fn write(&self, w: &mut Writer) -> Result<(), WireError> {
        w.u32(self.seq)?;
        for s in self.samples {
            w.i16(s)?;
        }
        Ok(())
    }
    pub fn read(body: &[u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(body);
        let seq = r.u32()?;
        let mut samples = [0i16; CHUNK_FRAMES * CHANNELS];
        for s in &mut samples {
            *s = r.i16()?;
        }
        r.finish()?;
        Ok(Self { seq, samples })
    }
}
