//! The Windows service that keeps Neutrino running, and the calls that
//! install, start, stop and configure it.
//!
//! Run by Windows (`neutrino service`), it launches the engine
//! (`neutrino engine`) as SYSTEM inside the active console session, on the
//! user's desktop, so the engine can capture the secure desktop and inject
//! into elevated windows, and the tray (`neutrino`) as the user signed in
//! there. It relaunches both if the engine exits or the console session
//! changes, and stops the engine cleanly (via a named event) when the
//! service stops. Engine and service output goes to
//! C:\ProgramData\Neutrino\host.log.

use crate::{config, engine::STOP_EVENT, Error, Result};
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_SERVICE_MARKED_FOR_DELETE, LocalFree, HANDLE, HLOCAL, WAIT_OBJECT_0};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SetTokenInformation, TokenPrimary, TokenSessionId,
    SECURITY_ATTRIBUTES, TOKEN_ACCESS_MASK, TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_SESSIONID,
    TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_ALWAYS,
};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows::Win32::System::Services::*;
use windows::Win32::System::Threading::{
    CreateEventW, CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken, ResetEvent,
    SetEvent, TerminateProcess, WaitForMultipleObjects, WaitForSingleObject, CREATE_NO_WINDOW,
    CREATE_UNICODE_ENVIRONMENT, INFINITE, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
    STARTUPINFOW,
};

const NAME: PCWSTR = w!("Neutrino");

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// `"…\neutrino.exe" <args>` for this same program.
fn command(args: &str) -> Result<Vec<u16>> {
    let exe = std::env::current_exe().map_err(|e| Error(e.to_string()))?;
    Ok(wide(&format!("\"{}\"{args}", exe.display())))
}

/// Who may do what with the service: SYSTEM and administrators everything;
/// signed-in users may query, start and stop it (the tray's Exit, opening
/// Neutrino again), never reconfigure it.
const SERVICE_SDDL: PCWSTR =
    w!("D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWRPWPLOCRRC;;;IU)");

/// Registers the service for `exe` (starts at boot, before sign-in), or
/// points the one that's there at it, and starts it. Needs an administrator.
pub fn install(exe: &std::path::Path) -> Result<()> {
    let path = wide(&format!("\"{}\" service", exe.display()));
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS)
            .map_err(|e| format!("OpenSCManager: {e}"))?;
        let svc = match OpenServiceW(scm, NAME, SERVICE_ALL_ACCESS) {
            Ok(svc) => {
                ChangeServiceConfigW(
                    svc,
                    ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
                    SERVICE_START_TYPE(SERVICE_NO_CHANGE),
                    SERVICE_ERROR(SERVICE_NO_CHANGE),
                    PCWSTR(path.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                )
                .map_err(|e| format!("ChangeServiceConfig: {e}"))?;
                svc
            }
            Err(_) => create(|| CreateServiceW(
                scm,
                NAME,
                w!("Neutrino"),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
            ))?,
        };
        let desc = wide("Streams this PC to Neutrino clients.");
        let mut d = SERVICE_DESCRIPTIONW {
            lpDescription: PWSTR(desc.as_ptr() as *mut u16),
        };
        let _ =
            ChangeServiceConfig2W(svc, SERVICE_CONFIG_DESCRIPTION, Some(&mut d as *mut _ as _));
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(SERVICE_SDDL, SDDL_REVISION_1, &mut sd, None)
            .map_err(|e| format!("service security descriptor: {e}"))?;
        let r = SetServiceObjectSecurity(svc, DACL_SECURITY_INFORMATION, sd);
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        r.map_err(|e| format!("SetServiceObjectSecurity: {e}"))?;
        StartServiceW(svc, None).map_err(|e| format!("StartService: {e}"))?;
        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
    }
    Ok(())
}

/// An uninstalled service stays until everything that has it open lets go,
/// like Windows' Services window.
fn create(make: impl Fn() -> windows::core::Result<SC_HANDLE>) -> Result<SC_HANDLE> {
    for _ in 0..50 {
        match make() {
            Err(e) if e.code() == ERROR_SERVICE_MARKED_FOR_DELETE.to_hresult() => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            r => return r.map_err(|e| Error(format!("CreateService: {e}"))),
        }
    }
    Err(Error("The old Neutrino is still being removed. Restart Windows, then try again.".into()))
}

