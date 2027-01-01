//! Input injection with `SendInput`: mouse, scancode keys, wheel.
//!
//! Tracks every held key and button so they can all be released when the
//! client leaves.
//!
//! Key repeat: Windows only auto-repeats keys from real keyboard hardware,
//! never injected ones. So the injector is the keyboard's typematic: the last
//! key pressed repeats after the user's keyboard delay at the user's repeat
//! rate (Control Panel → Keyboard), until it's released or another key is
//! pressed. `repeat_due` / `fire_repeat` are driven by the engine's repeat
//! thread on a high-resolution timer.
//! While a client is connected, the pointer is set to 1:1 (speed 10 of 20,
//! "Enhance pointer precision" off) so relative counts land exactly; the
//! user's settings come back on disconnect. The change is never written to
//! the registry, so a crash can't leave it behind past a reboot.

use crate::clock;
use core::ffi::c_void;
use neutrino_proto::input::{InputEvent, KeyState, MouseButton, Scancode};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL,
    MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY, VK_CAPITAL,
    VK_NUMLOCK,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETKEYBOARDDELAY, SPI_GETKEYBOARDSPEED, SPI_GETMOUSE,
    SPI_GETMOUSESPEED, SPI_SETMOUSE, SPI_SETMOUSESPEED, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

const XBUTTON1: u32 = 1;
const XBUTTON2: u32 = 2;
/// Max events per SendInput call (an INPUT packet holds fewer than this).
const BATCH: usize = 256;

