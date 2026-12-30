use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use agy_analytics::{
    ColorMode, ExportFormat, ForecastStatus, HeatmapMetric, QuantizeMode, QueryFilter,
    compute_all_forecasts, compute_calendar_heatmap, compute_kpi_summary, compute_model_breakdown,
    export_models, export_overview, render_calendar_terminal, render_quota_bar,
};
use agy_core::{QuotaSnapshotRecord, atomic_write_bytes, redact_sensitive};
use agy_rpc::{
    LsClient, discover_accounts, discover_default_endpoints, rank_best_accounts, run_cli_usage,
};
use agy_store::ObserverStore;
use anyhow::Result;
use chrono::{Local, Utc};

/// Runs one quota refresh cycle against the live Language Server (preferred)
/// or the safe `agy -p "/usage"` CLI fallback, also dynamically syncing model
/// catalog entries and backfilling any remaining `unknown-model-<enum>` turns.
pub fn poll_quota_once(
    store: &mut ObserverStore,
    refresh: bool,
    all_accounts: bool,
) -> (Option<String>, Option<String>, String) {
    let mut empty_groups_notice: Option<String> = None;
    let fetch_note: Option<String>;
    let ls_badge: String;

    let endpoints = discover_default_endpoints();
    if let Some(client) = LsClient::connect_first_alive(&endpoints) {
        let status = client.get_user_status().ok();
        let tier_name = status.as_ref().and_then(|s| s.tier_name.as_deref());
        let tier_mult = status.as_ref().and_then(|s| s.tier_multiplier.as_deref());

        // Dynamically sync model catalog & backfill any remaining `unknown-model-<enum>`.
        let rpc_models = client
            .get_available_models(refresh)
            .or_else(|_| client.get_cascade_model_configs())
            .unwrap_or_default();
        if !rpc_models.is_empty() {
            let mut learned = HashMap::new();
            for entry in &rpc_models {
                let _ = store.upsert_model_registry(entry);
                if let Some(eid) = entry.enum_id {
                    learned.insert(eid, entry.model_key.clone());
                }
            }
            if !learned.is_empty() && store.backfill_unknown_enums(&learned).unwrap_or(0) > 0 {
                let _ = store.rebuild_rollups();
            }
        }

        match client.retrieve_user_quota_summary("host", tier_name, tier_mult, refresh) {
            Ok(res) => {
                if res.is_empty_groups {
                    empty_groups_notice = Some(res.description.unwrap_or_else(|| {
                        "No quota groups returned (Workspace/Enterprise/PAYG account).".to_string()
                    }));
                } else if !res.snapshots.is_empty() {
                    let _ = store.insert_quota_snapshots(&res.snapshots);
                }
                fetch_note = Some(format!(
                    "source=ls_rpc {}",
                    client.endpoint().redacted_label()
                ));
                ls_badge = format!("LS {}", client.endpoint().redacted_label());
            }
            Err(e) => {
                fetch_note = Some(format!(
                    "ls_rpc error: {}",
                    redact_sensitive(&e.to_string())
                ));
                ls_badge = "LS err".to_string();
            }
        }
    } else {
        // Fallback to safe `agy -p "/usage"` CLI runner.
        let home = default_home();
        let profiles = if all_accounts {
            discover_accounts(&home)
        } else {
            discover_accounts(&home).into_iter().take(1).collect()
        };
        let mut total_snaps = 0usize;
        for prof in &profiles {
            if let Ok(snaps) = run_cli_usage(prof, 40)
                && !snaps.is_empty()
                && let Ok(n) = store.insert_quota_snapshots(&snaps)
            {
                total_snaps += n;
            }
        }
        if total_snaps > 0 {
            fetch_note = Some(format!("source=cli_usage ({total_snaps} buckets)"));
            ls_badge = "CLI".to_string();
        } else {
            fetch_note =
                Some("source=offline (LS unavailable and agy CLI returned no buckets)".to_string());
            ls_badge = "offline".to_string();
        }
    }

    (fetch_note, empty_groups_notice, ls_badge)
}

