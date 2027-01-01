//! The camera's frames, client to host: H.264 access units, each with when
//! it was sent if the host is to hold them, so it can show them as evenly as
//! they were filmed.

use std::collections::VecDeque;

/// The time goes after the picture, in a NAL unit of a type decoders skip.
const NAL: [u8; 5] = [0, 0, 0, 1, 30];
const STAMP_LEN: usize = NAL.len() + 6;
/// How fast the quickest trip is forgotten: 5 ms per second.
const FORGET: i64 = 200;
/// A trip this much longer isn't lateness: the clocks were set anew.
const JUMP_US: i64 = 1_000_000;

/// What to send after an access unit sent at `now_us`.
pub fn stamp(now_us: u64) -> [u8; STAMP_LEN] {
    let mut s = [0; STAMP_LEN];
    s[..NAL.len()].copy_from_slice(&NAL);
    for (i, b) in s[NAL.len()..].iter_mut().enumerate() {
        // The high bit keeps it from looking like a start code.
        *b = 0x80 | (now_us >> (7 * i)) as u8;
    }
    s
}

/// The access unit in a message, and when it was sent (42 bits of it).
fn split(msg: &[u8]) -> (&[u8], Option<i64>) {
    let Some((picture, s)) = msg.split_last_chunk::<STAMP_LEN>() else {
        return (msg, None);
    };
    if s[..NAL.len()] != NAL {
        return (msg, None);
    }
    let us = s[NAL.len()..]
        .iter()
        .enumerate()
        .fold(0, |t, (i, b)| t | ((b & 0x7f) as i64) << (7 * i));
    (picture, Some(us))
}

/// Frames waiting for their turn: each the same time after it was sent, as
/// long as it's no later than that already.
#[derive(Default)]
pub struct Playout {
    waiting: VecDeque<(u64, Vec<u8>)>,
    hold_us: u64,
    /// The quickest trip lately, as arrival minus sending on two clocks, and
    /// when it was last looked at.
    quickest: Option<(i64, u64)>,
}

impl Playout {
    /// How much lateness to cover; 0 shows every frame as it comes.
    pub fn set_hold(&mut self, ms: u16) {
        self.hold_us = ms as u64 * 1000;
        for w in &mut self.waiting {
            w.0 = 0;
        }
    }

    pub fn push(&mut self, msg: &[u8], now_us: u64) {
        let (picture, sent) = split(msg);
        let mut due = now_us;
        if let Some(sent) = sent {
            let trip = now_us as i64 - sent;
            let quickest = match self.quickest {
                Some((q, at)) if (trip - q).abs() < JUMP_US => {
                    trip.min(q + now_us.saturating_sub(at) as i64 / FORGET)
                }
                _ => trip,
            };
            self.quickest = Some((quickest, now_us));
            due = (now_us + self.hold_us).saturating_sub((trip - quickest) as u64).max(now_us);
        }
        self.waiting.push_back((due, picture.to_vec()));
    }

    /// When the next frame is due.
    pub fn due(&self) -> Option<u64> {
        self.waiting.front().map(|w| w.0)
    }

    /// The next frame, once it's due.
    pub fn next(&mut self, now_us: u64) -> Option<Vec<u8>> {
        if self.due()? > now_us {
            return None;
        }
        self.waiting.pop_front().map(|w| w.1)
    }

    pub fn clear(&mut self) {
        self.waiting.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(sent: u64) -> Vec<u8> {
        [&[0, 0, 0, 1, 0x65, 7][..], &stamp(sent)].concat()
    }

    #[test]
    fn stamps_come_off_again() {
        for t in [0, 1, 127, 128, 987_654_321_012] {
            assert_eq!(split(&message(t)), (&[0, 0, 0, 1, 0x65, 7][..], Some(t as i64)));
        }
        assert_eq!(split(&[0, 0, 0, 1, 0x65, 7]), (&[0, 0, 0, 1, 0x65, 7][..], None));
    }

    #[test]
    fn without_a_hold_frames_show_as_they_come() {
        let mut p = Playout::default();
        for (sent, came) in [(0, 5_000), (33_000, 90_000), (66_000, 90_001)] {
            p.push(&message(sent), came);
            assert!(p.next(came).is_some());
        }
    }

    #[test]
    fn a_hold_makes_uneven_frames_even() {
        let mut p = Playout::default();
        p.set_hold(60);
        let mut shown = Vec::new();
        for i in 0..300u64 {
            let sent = 1_000_000 + i * 33_333;
            p.push(&message(sent), sent + 500_000 + [0, 40_000, 12_000, 55_000][i as usize % 4]);
            shown.push(p.due().unwrap());
            assert!(p.next(u64::MAX).is_some());
        }
        for w in shown.windows(2) {
            assert!((32_500..34_000).contains(&(w[1] - w[0])), "{}", w[1] - w[0]);
        }
    }

    #[test]
    fn turning_the_hold_off_lets_waiting_frames_go() {
        let mut p = Playout::default();
        p.set_hold(200);
        p.push(&message(0), 1_000);
        assert!(p.next(1_000).is_none());
        p.set_hold(0);
        assert!(p.next(1_000).is_some());
    }
}
