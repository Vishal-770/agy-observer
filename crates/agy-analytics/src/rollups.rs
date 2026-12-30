use std::collections::HashMap;

use agy_core::{PricingCatalog, UsageTotals};
use agy_store::ObserverStore;
use anyhow::Result;
use chrono::{DateTime, Datelike, Local, Utc};
use rusqlite::{params, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::filter::QueryFilter;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollupGranularity {
    Hourly,
    Daily,
    Weekly,
    Monthly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeBucketRow {
    pub bucket: String,
    pub sessions: u64,
    pub turns: u64,
    pub totals: UsageTotals,
    pub cache_hit_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelBreakdownRow {
    pub model: String,
    pub sessions: u64,
    pub turns: u64,
    pub totals: UsageTotals,
    pub cache_hit_pct: Option<f64>,
    pub share_pct: f64,
    pub estimated_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummaryRow {
    pub conversation_id: String,
    pub title: Option<String>,
    pub project_name: Option<String>,
    pub agent_name: Option<String>,
    pub client_surfaces: Vec<String>,
    pub dominant_model: Option<String>,
    pub turns: u64,
    pub totals: UsageTotals,
    pub cache_hit_pct: Option<f64>,
    pub last_activity_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStepRow {
    pub step_index: i64,
    pub timestamp_ms: Option<i64>,
    pub model: Option<String>,
    pub new_input_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub thinking_tokens: Option<u64>,
    pub candidate_tokens: Option<u64>,
    pub total_output_tokens: Option<u64>,
    pub is_checkpoint: bool,
    pub measurement_kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionDetail {
    pub summary: SessionSummaryRow,
    pub steps: Vec<SessionStepRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentTreeNode {
    pub conversation_id: String,
    pub title: Option<String>,
    pub agent_name: Option<String>,
    pub nesting_depth: i64,
    pub direct_tokens: u64,
    pub subtree_tokens: u64,
    pub direct_turns: u64,
    pub children: Vec<SubagentTreeNode>,
}

pub fn compute_time_rollups(
    store: &ObserverStore,
    filter: &QueryFilter,
    granularity: RollupGranularity,
) -> Result<Vec<TimeBucketRow>> {
    let (where_sql, params) = filter.build_turns_where("t", "s");
    let sql = format!(
        "SELECT t.timestamp_ms,
                t.conversation_id,
                COALESCE(t.new_input_tokens, 0),
                COALESCE(t.cache_read_tokens, 0),
                COALESCE(t.cache_creation_tokens, 0),
                COALESCE(t.thinking_tokens, 0),
                COALESCE(t.candidate_tokens, 0),
                COALESCE(t.total_output_tokens, 0)
         FROM turns t
         LEFT JOIN sessions s ON s.conversation_id = t.conversation_id
         WHERE {where_sql} AND t.timestamp_ms IS NOT NULL"
    );

    let mut buckets: HashMap<String, (std::collections::HashSet<String>, u64, UsageTotals)> =
        HashMap::new();
    let mut stmt = store.connection().prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            UsageTotals {
                new_input_tokens: r.get::<_, i64>(2)? as u64,
                cache_read_tokens: r.get::<_, i64>(3)? as u64,
                cache_creation_tokens: r.get::<_, i64>(4)? as u64,
                thinking_tokens: r.get::<_, i64>(5)? as u64,
                candidate_tokens: r.get::<_, i64>(6)? as u64,
                total_output_tokens: r.get::<_, i64>(7)? as u64,
            },
        ))
    })?;

    for row in rows {
        let (ms, cid, u) = row?;
        let Some(dt) = DateTime::<Utc>::from_timestamp_millis(ms) else {
            continue;
        };
        let local = dt.with_timezone(&Local);
        let key = match granularity {
            RollupGranularity::Hourly => local.format("%Y-%m-%d %H:00").to_string(),
            RollupGranularity::Daily => local.format("%Y-%m-%d").to_string(),
            RollupGranularity::Weekly => {
                let iw = local.iso_week();
                format!("{}-W{:02}", iw.year(), iw.week())
            }
            RollupGranularity::Monthly => local.format("%Y-%m").to_string(),
        };
        let entry = buckets.entry(key).or_default();
        entry.0.insert(cid);
        entry.1 += 1;
        entry.2.add_assign(&u);
    }

    let mut out: Vec<TimeBucketRow> = buckets
        .into_iter()
        .map(|(bucket, (convs, turns, totals))| TimeBucketRow {
            bucket,
            sessions: convs.len() as u64,
            turns,
            cache_hit_pct: totals.cache_hit_ratio().map(|r| r * 100.0),
            totals,
        })
        .collect();
    out.sort_by(|a, b| a.bucket.cmp(&b.bucket));
    Ok(out)
}

pub fn compute_model_breakdown(
    store: &ObserverStore,
    filter: &QueryFilter,
    pricing: Option<&PricingCatalog>,
) -> Result<Vec<ModelBreakdownRow>> {
    let (where_sql, params) = filter.build_turns_where("t", "s");
    let sql = format!(
        "SELECT COALESCE(t.model_canonical, 'unknown'),
                COUNT(DISTINCT t.conversation_id),
                COUNT(*),
                COALESCE(SUM(t.new_input_tokens), 0),
                COALESCE(SUM(t.cache_read_tokens), 0),
                COALESCE(SUM(t.cache_creation_tokens), 0),
                COALESCE(SUM(t.thinking_tokens), 0),
                COALESCE(SUM(t.candidate_tokens), 0),
                COALESCE(SUM(t.total_output_tokens), 0)
         FROM turns t
         LEFT JOIN sessions s ON s.conversation_id = t.conversation_id
         WHERE {where_sql}
         GROUP BY COALESCE(t.model_canonical, 'unknown')"
    );

    let mut rows_out = Vec::new();
    let mut grand_total = 0u64;
    let mut stmt = store.connection().prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)? as u64,
            r.get::<_, i64>(2)? as u64,
            UsageTotals {
                new_input_tokens: r.get::<_, i64>(3)? as u64,
                cache_read_tokens: r.get::<_, i64>(4)? as u64,
                cache_creation_tokens: r.get::<_, i64>(5)? as u64,
                thinking_tokens: r.get::<_, i64>(6)? as u64,
                candidate_tokens: r.get::<_, i64>(7)? as u64,
                total_output_tokens: r.get::<_, i64>(8)? as u64,
            },
        ))
    })?;

    for row in rows {
        let (model, sessions, turns, totals) = row?;
        grand_total += totals.total_tokens();
        let cost = pricing.and_then(|cat| {
            cat.estimate_cost_usd(
                &model,
                &model,
                None,
                totals.new_input_tokens,
                totals.cache_read_tokens,
                totals.cache_creation_tokens,
                Some(totals.candidate_tokens),
                Some(totals.thinking_tokens),
                totals.total_output_tokens,
                false,
            )
        });
        rows_out.push(ModelBreakdownRow {
            model,
            sessions,
            turns,
            cache_hit_pct: totals.cache_hit_ratio().map(|r| r * 100.0),
            share_pct: 0.0,
            totals,
            estimated_cost_usd: cost,
        });
    }

    for r in &mut rows_out {
        r.share_pct = if grand_total == 0 {
            0.0
        } else {
            (r.totals.total_tokens() as f64 / grand_total as f64) * 100.0
        };
    }
    rows_out.sort_by_key(|r| std::cmp::Reverse(r.totals.total_tokens()));
    Ok(rows_out)
}

