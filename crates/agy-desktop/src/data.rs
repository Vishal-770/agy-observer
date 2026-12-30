use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use agy_analytics::{
    BucketForecast, CalendarHeatmap, HeatmapMetric, HourOfDayHeatmap, KpiSummary,
    ModelBreakdownRow, QuantizeMode, QueryFilter, SessionSummaryRow, SubagentTreeNode, Tip,
    compute_all_forecasts, compute_calendar_heatmap, compute_hour_of_day_heatmap,
    compute_kpi_summary, compute_model_breakdown, compute_subagent_trees, compute_tips,
    compute_top_sessions,
};
use agy_core::{QuotaSnapshotRecord, redact_sensitive};
use agy_rpc::{BestAccountRec, rank_best_accounts};
use agy_sidecar::refresh_store_and_quota;
use agy_store::{ObserverStore, StoreSummary};
use anyhow::Result;
use chrono::{Duration as ChronoDuration, Local, Utc};

const QUOTA_LOOKBACK_DAYS: i64 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeriodOption {
    All,
    Today,
    Days7,
    Days14,
    Days30,
}

impl PeriodOption {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Today,
        Self::Days7,
        Self::Days14,
        Self::Days30,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Today => "Today",
            Self::Days7 => "7d",
            Self::Days14 => "14d",
            Self::Days30 => "30d",
        }
    }

    pub fn to_filter(self) -> QueryFilter {
        let today = Local::now().date_naive();
        match self {
            Self::All => QueryFilter::default(),
            Self::Today => {
                let d = today.format("%Y-%m-%d").to_string();
                QueryFilter::from_dates(Some(&d), Some(&d), None, None).unwrap_or_default()
            }
            Self::Days7 => {
                let s = (today - ChronoDuration::days(6))
                    .format("%Y-%m-%d")
                    .to_string();
                QueryFilter::from_dates(Some(&s), None, None, None).unwrap_or_default()
            }
            Self::Days14 => {
                let s = (today - ChronoDuration::days(13))
                    .format("%Y-%m-%d")
                    .to_string();
                QueryFilter::from_dates(Some(&s), None, None, None).unwrap_or_default()
            }
            Self::Days30 => {
                let s = (today - ChronoDuration::days(29))
                    .format("%Y-%m-%d")
                    .to_string();
                QueryFilter::from_dates(Some(&s), None, None, None).unwrap_or_default()
            }
        }
    }
}

pub const HEATMAP_METRICS: [(HeatmapMetric, &str); 7] = [
    (HeatmapMetric::Total, "Total"),
    (HeatmapMetric::NewInput, "Input"),
    (HeatmapMetric::CacheRead, "Cache"),
    (HeatmapMetric::Output, "Output"),
    (HeatmapMetric::Thinking, "Think"),
    (HeatmapMetric::CacheEfficiency, "Hit%"),
    (HeatmapMetric::Sessions, "Sessions"),
];

#[derive(Debug, Clone)]
pub struct AccountForecastGroup {
    pub account_label: String,
    pub tier_badge: String,
    pub forecasts: Vec<BucketForecast>,
}

/// Immutable snapshot pushed from the background worker thread to the GPUI UI thread.
#[derive(Debug, Clone)]
pub struct DesktopSnapshot {
    pub db_path_display: String,
    pub db_bytes: u64,
    pub kpi: KpiSummary,
    pub calendar: CalendarHeatmap,
    pub hour_matrix: HourOfDayHeatmap,
    pub models: Vec<ModelBreakdownRow>,
    pub sessions: Vec<SessionSummaryRow>,
    pub subagent_node_count: usize,
    pub account_forecasts: Vec<AccountForecastGroup>,
    pub best_accounts: Vec<BestAccountRec>,
    pub tips: Vec<Tip>,
    pub store_stats: StoreSummary,
    pub sync_error: Option<String>,
}

pub fn default_db_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".gemini")
        .join("config")
        .join("plugin_data")
        .join("agy-observer")
        .join("observer.db")
}

