//! The user signed in to this session. The engine runs as SYSTEM; whatever
//! it does with the user's own files, it does as them.

use crate::error::Context;
use crate::Result;
use std::path::PathBuf;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::ImpersonateLoggedOnUser;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::RemoteDesktop::{WTSQueryUserToken, WTS_CURRENT_SESSION};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

pub struct UserToken(isize);

impl UserToken {
    /// Fails at the sign-in screen: there is no user yet.
    pub fn of_session() -> Result<Self> {
        let mut t = HANDLE::default();
        unsafe { WTSQueryUserToken(WTS_CURRENT_SESSION, &mut t) }.ctx("WTSQueryUserToken")?;
        Ok(Self(t.0 as isize))
    }

    fn handle(&self) -> HANDLE {
        HANDLE(self.0 as _)
    }

    /// This thread has the user's rights from here on, instead of SYSTEM's.
    pub fn impersonate(&self) -> Result<()> {
        unsafe { ImpersonateLoggedOnUser(self.handle()) }.ctx("ImpersonateLoggedOnUser")
    }

    pub fn temp_dir(&self) -> Result<PathBuf> {
        unsafe {
            let p = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, Some(self.handle()))
                .ctx("the user's folder")?;
            let dir = p.to_string();
            CoTaskMemFree(Some(p.0 as _));
            Ok(PathBuf::from(dir.map_err(|e| crate::Error(format!("the user's folder: {e}")))?).join("Temp"))
        }
    }
}

impl Drop for UserToken {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.handle()) };
    }
}
