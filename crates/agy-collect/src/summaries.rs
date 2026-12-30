use std::path::Path;

use anyhow::Result;
use chrono::{DateTime, NaiveDateTime};

use crate::sqlite_ro::open_readonly_sqlite;

#[derive(Debug, Clone, Default)]
pub struct SummaryRow {
    pub conversation_id: String,
    pub title: Option<String>,
    pub step_count: i64,
    pub last_modified_ms: Option<i64>,
    pub workspace_uri: Option<String>,
    pub source: Option<String>,
    pub app_data_dir: Option<String>,
    pub agent_name: Option<String>,
    pub parent_conversation_id: Option<String>,
    pub spawner_conversation_id: Option<String>,
    pub nesting_depth: i64,
    pub is_coordinator: bool,
    pub status: Option<String>,
}

pub fn read_conversation_summaries(db_path: &Path) -> Result<Vec<SummaryRow>> {
    if !db_path.is_file() {
        return Ok(Vec::new());
    }
    let conn = open_readonly_sqlite(db_path)?;

    let has_table: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='conversation_summaries'",
            [],
            |_| Ok(true),
        )
        .unwrap_or(false);
    if !has_table {
        return Ok(Vec::new());
    }

    let mut stmt = conn.prepare(
        "SELECT conversation_id, title, step_count, last_modified_time,
                workspace_uris, source, app_data_dir, agent_name,
                parent_conversation_id, spawner_conversation_id,
                nesting_depth, coordinator, status
         FROM conversation_summaries",
    )?;

    let mut out = Vec::new();
    let rows = stmt.query_map([], |r| {
        let conv_id: String = r.get(0)?;
        let title: Option<String> = r.get(1)?;
        let step_count: i64 = r.get(2).unwrap_or(0);
        let lmt_raw: Option<String> = r.get(3).ok();
        let workspace_raw: Option<String> = r.get(4).ok();
        let source: Option<String> = r.get(5).ok();
        let app_data_dir: Option<String> = r.get(6).ok();
        let agent_name: Option<String> = r.get(7).ok();
        let parent_id: Option<String> = r.get(8).ok();
        let spawner_id: Option<String> = r.get(9).ok();
        let nesting_depth: i64 = r.get(10).unwrap_or(0);
        let coordinator: i64 = r.get(11).unwrap_or(0);
        let status: Option<String> = r.get(12).ok();

        Ok(SummaryRow {
            conversation_id: conv_id,
            title: clean_opt(title),
            step_count,
            last_modified_ms: lmt_raw.as_deref().and_then(parse_sqlite_datetime_ms),
            workspace_uri: extract_first_workspace(workspace_raw.as_deref()),
            source: clean_opt(source),
            app_data_dir: clean_opt(app_data_dir),
            agent_name: clean_opt(agent_name),
            parent_conversation_id: clean_opt(parent_id),
            spawner_conversation_id: clean_opt(spawner_id),
            nesting_depth,
            is_coordinator: coordinator != 0,
            status: clean_opt(status),
        })
    })?;

    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn clean_opt(s: Option<String>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn extract_first_workspace(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() || s == "[]" {
        return None;
    }
    if let Ok(arr) = serde_json::from_str::<Vec<String>>(s) {
        return arr.into_iter().find(|u| !u.trim().is_empty());
    }
    Some(s.to_string())
}

pub fn parse_sqlite_datetime_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp_millis());
    }
    // Go/SQLite format: "2026-12-30 12:25:21.123456+05:30" or without tz
    let normalized = s.replace(' ', "T");
    if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
        return Some(dt.timestamp_millis());
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(ndt.and_utc().timestamp_millis());
        }
    }
    None
}