pub fn compute_top_sessions(
    store: &ObserverStore,
    filter: &QueryFilter,
    limit: usize,
) -> Result<Vec<SessionSummaryRow>> {
    let (where_sql, mut params) = filter.build_turns_where("t", "s");
    params.push(rusqlite::types::Value::Integer(limit as i64));

    let sql = format!(
        "SELECT s.conversation_id,
                s.title,
                s.project_name,
                s.agent_name,
                s.client_surfaces_json,
                s.dominant_model,
                s.last_activity_at,
                COUNT(*),
                COALESCE(SUM(t.new_input_tokens), 0),
                COALESCE(SUM(t.cache_read_tokens), 0),
                COALESCE(SUM(t.cache_creation_tokens), 0),
                COALESCE(SUM(t.thinking_tokens), 0),
                COALESCE(SUM(t.candidate_tokens), 0),
                COALESCE(SUM(t.total_output_tokens), 0)
         FROM turns t
         JOIN sessions s ON s.conversation_id = t.conversation_id
         WHERE {where_sql}
         GROUP BY s.conversation_id
         ORDER BY (COALESCE(SUM(t.new_input_tokens),0) + COALESCE(SUM(t.cache_read_tokens),0) + COALESCE(SUM(t.total_output_tokens),0)) DESC
         LIMIT ?"
    );

    let mut out = Vec::new();
    let mut stmt = store.connection().prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |r| {
        let surfaces_json: String = r.get(4)?;
        let surfaces: Vec<String> = serde_json::from_str(&surfaces_json).unwrap_or_default();
        let totals = UsageTotals {
            new_input_tokens: r.get::<_, i64>(8)? as u64,
            cache_read_tokens: r.get::<_, i64>(9)? as u64,
            cache_creation_tokens: r.get::<_, i64>(10)? as u64,
            thinking_tokens: r.get::<_, i64>(11)? as u64,
            candidate_tokens: r.get::<_, i64>(12)? as u64,
            total_output_tokens: r.get::<_, i64>(13)? as u64,
        };
        Ok(SessionSummaryRow {
            conversation_id: r.get(0)?,
            title: r.get(1)?,
            project_name: r.get(2)?,
            agent_name: r.get(3)?,
            client_surfaces: surfaces,
            dominant_model: r.get(5)?,
            last_activity_at: r.get(6)?,
            turns: r.get::<_, i64>(7)? as u64,
            cache_hit_pct: totals.cache_hit_ratio().map(|x| x * 100.0),
            totals,
        })
    })?;
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn compute_session_detail(
    store: &ObserverStore,
    id_prefix: &str,
) -> Result<Option<SessionDetail>> {
    let conn = store.connection();
    let matched_id: Option<String> = conn
        .query_row(
            "SELECT conversation_id FROM sessions
             WHERE conversation_id = ?1 OR conversation_id LIKE ?2
             ORDER BY last_activity_at DESC LIMIT 1",
            params![id_prefix, format!("{id_prefix}%")],
            |r| r.get(0),
        )
        .ok();
    let Some(cid) = matched_id else {
        return Ok(None);
    };

    struct SessionMeta {
        title: Option<String>,
        project_name: Option<String>,
        agent_name: Option<String>,
        surfaces_json: String,
        dominant_model: Option<String>,
        last_activity_at: Option<i64>,
    }
    let meta = conn.query_row(
        "SELECT title, project_name, agent_name, client_surfaces_json, dominant_model, last_activity_at
         FROM sessions WHERE conversation_id = ?1",
        params![cid],
        |r| {
            Ok(SessionMeta {
                title: r.get(0)?,
                project_name: r.get(1)?,
                agent_name: r.get(2)?,
                surfaces_json: r.get(3)?,
                dominant_model: r.get(4)?,
                last_activity_at: r.get(5)?,
            })
        },
    )?;
    let SessionMeta {
        title,
        project_name,
        agent_name,
        surfaces_json,
        dominant_model,
        last_activity_at,
    } = meta;

    let mut steps = Vec::new();
    let mut totals = UsageTotals::default();
    let mut turns = 0u64;
    {
        let mut stmt = conn.prepare(
            "SELECT step_index, timestamp_ms, COALESCE(model_canonical, model_raw),
                    new_input_tokens, cache_read_tokens, thinking_tokens, candidate_tokens,
                    total_output_tokens, is_checkpoint, measurement_kind
             FROM turns WHERE conversation_id = ?1 ORDER BY step_index ASC",
        )?;
        let rows = stmt.query_map(params![cid], |r| {
            Ok(SessionStepRow {
                step_index: r.get(0)?,
                timestamp_ms: r.get(1)?,
                model: r.get(2)?,
                new_input_tokens: r.get::<_, Option<i64>>(3)?.map(|v| v as u64),
                cache_read_tokens: r.get::<_, Option<i64>>(4)?.map(|v| v as u64),
                thinking_tokens: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
                candidate_tokens: r.get::<_, Option<i64>>(6)?.map(|v| v as u64),
                total_output_tokens: r.get::<_, Option<i64>>(7)?.map(|v| v as u64),
                is_checkpoint: r.get::<_, i64>(8)? != 0,
                measurement_kind: r.get(9)?,
            })
        })?;
        for row in rows {
            let s = row?;
            if !s.is_checkpoint {
                turns += 1;
                totals.new_input_tokens += s.new_input_tokens.unwrap_or(0);
                totals.cache_read_tokens += s.cache_read_tokens.unwrap_or(0);
                totals.thinking_tokens += s.thinking_tokens.unwrap_or(0);
                totals.candidate_tokens += s.candidate_tokens.unwrap_or(0);
                totals.total_output_tokens += s.total_output_tokens.unwrap_or(0);
            }
            steps.push(s);
        }
    }

    Ok(Some(SessionDetail {
        summary: SessionSummaryRow {
            conversation_id: cid,
            title,
            project_name,
            agent_name,
            client_surfaces: serde_json::from_str(&surfaces_json).unwrap_or_default(),
            dominant_model,
            turns,
            cache_hit_pct: totals.cache_hit_ratio().map(|x| x * 100.0),
            totals,
            last_activity_at,
        },
        steps,
    }))
}

