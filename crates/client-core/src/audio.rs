//! Received audio on its way to the speakers.
//!
//! A single-producer (net-rx) single-consumer (the realtime audio callback)
//! ring of stereo frames, lock-free so the audio thread never waits.
//!
//! Sound arrives unevenly and has to be played evenly, so it's played a
//! little after it arrives. How much is either set, or, by default, as much
//! as the network has lately needed: the producer keeps how late chunks come
//! compared to the quickest ones ([`Arrivals`]), and the consumer moves its
//! delay to cover that. It gets there by playing up to 1% slower or 0.5%
//! faster, which can't be heard. Only a delay far too long (what piled up
//! during an outage) is cut, with a crossfade, and what still runs dry fades
//! out and in instead of clicking.

use core::cell::UnsafeCell;
use neutrino_proto::audio::{AudioChunk, CHANNELS, CHUNK_FRAMES, RATE};
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};

const CAPACITY: u64 = 1 << 16; // frames (~1.4s)
/// Up to this many missing chunks are filled with silence to keep time.
const FILL_GAP: u32 = 4;
/// What the default delay covers at most, and before anything is known.
const MOST_LATE_US: i64 = 120_000;
const FIRST_LATE_US: i64 = 10_000;
/// On top of the lateness seen.
const SPARE_US: i64 = 3_000;
/// Nothing for this long is an outage or the host playing nothing, not
/// lateness; and everything too late to cover for this long is the new normal.
const PAUSE_US: i64 = 200_000;
/// A delay this much too long is cut rather than played off.
const CUT_US: i64 = 30_000;
/// The delay is left alone while within this of where it should be.
const CLOSE_US: i64 = 2_000;
const FASTER: f64 = 0.005;
const SLOWER: f64 = 0.01;
/// Sound starts, and is cut down to, no fewer waiting than this and a block.
const CUSHION: u64 = 480;
const FADE: usize = 96;
const CROSSFADE: usize = 240;

fn frames_to_us(frames: u64) -> i64 {
    (frames as i128 * 1_000_000 / RATE as i128) as i64
}

/// The least and most of something in each of the last `N` seconds.
struct Window<const N: usize> {
    seconds: [(i64, i64); N],
    second: i64,
}

impl<const N: usize> Window<N> {
    const EMPTY: (i64, i64) = (i64::MAX, i64::MIN);

    const fn new() -> Self {
        Self {
            seconds: [Self::EMPTY; N],
            second: 0,
        }
    }

    fn clear(&mut self) {
        self.seconds = [Self::EMPTY; N];
    }

    fn add(&mut self, now_us: i64, v: i64) {
        let second = now_us / 1_000_000;
        for s in (self.second + 1..=second).rev().take(N) {
            self.seconds[s as usize % N] = Self::EMPTY;
        }
        self.second = second;
        let s = &mut self.seconds[second as usize % N];
        *s = (s.0.min(v), s.1.max(v));
    }

    fn min(&self) -> i64 {
        self.seconds.iter().fold(i64::MAX, |m, s| m.min(s.0))
    }

    fn max(&self) -> i64 {
        self.seconds.iter().fold(i64::MIN, |m, s| m.max(s.1))
    }
}

/// Something that should tick evenly but comes late by varying amounts:
/// where its earliest ticks lie, which is the even line behind them.
struct Line<const N: usize> {
    offsets: Window<N>,
    last_us: Option<i64>,
    /// Since when every tick is too late to cover, and the least offset since.
    beyond: Option<(i64, i64)>,
}

impl<const N: usize> Line<N> {
    const fn new() -> Self {
        Self {
            offsets: Window::new(),
            last_us: None,
            beyond: None,
        }
    }

    /// The tick due at `at_us` on its own clock came at `now_us`. Returns the
    /// line's offset between the two, and whether the line has moved for good.
    fn tick(&mut self, now_us: i64, at_us: i64) -> (i64, bool) {
        if self.last_us.is_some_and(|l| now_us - l > PAUSE_US) {
            self.offsets.clear();
            self.beyond = None;
        }
        self.last_us = Some(now_us);
        let offset = now_us - at_us;
        self.offsets.add(now_us, offset);
        if offset - self.offsets.min() <= MOST_LATE_US {
            self.beyond = None;
            return (self.offsets.min(), false);
        }
        let (since, least) = self.beyond.unwrap_or((now_us, offset));
        self.beyond = Some((since, least.min(offset)));
        if now_us - since <= PAUSE_US {
            return (self.offsets.min(), false);
        }
        self.beyond = None;
        self.offsets.clear();
        self.offsets.add(now_us, least.min(offset));
        (self.offsets.min(), true)
    }
}

