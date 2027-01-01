//! The datagrams that set up and keep a session: `HELLO`, `WELCOME`,
//! `REJECT`, `PING`/`PONG` and `BYE`. Everything else travels as messages
//! on the stream transport (`link`, `stream`). Each one is a fixed binary
//! layout with strict decoding (no trailing bytes).

use crate::packet::{Header, PacketType};
use crate::wire::{Reader, WireError, Writer};

pub trait Message: Sized {
    const TYPE: PacketType;
    fn write_body(&self, w: &mut Writer) -> Result<(), WireError>;
    fn read_body(r: &mut Reader) -> Result<Self, WireError>;
}

/// Encodes a full datagram (header + body) into `buf`. Returns its length.
pub fn encode<M: Message>(
    msg: &M,
    session: u16,
    seq: u32,
    buf: &mut [u8],
) -> Result<usize, WireError> {
    let mut w = Writer::new(buf);
    Header {
        ty: M::TYPE,
        session,
        seq,
    }
    .write(&mut w)?;
    msg.write_body(&mut w)?;
    Ok(w.len())
}

/// Decodes a message body (the bytes after the header).
pub fn decode<M: Message>(body: &[u8]) -> Result<M, WireError> {
    let mut r = Reader::new(body);
    let m = M::read_body(&mut r)?;
    r.finish()?;
    Ok(m)
}

/// Everything the client decides about the stream. The client is the single
/// source of truth; the host applies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamConfig {
    /// The host's virtual display size. 0×0 asks for the host's own screen
    /// size (its primary display), and WELCOME carries the real one.
    pub width: u16,
    pub height: u16,
    /// Host virtual display refresh, which is also the encode rate cap.
    pub refresh_hz: u16,
    /// Turn the host's physical displays off while streaming. Otherwise they
    /// mirror the stream.
    pub hide_screen: bool,
    /// Keep the host's speakers muted while streaming (the audio still
    /// comes through to the client).
    pub mute_host: bool,
    /// The bitrate congestion control may climb to.
    pub max_bitrate: MaxBitrate,
    /// Minimize every window on the host once the session ends and its
    /// own displays are back.
    pub minimize_all: bool,
    /// The client sends its microphone: the host has one that plays it.
    pub mic: bool,
    /// The client sends its camera: the host has one that shows it.
    pub camera: bool,
}

/// The max bitrate setting. On the wire a `u16`: 0 dynamic, `u16::MAX`
/// unlimited, otherwise Mbps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaxBitrate {
    /// As much as keeps delivery smooth, from the stream's size and rate
    /// (`rate::ceiling`).
    Dynamic,
    Mbps(u16),
    Unlimited,
}

impl MaxBitrate {
    pub fn from_wire(v: u16) -> Self {
        match v {
            0 => MaxBitrate::Dynamic,
            u16::MAX => MaxBitrate::Unlimited,
            m => MaxBitrate::Mbps(m),
        }
    }

    pub fn to_wire(self) -> u16 {
        match self {
            MaxBitrate::Dynamic => 0,
            MaxBitrate::Mbps(m) => m,
            MaxBitrate::Unlimited => u16::MAX,
        }
    }
}

impl StreamConfig {
    /// Whether `other` streams the same video: then a change between them
    /// (everything named here) needs no new display, capture or encoder.
    pub fn same_video(&self, other: &StreamConfig) -> bool {
        StreamConfig {
            mute_host: other.mute_host,
            max_bitrate: other.max_bitrate,
            minimize_all: other.minimize_all,
            mic: other.mic,
            camera: other.camera,
            ..*self
        } == *other
    }
}

impl StreamConfig {
    pub fn validate(&self) -> Result<(), WireError> {
        let host_size = self.width == 0 && self.height == 0;
        if !host_size
            && (self.width == 0
                || self.height == 0
                || !self.width.is_multiple_of(2)
                || !self.height.is_multiple_of(2))
        {
            return Err(WireError::Invalid("resolution"));
        }
        if !(1..=480).contains(&self.refresh_hz) {
            return Err(WireError::Invalid("refresh_hz"));
        }
        Ok(())
    }

    fn write(&self, w: &mut Writer) -> Result<(), WireError> {
        w.u16(self.width)?;
        w.u16(self.height)?;
        w.u16(self.refresh_hz)?;
        w.u8(self.hide_screen as u8)?;
        w.u8(self.mute_host as u8)?;
        w.u16(self.max_bitrate.to_wire())?;
        w.u8(self.minimize_all as u8)?;
        w.u8(self.mic as u8)?;
        w.u8(self.camera as u8)
    }

    fn read(r: &mut Reader) -> Result<Self, WireError> {
        let c = Self {
            width: r.u16()?,
            height: r.u16()?,
            refresh_hz: r.u16()?,
            hide_screen: flag(r.u8()?, "hide_screen")?,
            mute_host: flag(r.u8()?, "mute_host")?,
            max_bitrate: MaxBitrate::from_wire(r.u16()?),
            minimize_all: flag(r.u8()?, "minimize_all")?,
            mic: flag(r.u8()?, "mic")?,
            camera: flag(r.u8()?, "camera")?,
        };
        c.validate()?;
        Ok(c)
    }
}

fn flag(v: u8, what: &'static str) -> Result<bool, WireError> {
    match v {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(WireError::Invalid(what)),
    }
}

