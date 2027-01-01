//! Newer versions on GitHub: looked for once a day, installed on a click.

use crate::{Error, Result};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;
use windows::core::{w, HSTRING};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const RELEASES: &str = "https://github.com/Doominator1/Neutrino/releases";

static NEWER: Mutex<Option<String>> = Mutex::new(None);

/// The newest version, if it's newer than this one.
pub fn newer() -> Option<String> {
    NEWER.lock().unwrap().clone()
}

pub fn watch() {
    std::thread::spawn(|| loop {
        let found = latest();
        // Just after a start the network may not be there yet.
        let wait = if found.is_ok() { 24 * 60 } else { 10 };
        if let Ok(v) = found {
            *NEWER.lock().unwrap() = is_newer(&v, env!("CARGO_PKG_VERSION")).then_some(v);
        }
        std::thread::sleep(Duration::from_secs(wait * 60));
    });
}

/// Downloads a version's installer and opens it.
pub fn install(version: &str) -> Result<()> {
    let setup = std::env::temp_dir().join("NeutrinoSetup.exe");
    let _ = std::fs::remove_file(&setup);
    curl(&["--location", &format!("{RELEASES}/download/v{version}/NeutrinoSetup.exe")], &setup)?;
    let r = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(setup.as_path()), None, None, SW_SHOWNORMAL) };
    // 5 is a declined prompt.
    match r.0 as usize {
        5 | 33.. => Ok(()),
        e => Err(Error(format!("The update couldn't be opened ({e})."))),
    }
}

/// GitHub redirects from `latest` to `tag/v1.2.3`.
fn latest() -> Result<String> {
    let to = curl(&["--head", "--write-out", "%{redirect_url}", &format!("{RELEASES}/latest")], Path::new("NUL"))?;
    Ok(to.rsplit_once("/v").map_or(String::new(), |(_, v)| v.trim().into()))
}

/// Windows comes with curl.
fn curl(args: &[&str], to: &Path) -> Result<String> {
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let out = Command::new(PathBuf::from(windows).join("System32\\curl.exe"))
        .args(["--silent", "--show-error", "--fail", "--proto", "=https", "--connect-timeout", "15", "--output"])
        .arg(to)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .map_err(|e| Error(format!("starting curl: {e}")))?;
    if !out.status.success() {
        return Err(Error(format!("The download failed.\n\n{}", String::from_utf8_lossy(&out.stderr).trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into())
}

fn is_newer(a: &str, b: &str) -> bool {
    let parts = |v: &str| v.split('.').map(|n| n.parse::<u32>().ok()).collect::<Option<Vec<_>>>();
    matches!((parts(a), parts(b)), (Some(a), Some(b)) if a > b)
}

#[cfg(test)]
mod tests {
    use super::is_newer;

    #[test]
    fn versions() {
        assert!(is_newer("0.1.1", "0.1.0"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("", "0.1.0"));
        assert!(!is_newer("1.0-beta", "0.1.0"));
    }
}