#[derive(Default)]
pub struct Injector {
    held: KeyState,
    /// The key being repeated and when its next repeat is due (QPC ticks).
    repeat: Option<(Scancode, i64)>,
    /// Typematic timing from the user's keyboard settings, in ticks.
    repeat_delay: i64,
    repeat_interval: i64,
    /// The user's pointer speed and acceleration, while 1:1 is applied.
    saved_mouse: Option<(i32, [i32; 3])>,
    /// Every mouse movement of the session, added up (wrapping).
    pub moved: (i32, i32),
    buf: Vec<INPUT>,
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key(sc: Scancode, down: bool) -> INPUT {
    let mut flags: KEYBD_EVENT_FLAGS = KEYEVENTF_SCANCODE;
    if sc.extended() {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: sc.code() as u16,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// A press of a lock key by virtual key (Num Lock's scancode alone is
/// ambiguous with Pause).
fn lock_key(vk: VIRTUAL_KEY, down: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn button(b: MouseButton, down: bool) -> INPUT {
    let (flags, data) = match (b, down) {
        (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
        (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (MouseButton::X1, true) => (MOUSEEVENTF_XDOWN, XBUTTON1),
        (MouseButton::X1, false) => (MOUSEEVENTF_XUP, XBUTTON1),
        (MouseButton::X2, true) => (MOUSEEVENTF_XDOWN, XBUTTON2),
        (MouseButton::X2, false) => (MOUSEEVENTF_XUP, XBUTTON2),
    };
    mouse(flags, 0, 0, data)
}

impl Injector {
    pub fn new() -> Self {
        let mut s = Self {
            buf: Vec::with_capacity(BATCH),
            ..Default::default()
        };
        s.load_typematic();
        s
    }

    /// Reads the keyboard delay (0..=3 → 250..1000ms) and repeat speed
    /// (0..=31 → 2.5..30 per second) the user set in Windows.
    pub fn load_typematic(&mut self) -> String {
        let none = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
        let (mut delay, mut speed) = (1u32, 31u32);
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_GETKEYBOARDDELAY,
                0,
                Some(&mut delay as *mut u32 as *mut c_void),
                none,
            );
            let _ = SystemParametersInfoW(
                SPI_GETKEYBOARDSPEED,
                0,
                Some(&mut speed as *mut u32 as *mut c_void),
                none,
            );
        }
        let delay_ms = (delay.min(3) + 1) as f64 * 250.0;
        let rate = 2.5 + speed.min(31) as f64 * (27.5 / 31.0);
        self.repeat_delay = clock::from_us(delay_ms * 1000.0);
        self.repeat_interval = clock::from_us(1e6 / rate);
        format!("keyboard: repeat after {delay_ms:.0}ms at {rate:.1}/s")
    }

    /// When the held key's next repeat is due, if one is held.
    pub fn repeat_due(&self) -> Option<i64> {
        self.repeat.map(|(_, t)| t)
    }

    /// Sends the repeat key-down if it's due, and schedules the next.
    pub fn fire_repeat(&mut self, now: i64) {
        let Some((sc, due)) = self.repeat else { return };
        if now < due {
            return;
        }
        // Stay on the original cadence; if we fell behind, restart from now.
        let next = due + self.repeat_interval;
        self.repeat = Some((
            sc,
            if next > now {
                next
            } else {
                now + self.repeat_interval
            },
        ));
        self.buf.clear();
        self.buf.push(key(sc, true));
        self.send();
    }

    /// Injects a batch with one `SendInput` call. Returns whether the repeat
    /// key changed (so the repeat thread should re-arm its timer).
    pub fn inject(&mut self, events: impl Iterator<Item = InputEvent>) -> bool {
        let before = self.repeat.map(|(k, _)| k);
        self.buf.clear();
        for e in events {
            if self.buf.len() == BATCH {
                break;
            }
            let (dx, dy) = e.movement();
            self.moved = (self.moved.0.wrapping_add(dx), self.moved.1.wrapping_add(dy));
            let input = match e {
                InputEvent::MouseRel { dx, dy } => mouse(MOUSEEVENTF_MOVE, dx as i32, dy as i32, 0),
                // In 1/65536ths of the primary screen, which is the one streamed.
                InputEvent::MouseAt { x, y } => mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE, x as i32, y as i32, 0),
                InputEvent::Button { button: b, down } => {
                    // Only real transitions: a repeated down would be a
                    // double click on Windows.
                    if self.held.button(b) == down {
                        continue;
                    }
                    self.held.set_button(b, down);
                    button(b, down)
                }
                InputEvent::Wheel { v, h } => {
                    if v != 0 {
                        self.buf
                            .push(mouse(MOUSEEVENTF_WHEEL, 0, 0, v as i32 as u32));
                    }
                    if h == 0 {
                        continue;
                    }
                    mouse(MOUSEEVENTF_HWHEEL, 0, 0, h as i32 as u32)
                }
                InputEvent::Key { scancode, down } => {
                    // Repeats are made here, not taken from the client.
                    if self.held.key(scancode) == down {
                        continue;
                    }
                    self.held.set_key(scancode, down);
                    if down {
                        self.repeat = Some((scancode, clock::ticks() + self.repeat_delay));
                    } else if self.repeat.map(|(k, _)| k) == Some(scancode) {
                        self.repeat = None;
                    }
                    key(scancode, down)
                }
                InputEvent::Locks { caps, num } => {
                    // Press each lock key whose state differs from the client's.
                    for (vk, want) in [(VK_CAPITAL, caps), (VK_NUMLOCK, num)] {
                        let on = unsafe { GetKeyState(vk.0 as i32) } & 1 != 0;
                        if on != want && self.buf.len() + 2 <= BATCH {
                            self.buf.push(lock_key(vk, true));
                            self.buf.push(lock_key(vk, false));
                        }
                    }
                    continue;
                }
                // Not keyboard or mouse input: `pad` has these.
                InputEvent::Pad { .. } | InputEvent::PadGone { .. } => continue,
            };
            self.buf.push(input);
        }
        self.send();
        self.repeat.map(|(k, _)| k) != before || self.repeat.is_some() && before.is_none()
    }

    /// One SendInput call. If Windows refuses (the input desktop switched,
    /// e.g. to a UAC prompt), this thread follows it and sends the rest.
    fn send(&mut self) -> u32 {
        if self.buf.is_empty() {
            return 0;
        }
        let size = core::mem::size_of::<INPUT>() as i32;
        let n = unsafe { SendInput(&self.buf, size) };
        if (n as usize) < self.buf.len() && crate::desktop::attach_input().is_ok() {
            return n + unsafe { SendInput(&self.buf[n as usize..], size) };
        }
        n
    }

    /// Releases anything held here that the client says isn't held.
    /// Never presses: a lost key-down is better than a phantom one.
    pub fn reconcile(&mut self, client: &KeyState) {
        self.buf.clear();
        let keys: Vec<Scancode> = self
            .held
            .pressed_keys()
            .filter(|k| !client.key(*k))
            .collect();
        for k in keys {
            self.held.set_key(k, false);
            if self.repeat.map(|(r, _)| r) == Some(k) {
                self.repeat = None;
            }
            self.buf.push(key(k, false));
        }
        let buttons: Vec<MouseButton> = self
            .held
            .pressed_buttons()
            .filter(|b| !client.button(*b))
            .collect();
        for b in buttons {
            self.held.set_button(b, false);
            self.buf.push(button(b, false));
        }
        self.send();
    }

    /// Releases every held key and button.
    /// Win+M: minimizes every window.
    pub fn minimize_all(&mut self) {
        let (win, m) = (Scancode::new(0x5B, true), Scancode::new(0x32, false));
        self.buf.clear();
        self.buf.extend([key(win, true), key(m, true), key(m, false), key(win, false)]);
        self.send();
    }

    pub fn release_all(&mut self) {
        self.reconcile(&KeyState::default());
    }

    /// Pointer speed 10/20 and no acceleration, so a relative count of N
    /// moves the cursor exactly N pixels. Returns a log line.
    pub fn apply_one_to_one(&mut self) -> crate::Result<String> {
        if self.saved_mouse.is_some() {
            return Ok("mouse: 1:1 already applied".into());
        }
        let mut speed = 0i32;
        let mut accel = [0i32; 3];
        let none = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETMOUSESPEED,
                0,
                Some(&mut speed as *mut i32 as *mut c_void),
                none,
            )
            .is_ok()
                && SystemParametersInfoW(
                    SPI_GETMOUSE,
                    0,
                    Some(accel.as_mut_ptr() as *mut c_void),
                    none,
                )
                .is_ok()
        };
        if !ok {
            return Err(crate::Error(
                "reading the pointer speed and acceleration failed".into(),
            ));
        }
        let mut flat = [0i32; 3];
        let set = unsafe {
            SystemParametersInfoW(SPI_SETMOUSESPEED, 0, Some(10usize as *mut c_void), none).is_ok()
                && SystemParametersInfoW(
                    SPI_SETMOUSE,
                    0,
                    Some(flat.as_mut_ptr() as *mut c_void),
                    none,
                )
                .is_ok()
        };
        self.saved_mouse = Some((speed, accel));
        if !set {
            self.restore_mouse();
            return Err(crate::Error("setting the pointer to 1:1 failed".into()));
        }
        Ok(format!(
            "mouse: 1:1 (was speed {speed}, acceleration {})",
            if accel[2] != 0 { "on" } else { "off" }
        ))
    }

    /// Puts the user's pointer settings back.
    pub fn restore_mouse(&mut self) {
        let Some((speed, mut accel)) = self.saved_mouse.take() else {
            return;
        };
        let none = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_SETMOUSESPEED,
                0,
                Some(speed as usize as *mut c_void),
                none,
            );
            let _ = SystemParametersInfoW(
                SPI_SETMOUSE,
                0,
                Some(accel.as_mut_ptr() as *mut c_void),
                none,
            );
        }
    }
}

// INPUT holds no pointers we keep; the injector lives behind a Mutex.
unsafe impl Send for Injector {}
