//! The way to one peer: a socket, its address and, once a password login
//! gave both ends a key (`login`), a cipher. Then every datagram is sealed
//! with AES-256-GCM and only sealed ones are taken.
//!
//! A sealed datagram is a header with the type `Sealed`, which is
//! authenticated, then the encrypted type and body, then the tag. Each
//! direction has its own key and counts its datagrams: the count is the
//! nonce, and the header's `seq` is its low half.

use crate::control::{encode, Message};
use crate::packet::{parse, Header, PacketType, HEADER_LEN, MAX_PACKET};
use crate::wire::{WireError, Writer};
use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes256Gcm, Tag};
use hkdf::Hkdf;
use sha2::Sha512;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

const TAG: usize = 16;
/// What sealing adds to a datagram: the type again, and the tag.
pub const SEAL: usize = 1 + TAG;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Client,
    Host,
}

pub struct Cipher {
    ours: Aes256Gcm,
    theirs: Aes256Gcm,
    sent: AtomicU64,
    seen: Mutex<Seen>,
}

impl Cipher {
    /// From the secret both ends got out of the login.
    pub fn new(secret: &[u8], side: Side) -> Self {
        let kdf = Hkdf::<Sha512>::new(None, secret);
        let key = |from: &[u8]| {
            let mut key = [0u8; 32];
            kdf.expand(from, &mut key).expect("32 bytes is a valid length");
            Aes256Gcm::new(&key.into())
        };
        let (client, host) = (key(b"neutrino client"), key(b"neutrino host"));
        let (ours, theirs) = match side {
            Side::Client => (client, host),
            Side::Host => (host, client),
        };
        Self {
            ours,
            theirs,
            sent: AtomicU64::new(0),
            seen: Mutex::new(Seen::new()),
        }
    }

    /// Seals a whole datagram into `out`. Returns its length.
    pub fn seal(&self, datagram: &[u8], out: &mut [u8]) -> Result<usize, WireError> {
        let (header, body) = parse(datagram)?;
        let n = self.sent.fetch_add(1, Ordering::Relaxed) + 1;
        let mut w = Writer::new(out);
        Header {
            ty: PacketType::Sealed,
            session: header.session,
            seq: n as u32,
        }
        .write(&mut w)?;
        w.u8(header.ty as u8)?;
        w.bytes(body)?;
        let end = w.len();
        let (head, text) = out[..end].split_at_mut(HEADER_LEN);
        let tag = self
            .ours
            .encrypt_inout_detached(&nonce(n).into(), head, text.into())
            .map_err(|_| WireError::Invalid("sealing"))?;
        out.get_mut(end..end + TAG).ok_or(WireError::Truncated)?.copy_from_slice(&tag);
        Ok(end + TAG)
    }