pub fn run_quota_cmd(
    store: &mut ObserverStore,
    refresh: bool,
    offline: bool,
    all_accounts: bool,
    as_json: bool,
) -> Result<()> {
    let (fetch_note, empty_groups_notice) = if !offline {
        let (note, notice, _badge) = poll_quota_once(store, refresh, all_accounts);
        (note, notice)
    } else {
        (None, None)
    };

    let now_ms = Utc::now().timestamp_millis();
    let since_8d = now_ms - 8 * 24 * 3_600_000;
    let all_snaps = store.load_quota_snapshots(None, Some(since_8d))?;

    let mut by_acct: HashMap<String, Vec<QuotaSnapshotRecord>> = HashMap::new();
    for s in all_snaps {
        by_acct.entry(s.account_label.clone()).or_default().push(s);
    }

    let latest_all = store.latest_quota_batch(None)?;
    let mut latest_by_acct: HashMap<String, Vec<QuotaSnapshotRecord>> = HashMap::new();
    for s in latest_all {
        latest_by_acct
            .entry(s.account_label.clone())
            .or_default()
            .push(s);
    }
    let best_recs = if latest_by_acct.len() > 1 {
        rank_best_accounts(&latest_by_acct)
    } else {
        Vec::new()
    };

    if as_json {
        let mut forecasts_by_acct = serde_json::Map::new();
        for (acct, snaps) in &by_acct {
            let f = compute_all_forecasts(snaps, now_ms, 0.10);
            forecasts_by_acct.insert(acct.clone(), serde_json::to_value(f)?);
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "note": fetch_note,
                "empty_groups_notice": empty_groups_notice,
                "accounts": forecasts_by_acct,
                "best_accounts": best_recs,
            }))?
        );
        return Ok(());
    }

    if let Some(note) = fetch_note {
        println!("Quota ({note})");
    }
    if let Some(notice) = empty_groups_notice {
        println!("  Note: {notice}");
    }
    if by_acct.is_empty() {
        println!(
            "No quota snapshots recorded yet. Run `agy-observer quota --refresh` with Antigravity running or `agy` installed."
        );
        return Ok(());
    }

    if !best_recs.is_empty() {
        println!("\nBest Account Recommendations:");
        for r in &best_recs {
            let wk_s = r
                .weekly_pct
                .map_or(String::new(), |w| format!(" · Wk {w:.0}%"));
            println!(
                "  {} -> {} (eff {:.0}%{wk_s})",
                r.group_name, r.account_label, r.effective_pct
            );
        }
    }

    let mut accounts: Vec<_> = by_acct.into_iter().collect();
    accounts.sort_by(|a, b| a.0.cmp(&b.0));
    for (acct, snaps) in accounts {
        let tier = snaps
            .iter()
            .rev()
            .find_map(|s| s.tier_name.as_deref())
            .unwrap_or("");
        let mult = snaps
            .iter()
            .rev()
            .find_map(|s| s.tier_multiplier.as_deref())
            .unwrap_or("");
        let badge = match (tier.is_empty(), mult.is_empty()) {
            (false, false) => format!(" · {tier} {mult}"),
            (false, true) => format!(" · {tier}"),
            _ => String::new(),
        };
        println!("\n[{acct}{badge}]");
        let forecasts = compute_all_forecasts(&snaps, now_ms, 0.10);
        for f in forecasts {
            if f.disabled {
                println!("  {:<36} [DISABLED]", f.display_label);
                continue;
            }
            let frac = f.remaining_fraction.unwrap_or(0.0);
            let bar = render_quota_bar(frac, 16);
            let reset_txt = f
                .reset_time_ms
                .map(|rt| format_countdown(rt - now_ms))
                .unwrap_or_else(|| "N/A".to_string());
            let eta_txt = match (f.status, f.empty_at_ms) {
                (ForecastStatus::WillRunOut, Some(eta)) => {
                    format!(" · empty in {}", format_countdown(eta - now_ms))
                }
                _ => String::new(),
            };
            let rate_txt = f
                .rate_per_hour
                .map(|r| format!(" · {:.1}%/h", r * 100.0))
                .unwrap_or_default();
            println!(
                "  {:<36} {} {:>5.1}%  reset {:<9} [{}{}]",
                f.display_label,
                bar,
                frac * 100.0,
                reset_txt,
                f.status.as_str(),
                if !eta_txt.is_empty() {
                    eta_txt
                } else {
                    rate_txt
                }
            );
        }
    }

    Ok(())
}

