use std::collections::{HashMap, HashSet};

use agy_analytics::{
    HeatmapMetric, QuantizeMode, QueryFilter, SubagentTreeNode, compute_all_forecasts,
    compute_calendar_heatmap, compute_grouped_sessions_and_projects, compute_hour_of_day_heatmap,
    compute_kpi_summary, compute_model_breakdown, compute_session_detail, compute_subagent_trees,
    compute_tips, compute_top_sessions,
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
    let fts_allowed: Option<HashSet<String>> = params
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(|q| {
            store
                .search_sessions_fts(q, 2_000)
                .unwrap_or_default()
                .into_iter()
                .collect()
        });
    let sessions = match (&fts_allowed, params.query.as_deref().map(str::trim)) {
        (Some(allowed), Some(q)) if !q.is_empty() => {
            let ql = q.to_lowercase();
            all_sessions
                .into_iter()
                .filter(|s| {
                    allowed.contains(&s.conversation_id)
                        || s.conversation_id.to_lowercase().contains(&ql)
                        || s.title
                            .as_deref()
                            .is_some_and(|t| t.to_lowercase().contains(&ql))
                        || s.project_name
                            .as_deref()
                            .is_some_and(|p| p.to_lowercase().contains(&ql))
                        || s.dominant_model
                            .as_deref()
                            .is_some_and(|m| m.to_lowercase().contains(&ql))
                })
                .collect()
        }
        _ => all_sessions,
    };

    let trees = compute_subagent_trees(store).unwrap_or_default();
    let subagent_node_count: usize = trees.iter().map(count_tree_nodes).sum();

    let (all_grouped, projects) = compute_grouped_sessions_and_projects(store, &filter)?;
    let grouped_sessions = match (&fts_allowed, params.query.as_deref().map(str::trim)) {
        (Some(allowed), Some(q)) if !q.is_empty() => {
            let ql = q.to_lowercase();
            all_grouped
                .into_iter()
                .filter(|g| {
                    allowed.contains(&g.conversation_id)
                        || g.conversation_id.to_lowercase().contains(&ql)
                        || g.title
                            .as_deref()
                            .is_some_and(|t| t.to_lowercase().contains(&ql))
                        || g.project_name
                            .as_deref()
                            .is_some_and(|p| p.to_lowercase().contains(&ql))
                        || g.dominant_model
                            .as_deref()
                            .is_some_and(|m| m.to_lowercase().contains(&ql))
                        || g.subagents.iter().any(|s| {
                            allowed.contains(&s.conversation_id)
                                || s.agent_name
                                    .as_deref()
                                    .is_some_and(|a| a.to_lowercase().contains(&ql))
                                || s.title
                                    .as_deref()
                                    .is_some_and(|t| t.to_lowercase().contains(&ql))
                        })
                })
                .collect()
        }
        _ => all_grouped,
    };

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
    let mut resolved_conv_id: Option<String> = active_conv_id.clone();
    if let Some(cid) = active_conv_id.as_deref()
        && let Ok(Some(detail)) = compute_session_detail(store, cid)
    {
        resolved_conv_id = Some(detail.summary.conversation_id.clone());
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

    let (live_context, rpc_turn_usage) = if let Some(cid) = resolved_conv_id.as_deref() {
        let eps = discover_default_endpoints();
        LsClient::connect_first_alive(&eps)
            .and_then(|client| client.get_context_and_turn_usage(cid).ok())
            .unwrap_or((None, Vec::new()))
    } else {
        (None, Vec::new())
    };

    // Enrich legacy `.pb` sessions (0 observed tokens locally) with exact observed LS RPC usage.
    let local_has_tokens = curr_steps.iter().any(|st| {
        st.new_input_tokens.unwrap_or(0) > 0
            || st.cache_read_tokens.unwrap_or(0) > 0
            || st.total_output_tokens.unwrap_or(0) > 0
    });
    let mut rpc_enriched = false;
    if !local_has_tokens && !rpc_turn_usage.is_empty() {
        rpc_enriched = true;
        let mut model_counts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut new_in: i64 = 0;
        let mut cache_r: i64 = 0;
        let mut think: i64 = 0;
        let mut cand: i64 = 0;
        let mut out_tot: i64 = 0;

        let enum_map = store.load_enum_map().unwrap_or_default();
        let mut enriched: Vec<StepItem> = Vec::with_capacity(rpc_turn_usage.len());
        for u in rpc_turn_usage {
            let model_norm = u.model_raw.as_deref().map(|raw| {
                if let Some(enum_id) = agy_core::model::parse_model_enum_str(raw) {
                    enum_map
                        .get(&enum_id)
                        .cloned()
                        .unwrap_or_else(|| agy_core::model::format_unknown_enum(enum_id))
                } else {
                    agy_core::model::normalize_model_slug(raw)
                }
            });
            if let Some(m) = &model_norm {
                *model_counts.entry(m.clone()).or_insert(0) += 1;
            }
            let inp = u.input_tokens.map(|v| v.max(0) as u64);
            let cac = u.cache_read_tokens.map(|v| v.max(0) as u64);
            let thk = u.thinking_tokens.map(|v| v.max(0) as u64);
            let cnd = u.candidate_tokens.map(|v| v.max(0) as u64);
            let out = u
                .output_tokens
                .map(|v| v.max(0) as u64)
                .or_else(|| match (thk, cnd) {
                    (Some(a), Some(b)) => Some(a + b),
                    (a, b) => a.or(b),
                });

            new_in += inp.unwrap_or(0) as i64;
            cache_r += cac.unwrap_or(0) as i64;
            think += thk.unwrap_or(0) as i64;
            cand += cnd.unwrap_or(0) as i64;
            out_tot += out.unwrap_or(0) as i64;

            enriched.push(StepItem {
                step_index: u.step_index,
                timestamp_ms: None,
                model: model_norm,
                new_input_tokens: inp,
                cache_read_tokens: cac,
                thinking_tokens: thk,
                candidate_tokens: cnd,
                total_output_tokens: out,
                is_checkpoint: false,
                measurement_kind: "observed".to_string(),
            });
        }
        curr_steps = enriched;

        let dominant_model = model_counts
            .into_iter()
            .max_by_key(|(_, c)| *c)
            .map(|(m, _)| m);
        let denom = new_in + cache_r;
        let cache_hit_pct = if denom > 0 {
            Some((cache_r as f64 / denom as f64) * 100.0)
        } else {
            None
        };
        if let Some(summary_val) = active_session_summary.as_mut()
            && let Some(obj) = summary_val.as_object_mut()
        {
            obj.insert("turns".to_string(), json!(curr_steps.len()));
            obj.insert("dominant_model".to_string(), json!(dominant_model));
            obj.insert("cache_hit_pct".to_string(), json!(cache_hit_pct));
            obj.insert(
                "totals".to_string(),
                json!({
                    "new_input_tokens": new_in,
                    "cache_read_tokens": cache_r,
                    "cache_creation_tokens": 0,
                    "thinking_tokens": think,
                    "candidate_tokens": cand,
                    "total_output_tokens": out_tot,
                }),
            );
        }
    }

    // Attach rolled-up subagent info (or parent link) from UNFILTERED hierarchy using full UUID.
    if let (Some(cid), Some(summary_val)) =
        (resolved_conv_id.as_deref(), active_session_summary.as_mut())
        && let Some(obj) = summary_val.as_object_mut()
    {
        let (unfiltered_grouped, _) =
            compute_grouped_sessions_and_projects(store, &QueryFilter::default())
                .unwrap_or_default();
        if let Some(g) = unfiltered_grouped.iter().find(|g| g.conversation_id == cid) {
            obj.insert("subagent_count".to_string(), json!(g.subagent_count));
            obj.insert("subagents".to_string(), json!(g.subagents));
            // Do not clobber RPC-recovered legacy `.pb` totals with DB zeros.
            if !rpc_enriched {
                obj.insert("direct_totals".to_string(), json!(g.direct_totals));
                obj.insert("subagent_totals".to_string(), json!(g.subagent_totals));
                obj.insert("rolled_up_totals".to_string(), json!(g.totals));
                obj.insert("rolled_up_turns".to_string(), json!(g.turns));
                obj.insert(
                    "rolled_up_cache_hit_pct".to_string(),
                    json!(g.cache_hit_pct),
                );
            }
        }
        let parent_info = unfiltered_grouped
            .iter()
            .find(|g| g.subagents.iter().any(|s| s.conversation_id == cid))
            .map(|g| (g.conversation_id.clone(), g.title.clone()));
        if let Some((pid, ptitle)) = parent_info {
            obj.insert("parent_conversation_id".to_string(), json!(pid));
            obj.insert("parent_title".to_string(), json!(ptitle));
        }
    }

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
        "groupedSessions": grouped_sessions,
        "projects": projects,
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
