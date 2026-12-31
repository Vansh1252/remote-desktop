//! Remote input: the viewer's input messages (parsed once, in `route`) -> enigo.
use std::collections::HashSet;

#[cfg(windows)]
use enigo::Key;
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Keyboard, Mouse, Settings};
use serde::Deserialize;

#[derive(Deserialize, Debug, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(crate) enum Msg {
    Move {
        x: f64,
        y: f64,
    },
    Btn {
        b: u8,
        down: bool,
    },
    Wheel {
        dx: f64,
        dy: f64,
    },
    Key {
        code: String,
        down: bool,
    },
    /// Typed text (a phone's keyboard has no key codes), whatever the keyboard layout here.
    Text {
        text: String,
    },
    ReleaseAll,
}

/// How one physical key gets injected on Windows. Linux and macOS number their keys differently: `x_keycode`, `mac_keycode`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum PhysKey {
    /// Set-1 scan code via `raw()`: layout independent, i.e. true physical key.
    Scan(u16),
    /// Virtual key via `Key::Other`. Used for E0-extended and numpad keys because enigo 0.6.1's
    /// `raw()` derives the extended flag from MapVirtualKey: E0 keys (and its `EXT` 0xFF00 prefix)
    /// lose the flag, and numpad scan codes (0x47..0x53 map to VK_LEFT etc.) wrongly gain it.
    Vk(u32),
}
use PhysKey::{Scan, Vk};

/// W3C `KeyboardEvent.code` -> Windows key. Values are Windows-specific.
fn phys_key(code: &str) -> Option<PhysKey> {
    Some(match code {
        "Escape" => Scan(0x01),
        "Digit1" => Scan(0x02),
        "Digit2" => Scan(0x03),
        "Digit3" => Scan(0x04),
        "Digit4" => Scan(0x05),
        "Digit5" => Scan(0x06),
        "Digit6" => Scan(0x07),
        "Digit7" => Scan(0x08),
        "Digit8" => Scan(0x09),
        "Digit9" => Scan(0x0A),
        "Digit0" => Scan(0x0B),
        "Minus" => Scan(0x0C),
        "Equal" => Scan(0x0D),
        "Backspace" => Scan(0x0E),
        "Tab" => Scan(0x0F),
        "KeyQ" => Scan(0x10),
        "KeyW" => Scan(0x11),
        "KeyE" => Scan(0x12),
        "KeyR" => Scan(0x13),
        "KeyT" => Scan(0x14),
        "KeyY" => Scan(0x15),
        "KeyU" => Scan(0x16),
        "KeyI" => Scan(0x17),
        "KeyO" => Scan(0x18),
        "KeyP" => Scan(0x19),
        "BracketLeft" => Scan(0x1A),
        "BracketRight" => Scan(0x1B),
        "Enter" => Scan(0x1C),
        "ControlLeft" => Scan(0x1D),
        "KeyA" => Scan(0x1E),
        "KeyS" => Scan(0x1F),
        "KeyD" => Scan(0x20),
        "KeyF" => Scan(0x21),
        "KeyG" => Scan(0x22),
        "KeyH" => Scan(0x23),
        "KeyJ" => Scan(0x24),
        "KeyK" => Scan(0x25),
        "KeyL" => Scan(0x26),
        "Semicolon" => Scan(0x27),
        "Quote" => Scan(0x28),
        "Backquote" => Scan(0x29),
        "ShiftLeft" => Scan(0x2A),
        "Backslash" => Scan(0x2B),
        "KeyZ" => Scan(0x2C),
        "KeyX" => Scan(0x2D),
        "KeyC" => Scan(0x2E),
        "KeyV" => Scan(0x2F),
        "KeyB" => Scan(0x30),
        "KeyN" => Scan(0x31),
        "KeyM" => Scan(0x32),
        "Comma" => Scan(0x33),
        "Period" => Scan(0x34),
        "Slash" => Scan(0x35),
        "ShiftRight" => Scan(0x36),
        "AltLeft" => Scan(0x38),
        "Space" => Scan(0x39),
        "CapsLock" => Scan(0x3A),
        "F1" => Scan(0x3B),
        "F2" => Scan(0x3C),
        "F3" => Scan(0x3D),
        "F4" => Scan(0x3E),
        "F5" => Scan(0x3F),
        "F6" => Scan(0x40),
        "F7" => Scan(0x41),
        "F8" => Scan(0x42),
        "F9" => Scan(0x43),
        "F10" => Scan(0x44),
        "IntlBackslash" => Scan(0x56),
        "F11" => Scan(0x57),
        "F12" => Scan(0x58),
        // E0-extended keys: virtual keys (enigo sets the extended flag for these VKs itself).
        "ControlRight" => Vk(0xA3),
        "AltRight" => Vk(0xA5),
        "MetaLeft" => Vk(0x5B),
        "MetaRight" => Vk(0x5C),
        "ContextMenu" => Vk(0x5D),
        "PrintScreen" => Vk(0x2C),
        "Insert" => Vk(0x2D),
        "Delete" => Vk(0x2E),
        "Home" => Vk(0x24),
        "End" => Vk(0x23),
        "PageUp" => Vk(0x21),
        "PageDown" => Vk(0x22),
        "ArrowLeft" => Vk(0x25),
        "ArrowUp" => Vk(0x26),
        "ArrowRight" => Vk(0x27),
        "ArrowDown" => Vk(0x28),
        // Numpad: virtual keys. ponytail: digits are always digits (host NumLock ignored) and
        // NumpadEnter is plain Enter; send raw SendInput ourselves if nav-on-numpad ever matters.
        "NumLock" => Vk(0x90),
        "Numpad0" => Vk(0x60),
        "Numpad1" => Vk(0x61),
        "Numpad2" => Vk(0x62),
        "Numpad3" => Vk(0x63),
        "Numpad4" => Vk(0x64),
        "Numpad5" => Vk(0x65),
        "Numpad6" => Vk(0x66),
        "Numpad7" => Vk(0x67),
        "Numpad8" => Vk(0x68),
        "Numpad9" => Vk(0x69),
        "NumpadMultiply" => Vk(0x6A),
        "NumpadAdd" => Vk(0x6B),
        "NumpadSubtract" => Vk(0x6D),
        "NumpadDecimal" => Vk(0x6E),
        "NumpadDivide" => Vk(0x6F),
        "NumpadEnter" => Vk(0x0D),
        _ => return None,
    })
}