/// Producer only.
struct Arrivals {
    next_seq: Option<u32>,
    line: Line<10>,
    /// How far behind the line chunks came, this last half minute.
    late: Window<30>,
}

/// Consumer only.
struct Playback {
    line: Line<5>,
    block: Window<5>,
    /// Frames the output has asked for, ever.
    asked: u64,
    playing: bool,
    /// Between `tail` and the frame after it, where the next output frame lies.
    phase: f64,
    adjusting: bool,
    /// The delay to have: up at once, down slowly.
    aim_us: i64,
    aimed_at: i64,
    set_ms: u32,
    /// The last frame played, and how far the fade into sound has come: up
    /// while playing, down after.
    last: [f32; 2],
    faded_in: usize,
}

pub struct AudioRing {
    buf: UnsafeCell<Box<[[i16; CHANNELS]]>>,
    /// Frames written / read, ever; `head - tail` are waiting.
    head: AtomicU64,
    tail: AtomicU64,
    arrivals: UnsafeCell<Arrivals>,
    playback: UnsafeCell<Playback>,
    /// The arrival line's offset (`i64::MIN` until there is one), and the
    /// lateness to cover.
    line_us: AtomicI64,
    late_us: AtomicI64,
    /// The delay asked for, 0 for as much as needed.
    set_ms: AtomicU32,
    delay_ms: AtomicU32,
}

// One producer and one consumer, separated by the head/tail atomics.
unsafe impl Sync for AudioRing {}
unsafe impl Send for AudioRing {}

impl Default for AudioRing {
    fn default() -> Self {
        Self {
            buf: UnsafeCell::new(vec![[0; CHANNELS]; CAPACITY as usize].into_boxed_slice()),
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
            arrivals: UnsafeCell::new(Arrivals {
                next_seq: None,
                line: Line::new(),
                late: Window::new(),
            }),
            playback: UnsafeCell::new(Playback {
                line: Line::new(),
                block: Window::new(),
                asked: 0,
                playing: false,
                phase: 0.0,
                adjusting: false,
                aim_us: 0,
                aimed_at: 0,
                set_ms: 0,
                last: [0.0; 2],
                faded_in: 0,
            }),
            line_us: AtomicI64::new(i64::MIN),
            late_us: AtomicI64::new(FIRST_LATE_US),
            set_ms: AtomicU32::new(0),
            delay_ms: AtomicU32::new(0),
        }
    }
}

impl AudioRing {
    /// How much lateness to cover, in ms; 0 follows the network. Any thread.
    pub fn set_delay(&self, ms: u32) {
        self.set_ms.store(ms, Ordering::Relaxed);
    }

    /// How much lateness is covered now, in ms (for the stats).
    pub fn delay_ms(&self) -> u32 {
        self.delay_ms.load(Ordering::Relaxed)
    }

    /// Producer: a chunk from the host, received at `now_us`. Older chunks
    /// than the last are dropped; a short gap is filled with silence.
    pub fn push(&self, c: &AudioChunk, now_us: u64) {
        let a = unsafe { &mut *self.arrivals.get() };
        let now = now_us as i64;
        match a.next_seq {
            Some(expected) => {
                let gap = c.seq.wrapping_sub(expected);
                if gap > u32::MAX / 2 {
                    return;
                }
                if gap <= FILL_GAP {
                    for _ in 0..gap {
                        self.write(&[0; CHUNK_FRAMES * CHANNELS]);
                    }
                }
            }
            None => a.late.add(now, FIRST_LATE_US),
        }
        a.next_seq = Some(c.seq.wrapping_add(1));
        let at = frames_to_us(self.head.load(Ordering::Relaxed));
        let (line, moved) = a.line.tick(now, at);
        if moved {
            a.late.clear();
            a.late.add(now, FIRST_LATE_US);
        }
        a.late.add(now, (now - at - line).min(MOST_LATE_US));
        self.write(&c.samples);
        self.late_us.store(a.late.max(), Ordering::Relaxed);
        self.line_us.store(line, Ordering::Release);
    }

