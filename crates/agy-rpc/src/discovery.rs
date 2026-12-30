use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Deserialize;

use crate::secret::SecretToken;

#[derive(Debug, Clone)]
pub struct LsEndpoint {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub csrf_token: SecretToken,
    pub ls_version: Option<String>,
    pub source: &'static str,
}

impl LsEndpoint {
    pub fn base_url(&self) -> String {
        format!("{}://{}:{}", self.scheme, self.host, self.port)
    }

    /// Safe redacted label for diagnostics/doctor output (never includes CSRF token).
    pub fn redacted_label(&self) -> String {
        match &self.ls_version {
            Some(v) => format!("{} ({}, v{v})", self.base_url(), self.source),
            None => format!("{} ({})", self.base_url(), self.source),
        }
    }
}

#[derive(Debug, Deserialize)]
struct DaemonDescriptor {
    #[serde(default, rename = "httpPort")]
    http_port: Option<u16>,
    #[serde(default, rename = "httpsPort")]
    https_port: Option<u16>,
    #[serde(default, rename = "lsVersion")]
    ls_version: Option<String>,
    #[serde(default, rename = "csrfToken")]
    csrf_token: Option<String>,
}

/// Checks whether a host string is strictly loopback.
pub fn is_loopback_host(host: &str) -> bool {
    matches!(
        host.trim().trim_matches(|c| c == '[' || c == ']'),
        "127.0.0.1" | "localhost" | "::1"
    )
}

/// 4-tier discovery using runtime env vars and `<app_data_dir>/daemon/*.json`
/// (mandatory for Antigravity 2.37+ / 2.43+ where `--csrf_token` is omitted from CLI args).
pub fn discover_endpoints(app_data_dirs: &[PathBuf]) -> Vec<LsEndpoint> {
    let mut out = Vec::new();

    // Tier 1: runtime env vars injected by Antigravity.
    if let (Ok(addr), Ok(csrf)) = (
        std::env::var("ANTIGRAVITY_LS_ADDRESS"),
        std::env::var("ANTIGRAVITY_CSRF_TOKEN"),
    ) && !csrf.trim().is_empty()
        && let Some((host, port)) = parse_host_port(&addr)
        && is_loopback_host(&host)
    {
        for scheme in ["http", "https"] {
            out.push(LsEndpoint {
                scheme: scheme.to_string(),
                host: host.clone(),
                port,
                csrf_token: SecretToken::new(csrf.trim()),
                ls_version: None,
                source: "env",
            });
        }
    }

    // Tier 2: `<app_data_dir>/daemon/*.json` sorted by mtime desc (up to 15 newest).
    for dir in app_data_dirs {
        let daemon_dir = dir.join("daemon");
        out.extend(discover_daemon_files(&daemon_dir));
    }

    out
}

pub fn discover_default_endpoints() -> Vec<LsEndpoint> {
    let mut dirs = Vec::new();
    if let Ok(override_dir) = std::env::var("ANTIGRAVITY_APP_DATA_DIR") {
        dirs.push(PathBuf::from(override_dir));
    }
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        let g = std::env::var_os("ANTIGRAVITY_GEMINI_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".gemini"));
        for sub in ["antigravity", "antigravity-cli", "antigravity-ide"] {
            let p = g.join(sub);
            if !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    discover_endpoints(&dirs)
}

/// Reads up to 15 newest `*.json` daemon descriptor files from `daemon_dir`.
/// Probes `httpPort` before `httpsPort`.
pub fn discover_daemon_files(daemon_dir: &Path) -> Vec<LsEndpoint> {
    let Ok(entries) = fs::read_dir(daemon_dir) else {
        return Vec::new();
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("json") {
                return None;
            }
            let mtime = e
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            Some((mtime, p))
        })
        .collect();
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    files.truncate(15);

    let mut out = Vec::new();
    for (_, path) in files {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(desc) = serde_json::from_str::<DaemonDescriptor>(&raw) else {
            continue;
        };
        let Some(csrf) = desc
            .csrf_token
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if let Some(hp) = desc.http_port
            && hp > 0
        {
            out.push(LsEndpoint {
                scheme: "http".to_string(),
                host: "127.0.0.1".to_string(),
                port: hp,
                csrf_token: SecretToken::new(csrf.clone()),
                ls_version: desc.ls_version.clone(),
                source: "daemon_json",
            });
        }
        if let Some(hsp) = desc.https_port
            && hsp > 0
        {
            out.push(LsEndpoint {
                scheme: "https".to_string(),
                host: "127.0.0.1".to_string(),
                port: hsp,
                csrf_token: SecretToken::new(csrf),
                ls_version: desc.ls_version,
                source: "daemon_json",
            });
        }
    }
    out
}

fn parse_host_port(addr: &str) -> Option<(String, u16)> {
    let trimmed = addr
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    let (host, port_str) = trimmed.rsplit_once(':')?;
    let port = port_str.parse::<u16>().ok()?;
    Some((host.to_string(), port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;
    use std::time::Duration;

    #[test]
    fn daemon_discovery_orders_newest_first_and_prefers_http() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("hub_old.json");
        let new = dir.path().join("hub_new.json");

        fs::write(
            &old,
            r#"{"pid":1,"httpPort":41000,"httpsPort":41001,"lsVersion":"2.37.0","csrfToken":"tok-old"}"#,
        )
        .unwrap();
        sleep(Duration::from_millis(20));
        fs::write(
            &new,
            r#"{"pid":2,"httpPort":52000,"httpsPort":52001,"lsVersion":"2.43.0","csrfToken":"tok-new"}"#,
        )
        .unwrap();

        let eps = discover_daemon_files(dir.path());
        assert_eq!(eps.len(), 4);
        assert_eq!(eps[0].scheme, "http");
        assert_eq!(eps[0].port, 52000);
        assert_eq!(eps[0].ls_version.as_deref(), Some("2.43.0"));
        assert!(!eps[0].redacted_label().contains("tok-new"));
        assert_eq!(eps[1].scheme, "https");
        assert_eq!(eps[1].port, 52001);
        assert_eq!(eps[2].port, 41000);
    }

    #[test]
    fn loopback_guard_rejects_remote_hosts() {
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("[::1]"));
        assert!(!is_loopback_host("192.168.1.5"));
        assert!(!is_loopback_host("evil.example.com"));
    }
}