/// The X11 keycode of a key: Linux's own number (linux/input-event-codes.h) + 8. Linux took its numbers for the
/// main block from the scan codes; only the extended and numpad keys have others.
#[cfg(any(test, target_os = "linux"))]
fn x_keycode(k: PhysKey) -> u16 {
    8 + match k {
        Scan(s) => s,
        Vk(v) => match v {
            0x0D => 96, // NumpadEnter
            0x21 => 104,
            0x22 => 109,
            0x23 => 107,
            0x24 => 102,
            0x25 => 105,
            0x26 => 103,
            0x27 => 106,
            0x28 => 108,
            0x2C => 99,
            0x2D => 110,
            0x2E => 111,
            0x5B => 125,
            0x5C => 126,
            0x5D => 127,
            0x60 => 82, // Numpad0; then the three rows of three
            0x61..=0x63 => 79 + (v - 0x61) as u16,
            0x64..=0x66 => 75 + (v - 0x64) as u16,
            0x67..=0x69 => 71 + (v - 0x67) as u16,
            0x6A => 55,
            0x6B => 78,
            0x6D => 74,
            0x6E => 83,
            0x6F => 98,
            0x90 => 69,
            0xA3 => 97,
            0xA5 => 100,
            _ => 0, // KEY_RESERVED: nothing. Every key of `phys_key` is above (see the test).
        },
    }
}

