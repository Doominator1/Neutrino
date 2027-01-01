//! Draws the mouse pointer into the image the encoder gets.
//!
//! A hardware pointer isn't part of the desktop image, and moving it makes
//! DWM compose nothing. So every new desktop image is copied to `base`, and
//! each frame sent is `base` with the pointer drawn on at its current
//! position: a pointer move alone is a new frame, at up to the frame rate,
//! even on a still desktop.

use crate::error::Context;
use crate::pointer::Pointer;
use crate::Result;
use windows::core::{s, PCSTR};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

const SHADER: &str = r#"
cbuffer Rect : register(b0) { float4 r; };
Texture2D t : register(t0);
SamplerState s : register(s0);
struct V { float4 pos : SV_Position; float2 uv : TEXCOORD; };
V vs(uint id : SV_VertexID) {
    // TL, TR, BL, BR: clockwise, so the default rasterizer (cull back
    // faces, clockwise = front) keeps both triangles.
    float2 c = float2(id & 1, 1 - (id >> 1));
    V o;
    o.pos = float4(r.xy + c * r.zw, 0, 1);
    o.uv = float2(c.x, 1 - c.y);
    return o;
}
float4 ps(V i) : SV_Target { return t.Sample(s, i.uv); }
"#;

struct Shape {
    width: u32,
    height: u32,
    color: ID3D11ShaderResourceView,
    /// None when no pixel inverts.
    invert: Option<ID3D11ShaderResourceView>,
}

pub struct Compositor {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    alpha: ID3D11BlendState,
    invert: ID3D11BlendState,
    sampler: ID3D11SamplerState,
    rect: ID3D11Buffer,
    /// The newest desktop image, without the pointer.
    base: ID3D11Texture2D,
    /// What gets encoded: `base` with the pointer drawn on.
    out: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    size: (u32, u32),
    shape: Option<Shape>,
}

fn compile(entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    let mut blob = None;
    let mut err: Option<ID3DBlob> = None;
    let r = unsafe {
        D3DCompile(
            SHADER.as_ptr() as _,
            SHADER.len(),
            s!("cursor"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut blob,
            Some(&mut err),
        )
    };
    if let Err(e) = r {
        let msg = err
            .map(|b| unsafe {
                String::from_utf8_lossy(core::slice::from_raw_parts(
                    b.GetBufferPointer() as *const u8,
                    b.GetBufferSize(),
                ))
                .into_owned()
            })
            .unwrap_or_default();
        return Err(crate::Error(format!(
            "compiling the cursor shader: {e} {msg}"
        )));
    }
    blob.ok_or_else(|| crate::Error("D3DCompile returned nothing".into()))
}

fn bytes(b: &ID3DBlob) -> &[u8] {
    unsafe { core::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) }
}

fn blend(dev: &ID3D11Device, src: D3D11_BLEND, dst: D3D11_BLEND) -> Result<ID3D11BlendState> {
    let mut d = D3D11_BLEND_DESC::default();
    d.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: true.into(),
        SrcBlend: src,
        DestBlend: dst,
        BlendOp: D3D11_BLEND_OP_ADD,
        SrcBlendAlpha: D3D11_BLEND_ZERO,
        DestBlendAlpha: D3D11_BLEND_ONE,
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    let mut s = None;
    unsafe { dev.CreateBlendState(&d, Some(&mut s)) }.ctx("CreateBlendState")?;
    Ok(s.unwrap())
}

fn texture(dev: &ID3D11Device, w: u32, h: u32, px: &[u8]) -> Result<ID3D11ShaderResourceView> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: px.as_ptr() as _,
        SysMemPitch: w * 4,
        SysMemSlicePitch: 0,
    };
    let mut tex = None;
    unsafe { dev.CreateTexture2D(&desc, Some(&init), Some(&mut tex)) }.ctx("cursor texture")?;
    let mut srv = None;
    unsafe { dev.CreateShaderResourceView(&tex.unwrap(), None, Some(&mut srv)) }
        .ctx("cursor texture view")?;
    Ok(srv.unwrap())
}

