use std::path::{Path, PathBuf};

use agy_core::ClientType;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredRoot {
    pub client_type: ClientType,
    pub path: PathBuf,
    pub account_label: String,
}

/// Discovers standard Antigravity data roots under `home_dir`.
/// Excludes `antigravity-backup` unless `include_backup` is true.
pub fn discover_roots(home_dir: &Path, include_backup: bool) -> Vec<DiscoveredRoot> {
    let gemini_dir = std::env::var_os("ANTIGRAVITY_GEMINI_DIR")
        .filter(|_| home_dir == default_home_dir().as_deref().unwrap_or(home_dir))
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir.join(".gemini"));

    let mut candidates: Vec<(ClientType, PathBuf)> = vec![
        (ClientType::Desktop, gemini_dir.join("antigravity")),
        (ClientType::Cli, gemini_dir.join("antigravity-cli")),
        (ClientType::Ide, gemini_dir.join("antigravity-ide")),
    ];

    if include_backup {
        candidates.push((ClientType::Desktop, gemini_dir.join("antigravity-backup")));
    }

    if let Some(override_dir) = std::env::var_os("ANTIGRAVITY_APP_DATA_DIR")
        && home_dir == default_home_dir().as_deref().unwrap_or(home_dir)
    {
        let p = PathBuf::from(override_dir);
        if !candidates.iter().any(|(_, existing)| existing == &p) {
            candidates.insert(0, (ClientType::Desktop, p));
        }
    }

    candidates
        .into_iter()
        .filter(|(_, p)| p.is_dir())
        .map(|(client_type, path)| DiscoveredRoot {
            client_type,
            path,
            account_label: "host".to_string(),
        })
        .collect()
}

pub fn discover_default_roots(include_backup: bool) -> Vec<DiscoveredRoot> {
    match default_home_dir() {
        Some(home) => discover_roots(&home, include_backup),
        None => Vec::new(),
    }
}

pub fn default_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn excludes_backup_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let g = dir.path().join(".gemini");
        fs::create_dir_all(g.join("antigravity")).unwrap();
        fs::create_dir_all(g.join("antigravity-cli")).unwrap();
        fs::create_dir_all(g.join("antigravity-ide")).unwrap();
        fs::create_dir_all(g.join("antigravity-backup")).unwrap();

        let default_roots = discover_roots(dir.path(), false);
        assert_eq!(default_roots.len(), 3);
        assert!(
            default_roots
                .iter()
                .all(|r| !r.path.to_string_lossy().contains("antigravity-backup"))
        );

        let with_backup = discover_roots(dir.path(), true);
        assert_eq!(with_backup.len(), 4);
    }
}
