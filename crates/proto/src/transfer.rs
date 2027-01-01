//! Images and files on the clipboard.
//!
//! The side where something is copied offers it (`Ctl::Offer`), the other
//! asks for it (`Ctl::Take`), and it travels as messages on the bulk
//! channel. The newest copy, on either side, replaces whatever is still on
//! its way.
//!
//! A transfer gives way to the stream: it keeps only as much in flight as
//! doesn't delay anything else, growing while the round trip stays what it
//! was and shrinking as soon as it doesn't or video is late.

use crate::link::{BULK, CHUNK, CONTROL, VIDEO};
use crate::session::Session;
use crate::stream::Ctl;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The most one copy may hold.
pub const MAX_BYTES: u64 = 1 << 30;
const MAX_ENTRIES: usize = 20_000;

const IMAGE: u8 = 0;
const DIR: u8 = 1;
const FILE: u8 = 2;
const DATA: u8 = 3;
const DONE: u8 = 4;
const GONE: u8 = 5;
/// `{id u32, tag u8}` before every bulk message.
const HEAD: usize = 5;
const MESSAGE_CHUNKS: u32 = 4;
const PIECE: usize = MESSAGE_CHUNKS as usize * CHUNK - HEAD;

/// Something copied here.
pub enum Copied {
    /// PNG.
    Image(Vec<u8>),
    Files(Vec<Source>),
}

pub enum Source {
    /// A file or a folder with everything in it.
    Path(PathBuf),
    Open { name: String, file: File },
}

/// Something copied on the other side, all of it here now.
pub enum Received {
    /// PNG.
    Image(Vec<u8>),
    /// The copied files and folders themselves, not what's in the folders.
    Files(Vec<PathBuf>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Moving { bytes: u64 },
    Done,
    /// Nothing was sent.
    TooBig,
    Failed,
}

#[derive(Debug, Clone, Copy)]
pub struct Progress {
    /// Sending, or receiving.
    pub sending: bool,
    pub image: bool,
    pub total: u64,
    pub state: State,
}

/// What a side does with transfers. Called on their two threads.
pub trait Events: Send + Sync + 'static {
    /// First on each thread, before it touches any file. False: it mustn't,
    /// and the thread ends.
    fn enter(&self) -> bool {
        true
    }
    fn received(&self, what: Received);
    /// At most twice a second while it moves, and once at the end.
    fn progress(&self, p: Progress);
}

#[derive(Default)]
struct Turn {
    /// Copied and not yet offered.
    copied: Option<Copied>,
    /// Bumped by every copy on either side: older work stops.
    outgoing: u32,
    /// The other side wants this offer.
    taken: Option<u32>,
    /// The offer being received.
    incoming: Option<Offer>,
    stop: bool,
}

#[derive(Clone, Copy)]
struct Offer {
    id: u32,
    image: bool,
    bytes: u64,
}

struct Shared {
    session: Arc<Session>,
    events: Box<dyn Events>,
    turn: Mutex<Turn>,
    changed: Condvar,
    /// Where received files go, each transfer in a folder of its own.
    dir: PathBuf,
}

impl Shared {
    fn turn(&self) -> MutexGuard<'_, Turn> {
        self.turn.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn control(&self, m: Ctl) -> bool {
        let mut msg = Vec::new();
        m.write(&mut msg);
        self.session.send(CONTROL, &[&msg], Duration::from_secs(1)).is_ok()
    }
}

/// One session's transfers, both ways. Dropping it ends them.
pub struct Transfers {
    shared: Arc<Shared>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Transfers {
    pub fn start(session: Arc<Session>, dir: PathBuf, events: impl Events) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            session,
            events: Box::new(events),
            turn: Mutex::default(),
            changed: Condvar::new(),
            dir,
        });
        let mut t = Self { shared, threads: Vec::new() };
        for (name, run) in [("clip-send", send_loop as fn(&Shared)), ("clip-receive", receive_loop)] {
            let sh = Arc::clone(&t.shared);
            t.threads.push(std::thread::Builder::new().name(name.into()).spawn(move || {
                if sh.events.enter() {
                    run(&sh)
                }
            })?);
        }
        Ok(t)
    }

    /// Something was copied here.
    pub fn copied(&self, what: Copied) {
        self.replace(Some(what));
    }

    /// Text was copied, here or there: whatever was on its way is old.
    pub fn superseded(&self) {
        self.replace(None);
    }

    fn replace(&self, what: Option<Copied>) {
        let mut t = self.shared.turn();
        t.outgoing = t.outgoing.wrapping_add(1);
        t.copied = what;
        t.taken = None;
        t.incoming = None;
        self.shared.changed.notify_all();
    }

    /// `Ctl::Offer` arrived.
    pub fn offered(&self, id: u32, image: bool, bytes: u64) {
        self.replace(None);
        if bytes <= MAX_BYTES {
            self.shared.turn().incoming = Some(Offer { id, image, bytes });
            // Called where the link is received: never wait for it here.
            let mut msg = Vec::new();
            Ctl::Take(id).write(&mut msg);
            let _ = self.shared.session.try_send(CONTROL, &[&msg]);
        }
    }

    /// `Ctl::Take` arrived.
    pub fn taken(&self, id: u32) {
        self.shared.turn().taken = Some(id);
        self.shared.changed.notify_all();
    }
}