fn count_tree_nodes(node: &SubagentTreeNode) -> usize {
    1 + node.children.iter().map(count_tree_nodes).sum::<usize>()
}

pub fn load_snapshot(
    db_path: &Path,
    period: PeriodOption,
    metric: HeatmapMetric,
    search_query: &str,
    force_sync: bool,
) -> Result<DesktopSnapshot> {
    let mut store = ObserverStore::open(db_path)?;
    let _ = store.verify_and_heal_rollups();

    let mut sync_error = None;
    if force_sync {
        refresh_store_and_quota(&mut store, true);
    }

    let today = Local::now().date_naive();
    let now_ms = Utc::now().timestamp_millis();
    let filter = period.to_filter();

    let kpi = compute_kpi_summary(&store, &filter, None)?;
    let calendar = compute_calendar_heatmap(&store, 52, metric, QuantizeMode::Quartiles, today)?;
    let hour_matrix = compute_hour_of_day_heatmap(&store, 12)?;
    let models = compute_model_breakdown(&store, &filter, None)?;

    let all_sessions = compute_top_sessions(&store, &filter, 150)?;
    let sessions = if search_query.trim().is_empty() {
        all_sessions
    } else {
        match store.search_sessions_fts(search_query.trim(), 150) {
            Ok(ids) => {
                let allowed: HashSet<String> = ids.into_iter().collect();
                all_sessions
                    .into_iter()
                    .filter(|s| allowed.contains(&s.conversation_id))
                    .collect()
            }
            Err(e) => {
                sync_error = Some(format!("Search error: {e}"));
                Vec::new()
            }
        }
    };

    let trees = compute_subagent_trees(&store).unwrap_or_default();
    let subagent_node_count = trees.iter().map(count_tree_nodes).sum();

    let since_8d = now_ms - QUOTA_LOOKBACK_DAYS * 24 * 3_600_000;
    let all_snaps = store
        .load_quota_snapshots(None, Some(since_8d))
        .unwrap_or_default();
    let mut by_acct: HashMap<String, Vec<QuotaSnapshotRecord>> = HashMap::new();
    for s in all_snaps {
        by_acct.entry(s.account_label.clone()).or_default().push(s);
    }
    let mut acct_entries: Vec<_> = by_acct.into_iter().collect();
    acct_entries.sort_by(|a, b| a.0.cmp(&b.0));

    let account_forecasts = acct_entries
        .into_iter()
        .map(|(acct, snaps)| {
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
            let tier_badge = match (tier.is_empty(), mult.is_empty()) {
                (false, false) => format!("{tier} {mult}"),
                (false, true) => tier.to_string(),
                _ => String::new(),
            };
            let forecasts = compute_all_forecasts(&snaps, now_ms, 0.10);
            AccountForecastGroup {
                account_label: acct,
                tier_badge,
                forecasts,
            }
        })
        .collect();

    let latest_all = store.latest_quota_batch(None).unwrap_or_default();
    let mut latest_by_acct: HashMap<String, Vec<QuotaSnapshotRecord>> = HashMap::new();
    for s in latest_all {
        latest_by_acct
            .entry(s.account_label.clone())
            .or_default()
            .push(s);
    }
    let best_accounts = if latest_by_acct.len() > 1 {
        rank_best_accounts(&latest_by_acct)
    } else {
        Vec::new()
    };

    let tips = compute_tips(&store, 14).unwrap_or_default();
    let store_stats = store.summary_stats()?;
    let db_bytes = std::fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);

    Ok(DesktopSnapshot {
        db_path_display: redact_sensitive(&db_path.to_string_lossy()),
        db_bytes,
        kpi,
        calendar,
        hour_matrix,
        models,
        sessions,
        subagent_node_count,
        account_forecasts,
        best_accounts,
        tips,
        store_stats,
        sync_error,
    })
}

