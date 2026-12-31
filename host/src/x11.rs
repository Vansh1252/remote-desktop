//! Linux with an X server (an "Xorg" session): screen capture, and what the pointer looks like and is over.
//! Mouse and keyboard go through enigo. Wayland desktops: portal.rs.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, ImageFormat, ImageOrder, Window};
use x11rb::rust_connection::RustConnection;

use crate::capture::{Frame, MonitorInfo};
use crate::input::Rect;

/// How often to look for changes, and how long between looks when the server reported none (a driver
/// that draws without telling still updates once a second).
const POLL: Duration = Duration::from_millis(3);
const LOOK_ANYWAY: Duration = Duration::from_secs(1);

type Res<T> = Result<T, Box<dyn std::error::Error>>;

pub(crate) struct X {
    conn: RustConnection,
    root: Window,
}

/// One connection for the quick questions (`Screen` has its own: it waits for events). None without an X server.
fn x() -> Option<&'static X> {
    static CONN: OnceLock<Option<X>> = OnceLock::new();
    CONN.get_or_init(|| X::open().inspect_err(|e| log::warn!("X11: {e}")).ok()).as_ref()
}

impl X {
    fn open() -> Res<X> {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;
        // Each extension must hear our version before anything else.
        conn.xfixes_query_version(5, 0)?.reply()?;
        conn.randr_query_version(1, 5)?.reply()?;
        Ok(X { conn, root })
    }

    /// Name, place and whether it is the primary, for each monitor.
    fn monitors(&self) -> Res<Vec<(String, Rect, bool)>> {
        let list = self.conn.randr_get_monitors(self.root, true)?.reply()?.monitors;
        let mut out = Vec::with_capacity(list.len());
        for m in list {
            let name = String::from_utf8_lossy(&self.conn.get_atom_name(m.name)?.reply()?.name).into_owned();
            let r = Rect { x: m.x.into(), y: m.y.into(), w: m.width.into(), h: m.height.into() };
            out.push((name, r, m.primary));
        }
        Ok(out)
    }

    fn cardinal(&self, win: Window, name: &str, kind: AtomEnum) -> Res<Option<u32>> {
        let atom = self.conn.intern_atom(true, name.as_bytes())?.reply()?.atom;
        Ok(self.conn.get_property(false, win, atom, kind, 0, 1)?.reply()?.value32().and_then(|mut v| v.next()))
    }

    fn pointer(&self) -> Res<(i32, i32)> {
        let p = self.conn.query_pointer(self.root)?.reply()?;
        Ok((p.root_x.into(), p.root_y.into()))
    }

    /// The window under the pointer belongs to this process. Windows sit inside a frame the window
    /// manager made, so every level down to the pointer counts.
    fn own_under_pointer(&self) -> Res<bool> {
        let mut win = self.root;
        loop {
            win = self.conn.query_pointer(win)?.reply()?.child;
            if win == x11rb::NONE {
                return Ok(false);
            }
            if self.cardinal(win, "_NET_WM_PID", AtomEnum::CARDINAL)? == Some(std::process::id()) {
                return Ok(true);
            }
        }
    }

    fn own_focused(&self) -> Res<bool> {
        let mut win = self.conn.get_input_focus()?.reply()?.focus;
        // 0 = nothing has the focus, 1 = whatever the pointer is over.
        while win > 1 && win != self.root {
            if self.cardinal(win, "_NET_WM_PID", AtomEnum::CARDINAL)? == Some(std::process::id()) {
                return Ok(true);
            }
            win = self.conn.query_tree(win)?.reply()?.parent;
        }
        if win == 1 { self.own_under_pointer() } else { Ok(false) }
    }

    fn cursor_name(&self) -> Res<String> {
        Ok(String::from_utf8_lossy(&self.conn.xfixes_get_cursor_image_and_name()?.reply()?.name).into_owned())
    }
}