    fn write(&self, samples: &[i16]) {
        let head = self.head.load(Ordering::Relaxed);
        let n = (samples.len() / CHANNELS) as u64;
        if head + n - self.tail.load(Ordering::Acquire) > CAPACITY {
            return; // full: nothing is playing
        }
        let buf = unsafe { &mut *self.buf.get() };
        for (i, s) in samples.chunks_exact(CHANNELS).enumerate() {
            buf[((head + i as u64) % CAPACITY) as usize] = [s[0], s[1]];
        }
        self.head.store(head + n, Ordering::Release);
    }

    /// Consumer: fills `left` and `right` (same length) with the next
    /// frames, or silence while there are none.
    pub fn read(&self, left: &mut [f32], right: &mut [f32], now_us: u64) {
        let p = unsafe { &mut *self.playback.get() };
        let n = left.len();
        let now = now_us as i64;
        let due = frames_to_us(p.asked);
        let even_now = due + p.line.tick(now, due).0;
        p.asked += n as u64;
        p.block.add(now, frames_to_us(n as u64));

        let arrivals = self.line_us.load(Ordering::Acquire);
        let head = self.head.load(Ordering::Acquire);
        let mut tail = self.tail.load(Ordering::Relaxed);
        if arrivals == i64::MIN || n == 0 {
            return p.silence(left, right, 0);
        }
        let block = p.block.max();
        p.aim(self.set_ms.load(Ordering::Relaxed), self.late_us.load(Ordering::Relaxed), block, now);
        self.delay_ms.store(((p.aim_us - block) / 1000) as u32, Ordering::Relaxed);

        // How long after its earliest possible arrival the next frame plays.
        let off = even_now - arrivals - frames_to_us(tail) - p.aim_us;
        if !p.playing {
            if off < 0 || head - tail < n as u64 + CUSHION || p.faded_in > 0 {
                return p.silence(left, right, 0);
            }
            p.playing = true;
            p.phase = 0.0;
            p.adjusting = false;
        }

        let buf = unsafe { &*self.buf.get() };
        let at = |i: u64, ch: usize| buf[(i % CAPACITY) as usize][ch] as f32 / 32768.0;
        let mut cut_from = None;
        if off > CUT_US {
            let spare = (head - tail).saturating_sub(n as u64 + CUSHION);
            let cut = (off as u64 * RATE as u64 / 1_000_000).min(spare);
            if cut >= CROSSFADE as u64 {
                cut_from = Some(tail);
                tail += cut;
            }
        }
        p.adjusting |= off.abs() > CLOSE_US && cut_from.is_none();
        let nudge = if off > 0 {
            (off as f64 / 1e6).clamp(FASTER / 5.0, FASTER)
        } else {
            (off as f64 / 1e6).clamp(-SLOWER, -FASTER / 5.0)
        };
        let fade_len = CROSSFADE.min(n) as f32;
        for i in 0..n {
            // Back at the frames as they are, close enough: done adjusting.
            if p.adjusting && off.abs() < CLOSE_US / 4 && p.phase < SLOWER {
                p.adjusting = false;
                p.phase = 0.0;
            }
            // A frame between two is drawn through the ones around them too.
            let needs = if p.phase == 0.0 { 1 } else { 3 };
            if tail + needs > head {
                p.playing = false;
                self.tail.store(tail, Ordering::Release);
                return p.silence(left, right, i);
            }
            let sample = |from: u64, ch: usize| match p.phase {
                0.0 => at(from, ch),
                x => between([at(from.saturating_sub(1), ch), at(from, ch), at(from + 1, ch), at(from + 2, ch)], x as f32),
            };
            let new = (i as f32 + 0.5) / fade_len;
            let mut out = [sample(tail, 0), sample(tail, 1)];
            for (ch, o) in out.iter_mut().enumerate() {
                if let (Some(from), true) = (cut_from, new < 1.0) {
                    *o = *o * new + sample(from + i as u64, ch) * (1.0 - new);
                }
                *o *= p.faded_in as f32 / FADE as f32;
            }
            p.faded_in = (p.faded_in + 1).min(FADE);
            p.last = out;
            (left[i], right[i]) = (out[0], out[1]);
            p.phase += if p.adjusting { 1.0 + nudge } else { 1.0 };
            tail += p.phase as u64;
            p.phase = p.phase.fract();
        }
        self.tail.store(tail, Ordering::Release);
    }
}