/// The same key on a Mac (kVK_* in HIToolbox/Events.h), by scan code: 0xFF is a key Macs don't have.
/// Windows is Command, Alt is Option.
#[cfg(any(test, target_os = "macos"))]
fn mac_keycode(k: PhysKey) -> Option<u16> {
    #[rustfmt::skip]
    const SCAN: [u8; 0x59] = [
        0xFF, 0x35, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19, 0x1D, 0x1B, 0x18, 0x33, 0x30, // Escape 1..0 - = Backspace Tab
        0x0C, 0x0D, 0x0E, 0x0F, 0x11, 0x10, 0x20, 0x22, 0x1F, 0x23, 0x21, 0x1E, 0x24, 0x3B, 0x00, 0x01, // Q..P [ ] Enter Ctrl A S
        0x02, 0x03, 0x05, 0x04, 0x26, 0x28, 0x25, 0x29, 0x27, 0x32, 0x38, 0x2A, 0x06, 0x07, 0x08, 0x09, // D..L ; ' ` Shift \\ Z X C V
        0x0B, 0x2D, 0x2E, 0x2B, 0x2F, 0x2C, 0x3C, 0xFF, 0x3A, 0x31, 0x39, 0x7A, 0x78, 0x63, 0x76, 0x60, // B N M , . / Shift - Alt Space Caps F1..F5
        0x61, 0x62, 0x64, 0x65, 0x6D, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, // F6..F10
        0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x0A, 0x67, 0x6F, // IntlBackslash F11 F12
    ];
    let code = match k {
        Scan(s) => *SCAN.get(usize::from(s))?,
        Vk(v) => match v {
            0x0D => 0x4C, // NumpadEnter
            0x21 => 0x74,
            0x22 => 0x79,
            0x23 => 0x77,
            0x24 => 0x73,
            0x25 => 0x7B,
            0x26 => 0x7E,
            0x27 => 0x7C,
            0x28 => 0x7D,
            0x2C => 0x69, // PrintScreen: F13, which is there on Mac keyboards
            0x2D => 0x72, // Insert: Help, likewise
            0x2E => 0x75,
            0x5B => 0x37,
            0x5C => 0x36,
            0x5D => 0x6E,
            0x60..=0x67 => 0x52 + (v - 0x60) as u8, // Numpad0..7
            0x68 => 0x5B,
            0x69 => 0x5C,
            0x6A => 0x43,
            0x6B => 0x45,
            0x6D => 0x4E,
            0x6E => 0x41,
            0x6F => 0x4B,
            0x90 => 0x47, // NumLock: Clear, likewise
            0xA3 => 0x3E,
            0xA5 => 0x3D,
            _ => 0xFF,
        },
    };
    (code != 0xFF).then(|| code.into())
}

/// Normalized [0,1] -> pixel in [0, size-1]. NaN -> 0.
fn to_px(norm: f64, size: i32) -> i32 {
    (norm.clamp(0.0, 1.0) * f64::from(size - 1)).round() as i32
}

/// The streamed monitor in virtual-desktop pixels (physical: the process is per-monitor DPI aware,
/// which makes xcap's DEVMODE rect, GetCursorPos and SendInput all agree). On a Mac everything is in points.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

fn dir(down: bool) -> Direction {
    if down { Direction::Press } else { Direction::Release }
}

/// Notches (fractions allowed) -> 1/120ths of a notch, Windows' WHEEL_DELTA unit. Clamped so a hostile
/// value can't overflow; NaN -> 0.
fn wheel_units(notches: f64) -> i32 {
    (notches.clamp(-50.0, 50.0) * 120.0).round() as i32
}

/// Scrolls `units` 120ths of a notch; positive = down / right, like the browser's deltas.
/// Windows takes partial notches (that's how precision touchpads scroll smoothly) but enigo only sends
/// whole ones, so on Windows this is our own SendInput. Macs scroll by pixels. On Linux `rest` saves them up until
/// they make one.
fn scroll(enigo: &mut dyn Desktop, rest: &mut i32, units: i32, axis: Axis) -> enigo::InputResult<()> {
    if units == 0 {
        return Ok(());
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
        let _ = (enigo, rest);
        // Windows' vertical wheel is positive = up.
        let (dw_flags, data) = match axis {
            Axis::Vertical => (MOUSEEVENTF_WHEEL, -units),
            Axis::Horizontal => (MOUSEEVENTF_HWHEEL, units),
        };
        let mi = MOUSEINPUT { dx: 0, dy: 0, mouseData: data as u32, dwFlags: dw_flags, time: 0, dwExtraInfo: 0 };
        let input = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } };
        // SAFETY: one valid INPUT and its size, as SendInput requires.
        let sent = unsafe { SendInput(1, &raw const input, size_of::<INPUT>() as i32) };
        if sent == 1 { Ok(()) } else { Err(enigo::InputError::Simulate("SendInput refused the wheel event")) }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = rest;
        enigo.smooth_scroll(units, axis) // a browser's notch is 100 to 120 pixels, so units are pixels
    }
    #[cfg(target_os = "linux")]
    {
        let n = whole_notches(rest, units);
        if n == 0 { Ok(()) } else { enigo.scroll(n, axis) }
    }
}

