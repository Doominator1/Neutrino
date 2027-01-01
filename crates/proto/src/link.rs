//! The stream transport: reliable, ordered messages on a few channels over
//! one UDP socket, repaired by retransmission.
//!
//! A message is cut into chunks of up to [`CHUNK`] bytes. Each chunk is one
//! `LINK` datagram carrying `{flags, channel, seq}`; the last chunk of a
//! message is flagged. The receiver delivers whole messages, in order, per
//! channel.
//!
//! Repair:
//! - The receiver acks a chunk at once when it ends a message or arrives
//!   more than 2 ahead of the next one it needs (a gap hint), and otherwise
//!   at most every 10ms. Every ack also carries each channel's cumulative
//!   ack, and a status packet repeats them after 30ms without one.
//! - The sender resends a chunk older than the gap hint once, right away
//!   (fast retransmit), and any chunk unacked after
//!   `clamp(2·(retries+1)·RTT, 50, 1000) ms + 30ms`.
//! - Two chunks go out twice, back to back, because nothing after them
//!   would reveal their loss quickly: a control message that fits in one
//!   chunk (input), and the last chunk of a video frame. The receiver keeps
//!   the first copy and drops the second by its sequence number, like any
//!   duplicate.
//! - At most [`WINDOW`] chunks are in repair (resent or deferred) per pass;
//!   new chunks wait (deferred) while that many are.
//!
//! The link also counts, per channel, the chunks that are *late*: older
//! than `1.1·RTT + 20ms`, sent when the RTT was more than 10% + 20ms lower
//! than now, or needing any repair. `rate::Congestion` reads that.
//!
//! No I/O here: datagrams go out through the `send` callback, and the
//! caller feeds received ones to [`Link::on_packet`] and calls
//! [`Link::tick`] at least every 10ms.

use crate::channel::SEAL;
use crate::packet::{Header, PacketType, HEADER_LEN, MAX_PACKET};
use crate::wire::{Reader, Writer};

pub const CHANNELS: usize = 4;
/// Control messages, input, clipboard and the pointer.
pub const CONTROL: u8 = 0;
pub const VIDEO: u8 = 1;
pub const AUDIO: u8 = 2;
/// Images and files on the clipboard (`transfer`).
pub const BULK: u8 = 3;

const LINK_HEADER: usize = 6;
/// Payload bytes per chunk.
pub const CHUNK: usize = MAX_PACKET - HEADER_LEN - LINK_HEADER - SEAL;
/// Chunks a channel can have in flight (sender) or buffered (receiver).
pub const RING: u32 = 4000;
/// Chunks in repair per pass before new ones are deferred.
pub const WINDOW: u32 = 100;

const DATA: u8 = 0x01;
const ACK: u8 = 0x02;
const STATUS: u8 = 0x08;
const GAP: u8 = 0x10;
const LAST: u8 = 0x20;

const ACK_EVERY_US: u64 = 10_000;
const STATUS_EVERY_US: u64 = 30_000;
const START_RTT_US: u64 = 100_000;
const RTO_MIN_MS: f64 = 50.0;
const RTO_MAX_MS: f64 = 1000.0;
const RTO_SLACK_MS: f64 = 30.0;
const LATE_K: f64 = 1.1;
const LATE_C_MS: f64 = 20.0;

/// The channel can't take the message until acks free room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Full;

struct SendSlot {
    pkt: Vec<u8>,
    first_sent_us: u64,
    sent_us: u64,
    rtt_at_send_us: u64,
    retries: u32,
    fast: bool,
    deferred: bool,
    acked: bool,
}

#[derive(Default)]
struct SendChan {
    slots: Vec<SendSlot>,
    /// Oldest chunk not cumulatively acked.
    una: u32,
    next: u32,
    repair: u32,
    late: u32,
    bytes_sent: u64,
    resent: u64,
}

impl SendChan {
    fn slot(&mut self, seq: u32) -> &mut SendSlot {
        if self.slots.is_empty() {
            self.slots = (0..RING)
                .map(|_| SendSlot {
                    pkt: Vec::with_capacity(MAX_PACKET),
                    first_sent_us: 0,
                    sent_us: 0,
                    rtt_at_send_us: 0,
                    retries: 0,
                    fast: false,
                    deferred: false,
                    acked: false,
                })
                .collect();
        }
        &mut self.slots[(seq % RING) as usize]
    }
}