/// Our own window is under the pointer. A window closing while we look is an error here, and then it isn't ours.
pub(crate) fn own_under_pointer() -> bool {
    x().is_some_and(|x| x.own_under_pointer().unwrap_or(false))
}

/// The same on a Wayland desktop, which answers through Xwayland and only for X11 windows: the app asks for one
/// (`GDK_BACKEND`, apps/desktop/src-tauri/src/lib.rs). Once the pointer is on another window, Xwayland goes on
/// saying where it left the last X11 one, so its answer counts only if it is at one of `places`, where the pointer
/// was put or seen. It hears of a move a moment later, hence the wait.
pub(crate) fn own_under_pointer_at(places: &[(i32, i32)]) -> bool {
    let Some(x) = x() else { return false };
    let deadline = Instant::now() + Duration::from_millis(40);
    loop {
        if x.pointer().is_ok_and(|p| places.iter().any(|&at| same_spot(p, at))) {
            return own_under_pointer();
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(POLL);
    }
}

/// Xwayland's `p` is the desktop's `at`. Its pixels may be smaller: up to 4 on a scaled monitor for one of the desktop's.
fn same_spot(p: (i32, i32), at: (i32, i32)) -> bool {
    let (px, py, ax, ay) = (f64::from(p.0), f64::from(p.1), f64::from(at.0), f64::from(at.1));
    let k = ((px + py) / (ax + ay).max(1.0)).clamp(1.0, 4.0);
    (px - ax * k).abs() <= 2.0 * k && (py - ay * k).abs() <= 2.0 * k
}

/// Our own window has the keyboard (on Wayland: see `own_under_pointer`).
pub(crate) fn own_focused() -> bool {
    x().is_some_and(|x| x.own_focused().unwrap_or(false))
}

pub(crate) fn monitors() -> Vec<MonitorInfo> {
    let all = x().and_then(|x| x.monitors().ok()).unwrap_or_default();
    let info = |(i, (name, r, primary)): (usize, (String, Rect, bool))| MonitorInfo {
        i,
        name,
        w: r.w as u32,
        h: r.h as u32,
        primary,
    };
    all.into_iter().enumerate().map(info).collect()
}

/// The pointer's shape as a CSS cursor name. Cursor themes name theirs after CSS or the old X cursor font.
pub(crate) fn cursor_shape() -> &'static str {
    let name = x().and_then(|x| x.cursor_name().ok()).unwrap_or_default();
    match name.as_str() {
        "text" | "xterm" | "ibeam" => "text",
        "pointer" | "hand" | "hand1" | "hand2" | "pointing_hand" => "pointer",
        "wait" | "watch" => "wait",
        "progress" | "left_ptr_watch" | "half-busy" => "progress",
        "crosshair" | "cross" | "tcross" => "crosshair",
        "not-allowed" | "no-drop" | "crossed_circle" | "forbidden" => "not-allowed",
        "help" | "question_arrow" | "whats_this" => "help",
        "move" | "all-scroll" | "fleur" | "size_all" => "move",
        "ew-resize" | "e-resize" | "w-resize" | "col-resize" | "sb_h_double_arrow" | "left_side" | "right_side" => {
            "ew-resize"
        }
        "ns-resize" | "n-resize" | "s-resize" | "row-resize" | "sb_v_double_arrow" | "top_side" | "bottom_side" => {
            "ns-resize"
        }
        "nwse-resize" | "nw-resize" | "se-resize" | "top_left_corner" | "bottom_right_corner" => "nwse-resize",
        "nesw-resize" | "ne-resize" | "sw-resize" | "top_right_corner" | "bottom_left_corner" => "nesw-resize",
        _ => "default",
    }
}

/// One monitor being captured.
pub(crate) struct Screen {
    x: X,
    mi: usize,
    rect: Rect,
    damage: damage::Damage,
    every: Duration,
    /// When the last picture was taken.
    at: Instant,
    /// Something was drawn since.
    dirty: bool,
}

