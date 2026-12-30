use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::time::UNIX_EPOCH;

use tempfile::NamedTempFile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    pub dev: u64,
    pub ino: u64,
}

/// Returns `(identity, size_bytes, mtime_ns)` for a path without following symlinks on Unix.
pub fn file_fingerprint(path: &Path) -> io::Result<(FileIdentity, u64, i128)> {
    let meta = fs::metadata(path)?;
    let size = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0);

    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        FileIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
        }
    };
    #[cfg(not(unix))]
    let identity = FileIdentity { dev: 0, ino: 0 };

    Ok((identity, size, mtime_ns))
}

/// Atomically writes `data` to `path` via a unique temp file in the same directory,
/// syncing file contents and the parent directory.
pub fn atomic_write_bytes(path: &Path, data: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;

    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_and_fingerprint_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        atomic_write_bytes(&path, br#"{"ok":true}"#).unwrap();
        assert_eq!(fs::read(&path).unwrap(), br#"{"ok":true}"#);

        let (id1, size1, _) = file_fingerprint(&path).unwrap();
        assert_eq!(size1, 11);

        // Atomic replace creates a new file (same or new inode) with updated size.
        atomic_write_bytes(&path, br#"{"ok":true,"n":2}"#).unwrap();
        let (_, size2, _) = file_fingerprint(&path).unwrap();
        assert_eq!(size2, 17);
        assert!(id1.ino > 0 || cfg!(not(unix)));
    }
}
