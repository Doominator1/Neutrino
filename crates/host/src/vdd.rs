//! Neutrino's virtual display driver (`driver/`): plugging displays in, and
//! installing it.
//!
//! A display exists only while a client is connected: added at the client's
//! resolution and refresh (laid out by `display::Layout`) and unplugged on
//! disconnect. The driver ties it to the handle it was asked for on, so if
//! the host dies the display goes away with it.

use crate::device::Device;
use crate::{Error, Result};
use std::path::Path;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::time::{Duration, Instant};
use windows::core::{w, GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DiUninstallDevice, DiUninstallDriverW, SetupDiCallClassInstaller, SetupDiCreateDeviceInfoList,
    SetupDiCreateDeviceInfoW, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
    SetupDiGetClassDevsW, SetupDiGetDeviceRegistryPropertyW, SetupDiSetDeviceRegistryPropertyW,
    UpdateDriverForPlugAndPlayDevicesW, DICD_GENERATE_ID, DIF_REGISTERDEVICE,
    DIUNINSTALLDRIVER_FLAGS, GUID_DEVCLASS_DISPLAY, HDEVINFO, INSTALLFLAG_FORCE, SETUP_DI_GET_CLASS_DEVS_FLAGS,
    SPDRP_HARDWAREID, SP_DEVINFO_DATA,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

const NAME: &str = "the Neutrino display driver";
const INTERFACE: GUID = GUID::from_u128(0x5b1d6e0a_7c43_4e0b_9b5f_3a9e7c1d20f4);
const IOCTL_ADD: u32 = 0x0022_e000;
/// Windows restarts the driver within about a second of a crash.
const OPEN_WAIT: Duration = Duration::from_secs(5);

const HARDWARE_ID: &str = "Root\\NeutrinoVDD";
/// Who the driver is signed by (`driver/build.ps1`).
const SIGNER: &str = "Neutrino Virtual Display";

/// A plugged-in virtual display, there until dropped.
pub struct VirtualDisplay {
    _dev: Device,
    target: u32,
}

impl VirtualDisplay {
    /// Plugs in a display that offers `w`×`h`@`hz`.
    pub fn add(w: u32, h: u32, hz: u32) -> Result<Self> {
        let t0 = Instant::now();
        loop {
            match Self::plug_in([w, h, hz]) {
                Ok(v) => return Ok(v),
                Err(e) if t0.elapsed() > OPEN_WAIT => return Err(e),
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    }

    fn plug_in(mode: [u32; 3]) -> Result<Self> {
        let dev = Device::open(NAME, &INTERFACE)?;
        let mut input = [0u8; 12];
        for (to, v) in input.chunks_exact_mut(4).zip(mode) {
            to.copy_from_slice(&v.to_le_bytes());
        }
        // The adapter's LUID, then the target.
        let mut out = [0u8; 12];
        dev.ioctl(IOCTL_ADD, &input, &mut out)?;
        let target = u32::from_le_bytes([out[8], out[9], out[10], out[11]]);
        Ok(Self { _dev: dev, target })
    }

    /// The display's target, as `display::Layout` looks for it.
    pub fn target(&self) -> u32 {
        self.target
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn certutil(args: &[&str]) -> Result<()> {
    let out = Command::new("certutil.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .map_err(|e| Error(format!("certutil: {e}")))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(Error(format!("certutil {}: {}", args.join(" "), String::from_utf8_lossy(&out.stdout).trim())))
    }
}

/// Stops trusting the driver's signers, this build's and earlier ones'.
fn distrust() {
    for store in ["Root", "TrustedPublisher"] {
        while certutil(&["-store", store, SIGNER]).is_ok() {
            if certutil(&["-delstore", store, SIGNER]).is_err() {
                break;
            }
        }
    }
}

/// Installs the driver, or updates it, from the package in `dir`. Needs an
/// administrator.
pub fn install(dir: &Path) -> Result<()> {
    distrust();
    let cert = dir.join("NeutrinoVDD.cer");
    for store in ["Root", "TrustedPublisher"] {
        certutil(&["-f", "-addstore", store, &cert.to_string_lossy()])?;
    }
    let inf = dir.join("NeutrinoVDD.inf");
    if devices(|_, _| Ok(()))? == 0 {
        create_device()?;
    }
    if let Err(e) = update_driver(&inf) {
        let _ = uninstall();
        return Err(e);
    }
    let t0 = Instant::now();
    while let Err(e) = Device::open(NAME, &INTERFACE) {
        if t0.elapsed() > OPEN_WAIT {
            return Err(Error(format!("the display driver is installed but doesn't start: {e}")));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

fn update_driver(inf: &Path) -> Result<()> {
    let (inf, id) = (wide(&inf.to_string_lossy()), wide(HARDWARE_ID));
    unsafe {
        UpdateDriverForPlugAndPlayDevicesW(
            None,
            PCWSTR(id.as_ptr()),
            PCWSTR(inf.as_ptr()),
            INSTALLFLAG_FORCE,
            None,
        )
    }
    .map_err(|e| Error(format!("installing the display driver: {e}")))
}

/// Removes the driver and everything `install` added.
pub fn uninstall() -> Result<()> {
    devices(|set, d| {
        unsafe { DiUninstallDevice(Default::default(), set, d, 0, None) }
            .map_err(|e| Error(format!("removing the display device: {e}")))
    })?;
    // The package it came from, beside this program.
    if let Ok(exe) = std::env::current_exe() {
        let inf = wide(&exe.with_file_name("NeutrinoVDD").join("NeutrinoVDD.inf").to_string_lossy());
        let _ = unsafe { DiUninstallDriverW(None, PCWSTR(inf.as_ptr()), DIUNINSTALLDRIVER_FLAGS(0), None) };
    }
    distrust();
    Ok(())
}

/// Adds the device the driver is for, as "Add legacy hardware" would.
fn create_device() -> Result<()> {
    unsafe {
        let set = SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_DISPLAY), None)
            .map_err(|e| Error(format!("SetupDiCreateDeviceInfoList: {e}")))?;
        let mut d = SP_DEVINFO_DATA {
            cbSize: core::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // A list of strings: each ends in a zero, and so does the list.
        let ids: Vec<u8> = wide(HARDWARE_ID)
            .into_iter()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let made = SetupDiCreateDeviceInfoW(
            set,
            w!("NeutrinoVDD"),
            &GUID_DEVCLASS_DISPLAY,
            PCWSTR::null(),
            None,
            DICD_GENERATE_ID,
            Some(&mut d),
        )
        .and_then(|()| SetupDiSetDeviceRegistryPropertyW(set, &mut d, SPDRP_HARDWAREID, Some(&ids)))
        .and_then(|()| SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set, Some(&d)));
        let _ = SetupDiDestroyDeviceInfoList(set);
        made.map_err(|e| Error(format!("adding the display device (run elevated): {e}")))
    }
}

/// Calls `f` with each of the driver's devices, and counts them.
fn devices(mut f: impl FnMut(HDEVINFO, &SP_DEVINFO_DATA) -> Result<()>) -> Result<u32> {
    unsafe {
        let set = SetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_DISPLAY),
            PCWSTR::null(),
            None,
            SETUP_DI_GET_CLASS_DEVS_FLAGS(0),
        )
        .map_err(|e| Error(format!("SetupDiGetClassDevs: {e}")))?;
        let mut d = SP_DEVINFO_DATA {
            cbSize: core::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        let mut found = 0;
        let mut result = Ok(());
        for i in 0.. {
            if SetupDiEnumDeviceInfo(set, i, &mut d).is_err() {
                break;
            }
            let mut ids = [0u8; 512];
            let _ = SetupDiGetDeviceRegistryPropertyW(set, &d, SPDRP_HARDWAREID, None, Some(&mut ids), None);
            let first: Vec<u16> = ids
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&c| c != 0)
                .collect();
            if String::from_utf16_lossy(&first).eq_ignore_ascii_case(HARDWARE_ID) {
                found += 1;
                result = result.and(f(set, &d));
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
        result.map(|()| found)
    }
}