/// Stops and removes the service, if it's there. Needs an administrator.
pub fn uninstall() -> Result<()> {
    halt()?;
    if !exists() {
        return Ok(());
    }
    with_service(SERVICE_ALL_ACCESS, |svc| {
        unsafe { DeleteService(svc) }.map_err(|e| Error(format!("DeleteService: {e}")))
    })
}

/// Stops the service, if it's there, and waits until it has.
pub fn halt() -> Result<()> {
    if !exists() {
        return Ok(());
    }
    with_service(SERVICE_STOP | SERVICE_QUERY_STATUS, |svc| unsafe {
        let mut st = SERVICE_STATUS::default();
        let _ = ControlService(svc, SERVICE_CONTROL_STOP, &mut st);
        for _ in 0..100 {
            if QueryServiceStatus(svc, &mut st).is_ok() && st.dwCurrentState == SERVICE_STOPPED {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Err(Error("Neutrino's service doesn't stop.".into()))
    })
}

fn exists() -> bool {
    with_service(SERVICE_QUERY_STATUS, |_| Ok(())).is_ok()
}

/// Starts the service if it isn't running (signed-in users may).
pub fn start() -> Result<()> {
    with_service(SERVICE_START | SERVICE_QUERY_STATUS, |svc| unsafe {
        let mut st = SERVICE_STATUS::default();
        if QueryServiceStatus(svc, &mut st).is_ok() && st.dwCurrentState != SERVICE_STOPPED {
            return Ok(());
        }
        StartServiceW(svc, None).map_err(|e| Error(format!("starting Neutrino: {e}")))
    })
}

/// Stops the service (signed-in users may). The engine ends any session
/// cleanly first.
pub fn stop() -> Result<()> {
    with_service(SERVICE_STOP, |svc| unsafe {
        let mut st = SERVICE_STATUS::default();
        ControlService(svc, SERVICE_CONTROL_STOP, &mut st)
            .map_err(|e| Error(format!("stopping Neutrino: {e}")))
    })
}

/// Whether the service starts at boot (before sign-in).
pub fn starts_at_boot() -> Result<bool> {
    with_service(SERVICE_QUERY_CONFIG, |svc| unsafe {
        let mut need = 0u32;
        let _ = QueryServiceConfigW(svc, None, 0, &mut need);
        let mut buf = vec![0u64; (need as usize).div_ceil(8)];
        let cfg = buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
        QueryServiceConfigW(svc, Some(cfg), need, &mut need)
            .map_err(|e| Error(format!("QueryServiceConfig: {e}")))?;
        Ok((*cfg).dwStartType == SERVICE_AUTO_START)
    })
}

/// Starts at boot, or only when Neutrino is opened. Needs SYSTEM or an
/// administrator, so the tray asks the engine (`ipc::request`).
pub fn set_starts_at_boot(on: bool) -> Result<()> {
    with_service(SERVICE_CHANGE_CONFIG, |svc| unsafe {
        ChangeServiceConfigW(
            svc,
            ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
            if on { SERVICE_AUTO_START } else { SERVICE_DEMAND_START },
            SERVICE_ERROR(SERVICE_NO_CHANGE),
            PCWSTR::null(),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
        .map_err(|e| Error(format!("ChangeServiceConfig: {e}")))
    })
}

fn with_service<T>(access: u32, f: impl FnOnce(SC_HANDLE) -> Result<T>) -> Result<T> {
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT)
            .map_err(|e| Error(format!("OpenSCManager: {e}")))?;
        let svc = match OpenServiceW(scm, NAME, access) {
            Ok(s) => s,
            Err(e) => {
                let _ = CloseServiceHandle(scm);
                return Err(Error(format!("Neutrino isn't installed or can't be opened: {e}")));
            }
        };
        let r = f(svc);
        let _ = CloseServiceHandle(svc);
        let _ = CloseServiceHandle(scm);
        r
    }
}

// ---- running as a service ---------------------------------------------

static STATUS: AtomicIsize = AtomicIsize::new(0);
/// Set by the control handler: stop, or the console session changed.
static STOP: AtomicIsize = AtomicIsize::new(0);
static SESSION: AtomicIsize = AtomicIsize::new(0);

/// Runs as the service (Windows starts `neutrino service`).
pub fn run() -> Result<()> {
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(NAME.0 as *mut u16),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
        .map_err(|e| Error(format!("not started by Windows as a service: {e}")))
}

fn set_state(state: SERVICE_STATUS_CURRENT_STATE) {
    let h = SERVICE_STATUS_HANDLE(STATUS.load(Ordering::Relaxed) as _);
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE
        } else {
            0
        },
        dwWaitHint: 5000,
        ..Default::default()
    };
    unsafe {
        let _ = SetServiceStatus(h, &st);
    }
}

