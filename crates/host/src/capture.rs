//! DXGI Desktop Duplication, frame held until the next acquire.
//!
//! The encoder reads DWM's own texture: a frame stays acquired while it
//! encodes and is released at the start of the next `acquire`, so nothing
//! is copied. The pointer isn't in the image; its shape and position are
//! read beside it (`pointer`).

use crate::error::{fail, Context};
use crate::pointer::Pointer;
use crate::{clock, Result};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::{
    IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorInfo, CURSORINFO, CURSOR_SHOWING};

pub struct Capture {
    output: IDXGIOutput5,
    device: ID3D11Device,
    dupl: Option<IDXGIOutputDuplication>,
    /// A frame is acquired and must be released before the next one.
    holding: bool,
    texture: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    /// Display refresh rate from the duplication mode (num, den).
    pub refresh: (u32, u32),
    pub pointer: Pointer,
    /// The output's top-left on the virtual desktop.
    origin: (i32, i32),
    shape_buf: Vec<u8>,
}

pub enum Acquired {
    /// A new desktop image, in [`Capture::texture`] until the next acquire.
    Frame {
        /// QPC ticks when DWM presented it.
        present_ticks: i64,
    },
    /// No new image; the pointer may have changed shape (see `pointer`).
    Pointer,
    /// Nothing within the timeout.
    Timeout,
    /// Duplication was invalidated (mode change, desktop switch, fullscreen
    /// transition). Call [`Capture::reopen`].
    AccessLost,
}

const FORMATS: [DXGI_FORMAT; 1] = [DXGI_FORMAT_B8G8R8A8_UNORM];

impl Capture {
    pub fn new(output: IDXGIOutput5, device: ID3D11Device, width: u32, height: u32) -> Result<Self> {
        let mut c = Self {
            output,
            device,
            dupl: None,
            holding: false,
            texture: None,
            width,
            height,
            refresh: (0, 0),
            pointer: Pointer::default(),
            origin: (0, 0),
            shape_buf: Vec::new(),
        };
        c.reopen()?;
        Ok(c)
    }

    /// Re-attaches to `output` (a fresh object for the same display, after
    /// a topology change).
    pub fn reopen_on(&mut self, output: IDXGIOutput5) -> Result<()> {
        self.output = output;
        self.reopen()
    }

    /// (Re)creates the duplication. `DuplicateOutput1` with BGRA8 as the only
    /// format makes DWM hand us SDR BGRA even when the desktop is HDR.
    pub fn reopen(&mut self) -> Result<()> {
        self.dupl = None;
        self.holding = false;
        self.texture = None;
        let dupl = unsafe { self.output.DuplicateOutput1(&self.device, 0, &FORMATS) }
            .ctx("DuplicateOutput1")?;
        let desc = unsafe { dupl.GetDesc() };
        let (w, h) = (desc.ModeDesc.Width, desc.ModeDesc.Height);
        if (w, h) != (self.width, self.height) {
            return fail(format!(
                "display mode is now {w}x{h}, stream is {}x{}",
                self.width, self.height
            ));
        }
        if desc.ModeDesc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return fail(format!(
                "duplication format is {:?}, expected B8G8R8A8_UNORM",
                desc.ModeDesc.Format
            ));
        }
        self.refresh = (
            desc.ModeDesc.RefreshRate.Numerator,
            desc.ModeDesc.RefreshRate.Denominator,
        );
        let r = unsafe { self.output.GetDesc() }.ctx("IDXGIOutput::GetDesc")?.DesktopCoordinates;
        self.origin = (r.left, r.top);
        self.dupl = Some(dupl);
        Ok(())
    }

    /// Reads where the pointer is right now. Duplication only records a
    /// position when it hands over a frame; this is the live one.
    pub fn poll_pointer(&mut self) {
        let mut ci = CURSORINFO {
            cbSize: core::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetCursorInfo(&mut ci) }.is_ok() {
            let p = &mut self.pointer;
            p.set_position(
                ci.ptScreenPos.x - self.origin.0 - p.hot_x,
                ci.ptScreenPos.y - self.origin.1 - p.hot_y,
                ci.flags.0 & CURSOR_SHOWING.0 != 0,
            );
        }
    }

    /// The latest desktop image, valid until the next `acquire`.
    pub fn texture(&self) -> Option<&ID3D11Texture2D> {
        self.texture.as_ref()
    }

    /// Releases the held frame, then waits up to `timeout_ms` for DWM's
    /// next one.
    pub fn acquire(&mut self, timeout_ms: u32) -> Result<Acquired> {
        let Some(dupl) = self.dupl.clone() else {
            return Ok(Acquired::AccessLost);
        };
        if self.holding {
            self.holding = false;
            match unsafe { dupl.ReleaseFrame() } {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    self.dupl = None;
                    return Ok(Acquired::AccessLost);
                }
                Err(e) => return Err(e).ctx("ReleaseFrame"),
            }
        }
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        match unsafe { dupl.AcquireNextFrame(timeout_ms, &mut info, &mut res) } {
            Ok(()) => self.holding = true,
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Acquired::Timeout),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                self.dupl = None;
                return Ok(Acquired::AccessLost);
            }
            Err(e) => return Err(e).ctx("AcquireNextFrame"),
        }

        if info.PointerShapeBufferSize > 0 {
            let need = info.PointerShapeBufferSize as usize;
            if self.shape_buf.len() < need {
                self.shape_buf.resize(need, 0);
            }
            let mut used = 0u32;
            let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
            let r = unsafe {
                dupl.GetFramePointerShape(
                    need as u32,
                    self.shape_buf.as_mut_ptr() as _,
                    &mut used,
                    &mut shape,
                )
            };
            if r.is_ok() {
                self.pointer.set_shape(&shape, &self.shape_buf);
            }
        }

        if info.LastPresentTime == 0 {
            return Ok(Acquired::Pointer);
        }
        let Some(res) = res else {
            return fail("AcquireNextFrame returned a frame without a resource");
        };
        self.texture = Some(res.cast().ctx("desktop resource → ID3D11Texture2D")?);
        let present = if info.LastPresentTime > 0 {
            info.LastPresentTime
        } else {
            clock::ticks()
        };
        Ok(Acquired::Frame {
            present_ticks: present,
        })
    }
}