/// Compact one-line statusline formatter for `agy` CLI / tmux / starship.
/// Always exits `0` (prevents CLI's 30-failure circuit breaker).
pub fn run_statusline_cmd(store: &ObserverStore) {
    let _stdin = read_stdin_timeout(220);
    let today = Local::now().date_naive().format("%Y-%m-%d").to_string();
    let filter = QueryFilter::from_dates(Some(&today), Some(&today), None, None).ok();
    let kpi = filter
        .as_ref()
        .and_then(|f| compute_kpi_summary(store, f, None).ok());

    let mut parts = Vec::new();
    if let Some(k) = kpi {
        let tot = k.totals.total_tokens();
        let cache = k
            .cache_hit_pct
            .map(|c| format!(" · {c:.0}% cache"))
            .unwrap_or_default();
        parts.push(format!(
            "AGY {}{cache}",
            agy_analytics::export::fmt_num(tot)
        ));
    } else {
        parts.push("AGY".to_string());
    }

    if let Ok(latest) = store.latest_quota_batch(Some("host")) {
        for s in latest.into_iter().filter(|b| !b.disabled).take(4) {
            if let Some(rf) = s.remaining_fraction {
                let short_g: String = s
                    .group_name
                    .split_whitespace()
                    .next()
                    .unwrap_or("Q")
                    .chars()
                    .take(4)
                    .collect();
                parts.push(format!("{short_g} {} {:.0}%", s.window_label, rf * 100.0));
            }
        }
    }

    println!("{}", parts.join(" · "));
}

/// Opt-in `PreInvocation` CLI hook: handles `#usage`, `#quota`, `#models`, `#heatmap`
/// with zero LLM calls (`terminationBehavior: "terminate"`).
pub fn run_hook_cmd(store: &mut ObserverStore) -> Result<()> {
    let input = read_stdin_timeout(300).unwrap_or_default();
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&input) else {
        println!("{{}}");
        return Ok(());
    };
    let inv_num = val
        .get("invocationNum")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    if inv_num > 0 {
        println!("{{}}");
        return Ok(());
    }
    let prompt = val
        .get("userMessage")
        .or_else(|| val.get("prompt"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();

    let report = if prompt.starts_with("#usage") {
        let kpi = compute_kpi_summary(store, &QueryFilter::default(), None)?;
        Some(export_overview(&kpi, ExportFormat::Markdown)?)
    } else if prompt.starts_with("#models") {
        let rows = compute_model_breakdown(store, &QueryFilter::default(), None)?;
        Some(export_models(&rows, ExportFormat::Markdown)?)
    } else if prompt.starts_with("#heatmap") {
        let hm = compute_calendar_heatmap(
            store,
            16,
            HeatmapMetric::Total,
            QuantizeMode::Quartiles,
            Local::now().date_naive(),
        )?;
        Some(render_calendar_terminal(&hm, ColorMode::Ascii))
    } else if prompt.starts_with("#quota") {
        let snaps = store.latest_quota_batch(Some("host"))?;
        let mut msg = String::from("AGY Quota Snapshot:\n");
        for s in snaps {
            let pct = s
                .remaining_fraction
                .map_or("N/A".to_string(), |r| format!("{:.1}%", r * 100.0));
            msg.push_str(&format!("- {} ({}): {pct}\n", s.group_name, s.window_label));
        }
        Some(msg)
    } else {
        None
    };

    if let Some(user_message) = report {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({
                "injectSteps": [{ "errorMessage": { "userMessage": user_message } }],
                "terminationBehavior": "terminate"
            }))?
        );
    } else {
        println!("{{}}");
    }
    Ok(())
}

