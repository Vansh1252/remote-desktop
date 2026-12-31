//! macOS: the user's permission to see the screen and control the Mac, and what else only macOS knows.
//! Pictures come from xcap (ScreenCaptureKit), input goes through enigo.

use objc2_app_kit::{NSPasteboard, NSWorkspace};
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect};
use objc2_core_graphics::{
    CGDisplayBounds, CGMainDisplayID, CGPreflightScreenCaptureAccess, CGRectMakeWithDictionaryRepresentation,
    CGRequestScreenCaptureAccess, CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowAlpha, kCGWindowBounds,
    kCGWindowLayer, kCGWindowOwnerPID,
};
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

/// Fails, naming what is missing, until the user allowed both. macOS asks the first time; later it only counts in
/// System Settings.
pub(crate) fn allowed() -> Result<(), String> {
    let screen = CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess();
    let control = crate::input::desktop().is_ok(); // asks too
    let missing = match (screen, control) {
        (true, true) => return Ok(()),
        (false, true) => "\"Screen & System Audio Recording\"",
        (true, false) => "\"Accessibility\"",
        (false, false) => "\"Screen & System Audio Recording\" and under \"Accessibility\"",
    };
    Err(format!(
        "macOS needs your OK first. In System Settings > Privacy & Security, turn on RemoteDesk under {missing}. \
         Then quit RemoteDesk, open it again and turn on sharing."
    ))
}

/// Keeps macOS from slowing us down ("App Nap") while our window is hidden: a viewer may come any time.
/// Never ended: a RemoteDesk that isn't sharing does next to nothing anyway. The Mac may still go to sleep.
pub(crate) fn no_nap() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::mem::forget(NSProcessInfo::processInfo().beginActivityWithOptions_reason(
            NSActivityOptions::UserInitiatedAllowingIdleSystemSleep | NSActivityOptions::LatencyCritical,
            &NSString::from_str("Sharing the screen"),
        ))
    });
}

/// The clipboard's change counter. Newer systems warn the user when a program reads the clipboard, so read it only
/// after a change.
pub(crate) fn clipboard_seq() -> u32 {
    NSPasteboard::generalPasteboard().changeCount() as u32
}

struct Window {
    ours: bool,
    layer: i64,
    alpha: f64,
    at: CGRect,
}

/// The windows on the screen, front to back.
fn windows() -> Vec<Window> {
    let Some(list) = CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, 0) else { return vec![] };
    // SAFETY: documented to be dictionaries with string keys.
    let list = unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary<CFString, CFType>>>(list) };
    let window = |w: CFRetained<CFDictionary<CFString, CFType>>| {
        let number = |key| w.get(key)?.downcast::<CFNumber>().ok();
        // SAFETY: constants of the framework.
        let (pid, layer, alpha, bounds) =
            unsafe { (kCGWindowOwnerPID, kCGWindowLayer, kCGWindowAlpha, kCGWindowBounds) };
        let bounds = w.get(bounds)?.downcast::<CFDictionary>().ok()?;
        let mut at = CGRect::default();
        // SAFETY: a rectangle's dictionary, as documented; `at` is valid to write to.
        unsafe { CGRectMakeWithDictionaryRepresentation(Some(&bounds), &mut at) }.then_some(())?;
        Some(Window {
            ours: number(pid)?.as_i64()? == i64::from(std::process::id()),
            layer: number(layer)?.as_i64()?,
            alpha: number(alpha)?.as_f64()?,
            at,
        })
    };
    list.iter().filter_map(window).collect()
}

/// A click at `(x, y)` goes to one of our own windows (or our menu).
pub(crate) fn own_at((x, y): (i32, i32)) -> bool {
    hits_ours(&windows(), CGPoint::new(x.into(), y.into()), CGDisplayBounds(CGMainDisplayID()))
}

/// Windows that cover the whole main screen and aren't normal ones (the Dock's, a pen tool's) let clicks through
/// where they show nothing, so they don't hide ours. At worst a guest can't click the Dock where our window is under it.
fn hits_ours(front_to_back: &[Window], p: CGPoint, screen: CGRect) -> bool {
    let contains = |r: &CGRect| {
        (r.origin.x..r.origin.x + r.size.width).contains(&p.x)
            && (r.origin.y..r.origin.y + r.size.height).contains(&p.y)
    };
    let overlay =
        |w: &Window| w.layer != 0 && w.at.size.width >= screen.size.width && w.at.size.height >= screen.size.height;
    let hit = front_to_back.iter().find(|w| contains(&w.at) && w.alpha > 0.0 && (w.ours || !overlay(w)));
    hit.is_some_and(|w| w.ours)
}