/// The whole notches in `rest` + `units`; what is left stays in `rest`. Turning back starts from nothing.
#[cfg(any(test, target_os = "linux"))]
fn whole_notches(rest: &mut i32, units: i32) -> i32 {
    if rest.signum() == -units.signum() {
        *rest = 0;
    }
    *rest += units;
    let n = *rest / 120;
    *rest %= 120;
    n
}

/// `hwnd` is one of our own windows, or inside one (the webview's content belongs to another process).
#[cfg(windows)]
fn own_window(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, GetWindowThreadProcessId};
    let mut pid = 0;
    // SAFETY: both take any handle, null and stale ones included; pid stays 0 (nobody's) then.
    unsafe { GetWindowThreadProcessId(GetAncestor(hwnd, GA_ROOT), &mut pid) };
    pid == std::process::id()
}

/// What moves this PC's mouse and keyboard: enigo, or the portal on Wayland.
pub(crate) trait Desktop: Mouse + Keyboard {}
impl<T: Mouse + Keyboard> Desktop for T {}

pub(crate) fn desktop() -> Result<Box<dyn Desktop>, String> {
    #[cfg(target_os = "linux")]
    if crate::linux::wayland() {
        return Ok(Box::new(crate::portal::current().ok_or("the screen isn't shared")?));
    }
    Ok(Box::new(Enigo::new(&Settings::default()).map_err(|e| e.to_string())?))
}

pub struct Injector {
    enigo: Box<dyn Desktop>,
    /// Where the last move went. The real pointer may get there a moment later.
    at: (i32, i32),
    keys: HashSet<PhysKey>,
    buttons: HashSet<Button>,
    /// 120ths of a notch not scrolled yet, down and right (`scroll`).
    wheel: [i32; 2],
}

impl Injector {
    pub fn new() -> Result<Self, String> {
        Ok(Self { enigo: desktop()?, at: (0, 0), keys: HashSet::new(), buttons: HashSet::new(), wheel: [0; 2] })
    }

