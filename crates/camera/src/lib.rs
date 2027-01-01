//! The virtual camera: what a Windows app opens when it picks "Neutrino
//! Camera".
//!
//! The host (`neutrino_host::camera`) decodes the client's camera into
//! shared memory (`frame`). Windows' camera service loads this DLL and asks
//! it for pictures (`source`); each one is handed over the moment the host
//! has a new one.

#![cfg(windows)]
#![allow(non_snake_case)]
// COM's two entry points needn't be private exports.
#![allow(linker_messages)]

mod activate;
pub mod frame;
mod source;

use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_POINTER, S_FALSE};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows_core::{implement, IUnknown, Interface, Ref, BOOL, GUID, HRESULT};

/// The COM class the host registers and creates the virtual camera from.
pub const CLSID: GUID = GUID::from_u128(0x6d1f4a52_9c0e_4b7b_8f53_2e0a7c91d3b4);

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        iid: *const GUID,
        out: *mut *mut core::ffi::c_void,
    ) -> windows_core::Result<()> {
        if out.is_null() || iid.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *out = core::ptr::null_mut() };
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let a: IUnknown = activate::Activate::new()?.into();
        unsafe { a.query(iid, out) }.ok()
    }

    fn LockServer(&self, _lock: BOOL) -> windows_core::Result<()> {
        Ok(())
    }
}

/// # Safety
/// Called by COM.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    iid: *const GUID,
    out: *mut *mut core::ffi::c_void,
) -> HRESULT {
    if clsid.is_null() || iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    unsafe {
        *out = core::ptr::null_mut();
        if *clsid != CLSID {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        IUnknown::from(IClassFactory::from(Factory)).query(iid, out)
    }
}

/// Stays loaded until the camera service exits.
#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}
