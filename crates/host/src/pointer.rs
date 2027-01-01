//! The mouse pointer, as the host draws it into the image (`compose`), or as
//! the client does (`Pointer::image`).
//!
//! Desktop Duplication delivers the desktop without the pointer, plus the
//! pointer's shape and position. Every Windows pointer type is turned into
//! two images once per shape change:
//! - `color`: premultiplied BGRA, alpha-blended over the picture;
//! - `invert`: 255 where the pointer XORs (inverts) the screen beneath it
//!   (the I-beam and some resize cursors).

use windows::Win32::Graphics::Dxgi::{
    DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
};

#[derive(Default)]
pub struct Pointer {
    pub width: u16,
    pub height: u16,
    pub color: Vec<u8>,
    pub invert: Vec<u8>,
    /// Top-left of the image on the desktop.
    pub x: i32,
    pub y: i32,
    pub visible: bool,
    /// The hotspot inside the image.
    pub hot_x: i32,
    pub hot_y: i32,
    /// Changed since the last frame sent.
    pub shape_dirty: bool,
    pub pos_dirty: bool,
}

impl Pointer {
    pub fn set_position(&mut self, x: i32, y: i32, visible: bool) {
        // A hidden pointer's moves change nothing on screen.
        if visible != self.visible || (visible && (x, y) != (self.x, self.y)) {
            self.pos_dirty = true;
        }
        (self.x, self.y, self.visible) = (x, y, visible);
    }

    pub fn set_shape(&mut self, info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO, b: &[u8]) {
        let (w, pitch) = (info.Width as usize, info.Pitch as usize);
        let mono = info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32;
        let h = if mono {
            info.Height as usize / 2
        } else {
            info.Height as usize
        };
        (self.hot_x, self.hot_y) = (info.HotSpot.x, info.HotSpot.y);
        self.width = w as u16;
        self.height = h as u16;
        self.color.clear();
        self.color.resize(w * h * 4, 0);
        self.invert.clear();
        self.invert.resize(w * h, 0);
        self.shape_dirty = true;
        let mut put = |i: usize, bgra: u32| self.color[i * 4..i * 4 + 4].copy_from_slice(&bgra.to_le_bytes());
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                if mono {
                    let bit = |row: usize| (b[row * pitch + x / 8] >> (7 - x % 8)) & 1;
                    match (bit(y), bit(y + h)) {
                        (0, 0) => put(i, 0xFF00_0000),
                        (0, 1) => put(i, 0xFFFF_FFFF),
                        (1, 1) => self.invert[i] = 255,
                        _ => {} // screen shows through
                    }
                    continue;
                }
                let o = y * pitch + x * 4;
                let (bl, g, r, a) = (b[o] as u32, b[o + 1] as u32, b[o + 2] as u32, b[o + 3] as u32);
                if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 {
                    let pm = |c: u32| c * a / 255;
                    put(i, (a << 24) | (pm(r) << 16) | (pm(g) << 8) | pm(bl));
                } else if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 {
                    if a == 0 {
                        put(i, 0xFF00_0000 | (r << 16) | (g << 8) | bl);
                    } else if r | g | bl != 0 {
                        self.invert[i] = 255;
                    }
                }
            }
        }
    }

    /// One image for a client that draws the pointer over its picture, where
    /// nothing can be inverted: those pixels are black with a white edge.
    pub fn image(&self) -> Vec<u8> {
        let (w, h) = (self.width as i32, self.height as i32);
        let inverts = |x: i32, y: i32| (0..w).contains(&x) && (0..h).contains(&y) && self.invert[(y * w + x) as usize] != 0;
        let mut out = self.color.clone();
        for (i, px) in out.chunks_exact_mut(4).enumerate() {
            let (x, y) = (i as i32 % w, i as i32 / w);
            if inverts(x, y) {
                px.copy_from_slice(&[0, 0, 0, 255]);
            } else if px[3] == 0 && (-1..=1).any(|dy| (-1..=1).any(|dx| inverts(x + dx, y + dy))) {
                px.copy_from_slice(&[255; 4]);
            }
        }
        out
    }
}
