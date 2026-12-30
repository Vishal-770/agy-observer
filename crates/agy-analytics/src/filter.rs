use anyhow::{Context, Result};
use chrono::{Local, NaiveDate, TimeZone};
use rusqlite::types::Value as SqlValue;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueryFilter {
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    pub model: Option<String>,
    pub project: Option<String>,
    pub include_checkpoints: bool,
}

impl QueryFilter {
    pub fn from_dates(
        since: Option<&str>,
        until: Option<&str>,
        model: Option<String>,
        project: Option<String>,
    ) -> Result<Self> {
        Ok(Self {
            since_ms: since.map(parse_local_date_start_ms).transpose()?,
            until_ms: until.map(parse_local_date_end_ms).transpose()?,
            model,
            project,
            include_checkpoints: false,
        })
    }

    /// Builds a parameterized SQL WHERE clause against `turns t` (joined with `sessions s`).
    pub fn build_turns_where(&self, alias: &str, session_alias: &str) -> (String, Vec<SqlValue>) {
        let mut clauses: Vec<String> = Vec::new();
        let mut params: Vec<SqlValue> = Vec::new();

        if !self.include_checkpoints {
            clauses.push(format!("{alias}.is_checkpoint = 0"));
        }
        if let Some(s) = self.since_ms {
            clauses.push(format!("{alias}.timestamp_ms >= ?"));
            params.push(SqlValue::Integer(s));
        }
        if let Some(u) = self.until_ms {
            clauses.push(format!("{alias}.timestamp_ms <= ?"));
            params.push(SqlValue::Integer(u));
        }
        if let Some(ref m) = self.model {
            clauses.push(format!("{alias}.model_canonical = ?"));
            params.push(SqlValue::Text(m.trim().to_ascii_lowercase()));
        }
        if let Some(ref p) = self.project {
            clauses.push(format!("{session_alias}.project_name = ?"));
            params.push(SqlValue::Text(p.trim().to_string()));
        }

        if clauses.is_empty() {
            ("1 = 1".to_string(), params)
        } else {
            (clauses.join(" AND "), params)
        }
    }
}

/// Parses `YYYY-MM-DD` to local start-of-day (00:00:00.000) in UTC epoch ms.
pub fn parse_local_date_start_ms(s: &str) -> Result<i64> {
    let d = NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d")
        .with_context(|| format!("invalid date '{s}' (expected YYYY-MM-DD)"))?;
    let ndt = d.and_hms_milli_opt(0, 0, 0, 0).expect("valid midnight");
    let dt = Local
        .from_local_datetime(&ndt)
        .earliest()
        .or_else(|| Local.from_local_datetime(&ndt).latest())
        .with_context(|| format!("ambiguous local start-of-day for {s}"))?;
    Ok(dt.timestamp_millis())
}

/// Parses `YYYY-MM-DD` to local end-of-day (23:59:59.999) in UTC epoch ms.
pub fn parse_local_date_end_ms(s: &str) -> Result<i64> {
    let d = NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d")
        .with_context(|| format!("invalid date '{s}' (expected YYYY-MM-DD)"))?;
    let ndt = d.and_hms_milli_opt(23, 59, 59, 999).expect("valid eod");
    let dt = Local
        .from_local_datetime(&ndt)
        .latest()
        .or_else(|| Local.from_local_datetime(&ndt).earliest())
        .with_context(|| format!("ambiguous local end-of-day for {s}"))?;
    Ok(dt.timestamp_millis())
}
