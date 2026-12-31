//! Receiving files from the viewer (PROTOCOL.md §3 `file_*`): where they go, safe names, and the
//! partial file that is deleted unless the transfer completes.

use std::fs::{File, OpenOptions};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::clean;

/// Chunks are 16 KB; buffer a megabyte of them per disk write.
const WRITE_BUFFER: usize = 1 << 20;
/// Disk space a received file must leave free, so a viewer can't fill the host's disk.
const DISK_RESERVE: u64 = 1 << 30;
/// Files Explorer acts on just by showing the folder (icons from attacker paths leak the user's NTLM
/// hash; desktop.ini restyles it): received ones get ".txt" so they stay inert data.
const RISKY: &[&str] = &["lnk", "url", "scf", "library-ms", "searchconnector-ms", "website"];

/// Where received files go: `Downloads\RemoteDesk`.
pub fn received_dir() -> PathBuf {
    dirs::download_dir().unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("Downloads")).join("RemoteDesk")
}

/// A file being received. Dropping it before `done` deletes the partial file.
pub(crate) struct Incoming {
    pub(crate) id: u64,
    pub(crate) path: PathBuf,
    pub(crate) file: Option<BufWriter<File>>,
    pub(crate) size: u64,
    pub(crate) got: u64,
    pub(crate) done: bool,
}

impl Incoming {
    pub(crate) fn new(id: u64, path: PathBuf, file: File, size: u64) -> Self {
        Incoming { id, path, file: Some(BufWriter::with_capacity(WRITE_BUFFER, file)), size, got: 0, done: false }
    }
}

impl Drop for Incoming {
    fn drop(&mut self) {
        if !self.done {
            // Close before delete (Windows), without flushing a buffer that is about to be deleted.
            drop(self.file.take().map(BufWriter::into_parts));
            _ = std::fs::remove_file(&self.path);
        }
    }
}

pub(crate) fn file_done(id: u64, error: Option<&str>) -> Option<Value> {
    Some(match error {
        None => json!({"t": "file_done", "id": id, "ok": true}),
        Some(e) => json!({"t": "file_done", "id": id, "ok": false, "error": e}),
    })
}

/// `name` in at most 240 bytes, its extension kept. Linux allows 255 bytes, not characters; the rest is for
/// what `sanitize` and `create_unique` add.
fn fit(name: &str) -> String {
    let (stem, ext) = name.split_at(name.rfind('.').filter(|i| name.len() - i <= 20).unwrap_or(name.len()));
    format!("{}{ext}", &stem[..stem.floor_char_boundary(240 - ext.len())])
}

/// A viewer-supplied file name made safe: last path component only, no characters Windows rejects,
/// no reserved device names.
pub(crate) fn sanitize(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean = clean(&base.replace(|c| r#"<>:"/\|?*"#.contains(c), ""), 200);
    let clean = fit(&clean);
    let clean = clean.trim().trim_end_matches(['.', ' ']);
    if clean.is_empty() {
        return "file".into();
    }
    let stem = clean.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let port = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"));
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || port.is_some_and(|n| matches!(n.chars().collect::<Vec<_>>()[..], ['0'..='9' | '¹' | '²' | '³']));
    let clean = if device { format!("_{clean}") } else { clean.to_owned() };
    let ext = clean.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    if RISKY.contains(&ext.as_str()) || clean.eq_ignore_ascii_case("desktop.ini") {
        format!("{clean}.txt")
    } else {
        clean
    }
}

/// Whether `size` more bytes fit on `path`'s volume with DISK_RESERVE to spare (true if unknown).
pub(crate) fn room_for(path: &Path, size: u64) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let dir: Vec<u16> = path.parent().unwrap_or(path).as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0u64;
        // SAFETY: `dir` is NUL-terminated and outlives the call; the out pointer is valid, the
        // other two may be null.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                dir.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        ok == 0 || size <= free.saturating_sub(DISK_RESERVE)
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(dir) = std::ffi::CString::new(path.parent().unwrap_or(path).as_os_str().as_bytes()) else { return true };
        // SAFETY: all-zero is a valid statvfs.
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: `dir` is NUL-terminated and outlives the call; `s` is valid to write to.
        let ok = unsafe { libc::statvfs(dir.as_ptr(), &mut s) } == 0;
        !ok || size <= (s.f_bavail as u64).saturating_mul(s.f_frsize as u64).saturating_sub(DISK_RESERVE)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (path, size);
        true
    }
}

