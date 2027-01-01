//! Kernel waits with sub-millisecond precision: a high-resolution waitable
//! timer plus an auto-reset event to cut a wait short.

use crate::{Error, Result};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, WaitForMultipleObjects,
    WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};

pub struct Event(HANDLE);
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    pub fn new() -> Result<Self> {
        unsafe { CreateEventW(None, false, false, None) }
            .map(Self)
            .map_err(|e| Error(format!("CreateEvent: {e}")))
    }
    pub fn set(&self) {
        unsafe {
            let _ = SetEvent(self.0);
        }
    }
    pub fn wait(&self) {
        unsafe { WaitForSingleObject(self.0, INFINITE) };
    }
    pub fn wait_ms(&self, ms: u32) {
        unsafe { WaitForSingleObject(self.0, ms) };
    }
    /// For Windows to set.
    pub fn handle(&self) -> HANDLE {
        self.0
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub struct Timer(HANDLE);
unsafe impl Send for Timer {}

impl Timer {
    pub fn new() -> Result<Self> {
        unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .map(Self)
        .map_err(|e| Error(format!("CreateWaitableTimerEx(high resolution): {e}")))
    }

    /// Waits `us` microseconds, or until `wake` is set, whichever is first.
    pub fn wait_or(&self, us: f64, wake: &Event) {
        // Relative due time, in 100ns units, negative.
        let due = -((us * 10.0).max(1.0) as i64);
        unsafe {
            if SetWaitableTimer(self.0, &due, 0, None, None, false).is_err() {
                return;
            }
            WaitForMultipleObjects(&[self.0, wake.0], false, INFINITE);
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
