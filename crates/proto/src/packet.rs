//! The 8-byte header that starts every Neutrino datagram.

use crate::wire::{Reader, WireError, Writer};

pub const VERSION: u8 = 9;

/// Where a host listens unless told otherwise. IceCube, the neutrino
/// observatory at the South Pole, watches for them with 5160 light sensors.
pub const DEFAULT_PORT: u16 = 5160;

/// Largest UDP payload Neutrino ever sends. One size on LAN and internet, so
/// nothing is ever IP-fragmented.
pub const MAX_PACKET: usize = 1200;

pub const HEADER_LEN: usize = 8;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PacketType {
    Hello = 1,
    Welcome = 2,
    Reject = 3,
    /// A chunk, ack or status of the stream transport (`link`).
    Link = 4,
    Ping = 5,
    Pong = 6,
    Bye = 7,
    /// Host → client: HELLO received, the stream is being set up.
    Setup = 8,
    /// A step of the password login (`login`).
    Login = 9,
    /// Any of the above, encrypted (`channel`).
    Sealed = 10,
}

impl PacketType {
    pub fn from_u8(v: u8) -> Result<Self, WireError> {
        use PacketType::*;
        Ok(match v {
            1 => Hello,
            2 => Welcome,
            3 => Reject,
            4 => Link,
            5 => Ping,
            6 => Pong,
            7 => Bye,
            8 => Setup,
            9 => Login,
            10 => Sealed,
            other => return Err(WireError::UnknownType(other)),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub ty: PacketType,
    /// Random per `HELLO`. Packets carrying a stale session are dropped.
    pub session: u16,
    /// Per-direction datagram counter.
    pub seq: u32,
}

impl Header {
    #[inline]
    pub fn write(&self, w: &mut Writer) -> Result<(), WireError> {
        w.u8(VERSION)?;
        w.u8(self.ty as u8)?;
        w.u16(self.session)?;
        w.u32(self.seq)
    }

    #[inline]
    pub fn read(r: &mut Reader) -> Result<Self, WireError> {
        let version = r.u8()?;
        if version != VERSION {
            return Err(WireError::BadVersion(version));
        }
        let ty = PacketType::from_u8(r.u8()?)?;
        let session = r.u16()?;
        let seq = r.u32()?;
        Ok(Self { ty, session, seq })
    }
}

/// Splits a received datagram into its header and body.
#[inline]
pub fn parse(datagram: &[u8]) -> Result<(Header, &[u8]), WireError> {
    let mut r = Reader::new(datagram);
    let header = Header::read(&mut r)?;
    Ok((header, r.rest()))
}
