use std::path::Path;

use agy_core::atomic_write_bytes;
use anyhow::Result;
use serde::{Deserialize, Serialize};

pub const LEASE_FILENAME: &str = "window-bridge-lease.json";
pub const LEASE_TTL_MS: i64 = 12_000;

/// Coordinates leader ownership between the Desktop Sidecar and long-lived MCP processes.
/// Intentionally stores NO secrets or auth tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseRecord {
    pub pid: u32,
    pub port: u16,
    pub updated_at_ms: i64,
    pub role: String,
}

pub fn write_lease(dir: &Path, port: u16, now_ms: i64) -> Result<()> {
    let rec = LeaseRecord {
        pid: std::process::id(),
        port,
        updated_at_ms: now_ms,
        role: "sidecar".to_string(),
    };
    let bytes = serde_json::to_vec(&rec)?;
    atomic_write_bytes(&dir.join(LEASE_FILENAME), &bytes)?;
    Ok(())
}

pub fn remove_lease(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(LEASE_FILENAME));
}

pub fn read_lease(dir: &Path) -> Option<LeaseRecord> {
    let text = std::fs::read_to_string(dir.join(LEASE_FILENAME)).ok()?;
    serde_json::from_str::<LeaseRecord>(&text).ok()
}

pub fn is_sidecar_lease_active(dir: &Path, now_ms: i64) -> bool {
    let Some(rec) = read_lease(dir) else {
        return false;
    };
    rec.role == "sidecar" && now_ms.saturating_sub(rec.updated_at_ms) <= LEASE_TTL_MS
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn lease_active_within_ttl_and_expired_after() {
        let dir = TempDir::new().expect("tempdir");
        let base_ms = 1_700_000_000_000i64;
        assert!(!is_sidecar_lease_active(dir.path(), base_ms));

        write_lease(dir.path(), 4242, base_ms).expect("write lease");
        assert!(is_sidecar_lease_active(dir.path(), base_ms));
        assert!(is_sidecar_lease_active(dir.path(), base_ms + LEASE_TTL_MS));
        assert!(!is_sidecar_lease_active(
            dir.path(),
            base_ms + LEASE_TTL_MS + 1
        ));

        let rec = read_lease(dir.path()).expect("read lease");
        assert_eq!(rec.port, 4242);
        assert_eq!(rec.role, "sidecar");

        remove_lease(dir.path());
        assert!(!is_sidecar_lease_active(dir.path(), base_ms));
    }
}
