//! The Windows clipboard, for clipboard passthrough: text, images and files.
//!
//! One thread owns a hidden window that hears every clipboard change, and
//! does every write, so the engine's threads never wait on another app
//! holding the clipboard open. A change is read 50ms after the last notice:
//! apps often write in steps (OLE sets, then flushes), and opening the
//! clipboard in between makes their next step fail. Text travels with `\n` line endings and is
//! stored here with `\r\n`; images travel as PNG. Clipboard content an app marks as private
//! (password managers) is never sent.
//!
//! Windows hides copied files from other users' programs, SYSTEM's included,
//! so it's the tray that hears of those, and tells the engine (`ipc`).

use crate::{png, Error, Result};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;
const DROPEFFECT_COPY: u32 = 1;
const WM_SET: u32 = WM_APP + 1;
const SETTLE_TIMER: usize = 1;
const SETTLE_MS: u32 = 50;

pub enum Clip {
    Text(String),
    /// PNG.
    Image(Vec<u8>),
    Files(Vec<PathBuf>),
}

/// What a listener is there for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Listen {
    TextAndImages,
    Files,
}

/// Posts writes to the clipboard thread.
pub struct Clipboard {
    hwnd: isize,
}

impl Clipboard {
    /// Starts the clipboard thread. `on_change` gets the new content whenever
    /// something on this PC changes the clipboard (not our own writes).
    pub fn start(listen: Listen, on_change: impl Fn(Clip) + Send + 'static) -> Result<Self> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("clipboard".into())
            .spawn(move || run(listen, on_change, &tx))
            .map_err(|e| Error(format!("spawning the clipboard thread: {e}")))?;
        let hwnd = rx
            .recv()
            .map_err(|_| Error("the clipboard thread died".into()))??;
        Ok(Self { hwnd })
    }

    /// Replaces the clipboard with `clip` (from the client).
    pub fn set(&self, clip: Clip) {
        let p = Box::into_raw(Box::new(clip));
        let posted = unsafe {
            PostMessageW(
                Some(HWND(self.hwnd as _)),
                WM_SET,
                WPARAM(0),
                LPARAM(p as isize),
            )
        };
        if posted.is_err() {
            drop(unsafe { Box::from_raw(p) });
        }
    }
}

struct State {
    listen: Listen,
    on_change: Box<dyn Fn(Clip)>,
    /// Sequence number of our own last write, whose change notice is ignored.
    own_seq: u32,
    formats: Formats,
}

/// The registered formats, by what they're for.
#[derive(Clone, Copy)]
struct Formats {
    private: u32,
    png: u32,
    drop_effect: u32,
}

thread_local! {
    static STATE: core::cell::RefCell<Option<State>> = const { core::cell::RefCell::new(None) };
}

fn run(listen: Listen, on_change: impl Fn(Clip) + 'static, ready: &std::sync::mpsc::Sender<Result<isize>>) {
    let hwnd = unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: core::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            lpszClassName: w!("NeutrinoClipboard"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("NeutrinoClipboard"),
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(inst.into()),
            None,
        )
    };
    let hwnd = match hwnd {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(Error(format!("clipboard window: {e}"))));
            return;
        }
    };
    if let Err(e) = unsafe { AddClipboardFormatListener(hwnd) } {
        let _ = ready.send(Err(Error(format!("AddClipboardFormatListener: {e}"))));
        return;
    }
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            listen,
            on_change: Box::new(on_change),
            own_seq: 0,
            formats: unsafe {
                Formats {
                    private: RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
                    png: RegisterClipboardFormatW(w!("PNG")),
                    drop_effect: RegisterClipboardFormatW(w!("Preferred DropEffect")),
                }
            },
        })
    });
    let _ = ready.send(Ok(hwnd.0 as isize));
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe { DispatchMessageW(&msg) };
    }
}

