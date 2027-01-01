//! Who the host lets in. With a password, only a peer that logged in with it
//! (`login`) has a channel, and that channel is sealed; without one,
//! anyone who says HELLO has a plain one.

use crate::channel::{Channel, Cipher};
use crate::control::{Message, Reject, RejectReason};
use crate::login::{Account, Answered, Login, FINISH, START};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Logins an address may have open or failed at once, and how long until it
/// gets one back.
const TRIES: f64 = 10.0;
const TRY_EVERY: Duration = Duration::from_secs(10);
/// Logins answered a second, from everyone.
const ANSWERS: u32 = 200;
/// A login that isn't finished by then never will be.
const LOGIN_TIME: Duration = Duration::from_secs(10);
/// Peers, logins and addresses remembered.
const MOST: usize = 256;

pub enum Lock {
    /// No password asked.
    Open,
    /// One is asked, and nobody has chosen it yet.
    NotSetUp,
    Password(Box<Account>),
}

struct Pending {
    start: Vec<u8>,
    answer: Login,
    state: Answered,
    at: Instant,
}

pub struct Door {
    sock: UdpSocket,
    lock: Lock,
    channels: HashMap<SocketAddr, (Arc<Channel>, Instant)>,
    pending: HashMap<SocketAddr, Pending>,
    /// Tries left, as of when.
    tries: HashMap<IpAddr, (f64, Instant)>,
    /// Answers given in the second that began then.
    answers: (u32, Instant),
}

impl Door {
    pub fn new(sock: UdpSocket, lock: Lock) -> Self {
        Self {
            sock,
            lock,
            channels: HashMap::new(),
            pending: HashMap::new(),
            tries: HashMap::new(),
            answers: (0, Instant::now()),
        }
    }

    /// The channel of a peer that's in.
    pub fn channel(&self, from: SocketAddr) -> Option<Arc<Channel>> {
        self.channels.get(&from).map(|(c, _)| Arc::clone(c))
    }

    /// A HELLO from a peer that isn't in yet: lets it in if there's no
    /// password.
    pub fn knock(&mut self, from: SocketAddr) -> Option<Arc<Channel>> {
        match self.lock {
            Lock::Open => self.let_in(from, None),
            Lock::NotSetUp => self.refuse(from, RejectReason::NotSetUp),
            Lock::Password(_) => self.refuse(from, RejectReason::PasswordNeeded),
        }
    }

    pub fn login(&mut self, from: SocketAddr, login: Login) {
        let now = Instant::now();
        match login.step {
            START => {
                if let Some(p) = self.pending.get(&from).filter(|p| p.start == login.data) {
                    return self.send(from, &p.answer);
                }
                let allowed = self.may_try(from.ip(), now);
                let account = match &self.lock {
                    Lock::Open => return drop(self.refuse(from, RejectReason::NoPassword)),
                    Lock::NotSetUp => return drop(self.refuse(from, RejectReason::NotSetUp)),
                    Lock::Password(_) if !allowed => return drop(self.refuse(from, RejectReason::TooManyTries)),
                    Lock::Password(a) => a,
                };
                if now - self.answers.1 > Duration::from_secs(1) {
                    self.answers = (0, now);
                }
                if self.answers.0 == ANSWERS {
                    return;
                }
                self.answers.0 += 1;
                let Some((state, answer)) = account.answer(&login.data) else { return };
                self.send(from, &answer);
                self.pending.retain(|_, p| now - p.at < LOGIN_TIME);
                make_room(&mut self.pending, |p| p.at);
                self.pending.insert(from, Pending { start: login.data, answer, state, at: now });
            }
            FINISH => {
                let Some(p) = self.pending.remove(&from) else { return };
                if let Some(cipher) = p.state.finish(&login.data) {
                    self.tries.remove(&from.ip());
                    self.let_in(from, Some(cipher));
                }
            }
            _ => {}
        }
    }

    fn let_in(&mut self, from: SocketAddr, cipher: Option<Cipher>) -> Option<Arc<Channel>> {
        let channel = Arc::new(Channel::new(self.sock.try_clone().ok()?, from, cipher));
        make_room(&mut self.channels, |c| c.1);
        self.channels.insert(from, (Arc::clone(&channel), Instant::now()));
        Some(channel)
    }

    fn refuse(&self, to: SocketAddr, reason: RejectReason) -> Option<Arc<Channel>> {
        self.send(to, &Reject { reason });
        None
    }

    fn send<M: Message>(&self, to: SocketAddr, m: &M) {
        if let Ok(sock) = self.sock.try_clone() {
            Channel::new(sock, to, None).say(0, m);
        }
    }

    fn may_try(&mut self, ip: IpAddr, now: Instant) -> bool {
        let left = |&(left, at): &(f64, Instant)| {
            (left + (now - at).as_secs_f64() / TRY_EVERY.as_secs_f64()).min(TRIES)
        };
        if self.tries.len() >= MOST {
            self.tries.retain(|_, t| left(t) < TRIES);
            make_room(&mut self.tries, |t| t.1);
        }
        let n = self.tries.get(&ip).map_or(TRIES, left);
        let ok = n >= 1.0;
        self.tries.insert(ip, (if ok { n - 1.0 } else { n }, now));
        ok
    }
}

/// Forgets the oldest if there's no room for one more.
fn make_room<K: Copy + Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>, at: impl Fn(&V) -> Instant) {
    if map.len() >= MOST {
        if let Some(oldest) = map.iter().min_by_key(|(_, v)| at(v)).map(|(k, _)| *k) {
            map.remove(&oldest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guessing_runs_out_and_comes_back() {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut door = Door::new(sock, Lock::Open);
        let (here, there) = (IpAddr::from([10, 0, 0, 1]), IpAddr::from([10, 0, 0, 2]));
        let t = Instant::now();
        assert_eq!((0..30).filter(|_| door.may_try(here, t)).count(), TRIES as usize);
        assert!(door.may_try(there, t));
        assert!(!door.may_try(here, t + TRY_EVERY / 2));
        assert!(door.may_try(here, t + TRY_EVERY * 2));
        for i in 0..2000u32 {
            door.may_try(IpAddr::from(i.to_be_bytes()), t);
        }
        assert!(door.tries.len() <= MOST);
    }
}
