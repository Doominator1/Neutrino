//! The real client against the real door: who gets a session, and how.

use neutrino_client_core::*;
use neutrino_proto::control::{decode, Hello, Welcome};
use neutrino_proto::door::{Door, Lock};
use neutrino_proto::login::{Account, Login};
use neutrino_proto::{parse, PacketType, MAX_PACKET};
use std::ffi::{c_char, c_void, CStr, CString};
use std::net::UdpSocket;
use std::sync::mpsc::{channel, Sender};
use std::time::Duration;

/// A host as far as its door, that welcomes everyone it lets in. Lives as
/// long as the test. Reports whether each HELLO came sealed.
fn host(lock: Lock, hellos: Sender<bool>) -> u16 {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = sock.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut door = Door::new(sock.try_clone().unwrap(), lock);
        let mut buf = [0u8; MAX_PACKET];
        while let Ok((n, from)) = sock.recv_from(&mut buf) {
            let Ok((h, body)) = parse(&buf[..n]) else { continue };
            if h.ty == PacketType::Login {
                door.login(from, decode::<Login>(body).unwrap());
                continue;
            }
            let way = match door.channel(from) {
                Some(c) => Some(c),
                None if h.ty == PacketType::Hello => door.knock(from),
                None => None,
            };
            let Some(way) = way else { continue };
            let Ok((h, body)) = way.open(&mut buf[..n]) else { continue };
            if h.ty == PacketType::Hello {
                let hello: Hello = decode(body).unwrap();
                let _ = hellos.send(way.is_sealed());
                way.say(1, &Welcome { request: hello.request, config: hello.config });
            }
        }
    });
    port
}

fn check(port: u16, password: Option<&str>) -> (i32, String) {
    let password = password.map(|p| CString::new(p).unwrap());
    let mut msg = [0 as c_char; 300];
    let kind = unsafe {
        neutrino_check(
            c"127.0.0.1".as_ptr(),
            port,
            password.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
            msg.as_mut_ptr(),
            msg.len(),
        )
    };
    (kind, unsafe { CStr::from_ptr(msg.as_ptr()) }.to_string_lossy().into_owned())
}

/// The first event of a session.
fn connect(port: u16, password: Option<&str>) -> i32 {
    extern "C" fn event(ctx: *mut c_void, kind: i32, _: *const NeutrinoConfig, _: *const c_char) {
        let _ = unsafe { &*(ctx as *const Sender<i32>) }.send(kind);
    }
    extern "C" fn frame(_: *mut c_void, _: *const NeutrinoFrame) -> u8 { 1 }
    extern "C" fn bytes(_: *mut c_void, _: *const u8, _: usize) {}
    extern "C" fn files(_: *mut c_void, _: *const *const c_char, _: usize) {}
    extern "C" fn rumble(_: *mut c_void, _: u8, _: u8, _: u8) {}
    extern "C" fn shape(_: *mut c_void, _: *const u8, _: u16, _: u16, _: u16, _: u16) {}
    extern "C" fn pointer(_: *mut c_void, _: i32, _: i32, _: u8) {}
    let (tx, events) = channel::<i32>();
    let tx = Box::new(tx);
    let callbacks = NeutrinoCallbacks {
        frame,
        event,
        clipboard: bytes,
        clipboard_image: bytes,
        clipboard_files: files,
        rumble,
        pointer_shape: shape,
        pointer,
        ctx: &*tx as *const _ as *mut c_void,
    };
    let config = NeutrinoConfig {
        width: 1280,
        height: 720,
        refresh_hz: 60,
        hide_screen: 1,
        mute_host: 1,
        max_mbps: 0,
        minimize_all: 0,
        mic: 0,
        camera: 0,
    };
    let password = password.map(|p| CString::new(p).unwrap());
    let dir = CString::new(std::env::temp_dir().to_str().unwrap()).unwrap();
    let client = unsafe {
        neutrino_connect(
            c"127.0.0.1".as_ptr(),
            port,
            password.as_ref().map_or(std::ptr::null(), |p| p.as_ptr()),
            config,
            dir.as_ptr(),
            callbacks,
        )
    };
    let first = events.recv_timeout(Duration::from_secs(5)).unwrap();
    unsafe { neutrino_disconnect(client) };
    first
}

#[test]
fn a_password_lets_in_and_seals() {
    let (tx, hellos) = channel();
    let port = host(Lock::Password(Box::new(Account::new("correct horse").unwrap())), tx);
    assert_eq!(check(port, None).0, NEUTRINO_PASSWORD_NEEDED);
    assert_eq!(check(port, Some("wrong horse")), (NEUTRINO_PASSWORD_WRONG, "Wrong password.".into()));
    assert_eq!(check(port, Some("correct horse")).0, 0);
    assert_eq!(connect(port, None), NEUTRINO_PASSWORD_NEEDED);
    assert_eq!(connect(port, Some("wrong horse")), NEUTRINO_PASSWORD_WRONG);
    assert!(hellos.try_recv().is_err());
    assert_eq!(connect(port, Some("correct horse")), NEUTRINO_CONNECTED);
    assert!(hellos.try_iter().all(|sealed| sealed));
    // Getting in gives the tries back; guessing uses them up.
    let guesses: Vec<i32> = (0..11).map(|_| check(port, Some("a guess")).0).collect();
    assert_eq!(guesses[..10], [NEUTRINO_PASSWORD_WRONG; 10]);
    assert_eq!(guesses[10], NEUTRINO_ERROR);
}

#[test]
fn without_one_it_is_open_but_never_by_surprise() {
    let (tx, hellos) = channel();
    let port = host(Lock::Open, tx);
    assert_eq!(check(port, None).0, 0);
    assert_eq!(connect(port, None), NEUTRINO_CONNECTED);
    assert!(hellos.try_iter().any(|sealed| !sealed));
    assert_eq!(connect(port, Some("correct horse")), NEUTRINO_NO_PASSWORD);
}

#[test]
fn nobody_gets_in_before_there_is_a_password() {
    let port = host(Lock::NotSetUp, channel().0);
    assert_eq!(check(port, None).0, NEUTRINO_ERROR);
    assert_eq!(connect(port, None), NEUTRINO_ERROR);
}
