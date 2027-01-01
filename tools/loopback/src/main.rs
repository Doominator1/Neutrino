//! Loopback harness: a fake host streams frames to a fake client over UDP
//! on localhost, through a relay that drops, delays and reorders datagrams.
//! The real transport (`proto::session`) and congestion control run on both
//! ends; frames are byte patterns, checked end to end. No capture, encode or
//! decode.
//!
//!     cargo run --release -p neutrino-loopback -- --loss 2 --burst 3 --delay 20

use neutrino_proto::channel::{Channel, Cipher, Side};
use neutrino_proto::link::{CONTROL, VIDEO};
use neutrino_proto::rate::{backlog_limit, Congestion};
use neutrino_proto::session::Session;
use neutrino_proto::stream::{Ctl, VideoHeader, VIDEO_HEADER_LEN};
use neutrino_proto::{now_us, PacketType, MAX_PACKET};
use std::net::{SocketAddr, UdpSocket};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

#[derive(Clone, Copy)]
struct Args {
    fps: u32,
    idr_every: u32,
    loss_percent: f64,
    burst: u32,
    delay_ms: u64,
    jitter_ms: u64,
    /// The relay's link rate, Mbps (0 = unlimited), and how much it queues
    /// before dropping, ms (a router's buffer).
    cap_mbps: f64,
    queue_ms: u64,
    secs: u64,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        fps: 120,
        idr_every: 0,
        loss_percent: 0.0,
        burst: 1,
        delay_ms: 5,
        jitter_ms: 0,
        cap_mbps: 0.0,
        queue_ms: 100,
        secs: 5,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        if flag == "--help" || flag == "-h" {
            return Err(String::new());
        }
        let v = it.next().ok_or(format!("{flag} needs a value"))?;
        let err = format!("bad value for {flag}: {v}");
        match flag.as_str() {
            "--fps" => a.fps = v.parse().map_err(|_| err.clone())?,
            "--idr-every" => a.idr_every = v.parse().map_err(|_| err.clone())?,
            "--loss" => a.loss_percent = v.parse().map_err(|_| err.clone())?,
            "--burst" => a.burst = v.parse::<u32>().map_err(|_| err.clone())?.max(1),
            "--delay" => a.delay_ms = v.parse().map_err(|_| err.clone())?,
            "--jitter" => a.jitter_ms = v.parse().map_err(|_| err.clone())?,
            "--cap" => a.cap_mbps = v.parse().map_err(|_| err.clone())?,
            "--queue" => a.queue_ms = v.parse().map_err(|_| err.clone())?,
            "--secs" => a.secs = v.parse().map_err(|_| err.clone())?,
            _ => return Err(format!("unknown flag {flag}")),
        }
    }
    Ok(a)
}

const USAGE: &str = "usage: neutrino-loopback [--fps 120] [--idr-every FRAMES] [--loss PERCENT] [--burst PACKETS]
                         [--delay MS] [--jitter MS] [--cap MBPS] [--queue MS] [--secs 5]";

fn udp() -> UdpSocket {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).expect("socket");
    let _ = s.set_send_buffer_size(8 << 20);
    let _ = s.set_recv_buffer_size(8 << 20);
    let any: SocketAddr = ([127, 0, 0, 1], 0).into();
    s.bind(&any.into()).expect("bind");
    let s: UdpSocket = s.into();
    s.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
    s
}

