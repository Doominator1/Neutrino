//! Finds the display to capture and creates the one D3D11 device that both
//! Desktop Duplication and NVENC use.

use crate::error::{fail, Context};
use crate::Result;
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIOutput, IDXGIOutput5,
    DXGI_ERROR_NOT_FOUND, DXGI_OUTPUT_DESC,
};

const NVIDIA_VENDOR_ID: u32 = 0x10DE;

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub output: IDXGIOutput5,
    pub adapter_name: String,
    pub output_name: String,
    pub luid: LUID,
    /// Desktop size of the captured output, in pixels.
    pub width: u32,
    pub height: u32,
    /// Result of `SetGPUThreadPriority`, for the log.
    pub gpu_priority: String,
}

fn wide(s: &[u16]) -> String {
    let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

fn luid_eq(a: LUID, b: LUID) -> bool {
    a.LowPart == b.LowPart && a.HighPart == b.HighPart
}

/// Opens the display with GDI name `name` (e.g. `\\.\DISPLAY7`), waiting
/// up to 3s for DXGI to report it attached at `w`×`h`.
pub fn open_output(name: &str, w: u32, h: u32) -> Result<Gpu> {
    let t0 = crate::clock::ticks();
    loop {
        if let Some(g) = open(&|d| is_output(d, name, w, h))? {
            return Ok(g);
        }
        if crate::clock::us(crate::clock::ticks() - t0) > 3e6 {
            return fail(format!("{name} didn't come up at {w}x{h} within 3s"));
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// The current output object for `name` on the adapter `luid`. Output
/// objects go stale when the topology changes, so capture re-fetches its own
/// after a change.
pub fn find_output(luid: LUID, name: &str, w: u32, h: u32) -> Result<IDXGIOutput5> {
    match find(&|d| is_output(d, name, w, h))? {
        Some((a, o)) if luid_eq(unsafe { a.GetDesc1() }.ctx("GetDesc1")?.AdapterLuid, luid) => {
            o.cast().ctx("IDXGIOutput5")
        }
        Some(_) => fail(format!("{name} moved to another adapter")),
        None => fail(format!("{name} isn't attached at {w}x{h}")),
    }
}

fn is_output(d: &DXGI_OUTPUT_DESC, name: &str, w: u32, h: u32) -> bool {
    let r = d.DesktopCoordinates;
    wide(&d.DeviceName) == name
        && d.AttachedToDesktop.as_bool()
        && (r.right - r.left) as u32 == w
        && (r.bottom - r.top) as u32 == h
}

/// The first output matching `pick` and its adapter (a fresh factory each
/// call, since a factory's output list goes stale when displays change).
fn find(pick: &dyn Fn(&DXGI_OUTPUT_DESC) -> bool) -> Result<Option<(IDXGIAdapter1, IDXGIOutput)>> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ctx("CreateDXGIFactory1")?;
    for i in 0.. {
        let adapter = match unsafe { factory.EnumAdapters1(i) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(e).ctx("EnumAdapters1"),
        };
        for j in 0.. {
            let output = match unsafe { adapter.EnumOutputs(j) } {
                Ok(o) => o,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e).ctx("EnumOutputs"),
            };
            let d = unsafe { output.GetDesc() }.ctx("IDXGIOutput::GetDesc")?;
            if pick(&d) {
                return Ok(Some((adapter, output)));
            }
        }
    }
    Ok(None)
}

/// Opens the first output matching `pick` and a device on its adapter.
fn open(pick: &dyn Fn(&DXGI_OUTPUT_DESC) -> bool) -> Result<Option<Gpu>> {
    let Some((adapter, output)) = find(pick)? else {
        return Ok(None);
    };

    let adesc = unsafe { adapter.GetDesc1() }.ctx("IDXGIAdapter1::GetDesc1")?;
    let adapter_name = wide(&adesc.Description);
    if adesc.VendorId != NVIDIA_VENDOR_ID {
        return fail(format!(
            "the display is driven by '{adapter_name}' (vendor 0x{:04X}), not an NVIDIA GPU. \
             NVENC can only encode zero-copy from its own adapter.",
            adesc.VendorId
        ));
    }

    let odesc = unsafe { output.GetDesc() }.ctx("IDXGIOutput::GetDesc")?;
    let output_name = wide(&odesc.DeviceName);
    let r = odesc.DesktopCoordinates;
    let (width, height) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);

    let output: IDXGIOutput5 = output
        .cast()
        .ctx("IDXGIOutput5 (needs Windows 10 1803 or later)")?;

    let levels: [D3D_FEATURE_LEVEL; 2] = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .ctx("D3D11CreateDevice")?;
    let (Some(device), Some(context)) = (device, context) else {
        return fail("D3D11CreateDevice returned no device");
    };

    // Adapter LUID check: the device must sit on the same adapter that owns
    // the output, or every frame would cross GPUs.
    let dxgi_device: IDXGIDevice = device.cast().ctx("ID3D11Device → IDXGIDevice")?;
    let dev_adapter = unsafe { dxgi_device.GetAdapter() }.ctx("IDXGIDevice::GetAdapter")?;
    let dev_luid = unsafe { dev_adapter.GetDesc() }
        .ctx("IDXGIAdapter::GetDesc")?
        .AdapterLuid;
    if !luid_eq(dev_luid, adesc.AdapterLuid) {
        return fail(format!(
            "adapter LUID mismatch: output on {:08X}:{:08X}, device on {:08X}:{:08X}",
            adesc.AdapterLuid.HighPart,
            adesc.AdapterLuid.LowPart,
            dev_luid.HighPart,
            dev_luid.LowPart
        ));
    }

    unsafe { dxgi_device.SetGPUThreadPriority(7) }.ctx("SetGPUThreadPriority(7)")?;
    let gpu_priority = "gpu: thread priority 7".to_string();

    Ok(Some(Gpu {
        device,
        context,
        output,
        adapter_name,
        output_name,
        luid: adesc.AdapterLuid,
        width,
        height,
        gpu_priority,
    }))
}