pub fn fmt_countdown(ms: i64) -> String {
    if ms <= 0 {
        return "now".to_string();
    }
    let secs = ms / 1000;
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours:02}h")
    } else if hours > 0 {
        format!("{hours}h {mins:02}m")
    } else {
        format!("{mins}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_core::{
        ClientType, MeasurementKind, PARSER_VERSION, SessionRecord, SourceKind, SourceRecord,
        TurnRecord,
    };
    use tempfile::TempDir;

    #[test]
    fn load_snapshot_reads_kpis_models_sessions_and_quota() {
        let dir = TempDir::new().expect("tempdir");
        let db_path = dir.path().join("observer.db");
        {
            let mut store = ObserverStore::open(&db_path).expect("open");
            let now_ms = Utc::now().timestamp_millis();
            let src_id = store
                .upsert_source(&SourceRecord {
                    id: None,
                    client_type: ClientType::Desktop,
                    root_path: "/tmp/desktop-src".into(),
                    account_label: "host".into(),
                    last_seen_at: now_ms,
                    status: "ok".into(),
                })
                .expect("src");
            store
                .upsert_session(&SessionRecord {
                    conversation_id: "conv-gpui-1".into(),
                    primary_source_id: src_id,
                    client_surfaces: vec!["desktop".into()],
                    account_label: "host".into(),
                    title: Some("GPUI verification".into()),
                    workspace_uri: None,
                    project_name: Some("agy-observer".into()),
                    agent_name: None,
                    parent_conversation_id: None,
                    spawner_conversation_id: None,
                    nesting_depth: 0,
                    is_coordinator: false,
                    started_at: Some(now_ms - 60_000),
                    last_activity_at: Some(now_ms - 1_000),
                    dominant_model: Some("model-alpha".into()),
                    status: Some("done".into()),
                })
                .expect("session");
            store
                .upsert_turns_batch(&[TurnRecord {
                    conversation_id: "conv-gpui-1".into(),
                    step_index: 1,
                    source_kind: SourceKind::ConvDb,
                    timestamp_ms: Some(now_ms - 10_000),
                    hour_bucket: Some(Local::now().format("%Y-%m-%dT%H").to_string()),
                    model_raw: Some("model-alpha".into()),
                    model_canonical: Some("model-alpha".into()),
                    model_enum: Some(100),
                    new_input_tokens: Some(1_000),
                    cache_read_tokens: Some(9_000),
                    cache_creation_tokens: None,
                    thinking_tokens: Some(100),
                    candidate_tokens: Some(200),
                    total_output_tokens: Some(300),
                    context_max_tokens: None,
                    ttft_ns: None,
                    stream_ns: None,
                    total_ns: None,
                    decode_tps: None,
                    tps_reject_reason: None,
                    is_checkpoint: false,
                    is_sidechain: false,
                    is_image_gen: false,
                    prompt_chars: Some(20),
                    prompt_text: None,
                    error_code: None,
                    measurement_kind: MeasurementKind::Observed,
                    parser_version: PARSER_VERSION,
                }])
                .expect("turn");
            store
                .insert_quota_snapshots(&[QuotaSnapshotRecord {
                    account_label: "host".into(),
                    timestamp_ms: now_ms - 1_000,
                    group_name: "Pool A".into(),
                    bucket_id: "pool-a-5h".into(),
                    window_label: "5h".into(),
                    remaining_fraction: Some(0.5),
                    reset_time_ms: Some(now_ms + 3_600_000),
                    disabled: false,
                    tier_name: Some("Plan X".into()),
                    tier_multiplier: Some("1x".into()),
                    source_kind: SourceKind::Rpc,
                }])
                .expect("quota");
        }

        let snap = load_snapshot(&db_path, PeriodOption::All, HeatmapMetric::Total, "", false)
            .expect("snapshot");
        assert_eq!(snap.kpi.sessions, 1);
        assert_eq!(snap.kpi.turns, 1);
        assert_eq!(snap.models.len(), 1);
        assert_eq!(snap.sessions.len(), 1);
        assert_eq!(snap.account_forecasts.len(), 1);
        assert_eq!(snap.calendar.weeks, 52);
    }
}
