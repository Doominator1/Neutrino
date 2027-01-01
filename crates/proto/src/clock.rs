//! Monotonic time and host/client clock offset estimation.

use std::sync::OnceLock;
use std::time::Instant;

/// Monotonic microseconds since first use in this process. Backed by
/// QueryPerformanceCounter on Windows and mach_absolute_time on macOS.
#[inline]
pub fn now_us() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_micros() as u64
}

const WINDOW: usize = 16;

#[derive(Debug, Clone, Copy, Default)]
struct Sample {
    offset: i64,
    rtt: u64,
}

/// NTP-style estimator. Keeps the last `WINDOW` ping samples and trusts the
/// one with the lowest round trip, since queueing only ever adds delay.
#[derive(Debug, Clone, Default)]
pub struct ClockSync {
    samples: [Sample; WINDOW],
    len: usize,
    next: usize,
}

impl ClockSync {
    pub fn new() -> Self {
        Self::default()
    }

    /// `t0` client send, `t1` host receive, `t2` host send, `t3` client receive.
    pub fn add(&mut self, t0: u64, t1: u64, t2: u64, t3: u64) {
        let (t0, t1, t2, t3) = (t0 as i64, t1 as i64, t2 as i64, t3 as i64);
        let rtt = (t3 - t0) - (t2 - t1);
        if rtt < 0 {
            return;
        }
        let offset = ((t1 - t0) + (t2 - t3)) / 2;
        self.samples[self.next] = Sample {
            offset,
            rtt: rtt as u64,
        };
        self.next = (self.next + 1) % WINDOW;
        self.len = (self.len + 1).min(WINDOW);
    }

    fn best(&self) -> Option<Sample> {
        self.samples[..self.len]
            .iter()
            .copied()
            .min_by_key(|s| s.rtt)
    }

    /// host clock − client clock, in µs.
    pub fn offset_us(&self) -> Option<i64> {
        self.best().map(|s| s.offset)
    }

    /// Lowest round trip in the window, in µs.
    pub fn rtt_us(&self) -> Option<u64> {
        self.best().map(|s| s.rtt)
    }

    /// Highest round trip in the window, in µs: how long an answer can take
    /// right now, queueing included.
    pub fn worst_rtt_us(&self) -> Option<u64> {
        self.samples[..self.len].iter().map(|s| s.rtt).max()
    }

    /// Converts a host timestamp to the client clock.
    pub fn host_to_client(&self, host_us: u64) -> Option<u64> {
        self.offset_us().map(|o| (host_us as i64 - o) as u64)
    }
}
