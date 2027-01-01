//! The notification-area icon (`neutrino` with no arguments), run as the
//! signed-in user. It follows the engine's status feed on
//! `\\.\pipe\neutrino` and shows every change the moment it happens: icon
//! and tooltip, and a menu with the status, this PC's addresses (a click
//! copies one), how the internet gets in, the password, Start at startup, the
//! log, Uninstall and Exit (which stops Neutrino until it's opened again, or
//! until the PC restarts with Start at startup on). It also tells the engine
//! of copied files, which only the user's own programs can see.

use crate::clipboard::{Clip, Clipboard, Listen};
use crate::internet::{self, Upnp};
use crate::{config, ipc, service, setup, update};
use neutrino_proto::DEFAULT_PORT;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::EM_LIMITTEXT;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
const WM_STATUS: u32 = WM_APP + 2;
const ID_STARTUP: usize = 1;
const ID_LOG: usize = 2;
const ID_EXIT: usize = 3;
const ID_PORT: usize = 4;
const ID_UNINSTALL: usize = 5;
const ID_LOCAL: usize = 6;
const ID_PUBLIC: usize = 11;
const ID_UPDATE: usize = 12;
const ID_UPNP: usize = 7;
const ID_FIXED: usize = 8;
const ID_PROTECT: usize = 9;
const ID_PASSWORD: usize = 10;
/// In the exe's resources.
const PORT_DIALOG: usize = 200;
const PORT_FIELD: i32 = 201;
const PASSWORD_DIALOG: usize = 300;
const PASSWORD_FIELD: i32 = 301;

/// The engine's latest status line; `None` while it isn't reachable.
static STATUS: Mutex<Option<String>> = Mutex::new(None);
/// An update is being downloaded.
static UPDATING: AtomicBool = AtomicBool::new(false);
static CLIPBOARD: OnceLock<Clipboard> = OnceLock::new();

#[derive(Clone, Copy)]
enum State {
    Down,
    Ready,
    Busy,
}

/// (state, one-line description) for a status line.
fn describe(line: Option<&str>) -> (State, String) {
    let Some(line) = line else {
        return (State::Down, "Not running (the Neutrino service is stopped)".into());
    };
    let (line, internet) = line.split_once('\t').unwrap_or((line, ""));
    let f: Vec<&str> = line.split_whitespace().collect();
    match f.as_slice() {
        ["ready", port] => {
            let trouble = trouble(internet).map_or(String::new(), |t| format!(" · {t}"));
            (State::Ready, format!("Ready on UDP {port}{trouble}"))
        }
        ["setup", _] => (State::Down, "No password yet".into()),
        ["connecting", peer] => (State::Busy, format!("Connecting to {peer}")),
        ["streaming", peer, mode, screen] => (
            State::Busy,
            format!(
                "Streaming to {peer} · {} · screen {}",
                mode.replace('@', " @ ") + "Hz",
                if *screen == "hidden" { "off" } else { "mirrored" }
            ),
        ),
        _ => (State::Down, format!("Unexpected status: {line}")),
    }
}

/// This PC as a client on the internet has to enter it, from a status line.
/// The port is left out where clients assume it.
fn public_address(line: Option<&str>) -> Option<String> {
    let (_, internet) = line?.split_once('\t')?;
    let mut f = internet.split(' ');
    match (f.next()?, f.next()?) {
        ("-", _) => None,
        (ip, port) => Some(with_port(ip, port.parse().ok()?)),
    }
}

fn with_port(ip: &str, port: u16) -> String {
    if port == DEFAULT_PORT {
        ip.into()
    } else {
        format!("{ip}:{port}")
    }
}

/// What keeps the internet out, from a status line's second half.
fn trouble(internet: &str) -> Option<&'static str> {
    match Upnp::from_name(internet.split(' ').nth(2)?)? {
        Upnp::Off => Some("UPnP is off on the router"),
        Upnp::Refused => Some("The router refused UPnP"),
        Upnp::Nested => Some("Behind a second router"),
        Upnp::Open | Upnp::Unused => None,
    }
}

