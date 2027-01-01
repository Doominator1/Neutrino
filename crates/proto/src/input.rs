//! Input events: raw mouse counts or a place in the picture, and physical key
//! positions.

use crate::wire::{Reader, WireError, Writer};

/// A Windows set-1 scancode. Extended keys (right Ctrl, arrows, and so on)
/// carry the `0xE0` prefix in the high byte, e.g. `0xE04B` for Left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Scancode(u16);

impl Scancode {
    pub const fn new(code: u8, extended: bool) -> Self {
        Self(code as u16 | if extended { 0xE000 } else { 0 })
    }

    pub fn from_raw(raw: u16) -> Result<Self, WireError> {
        match raw >> 8 {
            0x00 | 0xE0 => Ok(Self(raw)),
            _ => Err(WireError::Invalid("scancode prefix")),
        }
    }

    pub const fn raw(self) -> u16 {
        self.0
    }
    pub const fn code(self) -> u8 {
        (self.0 & 0xFF) as u8
    }
    pub const fn extended(self) -> bool {
        self.0 & 0xE000 == 0xE000
    }
    /// Dense index in `0..512`, used by [`KeyState`].
    pub const fn index(self) -> usize {
        self.code() as usize | if self.extended() { 0x100 } else { 0 }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left = 1,
    Right = 2,
    Middle = 3,
    X1 = 4,
    X2 = 5,
}

impl MouseButton {
    pub const ALL: [MouseButton; 5] = [Self::Left, Self::Right, Self::Middle, Self::X1, Self::X2];

    fn from_u8(v: u8) -> Result<Self, WireError> {
        Ok(match v {
            1 => Self::Left,
            2 => Self::Right,
            3 => Self::Middle,
            4 => Self::X1,
            5 => Self::X2,
            _ => return Err(WireError::Invalid("mouse button")),
        })
    }

    const fn bit(self) -> u8 {
        1 << (self as u8 - 1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    /// Raw device counts.
    MouseRel {
        dx: i16,
        dy: i16,
    },
    /// The pointer goes straight to a place in the picture, in 1/65536ths of
    /// its width and height.
    MouseAt {
        x: u16,
        y: u16,
    },
    Button {
        button: MouseButton,
        down: bool,
    },
    /// In 1/120 notch units (Windows `WHEEL_DELTA` = 120).
    Wheel {
        v: i16,
        h: i16,
    },
    Key {
        scancode: Scancode,
        down: bool,
    },
    /// The client keyboard's lock states: the host toggles its own to match.
    Locks {
        caps: bool,
        num: bool,
    },
    /// Everything about gamepad `index` (below `PADS`) right now. The first
    /// one plugs it in on the host.
    Pad {
        index: u8,
        state: PadState,
    },
    /// The gamepad is gone: the host unplugs its own.
    PadGone {
        index: u8,
    },
}

/// Gamepads at once: as many as XInput has.
pub const PADS: usize = 4;

/// A gamepad as an Xbox 360 controller reports it (XInput's button bits,
/// sticks positive up and right).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PadState {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
}

impl PadState {
    fn write(&self, w: &mut Writer) -> Result<(), WireError> {
        w.u16(self.buttons)?;
        w.u8(self.left_trigger)?;
        w.u8(self.right_trigger)?;
        w.i16(self.left_x)?;
        w.i16(self.left_y)?;
        w.i16(self.right_x)?;
        w.i16(self.right_y)
    }

    fn read(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Self {
            buttons: r.u16()?,
            left_trigger: r.u8()?,
            right_trigger: r.u8()?,
            left_x: r.i16()?,
            left_y: r.i16()?,
            right_x: r.i16()?,
            right_y: r.i16()?,
        })
    }
}

const TAG_MOUSE_REL: u8 = 1;
const TAG_BUTTON: u8 = 2;
const TAG_WHEEL: u8 = 3;
const TAG_KEY: u8 = 4;
const TAG_LOCKS: u8 = 5;
const TAG_PAD: u8 = 6;
const TAG_PAD_GONE: u8 = 7;
const TAG_MOUSE_AT: u8 = 8;

/// What a `MouseAt` adds to the count of mouse movement both sides keep: far
/// more than any real movement on its way, so it shows in the count whether
/// the host has made the jump yet.
pub const JUMP: i32 = 1 << 20;

impl InputEvent {
    /// The longest event on the wire (a gamepad).
    pub const MAX_LEN: usize = 14;