impl Compositor {
    pub fn new(dev: &ID3D11Device, width: u32, height: u32) -> Result<Self> {
        let vsb = compile(s!("vs"), s!("vs_4_0"))?;
        let psb = compile(s!("ps"), s!("ps_4_0"))?;
        let (mut vs, mut ps) = (None, None);
        unsafe {
            dev.CreateVertexShader(bytes(&vsb), None, Some(&mut vs))
                .ctx("CreateVertexShader")?;
            dev.CreatePixelShader(bytes(&psb), None, Some(&mut ps))
                .ctx("CreatePixelShader")?;
        }
        // color: premultiplied over. invert: out = m·(1−dst) + dst·(1−m).
        let alpha = blend(dev, D3D11_BLEND_ONE, D3D11_BLEND_INV_SRC_ALPHA)?;
        let invert = blend(dev, D3D11_BLEND_INV_DEST_COLOR, D3D11_BLEND_INV_SRC_COLOR)?;
        let sd = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler = None;
        unsafe { dev.CreateSamplerState(&sd, Some(&mut sampler)) }.ctx("CreateSamplerState")?;
        let bd = D3D11_BUFFER_DESC {
            ByteWidth: 16,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        let mut rect = None;
        unsafe { dev.CreateBuffer(&bd, None, Some(&mut rect)) }.ctx("CreateBuffer")?;
        let target = |what: &str| -> Result<ID3D11Texture2D> {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut t = None;
            unsafe { dev.CreateTexture2D(&desc, None, Some(&mut t)) }.ctx(what)?;
            Ok(t.unwrap())
        };
        let base = target("compositor base texture")?;
        let out = target("compositor output texture")?;
        let mut rtv = None;
        unsafe { dev.CreateRenderTargetView(&out, None, Some(&mut rtv)) }
            .ctx("CreateRenderTargetView")?;
        Ok(Self {
            vs: vs.unwrap(),
            ps: ps.unwrap(),
            alpha,
            invert,
            sampler: sampler.unwrap(),
            rect: rect.unwrap(),
            base,
            out,
            rtv: rtv.unwrap(),
            size: (width, height),
            shape: None,
        })
    }

    /// A new desktop image: keep it as the picture under the pointer.
    pub fn set_desktop(&self, ctx: &ID3D11DeviceContext, desktop: &ID3D11Texture2D) {
        unsafe { ctx.CopyResource(&self.base, desktop) };
    }

    /// Uploads the pointer's images after a shape change.
    pub fn set_shape(&mut self, dev: &ID3D11Device, p: &Pointer) -> Result<()> {
        let (w, h) = (p.width as u32, p.height as u32);
        if w == 0 || h == 0 {
            self.shape = None;
            return Ok(());
        }
        let invert = if p.invert.iter().any(|&m| m != 0) {
            let px: Vec<u8> = p.invert.iter().flat_map(|&m| [m; 4]).collect();
            Some(texture(dev, w, h, &px)?)
        } else {
            None
        };
        self.shape = Some(Shape {
            width: w,
            height: h,
            color: texture(dev, w, h, &p.color)?,
            invert,
        });
        Ok(())
    }

    /// The desktop with the pointer drawn on at `p`'s position. With no
    /// pointer showing (games hide it), or none to draw, that's `base`
    /// itself, uncopied.
    pub fn compose(&self, ctx: &ID3D11DeviceContext, p: Option<&Pointer>) -> &ID3D11Texture2D {
        let (Some(shape), Some(p)) = (&self.shape, p.filter(|p| p.visible)) else {
            return &self.base;
        };
        unsafe { ctx.CopyResource(&self.out, &self.base) };
        let (tw, th) = (self.size.0 as f32, self.size.1 as f32);
        let rect: [f32; 4] = [
            p.x as f32 / tw * 2.0 - 1.0,
            1.0 - (p.y as f32 + shape.height as f32) / th * 2.0,
            shape.width as f32 / tw * 2.0,
            shape.height as f32 / th * 2.0,
        ];
        let vp = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: tw,
            Height: th,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        unsafe {
            ctx.UpdateSubresource(&self.rect, 0, None, rect.as_ptr() as _, 0, 0);
            ctx.OMSetRenderTargets(Some(&[Some(self.rtv.clone())]), None);
            ctx.RSSetViewports(Some(&[vp]));
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx.VSSetShader(&self.vs, None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(self.rect.clone())]));
            ctx.PSSetShader(&self.ps, None);
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            ctx.PSSetShaderResources(0, Some(&[Some(shape.color.clone())]));
            ctx.OMSetBlendState(&self.alpha, Some(&[0.0; 4]), 0xFFFF_FFFF);
            ctx.Draw(4, 0);
            if let Some(inv) = &shape.invert {
                ctx.PSSetShaderResources(0, Some(&[Some(inv.clone())]));
                ctx.OMSetBlendState(&self.invert, Some(&[0.0; 4]), 0xFFFF_FFFF);
                ctx.Draw(4, 0);
            }
            ctx.OMSetRenderTargets(None, None);
        }
        &self.out
    }
}
