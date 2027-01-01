//! Process and thread scheduling. Each call reports whether it took effect,
//! so the log shows exactly what priority the stream is really running at.

use windows::core::w;
use windows::Win32::System::Threading::{
    AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority, GetCurrentProcess, SetPriorityClass,
    AVRT_PRIORITY_HIGH, HIGH_PRIORITY_CLASS,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

/// Must run before any DXGI call. `DuplicateOutput1` requires a
/// per-monitor-v2 DPI aware process.
pub fn set_dpi_awareness() -> crate::Result<()> {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }.map_err(
        |e| {
            crate::Error(format!(
                "SetProcessDpiAwarenessContext(per-monitor v2): {e}"
            ))
        },
    )
}

/// HIGH_PRIORITY_CLASS for the process.
pub fn raise_process() -> crate::Result<String> {
    unsafe { SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS) }
        .map_err(|e| crate::Error(format!("SetPriorityClass(HIGH): {e}")))?;
    Ok("process: HIGH_PRIORITY_CLASS".into())
}

/// Registers the calling thread with MMCSS under the "Games" task at high
/// priority. The registration lasts for the thread's lifetime.
pub fn raise_thread() -> crate::Result<String> {
    let mut task = 0u32;
    let h = unsafe { AvSetMmThreadCharacteristicsW(w!("Games"), &mut task) }
        .map_err(|e| crate::Error(format!("MMCSS (AvSetMmThreadCharacteristics Games): {e}")))?;
    unsafe { AvSetMmThreadPriority(h, AVRT_PRIORITY_HIGH) }
        .map_err(|e| crate::Error(format!("MMCSS priority high: {e}")))?;
    Ok("thread: MMCSS Games, high".into())
}