    /// What it adds to the count of mouse movement.
    pub fn movement(&self) -> (i32, i32) {
        match *self {
            InputEvent::MouseRel { dx, dy } => (dx as i32, dy as i32),
            InputEvent::MouseAt { .. } => (JUMP, 0),
            _ => (0, 0),
        }
    }

    fn write(&self, w: &mut Writer) -> Result<(), WireError> {
        match *self {
            InputEvent::MouseAt { x, y } => {
                w.u8(TAG_MOUSE_AT)?;
                w.u16(x)?;
                w.u16(y)
            }
            InputEvent::MouseRel { dx, dy } => {
                w.u8(TAG_MOUSE_REL)?;
                w.i16(dx)?;
                w.i16(dy)
            }
            InputEvent::Button { button, down } => {
                w.u8(TAG_BUTTON)?;
                w.u8(button as u8)?;
                w.u8(down as u8)
            }
            InputEvent::Wheel { v, h } => {
                w.u8(TAG_WHEEL)?;
                w.i16(v)?;
                w.i16(h)
            }
            InputEvent::Key { scancode, down } => {
                w.u8(TAG_KEY)?;
                w.u16(scancode.raw())?;
                w.u8(down as u8)
            }
            InputEvent::Locks { caps, num } => {
                w.u8(TAG_LOCKS)?;
                w.u8(caps as u8)?;
                w.u8(num as u8)
            }
            InputEvent::Pad { index, state } => {
                w.u8(TAG_PAD)?;
                w.u8(index)?;
                state.write(w)
            }
            InputEvent::PadGone { index } => {
                w.u8(TAG_PAD_GONE)?;
                w.u8(index)
            }
        }
    }

    fn read(r: &mut Reader) -> Result<Self, WireError> {
        Ok(match r.u8()? {
            TAG_MOUSE_REL => InputEvent::MouseRel {
                dx: r.i16()?,
                dy: r.i16()?,
            },
            TAG_MOUSE_AT => InputEvent::MouseAt {
                x: r.u16()?,
                y: r.u16()?,
            },
            TAG_BUTTON => InputEvent::Button {
                button: MouseButton::from_u8(r.u8()?)?,
                down: read_bool(r)?,
            },
            TAG_WHEEL => InputEvent::Wheel {
                v: r.i16()?,
                h: r.i16()?,
            },
            TAG_KEY => InputEvent::Key {
                scancode: Scancode::from_raw(r.u16()?)?,
                down: read_bool(r)?,
            },
            TAG_LOCKS => InputEvent::Locks {
                caps: read_bool(r)?,
                num: read_bool(r)?,
            },
            TAG_PAD => InputEvent::Pad {
                index: read_pad(r)?,
                state: PadState::read(r)?,
            },
            TAG_PAD_GONE => InputEvent::PadGone { index: read_pad(r)? },
            _ => return Err(WireError::Invalid("input event tag")),
        })
    }
}

pub(crate) fn read_pad(r: &mut Reader) -> Result<u8, WireError> {
    let i = r.u8()?;
    if i as usize >= PADS {
        return Err(WireError::Invalid("gamepad"));
    }
    Ok(i)
}

fn read_bool(r: &mut Reader) -> Result<bool, WireError> {
    match r.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(WireError::Invalid("bool")),
    }
}

