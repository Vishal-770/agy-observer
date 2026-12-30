use std::collections::{HashMap, HashSet};

use agy_analytics::{
    HeatmapMetric, QuantizeMode, QueryFilter, SubagentTreeNode, compute_all_forecasts,
    compute_calendar_heatmap, compute_hour_of_day_heatmap, compute_kpi_summary,
    compute_model_breakdown, compute_session_detail, compute_subagent_trees, compute_tips,
    compute_top_sessions,
};
use agy_collect::Collector;
use agy_core::QuotaSnapshotRecord;
use agy_rpc::{LsClient, discover_default_endpoints, rank_best_accounts};
use agy_store::ObserverStore;
use anyhow::Result;
use chrono::{Duration as ChronoDuration, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::delta::{StepItem, compute_step_delta, hash_steps_revision};
use crate::skills::build_skills_and_tools_report;

const QUOTA_LOOKBACK_DAYS: i64 = 8;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SnapshotParams {
    pub period: String,
    pub metric: String,
    pub query: Option<String>,
    pub conversation_id: Option<String>,
    pub scope: String,
    pub step_revision: Option<String>,
}

pub fn parse_period_filter(period: &str) -> QueryFilter {
    let today = Local::now().date_naive();
    match period.trim().to_ascii_lowercase().as_str() {
        "today" => {
            let d = today.format("%Y-%m-%d").to_string();
            QueryFilter::from_dates(Some(&d), Some(&d), None, None).unwrap_or_default()
        }
        "7d" => {
            let s = (today - ChronoDuration::days(6))
                .format("%Y-%m-%d")
                .to_string();
            QueryFilter::from_dates(Some(&s), None, None, None).unwrap_or_default()
        }
        "14d" => {
            let s = (today - ChronoDuration::days(13))
                .format("%Y-%m-%d")
                .to_string();
            QueryFilter::from_dates(Some(&s), None, None, None).unwrap_or_default()
        }
        "30d" => {
            let s = (today - ChronoDuration::days(29))
                .format("%Y-%m-%d")
                .to_string();
            QueryFilter::from_dates(Some(&s), None, None, None).unwrap_or_default()
        }
        _ => QueryFilter::default(),
    }
}

pub fn parse_heatmap_metric(metric: &str) -> HeatmapMetric {
    match metric.trim().to_ascii_lowercase().as_str() {
        "input" | "new-input" | "new_input" => HeatmapMetric::NewInput,
        "cached" | "cache-read" | "cache_read" => HeatmapMetric::CacheRead,
        "output" => HeatmapMetric::Output,
        "thinking" => HeatmapMetric::Thinking,
        "cache-efficiency" | "cache_efficiency" => HeatmapMetric::CacheEfficiency,
        "sessions" => HeatmapMetric::Sessions,
        _ => HeatmapMetric::Total,
    }
}

fn count_tree_nodes(node: &SubagentTreeNode) -> usize {
    1 + node.children.iter().map(count_tree_nodes).sum::<usize>()
}

/// Runs an incremental local store sync plus best-effort live Language Server quota poll.
pub fn refresh_store_and_quota(store: &mut ObserverStore, force_quota_refresh: bool) {
    let collector = Collector::from_default_env(false);
    let _ = collector.sync_all(store);

    let endpoints = discover_default_endpoints();
    if let Some(client) = LsClient::connect_first_alive(&endpoints) {
        let status = client.get_user_status().ok();
        let tier_name = status.as_ref().and_then(|s| s.tier_name.as_deref());
        let tier_mult = status.as_ref().and_then(|s| s.tier_multiplier.as_deref());

        let rpc_models = client
            .get_available_models(force_quota_refresh)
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

        if let Ok(res) =
            client.retrieve_user_quota_summary("host", tier_name, tier_mult, force_quota_refresh)
            && !res.is_empty_groups
            && !res.snapshots.is_empty()
        {
            let _ = store.insert_quota_snapshots(&res.snapshots);
        }
    }
}

/// Builds a normalized JSON snapshot for both Sidecar HTTP and MCP App surfaces.
/// Returns `(payload, new_step_revision, current_steps)`.
pub fn build_dashboard_snapshot(
    store: &ObserverStore,
    params: &SnapshotParams,
    prev_steps: Option<(&str, &[StepItem])>,
) -> Result<(Value, String, Vec<StepItem>)> {
    let today = Local::now().date_naive();
    let now_ms = Utc::now().timestamp_millis();
    let filter = parse_period_filter(&params.period);
    let metric = parse_heatmap_metric(&params.metric);

    let kpi = compute_kpi_summary(store, &filter, None)?;
    let calendar = compute_calendar_heatmap(store, 52, metric, QuantizeMode::Quartiles, today)?;
    let hourly_matrix = compute_hour_of_day_heatmap(store, 12)?;
    let models = compute_model_breakdown(store, &filter, None)?;

    let all_sessions = compute_top_sessions(store, &filter, 2_000)?;
    let sessions = match params.query.as_deref().map(str::trim) {
        Some(q) if !q.is_empty() => match store.search_sessions_fts(q, 2_000) {
            Ok(ids) => {
                let allowed: HashSet<String> = ids.into_iter().collect();
                all_sessions
                    .into_iter()
                    .filter(|s| allowed.contains(&s.conversation_id))
                    .collect()
            }
            Err(_) => Vec::new(),
        },
        _ => all_sessions,
    };

    let trees = compute_subagent_trees(store).unwrap_or_default();
    let subagent_node_count: usize = trees.iter().map(count_tree_nodes).sum();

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

    let account_forecasts: Vec<Value> = acct_entries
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
            json!({
                "accountLabel": acct,
                "tierBadge": tier_badge,
                "forecasts": forecasts,
            })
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

    let tips = compute_tips(store, 14).unwrap_or_default();

    // Active conversation steps + revision/delta negotiation
    let active_conv_id = params
        .conversation_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| sessions.first().map(|s| s.conversation_id.clone()));

    let mut curr_steps: Vec<StepItem> = Vec::new();
    let mut active = false;
    let mut active_session_summary: Option<Value> = None;
    if let Some(cid) = active_conv_id.as_deref()
        && let Ok(Some(detail)) = compute_session_detail(store, cid)
    {
        if let Some(ts) = detail.summary.last_activity_at {
            active = now_ms.saturating_sub(ts) <= 120_000;
        }
        let cp_count = detail.steps.iter().filter(|st| st.is_checkpoint).count();
        active_session_summary = Some(json!({
            "conversation_id": detail.summary.conversation_id,
            "title": detail.summary.title,
            "project_name": detail.summary.project_name,
            "agent_name": detail.summary.agent_name,
            "client_surfaces": detail.summary.client_surfaces,
            "dominant_model": detail.summary.dominant_model,
            "turns": detail.summary.turns,
            "totals": detail.summary.totals,
            "cache_hit_pct": detail.summary.cache_hit_pct,
            "last_activity_at": detail.summary.last_activity_at,
            "checkpoints": cp_count,
        }));
        curr_steps = detail
            .steps
            .into_iter()
            .map(|st| StepItem {
                step_index: st.step_index,
                timestamp_ms: st.timestamp_ms,
                model: st.model,
                new_input_tokens: st.new_input_tokens,
                cache_read_tokens: st.cache_read_tokens,
                thinking_tokens: st.thinking_tokens,
                candidate_tokens: st.candidate_tokens,
                total_output_tokens: st.total_output_tokens,
                is_checkpoint: st.is_checkpoint,
                measurement_kind: st.measurement_kind,
            })
            .collect();
    }

    let live_context = if let Some(cid) = active_conv_id.as_deref() {
        let eps = discover_default_endpoints();
        LsClient::connect_first_alive(&eps)
            .and_then(|client| client.get_context_breakdown(cid).ok().flatten())
    } else {
        None
    };
    let context_report = build_skills_and_tools_report(None, live_context, kpi.turns);

    let new_rev = hash_steps_revision(&curr_steps);
    let mut payload = json!({
        "generatedAtMs": now_ms,
        "scope": if params.scope.is_empty() { "full" } else { params.scope.as_str() },
        "active": active,
        "activeConversationId": active_conv_id,
        "activeSessionSummary": active_session_summary,
        "kpi": kpi,
        "calendar": calendar,
        "hourlyMatrix": hourly_matrix,
        "models": models,
        "sessions": sessions,
        "subagentNodeCount": subagent_node_count,
        "accountForecasts": account_forecasts,
        "bestAccounts": best_accounts,
        "tips": tips,
        "contextReport": context_report,
        "stepRevision": new_rev,
    });

    let requested_rev = params.step_revision.as_deref().filter(|s| !s.is_empty());
    let obj = payload.as_object_mut().expect("object");
    if requested_rev == Some(new_rev.as_str()) {
        obj.insert("stepsUnchanged".to_string(), json!(true));
    } else if let (Some(req_rev), Some((cached_rev, cached_steps))) = (requested_rev, prev_steps)
        && req_rev == cached_rev
        && let Some(delta) = compute_step_delta(cached_steps, &curr_steps, cached_rev, &new_rev)
    {
        obj.insert("stepDelta".to_string(), serde_json::to_value(delta)?);
    } else {
        obj.insert("steps".to_string(), serde_json::to_value(&curr_steps)?);
    }

    Ok((payload, new_rev, curr_steps))
}