/// Keys go to us.
pub(crate) fn own_focused() -> bool {
    let front = NSWorkspace::sharedWorkspace().frontmostApplication();
    front.is_some_and(|a| a.processIdentifier() as u32 == std::process::id())
}

/// Marks a received file as downloaded, as a browser does: macOS then checks a program before it first runs.
/// Best effort: some drives can't store it.
pub(crate) fn quarantine(path: &std::path::Path) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(file) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mark = format!("0081;{now:x};RemoteDesk;");
    // SAFETY: both names are NUL-terminated, `mark` is `mark.len()` bytes; all outlive the call.
    let ok = unsafe {
        libc::setxattr(file.as_ptr(), c"com.apple.quarantine".as_ptr(), mark.as_ptr().cast(), mark.len(), 0, 0)
    };
    if ok != 0 {
        log::warn!("received file not marked as downloaded: {}", std::io::Error::last_os_error());
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use objc2_core_graphics::{CGEventSource, CGEventSourceStateID};
    use serde_json::json;

    use super::*;
    use crate::{capture, input};

    #[test]
    fn clicks_on_our_window() {
        let at = |x, y, w, h| CGRect::new(CGPoint::new(x, y), objc2_core_foundation::CGSize::new(w, h));
        let win = |ours, layer, at| Window { ours, layer, alpha: 1.0, at };
        let screen = at(0.0, 0.0, 1440.0, 900.0);
        let hits = |ws: &[Window], x, y| hits_ours(ws, CGPoint::new(x, y), screen);
        let dock = || win(false, 20, screen);
        let ours = || win(true, 0, at(100.0, 100.0, 400.0, 300.0));
        let other = || win(false, 0, at(300.0, 100.0, 400.0, 300.0));
        assert!(hits(&[dock(), ours(), other()], 350.0, 200.0), "ours in front, under a see-through overlay");
        assert!(!hits(&[dock(), other(), ours()], 350.0, 200.0), "another window covers it there");
        assert!(hits(&[dock(), other(), ours()], 150.0, 200.0), "but not here");
        assert!(!hits(&[dock(), ours()], 50.0, 50.0), "beside it");
        assert!(!hits(&[win(false, 0, screen), ours()], 150.0, 200.0), "a full-screen app covers it");
        assert!(!hits(&[Window { alpha: 0.0, ..ours() }], 150.0, 200.0), "invisible");
    }

    #[test]
    fn marks_files() {
        let f = std::env::temp_dir().join(format!("rd-mark-{}", std::process::id()));
        std::fs::write(&f, "x").unwrap();
        quarantine(&f);
        let out = std::process::Command::new("xattr").args(["-p", "com.apple.quarantine"]).arg(&f).output().unwrap();
        std::fs::remove_file(&f).unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("RemoteDesk"), "{out:?}");
    }

    /// The real thing: a picture, the pointer and a key. CI runs it; on your own Mac the terminal needs both permissions.
    #[test]
    #[ignore = "needs the Screen Recording and Accessibility permissions; moves the pointer"]
    fn screen_and_input() {
        allowed().unwrap();
        let (mut screen, r, mut frame) = capture::desktop::Screen::open(0, 30).unwrap();
        println!("{r:?}, frames {}x{}, {} windows", frame.w, frame.h, windows().len());
        assert_eq!(frame.rgba.len(), (frame.w * frame.h * 4) as usize);
        assert_eq!((frame.w as i32, frame.h as i32), (r.w, r.h), "logical size, so pointer and picture agree");
        assert!(frame.rgba.chunks(4).any(|p| p[..3] != frame.rgba[..3]), "one flat colour: no permission?");
        screen.next(&mut frame, Duration::from_millis(300)).unwrap();

        let mut inj = input::Injector::new().unwrap();
        let mut send = |m: serde_json::Value| inj.handle(&serde_json::from_value(m).unwrap(), r);
        let pointer = || {
            std::thread::sleep(Duration::from_millis(200));
            input::desktop().unwrap().location().unwrap()
        };
        for (x, y) in [(0.25, 0.25), (0.75, 0.5)] {
            send(json!({"t": "move", "x": x, "y": y}));
            let (px, py) = pointer();
            let want = (r.x + (x * f64::from(r.w)) as i32, r.y + (y * f64::from(r.h)) as i32);
            assert!((px - want.0).abs() <= 2 && (py - want.1).abs() <= 2, "{:?} not {want:?}", (px, py));
        }
        let shift = || {
            std::thread::sleep(Duration::from_millis(200));
            CGEventSource::key_state(CGEventSourceStateID::CombinedSessionState, 0x38)
        };
        send(json!({"t": "key", "code": "ShiftLeft", "down": true}));
        assert!(shift(), "Shift is down");
        send(json!({"t": "release_all"}));
        assert!(!shift(), "Shift is up");
        assert!(!own_focused());
    }
}