/// Writes a batch of events: the client time they happened (for input
/// latency) and the events. The body of `stream::Ctl::Input`.
pub fn write_batch(client_ts_us: u64, events: &[InputEvent], w: &mut Writer) -> Result<(), WireError> {
    let count = u8::try_from(events.len()).map_err(|_| WireError::Invalid("too many events"))?;
    w.u64(client_ts_us)?;
    w.u8(count)?;
    for e in events {
        e.write(w)?;
    }
    Ok(())
}

/// A validated input batch. Iterating it never fails.
#[derive(Debug, Clone, Copy)]
pub struct InputBatch<'a> {
    pub client_ts_us: u64,
    count: u8,
    events: &'a [u8],
}

impl<'a> InputBatch<'a> {
    /// Validates the whole body up front, so injection is all-or-nothing.
    pub fn decode(body: &'a [u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(body);
        let client_ts_us = r.u64()?;
        let count = r.u8()?;
        let events = r.rest();
        let mut check = Reader::new(events);
        for _ in 0..count {
            InputEvent::read(&mut check)?;
        }
        check.finish()?;
        Ok(Self {
            client_ts_us,
            count,
            events,
        })
    }

    pub fn len(&self) -> usize {
        self.count as usize
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn iter(&self) -> InputIter<'a> {
        InputIter {
            r: Reader::new(self.events),
            left: self.count,
        }
    }
}

pub struct InputIter<'a> {
    r: Reader<'a>,
    left: u8,
}

impl Iterator for InputIter<'_> {
    type Item = InputEvent;
    fn next(&mut self) -> Option<InputEvent> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        // Validated in `InputBatch::decode`.
        InputEvent::read(&mut self.r).ok()
    }
}

/// Held keys and buttons: what to release when a session ends.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct KeyState {
    keys: [u8; 64],
    buttons: u8,
}

impl Default for KeyState {
    fn default() -> Self {
        Self {
            keys: [0; 64],
            buttons: 0,
        }
    }
}

impl core::fmt::Debug for KeyState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("KeyState")
            .field(
                "keys",
                &self.pressed_keys().map(|s| s.raw()).collect::<Vec<_>>(),
            )
            .field("buttons", &self.buttons)
            .finish()
    }
}

impl KeyState {
    pub fn set_key(&mut self, sc: Scancode, down: bool) {
        let i = sc.index();
        if down {
            self.keys[i / 8] |= 1 << (i % 8);
        } else {
            self.keys[i / 8] &= !(1 << (i % 8));
        }
    }

    pub fn key(&self, sc: Scancode) -> bool {
        let i = sc.index();
        self.keys[i / 8] & (1 << (i % 8)) != 0
    }

    pub fn set_button(&mut self, b: MouseButton, down: bool) {
        if down {
            self.buttons |= b.bit();
        } else {
            self.buttons &= !b.bit();
        }
    }

    pub fn button(&self, b: MouseButton) -> bool {
        self.buttons & b.bit() != 0
    }

    /// Applies an event to this snapshot (both sides track state this way).
    pub fn apply(&mut self, e: &InputEvent) {
        match *e {
            InputEvent::Key { scancode, down } => self.set_key(scancode, down),
            InputEvent::Button { button, down } => self.set_button(button, down),
            InputEvent::MouseRel { .. }
            | InputEvent::MouseAt { .. }
            | InputEvent::Wheel { .. }
            | InputEvent::Locks { .. }
            | InputEvent::Pad { .. }
            | InputEvent::PadGone { .. } => {}
        }
    }

    pub fn pressed_keys(&self) -> impl Iterator<Item = Scancode> + '_ {
        (0..512usize).filter_map(move |i| {
            if self.keys[i / 8] & (1 << (i % 8)) == 0 {
                return None;
            }
            Some(Scancode::new((i & 0xFF) as u8, i & 0x100 != 0))
        })
    }

    pub fn pressed_buttons(&self) -> impl Iterator<Item = MouseButton> + '_ {
        MouseButton::ALL
            .into_iter()
            .filter(move |b| self.button(*b))
    }

    pub fn is_empty(&self) -> bool {
        self.buttons == 0 && self.keys.iter().all(|b| *b == 0)
    }
}