struct Rng(u64);
impl Rng {
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Forwards host → client with loss (in bursts), delay, jitter and a rate
/// cap; client → host with the same delay.
fn relay(sock: UdpSocket, host: SocketAddr, client: SocketAddr, a: Args, stop: Arc<AtomicBool>) -> (u64, u64) {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut q: Vec<(u64, SocketAddr, Vec<u8>)> = Vec::new();
    let mut buf = [0u8; MAX_PACKET];
    let (mut forwarded, mut dropped, mut burst_left) = (0u64, 0u64, 0u32);
    // When the capped link is free again, µs.
    let mut link_free = 0u64;
    sock.set_read_timeout(Some(Duration::from_micros(200))).unwrap();
    while !stop.load(Ordering::Relaxed) {
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            let now = now_us();
            let to_client = from == host;
            let to = if to_client { client } else { host };
            let lose = to_client
                && if burst_left > 0 {
                    burst_left -= 1;
                    true
                } else if rng.unit() * 100.0 < a.loss_percent / a.burst as f64 {
                    burst_left = a.burst - 1;
                    true
                } else {
                    false
                };
            if lose {
                dropped += 1;
            } else {
                let mut at = now + a.delay_ms * 1000 + (rng.unit() * a.jitter_ms as f64 * 1000.0) as u64;
                let mut full = false;
                if to_client && a.cap_mbps > 0.0 {
                    if link_free.saturating_sub(now) > a.queue_ms * 1000 {
                        full = true;
                    } else {
                        link_free = link_free.max(now) + (n as f64 * 8.0 / a.cap_mbps) as u64;
                        at = at.max(link_free + a.delay_ms * 1000);
                    }
                }
                if full {
                    dropped += 1;
                } else {
                    q.push((at, to, buf[..n].to_vec()));
                    forwarded += 1;
                }
            }
        }
        let now = now_us();
        q.sort_by_key(|(t, _, _)| *t);
        let due = q.iter().take_while(|(t, _, _)| *t <= now).count();
        for (_, to, p) in q.drain(..due) {
            let _ = sock.send_to(&p, to);
        }
    }
    (forwarded, dropped)
}

fn pattern(frame_id: u32, len: usize) -> Vec<u8> {
    (0..len).map(|i| (i as u32 ^ frame_id.wrapping_mul(2654435761)) as u8).collect()
}