/// Builds parent ↔ subagent/Swarm trees with direct and rolled-up subtree token totals.
pub fn compute_subagent_trees(store: &ObserverStore) -> Result<Vec<SubagentTreeNode>> {
    struct RawSess {
        id: String,
        title: Option<String>,
        agent_name: Option<String>,
        parent: Option<String>,
        nesting_depth: i64,
        tokens: u64,
        turns: u64,
    }

    let mut sessions: HashMap<String, RawSess> = HashMap::new();
    let mut children_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut roots: Vec<String> = Vec::new();

    let mut stmt = store.connection().prepare(
        "SELECT s.conversation_id, s.title, s.agent_name,
                COALESCE(NULLIF(s.parent_conversation_id, ''), NULLIF(s.spawner_conversation_id, '')),
                s.nesting_depth,
                COALESCE(SUM(CASE WHEN t.is_checkpoint = 0 THEN COALESCE(t.new_input_tokens,0) + COALESCE(t.cache_read_tokens,0) + COALESCE(t.total_output_tokens,0) ELSE 0 END), 0),
                COUNT(CASE WHEN t.is_checkpoint = 0 THEN 1 END)
         FROM sessions s
         LEFT JOIN turns t ON t.conversation_id = s.conversation_id
         GROUP BY s.conversation_id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(RawSess {
            id: r.get(0)?,
            title: r.get(1)?,
            agent_name: r.get(2)?,
            parent: r.get(3)?,
            nesting_depth: r.get(4)?,
            tokens: r.get::<_, i64>(5)? as u64,
            turns: r.get::<_, i64>(6)? as u64,
        })
    })?;
    for row in rows {
        let s = row?;
        sessions.insert(s.id.clone(), s);
    }

    for s in sessions.values() {
        if let Some(ref p) = s.parent
            && sessions.contains_key(p)
            && p != &s.id
        {
            children_map
                .entry(p.clone())
                .or_default()
                .push(s.id.clone());
        } else {
            roots.push(s.id.clone());
        }
    }

    fn build_node(
        id: &str,
        sessions: &HashMap<String, RawSess>,
        children_map: &HashMap<String, Vec<String>>,
        visited: &mut std::collections::HashSet<String>,
    ) -> Option<SubagentTreeNode> {
        if !visited.insert(id.to_string()) {
            return None;
        }
        let s = sessions.get(id)?;
        let mut children = Vec::new();
        let mut subtree = s.tokens;
        if let Some(cids) = children_map.get(id) {
            for cid in cids {
                if let Some(child) = build_node(cid, sessions, children_map, visited) {
                    subtree += child.subtree_tokens;
                    children.push(child);
                }
            }
        }
        children.sort_by_key(|c| std::cmp::Reverse(c.subtree_tokens));
        Some(SubagentTreeNode {
            conversation_id: s.id.clone(),
            title: s.title.clone(),
            agent_name: s.agent_name.clone(),
            nesting_depth: s.nesting_depth,
            direct_tokens: s.tokens,
            subtree_tokens: subtree,
            direct_turns: s.turns,
            children,
        })
    }

    let mut visited = std::collections::HashSet::new();
    let mut trees: Vec<SubagentTreeNode> = roots
        .iter()
        .filter_map(|id| build_node(id, &sessions, &children_map, &mut visited))
        .filter(|n| !n.children.is_empty()) // Only parents that actually spawned subagents.
        .collect();
    trees.sort_by_key(|n| std::cmp::Reverse(n.subtree_tokens));
    Ok(trees)
}
