//! `\\.\pipe\neutrino`: the engine (SYSTEM) tells the tray (the user) what
//! it's doing. A client gets the current status line as soon as it connects,
//! then every change, for as long as it stays connected:
//!
//!   ready <port>
//!   setup <port>     (waiting for a password to be chosen)
//!   connecting <peer>
//!   streaming <peer> <w>x<h>@<hz> <hidden|mirrored>
//!
//! and after a tab, how the internet reaches this PC: `<address> <port>
//! <upnp>` (see `internet::Upnp`; the address is `-` while unknown).
//!
//! `\\.\pipe\neutrino-control` takes one request, ended by a zero byte, and
//! answers one line, for the few things only SYSTEM may do and what only the
//! user can see:
//!
//!   startup on|off   → ok | error <why>
//!   port <number>    → ok | error <why>   (after this one and those below,
//!   upnp on|off                             the engine restarts)
//!   protect on|off                         (whether to ask for the password)
//!   password <new>
//!   files <paths>    → ok (they were copied; one path a line)

use crate::internet::Upnp;
use crate::{Error, Result};
use std::net::Ipv4Addr;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FlushFileBuffers, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, PIPE_ACCESS_DUPLEX,
    PIPE_ACCESS_OUTBOUND,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

const PIPE: PCWSTR = w!(r"\\.\pipe\neutrino");
const CONTROL: PCWSTR = w!(r"\\.\pipe\neutrino-control");
const REQUEST_MAX: usize = 4 << 20;
/// SYSTEM: full access. Interactive users (the tray) and administrators:
/// read/write.
const PIPE_SDDL: PCWSTR = w!("D:(A;;GA;;;SY)(A;;GRGW;;;IU)(A;;GRGW;;;BA)");
/// Clients get the line again this often even without a change, so a
/// vanished client's thread notices and ends.
const RESEND: Duration = Duration::from_secs(30);

/// The engine's current status line, with change notification.
pub struct Status {
    line: Mutex<(u64, String, String)>,
    changed: Condvar,
}

impl Status {
    pub fn new(line: String) -> Self {
        Self {
            line: Mutex::new((0, line, String::new())),
            changed: Condvar::new(),
        }
    }

    pub fn set(&self, line: String) {
        let mut l = self.line.lock().unwrap();
        if l.1 != line {
            l.0 += 1;
            l.1 = line;
            self.changed.notify_all();
        }
    }

    pub fn set_internet(&self, address: Option<Ipv4Addr>, port: u16, upnp: Upnp) {
        let address = address.map_or("-".into(), |a| a.to_string());
        let line = format!("{address} {port} {}", upnp.name());
        let mut l = self.line.lock().unwrap();
        if l.2 != line {
            l.0 += 1;
            l.2 = line;
            self.changed.notify_all();
        }
    }

    /// Waits for a version newer than `seen` (or `RESEND`), returns the current.
    fn next(&self, seen: Option<u64>) -> (u64, String) {
        let l = self.line.lock().unwrap();
        let l = match seen {
            Some(v) => {
                self.changed
                    .wait_timeout_while(l, RESEND, |l| l.0 == v)
                    .unwrap()
                    .0
            }
            None => l,
        };
        (l.0, format!("{}\t{}", l.1, l.2))
    }
}

/// Security attributes from their text form; the descriptor lives for the
/// process.
pub fn security(sddl: PCWSTR) -> Result<SECURITY_ATTRIBUTES> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, SDDL_REVISION_1, &mut sd, None)
    }
    .map_err(|e| Error(format!("security descriptor: {e}")))?;
    Ok(SECURITY_ATTRIBUTES {
        nLength: core::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    })
}

/// Creates one instance of `name` and waits for a client.
fn accept(name: PCWSTR, access: FILE_FLAGS_AND_ATTRIBUTES, sa: &SECURITY_ATTRIBUTES) -> Result<HANDLE> {
    loop {
        let pipe = unsafe {
            CreateNamedPipeW(
                name,
                access,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                512,
                512,
                0,
                Some(sa),
            )
        };
        if pipe.is_invalid() {
            return Err(Error(format!("CreateNamedPipe: error {}", unsafe {
                GetLastError().0
            })));
        }
        // ERROR_PIPE_CONNECTED: the client connected before we waited.
        match unsafe { ConnectNamedPipe(pipe, None) } {
            Ok(()) => return Ok(pipe),
            Err(e) if e.code().0 as u32 == 0x8007_0217 => return Ok(pipe),
            Err(_) => close(pipe),
        }
    }
}

