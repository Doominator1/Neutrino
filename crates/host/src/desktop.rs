//! Follows the input desktop. Running as SYSTEM in the user's session, the
//! engine can capture and inject on the secure desktop too (UAC prompts, the
//! lock and Ctrl+Alt+Del screens), but only from a thread attached to the
//! desktop that currently receives input. Threads re-attach when Windows
//! switches desktops: capture on DXGI_ERROR_ACCESS_LOST, injection when
//! SendInput is refused.

use crate::{Error, Result};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS,
    HDESK,
};

const GENERIC_ALL: u32 = 0x1000_0000;

thread_local! {
    /// This thread's attached desktop handle, closed when we switch away.
    static CURRENT: core::cell::Cell<Option<isize>> = const { core::cell::Cell::new(None) };
}

/// Attaches the calling thread to the current input desktop.
pub fn attach_input() -> Result<()> {
    unsafe {
        let d = OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(GENERIC_ALL),
        )
        .map_err(|e| Error(format!("OpenInputDesktop: {e}")))?;
        if let Err(e) = SetThreadDesktop(d) {
            let _ = CloseDesktop(d);
            return Err(Error(format!("SetThreadDesktop: {e}")));
        }
        if let Some(old) = CURRENT.with(|c| c.replace(Some(d.0 as isize))) {
            let _ = CloseDesktop(HDESK(old as _));
        }
        Ok(())
    }
}