impl Drop for Transfers {
    fn drop(&mut self) {
        self.shared.turn().stop = true;
        self.shared.changed.notify_all();
        self.shared.session.wake();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Reports at most twice a second.
struct Reporter<'a> {
    events: &'a dyn Events,
    progress: Progress,
    last: Instant,
}

impl<'a> Reporter<'a> {
    fn new(sh: &'a Shared, sending: bool, image: bool, total: u64) -> Self {
        let state = State::Moving { bytes: 0 };
        Self { events: &*sh.events, progress: Progress { sending, image, total, state }, last: Instant::now() }
    }

    fn moved(&mut self, bytes: u64) {
        if self.last.elapsed() >= Duration::from_millis(500) {
            self.end(State::Moving { bytes });
            self.last = Instant::now();
        }
    }

    fn end(&mut self, state: State) {
        self.progress.state = state;
        self.events.progress(self.progress);
    }
}

// ---- sending

enum Entry {
    Image(Vec<u8>),
    Dir(String),
    File { name: String, from: From, bytes: u64 },
}

enum From {
    Path(PathBuf),
    Open(File),
}

/// Everything in `what`, folders before what's in them, and its size.
fn list(what: Copied) -> std::io::Result<(Vec<Entry>, u64)> {
    let mut out = Vec::new();
    match what {
        Copied::Image(png) => out.push(Entry::Image(png)),
        Copied::Files(sources) => {
            for s in sources {
                match s {
                    Source::Open { name, file } => {
                        let bytes = file.metadata()?.len();
                        out.push(Entry::File { name, from: From::Open(file), bytes });
                    }
                    Source::Path(p) => {
                        let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
                        walk(&p, name, &fs::metadata(&p)?, &mut out)?;
                    }
                }
            }
        }
    }
    let total = out.iter().map(|e| match e {
        Entry::Image(png) => png.len() as u64,
        Entry::Dir(_) => 0,
        Entry::File { bytes, .. } => *bytes,
    });
    let total = total.sum();
    Ok((out, total))
}

fn walk(path: &Path, name: String, meta: &fs::Metadata, out: &mut Vec<Entry>) -> std::io::Result<()> {
    if out.len() >= MAX_ENTRIES {
        return Err(std::io::Error::other("too many files"));
    }
    if meta.is_file() {
        out.push(Entry::File { name, from: From::Path(path.into()), bytes: meta.len() });
    } else if meta.is_dir() {
        out.push(Entry::Dir(name.clone()));
        for e in fs::read_dir(path)? {
            let e = e?;
            // Links stay out: they may point anywhere, back up included.
            let inside = format!("{name}/{}", e.file_name().to_string_lossy());
            walk(&e.path(), inside, &e.metadata()?, out)?;
        }
    }
    Ok(())
}

fn send_loop(sh: &Shared) {
    loop {
        let (what, id) = {
            let mut t = sh.turn();
            loop {
                if t.stop {
                    return;
                }
                if let Some(c) = t.copied.take() {
                    break (c, t.outgoing);
                }
                t = sh.changed.wait(t).unwrap_or_else(|e| e.into_inner());
            }
        };
        let image = matches!(what, Copied::Image(_));
        let (entries, total) = match list(what) {
            Ok(l) => l,
            Err(_) => {
                Reporter::new(sh, true, image, 0).end(State::Failed);
                continue;
            }
        };
        let mut report = Reporter::new(sh, true, image, total);
        if total > MAX_BYTES {
            report.end(State::TooBig);
            continue;
        }
        if entries.is_empty() || !sh.control(Ctl::Offer { id, image, bytes: total }) {
            continue;
        }
        let wanted = {
            let mut t = sh.turn();
            while !t.stop && t.outgoing == id && t.taken != Some(id) {
                t = sh.changed.wait(t).unwrap_or_else(|e| e.into_inner());
            }
            !t.stop && t.outgoing == id
        };
        if !wanted {
            continue;
        }
        let mut out = Outgoing { sh, id, pace: Pace::new(&sh.session), sent: 0, report };
        match out.all(entries) {
            Ok(()) => out.report.end(State::Done),
            Err(Stop::Superseded) => {
                out.message(GONE, &[]).ok();
            }
            Err(Stop::Failed) => {
                out.message(GONE, &[]).ok();
                out.report.end(State::Failed);
            }
        }
    }
}

enum Stop {
    Superseded,
    Failed,
}

struct Outgoing<'a> {
    sh: &'a Shared,
    id: u32,
    pace: Pace<'a>,
    sent: u64,
    report: Reporter<'a>,
}