pub fn run_timer_cmd(action: &str, interval: u32) -> Result<()> {
    const VALID: [u32; 12] = [1, 2, 3, 4, 5, 6, 10, 12, 15, 20, 30, 60];
    if !VALID.contains(&interval) {
        anyhow::bail!("interval must be a divisor of 60 ({VALID:?}), got {interval}");
    }

    let exe = std::env::current_exe()?;
    let abs_exe = std::path::absolute(&exe)?;

    #[cfg(target_os = "linux")]
    {
        let cfg_home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_home().join(".config"));
        let unit_dir = cfg_home.join("systemd").join("user");
        let svc_path = unit_dir.join("agy-observer.service");
        let tmr_path = unit_dir.join("agy-observer.timer");

        match action {
            "install" => {
                let exe_esc = encode_systemd_exec(&abs_exe);
                let on_cal = if interval == 60 {
                    "*:00".to_string()
                } else {
                    format!("*:0/{interval}")
                };
                let svc = format!(
                    "[Unit]\nDescription=AGY Observer quota sampler\n\n[Service]\nType=oneshot\nTimeoutStartSec=30s\nExecStart=\"{exe_esc}\" quota --refresh\n"
                );
                let tmr = format!(
                    "[Unit]\nDescription=AGY Observer periodic quota sampler ({interval}m)\n\n[Timer]\nOnCalendar={on_cal}\nPersistent=true\nAccuracySec=30s\n\n[Install]\nWantedBy=timers.target\n"
                );
                atomic_write_bytes(&svc_path, svc.as_bytes())?;
                atomic_write_bytes(&tmr_path, tmr.as_bytes())?;
                println!("Wrote {}\nWrote {}", svc_path.display(), tmr_path.display());
                println!(
                    "Enable with:\n  systemctl --user daemon-reload && systemctl --user enable --now agy-observer.timer"
                );
            }
            "status" => {
                println!(
                    "service exists: {} ({})\ntimer exists:   {} ({})",
                    svc_path.is_file(),
                    svc_path.display(),
                    tmr_path.is_file(),
                    tmr_path.display()
                );
            }
            "uninstall" => {
                let _ = std::fs::remove_file(&tmr_path);
                let _ = std::fs::remove_file(&svc_path);
                println!("Removed systemd user unit files.");
            }
            other => {
                anyhow::bail!("unknown timer action '{other}' (expected install|status|uninstall)")
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let plist_path = default_home()
            .join("Library")
            .join("LaunchAgents")
            .join("com.agy-observer.collect.plist");
        match action {
            "install" => {
                let secs = interval * 60;
                let exe_xml = xml_escape(&abs_exe.to_string_lossy());
                let plist = format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>com.agy-observer.collect</string>\n<key>ProgramArguments</key><array><string>{exe_xml}</string><string>quota</string><string>--refresh</string></array>\n<key>StartInterval</key><integer>{secs}</integer>\n<key>RunAtLoad</key><true/>\n</dict></plist>\n"
                );
                atomic_write_bytes(&plist_path, plist.as_bytes())?;
                println!("Wrote {}", plist_path.display());
                println!(
                    "Load with:\n  launchctl bootstrap gui/$(id -u) \"{}\"",
                    plist_path.display()
                );
            }
            "status" => {
                println!(
                    "plist exists: {} ({})",
                    plist_path.is_file(),
                    plist_path.display()
                );
            }
            "uninstall" => {
                let _ = std::fs::remove_file(&plist_path);
                println!("Removed LaunchAgent plist.");
            }
            other => {
                anyhow::bail!("unknown timer action '{other}' (expected install|status|uninstall)")
            }
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (action, abs_exe);
        println!(
            "Timer installation is currently supported on Linux (systemd) and macOS (launchd)."
        );
    }

    Ok(())
}

#[cfg(target_os = "linux")]
fn encode_systemd_exec(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('%', "%%")
        .replace('"', "\\\"")
        .replace('$', "$$")
}

#[cfg(target_os = "macos")]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn read_stdin_timeout(timeout_ms: u64) -> Option<String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = String::new();
        let _ = std::io::stdin().read_to_string(&mut buf);
        let _ = tx.send(buf);
    });
    rx.recv_timeout(Duration::from_millis(timeout_ms)).ok()
}

pub(crate) fn format_countdown(ms: i64) -> String {
    if ms <= 0 {
        return "now".to_string();
    }
    let total_secs = ms / 1000;
    let days = total_secs / 86_400;
    let hours = (total_secs % 86_400) / 3_600;
    let mins = (total_secs % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours:02}h")
    } else if hours > 0 {
        format!("{hours}h {mins:02}m")
    } else {
        format!("{mins}m")
    }
}

fn default_home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}
