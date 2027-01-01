//! neutrino.exe: the whole Windows host, one program.
//!
//! Opened, it's the tray icon. It also runs in its other roles:
//!
//!   neutrino service      run by Windows
//!   neutrino engine       run by the service
//!   neutrino uninstall    from Windows' installed apps: asks, then
//!   neutrino remove       uninstalls, as an administrator

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() {
    eprintln!("neutrino runs on Windows only.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    use neutrino_host::{config, engine, service, setup, tray};
    let result = match std::env::args().nth(1).as_deref() {
        Some("service") => service::run(),
        Some("engine") => config::load_or_create().and_then(|c| engine::run(c)),
        Some("uninstall") => {
            setup::offer_removal();
            Ok(())
        }
        Some("remove") => {
            setup::remove();
            Ok(())
        }
        _ => {
            tray::run();
            Ok(())
        }
    };
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
