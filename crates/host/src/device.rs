//! A driver's device interface: found by GUID, driven with IOCTLs.

use crate::timer::Event;
use crate::{Error, Result};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED,
    FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForMultipleObjects, INFINITE};
use windows::Win32::System::IO::{
    CancelIoEx, DeviceIoControl, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};

pub struct Device {
    handle: HANDLE,
    /// The driver, for error messages.
    name: &'static str,
}
unsafe impl Send for Device {}
unsafe impl Sync for Device {}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

impl Device {
    pub fn open(name: &'static str, interface: &GUID) -> Result<Self> {
        let err = |what: &str, e: windows::core::Error| Error(format!("{name}: {what}: {e}"));
        unsafe {
            let set = SetupDiGetClassDevsW(
                Some(interface),
                PCWSTR::null(),
                None,
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
            .map_err(|e| err("SetupDiGetClassDevs", e))?;
            let mut iface = SP_DEVICE_INTERFACE_DATA {
                cbSize: core::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            let found = SetupDiEnumDeviceInterfaces(set, None, interface, 0, &mut iface);
            if found.is_err() {
                let _ = SetupDiDestroyDeviceInfoList(set);
                return Err(Error(format!("{name} isn't installed")));
            }
            // Variable-size detail struct: cbSize is the fixed part's size.
            let mut buf = vec![0u64; 512];
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = core::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            let r = SetupDiGetDeviceInterfaceDetailW(
                set,
                &iface,
                Some(detail),
                (buf.len() * 8) as u32,
                None,
                None,
            );
            let _ = SetupDiDestroyDeviceInfoList(set);
            r.map_err(|e| err("interface detail", e))?;
            let handle = CreateFileW(
                PCWSTR((*detail).DevicePath.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL
                    | FILE_FLAG_NO_BUFFERING
                    | FILE_FLAG_OVERLAPPED
                    | FILE_FLAG_WRITE_THROUGH,
                None,
            )
            .map_err(|e| err("opening the device", e))?;
            Ok(Self { handle, name })
        }
    }

    /// One IOCTL, waiting up to 5 seconds for it.
    pub fn ioctl(&self, code: u32, input: &[u8], out: &mut [u8]) -> Result<()> {
        unsafe {
            let ev = CreateEventW(None, true, false, None)
                .map_err(|e| Error(format!("CreateEvent: {e}")))?;
            let mut ov = OVERLAPPED {
                hEvent: ev,
                ..Default::default()
            };
            let r = DeviceIoControl(
                self.handle,
                code,
                Some(input.as_ptr() as _),
                input.len() as u32,
                (!out.is_empty()).then_some(out.as_mut_ptr() as _),
                out.len() as u32,
                None,
                Some(&mut ov),
            );
            let mut n = 0u32;
            let result = match r {
                Ok(()) => Ok(()),
                Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                    GetOverlappedResultEx(self.handle, &ov, &mut n, 5000, false)
                }
                Err(e) => Err(e),
            };
            let _ = CloseHandle(ev);
            result.map_err(|e| Error(format!("{} IOCTL {code:#x}: {e}", self.name)))
        }
    }

    /// One IOCTL the driver answers, into `buf`, when it has something to
    /// say. False once `stop` is set instead.
    pub fn ioctl_until(&self, code: u32, buf: &mut [u8], stop: &Event) -> Result<bool> {
        let done = Event::new()?;
        let ov = OVERLAPPED {
            hEvent: done.handle(),
            ..Default::default()
        };
        let ov = core::cell::UnsafeCell::new(ov);
        let mut n = 0u32;
        unsafe {
            let r = DeviceIoControl(
                self.handle,
                code,
                Some(buf.as_ptr() as _),
                buf.len() as u32,
                Some(buf.as_mut_ptr() as _),
                buf.len() as u32,
                None,
                Some(ov.get()),
            );
            let mut stopped = false;
            let result = match r {
                Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                    stopped = WaitForMultipleObjects(&[stop.handle(), done.handle()], false, INFINITE) == WAIT_OBJECT_0;
                    if stopped {
                        let _ = CancelIoEx(self.handle, Some(ov.get()));
                    }
                    // The driver is done with both buffers after this.
                    GetOverlappedResult(self.handle, ov.get(), &mut n, true)
                }
                r => r,
            };
            if stopped {
                return Ok(false);
            }
            result.map_err(|e| Error(format!("{} IOCTL {code:#x}: {e}", self.name)))?;
            Ok(true)
        }
    }
}
