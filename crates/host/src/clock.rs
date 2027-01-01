//! QueryPerformanceCounter timestamps. DXGI reports `LastPresentTime` in QPC
//! ticks, so every host stage is stamped on the same clock.

use std::sync::OnceLock;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// Current QPC tick count.
#[inline]
pub fn ticks() -> i64 {
    let mut t = 0i64;
    // Cannot fail on Windows XP or later.
    unsafe { QueryPerformanceCounter(&mut t).ok() };
    t
}

fn freq() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        unsafe { QueryPerformanceFrequency(&mut f).ok() };
        f
    })
}

/// Converts a tick interval to microseconds.
#[inline]
pub fn us(delta_ticks: i64) -> f64 {
    delta_ticks as f64 * 1_000_000.0 / freq() as f64
}

/// Converts microseconds to ticks.
#[inline]
pub fn from_us(us: f64) -> i64 {
    (us * freq() as f64 / 1_000_000.0) as i64
}

/// Converts QPC ticks to microseconds since boot: the host clock that every
/// timestamp on the wire (capture time, PONG) uses.
#[inline]
pub fn ticks_to_us(t: i64) -> u64 {
    (t as i128 * 1_000_000 / freq() as i128) as u64
}

/// Host clock now, µs.
#[inline]
pub fn now_us() -> u64 {
    ticks_to_us(ticks())
}
