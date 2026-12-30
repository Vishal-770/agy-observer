use std::collections::HashMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use agy_core::{QuotaSnapshotRecord, SourceKind};
use anyhow::{Context, Result};
use chrono::Utc;
use serde::Deserialize;

use crate::accounts::{AccountMode, AccountProfile};
use crate::client::parse_valid_reset_ms;

#[derive(Debug, Default, Deserialize)]
struct CliUsageRoot {
    #[serde(default)]
    response: Option<String>,
    #[serde(default)]
    command: Option<CliCommand>,
}

#[derive(Debug, Default, Deserialize)]
struct CliCommand {
    #[serde(default)]
    data: Option<CliCommandData>,
}

#[derive(Debug, Default, Deserialize)]
struct CliCommandData {
    #[serde(default)]
    groups: Vec<CliGroup>,
}

#[derive(Debug, Default, Deserialize)]
struct CliGroup {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    buckets: Vec<CliBucket>,
}

#[derive(Debug, Default, Deserialize)]
struct CliBucket {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    remaining_fraction: Option<f64>,
    #[serde(default)]
    reset_time: Option<String>,
    #[serde(default)]
    disabled: bool,
}

/// Parses stdout from `agy -p "/usage" --output-format json`.
/// - Slices from first `{` to last `}` to survive noisy startup warnings.
/// - Falls back to tab-separated `response` lines if `command.data.groups` is empty.
/// - Preserves `disabled: true`, clamps fractions to `0.0..=1.0`, rejects invalid reset times.
pub fn parse_cli_usage_json(
    stdout: &str,
    account_label: &str,
    now_ms: i64,
) -> Result<Vec<QuotaSnapshotRecord>> {
    let start = stdout
        .find('{')
        .context("no JSON object found in agy /usage output")?;
    let end = stdout
        .rfind('}')
        .context("unterminated JSON object in agy /usage output")?;
    let slice = &stdout[start..=end];

    let root: CliUsageRoot =
        serde_json::from_str(slice).context("failed to parse agy /usage JSON")?;

    let mut out = Vec::new();
    if let Some(cmd) = root.command
        && let Some(data) = cmd.data
        && !data.groups.is_empty()
    {
        for g in data.groups {
            let group_name = g.name.unwrap_or_else(|| "Unnamed Group".to_string());
            for b in g.buckets {
                let bucket_id = b.id.or(b.name).unwrap_or_default();
                if bucket_id.is_empty() {
                    continue;
                }
                let rem = b
                    .remaining_fraction
                    .filter(|v| v.is_finite())
                    .map(|v| v.clamp(0.0, 1.0));
                let reset_ms = b.reset_time.as_deref().and_then(parse_valid_reset_ms);
                let window_label = b.window.unwrap_or_else(|| "unknown".to_string());
                out.push(QuotaSnapshotRecord {
                    account_label: account_label.to_string(),
                    timestamp_ms: now_ms,
                    group_name: group_name.clone(),
                    bucket_id,
                    window_label,
                    remaining_fraction: rem,
                    reset_time_ms: reset_ms,
                    disabled: b.disabled,
                    tier_name: None,
                    tier_multiplier: None,
                    source_kind: SourceKind::CliUsage,
                });
            }
        }
        return Ok(out);
    }

    // Fallback: parse tab-separated `response` lines: `group\tbucket\t99%\treset_time`
    if let Some(resp) = root.response {
        for line in resp.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 3 {
                continue;
            }
            let group_name = parts[0].trim();
            let bucket_name = parts[1].trim();
            let pct_str = parts[2].trim().trim_end_matches('%');
            let Ok(pct) = pct_str.parse::<f64>() else {
                continue;
            };
            let reset_ms = parts.get(3).and_then(|s| parse_valid_reset_ms(s));
            let lower_b = bucket_name.to_ascii_lowercase();
            let window_label = if lower_b.contains("5h") || lower_b.contains("five hour") {
                "5h"
            } else if lower_b.contains("week") {
                "weekly"
            } else {
                "unknown"
            };
            out.push(QuotaSnapshotRecord {
                account_label: account_label.to_string(),
                timestamp_ms: now_ms,
                group_name: group_name.to_string(),
                bucket_id: bucket_name.to_ascii_lowercase().replace(' ', "-"),
                window_label: window_label.to_string(),
                remaining_fraction: Some((pct / 100.0).clamp(0.0, 1.0)),
                reset_time_ms: reset_ms,
                disabled: false,
                tier_name: None,
                tier_multiplier: None,
                source_kind: SourceKind::CliUsage,
            });
        }
    }

    Ok(out)
}

/// Parses tab-separated stdout from `agy models`: `<model_id>\t<display_name>[\t...]`.
pub fn parse_cli_models_output(stdout: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw_line in stdout.lines() {
        let line = raw_line.rsplit('\r').next().unwrap_or(raw_line).trim();
        if line.is_empty() || line.starts_with("Fetching") {
            continue;
        }
        if let Some((id, rest)) = line.split_once('\t') {
            let name = rest.split('\t').next().unwrap_or(rest).trim();
            let id_t = id.trim();
            if !id_t.is_empty() && !name.is_empty() {
                out.push((id_t.to_string(), name.to_string()));
            }
        }
    }
    out
}