/// Serves status forever on the calling thread, one thread per client.
pub fn serve(status: Arc<Status>) -> Result<()> {
    let sa = security(PIPE_SDDL)?;
    loop {
        let pipe = accept(PIPE, PIPE_ACCESS_OUTBOUND, &sa)?;
        let (st, raw) = (Arc::clone(&status), pipe.0 as isize);
        std::thread::Builder::new()
            .name("ipc-client".into())
            .spawn(move || feed(HANDLE(raw as _), &st))
            .map_err(|e| Error(format!("spawning an ipc client thread: {e}")))?;
    }
}

/// Serves control requests forever on the calling thread: one request, one
/// reply line, per connection, and then what the reply promised.
pub fn serve_control(handle: impl Fn(&str) -> (String, Option<fn()>)) -> Result<()> {
    let sa = security(PIPE_SDDL)?;
    loop {
        let pipe = accept(CONTROL, PIPE_ACCESS_DUPLEX, &sa)?;
        let mut then = None;
        if let Some(req) = read_request(pipe) {
            let (mut reply, after) = handle(&req);
            reply.push('\n');
            then = after;
            let mut written = 0u32;
            unsafe {
                let _ = WriteFile(pipe, Some(reply.as_bytes()), Some(&mut written), None);
                let _ = FlushFileBuffers(pipe);
            }
        }
        close(pipe);
        if let Some(f) = then {
            f();
        }
    }
}

fn read_request(pipe: HANDLE) -> Option<String> {
    let mut req = Vec::new();
    let mut buf = [0u8; 4096];
    while req.last() != Some(&0) {
        let mut n = 0u32;
        unsafe { ReadFile(pipe, Some(&mut buf), Some(&mut n), None) }.ok()?;
        req.extend_from_slice(&buf[..n as usize]);
        if n == 0 || req.len() > REQUEST_MAX {
            return None;
        }
    }
    req.pop();
    Some(String::from_utf8_lossy(&req).into_owned())
}

/// Client side of the control pipe: one request, one reply line.
pub fn request(req: &str) -> Result<String> {
    use std::io::{BufRead, Write};
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(r"\\.\pipe\neutrino-control")
        .map_err(|e| Error(format!("Neutrino isn't running ({e})")))?;
    f.write_all(&[req.as_bytes(), &[0]].concat())
        .map_err(|e| Error(format!("control pipe: {e}")))?;
    let mut s = String::new();
    // No further: after its reply the engine may be gone.
    std::io::BufReader::new(f)
        .read_line(&mut s)
        .map_err(|e| Error(format!("control pipe: {e}")))?;
    Ok(s.trim().to_string())
}

fn feed(pipe: HANDLE, status: &Status) {
    let mut seen = None;
    loop {
        let (v, line) = status.next(seen);
        seen = Some(v);
        let bytes = format!("{line}\n");
        let mut n = 0u32;
        if unsafe { WriteFile(pipe, Some(bytes.as_bytes()), Some(&mut n), None) }.is_err() {
            break;
        }
    }
    close(pipe);
}

fn close(pipe: HANDLE) {
    unsafe {
        let _ = DisconnectNamedPipe(pipe);
        let _ = CloseHandle(pipe);
    }
}

/// Client side (the tray): calls `on_line` with every status line, and with
/// `None` whenever the engine isn't reachable. Never returns.
pub fn watch(mut on_line: impl FnMut(Option<&str>)) -> ! {
    use std::io::BufRead;
    loop {
        match std::fs::File::open(r"\\.\pipe\neutrino") {
            Ok(f) => {
                for line in std::io::BufReader::new(f).lines() {
                    match line {
                        Ok(l) => on_line(Some(&l)),
                        Err(_) => break,
                    }
                }
                on_line(None);
            }
            Err(_) => {
                on_line(None);
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }
}
