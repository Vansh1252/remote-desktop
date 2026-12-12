//! Receiving files from the viewer (PROTOCOL.md §3 `file_*`): where they go, safe names, and the
//! partial file that is deleted unless the transfer completes.

use std::fs::{File, OpenOptions};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::clean;

/// Chunks are 16 KB; buffer a megabyte of them per disk write.
const WRITE_BUFFER: usize = 1 << 20;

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

/// A viewer-supplied file name made safe: last path component only, no characters Windows rejects,
/// no reserved device names.
pub(crate) fn sanitize(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean = clean(&base.replace(|c| r#"<>:"/\|?*"#.contains(c), ""), 200);
    let clean = clean.trim().trim_end_matches(['.', ' ']);
    if clean.is_empty() {
        return "file".into();
    }
    let stem = clean.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    if device { format!("_{clean}") } else { clean.to_owned() }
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
            Ok(f) => return Ok((path, f)),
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
        assert_eq!(sanitize(" .. "), "file");
        assert_eq!(sanitize("x. "), "x");
        assert_eq!(sanitize("a\u{0}b\nc.png"), "abc.png");
        // A right-to-left override would show "invoice\u{202E}fdp.exe" as "invoiceexe.pdf".
        assert_eq!(sanitize("invoice\u{202E}fdp.exe"), "invoicefdp.exe");

        let dir = std::env::temp_dir().join(format!("rd-test-{}", rand::random::<u32>()));
        let names: Vec<String> = (0..3)
            .map(|_| create_unique(&dir, "a.txt").unwrap().0.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.txt", "a (1).txt", "a (2).txt"]);
        assert_eq!(create_unique(&dir, ".env").unwrap().0.file_name().unwrap(), ".env");
        assert_eq!(create_unique(&dir, ".env").unwrap().0.file_name().unwrap(), ".env (1)");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