    /// Opens a sealed datagram in place. Each opens once.
    pub fn open<'a>(&self, datagram: &'a mut [u8]) -> Result<(Header, &'a [u8]), WireError> {
        let (header, body) = parse(datagram)?;
        if header.ty != PacketType::Sealed {
            return Err(WireError::Invalid("not sealed"));
        }
        if body.len() < SEAL {
            return Err(WireError::Truncated);
        }
        let n = self.seen().expand(header.seq);
        let (head, rest) = datagram.split_at_mut(HEADER_LEN);
        let (text, tag) = rest.split_at_mut(rest.len() - TAG);
        let tag = Tag::try_from(&*tag).map_err(|_| WireError::Truncated)?;
        self.theirs
            .decrypt_inout_detached(&nonce(n).into(), head, (&mut *text).into(), &tag)
            .map_err(|_| WireError::Invalid("seal"))?;
        if !self.seen().first(n) {
            return Err(WireError::Invalid("replayed"));
        }
        let ty = PacketType::from_u8(text[0])?;
        Ok((Header { ty, ..header }, &text[1..]))
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn nonce(n: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(&n.to_le_bytes());
    nonce
}

/// Which datagrams came already: the newest, and a bit for each of the last
/// `WINDOW`. Older ones are dropped.
struct Seen {
    newest: u64,
    bits: [u64; WINDOW as usize / 64],
}

const WINDOW: u64 = 4096;

impl Seen {
    fn new() -> Self {
        Self { newest: 0, bits: [0; WINDOW as usize / 64] }
    }

    /// The count whose low half is `low`, nearest the newest.
    fn expand(&self, low: u32) -> u64 {
        let ahead = low.wrapping_sub(self.newest as u32) as i32;
        self.newest.wrapping_add(ahead as i64 as u64)
    }

    fn first(&mut self, n: u64) -> bool {
        let words = self.bits.len() as u64;
        if n > self.newest {
            let (from, to) = (self.newest / 64 + 1, n / 64);
            for word in from..=to.min(from + words - 1) {
                self.bits[(word % words) as usize] = 0;
            }
            self.newest = n;
        } else if self.newest / 64 - n / 64 >= words {
            return false;
        }
        let (word, bit) = (&mut self.bits[(n / 64 % words) as usize], 1 << (n % 64));
        let first = *word & bit == 0;
        *word |= bit;
        first
    }
}

pub struct Channel {
    sock: UdpSocket,
    peer: SocketAddr,
    cipher: Option<Cipher>,
}

impl Channel {
    pub fn new(sock: UdpSocket, peer: SocketAddr, cipher: Option<Cipher>) -> Self {
        Self { sock, peer, cipher }
    }

    pub fn peer(&self) -> SocketAddr {
        self.peer
    }

    pub fn is_sealed(&self) -> bool {
        self.cipher.is_some()
    }

    pub fn send(&self, datagram: &[u8]) {
        let Some(cipher) = &self.cipher else {
            let _ = self.sock.send_to(datagram, self.peer);
            return;
        };
        let mut buf = [0u8; MAX_PACKET];
        if let Ok(n) = cipher.seal(datagram, &mut buf) {
            let _ = self.sock.send_to(&buf[..n], self.peer);
        }
    }

    /// Sends one of the session's own messages.
    pub fn say<M: Message>(&self, session: u16, m: &M) {
        let mut buf = [0u8; MAX_PACKET];
        if let Ok(n) = encode(m, session, 0, &mut buf) {
            self.send(&buf[..n]);
        }
    }

    /// Reads a datagram from the peer, opening it in place if this channel
    /// is sealed.
    pub fn open<'a>(&self, datagram: &'a mut [u8]) -> Result<(Header, &'a [u8]), WireError> {
        match &self.cipher {
            Some(cipher) => cipher.open(datagram),
            None => parse(datagram),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Cipher, Cipher) {
        (Cipher::new(b"secret", Side::Client), Cipher::new(b"secret", Side::Host))
    }

    fn datagram(body: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; HEADER_LEN];
        let header = Header { ty: PacketType::Link, session: 7, seq: 0 };
        header.write(&mut Writer::new(&mut buf)).unwrap();
        buf.extend_from_slice(body);
        buf
    }

    #[test]
    fn opens_once_and_only_untouched() {
        let (client, host) = pair();
        let mut buf = [0u8; MAX_PACKET];
        let n = client.seal(&datagram(b"hello"), &mut buf).unwrap();
        assert!(!buf[..n].windows(5).any(|w| w == b"hello"));
        for i in 0..n {
            let mut bent = buf[..n].to_vec();
            bent[i] ^= 1;
            assert!(host.open(&mut bent).is_err(), "byte {i}");
        }
        // Not by the side that sealed it, either.
        assert!(client.open(&mut buf[..n].to_vec()).is_err());
        let mut copy = buf[..n].to_vec();
        let (h, body) = host.open(&mut copy).unwrap();
        assert_eq!((h.ty, h.session, body), (PacketType::Link, 7, &b"hello"[..]));
        assert!(host.open(&mut buf[..n].to_vec()).is_err());
        assert!(host.open(&mut datagram(b"plain")).is_err());
    }

    #[test]
    fn the_largest_chunk_fits() {
        let (client, _) = pair();
        let mut buf = [0u8; MAX_PACKET];
        let n = client.seal(&datagram(&[1; MAX_PACKET - HEADER_LEN - SEAL]), &mut buf).unwrap();
        assert_eq!(n, MAX_PACKET);
    }

    #[test]
    fn replays_are_caught_in_any_order() {
        let mut s = Seen::new();
        for n in [5u64, 3, 4, 64, 63, 5000, 4999, 1000, 20_000] {
            assert!(s.first(n), "{n}");
            assert!(!s.first(n), "{n} again");
        }
        assert!(!s.first(5000), "too old to tell");
    }

    #[test]
    fn the_count_outlives_its_low_half() {
        let s = Seen { newest: u32::MAX as u64 - 1, ..Seen::new() };
        assert_eq!(s.expand(3), (1 << 32) + 3);
        let s = Seen { newest: (1 << 32) + 3, ..Seen::new() };
        assert_eq!(s.expand(u32::MAX), u32::MAX as u64);
    }
}
