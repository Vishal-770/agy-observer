use std::collections::HashMap;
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

    let fts_titles = load_fts_titles(&conn);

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

        let cleaned_title = clean_title(title).or_else(|| fts_titles.get(&conv_id).cloned());

        Ok(SummaryRow {
            conversation_id: conv_id,
            title: cleaned_title,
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

fn load_fts_titles(conn: &rusqlite::Connection) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let has_fts: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='conversations_fts'",
            [],
            |_| Ok(true),
        )
        .unwrap_or(false);
    if !has_fts {
        return map;
    }
    let Ok(mut stmt) = conn.prepare("SELECT conversation_id, title FROM conversations_fts") else {
        return map;
    };
    let Ok(rows) = stmt.query_map([], |r| {
        let id: String = r.get(0)?;
        let title: Option<String> = r.get(1).ok();
        Ok((id, title))
    }) else {
        return map;
    };
    for (id, title) in rows.flatten() {
        if let Some(t) = clean_title(title) {
            map.entry(id).or_insert(t);
        }
    }
    map
}

fn clean_title(raw: Option<String>) -> Option<String> {
    let mut text = raw?;
    for tag in ["ADDITIONAL_METADATA", "CONTEXT_SUMMARY"] {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        while let Some(start) = text.find(&open) {
            if let Some(end_rel) = text[start..].find(&close) {
                text.replace_range(start..start + end_rel + close.len(), "");
            } else {
                break;
            }
        }
    }
    for tag in ["<USER_REQUEST>", "</USER_REQUEST>"] {
        text = text.replace(tag, "");
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn falls_back_to_fts_title_and_strips_user_request_tags() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("conversation_summaries.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                step_count INTEGER,
                last_modified_time TEXT,
                workspace_uris TEXT,
                source TEXT,
                app_data_dir TEXT,
                agent_name TEXT,
                parent_conversation_id TEXT,
                spawner_conversation_id TEXT,
                nesting_depth INTEGER,
                coordinator INTEGER,
                status TEXT
            );
            CREATE TABLE conversations_fts (conversation_id TEXT, title TEXT);
            INSERT INTO conversation_summaries VALUES
                ('c1', '', 10, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0, 0, NULL),
                ('c2', '<USER_REQUEST>', 5, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0, 0, NULL),
                ('c3', '<ADDITIONAL_METADATA>now</ADDITIONAL_METADATA><USER_REQUEST>  Clean Title  </USER_REQUEST>', 3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0, 0, NULL);
            INSERT INTO conversations_fts VALUES
                ('c1', 'Logrix Project Plan Markdown Conversion'),
                ('c2', 'Recovered From FTS');",
        )
        .unwrap();
        drop(conn);

        let rows = read_conversation_summaries(&db).unwrap();
        let by_id: HashMap<_, _> = rows
            .into_iter()
            .map(|r| (r.conversation_id, r.title))
            .collect();
        assert_eq!(
            by_id.get("c1").and_then(|t| t.as_deref()),
            Some("Logrix Project Plan Markdown Conversion")
        );
        assert_eq!(
            by_id.get("c2").and_then(|t| t.as_deref()),
            Some("Recovered From FTS")
        );
        assert_eq!(
            by_id.get("c3").and_then(|t| t.as_deref()),
            Some("Clean Title")
        );
    }
}
