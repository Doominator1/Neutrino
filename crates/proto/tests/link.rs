//! The transport under a simulated network: loss, delay, reordering and
//! duplication. Every message must arrive whole, once, in order.

use neutrino_proto::link::{Link, CHUNK, CONTROL, RING, VIDEO};
use neutrino_proto::packet::{parse, PacketType};
use neutrino_proto::control::MaxBitrate;
use neutrino_proto::rate::{ceiling, Change, Congestion, ENCODER_MAX_MBPS, MIN_MBPS, START_MBPS};

struct Rng(u64);
impl Rng {
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// One direction: (deliver at µs, datagram).
#[derive(Default)]
struct Wire {
    q: Vec<(u64, Vec<u8>)>,
}

struct Net {
    rng: Rng,
    loss: f64,
    dup: f64,
    delay_us: u64,
    jitter_us: u64,
}

impl Net {
    fn put(&mut self, w: &mut Wire, now: u64, p: &[u8]) {
        if self.rng.unit() < self.loss {
            return;
        }
        let copies = if self.rng.unit() < self.dup { 2 } else { 1 };
        for _ in 0..copies {
            let at = now + self.delay_us + (self.rng.unit() * self.jitter_us as f64) as u64;
            w.q.push((at, p.to_vec()));
        }
    }
}

fn deliver(w: &mut Wire, now: u64, to: &mut Link, back: &mut Vec<Vec<u8>>) {
    w.q.sort_by_key(|(t, _)| *t);
    let n = w.q.iter().take_while(|(t, _)| *t <= now).count();
    for (_, p) in w.q.drain(..n) {
        let (h, body) = parse(&p).unwrap();
        assert_eq!(h.ty, PacketType::Link);
        to.on_packet(body, now, &mut |r| back.push(r.to_vec()));
    }
}

fn message(i: u32) -> Vec<u8> {
    // Sizes from 1 byte to ~40 chunks.
    let len = 1 + (i as usize * 7919) % (CHUNK * 40);
    (0..len).map(|k| (k as u32 ^ i.wrapping_mul(31)) as u8).collect()
}

fn run(net: &mut Net, count: u32, ch: u8) -> (u64, Link) {
    let (mut a, mut b) = (Link::new(1), Link::new(1));
    let (mut ab, mut ba) = (Wire::default(), Wire::default());
    let mut next = 0u32;
    let mut got = 0u32;
    let mut out = Vec::new();
    let mut now = 0u64;
    while got < count {
        assert!(now < 120_000_000, "stalled at {got}/{count}");
        // Sender: one message per ms while the ring has room.
        let mut sent = Vec::new();
        if next < count && now.is_multiple_of(1000) {
            let m = message(next);
            if a.write(ch, &[&m[..3.min(m.len())], &m[3.min(m.len())..]], now, &mut |p| sent.push(p.to_vec())).is_ok() {
                next += 1;
            }
        }
        a.tick(now, &mut |p| sent.push(p.to_vec()));
        for p in sent {
            net.put(&mut ab, now, &p);
        }
        let mut acks = Vec::new();
        deliver(&mut ab, now, &mut b, &mut acks);
        b.tick(now, &mut |p| acks.push(p.to_vec()));
        for p in acks {
            net.put(&mut ba, now, &p);
        }
        let mut none = Vec::new();
        deliver(&mut ba, now, &mut a, &mut none);
        assert!(none.is_empty(), "acks are never answered");
        while b.read(ch, &mut out) {
            assert_eq!(out, message(got), "message {got}");
            got += 1;
        }
        now += 250;
    }
    (now, a)
}

#[test]
fn clean_link_delivers_in_order() {
    let mut net = Net { rng: Rng(1), loss: 0.0, dup: 0.0, delay_us: 5_000, jitter_us: 0 };
    let (_, a) = run(&mut net, 300, VIDEO);
    assert_eq!(a.stats().resent, 0);
    // RTT converges on the real 10ms round trip (plus ack batching).
    assert!(a.stats().rtt_us < 25_000, "{}", a.stats().rtt_us);
}

#[test]
fn heavy_loss_reorder_and_duplicates() {
    let mut net = Net { rng: Rng(7), loss: 0.2, dup: 0.05, delay_us: 20_000, jitter_us: 15_000 };
    let (_, a) = run(&mut net, 300, CONTROL);
    assert!(a.stats().resent > 0);
}

#[test]
fn burst_loss() {
    // 30% loss with 60ms jitter: worse than any link Neutrino targets.
    let mut net = Net { rng: Rng(99), loss: 0.3, dup: 0.0, delay_us: 2_000, jitter_us: 60_000 };
    run(&mut net, 150, VIDEO);
}

#[test]
fn ring_full_refuses_and_peek_skip_work() {
    let mut a = Link::new(1);
    let big = vec![0u8; CHUNK * RING as usize];
    assert!(a.write(VIDEO, &[&big], 0, &mut |_| {}).is_ok());
    assert!(a.write(VIDEO, &[&[1]], 0, &mut |_| {}).is_err());
    assert_eq!(a.outstanding(VIDEO), RING);

    let (mut s, mut r) = (Link::new(1), Link::new(1));
    let mut wire = Vec::new();
    for i in 0..5u8 {
        let m = vec![i; CHUNK + 10];
        s.write(VIDEO, &[&m], 0, &mut |p| wire.push(p.to_vec())).unwrap();
    }
    for p in &wire {
        let (_, body) = parse(p).unwrap();
        r.on_packet(body, 0, &mut |_| {});
    }
    assert_eq!(r.ready(VIDEO), 5);
    assert_eq!(r.peek(VIDEO, 3).unwrap()[0], 3);
    r.skip(VIDEO, 3);
    let mut out = Vec::new();
    assert!(r.read(VIDEO, &mut out));
    assert_eq!(out, vec![3; CHUNK + 10]);
    assert_eq!(r.ready(VIDEO), 1);
}

#[test]
fn congestion_grows_cuts_and_stays_in_range() {
    let max = 50.0;
    let mut c = Congestion::new(0, 0, max);
    assert_eq!(c.mbps(), START_MBPS);
    let mut bytes = 0u64;
    let mut now = 0u64;
    // A clean link carrying whatever is asked: it climbs, faster over time.
    for _ in 0..30 * 40 {
        now += 16_667;
        bytes += (c.mbps() * 1e6 / 8.0 / 60.0) as u64;
        c.on_frame(10, 0, bytes, now);
    }
    let high = c.mbps();
    assert!(high > START_MBPS + 20.0, "{high}");
    // Congested: one cut at once, to 70% of the best rate measured.
    let change = c.on_frame(500, 200, bytes, now);
    assert!(matches!(change, Some(Change::Cut { .. })));
    assert!(c.mbps() < high * 0.75);
    // Then only every 60 congested frames.
    for _ in 0..59 {
        assert_eq!(c.on_frame(500, 200, bytes, now), None);
    }
    assert!(matches!(c.on_frame(500, 200, bytes, now), Some(Change::Cut { .. })));
    for _ in 0..1000 {
        c.on_frame(500, 400, bytes, now);
    }
    assert_eq!(c.mbps(), MIN_MBPS);
    for _ in 0..100_000 {
        now += 4_000;
        bytes += 1 << 20;
        c.on_frame(0, 0, bytes, now);
    }
    assert_eq!(c.mbps(), max);
    // A lower ceiling applies at once; the floor never passes it.
    c.set_max(1.0);
    assert_eq!(c.mbps(), 1.0);
    for _ in 0..1000 {
        c.on_frame(500, 400, bytes, now);
    }
    assert_eq!(c.mbps(), 1.0);
}

#[test]
fn bitrate_ceilings() {
    assert!((ceiling(MaxBitrate::Dynamic, 1920, 1080, 60) - 4.98).abs() < 0.01);
    assert_eq!(ceiling(MaxBitrate::Mbps(20), 1920, 1080, 60), 20.0);
    assert_eq!(ceiling(MaxBitrate::Mbps(1000), 1920, 1080, 60), ENCODER_MAX_MBPS);
    assert_eq!(ceiling(MaxBitrate::Unlimited, 1920, 1080, 60), ENCODER_MAX_MBPS);
}

#[test]
fn input_and_frame_tails_go_twice_and_arrive_once() {
    let (mut a, mut b) = (Link::new(1), Link::new(1));
    let mut sent = Vec::new();
    // An input message: one chunk, sent twice.
    a.write(CONTROL, &[b"click"], 0, &mut |p| sent.push(p.to_vec())).unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], sent[1]);
    // A 3-chunk frame: only its last chunk is doubled.
    let frame = vec![7u8; CHUNK * 2 + 10];
    a.write(VIDEO, &[&frame], 0, &mut |p| sent.push(p.to_vec())).unwrap();
    assert_eq!(sent.len(), 6);
    assert_eq!(sent[4], sent[5]);
    // A multi-chunk control message (clipboard) is not doubled.
    let clip = vec![1u8; CHUNK + 1];
    a.write(CONTROL, &[&clip], 0, &mut |p| sent.push(p.to_vec())).unwrap();
    assert_eq!(sent.len(), 8);

    // The first copy of the frame's last chunk is lost: the second one
    // completes the frame with no resend.
    let mut acks = Vec::new();
    for (i, p) in sent.iter().enumerate() {
        if i == 4 {
            continue;
        }
        let (_, body) = parse(p).unwrap();
        b.on_packet(body, 1000, &mut |r| acks.push(r.to_vec()));
    }
    let mut out = Vec::new();
    assert!(b.read(CONTROL, &mut out));
    assert_eq!(out, b"click");
    assert!(b.read(CONTROL, &mut out));
    assert_eq!(out, clip);
    assert!(!b.read(CONTROL, &mut out), "the input copy must not arrive twice");
    assert!(b.read(VIDEO, &mut out));
    assert_eq!(out, frame);
    assert!(!b.read(VIDEO, &mut out));
    assert_eq!(b.stats().duplicates, 1);
}
