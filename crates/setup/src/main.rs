//! NeutrinoSetup.exe: the installer, with everything it installs inside.
//! A wizard: welcome, a password (unless there is one), progress, and where to
//! find it. Opened over an older version, it updates that one.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod wizard;

#[cfg(windows)]
fn main() {
    wizard::run();
}