unsafe extern "system" fn handler(
    control: u32,
    event: u32,
    _data: *mut core::ffi::c_void,
    _ctx: *mut core::ffi::c_void,
) -> u32 {
    const WTS_CONSOLE_CONNECT: u32 = 1;
    const WTS_SESSION_LOGON: u32 = 5;
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            set_state(SERVICE_STOP_PENDING);
            unsafe {
                let _ = SetEvent(HANDLE(STOP.load(Ordering::Relaxed) as _));
            }
        }
        SERVICE_CONTROL_SESSIONCHANGE
            if event == WTS_CONSOLE_CONNECT || event == WTS_SESSION_LOGON =>
        unsafe {
            let _ = SetEvent(HANDLE(SESSION.load(Ordering::Relaxed) as _));
        },
        _ => {}
    }
    0 // NO_ERROR
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let Ok(h) = (unsafe { RegisterServiceCtrlHandlerExW(NAME, Some(handler), None) })
    else {
        return;
    };
    STATUS.store(h.0 as isize, Ordering::Relaxed);
    let (Ok(stop), Ok(session)) = (
        unsafe { CreateEventW(None, true, false, PCWSTR::null()) },
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) },
    ) else {
        set_state(SERVICE_STOPPED);
        return;
    };
    // The log is appended across engine restarts; trimmed here if large.
    let log = config::dir().join("host.log");
    if std::fs::metadata(&log)
        .map(|m| m.len() > 8 << 20)
        .unwrap_or(false)
    {
        let _ = std::fs::remove_file(&log);
    }
    STOP.store(stop.0 as isize, Ordering::Relaxed);
    SESSION.store(session.0 as isize, Ordering::Relaxed);
    set_state(SERVICE_RUNNING);
    supervise(stop, session);
    set_state(SERVICE_STOPPED);
}

