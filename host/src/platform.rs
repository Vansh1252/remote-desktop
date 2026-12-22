//! Windows-facing helpers outside capture and input: this PC's name, clipboard, pointer shape.

/// This PC's name (COMPUTERNAME).
pub fn device_name() -> String {
    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or("This PC".into())
}
/// Host clipboard text (None if empty of text).
pub fn clipboard_text() -> Option<String> {
    arboard::Clipboard::new().and_then(|mut c| c.get_text()).ok()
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
    #[cfg(not(windows))]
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
    #[cfg(not(windows))]
    "default"
}

pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    arboard::Clipboard::new().and_then(|mut c| c.set_text(text)).map_err(|e| e.to_string())
}
