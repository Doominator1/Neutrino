//! Keeps Desktop Duplication delivering frames on a still screen.
//!
//! Duplication only returns a frame when DWM composes one, and on a still
//! desktop it doesn't. After a capture timeout, a 1×1 window on the captured
//! display goes to alpha 1/255 (invisible, but DWM must compose it) and
//! presents through a flip-model swap chain, so a frame arrives within one
//! refresh. Otherwise it stays at alpha 0, and DWM ignores it.

use crate::error::{fail, Context};
use crate::{Error, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::core::{w, Interface};
use windows::Win32::Foundation::{COLORREF, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISwapChain1, DXGI_MWA_NO_WINDOW_CHANGES, DXGI_PRESENT,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct MinFrameRate {
    kick: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MinFrameRate {
    /// Starts the window at the top-left of `desktop` (the captured
    /// output's desktop rectangle).
    pub fn start(desktop: RECT) -> Result<Self> {
        let kick = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (k, s) = (Arc::clone(&kick), Arc::clone(&stop));
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("min-frame-rate".into())
            .spawn(move || {
                let w = match Window::new(desktop) {
                    Ok(w) => {
                        let _ = tx.send(Ok(()));
                        w
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                w.run(&k, &s);
            })
            .map_err(|e| Error(format!("spawning min-frame-rate: {e}")))?;
        rx.recv()
            .map_err(|_| Error("the min-frame-rate thread died".into()))??;
        Ok(Self {
            kick,
            stop,
            thread: Some(thread),
        })
    }

    /// Capture timed out: make DWM compose once.
    pub fn kick(&self) {
        self.kick.store(true, Ordering::Relaxed);
    }
}

impl Drop for MinFrameRate {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Window {
    hwnd: HWND,
    swap: IDXGISwapChain1,
    _device: ID3D11Device,
}

impl Window {
    fn new(desktop: RECT) -> Result<Self> {
        crate::desktop::attach_input()?;
        let hwnd = unsafe {
            let inst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: core::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: inst.into(),
                lpszClassName: w!("NeutrinoMinFrameRate"),
                ..Default::default()
            };
            RegisterClassExW(&wc);
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_TOPMOST,
                w!("NeutrinoMinFrameRate"),
                w!("NeutrinoMinFrameRate"),
                WS_POPUP | WS_VISIBLE,
                desktop.left + 1,
                desktop.top + 1,
                1,
                1,
                None,
                None,
                Some(inst.into()),
                None,
            )
        }
        .ctx("min-frame-rate window")?;
        unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA) }
            .ctx("SetLayeredWindowAttributes")?;

        let mut device = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        }
        .ctx("D3D11CreateDevice (min-frame-rate)")?;
        let Some(device) = device else {
            return fail("D3D11CreateDevice returned no device");
        };
        let dxgi: IDXGIDevice = device.cast().ctx("IDXGIDevice")?;
        let adapter = unsafe { dxgi.GetAdapter() }.ctx("GetAdapter")?;
        let factory: IDXGIFactory2 = unsafe { adapter.GetParent() }.ctx("IDXGIFactory2")?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: 0,
            Height: 0,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            ..Default::default()
        };
        let swap = unsafe { factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None) }
            .ctx("CreateSwapChainForHwnd (min-frame-rate)")?;
        unsafe { factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_WINDOW_CHANGES) }
            .ctx("MakeWindowAssociation")?;
        Ok(Self {
            hwnd,
            swap,
            _device: device,
        })
    }

    fn run(&self, kick: &AtomicBool, stop: &AtomicBool) {
        let mut shown = false;
        while !stop.load(Ordering::Relaxed) {
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, Some(self.hwnd), 0, 0, PM_REMOVE) }.as_bool() {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if kick.swap(false, Ordering::Relaxed) {
                if !shown {
                    let _ = unsafe { SetLayeredWindowAttributes(self.hwnd, COLORREF(0), 1, LWA_ALPHA) };
                    shown = true;
                }
                let _ = unsafe { self.swap.Present(1, DXGI_PRESENT(0)) };
            } else if shown {
                let _ = unsafe { SetLayeredWindowAttributes(self.hwnd, COLORREF(0), 0, LWA_ALPHA) };
                shown = false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}
