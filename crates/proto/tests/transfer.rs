//! Clipboard transfers between two real sessions over loopback, with video
//! running beside them.

use neutrino_proto::channel::{Channel, Cipher, Side as End};
use neutrino_proto::link::{BULK, CONTROL, VIDEO};
use neutrino_proto::session::Session;
use neutrino_proto::stream::Ctl;
use neutrino_proto::transfer::{Copied, Events, Progress, Received, Source, State, Transfers};
use neutrino_proto::PacketType;
use std::net::UdpSocket;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Side(Mutex<Sender<Received>>, Mutex<Sender<Progress>>);

impl Events for Side {
    fn received(&self, what: Received) {
        let _ = self.0.lock().unwrap().send(what);
    }
    fn progress(&self, p: Progress) {
        let _ = self.1.lock().unwrap().send(p);
    }
}

struct Peer {
    session: Arc<Session>,
    transfers: Arc<Transfers>,
    received: Receiver<Received>,
    progress: Receiver<Progress>,
    stop: Arc<AtomicBool>,
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("neutrino-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Two connected peers; every `drop_nth` datagram is lost.
fn pair(name: &str, drop_nth: usize) -> (Peer, Peer) {
    let a = UdpSocket::bind("127.0.0.1:0").unwrap();
    let b = UdpSocket::bind("127.0.0.1:0").unwrap();
    let (aa, ba) = (a.local_addr().unwrap(), b.local_addr().unwrap());
    let peer = |sock: UdpSocket, to, side: &str, end| {
        let way = Channel::new(sock.try_clone().unwrap(), to, Some(Cipher::new(b"secret", end)));
        let session = Arc::new(Session::new(Arc::new(way), 7));
        let (r, received) = channel();
        let (p, progress) = channel();
        let transfers = Transfers::start(
            Arc::clone(&session),
            dir(&format!("{name}-{side}")),
            Side(Mutex::new(r), Mutex::new(p)),
        )
        .unwrap();
        let transfers = Arc::new(transfers);
        let stop = Arc::new(AtomicBool::new(false));
        let (s, t, st) = (Arc::clone(&session), Arc::clone(&transfers), Arc::clone(&stop));
        sock.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
        std::thread::spawn(move || {
            let (mut buf, mut msg, mut n) = ([0u8; 2048], Vec::new(), 0usize);
            while !st.load(Ordering::Relaxed) {
                s.tick();
                let Ok((len, _)) = sock.recv_from(&mut buf) else { continue };
                n += 1;
                if drop_nth > 0 && n % drop_nth == 0 {
                    continue;
                }
                let Ok((h, body)) = s.channel().open(&mut buf[..len]) else { continue };
                assert_eq!(h.ty, PacketType::Link);
                s.on_packet(body);
                while s.try_read(CONTROL, &mut msg) {
                    match Ctl::read(&msg).unwrap() {
                        Ctl::Offer { id, image, bytes } => t.offered(id, image, bytes),
                        Ctl::Take(id) => t.taken(id),
                        Ctl::Clipboard(_) => t.superseded(),
                        _ => {}
                    }
                }
            }
        });
        Peer { session, transfers, received, progress, stop }
    };
    (peer(a, ba, "a", End::Client), peer(b, aa, "b", End::Host))
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn noise(n: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

const WAIT: Duration = Duration::from_secs(30);

#[test]
fn files_and_folders_arrive_whole() {
    let (a, b) = pair("files", 97);
    let src = dir("files-src");
    std::fs::create_dir_all(src.join("stuff/deep/empty")).unwrap();
    let big = noise(3_000_001);
    std::fs::write(src.join("big.bin"), &big).unwrap();
    std::fs::write(src.join("stuff/a.txt"), b"hello").unwrap();
    std::fs::write(src.join("stuff/deep/none"), b"").unwrap();
    a.transfers.copied(Copied::Files(vec![
        Source::Path(src.join("big.bin")),
        Source::Path(src.join("stuff")),
        Source::Open { name: "open.txt".into(), file: std::fs::File::open(src.join("stuff/a.txt")).unwrap() },
    ]));
    let Received::Files(got) = b.received.recv_timeout(WAIT).unwrap() else { panic!("not files") };
    assert_eq!(got.len(), 3);
    assert!(std::fs::read(&got[0]).unwrap() == big);
    assert_eq!(std::fs::read(got[1].join("a.txt")).unwrap(), b"hello");
    assert_eq!(std::fs::read(got[1].join("deep/none")).unwrap(), b"");
    assert!(got[1].join("deep/empty").is_dir());
    assert_eq!(std::fs::read(&got[2]).unwrap(), b"hello");
}

#[test]
fn an_image_goes_each_way() {
    let (a, b) = pair("image", 0);
    let (one, two) = (noise(400_000), noise(70_000));
    a.transfers.copied(Copied::Image(one.clone()));
    assert!(matches!(b.received.recv_timeout(WAIT).unwrap(), Received::Image(p) if p == one));
    b.transfers.copied(Copied::Image(two.clone()));
    assert!(matches!(a.received.recv_timeout(WAIT).unwrap(), Received::Image(p) if p == two));
}

#[test]
fn only_the_newest_copy_arrives() {
    let (a, b) = pair("newest", 0);
    a.transfers.copied(Copied::Image(noise(200_000_000)));
    std::thread::sleep(Duration::from_millis(300));
    a.transfers.copied(Copied::Image(noise(1000)));
    assert!(matches!(b.received.recv_timeout(WAIT).unwrap(), Received::Image(p) if p.len() == 1000));
    a.transfers.copied(Copied::Image(noise(200_000_000)));
    std::thread::sleep(Duration::from_millis(300));
    a.transfers.superseded();
    let mut msg = Vec::new();
    Ctl::Clipboard("text").write(&mut msg);
    a.session.try_send(CONTROL, &[&msg]).unwrap();
    assert!(b.received.recv_timeout(Duration::from_secs(1)).is_err());
}

#[test]
fn too_much_is_refused_and_a_missing_file_fails() {
    let (a, b) = pair("big", 0);
    let src = dir("big-src");
    std::fs::File::create(src.join("huge")).unwrap().set_len((1 << 30) + 1).unwrap();
    a.transfers.copied(Copied::Files(vec![Source::Path(src.join("huge"))]));
    assert_eq!(a.progress.recv_timeout(WAIT).unwrap().state, State::TooBig);
    a.transfers.copied(Copied::Files(vec![Source::Path(src.join("nothing"))]));
    assert_eq!(a.progress.recv_timeout(WAIT).unwrap().state, State::Failed);
    assert!(b.received.try_recv().is_err());
}

/// Video sent beside a transfer keeps its pace.
#[test]
fn video_does_not_wait() {
    let (a, b) = pair("video", 0);
    let size = 60_000_000;
    let t0 = Instant::now();
    a.transfers.copied(Copied::Image(noise(size)));
    let (mut worst, mut msg) = (Duration::ZERO, Vec::new());
    let frame = noise(40_000);
    let mut frames = 0;
    while b.received.try_recv().is_err() {
        assert!(t0.elapsed() < WAIT, "{} chunks left", a.session.with(|l| l.outstanding(BULK)));
        let t = Instant::now();
        a.session.try_send(VIDEO, &[&frame]).unwrap();
        assert!(b.session.read(VIDEO, &mut msg, Duration::from_secs(2), |_| {}));
        worst = worst.max(t.elapsed());
        frames += 1;
        std::thread::sleep(Duration::from_millis(8));
    }
    eprintln!("{:.0} MB/s, {frames} frames, slowest {worst:?}", size as f64 / 1e6 / t0.elapsed().as_secs_f64());
    assert!(worst < Duration::from_millis(100));
}
