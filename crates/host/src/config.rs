//! `C:\ProgramData\Neutrino\config.toml`: the host's settings, changed from
//! the tray.
//!
//! ```toml
//! port = 5160
//! upnp = true
//! password = true
//! ```
//! Created with the defaults on first start. What's kept of the password
//! itself is in `account`, beside it, which only SYSTEM and administrators
//! can read.

use crate::{Error, Result};
use neutrino_proto::login::Account;
use neutrino_proto::DEFAULT_PORT;
use std::path::PathBuf;
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Storage::FileSystem::{CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// UDP port the engine listens on.
    pub port: u16,
    /// Ask the router to open it. Otherwise that's the user's to do.
    pub upnp: bool,
    /// Clients need the password, and the connection is encrypted.
    pub password: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self { port: DEFAULT_PORT, upnp: true, password: true }
    }
}

pub fn dir() -> PathBuf {
    let base = std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into());
    PathBuf::from(base).join("Neutrino")
}

pub fn path() -> PathBuf {
    dir().join("config.toml")
}

pub fn load_or_create() -> Result<Config> {
    let p = path();
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let c = Config::default();
            save(&c)?;
            return Ok(c);
        }
        Err(e) => return Err(Error(format!("reading {}: {e}", p.display()))),
    };
    let mut c = Config::default();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        let bad = || Error(format!("{}: `{k}` can't be `{v}`", p.display()));
        match k {
            "port" => c.port = v.parse().ok().filter(|&p| p != 0).ok_or_else(bad)?,
            "upnp" => c.upnp = v.parse().map_err(|_| bad())?,
            "password" => c.password = v.parse().map_err(|_| bad())?,
            _ => return Err(Error(format!("{}: unknown setting `{k}`", p.display()))),
        }
    }
    Ok(c)
}

pub fn save(c: &Config) -> Result<()> {
    std::fs::create_dir_all(dir())
        .map_err(|e| Error(format!("creating {}: {e}", dir().display())))?;
    let text = format!("port = {}\nupnp = {}\npassword = {}\n", c.port, c.upnp, c.password);
    std::fs::write(path(), text).map_err(|e| Error(format!("writing {}: {e}", path().display())))
}

/// None until a password is chosen.
pub fn load_account() -> Result<Option<Account>> {
    let p = dir().join("account");
    match std::fs::read(&p) {
        Ok(b) => Account::from_bytes(&b).map(Some).ok_or_else(|| Error(format!("{} is damaged", p.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error(format!("reading {}: {e}", p.display()))),
    }
}

pub fn save_account(a: &Account) -> Result<()> {
    use std::io::Write;
    use std::os::windows::io::FromRawHandle;
    let (p, new) = (dir().join("account"), dir().join("account.new"));
    let _ = std::fs::remove_file(&new);
    let only_admins = crate::ipc::security(w!("D:P(A;;FA;;;SY)(A;;FA;;;BA)"))?;
    let file = unsafe {
        CreateFileW(
            &HSTRING::from(new.as_path()),
            GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            Some(&only_admins),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|e| Error(format!("creating {}: {e}", new.display())))?;
    let mut file = unsafe { std::fs::File::from_raw_handle(file.0) };
    file.write_all(&a.to_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| {
            drop(file);
            std::fs::rename(&new, &p)
        })
        .map_err(|e| Error(format!("writing {}: {e}", p.display())))
}
