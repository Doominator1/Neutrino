//! The object Windows creates from our class: a bag of attributes that, once
//! activated, turns into the camera itself (`source`).

use crate::source::Source;
use core::ffi::c_void;
use windows::Win32::Foundation::E_POINTER;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFActivate_Impl, IMFAttributes, IMFAttributes_Impl, IMFMediaSourceEx, MFCreateAttributes,
    MFT_TRANSFORM_CLSID_Attribute, MF_ATTRIBUTES_MATCH_TYPE, MF_ATTRIBUTE_TYPE,
    MF_VIRTUALCAMERA_PROVIDE_ASSOCIATED_CAMERA_SOURCES,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows_core::{implement, IUnknown, Interface, Ref, Result, BOOL, GUID, HRESULT, PCWSTR, PWSTR};

#[implement(IMFActivate)]
pub struct Activate {
    items: IMFAttributes,
}

impl Activate {
    pub fn new() -> Result<Self> {
        let items = attributes()?;
        unsafe {
            items.SetUINT32(&MF_VIRTUALCAMERA_PROVIDE_ASSOCIATED_CAMERA_SOURCES, 1)?;
            items.SetGUID(&MFT_TRANSFORM_CLSID_Attribute, &crate::CLSID)?;
        }
        Ok(Self { items })
    }
}

pub fn attributes() -> Result<IMFAttributes> {
    let mut a = None;
    unsafe { MFCreateAttributes(&mut a, 8)? };
    a.ok_or_else(|| E_POINTER.into())
}

impl IMFActivate_Impl for Activate_Impl {
    fn ActivateObject(&self, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        if riid.is_null() || ppv.is_null() {
            return Err(E_POINTER.into());
        }
        let source: IMFMediaSourceEx = Source::create(&self.items)?;
        unsafe { source.query(riid, ppv) }.ok()
    }
    fn ShutdownObject(&self) -> Result<()> {
        Ok(())
    }
    fn DetachObject(&self) -> Result<()> {
        Ok(())
    }
}

/// Runs a call that returns through a pointer.
fn out<T: Default>(f: impl FnOnce(*mut T) -> HRESULT) -> Result<T> {
    let mut v = T::default();
    f(&mut v).ok()?;
    Ok(v)
}