impl Screen {
    /// Starts capturing monitor `mi`, or the first one if there is none by that number, at up to `fps`.
    pub(crate) fn open(mi: usize, fps: u32) -> Result<(Screen, Rect, Frame), String> {
        Self::start(mi, fps).map_err(|e| format!("X11: {e}"))
    }

    fn start(mi: usize, fps: u32) -> Res<(Screen, Rect, Frame)> {
        let x = X::open()?;
        x.conn.damage_query_version(1, 1)?.reply()?;
        let all = x.monitors()?;
        let rect = all.get(mi).or(all.first()).ok_or("no monitor")?.1;
        let damage = x.conn.generate_id()?;
        x.conn.damage_create(damage, x.root, damage::ReportLevel::NON_EMPTY)?.check()?;
        let every = Duration::from_secs(1) / fps;
        let screen = Screen { x, mi, rect, damage, every, at: Instant::now(), dirty: false };
        let frame = Frame { w: rect.w as u32, h: rect.h as u32, rgba: screen.grab()? };
        Ok((screen, rect, frame))
    }

    /// Waits up to `wait` for the picture to change; true if `frame` now holds a new one.
    pub(crate) fn next(&mut self, frame: &mut Frame, wait: Duration) -> Result<bool, String> {
        self.poll(frame, wait).map_err(|e| format!("X11: {e}"))
    }

    fn poll(&mut self, frame: &mut Frame, wait: Duration) -> Res<bool> {
        let deadline = Instant::now() + wait;
        loop {
            while let Some(ev) = self.x.conn.poll_for_event()? {
                self.dirty |= matches!(ev, Event::DamageNotify(_));
            }
            let since = self.at.elapsed();
            if since >= LOOK_ANYWAY || (self.dirty && since >= self.every) {
                if since >= LOOK_ANYWAY && self.x.monitors()?.get(self.mi).is_some_and(|m| m.1 != self.rect) {
                    return Err("the monitor's size or place changed".into()); // the viewer reconnects by itself
                }
                (self.at, self.dirty) = (Instant::now(), false);
                // Before the picture is taken: what is drawn meanwhile then reports again.
                self.x.conn.damage_subtract(self.damage, x11rb::NONE, x11rb::NONE)?;
                let rgba = self.grab()?;
                if rgba != frame.rgba {
                    frame.rgba = rgba;
                    return Ok(true);
                }
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(POLL);
        }
    }

    /// shortcut: the picture comes through the X socket (a few ms at 1080p); use MIT-SHM if 4K is slow.
    fn grab(&self) -> Res<Vec<u8>> {
        let (r, setup) = (self.rect, self.x.conn.setup());
        let (x, y, w, h) = (r.x as i16, r.y as i16, r.w as u16, r.h as u16);
        let img = self.x.conn.get_image(ImageFormat::Z_PIXMAP, self.x.root, x, y, w, h, u32::MAX)?.reply()?;
        let bpp = setup.pixmap_formats.iter().find(|f| f.depth == img.depth).map(|f| f.bits_per_pixel);
        if !matches!(img.depth, 24 | 32) || bpp != Some(32) || setup.image_byte_order != ImageOrder::LSB_FIRST {
            return Err(format!("{}-bit colour isn't supported, only 24-bit", img.depth).into());
        }
        let mut px = img.data;
        for p in px.as_chunks_mut::<4>().0 {
            p.swap(0, 2); // BGRX -> RGBX
        }
        Ok(px)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xwayland_positions() {
        assert!(same_spot((255, 575), (256, 575)));
        assert!(same_spot((510, 1150), (255, 575)), "200% scaling");
        assert!(same_spot((383, 863), (255, 575)), "150%");
        assert!(!same_spot((255, 575), (646, 15)), "where it left the X11 window, not where it is");
        assert!(!same_spot((255, 575), (0, 0)));
        assert!(same_spot((0, 0), (0, 0)));
    }
}
