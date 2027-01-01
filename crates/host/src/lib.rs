//! Neutrino host engine (Windows only).
//!
//! Desktop Duplication on the primary display → NVENC HEVC with sub-frame
//! (per-slice) output → packets on UDP. Pixels stay on the GPU the whole
//! way.

#![cfg(windows)]

pub mod audio;
pub mod camera;
pub mod capture;
pub mod clipboard;
pub mod clock;
pub mod compose;
pub mod config;
pub mod mic;
pub mod minfps;
pub mod desktop;
pub mod device;
pub mod display;
pub mod engine;
pub mod error;
pub mod firewall;
pub mod gpu;
pub mod inject;
pub mod internet;
pub mod ipc;
pub mod nvenc;
pub mod pad;
pub mod png;
pub mod pointer;
pub mod priority;
pub mod service;
pub mod setup;
pub mod timer;
pub mod tray;
pub mod update;
pub mod user;
pub mod vdd;

pub use error::{Error, Result};