fn needs_password() -> bool {
    STATUS.lock().unwrap().as_deref().is_some_and(|s| s.starts_with("setup"))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Runs the tray (`neutrino` with no arguments), starting Neutrino first if
/// it isn't running: opening Neutrino is how it comes back after Exit.
pub fn run() {
    unsafe {
        // One tray per user session.
        let _m = CreateMutexW(None, true, w!("Local\\NeutrinoTray"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if let Err(e) = service::start() {
            message(&e.to_string());
        }
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("NeutrinoTray");
        let wc = WNDCLASSEXW {
            cbSize: core::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // A top-level (hidden) window, not message-only: only those get
        // the TaskbarCreated broadcast when Explorer restarts.
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("Neutrino"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(inst.into()),
            None,
        ) else {
            return;
        };
        show(hwnd, NIM_ADD);
        let raw = hwnd.0 as isize;
        std::thread::spawn(move || {
            ipc::watch(|line| {
                let mut s = STATUS.lock().unwrap();
                if s.as_deref() != line {
                    *s = line.map(str::to_owned);
                    let _ = PostMessageW(
                        Some(HWND(raw as _)),
                        WM_STATUS,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            })
        });
        update::watch();
        let clipboard = Clipboard::start(Listen::Files, |clip| {
            if let Clip::Files(paths) = clip {
                let paths: Vec<_> = paths.iter().map(|p| p.to_string_lossy()).collect();
                let _ = ipc::request(&format!("files {}", paths.join("\n")));
            }
        });
        if let Ok(c) = clipboard {
            let _ = CLIPBOARD.set(c);
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        show(hwnd, NIM_DELETE);
    }
}

/// Closes the tray that's open in this session, if any, and waits for it.
pub fn close() {
    let find = || unsafe { FindWindowW(w!("NeutrinoTray"), PCWSTR::null()) };
    for _ in 0..30 {
        let Ok(hwnd) = find() else { return };
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

fn message(text: &str) {
    let t = wide(text);
    unsafe {
        MessageBoxW(None, PCWSTR(t.as_ptr()), w!("Neutrino"), MB_OK | MB_ICONWARNING);
    }
}

/// Has the engine do what only SYSTEM may; says why if it can't.
fn ask(request: &str) -> bool {
    match ipc::request(request) {
        Ok(r) if r == "ok" => return true,
        Ok(r) => message(r.trim_start_matches("error ")),
        Err(e) => message(&e.to_string()),
    }
    false
}

/// Change port: open until a port is accepted or it's cancelled.
unsafe extern "system" fn port_dialog(dialog: HWND, msg: u32, wp: WPARAM, _: LPARAM) -> isize {
    const OK: i32 = IDOK.0;
    const CANCEL: i32 = IDCANCEL.0;
    unsafe {
        match msg {
            WM_INITDIALOG => {
                SendDlgItemMessageW(dialog, PORT_FIELD, EM_LIMITTEXT, WPARAM(5), LPARAM(0));
                if let Ok(c) = config::load_or_create() {
                    let _ = SetDlgItemInt(dialog, PORT_FIELD, c.port.into(), false);
                }
                let _ = SetForegroundWindow(dialog);
                return 1;
            }
            WM_COMMAND => match (wp.0 & 0xFFFF) as i32 {
                OK => {
                    let port = GetDlgItemInt(dialog, PORT_FIELD, None, false);
                    if ask(&format!("port {port}")) {
                        let _ = EndDialog(dialog, 0);
                    }
                    return 1;
                }
                CANCEL => {
                    let _ = EndDialog(dialog, 0);
                    return 1;
                }
                _ => {}
            },
            _ => {}
        }
    }
    0
}

/// Choose a password: open until one is accepted or it's cancelled.
unsafe extern "system" fn password_dialog(dialog: HWND, msg: u32, wp: WPARAM, _: LPARAM) -> isize {
    const OK: i32 = IDOK.0;
    const CANCEL: i32 = IDCANCEL.0;
    unsafe {
        match msg {
            WM_INITDIALOG => {
                SendDlgItemMessageW(dialog, PASSWORD_FIELD, EM_LIMITTEXT, WPARAM(128), LPARAM(0));
                let _ = SetWindowPos(dialog, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
                let _ = SetForegroundWindow(dialog);
                return 1;
            }
            WM_COMMAND => match (wp.0 & 0xFFFF) as i32 {
                OK => {
                    let mut text = [0u16; 130];
                    let n = GetDlgItemTextW(dialog, PASSWORD_FIELD, &mut text) as usize;
                    if ask(&format!("password {}", String::from_utf16_lossy(&text[..n]))) {
                        let _ = EndDialog(dialog, 0);
                    }
                    return 1;
                }
                CANCEL => {
                    let _ = EndDialog(dialog, 0);
                    return 1;
                }
                _ => {}
            },
            _ => {}
        }
    }
    0
}

fn open_dialog(hwnd: HWND, id: usize, run: DLGPROC) {
    unsafe {
        DialogBoxParamW(
            GetModuleHandleW(None).ok().map(|m| m.into()),
            PCWSTR(id as *const u16),
            Some(hwnd),
            run,
            LPARAM(0),
        );
    }
}

/// Adds or updates the icon from the current status.
fn show(hwnd: HWND, op: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE) {
    let (state, text) = describe(STATUS.lock().unwrap().as_deref());
    let tip: Vec<u16> = format!("Neutrino: {text}")
        .encode_utf16()
        .take(127)
        .collect();
    let mut nid = NOTIFYICONDATAW {
        cbSize: core::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: icon(state),
        ..Default::default()
    };
    nid.szTip[..tip.len()].copy_from_slice(&tip);
    unsafe {
        let _ = Shell_NotifyIconW(op, &nid);
    }
}

/// The Neutrino mark from the exe's resources: grey when the engine is
/// down, in colour when ready, with a green dot while a client is
/// connected.
fn icon(state: State) -> HICON {
    let id = match state {
        State::Ready => 101,
        State::Busy => 102,
        State::Down => 103,
    };
    unsafe {
        let n = GetSystemMetrics(SM_CXSMICON);
        LoadImageW(
            GetModuleHandleW(None).ok().map(|m| m.into()),
            PCWSTR(id as usize as *const u16),
            IMAGE_ICON,
            n,
            n,
            LR_SHARED,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default()
    }
}

fn show_menu(hwnd: HWND) {
    let status = STATUS.lock().unwrap().clone();
    let (_, text) = describe(status.as_deref());
    let config = config::load_or_create().unwrap_or_default();
    // Without a password the internet is kept out.
    let public = public_address(status.as_deref()).filter(|_| config.password);
    let local = internet::local_address().map(|ip| with_port(&ip.to_string(), config.port));
    let way_in = if config.password { MF_STRING } else { MF_STRING | MF_GRAYED };
    let newer = update::newer();
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        if let Some(v) = &newer {
            let (how, t) = if UPDATING.load(Ordering::Relaxed) {
                (MF_STRING | MF_GRAYED, "Downloading the update…".into())
            } else {
                (MF_STRING, format!("Update to {v}"))
            };
            let t = wide(&t);
            let _ = AppendMenuW(menu, how, ID_UPDATE, PCWSTR(t.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        }
        let t = wide(&text);
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(t.as_ptr()));
        for (id, name, address) in [(ID_LOCAL, "Local IP", &local), (ID_PUBLIC, "Public IP", &public)] {
            if let Some(a) = address {
                let t = wide(&format!("{name}\t{a}"));
                let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(t.as_ptr()));
            }
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, way_in, ID_UPNP, w!("UPnP"));
        let _ = AppendMenuW(menu, way_in, ID_FIXED, w!("Fixed port"));
        let chosen = if config.upnp { ID_UPNP } else { ID_FIXED };
        let _ = CheckMenuRadioItem(menu, ID_UPNP as u32, ID_FIXED as u32, chosen as u32, MF_BYCOMMAND.0);
        let _ = AppendMenuW(menu, MF_STRING, ID_PORT, w!("Change port…"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let protect = if config.password { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | protect, ID_PROTECT, w!("Require password"));
        let _ = AppendMenuW(menu, way_in, ID_PASSWORD, w!("Password…"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let startup = match service::starts_at_boot() {
            Ok(true) => MF_STRING | MF_CHECKED,
            Ok(false) => MF_STRING | MF_UNCHECKED,
            Err(_) => MF_STRING | MF_GRAYED,
        };
        let _ = AppendMenuW(menu, startup, ID_STARTUP, w!("Start at startup"));
        let _ = AppendMenuW(menu, MF_STRING, ID_LOG, w!("Open log"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_UNINSTALL, w!("Uninstall…"));
        let _ = AppendMenuW(menu, MF_STRING, ID_EXIT, w!("Exit"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required so the menu closes when clicking elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        match cmd.0 as usize {
            ID_STARTUP => {
                let on = !service::starts_at_boot().unwrap_or(false);
                ask(if on { "startup on" } else { "startup off" });
            }
            id @ (ID_LOCAL | ID_PUBLIC) => {
                let address = if id == ID_LOCAL { local } else { public };
                if let (Some(c), Some(a)) = (CLIPBOARD.get(), address) {
                    c.set(Clip::Text(a));
                }
            }
            ID_UPDATE => {
                if let Some(v) = newer {
                    UPDATING.store(true, Ordering::Relaxed);
                    std::thread::spawn(move || {
                        let r = update::install(&v);
                        UPDATING.store(false, Ordering::Relaxed);
                        if let Err(e) = r {
                            message(&e.to_string());
                        }
                    });
                }
            }
            ID_UPNP if !config.upnp => {
                ask("upnp on");
            }
            ID_FIXED if config.upnp => {
                ask("upnp off");
            }
            ID_PORT => open_dialog(hwnd, PORT_DIALOG, Some(port_dialog)),
            ID_PROTECT if config.password => {
                if setup::ask(
                    "Turn the password off?\n\nConnections won't be encrypted, and only your own network \
                     and VPN can reach this PC.",
                ) {
                    ask("protect off");
                }
            }
            ID_PROTECT => {
                ask("protect on");
            }
            ID_PASSWORD => open_dialog(hwnd, PASSWORD_DIALOG, Some(password_dialog)),
            ID_EXIT => {
                if let Err(e) = service::stop() {
                    message(&e.to_string());
                }
                PostQuitMessage(0);
            }
            ID_UNINSTALL => setup::offer_removal(),
            ID_LOG => {
                let log = wide(&config::dir().join("host.log").display().to_string());
                ShellExecuteW(None, w!("open"), PCWSTR(log.as_ptr()), None, None, SW_SHOWNORMAL);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    static TASKBAR_CREATED: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let taskbar_created =
        *TASKBAR_CREATED.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    match msg {
        WM_TRAY => {
            let ev = (lp.0 as u32) & 0xFFFF;
            if ev == WM_LBUTTONUP || ev == WM_RBUTTONUP {
                show_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_STATUS => {
            show(hwnd, NIM_MODIFY);
            // Once: after that it waits in the menu.
            static ASKED: AtomicBool = AtomicBool::new(false);
            if needs_password() && !ASKED.swap(true, Ordering::Relaxed) {
                open_dialog(hwnd, PASSWORD_DIALOG, Some(password_dialog));
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // Explorer restarted: the icon is gone, add it again.
        m if m == taskbar_created => {
            show(hwnd, NIM_ADD);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
