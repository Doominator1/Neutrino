//! Logging in with the host's password: OPAQUE (RFC 9807). Both ends prove
//! they know it without sending anything it could be guessed from, and each
//! gets the same fresh secret for the session's `channel::Cipher`.
//!
//!   client → host   `START`, again until answered
//!   host → client   `ANSWER`
//!   client → host   `FINISH`, then its HELLO, sealed
//!
//! The host keeps an `Account`, which doesn't hold the password.

use crate::channel::{Cipher, Side};
use crate::control::Message;
use crate::packet::PacketType;
use crate::wire::{Reader, WireError, Writer};
use opaque_ke::argon2::Argon2;
use opaque_ke::{
    CipherSuite, ClientLogin, ClientLoginFinishParameters, ClientRegistration, ClientRegistrationFinishParameters,
    CredentialFinalization, CredentialRequest, CredentialResponse, Identifiers, Ristretto255, ServerLogin,
    ServerLoginParameters, ServerRegistration, ServerSetup, TripleDh,
};
use rand::rngs::OsRng;

/// The shortest password a host takes.
pub const MIN_PASSWORD: usize = 8;
const CONTEXT: &[u8] = b"neutrino";

struct Suite;

impl CipherSuite for Suite {
    type OprfCs = Ristretto255;
    type KeyExchange = TripleDh<Ristretto255, sha2::Sha512>;
    type Ksf = Argon2<'static>;
}

pub const START: u8 = 1;
pub const ANSWER: u8 = 2;
pub const FINISH: u8 = 3;
/// A START is padded to this, so that the host never answers with more than
/// it got.
const START_LEN: usize = 512;

/// One step of the login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    pub step: u8,
    pub data: Vec<u8>,
}

impl Message for Login {
    const TYPE: PacketType = PacketType::Login;
    fn write_body(&self, w: &mut Writer) -> Result<(), WireError> {
        w.u8(self.step)?;
        w.u16(self.data.len() as u16)?;
        w.bytes(&self.data)?;
        if self.step == START {
            w.bytes(&[0; START_LEN][self.data.len().min(START_LEN)..])?;
        }
        Ok(())
    }
    fn read_body(r: &mut Reader) -> Result<Self, WireError> {
        let step = r.u8()?;
        let len = r.u16()? as usize;
        let data = r.take(len)?.to_vec();
        if step == START && len + r.rest().len() < START_LEN {
            return Err(WireError::Truncated);
        }
        Ok(Self { step, data })
    }
}

/// What the host keeps of its password.
pub struct Account {
    setup: ServerSetup<Suite>,
    record: ServerRegistration<Suite>,
}