#[derive(Default)]
struct RecvSlot {
    data: Vec<u8>,
    filled: bool,
    last: bool,
}

#[derive(Default)]
struct RecvChan {
    slots: Vec<RecvSlot>,
    /// Next chunk the reader takes.
    read: u32,
    /// Next chunk not yet received in order.
    cum: u32,
    /// Complete messages in `[read, cum)`.
    complete: u32,
    received_at_us: u64,
}

impl RecvChan {
    fn slot(&mut self, seq: u32) -> &mut RecvSlot {
        if self.slots.is_empty() {
            self.slots = (0..RING).map(|_| RecvSlot::default()).collect();
        }
        &mut self.slots[(seq % RING) as usize]
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LinkStats {
    pub rtt_us: u64,
    /// Chunks sent again, all channels, so far.
    pub resent: u64,
    /// Duplicate chunks received, so far.
    pub duplicates: u64,
}

pub struct Link {
    session: u16,
    seq: u32,
    tx: [SendChan; CHANNELS],
    rx: [RecvChan; CHANNELS],
    rtt_us: u64,
    last_ack_us: u64,
    gap: [Option<u32>; CHANNELS],
    duplicates: u64,
}

impl Link {
    pub fn new(session: u16) -> Self {
        Self {
            session,
            seq: 0,
            tx: Default::default(),
            rx: Default::default(),
            rtt_us: START_RTT_US,
            last_ack_us: 0,
            gap: [None; CHANNELS],
            duplicates: 0,
        }
    }

    pub fn stats(&self) -> LinkStats {
        LinkStats {
            rtt_us: self.rtt_us,
            resent: self.tx.iter().map(|t| t.resent).sum(),
            duplicates: self.duplicates,
        }
    }

    /// Chunks sent and not yet cumulatively acked.
    pub fn outstanding(&self, ch: u8) -> u32 {
        let t = &self.tx[ch as usize];
        t.next - t.una
    }

    /// Outstanding chunks counted late by the last pass.
    pub fn late(&self, ch: u8) -> u32 {
        self.tx[ch as usize].late
    }

    /// Bytes sent the first time, so far.
    pub fn bytes_sent(&self, ch: u8) -> u64 {
        self.tx[ch as usize].bytes_sent
    }

    /// Chunks a message of `len` bytes takes.
    pub fn chunks(len: usize) -> u32 {
        len.div_ceil(CHUNK).max(1) as u32
    }

    fn header(&mut self, w: &mut Writer) {
        let h = Header {
            ty: PacketType::Link,
            session: self.session,
            seq: self.seq,
        };
        self.seq = self.seq.wrapping_add(1);
        let _ = h.write(w);
    }

    /// Queues one message, made of `parts` back to back, and sends what the
    /// window allows right away.
    pub fn write(
        &mut self,
        ch: u8,
        parts: &[&[u8]],
        now_us: u64,
        send: &mut dyn FnMut(&[u8]),
    ) -> Result<(), Full> {
        let total: usize = parts.iter().map(|p| p.len()).sum();
        let n = Self::chunks(total);
        let c = ch as usize;
        if self.tx[c].next + n > self.tx[c].una + RING {
            return Err(Full);
        }
        let rtt = self.rtt_us;
        let (mut part, mut off) = (0usize, 0usize);
        for i in 0..n {
            let mut pkt = core::mem::take(&mut self.tx[c].slot(self.tx[c].next).pkt);
            pkt.clear();
            pkt.resize(HEADER_LEN + LINK_HEADER, 0);
            {
                let mut w = Writer::new(&mut pkt[..]);
                self.header(&mut w);
                let flags = if i + 1 == n { DATA | LAST } else { DATA };
                let _ = w.u8(flags);
                let _ = w.u8(ch);
                let _ = w.u32(self.tx[c].next);
            }
            let mut room = CHUNK;
            while room > 0 && part < parts.len() {
                let p = parts[part];
                let take = (p.len() - off).min(room);
                pkt.extend_from_slice(&p[off..off + take]);
                off += take;
                room -= take;
                if off == p.len() {
                    part += 1;
                    off = 0;
                }
            }
            let t = &mut self.tx[c];
            let seq = t.next;
            let defer = t.repair >= WINDOW;
            let len = pkt.len() as u64;
            let s = t.slot(seq);
            s.pkt = pkt;
            s.first_sent_us = now_us;
            s.sent_us = now_us;
            s.rtt_at_send_us = rtt;
            s.retries = 0;
            s.fast = false;
            s.acked = false;
            s.deferred = defer;
            if !defer {
                send(&s.pkt);
                if (ch == CONTROL && n == 1) || (ch == VIDEO && i + 1 == n) {
                    send(&s.pkt);
                }
                t.bytes_sent += len;
            }
            t.next += 1;
        }
        Ok(())
    }

    /// Feeds one received `LINK` datagram body. Returns true when a channel
    /// got a new complete message or room was freed (wake readers and
    /// writers).
    pub fn on_packet(&mut self, body: &[u8], now_us: u64, send: &mut dyn FnMut(&[u8])) -> bool {
        let mut r = Reader::new(body);
        let (Ok(flags), Ok(ch), Ok(seq)) = (r.u8(), r.u8(), r.u32()) else {
            return false;
        };
        let c = ch as usize;
        if c >= CHANNELS {
            return false;
        }
        let payload = r.rest();
        if flags & DATA != 0 {
            return self.on_data(c, seq, flags & LAST != 0, payload, now_us, send);
        }
        let mut changed = false;
        if flags & ACK != 0 {
            let t = &mut self.tx[c];
            if seq >= t.una && seq < t.next {
                let s = t.slot(seq);
                if !s.acked {
                    s.acked = true;
                    let sample = now_us.saturating_sub(s.first_sent_us);
                    self.rtt_us = (self.rtt_us * 9 + sample) / 10;
                }
            }
            if flags & GAP != 0 {
                self.gap[c] = Some(seq);
            }
        }
        if flags & (ACK | STATUS) != 0 {
            let mut r = Reader::new(payload);
            for t in &mut self.tx {
                let Ok(cum) = r.u32() else { break };
                if cum > t.una && cum <= t.next {
                    t.una = cum;
                    changed = true;
                }
            }
        }
        changed
    }

    fn on_data(
        &mut self,
        c: usize,
        seq: u32,
        last: bool,
        payload: &[u8],
        now_us: u64,
        send: &mut dyn FnMut(&[u8]),
    ) -> bool {
        let rx = &mut self.rx[c];
        if seq < rx.cum || seq >= rx.read + RING {
            self.duplicates += 1;
            return false;
        }
        let s = rx.slot(seq);
        if s.filled {
            self.duplicates += 1;
            return false;
        }
        s.data.clear();
        s.data.extend_from_slice(payload);
        s.filled = true;
        s.last = last;
        rx.received_at_us = now_us;
        let before = rx.complete;
        while rx.cum < rx.read + RING {
            let cum = rx.cum;
            let s = rx.slot(cum);
            if !s.filled {
                break;
            }
            if s.last {
                rx.complete += 1;
            }
            rx.cum += 1;
        }
        let gap = seq > rx.cum + 2;
        let delivered = rx.complete != before;
        if last || gap || now_us.saturating_sub(self.last_ack_us) >= ACK_EVERY_US {
            let flags = if gap { ACK | GAP } else { ACK };
            self.send_ack(flags, c as u8, seq, now_us, send);
        }
        delivered
    }

    fn send_ack(&mut self, flags: u8, ch: u8, seq: u32, now_us: u64, send: &mut dyn FnMut(&[u8])) {
        let mut buf = [0u8; HEADER_LEN + LINK_HEADER + 4 * CHANNELS];
        let mut w = Writer::new(&mut buf);
        self.header(&mut w);
        let _ = w.u8(flags);
        let _ = w.u8(ch);
        let _ = w.u32(seq);
        for r in &self.rx {
            let _ = w.u32(r.cum);
        }
        let n = w.len();
        send(&buf[..n]);
        self.last_ack_us = now_us;
    }

    /// Resends what's due, counts late chunks, and sends the status when
    /// no ack went out for 30ms. Call at least every 10ms.
    pub fn tick(&mut self, now_us: u64, send: &mut dyn FnMut(&[u8])) {
        let gaps = core::mem::take(&mut self.gap);
        let rtt_ms = self.rtt_us as f64 / 1000.0;
        for (c, t) in self.tx.iter_mut().enumerate() {
            let hint = gaps[c];
            let (mut repair, mut late) = (0u32, 0u32);
            for seq in t.una..t.next {
                let mut resent = false;
                let mut first = 0u64;
                let s = t.slot(seq);
                if s.acked {
                    continue;
                }
                let age_ms = now_us.saturating_sub(s.sent_us) as f64 / 1000.0;
                if repair < WINDOW {
                    let rto = (2.0 * (s.retries + 1) as f64 * rtt_ms).clamp(RTO_MIN_MS, RTO_MAX_MS);
                    let go = if s.deferred {
                        s.deferred = false;
                        s.first_sent_us = now_us;
                        first = s.pkt.len() as u64;
                        repair += 1;
                        true
                    } else if hint.is_some_and(|h| seq < h) && !s.fast {
                        s.fast = true;
                        resent = true;
                        true
                    } else if age_ms > rto + RTO_SLACK_MS {
                        s.retries += 1;
                        resent = true;
                        true
                    } else {
                        false
                    };
                    if go {
                        s.sent_us = now_us;
                        send(&s.pkt);
                    }
                    if s.fast || s.retries > 0 {
                        repair += 1;
                    }
                }
                let sent_rtt_ms = s.rtt_at_send_us as f64 / 1000.0;
                if age_ms > LATE_K * rtt_ms + LATE_C_MS
                    || rtt_ms > LATE_K * sent_rtt_ms + LATE_C_MS
                    || s.retries > 0
                    || s.fast
                    || s.deferred
                {
                    late += 1;
                }
                t.bytes_sent += first;
                if resent {
                    t.resent += 1;
                }
            }
            t.repair = repair;
            t.late = late;
        }
        if now_us.saturating_sub(self.last_ack_us) >= STATUS_EVERY_US {
            self.send_ack(STATUS, 0, 0, now_us, send);
        }
    }

    /// Complete messages waiting on `ch`.
    pub fn ready(&self, ch: u8) -> u32 {
        self.rx[ch as usize].complete
    }

    /// When the last chunk arrived on `ch`, µs.
    pub fn received_at_us(&self, ch: u8) -> u64 {
        self.rx[ch as usize].received_at_us
    }

    /// The first chunk of the `k`-th complete message waiting on `ch`.
    pub fn peek(&self, ch: u8, k: u32) -> Option<&[u8]> {
        let rx = &self.rx[ch as usize];
        if k >= rx.complete {
            return None;
        }
        let mut seq = rx.read;
        for _ in 0..k {
            while !rx.slots[(seq % RING) as usize].last {
                seq += 1;
            }
            seq += 1;
        }
        Some(&rx.slots[(seq % RING) as usize].data)
    }

    /// Takes the next complete message on `ch` into `out` (replacing its
    /// contents).
    pub fn read(&mut self, ch: u8, out: &mut Vec<u8>) -> bool {
        out.clear();
        self.take(ch, Some(out))
    }

    /// Drops the next `k` complete messages on `ch`.
    pub fn skip(&mut self, ch: u8, k: u32) {
        for _ in 0..k {
            self.take(ch, None);
        }
    }

    fn take(&mut self, ch: u8, mut out: Option<&mut Vec<u8>>) -> bool {
        let rx = &mut self.rx[ch as usize];
        if rx.complete == 0 {
            return false;
        }
        loop {
            let seq = rx.read;
            let s = rx.slot(seq);
            if let Some(o) = out.as_deref_mut() {
                o.extend_from_slice(&s.data);
            }
            s.filled = false;
            let last = s.last;
            rx.read += 1;
            if last {
                break;
            }
        }
        rx.complete -= 1;
        true
    }
}