/// Opens the clipboard, retrying while another app has it open (they hold
/// it for microseconds to milliseconds).
fn open(hwnd: HWND) -> bool {
    for _ in 0..50 {
        if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    false
}

/// The bytes `format` has on the open clipboard.
fn data(format: u32) -> Option<Vec<u8>> {
    unsafe {
        let g = HGLOBAL(GetClipboardData(format).ok()?.0);
        let p = GlobalLock(g) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = core::slice::from_raw_parts(p, GlobalSize(g)).to_vec();
        let _ = GlobalUnlock(g);
        Some(v)
    }
}

fn read(hwnd: HWND, listen: Listen, formats: Formats) -> Option<Clip> {
    enum Raw {
        Clip(Clip),
        Dib(Vec<u8>),
    }
    if !open(hwnd) {
        return None;
    }
    let has = |f| unsafe { IsClipboardFormatAvailable(f) }.is_ok();
    let raw = if has(formats.private) || has(CF_HDROP) != (listen == Listen::Files) {
        None
    } else if listen == Listen::Files {
        files().map(|f| Raw::Clip(Clip::Files(f)))
    } else if has(CF_UNICODETEXT) {
        data(CF_UNICODETEXT).map(|d| {
            let wide: Vec<u16> = d.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
            Raw::Clip(Clip::Text(String::from_utf16_lossy(&wide).replace("\r\n", "\n")))
        })
    } else if has(formats.png) {
        data(formats.png).map(|p| Raw::Clip(Clip::Image(p)))
    } else if has(CF_DIB) {
        data(CF_DIB).map(Raw::Dib)
    } else {
        None
    };
    unsafe {
        let _ = CloseClipboard();
    }
    match raw? {
        Raw::Clip(c) => Some(c),
        Raw::Dib(d) => png::from_dib(&d).ok().map(Clip::Image),
    }
}

/// The files on the open clipboard.
fn files() -> Option<Vec<PathBuf>> {
    unsafe {
        let drop = HDROP(GetClipboardData(CF_HDROP).ok()?.0);
        let n = DragQueryFileW(drop, u32::MAX, None);
        let paths = (0..n).map(|i| {
            let mut path = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
            let len = DragQueryFileW(drop, i, Some(&mut path)) as usize;
            PathBuf::from(std::ffi::OsString::from_wide(&path[..len]))
        });
        Some(paths.collect())
    }
}

/// `clip` as the formats Windows apps take, the richest first.
fn formats_of(clip: &Clip, formats: Formats) -> Option<Vec<(u32, Vec<u8>)>> {
    let bytes = |wide: &mut dyn Iterator<Item = u16>| wide.flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
    Some(match clip {
        Clip::Text(t) => {
            let t = t.replace("\r\n", "\n").replace('\n', "\r\n");
            vec![(CF_UNICODETEXT, bytes(&mut t.encode_utf16().chain(Some(0))))]
        }
        // Windows makes the other bitmap formats from this one.
        Clip::Image(p) => vec![(formats.png, p.clone()), (CF_DIBV5, png::to_dib(p).ok()?)],
        Clip::Files(paths) => {
            let head = DROPFILES {
                pFiles: core::mem::size_of::<DROPFILES>() as u32,
                fWide: true.into(),
                ..Default::default()
            };
            let head = unsafe {
                core::slice::from_raw_parts(&head as *const DROPFILES as *const u8, core::mem::size_of::<DROPFILES>())
            };
            let mut list = head.to_vec();
            for p in paths {
                list.extend(bytes(&mut p.as_os_str().encode_wide().chain(Some(0))));
            }
            list.extend([0, 0]);
            vec![(CF_HDROP, list), (formats.drop_effect, DROPEFFECT_COPY.to_le_bytes().to_vec())]
        }
    })
}

fn write(hwnd: HWND, clip: &Clip, formats: Formats) -> bool {
    let Some(content) = formats_of(clip, formats) else { return false };
    if !open(hwnd) {
        return false;
    }
    unsafe {
        let _ = EmptyClipboard();
    }
    let ok = content.iter().all(|(format, d)| put(*format, d));
    unsafe {
        let _ = CloseClipboard();
    }
    ok
}

/// Adds `d` to the open clipboard as `format`.
fn put(format: u32, d: &[u8]) -> bool {
    unsafe {
        let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, d.len()) else { return false };
        let p = GlobalLock(g) as *mut u8;
        core::ptr::copy_nonoverlapping(d.as_ptr(), p, d.len());
        let _ = GlobalUnlock(g);
        // On success the clipboard owns the memory.
        let set = SetClipboardData(format, Some(HANDLE(g.0))).is_ok();
        if !set {
            let _ = GlobalFree(Some(g));
        }
        set
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            // Restarts the settle timer on every notice.
            unsafe { SetTimer(Some(hwnd), SETTLE_TIMER, SETTLE_MS, None) };
            LRESULT(0)
        }
        WM_TIMER if wp.0 == SETTLE_TIMER => {
            let _ = unsafe { KillTimer(Some(hwnd), SETTLE_TIMER) };
            STATE.with(|s| {
                let s = s.borrow();
                let Some(st) = s.as_ref() else { return };
                if unsafe { GetClipboardSequenceNumber() } == st.own_seq {
                    return;
                }
                if let Some(t) = read(hwnd, st.listen, st.formats) {
                    (st.on_change)(t);
                }
            });
            LRESULT(0)
        }
        WM_SET => {
            let clip = unsafe { Box::from_raw(lp.0 as *mut Clip) };
            STATE.with(|s| {
                if let Some(st) = s.borrow_mut().as_mut() {
                    if write(hwnd, &clip, st.formats) {
                        st.own_seq = unsafe { GetClipboardSequenceNumber() };
                    }
                }
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
