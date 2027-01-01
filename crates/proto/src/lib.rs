//! Neutrino wire protocol, shared by host and client.
//!
//! Everything here is platform-independent. See `docs/ARCHITECTURE.md`
//! for the protocol description.

pub mod audio;
pub mod camera;
pub mod channel;
pub mod clock;
pub mod control;
pub mod door;
pub mod input;
pub mod link;
pub mod login;
pub mod packet;
pub mod rate;
pub mod session;
pub mod stream;
pub mod transfer;
pub mod wire;

pub use clock::{now_us, ClockSync};
pub use packet::{parse, Header, PacketType, DEFAULT_PORT, HEADER_LEN, MAX_PACKET, VERSION};
pub use wire::WireError;