/// Keeps one engine running in the active console session.
fn supervise(stop: HANDLE, session: HANDLE) {
    // Manual-reset: set to ask the engine to exit cleanly.
    let Ok(engine_stop) =
        (unsafe { CreateEventW(None, true, false, PCWSTR(wide(STOP_EVENT).as_ptr())) })
    else {
        return;
    };
    loop {
        unsafe {
            let _ = ResetEvent(engine_stop);
        }
        let console = unsafe { WTSGetActiveConsoleSessionId() };
        let proc = if console == u32::MAX {
            None
        } else {
            match launch(console) {
                Ok(p) => {
                    if let Err(e) = launch_tray(console) {
                        note(&format!("tray: {e}"));
                    }
                    Some(p)
                }
                Err(e) => {
                    note(&format!("engine: {e}"));
                    None
                }
            }
        };
        let mut waits = vec![stop, session];
        if let Some(p) = proc {
            waits.push(p);
        }
        // With no engine (no console session yet, or launch failed),
        // check again in 2s.
        let timeout = if proc.is_some() { INFINITE } else { 2000 };
        let r = unsafe { WaitForMultipleObjects(&waits, false, timeout) };
        let stopping = r == WAIT_OBJECT_0;
        if let Some(p) = proc {
            if r != windows::Win32::Foundation::WAIT_EVENT(WAIT_OBJECT_0.0 + 2) {
                // Stop or session change: ask the engine to finish its
                // session (unplug the display, restore the mouse).
                unsafe {
                    let _ = SetEvent(engine_stop);
                    if WaitForSingleObject(p, 5000) != WAIT_OBJECT_0 {
                        let _ = TerminateProcess(p, 1);
                    }
                    let _ = CloseHandle(p);
                }
            } else {
                unsafe {
                    let _ = CloseHandle(p);
                }
                // The engine exited on its own: don't spin if it keeps failing.
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        if stopping {
            return;
        }
    }
}

/// Appends a line to host.log (the engine writes there too).
fn note(msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(config::dir().join("host.log"))
    {
        let _ = writeln!(f, "[service] {msg}");
    }
}

/// Starts the tray (`neutrino`) as the user signed in to `session`, with
/// their environment. The tray exits at once if that session already has
/// one. At the sign-in screen there is no user and nothing to do.
fn launch_tray(session: u32) -> Result<()> {
    let mut cmd = command("")?;
    unsafe {
        let mut tok = HANDLE::default();
        if WTSQueryUserToken(session, &mut tok).is_err() {
            return Ok(());
        }
        let mut env = core::ptr::null_mut();
        if let Err(e) = CreateEnvironmentBlock(&mut env, Some(tok), false) {
            let _ = CloseHandle(tok);
            return Err(Error(format!("CreateEnvironmentBlock: {e}")));
        }
        let mut desktop = wide("winsta0\\default");
        let si = STARTUPINFOW {
            cb: core::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let r = CreateProcessAsUserW(
            Some(tok),
            PCWSTR::null(),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            Some(env),
            PCWSTR::null(),
            &si,
            &mut pi,
        );
        let _ = DestroyEnvironmentBlock(env);
        let _ = CloseHandle(tok);
        r.map_err(|e| format!("CreateProcessAsUser: {e}"))?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
        Ok(())
    }
}

/// Starts the engine (`neutrino engine`) as SYSTEM in `session`, on winsta0\default,
/// with stdout/stderr appended to host.log.
fn launch(session: u32) -> Result<HANDLE> {
    let mut cmd = command(" engine")?;
    let _ = std::fs::create_dir_all(config::dir());
    let log = wide(&config::dir().join("host.log").display().to_string());
    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE
                | TOKEN_QUERY
                | TOKEN_ADJUST_SESSIONID
                | TOKEN_ASSIGN_PRIMARY
                | TOKEN_ADJUST_DEFAULT,
            &mut tok,
        )
        .map_err(|e| format!("OpenProcessToken: {e}"))?;
        let mut dup = HANDLE::default();
        let r = DuplicateTokenEx(
            tok,
            TOKEN_ACCESS_MASK(0x0200_0000),
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut dup,
        );
        let _ = CloseHandle(tok);
        r.map_err(|e| format!("DuplicateTokenEx: {e}"))?;
        SetTokenInformation(dup, TokenSessionId, &session as *const u32 as _, 4)
            .map_err(|e| format!("SetTokenInformation(session): {e}"))?;

        let sa = SECURITY_ATTRIBUTES {
            nLength: core::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: core::ptr::null_mut(),
            bInheritHandle: true.into(),
        };
        let out = CreateFileW(
            PCWSTR(log.as_ptr()),
            FILE_APPEND_DATA.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            Some(&sa),
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .map_err(|e| format!("opening host.log: {e}"))?;

        let mut desktop = wide("winsta0\\default");
        let si = STARTUPINFOW {
            cb: core::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            dwFlags: STARTF_USESTDHANDLES,
            hStdOutput: out,
            hStdError: out,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let r = CreateProcessAsUserW(
            Some(dup),
            PCWSTR::null(),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            true,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        );
        let _ = CloseHandle(out);
        let _ = CloseHandle(dup);
        r.map_err(|e| format!("CreateProcessAsUser: {e}"))?;
        let _ = CloseHandle(pi.hThread);
        Ok(pi.hProcess)
    }
}
