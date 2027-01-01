//! What NeutrinoSetup.exe does to the PC, and undoing it. Uninstalling is in
//! the tray's menu and in Windows' list of installed apps; both ask first,
//! and then the elevated half (`neutrino remove`) does the work.

use crate::{camera, config, firewall, service, tray, vdd, Error, Result};
use neutrino_proto::login::Account;
use std::fs;
use std::net::UdpSocket;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Registry::{
    RegDeleteKeyW, RegSetKeyValueW, HKEY_LOCAL_MACHINE, REG_DWORD, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::System::Threading::{CreateMutexW, CREATE_NO_WINDOW};
use windows::Win32::UI::Shell::{IShellLinkW, ShellExecuteW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_YESNO,
    MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, SW_SHOWNORMAL,
};

const EXE: &str = "neutrino.exe";
const DRIVER: &str = "NeutrinoVDD";

fn dir() -> PathBuf {
    let base = std::env::var_os("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into());
    PathBuf::from(base).join("Neutrino")
}

fn shortcut() -> PathBuf {
    let base = std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into());
    PathBuf::from(base).join("Microsoft\\Windows\\Start Menu\\Programs\\Neutrino.lnk")
}

/// Whether Neutrino is installed.
pub fn present() -> bool {
    dir().join(EXE).exists()
}

/// Held by whichever of the installer and the uninstaller is at work, so they
/// never work at once.
pub struct Claim(HANDLE);

unsafe impl Send for Claim {}

impl Claim {
    pub fn take() -> Option<Self> {
        unsafe {
            let m = CreateMutexW(None, false, w!("Global\\NeutrinoSetup"));
            let taken = GetLastError() == ERROR_ALREADY_EXISTS;
            let claim = Self(m.ok()?);
            (!taken).then_some(claim)
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Asks, then uninstalls.
pub fn offer_removal() {
    if ask("Uninstall Neutrino?\n\nThis also removes its display driver, settings and log.") {
        elevate("remove");
    }
}

/// The elevated half of `offer_removal`.
pub fn remove() {
    let Some(_claim) = Claim::take() else {
        return say("Neutrino is already being installed or uninstalled. Finish that first.", MB_ICONWARNING);
    };
    match try_remove() {
        Ok(()) => say("Neutrino is uninstalled.", MB_ICONINFORMATION),
        Err(e) => say(&format!("Neutrino couldn't be uninstalled completely.\n\n{e}"), MB_ICONWARNING),
    }
}

/// Why Neutrino can't run on this PC, if it can't.
pub fn unsupported() -> Option<&'static str> {
    let mut v = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    let _ = unsafe { RtlGetVersion(&mut v) };
    if v.dwBuildNumber < 22000 {
        return Some("Neutrino needs Windows 11.");
    }
    match unsafe { LoadLibraryExW(w!("nvEncodeAPI64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) } {
        Ok(_) => None,
        Err(_) => Some("Neutrino needs an NVIDIA graphics card with its driver installed."),
    }
}

/// Installs these files, or updates what's there to them. Needs an
/// administrator.
pub fn install(files: &[(PathBuf, &[u8])], password: Option<&str>) -> Result<()> {
    let update = present();
    let r = try_install(files, password);
    if r.is_err() {
        if update {
            // What was there carries on.
            let _ = service::start();
        } else {
            let _ = try_remove();
        }
    }
    r
}

fn try_install(files: &[(PathBuf, &[u8])], password: Option<&str>) -> Result<()> {
    let account = match password {
        Some(p) => Some(Account::new(p).ok_or_else(|| Error("That password can't be used.".into()))?),
        None => None,
    };
    close_all()?;
    for (name, data) in files {
        let path = dir().join(name);
        let write = || {
            fs::create_dir_all(path.parent().unwrap_or(&path))?;
            clear(&path)?;
            fs::write(&path, data)
        };
        write().map_err(|e| Error(format!("writing {}: {e}", path.display())))?;
    }
    if let Some(a) = account {
        let mut c = config::load_or_create()?;
        // Another program may have the port.
        while UdpSocket::bind(("0.0.0.0", c.port)).is_err() && c.port < u16::MAX {
            c.port += 1;
        }
        c.password = true;
        config::save(&c)?;
        config::save_account(&a)?;
    }
    vdd::install(&dir().join(DRIVER))?;
    let exe = dir().join(EXE);
    add_shortcut(&exe)?;
    list(&exe, files.iter().map(|f| f.1.len()).sum())?;
    service::install(&exe)
}

const LISTED: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Neutrino");

/// Puts Neutrino in Windows' list of installed apps.
fn list(exe: &Path, bytes: usize) -> Result<()> {
    let set = |name: PCWSTR, kind: REG_VALUE_TYPE, data: &[u8]| {
        let r = unsafe {
            RegSetKeyValueW(HKEY_LOCAL_MACHINE, LISTED, name, kind.0, Some(data.as_ptr().cast()), data.len() as u32)
        };
        r.ok().map_err(|e| Error(format!("adding Neutrino to the installed apps: {e}")))
    };
    let text = |name, value: &str| {
        let data: Vec<u8> = value.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
        set(name, REG_SZ, &data)
    };
    let number = |name, value: u32| set(name, REG_DWORD, &value.to_le_bytes());
    text(w!("DisplayName"), "Neutrino")?;
    text(w!("DisplayVersion"), env!("CARGO_PKG_VERSION"))?;
    text(w!("Publisher"), "Doominator1")?;
    text(w!("DisplayIcon"), &exe.to_string_lossy())?;
    text(w!("InstallLocation"), &dir().to_string_lossy())?;
    text(w!("UninstallString"), &format!("\"{}\" uninstall", exe.display()))?;
    number(w!("EstimatedSize"), (bytes / 1024) as u32)?;
    number(w!("NoModify"), 1)?;
    number(w!("NoRepair"), 1)
}

/// Ends everything that runs: the service and its engine, and every user's
/// tray.
fn close_all() -> Result<()> {
    tray::close();
    let halted = service::halt();
    let _ = Command::new("taskkill.exe")
        .args(["/F", "/IM", EXE, "/FI", &format!("PID ne {}", std::process::id())])
        .creation_flags(CREATE_NO_WINDOW.0)
        .output();
    // One that didn't stop by itself has now.
    halted.or_else(|_| service::halt())
}

/// Takes out as much as it can; the first thing that failed is the error.
fn try_remove() -> Result<()> {
    let steps = [
        close_all(),
        service::uninstall(),
        vdd::uninstall(),
        firewall::remove_rule(),
        camera::unregister(),
        clear_dir(&config::dir()),
        clear_dir(&dir()),
    ];
    let _ = fs::remove_file(shortcut());
    // While the program is there, it can be tried again.
    if !present() {
        let _ = unsafe { RegDeleteKeyW(HKEY_LOCAL_MACHINE, LISTED) };
    }
    steps.into_iter().collect()
}

fn clear_dir(dir: &Path) -> Result<()> {
    fn walk(dir: &Path) -> std::io::Result<()> {
        for f in fs::read_dir(dir)? {
            let f = f?;
            if f.file_type()?.is_dir() {
                walk(&f.path())?;
            } else {
                clear(&f.path())?;
            }
        }
        // Empty by now. One that's open somewhere stays.
        let _ = fs::remove_dir(dir);
        Ok(())
    }
    if !dir.exists() {
        return Ok(());
    }
    walk(dir).map_err(|e| Error(format!("removing {}: {e}", dir.display())))
}

/// Takes a file away. One that's in use (this program, for one) can still be
/// renamed: it goes to the temporary folder, and Windows deletes it at the
/// next start.
fn clear(path: &Path) -> std::io::Result<()> {
    if !path.exists() || fs::remove_file(path).is_ok() {
        return Ok(());
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // Windows' own, since a user's may be on another drive.
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let aside = Path::new(&windows).join("Temp").join(format!("{name}.{}.old", std::process::id()));
    fs::rename(path, &aside)?;
    let _ = unsafe { MoveFileExW(&HSTRING::from(aside.as_path()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT) };
    Ok(())
}

/// Neutrino in the Start menu, for every user.
fn add_shortcut(exe: &Path) -> Result<()> {
    let add = || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(shortcut().as_path()), true)
    };
    add().map_err(|e| Error(format!("adding Neutrino to the Start menu: {e}")))
}

/// Runs this program again as an administrator. False if that was declined.
fn elevate(arg: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let r = unsafe {
        ShellExecuteW(None, w!("runas"), &HSTRING::from(exe.as_path()), &HSTRING::from(arg), None, SW_SHOWNORMAL)
    };
    r.0 as usize > 32
}

pub fn ask(text: &str) -> bool {
    dialog(text, MB_YESNO | MB_ICONQUESTION) == IDYES
}

pub fn say(text: &str, icon: MESSAGEBOX_STYLE) {
    dialog(text, MB_OK | icon);
}

fn dialog(text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Neutrino"), style | MB_SETFOREGROUND) }
}
