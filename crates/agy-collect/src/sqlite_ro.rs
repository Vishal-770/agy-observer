use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use rusqlite::{Connection, OpenFlags};

/// Characters encoded in SQLite `file:` URI paths (`#`, `?`, `%`, spaces, controls).
const SQLITE_URI_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'#')
    .add(b'?')
    .add(b'%')
    .add(b'&')
    .add(b'=')
    .add(b'+');

/// Opens an existing SQLite database strictly read-only via a percent-encoded `file:` URI.
/// NEVER falls back to read-write mode (so Antigravity dirs are never mutated).
pub fn open_readonly_sqlite(path: &Path) -> Result<Connection> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let uri = sqlite_readonly_uri(&abs);

    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .with_context(|| format!("failed to open read-only sqlite {}", path.display()))?;
    conn.busy_timeout(Duration::from_millis(5_000))?;
    Ok(conn)
}

fn sqlite_readonly_uri(abs: &Path) -> String {
    let raw = abs.to_string_lossy().replace('\\', "/");
    let encoded = utf8_percent_encode(&raw, SQLITE_URI_ENCODE_SET);
    if raw.starts_with('/') {
        format!("file://{encoded}?mode=ro")
    } else {
        // Windows drive paths (e.g. `C:/Users/...`) require a leading third slash.
        format!("file:///{encoded}?mode=ro")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_unix_and_windows_readonly_uris() {
        let unix = sqlite_readonly_uri(Path::new("/tmp/dir #1 ? 50%/test.db"));
        assert_eq!(unix, "file:///tmp/dir%20%231%20%3F%2050%25/test.db?mode=ro");

        let win = sqlite_readonly_uri(Path::new(r"C:\Users\alice\dir #1 50%\test.db"));
        assert_eq!(
            win,
            "file:///C:/Users/alice/dir%20%231%2050%25/test.db?mode=ro"
        );
    }

    #[test]
    fn opens_paths_with_special_chars_readonly() {
        let dir = tempfile::tempdir().unwrap();
        // NTFS forbids `?` in filenames, while Unix allows it.
        #[cfg(windows)]
        let (dir_name, file_name) = ("dir #1 50% ok", "test #2.db");
        #[cfg(not(windows))]
        let (dir_name, file_name) = ("dir #1 ? 50% ok", "test #2?.db");

        let weird = dir.path().join(dir_name);
        std::fs::create_dir_all(&weird).unwrap();
        let db = weird.join(file_name);

        {
            let rw = Connection::open(&db).unwrap();
            rw.execute_batch("CREATE TABLE t(x INT); INSERT INTO t VALUES (42);")
                .unwrap();
        }

        let ro = open_readonly_sqlite(&db).unwrap();
        let x: i64 = ro.query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(x, 42);
        // Must reject writes.
        assert!(ro.execute("INSERT INTO t VALUES (99)", []).is_err());
    }
}
