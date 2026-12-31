//! Linux: which of the two screen systems runs this desktop. Wayland (what GNOME and KDE Plasma start by
//! default) lets no program see the screen or type unless the user allows it: portal.rs. X11 just does: x11.rs.

use std::time::Duration;

use crate::capture::{Frame, MonitorInfo};
use crate::input::Rect;
use crate::{portal, x11};

pub(crate) fn wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

pub(crate) fn monitors() -> Vec<MonitorInfo> {
    if wayland() { portal::monitors() } else { x11::monitors() }
}

pub(crate) fn cursor_shape() -> &'static str {
    // shortcut: a Wayland desktop sends the pointer as an image, not a name; compare images if shapes are missed.
    if wayland() { "default" } else { x11::cursor_shape() }
}

/// One monitor being captured.
pub(crate) enum Screen {
    X11(Box<x11::Screen>),
    Portal(portal::Screen),
}

impl Screen {
    /// Starts capturing monitor `mi`, or the first one if there is none by that number, at up to `fps`.
    pub(crate) fn open(mi: usize, fps: u32) -> Result<(Screen, Rect, Frame), String> {
        Ok(if wayland() {
            let (s, r, f) = portal::Screen::open(mi, fps)?;
            (Screen::Portal(s), r, f)
        } else {
            let (s, r, f) = x11::Screen::open(mi, fps)?;
            (Screen::X11(Box::new(s)), r, f)
        })
    }

    /// Waits up to `wait` for the picture to change; true if `frame` now holds a new one.
    pub(crate) fn next(&mut self, frame: &mut Frame, wait: Duration) -> Result<bool, String> {
        match self {
            Screen::X11(s) => s.next(frame, wait),
            Screen::Portal(s) => s.next(frame, wait),
        }
    }
}
