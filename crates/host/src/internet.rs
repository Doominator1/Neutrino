//! Reaching this PC from the internet: its public address, for the tray to
//! show, and with UPnP on, a port the router is asked to open. The port is
//! borrowed an hour at a time and given back when the engine stops.

use crate::engine::log;
use crate::ipc::Status;
use igd_next::{search_gateway, AddPortError, Gateway, PortMappingProtocol::UDP, SearchOptions};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

const LOOK_EVERY: Duration = Duration::from_secs(60);
const REFRESH_EVERY: Duration = Duration::from_secs(300);
const LEASE_SECS: u32 = 3600;
/// Ports tried, from ours up, in case others are taken on the router.
const PORTS: u16 = 10;
const ROUTER_WAIT: Duration = Duration::from_secs(3);
/// Says which address a packet came from (STUN, RFC 8489).
const STUN: &str = "stun.cloudflare.com:3478";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upnp {
    /// Not in use: the port is fixed.
    Unused,
    Open,
    /// No router answers UPnP.
    Off,
    /// The router answers, and doesn't open the port.
    Refused,
    /// The router opened it, but isn't the one on the internet.
    Nested,
}

impl Upnp {
    const ALL: [(Self, &'static str); 5] = [
        (Self::Unused, "unused"),
        (Self::Open, "open"),
        (Self::Off, "off"),
        (Self::Refused, "refused"),
        (Self::Nested, "nested"),
    ];

    pub fn name(self) -> &'static str {
        Self::ALL.iter().find(|a| a.0 == self).map_or("", |a| a.1)
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|a| a.1 == name).map(|a| a.0)
    }
}

/// Runs until dropped.
pub struct Internet {
    stop: Option<Sender<()>>,
    done: Receiver<()>,
}

impl Internet {
    pub fn start(status: Arc<Status>, port: u16, upnp: bool) -> crate::Result<Self> {
        let (stop, stopped) = channel();
        let (finished, done) = channel();
        std::thread::Builder::new()
            .name("internet".into())
            .spawn(move || {
                run(&status, port, upnp, &stopped);
                let _ = finished.send(());
            })
            .map_err(|e| crate::Error(format!("spawning internet: {e}")))?;
        Ok(Self { stop: Some(stop), done })
    }
}

impl Drop for Internet {
    fn drop(&mut self) {
        self.stop = None;
        // The router gets this long to take its port back.
        let _ = self.done.recv_timeout(Duration::from_secs(2));
    }
}

fn run(status: &Status, port: u16, upnp: bool, stopped: &Receiver<()>) {
    let mut opened: Option<(Gateway, u16)> = None;
    let mut last: Option<(Option<Ipv4Addr>, Upnp, Instant)> = None;
    loop {
        let local = local_address();
        let due = last.is_none_or(|(l, state, at)| {
            l != local || at.elapsed() >= REFRESH_EVERY || !matches!(state, Upnp::Open | Upnp::Unused)
        });
        if due {
            let public = local.and_then(|_| public_address().ok());
            let state = match local {
                _ if !upnp => Upnp::Unused,
                Some(local) => open(local, port, public, &mut opened),
                None => Upnp::Off,
            };
            if last.is_none_or(|l| l.1 != state) && upnp {
                log(format!("UPnP: {}", state.name()));
            }
            let outside = opened.as_ref().filter(|_| upnp).map_or(port, |o| o.1);
            status.set_internet(public, outside, state);
            last = Some((local, state, Instant::now()));
        }
        if stopped.recv_timeout(LOOK_EVERY) != Err(RecvTimeoutError::Timeout) {
            break;
        }
    }
    if let Some((router, port)) = opened {
        let _ = router.remove_port(UDP, port);
    }
}