fn pct(v: &mut [u64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_unstable();
    v[((v.len() - 1) as f64 * p) as usize] as f64 / 1000.0
}

fn main() -> ExitCode {
    let a = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("{e}");
            }
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    let (hs, cs, rs) = (udp(), udp(), udp());
    let (haddr, caddr, raddr) = (hs.local_addr().unwrap(), cs.local_addr().unwrap(), rs.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let relay_thread = {
        let stop = Arc::clone(&stop);
        thread::spawn(move || relay(rs, haddr, caddr, a, stop))
    };

    // Both ends talk to the relay.
    let end = |sock: &UdpSocket, side| {
        let channel = Channel::new(sock.try_clone().unwrap(), raddr, Some(Cipher::new(b"loopback", side)));
        Arc::new(Session::new(Arc::new(channel), 7))
    };
    let (host, client) = (end(&hs, Side::Host), end(&cs, Side::Client));
    let pump = |s: Arc<Session>, sock: UdpSocket, stop: Arc<AtomicBool>| {
        thread::spawn(move || {
            let mut buf = [0u8; MAX_PACKET];
            while !stop.load(Ordering::Relaxed) {
                let got = sock.recv_from(&mut buf);
                s.tick();
                if let Ok((n, _)) = got {
                    if let Ok((h, body)) = s.channel().open(&mut buf[..n]) {
                        if h.ty == PacketType::Link {
                            s.on_packet(body);
                        }
                    }
                }
            }
        })
    };
    let hp = pump(Arc::clone(&host), hs, Arc::clone(&stop));
    let cp = pump(Arc::clone(&client), cs, Arc::clone(&stop));

    // Client: read frames, check them, skip ahead to keyframes.
    let reader = {
        let (client, stop) = (Arc::clone(&client), Arc::clone(&stop));
        thread::spawn(move || {
            let mut msg = Vec::new();
            let (mut delays, mut frames, mut skipped, mut last_id, mut bad) = (Vec::new(), 0u64, 0u64, 0u32, 0u64);
            while !stop.load(Ordering::Relaxed) {
                let mut skip = 0;
                if !client.read(VIDEO, &mut msg, Duration::from_millis(50), |l| {
                    let ready = l.ready(VIDEO);
                    for k in 1..ready {
                        if l.peek(VIDEO, k).and_then(|m| VideoHeader::read(m).ok()).is_some_and(|h| h.idr) {
                            l.skip(VIDEO, k);
                            skip = k as u64;
                            break;
                        }
                    }
                }) {
                    continue;
                }
                skipped += skip;
                let h = VideoHeader::read(&msg).unwrap();
                if msg[VIDEO_HEADER_LEN..] != pattern(h.frame_id, msg.len() - VIDEO_HEADER_LEN)[..]
                    || (last_id != 0 && h.frame_id <= last_id)
                {
                    bad += 1;
                }
                last_id = h.frame_id;
                delays.push(now_us().saturating_sub(h.capture_us + h.encode_end_off_us as u64));
                frames += 1;
            }
            (delays, frames, skipped, bad)
        })
    };

    // Host: frames at `fps`, sized by congestion control, skipped on backlog.
    let interval = 1e6 / a.fps as f64;
    let t0 = now_us();
    let mut cc = Congestion::new(0, t0, 50.0);
    let (mut id, mut sent, mut dormant, mut full, mut cuts, mut force_idr) = (1u32, 0u64, 0u64, 0u64, 0u32, true);
    let mut last_chunks = 1;
    let limit = backlog_limit(cc.max());
    while now_us() - t0 < a.secs * 1_000_000 {
        let due = t0 + (id as f64 * interval) as u64;
        while now_us() < due {
            thread::sleep(Duration::from_micros(200));
        }
        let idr = force_idr || (a.idr_every > 0 && id % a.idr_every == 0);
        if host.with(|l| l.outstanding(VIDEO)) + last_chunks > limit {
            dormant += 1;
            id += 1;
            continue;
        }
        let bytes = (cc.mbps() * 1e6 / 8.0 / a.fps as f64) as usize * if idr { 4 } else { 1 };
        let data = pattern(id, bytes.max(64));
        let header = VideoHeader {
            frame_id: id,
            width: 1920,
            height: 1080,
            idr,
            capture_us: now_us(),
            encode_start_off_us: 0,
            encode_end_off_us: 0,
        }
        .write();
        last_chunks = neutrino_proto::link::Link::chunks(header.len() + data.len());
        force_idr = host.try_send(VIDEO, &[&header, &data]).is_err();
        if force_idr {
            full += 1;
        } else {
            sent += 1;
        }
        let (o, l, b) = host.with(|l| (l.outstanding(VIDEO), l.late(VIDEO), l.bytes_sent(VIDEO)));
        if let Some(neutrino_proto::rate::Change::Cut { .. }) = cc.on_frame(o, l, b, now_us()) {
            cuts += 1;
        }
        id += 1;
    }
    // A control message must make it through too.
    let mut ctl = Vec::new();
    Ctl::Clipboard("end").write(&mut ctl);
    host.send(CONTROL, &[&ctl], Duration::from_secs(1)).unwrap();
    let got_ctl = client.read(CONTROL, &mut ctl, Duration::from_secs(5), |_| {});
    thread::sleep(Duration::from_millis(300));
    stop.store(true, Ordering::Relaxed);
    client.wake();
    let (mut delays, frames, skipped, bad) = reader.join().unwrap();
    let _ = (hp.join(), cp.join());
    let (forwarded, dropped) = relay_thread.join().unwrap();
    let ls = host.with(|l| l.stats());

    println!(
        "host: {sent} frames sent, {dormant} skipped for backlog, {full} refused; {cuts} cuts, final {:.1} Mbps; rtt {:.1}ms, resent {}",
        cc.mbps(),
        ls.rtt_us as f64 / 1000.0,
        ls.resent
    );
    println!("relay: {forwarded} forwarded, {dropped} dropped");
    println!(
        "client: {frames} frames ({skipped} skipped to a keyframe), {bad} bad; encode→received p50 {:.1} p99 {:.1} max {:.1} ms",
        pct(&mut delays, 0.5),
        pct(&mut delays, 0.99),
        pct(&mut delays, 1.0)
    );
    if bad > 0 || !got_ctl || frames == 0 {
        eprintln!("FAILED");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