/// Every attribute call goes straight to `items`.
impl IMFAttributes_Impl for Activate_Impl {
    fn GetItem(&self, guidkey: *const GUID, pvalue: *mut PROPVARIANT) -> Result<()> {
        unsafe { (self.items.vtable().GetItem)(self.items.as_raw(), guidkey, pvalue) }.ok()
    }
    fn GetItemType(&self, guidkey: *const GUID) -> Result<MF_ATTRIBUTE_TYPE> {
        out(|p| unsafe { (self.items.vtable().GetItemType)(self.items.as_raw(), guidkey, p) })
    }
    fn CompareItem(&self, guidkey: *const GUID, value: *const PROPVARIANT) -> Result<BOOL> {
        out(|p| unsafe { (self.items.vtable().CompareItem)(self.items.as_raw(), guidkey, value, p) })
    }
    fn Compare(&self, ptheirs: Ref<IMFAttributes>, matchtype: MF_ATTRIBUTES_MATCH_TYPE) -> Result<BOOL> {
        out(|p| unsafe { (self.items.vtable().Compare)(self.items.as_raw(), core::mem::transmute_copy(&ptheirs), matchtype, p) })
    }
    fn GetUINT32(&self, guidkey: *const GUID) -> Result<u32> {
        out(|p| unsafe { (self.items.vtable().GetUINT32)(self.items.as_raw(), guidkey, p) })
    }
    fn GetUINT64(&self, guidkey: *const GUID) -> Result<u64> {
        out(|p| unsafe { (self.items.vtable().GetUINT64)(self.items.as_raw(), guidkey, p) })
    }
    fn GetDouble(&self, guidkey: *const GUID) -> Result<f64> {
        out(|p| unsafe { (self.items.vtable().GetDouble)(self.items.as_raw(), guidkey, p) })
    }
    fn GetGUID(&self, guidkey: *const GUID) -> Result<GUID> {
        out(|p| unsafe { (self.items.vtable().GetGUID)(self.items.as_raw(), guidkey, p) })
    }
    fn GetStringLength(&self, guidkey: *const GUID) -> Result<u32> {
        out(|p| unsafe { (self.items.vtable().GetStringLength)(self.items.as_raw(), guidkey, p) })
    }
    fn GetString(&self, guidkey: *const GUID, pwszvalue: PWSTR, cchbufsize: u32, pcchlength: *mut u32) -> Result<()> {
        unsafe { (self.items.vtable().GetString)(self.items.as_raw(), guidkey, pwszvalue, cchbufsize, pcchlength) }.ok()
    }
    fn GetAllocatedString(&self, guidkey: *const GUID, ppwszvalue: *mut PWSTR, pcchlength: *mut u32) -> Result<()> {
        unsafe { (self.items.vtable().GetAllocatedString)(self.items.as_raw(), guidkey, ppwszvalue, pcchlength) }.ok()
    }
    fn GetBlobSize(&self, guidkey: *const GUID) -> Result<u32> {
        out(|p| unsafe { (self.items.vtable().GetBlobSize)(self.items.as_raw(), guidkey, p) })
    }
    fn GetBlob(&self, guidkey: *const GUID, pbuf: *mut u8, cbbufsize: u32, pcbblobsize: *mut u32) -> Result<()> {
        unsafe { (self.items.vtable().GetBlob)(self.items.as_raw(), guidkey, pbuf, cbbufsize, pcbblobsize) }.ok()
    }
    fn GetAllocatedBlob(&self, guidkey: *const GUID, ppbuf: *mut *mut u8, pcbsize: *mut u32) -> Result<()> {
        unsafe { (self.items.vtable().GetAllocatedBlob)(self.items.as_raw(), guidkey, ppbuf, pcbsize) }.ok()
    }
    fn GetUnknown(&self, guidkey: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        unsafe { (self.items.vtable().GetUnknown)(self.items.as_raw(), guidkey, riid, ppv) }.ok()
    }
    fn SetItem(&self, guidkey: *const GUID, value: *const PROPVARIANT) -> Result<()> {
        unsafe { (self.items.vtable().SetItem)(self.items.as_raw(), guidkey, value) }.ok()
    }
    fn DeleteItem(&self, guidkey: *const GUID) -> Result<()> {
        unsafe { (self.items.vtable().DeleteItem)(self.items.as_raw(), guidkey) }.ok()
    }
    fn DeleteAllItems(&self) -> Result<()> {
        unsafe { (self.items.vtable().DeleteAllItems)(self.items.as_raw()) }.ok()
    }
    fn SetUINT32(&self, guidkey: *const GUID, unvalue: u32) -> Result<()> {
        unsafe { (self.items.vtable().SetUINT32)(self.items.as_raw(), guidkey, unvalue) }.ok()
    }
    fn SetUINT64(&self, guidkey: *const GUID, unvalue: u64) -> Result<()> {
        unsafe { (self.items.vtable().SetUINT64)(self.items.as_raw(), guidkey, unvalue) }.ok()
    }
    fn SetDouble(&self, guidkey: *const GUID, fvalue: f64) -> Result<()> {
        unsafe { (self.items.vtable().SetDouble)(self.items.as_raw(), guidkey, fvalue) }.ok()
    }
    fn SetGUID(&self, guidkey: *const GUID, guidvalue: *const GUID) -> Result<()> {
        unsafe { (self.items.vtable().SetGUID)(self.items.as_raw(), guidkey, guidvalue) }.ok()
    }
    fn SetString(&self, guidkey: *const GUID, wszvalue: &PCWSTR) -> Result<()> {
        unsafe { (self.items.vtable().SetString)(self.items.as_raw(), guidkey, *wszvalue) }.ok()
    }
    fn SetBlob(&self, guidkey: *const GUID, pbuf: *const u8, cbbufsize: u32) -> Result<()> {
        unsafe { (self.items.vtable().SetBlob)(self.items.as_raw(), guidkey, pbuf, cbbufsize) }.ok()
    }
    fn SetUnknown(&self, guidkey: *const GUID, punknown: Ref<IUnknown>) -> Result<()> {
        unsafe { (self.items.vtable().SetUnknown)(self.items.as_raw(), guidkey, core::mem::transmute_copy(&punknown)) }.ok()
    }
    fn LockStore(&self) -> Result<()> {
        unsafe { (self.items.vtable().LockStore)(self.items.as_raw()) }.ok()
    }
    fn UnlockStore(&self) -> Result<()> {
        unsafe { (self.items.vtable().UnlockStore)(self.items.as_raw()) }.ok()
    }
    fn GetCount(&self) -> Result<u32> {
        out(|p| unsafe { (self.items.vtable().GetCount)(self.items.as_raw(), p) })
    }
    fn GetItemByIndex(&self, unindex: u32, pguidkey: *mut GUID, pvalue: *mut PROPVARIANT) -> Result<()> {
        unsafe { (self.items.vtable().GetItemByIndex)(self.items.as_raw(), unindex, pguidkey, pvalue) }.ok()
    }
    fn CopyAllItems(&self, pdest: Ref<IMFAttributes>) -> Result<()> {
        unsafe { (self.items.vtable().CopyAllItems)(self.items.as_raw(), core::mem::transmute_copy(&pdest)) }.ok()
    }
}