impl Playback {
    /// Moves the delay to have: up at once, so the next late chunk finds it
    /// there, and down, while playing, as fast as playing faster can follow.
    fn aim(&mut self, set_ms: u32, late_us: i64, block_us: i64, now_us: i64) {
        let cover = match set_ms {
            0 => late_us + SPARE_US,
            ms => ms as i64 * 1000,
        };
        let target = cover + block_us;
        let slid = self.aim_us - ((now_us - self.aimed_at) as f64 * FASTER) as i64;
        self.aim_us = if set_ms != self.set_ms || !self.playing { target } else { target.max(slid) };
        self.set_ms = set_ms;
        self.aimed_at = now_us;
    }

    /// Silence from frame `from` on, reached from the last frame played
    /// without a click.
    fn silence(&mut self, left: &mut [f32], right: &mut [f32], from: usize) {
        for i in from..left.len() {
            if self.faded_in > 0 {
                let k = (self.faded_in - 1) as f32 / self.faded_in as f32;
                self.last = self.last.map(|v| v * k);
                self.faded_in -= 1;
            }
            (left[i], right[i]) = (self.last[0], self.last[1]);
        }
    }
}

/// The curve through four evenly spaced samples, at `x` (0..1) between the
/// middle two (Catmull-Rom).
fn between([a, b, c, d]: [f32; 4], x: f32) -> f32 {
    b + 0.5 * x * (c - a + x * (2.0 * a - 5.0 * b + 4.0 * c - d + x * (3.0 * (b - c) + d - a)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHUNK_US: u64 = 5_000;
    const BLOCK: usize = 256;

    /// A 440 Hz tone pushed as each chunk's `arrives(seq)` says (in order,
    /// as the link delivers) and played in blocks by a device whose clock is
    /// `drift` fast. Returns what came out per block, and the delay then.
    fn play(
        ring: &AudioRing,
        seconds: u64,
        drift: f64,
        arrives: impl Fn(u64) -> u64,
    ) -> Vec<(Vec<f32>, u32)> {
        let start = 5_000_000;
        let (mut seq, mut last_arrival) = (0u64, 0);
        let mut out = Vec::new();
        for b in 0.. {
            let now = start + (b as f64 * BLOCK as f64 * 1e6 / RATE as f64 / (1.0 + drift)) as u64;
            if now > start + seconds * 1_000_000 {
                return out;
            }
            loop {
                let at = (start + arrives(seq)).max(last_arrival);
                if at > now {
                    break;
                }
                last_arrival = at;
                let mut samples = [0; CHUNK_FRAMES * CHANNELS];
                for (f, s) in samples.chunks_exact_mut(2).enumerate() {
                    let t = (seq * CHUNK_FRAMES as u64 + f as u64) as f64 / RATE as f64;
                    s.fill(((t * 440.0 * std::f64::consts::TAU).sin() * 16_000.0) as i16);
                }
                ring.push(&AudioChunk { seq: seq as u32, samples }, at);
                seq += 1;
            }
            let (mut l, mut r) = ([0.0; BLOCK], [0.0; BLOCK]);
            ring.read(&mut l, &mut r, now);
            assert_eq!(l, r);
            out.push((l.to_vec(), ring.delay_ms()));
        }
        unreachable!()
    }

    /// Blocks with a hole in them, from `from` seconds on.
    fn holes(out: &[(Vec<f32>, u32)], from: f64) -> usize {
        let skip = (from * RATE as f64) as usize / BLOCK;
        out[skip..]
            .iter()
            .filter(|(b, _)| b.windows(16).any(|w| w.iter().all(|v| v.abs() < 1e-4)))
            .count()
    }

    /// The biggest step between neighbouring samples: a 440 Hz tone at half
    /// volume makes at most 0.028.
    fn biggest_step(out: &[(Vec<f32>, u32)]) -> f32 {
        let all: Vec<f32> = out.iter().flat_map(|(b, _)| b.iter().copied()).collect();
        all.windows(2).fold(0.0, |m, w| m.max((w[1] - w[0]).abs()))
    }

    fn noise(seq: u64) -> u64 {
        (seq.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) % 1000
    }

    #[test]
    fn a_steady_network_gets_a_short_delay() {
        let r = AudioRing::default();
        let out = play(&r, 100, 0.0, |s| s * CHUNK_US + noise(s) * 2);
        assert_eq!(holes(&out, 0.2), 0);
        assert!(biggest_step(&out) < 0.04, "{}", biggest_step(&out));
        assert!(out.last().unwrap().1 <= 8, "{} ms", out.last().unwrap().1);
    }

    #[test]
    fn regular_stalls_are_covered_after_the_first() {
        // Every half second nothing comes for 45ms, then all of it at once.
        let r = AudioRing::default();
        let out = play(&r, 60, 0.0, |s| {
            let t = s * CHUNK_US + noise(s) * 3;
            if t % 500_000 < 45_000 && t > 1_000_000 { t - t % 500_000 + 45_000 } else { t }
        });
        assert_eq!(holes(&out, 1.2), 0);
        assert!(biggest_step(&out) < 0.04, "{}", biggest_step(&out));
        assert!((45..70).contains(&out.last().unwrap().1), "{} ms", out.last().unwrap().1);
    }

    #[test]
    fn different_clocks_never_run_dry_or_pile_up() {
        for drift in [-0.0005, 0.0005] {
            let r = AudioRing::default();
            let out = play(&r, 300, drift, |s| s * CHUNK_US + noise(s) * 4);
            assert_eq!(holes(&out, 0.2), 0, "{drift}");
            assert!(biggest_step(&out) < 0.04);
            let waiting = r.head.load(Ordering::Relaxed) - r.tail.load(Ordering::Relaxed);
            assert!(waiting < 48 * 40, "{waiting} frames wait");
        }
    }

    #[test]
    fn an_outage_is_not_played_late() {
        let r = AudioRing::default();
        let out = play(&r, 20, 0.0, |s| {
            let t = s * CHUNK_US;
            if (5_000_000..5_800_000).contains(&t) { 5_800_000 } else { t }
        });
        assert_eq!(holes(&out, 6.2), 0);
        assert!(biggest_step(&out) < 0.04, "{}", biggest_step(&out));
        let waiting = r.head.load(Ordering::Relaxed) - r.tail.load(Ordering::Relaxed);
        assert!(waiting < 48 * 45, "{waiting} frames wait");
    }

    #[test]
    fn a_pause_on_the_host_starts_afresh() {
        let r = AudioRing::default();
        let out = play(&r, 20, 0.0, |s| {
            let t = s * CHUNK_US + noise(s) * 2;
            if t > 5_000_000 { t + 3_000_000 } else { t }
        });
        assert_eq!(holes(&out, 8.1), 0);
        assert!(biggest_step(&out) < 0.04, "{}", biggest_step(&out));
    }

    #[test]
    fn a_lasting_change_of_path_settles() {
        let r = AudioRing::default();
        let out = play(&r, 30, 0.0, |s| {
            let t = s * CHUNK_US;
            if t > 5_000_000 { t + 180_000 } else { t }
        });
        assert_eq!(holes(&out, 5.8), 0);
        assert!(biggest_step(&out) < 0.04, "{}", biggest_step(&out));
    }

    #[test]
    fn a_set_delay_is_kept() {
        let r = AudioRing::default();
        r.set_delay(100);
        let out = play(&r, 20, 0.0, |s| {
            let t = s * CHUNK_US;
            if t % 700_000 < 90_000 { t - t % 700_000 + 90_000 } else { t }
        });
        assert_eq!(holes(&out, 0.3), 0);
        assert_eq!(out.last().unwrap().1, 100);
    }

    #[test]
    fn lost_chunks_keep_time_and_old_ones_are_dropped() {
        let r = AudioRing::default();
        let chunk = |seq| AudioChunk { seq, samples: [1; CHUNK_FRAMES * CHANNELS] };
        r.push(&chunk(0), 1_000_000);
        r.push(&chunk(3), 1_015_000);
        assert_eq!(r.head.load(Ordering::Relaxed), 4 * CHUNK_FRAMES as u64);
        r.push(&chunk(2), 1_016_000);
        assert_eq!(r.head.load(Ordering::Relaxed), 4 * CHUNK_FRAMES as u64);
    }
}