impl Account {
    pub fn new(password: &str) -> Option<Self> {
        let setup = ServerSetup::<Suite>::new(&mut OsRng);
        let client = ClientRegistration::<Suite>::start(&mut OsRng, password.as_bytes()).ok()?;
        let host = ServerRegistration::<Suite>::start(&setup, client.message, CONTEXT).ok()?;
        let done = client
            .state
            .finish(&mut OsRng, password.as_bytes(), host.message, ClientRegistrationFinishParameters::default())
            .ok()?;
        Some(Self {
            setup,
            record: ServerRegistration::finish(done.message),
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let setup = self.setup.serialize();
        let mut b = (setup.len() as u16).to_le_bytes().to_vec();
        b.extend_from_slice(&setup);
        b.extend_from_slice(&self.record.serialize());
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let mut r = Reader::new(b);
        let len = r.u16().ok()? as usize;
        Some(Self {
            setup: ServerSetup::deserialize(r.take(len).ok()?).ok()?,
            record: ServerRegistration::deserialize(r.rest()).ok()?,
        })
    }

    /// Answers a START: the login under way, and the ANSWER.
    pub fn answer(&self, start: &[u8]) -> Option<(Answered, Login)> {
        let request = CredentialRequest::deserialize(start).ok()?;
        let record = Some(self.record.clone());
        let r = ServerLogin::start(&mut OsRng, &self.setup, record, request, CONTEXT, server_parameters()).ok()?;
        let data = r.message.serialize().to_vec();
        Some((Answered(r.state), Login { step: ANSWER, data }))
    }
}

fn server_parameters() -> ServerLoginParameters<'static, 'static> {
    ServerLoginParameters {
        context: Some(CONTEXT),
        identifiers: Identifiers::default(),
    }
}

/// A login the host has answered.
pub struct Answered(ServerLogin<Suite>);

impl Answered {
    /// The session's cipher, if this FINISH is from someone who knew the
    /// password.
    pub fn finish(self, finish: &[u8]) -> Option<Cipher> {
        let message = CredentialFinalization::deserialize(finish).ok()?;
        let done = self.0.finish(message, server_parameters()).ok()?;
        Some(Cipher::new(&done.session_key, Side::Host))
    }
}

/// A login the client has started.
pub struct Started {
    state: ClientLogin<Suite>,
    password: String,
}

impl Started {
    pub fn new(password: &str) -> Option<(Self, Login)> {
        let r = ClientLogin::<Suite>::start(&mut OsRng, password.as_bytes()).ok()?;
        let login = Login { step: START, data: r.message.serialize().to_vec() };
        Some((Self { state: r.state, password: password.into() }, login))
    }

    /// The session's cipher and the FINISH to send; None if the password
    /// isn't the host's.
    pub fn finish(self, answer: &[u8]) -> Option<(Cipher, Login)> {
        let response = CredentialResponse::deserialize(answer).ok()?;
        let parameters = ClientLoginFinishParameters::new(Some(CONTEXT), Identifiers::default(), None);
        let done = self.state.finish(&mut OsRng, self.password.as_bytes(), response, parameters).ok()?;
        let login = Login { step: FINISH, data: done.message.serialize().to_vec() };
        Some((Cipher::new(&done.session_key, Side::Client), login))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{decode, encode};
    use crate::packet::{parse, HEADER_LEN, MAX_PACKET};

    fn carry(l: &Login) -> (Login, usize) {
        let mut buf = [0u8; MAX_PACKET];
        let n = encode(l, 0, 0, &mut buf).unwrap();
        (decode(parse(&buf[..n]).unwrap().1).unwrap(), n)
    }

    #[test]
    fn the_right_password_gives_both_the_same_key() {
        let account = Account::from_bytes(&Account::new("correct horse").unwrap().to_bytes()).unwrap();
        let (client, start) = Started::new("correct horse").unwrap();
        let (start, asked) = carry(&start);
        let (host, answer) = account.answer(&start.data).unwrap();
        let (answer, answered) = carry(&answer);
        assert!(answered <= asked, "{answered} for {asked}");
        let (client, finish) = client.finish(&answer.data).unwrap();
        let host = host.finish(&carry(&finish).0.data).unwrap();

        let mut plain = [0u8; HEADER_LEN + 3];
        let header = crate::Header { ty: PacketType::Ping, session: 1, seq: 0 };
        header.write(&mut Writer::new(&mut plain)).unwrap();
        for (from, to) in [(&client, &host), (&host, &client)] {
            let mut buf = [0u8; MAX_PACKET];
            let n = from.seal(&plain, &mut buf).unwrap();
            assert_eq!(to.open(&mut buf[..n]).unwrap().1, [0; 3]);
        }
    }

    #[test]
    fn a_wrong_password_gets_nowhere() {
        let account = Account::new("correct horse").unwrap();
        let (client, start) = Started::new("correct house").unwrap();
        let (host, answer) = account.answer(&start.data).unwrap();
        assert!(client.finish(&answer.data).is_none());
        assert!(host.finish(&[0; 64]).is_none());
        // Nor one for another host.
        let (client, start) = Started::new("correct horse").unwrap();
        let (_, answer) = Account::new("something else").unwrap().answer(&start.data).unwrap();
        assert!(client.finish(&answer.data).is_none());
    }
}