fn open(local: Ipv4Addr, port: u16, public: Option<Ipv4Addr>, opened: &mut Option<(Gateway, u16)>) -> Upnp {
    let mut options = SearchOptions::default();
    options.bind_addr = (local, 0).into();
    options.timeout = Some(ROUTER_WAIT);
    options.single_search_timeout = Some(ROUTER_WAIT);
    let Ok(router) = search_gateway(options) else {
        *opened = None;
        return Upnp::Off;
    };
    let to = SocketAddr::from((local, port));
    let first = opened.take().map_or(port, |o| o.1);
    let ports = std::iter::once(first).chain((0..PORTS).filter_map(|i| port.checked_add(i)).filter(|&p| p != first));
    for outside in ports {
        let add = |lease| router.add_port(UDP, outside, to, lease, "Neutrino");
        let added = match add(LEASE_SECS) {
            Err(AddPortError::OnlyPermanentLeasesSupported) => add(0),
            r => r,
        };
        match added {
            Ok(()) => {
                let outer = router.get_external_ip().ok();
                *opened = Some((router, outside));
                return match (outer, public) {
                    (Some(IpAddr::V4(outer)), Some(public)) if outer != public => Upnp::Nested,
                    _ => Upnp::Open,
                };
            }
            Err(AddPortError::PortInUse) => {}
            Err(e) => {
                log(format!("UPnP: {e}"));
                return Upnp::Refused;
            }
        }
    }
    Upnp::Refused
}

/// This PC's address on the network that leads to the internet. Connecting
/// a UDP socket picks the route and sends nothing.
pub fn local_address() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect((Ipv4Addr::new(1, 1, 1, 1), 53)).ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

const COOKIE: u32 = 0x2112_A442;

fn public_address() -> std::io::Result<Ipv4Addr> {
    let server = STUN.to_socket_addrs()?.find(SocketAddr::is_ipv4).ok_or(std::io::ErrorKind::NotFound)?;
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    s.connect(server)?;
    s.set_read_timeout(Some(Duration::from_millis(700)))?;
    // A binding request: type, no attributes, the cookie, a random id.
    let mut ask = [0u8; 20];
    ask[1] = 1;
    ask[4..8].copy_from_slice(&COOKIE.to_be_bytes());
    let id = || RandomState::new().build_hasher().finish().to_be_bytes();
    ask[8..16].copy_from_slice(&id());
    ask[16..].copy_from_slice(&id()[..4]);
    let mut buf = [0u8; 600];
    for _ in 0..3 {
        s.send(&ask)?;
        if let Ok(n) = s.recv(&mut buf) {
            if let Some(a) = mapped(&buf[..n], &ask[4..]) {
                return Ok(*a.ip());
            }
        }
    }
    Err(std::io::ErrorKind::TimedOut.into())
}

/// The XOR-MAPPED-ADDRESS in the answer to our request.
fn mapped(answer: &[u8], ours: &[u8]) -> Option<SocketAddrV4> {
    if answer.get(..2)? != [1, 1] || answer.get(4..20)? != ours {
        return None;
    }
    let mut rest = &answer[20..];
    loop {
        let len = u16::from_be_bytes([*rest.get(2)?, *rest.get(3)?]) as usize;
        let value = rest.get(4..4 + len)?;
        if rest[..2] == [0, 0x20] && len == 8 && value[1] == 1 {
            let port = u16::from_be_bytes([value[2], value[3]]) ^ (COOKIE >> 16) as u16;
            let ip = u32::from_be_bytes([value[4], value[5], value[6], value[7]]) ^ COOKIE;
            return Some(SocketAddrV4::new(ip.into(), port));
        }
        rest = rest.get(4 + len.next_multiple_of(4)..)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sample response of RFC 5769, 2.2.
    #[test]
    fn reads_the_address_out_of_an_answer() {
        let answer = [
            0x01, 0x01, 0x00, 0x1c, 0x21, 0x12, 0xa4, 0x42, 0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa,
            0x87, 0xdf, 0xae, 0x80, 0x22, 0x00, 0x0b, 0x74, 0x65, 0x73, 0x74, 0x20, 0x76, 0x65, 0x63, 0x74, 0x6f,
            0x72, 0x20, 0x00, 0x20, 0x00, 0x08, 0x00, 0x01, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43,
        ];
        assert_eq!(mapped(&answer, &answer[4..20]), Some("192.0.2.1:32853".parse().unwrap()));
        assert_eq!(mapped(&answer, &[0; 16]), None);
        for n in 0..answer.len() {
            assert_eq!(mapped(&answer[..n], &answer[4..20]), None);
        }
    }
}
