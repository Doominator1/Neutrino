//! A `Link` on a `Channel`, shared by every thread of one side of a session:
//! writers wait for room, readers wait for messages, and the receive
//! thread feeds datagrams in and drives the timers.

use crate::channel::Channel;
use crate::clock::now_us;
use crate::link::{Full, Link};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub struct Session {
    link: Mutex<Link>,
    changed: Condvar,
    channel: Arc<Channel>,
    pub id: u16,
}

impl Session {
    pub fn new(channel: Arc<Channel>, id: u16) -> Self {
        Self {
            link: Mutex::new(Link::new(id)),
            changed: Condvar::new(),
            channel,
            id,
        }
    }

    pub fn channel(&self) -> &Arc<Channel> {
        &self.channel
    }

    fn lock(&self) -> MutexGuard<'_, Link> {
        self.link.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `f` on the link (for counters).
    pub fn with<R>(&self, f: impl FnOnce(&mut Link) -> R) -> R {
        f(&mut self.lock())
    }

    /// Sends a message now, or fails if the channel has no room.
    pub fn try_send(&self, ch: u8, parts: &[&[u8]]) -> Result<(), Full> {
        self.lock().write(ch, parts, now_us(), &mut |p| self.channel.send(p))
    }

    /// Sends a message, waiting up to `wait` for room.
    pub fn send(&self, ch: u8, parts: &[&[u8]], wait: Duration) -> Result<(), Full> {
        let deadline = Instant::now() + wait;
        let mut link = self.lock();
        loop {
            match link.write(ch, parts, now_us(), &mut |p| self.channel.send(p)) {
                Ok(()) => return Ok(()),
                Err(Full) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(Full);
                    }
                    link = self
                        .changed
                        .wait_timeout(link, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
            }
        }
    }

    /// A received `LINK` datagram body.
    pub fn on_packet(&self, body: &[u8]) {
        let woke = self.lock().on_packet(body, now_us(), &mut |p| self.channel.send(p));
        if woke {
            self.changed.notify_all();
        }
    }

    /// Repairs and acks; call at least every 10ms.
    pub fn tick(&self) {
        self.lock().tick(now_us(), &mut |p| self.channel.send(p));
    }

    /// Takes the next message on `ch` if there is one.
    pub fn try_read(&self, ch: u8, out: &mut Vec<u8>) -> bool {
        self.lock().read(ch, out)
    }

    /// Waits up to `wait` for a message on `ch`. `before` runs on the link
    /// first, each time messages are waiting (to skip some).
    pub fn read(
        &self,
        ch: u8,
        out: &mut Vec<u8>,
        wait: Duration,
        mut before: impl FnMut(&mut Link),
    ) -> bool {
        let deadline = Instant::now() + wait;
        let mut link = self.lock();
        loop {
            if link.ready(ch) > 0 {
                before(&mut link);
                return link.read(ch, out);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            link = self
                .changed
                .wait_timeout(link, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Waits up to `wait` for anything to arrive or be acknowledged.
    pub fn wait(&self, wait: Duration) {
        drop(self.changed.wait_timeout(self.lock(), wait));
    }

    /// Wakes every thread waiting in `read` or `send` (to stop).
    pub fn wake(&self) {
        self.changed.notify_all();
    }
}