/// Runs `agy --log-file /dev/null --print-timeout 40s -p /usage --output-format json`
/// inside an isolated empty working directory so untrusted hooks/MCPs never execute.
pub fn run_cli_usage(
    account: &AccountProfile,
    timeout_secs: u64,
) -> Result<Vec<QuotaSnapshotRecord>> {
    let args = [
        "--log-file",
        "/dev/null",
        "--print-timeout",
        "40s",
        "-p",
        "/usage",
        "--output-format",
        "json",
    ];
    let stdout = run_agy_safe(account, &args, timeout_secs)?;
    parse_cli_usage_json(&stdout, &account.label, Utc::now().timestamp_millis())
}

/// Runs `agy models` safely inside an empty directory.
pub fn run_cli_models(
    account: &AccountProfile,
    timeout_secs: u64,
) -> Result<Vec<(String, String)>> {
    let stdout = run_agy_safe(account, &["models"], timeout_secs)?;
    Ok(parse_cli_models_output(&stdout))
}

fn run_agy_safe(account: &AccountProfile, args: &[&str], timeout_secs: u64) -> Result<String> {
    let empty_dir = tempfile::tempdir().context("failed to create empty workspace dir")?;
    let mut cmd = Command::new("agy");
    cmd.args(args)
        .current_dir(empty_dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("CI", "1")
        .env("DEBIAN_FRONTEND", "noninteractive")
        .env("BROWSER", "none")
        .env("ANTIGRAVITY_BROWSER", "none");

    // Account isolation trick: blank D-Bus + set SSH_CONNECTION so isolated profiles
    // read their own file-based OAuth token instead of the host desktop keyring.
    if account.mode == AccountMode::IsolatedHome {
        cmd.env("HOME", &account.home_dir)
            .env("DBUS_SESSION_BUS_ADDRESS", "")
            .env("SSH_CONNECTION", "127.0.0.1 1234");
    }

    let mut child = cmd.spawn().context("failed to spawn agy CLI")?;
    let mut stdout_pipe = child.stdout.take().context("missing stdout")?;
    let mut stderr_pipe = child.stderr.take().context("missing stderr")?;

    let out_handle = thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout_pipe.read_to_string(&mut s);
        s
    });
    let err_handle = thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr_pipe.read_to_string(&mut s);
        s
    });

    let deadline = Instant::now() + Duration::from_secs(timeout_secs.max(1));
    loop {
        match child.try_wait()? {
            Some(status) => {
                let out = out_handle.join().unwrap_or_default();
                let _err = err_handle.join().unwrap_or_default();
                if !status.success() && out.trim().is_empty() {
                    anyhow::bail!("agy CLI exited with {status}");
                }
                return Ok(out);
            }
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_handle.join();
                    let _ = err_handle.join();
                    anyhow::bail!("agy CLI timed out after {timeout_secs}s");
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Helper to build a map from `run_cli_models` pairs for quick lookup.
pub fn cli_models_map(pairs: &[(String, String)]) -> HashMap<String, String> {
    pairs.iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_noisy_stdout_disabled_and_invalid_resets() {
        let noisy = r#"WARN: startup notice
{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
  {"name":"Gemini Models","buckets":[
    {"id":"gemini-weekly","window":"weekly","remaining_fraction":1.2,"reset_time":"0001-01-01T00:00:00Z"},
    {"id":"gemini-5h","window":"5h","remaining_fraction":1.0,"disabled":true,"reset_time":"1970-01-01T00:00:00Z"}
  ]}
]}}}
trailing log"#;
        let snaps = parse_cli_usage_json(noisy, "host", 1_767_225_600_000).unwrap();
        assert_eq!(snaps.len(), 2);
        assert_eq!(snaps[0].remaining_fraction, Some(1.0)); // clamped
        assert_eq!(snaps[0].reset_time_ms, None); // Go zero time rejected
        assert!(snaps[1].disabled);
        assert_eq!(snaps[1].reset_time_ms, None); // epoch 0 rejected
    }

    #[test]
    fn falls_back_to_tab_separated_response() {
        let raw = r#"{"response":"Gemini Models\tWeekly Limit Remaining\t84%\t2026-12-31T12:00:00Z\nGemini Models\tFive Hour Limit Remaining\t50%\t"}"#;
        let snaps = parse_cli_usage_json(raw, "agy2", 1_767_225_600_000).unwrap();
        assert_eq!(snaps.len(), 2);
        assert!((snaps[0].remaining_fraction.unwrap() - 0.84).abs() < 1e-6);
        assert_eq!(snaps[0].window_label, "weekly");
        assert!(snaps[0].reset_time_ms.is_some());
        assert_eq!(snaps[1].window_label, "5h");
        assert_eq!(snaps[1].reset_time_ms, None);
    }

    #[test]
    fn parses_cli_models_stripping_progress_carriage_returns() {
        let raw = "Fetching...\rgemini-4-neon-medium\tGemini 4 Neon (Medium)\nclaude-sonnet-5-5\tClaude Sonnet 5.5\n";
        let pairs = parse_cli_models_output(raw);
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].0, "gemini-4-neon-medium");
        assert_eq!(pairs[1].1, "Claude Sonnet 5.5");
    }
}