/// Starts a session, or, from the session's own client with a new
/// `request`, changes its stream config in place (same session, no
/// reconnect).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hello {
    /// Counts the client's config changes; WELCOME echoes it.
    pub request: u16,
    pub config: StreamConfig,
}

impl Message for Hello {
    const TYPE: PacketType = PacketType::Hello;
    fn write_body(&self, w: &mut Writer) -> Result<(), WireError> {
        w.u16(self.request)?;
        self.config.write(w)
    }
    fn read_body(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Self {
            request: r.u16()?,
            config: StreamConfig::read(r)?,
        })
    }
}

/// The session id is in the header. Parameter sets travel in-band with the
/// first IDR of the stream (and of every reconfiguration).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Welcome {
    /// The HELLO request this answers.
    pub request: u16,
    /// What the host actually streams.
    pub config: StreamConfig,
}

impl Message for Welcome {
    const TYPE: PacketType = PacketType::Welcome;
    fn write_body(&self, w: &mut Writer) -> Result<(), WireError> {
        w.u16(self.request)?;
        self.config.write(w)
    }
    fn read_body(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Self {
            request: r.u16()?,
            config: StreamConfig::read(r)?,
        })
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    /// The HELLO's stream config didn't validate.
    BadConfig = 1,
    /// The host only takes password logins.
    PasswordNeeded = 2,
    /// The host has no password: a login can't work.
    NoPassword = 3,
    /// The host wants a password, and nobody has chosen one on it yet.
    NotSetUp = 4,
    /// Too many logins from this address didn't finish.
    TooManyTries = 5,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reject {
    pub reason: RejectReason,
}

impl Message for Reject {
    const TYPE: PacketType = PacketType::Reject;
    fn write_body(&self, w: &mut Writer) -> Result<(), WireError> {
        w.u8(self.reason as u8)
    }
    fn read_body(r: &mut Reader) -> Result<Self, WireError> {
        let reason = match r.u8()? {
            1 => RejectReason::BadConfig,
            2 => RejectReason::PasswordNeeded,
            3 => RejectReason::NoPassword,
            4 => RejectReason::NotSetUp,
            5 => RejectReason::TooManyTries,
            _ => return Err(WireError::Invalid("reject reason")),
        };
        Ok(Self { reason })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ping {
    pub client_ts_us: u64,
}

impl Message for Ping {
    const TYPE: PacketType = PacketType::Ping;
    fn write_body(&self, w: &mut Writer) -> Result<(), WireError> {
        w.u64(self.client_ts_us)
    }
    fn read_body(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Self {
            client_ts_us: r.u64()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pong {
    /// Echo of `Ping::client_ts_us`.
    pub client_ts_us: u64,
    pub host_rx_us: u64,
    pub host_tx_us: u64,
}

impl Message for Pong {
    const TYPE: PacketType = PacketType::Pong;
    fn write_body(&self, w: &mut Writer) -> Result<(), WireError> {
        w.u64(self.client_ts_us)?;
        w.u64(self.host_rx_us)?;
        w.u64(self.host_tx_us)
    }
    fn read_body(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Self {
            client_ts_us: r.u64()?,
            host_rx_us: r.u64()?,
            host_tx_us: r.u64()?,
        })
    }
}

/// Ends a session, saying why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bye {
    pub reason: ByeReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ByeReason {
    /// The client disconnected.
    Left = 0,
    /// Nothing arrived from the other end for `SILENCE_TIMEOUT_US`.
    TimedOut = 1,
    /// Another client connected to the host.
    Replaced = 2,
    /// The host is shutting down.
    HostStopping = 3,
    /// The host couldn't set up or keep up the stream (its log says why).
    HostError = 4,
}

impl ByeReason {
    /// For the user, completing "The host ended the session: …".
    pub fn describe(self) -> &'static str {
        match self {
            ByeReason::Left => "disconnected",
            ByeReason::TimedOut => "it heard nothing from this device for 10 seconds",
            ByeReason::Replaced => "another device connected to it",
            ByeReason::HostStopping => "Neutrino on the host is shutting down",
            ByeReason::HostError => "the stream failed on the host (its log has the details)",
        }
    }
}

impl Message for Bye {
    const TYPE: PacketType = PacketType::Bye;
    fn write_body(&self, w: &mut Writer) -> Result<(), WireError> {
        w.u8(self.reason as u8)
    }
    fn read_body(r: &mut Reader) -> Result<Self, WireError> {
        let reason = match r.u8()? {
            0 => ByeReason::Left,
            1 => ByeReason::TimedOut,
            2 => ByeReason::Replaced,
            3 => ByeReason::HostStopping,
            4 => ByeReason::HostError,
            _ => return Err(WireError::Invalid("bye reason")),
        };
        Ok(Self { reason })
    }
}

/// Host → client, answering every HELLO at once: the host is there and
/// setting the stream up (WELCOME follows when it's ready).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setup;

impl Message for Setup {
    const TYPE: PacketType = PacketType::Setup;
    fn write_body(&self, _w: &mut Writer) -> Result<(), WireError> {
        Ok(())
    }
    fn read_body(_r: &mut Reader) -> Result<Self, WireError> {
        Ok(Self)
    }
}

/// Either end gives up on the session after this long without a packet.
pub const SILENCE_TIMEOUT_US: u64 = 10_000_000;
