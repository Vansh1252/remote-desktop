//! What the engine asks the system besides capture and input: this PC's name, clipboard, pointer shape.

use std::sync::{Mutex, PoisonError};

use arboard::Clipboard;

/// This PC's name.
pub fn device_name() -> String {
    #[cfg(target_os = "linux")]
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").ok().map(|n| n.trim().to_owned());
    #[cfg(target_os = "macos")]
    let name = {
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is valid for its length; the last byte stays 0 whatever happens.
        unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) };
        let name = std::ffi::CStr::from_bytes_until_nul(&buf).ok().map(|n| n.to_string_lossy().into_owned());
        name.map(|n| n.trim_end_matches(".local").to_owned())
    };
    #[cfg(windows)]
    let name = std::env::var("COMPUTERNAME").ok();
    name.filter(|n| !n.is_empty()).unwrap_or("This PC".into())
}

/// Runs `f` on the clipboard, which stays open: on Linux the program that copied hands the text out for as long
/// as it can be pasted, so closing it would empty the clipboard.
fn clipboard<T>(f: impl FnOnce(&mut Clipboard) -> Result<T, arboard::Error>) -> Result<T, arboard::Error> {
    static OPEN: Mutex<Option<Clipboard>> = Mutex::new(None);
    let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    if open.is_none() {
        *open = Some(Clipboard::new()?);
    }
    f(open.as_mut().expect("just opened"))
}

/// Types `text` by pasting: puts it on the clipboard, has `press` press Shift+Insert, and puts back what was there.
/// Nobody else here sees the clipboard meanwhile, so the text isn't sent to the viewer as something copied.
/// shortcut: only text is put back, an image that was copied is gone; keep the image too if people miss it.
#[cfg(target_os = "linux")]
pub(crate) fn paste<E: From<arboard::Error>>(text: &str, press: impl FnOnce() -> Result<(), E>) -> Result<(), E> {
    use arboard::{LinuxClipboardKind::Primary, SetExtLinux};
    /// For the desktop to pass a changed clipboard on, and for the app to fetch what it pastes.
    const SETTLE: std::time::Duration = std::time::Duration::from_millis(150);
    let mut pressed = Ok(());
    clipboard(|c| {
        let before = c.get_text().ok();
        c.set_text(text)?;
        c.set().clipboard(Primary).text(text)?; // what terminals paste with Shift+Insert
        std::thread::sleep(SETTLE);
        pressed = press();
        std::thread::sleep(SETTLE);
        if let Some(t) = before { c.set_text(t) } else { c.clear() }
    })?;
    pressed
}

/// Host clipboard text (None if empty of text).
pub fn clipboard_text() -> Option<String> {
    clipboard(|c| c.get_text()).ok()
}

/// The clipboard's change counter, so pollers read the text only after it changed. None where the
/// OS has no cheap counter: read every time.
pub fn clipboard_seq() -> Option<u32> {
    #[cfg(windows)]
    {
        // SAFETY: no arguments or preconditions. 0 means the counter is unavailable.
        let n = unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() };
        (n != 0).then_some(n)
    }
    #[cfg(target_os = "macos")]
    return Some(crate::mac::clipboard_seq());
    #[cfg(target_os = "linux")]
    None
}

/// The host pointer's shape as a CSS cursor name: each standard Windows cursor maps to its CSS twin,
/// anything else (an app's own cursor) to "default".
/// ponytail: a hidden pointer also reads "default", because Windows hides it on a PC with no mouse plugged
/// in and the viewer must not lose its pointer then. Custom cursor images would need their bitmap sent.
pub fn cursor_shape() -> &'static str {
    #[cfg(windows)]
    {
        use std::sync::OnceLock;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        // System cursors are shared handles: what LoadCursorW(NULL, IDC_x) returns is what GetCursorInfo reports.
        static SHAPES: OnceLock<Vec<(usize, &'static str)>> = OnceLock::new();
        let shapes = SHAPES.get_or_init(|| {
            [
                (IDC_IBEAM, "text"),
                (IDC_HAND, "pointer"),
                (IDC_WAIT, "wait"),
                (IDC_APPSTARTING, "progress"),
                (IDC_CROSS, "crosshair"),
                (IDC_NO, "not-allowed"),
                (IDC_HELP, "help"),
                (IDC_SIZEALL, "move"),
                (IDC_SIZEWE, "ew-resize"),
                (IDC_SIZENS, "ns-resize"),
                (IDC_SIZENWSE, "nwse-resize"),
                (IDC_SIZENESW, "nesw-resize"),
            ]
            .into_iter()
            // SAFETY: loading a predefined system cursor has no preconditions; null on failure, which matches nothing.
            .map(|(id, css)| (unsafe { LoadCursorW(std::ptr::null_mut(), id) } as usize, css))
            .collect()
        });
        let mut ci = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        // SAFETY: ci is a valid CURSORINFO with cbSize set, as GetCursorInfo requires.
        if unsafe { GetCursorInfo(&mut ci) } == 0 {
            return "default";
        }
        shapes.iter().find(|&&(h, _)| h != 0 && h == ci.hCursor as usize).map_or("default", |&(_, css)| css)
    }
    #[cfg(target_os = "linux")]
    return crate::linux::cursor_shape();
    // shortcut: macOS gives the pointer as an image, not a name; compare images if shapes are missed.
    #[cfg(target_os = "macos")]
    "default"
}

pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    clipboard(|c| c.set_text(text)).map_err(|e| e.to_string())
}
