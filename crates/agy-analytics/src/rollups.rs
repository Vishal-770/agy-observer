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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentChildSummary {
    pub conversation_id: String,
    pub title: Option<String>,
    pub agent_name: Option<String>,
    pub dominant_model: Option<String>,
    pub turns: u64,
    pub totals: UsageTotals,
    pub cache_hit_pct: Option<f64>,
    pub last_activity_at: Option<i64>,
    pub nesting_depth: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupedSessionRow {
    pub conversation_id: String,
    pub title: Option<String>,
    pub project_name: Option<String>,
    pub client_surfaces: Vec<String>,
    pub dominant_model: Option<String>,
    pub last_activity_at: Option<i64>,
    pub turns: u64,
    pub direct_turns: u64,
    pub subagent_turns: u64,
    pub totals: UsageTotals,
    pub direct_totals: UsageTotals,
    pub subagent_totals: UsageTotals,
    pub cache_hit_pct: Option<f64>,
    pub subagent_count: usize,
    pub subagents: Vec<SubagentChildSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSummaryRow {
    pub project_name: String,
    pub is_unassigned: bool,
    pub session_count: usize,
    pub subagent_count: usize,
    pub turns: u64,
    pub totals: UsageTotals,
    pub cache_hit_pct: Option<f64>,
    pub share_pct: f64,
    pub last_activity_at: Option<i64>,
}

fn add_totals(acc: &mut UsageTotals, other: &UsageTotals) {
    acc.new_input_tokens += other.new_input_tokens;
    acc.cache_read_tokens += other.cache_read_tokens;
    acc.cache_creation_tokens += other.cache_creation_tokens;
    acc.thinking_tokens += other.thinking_tokens;
    acc.candidate_tokens += other.candidate_tokens;
    acc.total_output_tokens += other.total_output_tokens;
}

/// Groups every descendant subagent under its root parent session (recursive with cycle guard)
/// and produces project-wise rolled-up totals with unassigned chats (`No project`) sorted last.
///
/// Guarantees zero double-counting: every turn in `turns` is counted exactly once.
pub fn compute_grouped_sessions_and_projects(
    store: &ObserverStore,
    filter: &QueryFilter,
) -> Result<(Vec<GroupedSessionRow>, Vec<ProjectSummaryRow>)> {
    struct SessNode {
        conversation_id: String,
        title: Option<String>,
        project_name: Option<String>,
        agent_name: Option<String>,
        client_surfaces: Vec<String>,
        dominant_model: Option<String>,
        parent_id: Option<String>,
        nesting_depth: i64,
        last_activity_at: Option<i64>,
    }

    // 1. Load session hierarchy metadata (even sessions with 0 turns so parent links stay intact).
    let mut meta_map: HashMap<String, SessNode> = HashMap::new();
    let mut stmt = store.connection().prepare(
        "SELECT conversation_id, title, project_name, agent_name, client_surfaces_json,
                dominant_model,
                COALESCE(NULLIF(parent_conversation_id, ''), NULLIF(spawner_conversation_id, '')),
                nesting_depth, last_activity_at
         FROM sessions",
    )?;
    let meta_rows = stmt.query_map([], |r| {
        let surfaces_json: String = r.get(4)?;
        let surfaces: Vec<String> = serde_json::from_str(&surfaces_json).unwrap_or_default();
        Ok(SessNode {
            conversation_id: r.get(0)?,
            title: r.get(1)?,
            project_name: r.get::<_, Option<String>>(2)?.and_then(|s| {
                let t = s.trim().to_string();
                if t.is_empty() { None } else { Some(t) }
            }),
            agent_name: r.get::<_, Option<String>>(3)?.and_then(|s| {
                let t = s.trim().to_string();
                if t.is_empty() { None } else { Some(t) }
            }),
            client_surfaces: surfaces,
            dominant_model: r.get(5)?,
            parent_id: r.get::<_, Option<String>>(6)?.and_then(|s| {
                let t = s.trim().to_string();
                if t.is_empty() { None } else { Some(t) }
            }),
            nesting_depth: r.get(7)?,
            last_activity_at: r.get(8)?,
        })
    })?;
    for row in meta_rows {
        let node = row?;
        meta_map.insert(node.conversation_id.clone(), node);
    }

    // 2. Compute direct per-conversation totals under the active filter.
    let (where_sql, params) = filter.build_turns_where("t", "s");
    let sql = format!(
        "SELECT s.conversation_id,
                COUNT(*),
                COALESCE(SUM(t.new_input_tokens), 0),
                COALESCE(SUM(t.cache_read_tokens), 0),
                COALESCE(SUM(t.cache_creation_tokens), 0),
                COALESCE(SUM(t.thinking_tokens), 0),
                COALESCE(SUM(t.candidate_tokens), 0),
                COALESCE(SUM(t.total_output_tokens), 0),
                MAX(t.timestamp_ms)
         FROM turns t
         JOIN sessions s ON s.conversation_id = t.conversation_id
         WHERE {where_sql}
         GROUP BY s.conversation_id"
    );
    let mut direct_map: HashMap<String, (u64, UsageTotals, Option<i64>)> = HashMap::new();
    let mut tstmt = store.connection().prepare(&sql)?;
    let trows = tstmt.query_map(params_from_iter(params.iter()), |r| {
        let cid: String = r.get(0)?;
        let turns = r.get::<_, i64>(1)? as u64;
        let totals = UsageTotals {
            new_input_tokens: r.get::<_, i64>(2)? as u64,
            cache_read_tokens: r.get::<_, i64>(3)? as u64,
            cache_creation_tokens: r.get::<_, i64>(4)? as u64,
            thinking_tokens: r.get::<_, i64>(5)? as u64,
            candidate_tokens: r.get::<_, i64>(6)? as u64,
            total_output_tokens: r.get::<_, i64>(7)? as u64,
        };
        let last_ts: Option<i64> = r.get(8).ok();
        Ok((cid, turns, totals, last_ts))
    })?;
    for row in trows {
        let (cid, turns, totals, last_ts) = row?;
        direct_map.insert(cid, (turns, totals, last_ts));
    }

    // 3. Resolve each conversation to its root ancestor (cycle-safe, canonical root for cycles).
    let find_root = |id: &str| -> String {
        let mut cur = id.to_string();
        let mut path: Vec<String> = vec![cur.clone()];
        let mut index_of: HashMap<String, usize> = HashMap::new();
        index_of.insert(cur.clone(), 0);
        while let Some(node) = meta_map.get(&cur) {
            let Some(ref p) = node.parent_id else {
                break;
            };
            if !meta_map.contains_key(p) {
                break;
            }
            if let Some(&start) = index_of.get(p) {
                // Canonical root for every node in a cycle: lexicographically smallest ID in the cycle.
                return path[start..].iter().min().cloned().unwrap_or(cur);
            }
            index_of.insert(p.clone(), path.len());
            path.push(p.clone());
            cur = p.clone();
        }
        cur
    };

    // 4. Bucket every conversation with turns in the active filter under its root session.
    let mut root_subagents: HashMap<String, Vec<SubagentChildSummary>> = HashMap::new();
    let mut active_roots: std::collections::HashSet<String> = std::collections::HashSet::new();

    for (cid, (turns, totals, last_ts)) in &direct_map {
        let root_id = find_root(cid);
        active_roots.insert(root_id.clone());
        if cid != &root_id {
            let meta = meta_map.get(cid);
            root_subagents
                .entry(root_id)
                .or_default()
                .push(SubagentChildSummary {
                    conversation_id: cid.clone(),
                    title: meta.and_then(|m| m.title.clone()),
                    agent_name: meta.and_then(|m| m.agent_name.clone()),
                    dominant_model: meta.and_then(|m| m.dominant_model.clone()),
                    turns: *turns,
                    cache_hit_pct: totals.cache_hit_ratio().map(|x| x * 100.0),
                    last_activity_at: (*last_ts).or_else(|| meta.and_then(|m| m.last_activity_at)),
                    nesting_depth: meta.map(|m| m.nesting_depth).unwrap_or(1),
                    totals: *totals,
                });
        }
    }

    // 5. Build root GroupedSessionRows with rolled-up totals.
    let mut grouped: Vec<GroupedSessionRow> = Vec::with_capacity(active_roots.len());
    for root_id in active_roots {
        let Some(meta) = meta_map.get(&root_id) else {
            continue;
        };
        let (direct_turns, direct_totals, direct_ts) = direct_map
            .get(&root_id)
            .cloned()
            .unwrap_or((0, UsageTotals::default(), None));

        let mut subs = root_subagents.remove(&root_id).unwrap_or_default();
        subs.sort_by_key(|s| std::cmp::Reverse(s.totals.total_tokens()));

        let mut sub_turns = 0u64;
        let mut sub_totals = UsageTotals::default();
        let mut last_activity = direct_ts.or(meta.last_activity_at);
        for s in &subs {
            sub_turns += s.turns;
            add_totals(&mut sub_totals, &s.totals);
            if let Some(ts) = s.last_activity_at {
                last_activity = Some(last_activity.map_or(ts, |cur| cur.max(ts)));
            }
        }

        let mut total_totals = direct_totals;
        add_totals(&mut total_totals, &sub_totals);
        let total_turns = direct_turns + sub_turns;
        let subagent_count = subs.len();

        grouped.push(GroupedSessionRow {
            conversation_id: root_id,
            title: meta.title.clone(),
            project_name: meta.project_name.clone(),
            client_surfaces: meta.client_surfaces.clone(),
            dominant_model: meta.dominant_model.clone(),
            last_activity_at: last_activity,
            turns: total_turns,
            direct_turns,
            subagent_turns: sub_turns,
            cache_hit_pct: total_totals.cache_hit_ratio().map(|x| x * 100.0),
            totals: total_totals,
            direct_totals,
            subagent_totals: sub_totals,
            subagent_count,
            subagents: subs,
        });
    }
    grouped.sort_by_key(|g| std::cmp::Reverse(g.totals.total_tokens()));

    // 6. Roll root sessions into project-wise summaries (`No project` always sorted last).
    // Key by `(is_unassigned, pname)` so a literal workspace named "No project" never collides.
    let mut proj_map: HashMap<(bool, String), ProjectSummaryRow> = HashMap::new();
    let mut grand_total_tokens = 0u64;
    for g in &grouped {
        let (pname, is_unassigned) = match g.project_name.as_deref().map(str::trim) {
            Some(p) if !p.is_empty() => (p.to_string(), false),
            _ => ("No project".to_string(), true),
        };
        let entry = proj_map
            .entry((is_unassigned, pname.clone()))
            .or_insert_with(|| ProjectSummaryRow {
                project_name: pname,
                is_unassigned,
                session_count: 0,
                subagent_count: 0,
                turns: 0,
                totals: UsageTotals::default(),
                cache_hit_pct: None,
                share_pct: 0.0,
                last_activity_at: None,
            });
        entry.session_count += 1;
        entry.subagent_count += g.subagent_count;
        entry.turns += g.turns;
        add_totals(&mut entry.totals, &g.totals);
        grand_total_tokens += g.totals.total_tokens();
        if let Some(ts) = g.last_activity_at {
            entry.last_activity_at = Some(entry.last_activity_at.map_or(ts, |cur| cur.max(ts)));
        }
    }

    let mut projects: Vec<ProjectSummaryRow> = proj_map
        .into_values()
        .map(|mut p| {
            p.cache_hit_pct = p.totals.cache_hit_ratio().map(|x| x * 100.0);
            p.share_pct = if grand_total_tokens > 0 {
                (p.totals.total_tokens() as f64 / grand_total_tokens as f64) * 100.0
            } else {
                0.0
            };
            p
        })
        .collect();
    projects.sort_by(|a, b| match (a.is_unassigned, b.is_unassigned) {
        (true, false) => std::cmp::Ordering::Greater,
        (false, true) => std::cmp::Ordering::Less,
        _ => b.totals.total_tokens().cmp(&a.totals.total_tokens()),
    });

    Ok((grouped, projects))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_subagents_into_root_and_sorts_no_project_last() {
        let store = ObserverStore::open_in_memory().unwrap();
        store
            .connection()
            .execute_batch(
                "INSERT INTO sources (id, client_type, root_path, account_label, last_seen_at, status)
                 VALUES (1, 'desktop', '/tmp/test', 'default', 1000, 'ok');

                 INSERT INTO sessions (conversation_id, primary_source_id, client_surfaces_json, account_label, title, project_name, agent_name, parent_conversation_id, nesting_depth, started_at, last_activity_at, dominant_model, status)
                 VALUES
                   ('root-a', 1, '[\"desktop\"]', 'default', 'Root A', 'alpha', NULL, NULL, 0, 1000, 2000, 'gemini-3.8-flash', 'done'),
                   ('sub-a1', 1, '[\"desktop\"]', 'default', NULL, NULL, 'research', 'root-a', 1, 1000, 2100, 'gemini-3.8-flash', 'done'),
                   ('sub-a2', 1, '[\"desktop\"]', 'default', NULL, NULL, 'browser', 'sub-a1', 2, 1000, 2200, 'gemini-3.8-flash', 'done'),
                   ('root-none', 1, '[\"desktop\"]', 'default', 'Standalone Chat', NULL, NULL, NULL, 0, 1000, 2300, 'gemini-3.8-flash', 'done');

                 INSERT INTO turns (conversation_id, step_index, source_kind, timestamp_ms, hour_bucket, model_canonical, new_input_tokens, cache_read_tokens, cache_creation_tokens, thinking_tokens, candidate_tokens, total_output_tokens, is_checkpoint, measurement_kind, parser_version)
                 VALUES
                   ('root-a', 1, 'conv_db', 1501, '2026-12-30T10:00Z', 'gemini-3.8-flash', 100, 0, 0, 0, 10, 10, 0, 'observed', 1),
                   ('sub-a1', 1, 'conv_db', 1502, '2026-12-30T10:00Z', 'gemini-3.8-flash', 200, 0, 0, 0, 10, 10, 0, 'observed', 1),
                   ('sub-a2', 1, 'conv_db', 1503, '2026-12-30T10:00Z', 'gemini-3.8-flash', 300, 0, 0, 0, 10, 10, 0, 'observed', 1),
                   ('root-none', 1, 'conv_db', 1504, '2026-12-30T10:00Z', 'gemini-3.8-flash', 9000, 0, 0, 0, 10, 10, 0, 'observed', 1);",
            )
            .unwrap();

        let (grouped, projects) =
            compute_grouped_sessions_and_projects(&store, &QueryFilter::default()).unwrap();

        assert_eq!(grouped.len(), 2);
        let root_a = grouped
            .iter()
            .find(|g| g.conversation_id == "root-a")
            .unwrap();
        assert_eq!(root_a.subagent_count, 2);
        assert_eq!(root_a.direct_totals.new_input_tokens, 100);
        assert_eq!(root_a.subagent_totals.new_input_tokens, 500);
        assert_eq!(root_a.totals.new_input_tokens, 600);
        assert_eq!(root_a.turns, 3);

        // No project must be sorted LAST even though its token count is higher.
        assert_eq!(projects.len(), 2);
        assert_eq!(projects[0].project_name, "alpha");
        assert!(!projects[0].is_unassigned);
        assert_eq!(projects[1].project_name, "No project");
        assert!(projects[1].is_unassigned);

        // Zero double-counting across all projects == sum of all turns.
        let sum_proj: u64 = projects.iter().map(|p| p.totals.new_input_tokens).sum();
        assert_eq!(sum_proj, 9_600);
    }

    #[test]
    fn cycle_of_length_two_does_not_double_count() {
        let store = ObserverStore::open_in_memory().unwrap();
        store
            .connection()
            .execute_batch(
                "INSERT INTO sources (id, client_type, root_path, account_label, last_seen_at, status)
                 VALUES (1, 'desktop', '/tmp/test', 'default', 1000, 'ok');

                 INSERT INTO sessions (conversation_id, primary_source_id, client_surfaces_json, account_label, title, project_name, agent_name, parent_conversation_id, nesting_depth, started_at, last_activity_at, dominant_model, status)
                 VALUES
                   ('cyc-a', 1, '[\"desktop\"]', 'default', 'A', 'p1', NULL, 'cyc-b', 1, 1000, 2000, 'gemini-3.8-flash', 'done'),
                   ('cyc-b', 1, '[\"desktop\"]', 'default', 'B', 'p1', NULL, 'cyc-a', 1, 1000, 2100, 'gemini-3.8-flash', 'done');

                 INSERT INTO turns (conversation_id, step_index, source_kind, timestamp_ms, hour_bucket, model_canonical, new_input_tokens, cache_read_tokens, cache_creation_tokens, thinking_tokens, candidate_tokens, total_output_tokens, is_checkpoint, measurement_kind, parser_version)
                 VALUES
                   ('cyc-a', 1, 'conv_db', 1501, '2026-12-30T10:00Z', 'gemini-3.8-flash', 100, 0, 0, 0, 0, 0, 0, 'observed', 1),
                   ('cyc-b', 1, 'conv_db', 1502, '2026-12-30T10:00Z', 'gemini-3.8-flash', 200, 0, 0, 0, 0, 0, 0, 'observed', 1);",
            )
            .unwrap();

        let (grouped, projects) =
            compute_grouped_sessions_and_projects(&store, &QueryFilter::default()).unwrap();
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped[0].conversation_id, "cyc-a");
        assert_eq!(grouped[0].totals.new_input_tokens, 300);
        assert_eq!(grouped[0].subagent_count, 1);
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].totals.new_input_tokens, 300);
    }
}
