//! Images between PNG, as the clipboard sends them, and the bitmaps Windows
//! apps keep there, through Windows' own codecs. Needs COM on the thread.

use crate::error::Context;
use crate::Result;
use windows::Win32::Graphics::Gdi::{BITMAPV5HEADER, BI_BITFIELDS};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{CoCreateInstance, IStream, CLSCTX_INPROC_SERVER, STATSTG, STATFLAG_NONAME, STREAM_SEEK_SET};

const LCS_SRGB: u32 = 0x7352_4742;
const BMP_HEADER: usize = 14;

fn factory() -> Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.ctx("WIC")
}

fn decode(wic: &IWICImagingFactory, file: &[u8]) -> Result<IWICBitmapFrameDecode> {
    unsafe {
        let s = wic.CreateStream().ctx("WIC stream")?;
        s.InitializeFromMemory(file).ctx("WIC stream")?;
        // The stream borrows `file`: decoded in full before that ends.
        let d = wic
            .CreateDecoderFromStream(&s, core::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .ctx("decoding the image")?;
        d.GetFrame(0).ctx("decoding the image")
    }
}

/// A `CF_DIB` as PNG.
pub fn from_dib(dib: &[u8]) -> Result<Vec<u8>> {
    let u32_at = |i: usize| dib.get(i..i + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    // The pixels follow the header, any bit masks and the palette.
    let (header, bits, compression, used) = (u32_at(0), u32_at(12) >> 16, u32_at(16), u32_at(32));
    let masks = if header == 40 && compression == BI_BITFIELDS.0 { 12 } else { 0 };
    let palette = if used > 0 || bits > 8 { used } else { 1 << bits } * 4;
    let mut bmp = Vec::with_capacity(BMP_HEADER + dib.len());
    bmp.extend(b"BM");
    bmp.extend(((BMP_HEADER + dib.len()) as u32).to_le_bytes());
    bmp.extend([0; 4]);
    bmp.extend((BMP_HEADER as u32).saturating_add(header).saturating_add(masks).saturating_add(palette).to_le_bytes());
    bmp.extend_from_slice(dib);

    let wic = factory()?;
    let frame = decode(&wic, &bmp)?;
    unsafe {
        let out: IStream = CreateStreamOnHGlobal(Default::default(), true).ctx("PNG stream")?;
        let enc = wic.CreateEncoder(&GUID_ContainerFormatPng, core::ptr::null()).ctx("PNG encoder")?;
        enc.Initialize(&out, WICBitmapEncoderNoCache).ctx("PNG encoder")?;
        let mut to = None;
        enc.CreateNewFrame(&mut to, core::ptr::null_mut()).ctx("PNG encoder")?;
        let to = to.unwrap();
        to.Initialize(None).ctx("PNG encoder")?;
        to.WriteSource(&frame, core::ptr::null()).ctx("encoding PNG")?;
        to.Commit().ctx("encoding PNG")?;
        enc.Commit().ctx("encoding PNG")?;
        let mut st = STATSTG::default();
        out.Stat(&mut st, STATFLAG_NONAME).ctx("PNG stream")?;
        out.Seek(0, STREAM_SEEK_SET, None).ctx("PNG stream")?;
        let mut png = vec![0u8; st.cbSize as usize];
        let mut n = 0;
        out.Read(png.as_mut_ptr() as _, png.len() as u32, Some(&mut n)).ok().ctx("PNG stream")?;
        png.truncate(n as usize);
        Ok(png)
    }
}

/// A PNG as `CF_DIBV5`: 32-bit with alpha, bottom row first.
pub fn to_dib(png: &[u8]) -> Result<Vec<u8>> {
    let wic = factory()?;
    let frame = decode(&wic, png)?;
    unsafe {
        let bgra: IWICBitmapSource = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &frame).ctx("converting the image")?;
        let flip = wic.CreateBitmapFlipRotator().ctx("flipping the image")?;
        flip.Initialize(&bgra, WICBitmapTransformFlipVertical).ctx("flipping the image")?;
        let (mut w, mut h) = (0u32, 0u32);
        flip.GetSize(&mut w, &mut h).ctx("image size")?;
        let head = BITMAPV5HEADER {
            bV5Size: core::mem::size_of::<BITMAPV5HEADER>() as u32,
            bV5Width: w as i32,
            bV5Height: h as i32,
            bV5Planes: 1,
            bV5BitCount: 32,
            bV5Compression: BI_BITFIELDS,
            bV5SizeImage: w * h * 4,
            bV5RedMask: 0x00FF_0000,
            bV5GreenMask: 0x0000_FF00,
            bV5BlueMask: 0x0000_00FF,
            bV5AlphaMask: 0xFF00_0000,
            bV5CSType: LCS_SRGB,
            ..Default::default()
        };
        let n = core::mem::size_of::<BITMAPV5HEADER>();
        let mut dib = core::slice::from_raw_parts(&head as *const BITMAPV5HEADER as *const u8, n).to_vec();
        dib.resize(n + w as usize * h as usize * 4, 0);
        flip.CopyPixels(core::ptr::null(), w * 4, &mut dib[n..]).ctx("reading the image")?;
        Ok(dib)
    }
}