    /// `msg` presses a button or key on RemoteDesk itself: its window, or its tray menu. Releases always pass.
    /// shortcut: a hurdle, not a wall. Whoever controls the desktop can start a program that clicks for them;
    /// a real limit needs a Windows sign-in before settings change.
    pub(crate) fn on_own_window(&self, msg: &Msg) -> bool {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::POINT;
            use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow, WindowFromPoint};
            match msg {
                Msg::Btn { down: true, .. } => {
                    let sent = POINT { x: self.at.0, y: self.at.1 };
                    let mut real = sent;
                    // SAFETY: `real` is a valid POINT to write to; on failure it stays `sent`.
                    unsafe { GetCursorPos(&mut real) };
                    // SAFETY: takes any point; null when there is no window.
                    [sent, real].into_iter().any(|p| own_window(unsafe { WindowFromPoint(p) }))
                }
                // SAFETY: no arguments; null when no window has the focus.
                Msg::Key { down: true, .. } | Msg::Text { .. } => own_window(unsafe { GetForegroundWindow() }),
                _ => false,
            }
        }
        #[cfg(target_os = "linux")]
        match msg {
            Msg::Btn { down: true, .. } if crate::linux::wayland() => {
                crate::x11::own_under_pointer_at(&[self.at, self.enigo.location().unwrap_or(self.at)])
            }
            Msg::Btn { down: true, .. } => crate::x11::own_under_pointer(),
            Msg::Key { down: true, .. } | Msg::Text { .. } => crate::x11::own_focused(),
            _ => false,
        }
        #[cfg(target_os = "macos")]
        match msg {
            Msg::Btn { down: true, .. } => {
                crate::mac::own_at(self.at) || self.enigo.location().is_ok_and(crate::mac::own_at)
            }
            Msg::Key { down: true, .. } | Msg::Text { .. } => crate::mac::own_focused(),
            _ => false,
        }
    }

    pub(crate) fn handle(&mut self, msg: &Msg, rect: Rect) {
        let res = match *msg {
            // ponytail: enigo's Abs move normalizes against the primary monitor without
            // MOUSEEVENTF_VIRTUALDESK and relies on Windows extrapolating past 0..65535 for other
            // monitors (enigo's own relative moves rely on the same); call SetCursorPos if a
            // multi-monitor layout ever lands the pointer a pixel or two off.
            Msg::Move { x, y } => {
                self.at = (rect.x + to_px(x, rect.w), rect.y + to_px(y, rect.h));
                self.enigo.move_mouse(self.at.0, self.at.1, Coordinate::Abs)
            }
            Msg::Btn { b, down } => {
                let btn = match b {
                    0 => Button::Left,
                    1 => Button::Middle,
                    2 => Button::Right,
                    _ => return log::warn!("input: unknown button {b}"),
                };
                if down {
                    self.buttons.insert(btn)
                } else {
                    self.buttons.remove(&btn)
                };
                #[cfg(target_os = "macos")]
                self.arrive();
                self.enigo.button(btn, dir(down))
            }
            Msg::Wheel { dx, dy } => {
                let (enigo, [down, right]) = (&mut *self.enigo, &mut self.wheel);
                scroll(enigo, down, wheel_units(dy), Axis::Vertical)
                    .and_then(|()| scroll(enigo, right, wheel_units(dx), Axis::Horizontal))
            }
            Msg::Key { ref code, down } => {
                let Some(k) = phys_key(code) else {
                    return log::warn!("input: unmapped key code {code:?}");
                };
                if down {
                    self.keys.insert(k)
                } else {
                    self.keys.remove(&k)
                };
                self.key(k, dir(down))
            }
            // Enter, Tab and Backspace come as keys: no control characters here.
            Msg::Text { ref text } => self.enigo.text(&text.replace(char::is_control, "")),
            Msg::ReleaseAll => return self.release_all(),
        };
        if let Err(e) = res {
            // Not what was typed: it may be a password.
            let what = if let Msg::Text { .. } = msg { "text".into() } else { format!("{msg:?}") };
            log::warn!("input: injection failed for {what}: {e}");
        }
    }

    /// macOS moves the pointer a moment after it was told to, and enigo clicks where the pointer is: wait for it,
    /// but not for long, because the Mac's own mouse may have moved it since.
    #[cfg(target_os = "macos")]
    fn arrive(&self) {
        for _ in 0..10 {
            match self.enigo.location() {
                Ok((x, y)) if (x - self.at.0).abs() > 1 || (y - self.at.1).abs() > 1 => {
                    std::thread::sleep(std::time::Duration::from_millis(2))
                }
                _ => break,
            }
        }
    }

    pub fn release_all(&mut self) {
        for k in std::mem::take(&mut self.keys) {
            if let Err(e) = self.key(k, Direction::Release) {
                log::warn!("input: release {k:?} failed: {e}");
            }
        }
        for b in std::mem::take(&mut self.buttons) {
            if let Err(e) = self.enigo.button(b, Direction::Release) {
                log::warn!("input: release {b:?} failed: {e}");
            }
        }
    }

    fn key(&mut self, k: PhysKey, d: Direction) -> enigo::InputResult<()> {
        #[cfg(target_os = "linux")]
        return self.enigo.raw(x_keycode(k), d);
        #[cfg(target_os = "macos")]
        return mac_keycode(k).map_or(Ok(()), |c| self.enigo.raw(c, d));
        #[cfg(windows)]
        match k {
            Scan(s) => self.enigo.raw(s, d),
            Vk(v) => self.enigo.key(Key::Other(v), d),
        }
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.release_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_TABLE: &str = include_str!("input.rs");

    /// A hidden window of ours and a child inside it are ours; the desktop's isn't.
    #[cfg(windows)]
    #[test]
    fn own_windows() {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, GetDesktopWindow, WS_CHILD};
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let make = |style, parent| {
            // SAFETY: a standard class, NUL-terminated; every other argument may be null. Never shown.
            unsafe {
                CreateWindowExW(0, class.as_ptr(), null(), style, 0, 0, 9, 9, parent, null_mut(), null_mut(), null())
            }
        };
        let top = make(0, null_mut());
        let child = make(WS_CHILD, top);
        assert!(!top.is_null() && !child.is_null());
        assert!(own_window(top) && own_window(child));
        assert!(!own_window(unsafe { GetDesktopWindow() }) && !own_window(null_mut()));
        unsafe { DestroyWindow(top) };
    }

    #[test]
    fn mapping_and_math() {
        assert_eq!(phys_key("KeyA"), Some(Scan(0x1E)));
        assert_eq!(phys_key("ArrowLeft"), Some(Vk(0x25)));
        assert_eq!(phys_key("Numpad4"), Some(Vk(0x64)));
        assert_eq!(phys_key("Bogus"), None);
        // The same keys on Linux, as `xev` prints them.
        let x = |code| x_keycode(phys_key(code).unwrap());
        assert_eq!(["Escape", "KeyA", "F10", "F12", "IntlBackslash"].map(x), [9, 38, 76, 96, 94]);
        assert_eq!(["ArrowUp", "ArrowLeft", "ArrowRight", "ArrowDown"].map(x), [111, 113, 114, 116]);
        assert_eq!(["Numpad7", "Numpad5", "Numpad3", "Numpad0", "NumpadEnter"].map(x), [79, 84, 89, 90, 104]);
        for vk in (0..=0xFF).filter(|v| KEY_TABLE.contains(&format!("=> Vk({v:#04X})"))) {
            assert_ne!(x_keycode(Vk(vk)), 8, "{vk:#x} has no Linux key");
            assert!(mac_keycode(Vk(vk)).is_some(), "{vk:#x} has no Mac key");
        }
        // And on a Mac. Every key has its own.
        let m = |code| mac_keycode(phys_key(code).unwrap()).unwrap();
        assert_eq!(
            ["KeyA", "KeyL", "Semicolon", "KeyZ", "Slash", "Digit0"].map(m),
            [0x00, 0x25, 0x29, 0x06, 0x2C, 0x1D]
        );
        assert_eq!(
            ["ShiftRight", "Space", "F1", "F5", "F12", "IntlBackslash"].map(m),
            [0x3C, 0x31, 0x7A, 0x60, 0x6F, 0x0A]
        );
        assert_eq!(["MetaLeft", "AltLeft", "Numpad7", "Numpad8"].map(m), [0x37, 0x3A, 0x59, 0x5B]);
        let scans = (0..=0xFF).filter(|s| KEY_TABLE.contains(&format!("=> Scan({s:#04X})"))).map(Scan);
        let vks = (0..=0xFF).filter(|v| KEY_TABLE.contains(&format!("=> Vk({v:#04X})"))).map(Vk);
        let all: Vec<_> = scans.chain(vks).map(|k| mac_keycode(k).unwrap_or_else(|| panic!("{k:?}"))).collect();
        assert_eq!((all.len(), all.iter().collect::<HashSet<_>>().len()), (103, 103));
        assert_eq!(to_px(0.0, 1920), 0);
        assert_eq!(to_px(1.0, 1920), 1919);
        assert_eq!(to_px(0.5, 1921), 960);
        assert_eq!(to_px(7.0, 1080), 1079);
        assert_eq!(to_px(-1.0, 1080), 0);
        assert_eq!(to_px(f64::NAN, 1080), 0);
        let m: Msg = serde_json::from_str(r#"{"t":"release_all"}"#).unwrap();
        assert_eq!(m, Msg::ReleaseAll);
        let m: Msg = serde_json::from_str(r#"{"t":"wheel","dx":0,"dy":-3}"#).unwrap();
        assert_eq!(m, Msg::Wheel { dx: 0.0, dy: -3.0 });
        // Touchpad-sized fractions survive; garbage can't overflow.
        assert_eq!(wheel_units(0.25), 30);
        assert_eq!(wheel_units(-1.0), -120);
        assert_eq!(wheel_units(1e12), 6000);
        assert_eq!(wheel_units(f64::NAN), 0);
        // Four quarter notches make one; turning back drops what was saved up.
        let mut rest = 0;
        assert_eq!([30, 30, 30, 30, 30, -120, 250].map(|u| whole_notches(&mut rest, u)), [0, 0, 0, 1, 0, -1, 2]);
        assert_eq!(rest, 10);
    }
}