impl Outgoing<'_> {
    fn all(&mut self, entries: Vec<Entry>) -> Result<(), Stop> {
        for e in entries {
            match e {
                Entry::Image(png) => {
                    self.send(IMAGE, &[])?;
                    self.data(&mut &png[..], png.len() as u64)?;
                }
                Entry::Dir(name) => self.send(DIR, name.as_bytes())?,
                Entry::File { name, from, bytes } => {
                    let mut file = match from {
                        From::Open(f) => f,
                        From::Path(p) => File::open(p).map_err(|_| Stop::Failed)?,
                    };
                    self.send(FILE, name.as_bytes())?;
                    self.data(&mut file, bytes)?;
                }
            }
        }
        self.send(DONE, &[])
    }

    /// Exactly `bytes` of it: a file that changed meanwhile is no copy.
    fn data(&mut self, from: &mut dyn Read, bytes: u64) -> Result<(), Stop> {
        let mut piece = [0u8; PIECE];
        let mut left = bytes;
        while left > 0 {
            let n = left.min(PIECE as u64) as usize;
            from.read_exact(&mut piece[..n]).map_err(|_| Stop::Failed)?;
            self.send(DATA, &piece[..n])?;
            left -= n as u64;
            self.sent += n as u64;
            self.report.moved(self.sent);
        }
        Ok(())
    }

    fn send(&mut self, tag: u8, body: &[u8]) -> Result<(), Stop> {
        loop {
            {
                let t = self.sh.turn();
                if t.stop || t.outgoing != self.id {
                    return Err(Stop::Superseded);
                }
            }
            if self.pace.room() {
                return self.message(tag, body);
            }
            self.sh.session.wait(Duration::from_millis(5));
        }
    }

    fn message(&self, tag: u8, body: &[u8]) -> Result<(), Stop> {
        let mut head = [0u8; HEAD];
        head[..4].copy_from_slice(&self.id.to_le_bytes());
        head[4] = tag;
        self.sh.session.try_send(BULK, &[&head, body]).map_err(|_| Stop::Failed)
    }
}

/// How much of a transfer may be in flight.
struct Pace<'a> {
    session: &'a Session,
    window: u32,
    /// The round trip without us, µs.
    base_rtt: u64,
    adjusted: Instant,
}

const MIN_WINDOW: u32 = MESSAGE_CHUNKS;
const MAX_WINDOW: u32 = 1000;
const ADJUST_EVERY: Duration = Duration::from_millis(10);
/// The delay a transfer may add before it gives way, µs.
const ROOM_US: u64 = 5_000;

impl<'a> Pace<'a> {
    fn new(session: &'a Session) -> Self {
        Self {
            session,
            window: 4 * MIN_WINDOW,
            base_rtt: session.with(|l| l.stats().rtt_us),
            adjusted: Instant::now(),
        }
    }

    fn room(&mut self) -> bool {
        let (out, late, rtt) =
            self.session.with(|l| (l.outstanding(BULK), l.late(VIDEO) + l.late(BULK), l.stats().rtt_us));
        self.base_rtt = self.base_rtt.min(rtt);
        if self.adjusted.elapsed() >= ADJUST_EVERY.max(Duration::from_micros(rtt)) {
            self.adjusted = Instant::now();
            if late > 2 || rtt > self.base_rtt + self.base_rtt / 4 + ROOM_US {
                self.window = (self.window * 7 / 10).max(MIN_WINDOW);
            } else if out + 2 * MESSAGE_CHUNKS > self.window {
                self.window = (self.window + self.window / 8 + 2).min(MAX_WINDOW);
            }
        }
        out + MESSAGE_CHUNKS <= self.window
    }
}

// ---- receiving

fn receive_loop(sh: &Shared) {
    let mut msg = Vec::new();
    let mut now: Option<Incoming> = None;
    loop {
        let got = sh.session.read(BULK, &mut msg, Duration::from_millis(100), |_| {});
        let offer = {
            let t = sh.turn();
            if t.stop {
                return;
            }
            t.incoming
        };
        if now.as_ref().is_some_and(|n| offer.map(|o| o.id) != Some(n.offer.id)) {
            now = None;
        }
        if !got || msg.len() < HEAD {
            continue;
        }
        let id = u32::from_le_bytes([msg[0], msg[1], msg[2], msg[3]]);
        let Some(offer) = offer.filter(|o| o.id == id) else { continue };
        let into = now.get_or_insert_with(|| Incoming::new(sh, offer));
        match into.message(msg[4], &msg[HEAD..]) {
            Ok(None) => {}
            Ok(Some(what)) => {
                let mut done = now.take().unwrap();
                done.kept = true;
                // Unless something newer was copied meanwhile.
                if sh.turn().incoming.take().is_some_and(|o| o.id == id) {
                    sh.events.received(what);
                    done.report.end(State::Done);
                    clean(&sh.dir, 2);
                }
            }
            Err(_) => {
                now.take().unwrap().report.end(State::Failed);
                // Unless it's already something newer.
                sh.turn().incoming.take_if(|o| o.id == id);
            }
        }
    }
}

