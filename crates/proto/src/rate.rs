//! Bitrate: congestion control from the transport's own view of the link.
//!
//! Once per encoded frame the host looks at the video channel: how many
//! chunks are outstanding and how many of them are late (`link`). Healthy
//! (at most 100 outstanding, or at most 15% of them late), the bitrate
//! climbs every 30 frames by `0.15 × step` Mbps, the step growing by 2
//! each time up to 5, so the longer the link stays clean the faster it
//! climbs. Congested, it's cut to 70% of the best rate the link has carried
//! (measured from what went out), on the first such frame and every 60th
//! after.
//!
//! The ceiling is the client's max bitrate setting ([`ceiling`]).

use crate::control::MaxBitrate;

pub const MIN_MBPS: f64 = 2.0;
pub const START_MBPS: f64 = 10.0;
/// The most NVENC HEVC is asked for (level 6.2 High tier): the ceiling of
/// "Unlimited", and of any setting above it.
pub const ENCODER_MAX_MBPS: f64 = 800.0;
/// Dynamic: bits per pixel per frame. Small frames are what keep delivery
/// even (fewer packets per frame to lose or queue); 0.04 is 5 Mbps at
/// 1080p60, a rate that streams with no visible stutter, and it scales with
/// the stream's resolution and frame rate.
pub const DYNAMIC_BITS_PER_PIXEL: f64 = 0.04;

/// The congestion controller's ceiling for `max` on a `width × height @ fps`
/// stream, in Mbps.
pub fn ceiling(max: MaxBitrate, width: u32, height: u32, fps: u32) -> f64 {
    match max {
        MaxBitrate::Dynamic => width as f64 * height as f64 * fps as f64 * DYNAMIC_BITS_PER_PIXEL / 1e6,
        MaxBitrate::Mbps(m) => m as f64,
        MaxBitrate::Unlimited => ENCODER_MAX_MBPS,
    }
    .min(ENCODER_MAX_MBPS)
}

const HEALTHY_OUTSTANDING: u32 = 100;
const LATE_FRACTION: f64 = 0.15;
const GROW_EVERY: u32 = 30;
const CUT_EVERY: u32 = 60;
const STEP_MBPS: f64 = 0.15;
const MAX_STEP: u32 = 5;
const CUT: f64 = 0.7;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    Grew,
    /// Congested: (outstanding, late) at the cut.
    Cut { outstanding: u32, late: u32 },
}

#[derive(Debug, Clone)]
pub struct Congestion {
    target: f64,
    best: f64,
    step: u32,
    good: u32,
    bad: u32,
    last_bytes: u64,
    last_us: u64,
    min: f64,
    max: f64,
}

impl Congestion {
    /// `bytes_sent` and `now_us` start the first goodput measurement;
    /// `max` is the ceiling.
    pub fn new(bytes_sent: u64, now_us: u64, max: f64) -> Self {
        let mut c = Self {
            target: START_MBPS,
            best: START_MBPS,
            step: 1,
            good: 0,
            bad: 0,
            last_bytes: bytes_sent,
            last_us: now_us,
            min: MIN_MBPS,
            max,
        };
        c.set_max(max);
        c
    }

    /// A new ceiling (the setting or the stream changed). The floor is
    /// never above it.
    pub fn set_max(&mut self, max: f64) {
        self.max = max;
        self.min = MIN_MBPS.min(max);
        self.target = self.target.min(max);
        self.best = self.best.min(max);
    }

    pub fn max(&self) -> f64 {
        self.max
    }

    pub fn mbps(&self) -> f64 {
        self.target.clamp(self.min, self.max)
    }

    /// One encoded frame. `bytes_sent` is the channel's first-transmission
    /// byte count so far.
    pub fn on_frame(&mut self, outstanding: u32, late: u32, bytes_sent: u64, now_us: u64) -> Option<Change> {
        let healthy = outstanding <= HEALTHY_OUTSTANDING
            || late as f64 / outstanding as f64 <= LATE_FRACTION;
        if healthy {
            self.good += 1;
            if !self.good.is_multiple_of(GROW_EVERY) {
                return None;
            }
            self.bad = 0;
            let secs = now_us.saturating_sub(self.last_us) as f64 / 1e6;
            if secs > 0.0 {
                let sent = bytes_sent.saturating_sub(self.last_bytes) as f64 * 8.0 / (1 << 20) as f64;
                self.best = self.best.max(sent / secs);
            }
            self.last_bytes = bytes_sent;
            self.last_us = now_us;
            self.target = (self.target + STEP_MBPS * self.step.min(MAX_STEP) as f64).min(self.max);
            self.step += 2;
            Some(Change::Grew)
        } else {
            let n = self.bad;
            self.bad += 1;
            if !n.is_multiple_of(CUT_EVERY) {
                return None;
            }
            self.best *= CUT;
            self.target = self.best.max(self.min);
            self.good = 0;
            Some(Change::Cut { outstanding, late })
        }
    }
}

/// Most chunks a frame may add to the video channel's backlog; past this
/// the host skips the frame instead of encoding it.
pub fn backlog_limit(max_mbps: f64) -> u32 {
    if max_mbps < 20.0 {
        1500
    } else if max_mbps < 30.0 {
        2500
    } else {
        4000
    }
}
