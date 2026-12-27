//! Read the committed store head without scanning segment payloads.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use blaze_cas::plain;

struct ManifestLogs<'a> {
    home: &'a Path,
    bytes: Vec<u8>,
}

impl plain::ManifestReader for ManifestLogs<'_> {
    fn read(&mut self, log: u64, at: u64, len: usize) -> Option<&[u8]> {
        let path = self.home.join(format!("manifests-{log:016x}"));
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(&[]),
            Err(_) => return None,
        };
        if !meta.file_type().is_file() {
            return None;
        }
        if at.checked_add(len as u64)? > meta.len() {
            return Some(&[]);
        }
        let mut file = File::open(path).ok()?;
        file.seek(SeekFrom::Start(at)).ok()?;
        self.bytes.resize(len, 0);
        file.read_exact(&mut self.bytes).ok()?;
        Some(&self.bytes)
    }
}

/// `name` is a single file name in `home` (not an arbitrary path).
pub fn inspect_store_head(home: &Path, name: &str) -> Option<plain::HeadInspection> {
    if Path::new(name).file_name()? != std::ffi::OsStr::new(name) {
        return None;
    }
    let path = home.join(name);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() > plain::HEAD_LEN as u64 {
        return None;
    }
    let mut head = Vec::new();
    File::open(path).ok()?.take((plain::HEAD_LEN + 1) as u64).read_to_end(&mut head).ok()?;
    plain::inspect_head(&head, &mut ManifestLogs { home, bytes: Vec::new() })
}