struct Incoming<'a> {
    offer: Offer,
    /// Made with the first file; removed again unless `kept`.
    dir: Option<PathBuf>,
    parent: &'a Path,
    kept: bool,
    image: Vec<u8>,
    file: Option<File>,
    top: Vec<PathBuf>,
    got: u64,
    report: Reporter<'a>,
}

impl<'a> Incoming<'a> {
    fn new(sh: &'a Shared, offer: Offer) -> Self {
        Self {
            offer,
            dir: None,
            parent: &sh.dir,
            kept: false,
            image: Vec::new(),
            file: None,
            top: Vec::new(),
            got: 0,
            report: Reporter::new(sh, false, offer.image, offer.bytes),
        }
    }

    fn message(&mut self, tag: u8, body: &[u8]) -> std::io::Result<Option<Received>> {
        match tag {
            IMAGE => {}
            DIR => {
                self.file = None;
                let p = self.place(body)?;
                fs::create_dir_all(p)?;
            }
            FILE => {
                let p = self.place(body)?;
                self.file = Some(File::create_new(p)?);
            }
            DATA => {
                self.got += body.len() as u64;
                if self.got > self.offer.bytes {
                    return Err(std::io::Error::other("more than was offered"));
                }
                match &mut self.file {
                    Some(f) => f.write_all(body)?,
                    None => self.image.extend_from_slice(body),
                }
                self.report.moved(self.got);
            }
            DONE => {
                self.file = None;
                return Ok(Some(if self.offer.image {
                    Received::Image(core::mem::take(&mut self.image))
                } else {
                    Received::Files(core::mem::take(&mut self.top))
                }));
            }
            _ => return Err(std::io::Error::other("the other side stopped")),
        }
        Ok(None)
    }

    /// Where the entry called `name` goes: always inside this transfer's
    /// own folder.
    fn place(&mut self, name: &[u8]) -> std::io::Result<PathBuf> {
        let name = String::from_utf8_lossy(name);
        if self.dir.is_none() {
            self.dir = Some(new_dir(self.parent)?);
        }
        let mut p = self.dir.clone().unwrap();
        for part in name.split('/') {
            p.push(safe(part));
        }
        if !name.contains('/') {
            self.top.push(p.clone());
        }
        Ok(p)
    }
}

impl Drop for Incoming<'_> {
    fn drop(&mut self) {
        self.file = None;
        if let (false, Some(d)) = (self.kept, &self.dir) {
            let _ = fs::remove_dir_all(d);
        }
    }
}

/// `part` as a file name every system takes.
fn safe(part: &str) -> String {
    let mut s: String = part
        .chars()
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    while s.ends_with(['.', ' ']) {
        s.pop();
    }
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(&stem[..], "CON" | "PRN" | "AUX" | "NUL")
        || stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.ends_with(|c: char| c.is_ascii_digit());
    if s.is_empty() || device {
        s.insert(0, '_');
    }
    s
}

/// The transfers kept in `dir`, oldest first.
fn numbered(dir: &Path) -> Vec<u64> {
    let mut n: Vec<u64> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect();
    n.sort_unstable();
    n
}

fn new_dir(parent: &Path) -> std::io::Result<PathBuf> {
    fs::create_dir_all(parent)?;
    let d = parent.join((numbered(parent).last().unwrap_or(&0) + 1).to_string());
    fs::create_dir(&d)?;
    Ok(d)
}

/// Removes all but the newest `keep`: the clipboard has the last one, and
/// the one before may still be being pasted.
fn clean(dir: &Path, keep: usize) {
    let all = numbered(dir);
    for n in &all[..all.len().saturating_sub(keep)] {
        let _ = fs::remove_dir_all(dir.join(n.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::safe;

    #[test]
    fn names_stay_inside() {
        assert_eq!(safe(".."), "_");
        assert_eq!(safe(""), "_");
        assert_eq!(safe("a/b\\c:d"), "a_b_c_d");
        assert_eq!(safe("nul.txt"), "_nul.txt");
        assert_eq!(safe("COM1"), "_COM1");
        assert_eq!(safe("notes. "), "notes");
        assert_eq!(safe(".gitignore"), ".gitignore");
        assert_eq!(safe("Résumé (1).pdf"), "Résumé (1).pdf");
    }
}