/// Mark-of-the-Web: Windows treats the file as downloaded from the internet (SmartScreen on run,
/// Office Protected View), as a browser download would be. Best effort: FAT drives have no streams.
fn mark_from_internet(path: &Path) {
    #[cfg(windows)]
    {
        let mut ads = path.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        if let Err(e) = std::fs::write(ads, "[ZoneTransfer]\r\nZoneId=3\r\n") {
            log::warn!("received file not marked as from the internet: {e}");
        }
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// Create `dir/name`, or `name (1).ext`, `name (2).ext`... if taken. create_new makes it race-free.
pub(crate) fn create_unique(dir: &Path, name: &str) -> std::io::Result<(PathBuf, File)> {
    std::fs::create_dir_all(dir)?;
    let p = Path::new(name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = p.extension().and_then(|e| e.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
    for n in 0..1000 {
        let path = dir.join(if n == 0 { name.to_owned() } else { format!("{stem} ({n}){ext}") });
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => {
                mark_from_internet(&path);
                return Ok((path, f));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("too many files with this name"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filenames() {
        assert_eq!(sanitize("../../etc/passwd"), "passwd");
        assert_eq!(sanitize(r"C:\Users\x\a?b*.txt"), "ab.txt");
        assert_eq!(sanitize("con.txt"), "_con.txt");
        assert_eq!(sanitize("LPT1"), "_LPT1");
        // Windows also reserves the superscript-digit ports (devices before Windows 11).
        assert_eq!(sanitize("COM¹.txt"), "_COM¹.txt");
        assert_eq!(sanitize("lpt³"), "_lpt³");
        assert_eq!(sanitize("COMA"), "COMA");
        assert_eq!(sanitize(" .. "), "file");
        assert_eq!(sanitize("x. "), "x");
        assert_eq!(sanitize("a\u{0}b\nc.png"), "abc.png");
        // A right-to-left override would show "invoice\u{202E}fdp.exe" as "invoiceexe.pdf".
        assert_eq!(sanitize("invoice\u{202E}fdp.exe"), "invoicefdp.exe");
        // Explorer acts on these when the folder is merely shown.
        assert_eq!(sanitize("x.lnk"), "x.lnk.txt");
        assert_eq!(sanitize("Payroll.URL"), "Payroll.URL.txt");
        assert_eq!(sanitize("a.searchConnector-ms"), "a.searchConnector-ms.txt");
        assert_eq!(sanitize("evil.scf. "), "evil.scf.txt");
        assert_eq!(sanitize("Desktop.INI"), "Desktop.INI.txt");
        assert_eq!(sanitize("lnk"), "lnk");
        assert_eq!(sanitize("notes.ini"), "notes.ini");

        let dir = std::env::temp_dir().join(format!("rd-test-{}", rand::random::<u32>()));
        let names: Vec<String> = (0..3)
            .map(|_| create_unique(&dir, "a.txt").unwrap().0.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.txt", "a (1).txt", "a (2).txt"]);
        #[cfg(windows)]
        {
            let zone = std::fs::read_to_string(dir.join("a.txt:Zone.Identifier")).unwrap();
            assert!(zone.contains("ZoneId=3"), "{zone}");
        }
        // (No "1 byte fits" check: that depends on the test PC having 1 GiB free.)
        assert!(!room_for(&dir.join("a.txt"), u64::MAX), "nothing has room for 16 EB");
        assert_eq!(create_unique(&dir, ".env").unwrap().0.file_name().unwrap(), ".env");
        assert_eq!(create_unique(&dir, ".env").unwrap().0.file_name().unwrap(), ".env (1)");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Whatever the viewer calls its file, what we create is a plain new file directly in `dir`.
    #[test]
    fn hostile_names_stay_plain_files_in_dir() {
        let dir = std::env::temp_dir().join(format!("rd-hostile-{}", rand::random::<u32>()));
        let long = "é".repeat(300);
        let long_pdf = "日".repeat(195) + ".pdf";
        assert!(sanitize(&long_pdf).ends_with("日.pdf"));
        let names = [
            "",
            ".",
            "..",
            "../x",
            "..\\..\\x",
            "/",
            "\\",
            "C:",
            "C:x",
            "C:\\Windows\\x.dll",
            r"\\?\C:\x",
            r"\\.\COM1",
            r"\\server\share\x",
            "CON",
            "con.txt",
            "NUL.tar.gz",
            "AUX ",
            "COM1",
            "LPT9.log",
            "COM0",
            "COM¹",
            "COM².txt",
            "LPT³",
            "CONIN$",
            "CONOUT$",
            "CLOCK$",
            "a::$DATA",
            "a:b",
            "x.",
            "x. . .",
            " x ",
            "\u{0}",
            "\u{202E}",
            &long,
            &long_pdf,
            "日本語.txt",
            "😀😀😀.png",
        ];
        for name in names {
            let clean = sanitize(name);
            let (path, _f) = create_unique(&dir, &clean).unwrap_or_else(|e| panic!("{name:?} -> {clean:?}: {e}"));
            assert_eq!(path.parent(), Some(dir.as_path()), "{name:?}");
            assert!(std::fs::metadata(&path).is_ok_and(|m| m.is_file()), "{name:?} -> {path:?} not a plain file");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
