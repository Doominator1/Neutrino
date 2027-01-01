//! The latest picture, in shared memory: the host writes it, the DLL (in
//! Windows' camera service, another session) reads it.
//!
//! A sequence number, odd while a write is in progress, tells a reader
//! whether what it copied was one whole picture. An event wakes it when
//! there's a new one; another tells the host that an app asked for one.

use core::sync::atomic::{fence, AtomicU32, Ordering};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows_core::{w, Result, PCWSTR};

/// The one format: NV12, rows packed.
pub const WIDTH: usize = 1280;
pub const HEIGHT: usize = 720;
pub const FPS: u32 = 30;
pub const BYTES: usize = WIDTH * HEIGHT * 3 / 2;

const MEMORY: PCWSTR = w!("Global\\NeutrinoCamera");
const EVENT: PCWSTR = w!("Global\\NeutrinoCameraFrame");
const ASKED: PCWSTR = w!("Global\\NeutrinoCameraAsked");
const PICTURE_AT: usize = 64;
const SIZE: usize = PICTURE_AT + BYTES;

/// Who may open the memory and the events: the host (SYSTEM) everything,
/// Windows' camera service (Local Service) what reading and asking take.
pub const MEMORY_SDDL: PCWSTR = w!("D:P(A;;GA;;;SY)(A;;GR;;;LS)");
pub const EVENT_SDDL: PCWSTR = w!("D:P(A;;GA;;;SY)(A;;0x00100002;;;LS)");

struct Mapping {
    memory: HANDLE,
    event: HANDLE,
    asked: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.event);
            let _ = CloseHandle(self.asked);
            let _ = CloseHandle(self.memory);
        }
    }
}

impl Mapping {
    fn seq(&self) -> &AtomicU32 {
        unsafe { &*(self.view.Value as *const AtomicU32) }
    }

    fn picture(&self) -> *mut u8 {
        unsafe { (self.view.Value as *mut u8).add(PICTURE_AT) }
    }
}

/// The host's end.
pub struct Writer(Mapping);
unsafe impl Send for Writer {}

impl Writer {
    pub fn create(memory_sa: &SECURITY_ATTRIBUTES, event_sa: &SECURITY_ATTRIBUTES) -> Result<Self> {
        unsafe {
            let memory = CreateFileMappingW(
                HANDLE(-1isize as _),
                Some(memory_sa),
                PAGE_READWRITE,
                0,
                SIZE as u32,
                MEMORY,
            )?;
            let event = CreateEventW(Some(event_sa), false, false, EVENT).inspect_err(|_| {
                let _ = CloseHandle(memory);
            })?;
            let asked = CreateEventW(Some(event_sa), false, false, ASKED).inspect_err(|_| {
                let _ = CloseHandle(memory);
                let _ = CloseHandle(event);
            })?;
            let view = MapViewOfFile(memory, FILE_MAP_WRITE, 0, 0, SIZE);
            let w = Self(Mapping {
                memory,
                event,
                asked,
                view,
            });
            if view.Value.is_null() {
                return Err(windows_core::Error::from_thread());
            }
            w.write(black);
            Ok(w)
        }
    }

    /// Whether an app asked for a picture since the last call.
    pub fn asked(&self) -> bool {
        unsafe { WaitForSingleObject(self.0.asked, 0) == WAIT_OBJECT_0 }
    }

    /// Has `fill` write the next picture (all `BYTES` of it).
    pub fn write(&self, fill: impl FnOnce(&mut [u8])) {
        let seq = self.0.seq();
        let s = seq.load(Ordering::Relaxed) | 1;
        seq.store(s, Ordering::Relaxed);
        fence(Ordering::Release);
        fill(unsafe { core::slice::from_raw_parts_mut(self.0.picture(), BYTES) });
        seq.store(s.wrapping_add(1), Ordering::Release);
        unsafe {
            let _ = SetEvent(self.0.event);
        }
    }
}

/// The DLL's end.
pub struct Reader(Mapping);
unsafe impl Send for Reader {}

impl Reader {
    pub fn open() -> Result<Self> {
        unsafe {
            let memory = OpenFileMappingW(FILE_MAP_READ.0, false, MEMORY)?;
            let event = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, EVENT).inspect_err(|_| {
                let _ = CloseHandle(memory);
            })?;
            let asked = OpenEventW(EVENT_MODIFY_STATE, false, ASKED).inspect_err(|_| {
                let _ = CloseHandle(memory);
                let _ = CloseHandle(event);
            })?;
            let view = MapViewOfFile(memory, FILE_MAP_READ, 0, 0, SIZE);
            let r = Self(Mapping {
                memory,
                event,
                asked,
                view,
            });
            if view.Value.is_null() {
                return Err(windows_core::Error::from_thread());
            }
            Ok(r)
        }
    }

    /// Tells the host an app wants a picture.
    pub fn ask(&self) {
        unsafe {
            let _ = SetEvent(self.0.asked);
        }
    }

    /// Waits up to `ms` for a new picture.
    pub fn wait(&self, ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.0.event, ms) == WAIT_OBJECT_0 }
    }

    /// Copies the latest whole picture into `out`; false if the host was
    /// writing every time (`out` keeps what it had, or a torn picture that
    /// must not be shown).
    pub fn read(&self, out: &mut [u8]) -> bool {
        for _ in 0..8 {
            let before = self.0.seq().load(Ordering::Acquire);
            if before & 1 == 0 {
                unsafe { core::ptr::copy_nonoverlapping(self.0.picture(), out.as_mut_ptr(), BYTES.min(out.len())) };
                fence(Ordering::Acquire);
                if self.0.seq().load(Ordering::Relaxed) == before {
                    return true;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        false
    }
}

/// A black NV12 picture.
pub fn black(p: &mut [u8]) {
    let (luma, chroma) = p.split_at_mut(WIDTH * HEIGHT);
    luma.fill(16);
    chroma.fill(128);
}
