use std::collections::{HashMap, HashSet};

use agy_store::ObserverStore;
use anyhow::Result;
use chrono::{Duration, Utc};
use rusqlite::params;
use serde::{Deserialize, Serialize};

const DISMISS_WINDOW_DAYS: i64 = 14;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tip {
    pub key: String,
    pub category: String,
    pub severity: String,
    pub title: String,
    pub detail: String,
}

pub fn dismiss_tip(store: &ObserverStore, key: &str) -> Result<()> {
    let now_ms = Utc::now().timestamp_millis();
    store.connection().execute(
        "INSERT OR REPLACE INTO dismissed_tips (tip_key, dismissed_at) VALUES (?1, ?2)",
        params![key, now_ms],
    )?;
    Ok(())
}

pub fn compute_tips(store: &ObserverStore, window_days: i64) -> Result<Vec<Tip>> {
    let conn = store.connection();
    let now_ms = Utc::now().timestamp_millis();
    let cutoff_ms = (Utc::now() - Duration::days(window_days.max(1))).timestamp_millis();
    let dismiss_cutoff = (Utc::now() - Duration::days(DISMISS_WINDOW_DAYS)).timestamp_millis();

    let mut dismissed: HashSet<String> = HashSet::new();
    {
        let mut stmt =
            conn.prepare("SELECT tip_key FROM dismissed_tips WHERE dismissed_at >= ?1")?;
        let rows = stmt.query_map([dismiss_cutoff], |r| r.get::<_, String>(0))?;
        for r in rows {
            dismissed.insert(r?);
        }
    }

    let mut tips = Vec::new();

    // 1. cache:<project> -> prompt_tokens > 100k && hit_rate < 40%
    {
        let mut stmt = conn.prepare(
            "SELECT COALESCE(NULLIF(s.project_name, ''), '(unassigned)') AS proj,
                    SUM(COALESCE(t.new_input_tokens,0)),
                    SUM(COALESCE(t.cache_read_tokens,0)),
                    SUM(COALESCE(t.cache_creation_tokens,0))
             FROM turns t
             LEFT JOIN sessions s ON s.conversation_id = t.conversation_id
             WHERE t.is_checkpoint = 0 AND t.timestamp_ms >= ?1
             GROUP BY proj",
        )?;
        let rows = stmt.query_map([cutoff_ms], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)? as u64,
                r.get::<_, i64>(2)? as u64,
                r.get::<_, i64>(3)? as u64,
            ))
        })?;
        for row in rows {
            let (proj, ni, cr, cw) = row?;
            let denom = ni + cr + cw;
            if denom > 100_000 {
                let hit = (cr as f64 / denom as f64) * 100.0;
                if hit < 40.0 {
                    let key = format!("cache:{proj}");
                    if !dismissed.contains(&key) {
                        tips.push(Tip {
                            key,
                            category: "cache".into(),
                            severity: "warn".into(),
                            title: format!("Low cache hit rate in {proj} ({hit:.1}%)"),
                            detail: format!(
                                "Prompt volume {denom} tokens with only {cr} cache reads; keep prefixes stable and avoid frequent model switches."
                            ),
                        });
                    }
                }
            }
        }
    }

    // 2. waste-aborted:<project> -> >= 5 root turns with output < 100 && new_input > 5k
    {
        let mut stmt = conn.prepare(
            "SELECT COALESCE(NULLIF(s.project_name, ''), '(unassigned)') AS proj,
                    COUNT(*)
             FROM turns t
             LEFT JOIN sessions s ON s.conversation_id = t.conversation_id
             WHERE t.is_checkpoint = 0 AND t.is_sidechain = 0 AND t.timestamp_ms >= ?1
               AND COALESCE(t.total_output_tokens, 0) < 100
               AND COALESCE(t.new_input_tokens, 0) > 5000
             GROUP BY proj HAVING COUNT(*) >= 5",
        )?;
        let rows = stmt.query_map([cutoff_ms], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
        })?;
        for row in rows {
            let (proj, cnt) = row?;
            let key = format!("waste-aborted:{proj}");
            if !dismissed.contains(&key) {
                tips.push(Tip {
                    key,
                    category: "waste-aborted".into(),
                    severity: "info".into(),
                    title: format!("{cnt} high-input low-output turns in {proj}"),
                    detail: "Turns sent >5K new input tokens but returned <100 output tokens (aborted/empty retries).".into(),
                });
            }
        }
    }

    // 3. subagent-outlier:<agent> -> >= 10 turns where max > 6x mean && max > 50k
    {
        let mut stmt = conn.prepare(
            "SELECT s.agent_name,
                    COUNT(*),
                    AVG(COALESCE(t.new_input_tokens,0) + COALESCE(t.total_output_tokens,0)),
                    MAX(COALESCE(t.new_input_tokens,0) + COALESCE(t.total_output_tokens,0))
             FROM turns t
             JOIN sessions s ON s.conversation_id = t.conversation_id
             WHERE t.is_checkpoint = 0 AND s.agent_name IS NOT NULL AND s.agent_name != ''
               AND t.timestamp_ms >= ?1
             GROUP BY s.agent_name HAVING COUNT(*) >= 10",
        )?;
        let rows = stmt.query_map([cutoff_ms], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)? as u64,
                r.get::<_, f64>(2)?,
                r.get::<_, i64>(3)? as f64,
            ))
        })?;
        for row in rows {
            let (agent, cnt, mean, max_v) = row?;
            if max_v > 50_000.0 && mean > 0.0 && max_v > 6.0 * mean {
                let key = format!("subagent-outlier:{agent}");
                if !dismissed.contains(&key) {
                    tips.push(Tip {
                        key,
                        category: "subagent-outlier".into(),
                        severity: "warn".into(),
                        title: format!("Outlier spike in subagent '{agent}'"),
                        detail: format!(
                            "Across {cnt} turns, peak turn ({max_v:.0} new+out tokens) exceeded 6× average ({mean:.0})."
                        ),
                    });
                }
            }
        }
    }

    // 4. anomaly:<project> -> 30d per-session population Z-score > 3.0σ (>= 5 sessions, stdev > 0)
    {
        let cutoff_30d = (Utc::now() - Duration::days(30)).timestamp_millis();
        let mut by_proj: HashMap<String, Vec<f64>> = HashMap::new();
        let mut stmt = conn.prepare(
            "SELECT COALESCE(NULLIF(s.project_name, ''), '(unassigned)') AS proj,
                    SUM(COALESCE(t.new_input_tokens,0) + COALESCE(t.cache_read_tokens,0) + COALESCE(t.total_output_tokens,0))
             FROM turns t
             LEFT JOIN sessions s ON s.conversation_id = t.conversation_id
             WHERE t.is_checkpoint = 0 AND t.timestamp_ms >= ?1 AND t.timestamp_ms <= ?2
             GROUP BY proj, t.conversation_id",
        )?;
        let rows = stmt.query_map(params![cutoff_30d, now_ms], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as f64))
        })?;
        for row in rows {
            let (proj, tok) = row?;
            by_proj.entry(proj).or_default().push(tok);
        }
        for (proj, vals) in by_proj {
            if vals.len() < 5 {
                continue;
            }
            let n = vals.len() as f64;
            let mean = vals.iter().sum::<f64>() / n;
            let var = vals.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n;
            let stdev = var.sqrt();
            if stdev <= 0.0 {
                continue;
            }
            let max_v = vals.iter().copied().fold(0.0f64, f64::max);
            let z = (max_v - mean) / stdev;
            if z > 3.0 {
                let key = format!("anomaly:{proj}");
                if !dismissed.contains(&key) {
                    tips.push(Tip {
                        key,
                        category: "anomaly".into(),
                        severity: "warn".into(),
                        title: format!("Heavy session outlier in {proj} ({z:.1}σ)"),
                        detail: format!(
                            "Peak session ({max_v:.0} tokens) sits {z:.1}σ above the 30d project mean ({mean:.0})."
                        ),
                    });
                }
            }
        }
    }

    tips.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(tips)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_core::{
        ClientType, MeasurementKind, PARSER_VERSION, SessionRecord, SourceKind, SourceRecord,
        TurnRecord,
    };

    #[test]
    fn triggers_and_dismisses_cache_and_aborted_tips() {
        let mut store = ObserverStore::open_in_memory().unwrap();
        let sid = store
            .upsert_source(&SourceRecord {
                id: None,
                client_type: ClientType::Desktop,
                root_path: "/tmp/r".into(),
                account_label: "host".into(),
                last_seen_at: 1,
                status: "ok".into(),
            })
            .unwrap();
        store
            .upsert_session(&SessionRecord {
                conversation_id: "s1".into(),
                primary_source_id: sid,
                client_surfaces: vec!["desktop".into()],
                account_label: "host".into(),
                title: Some("t".into()),
                workspace_uri: None,
                project_name: Some("demo".into()),
                agent_name: None,
                parent_conversation_id: None,
                spawner_conversation_id: None,
                nesting_depth: 0,
                is_coordinator: false,
                started_at: None,
                last_activity_at: None,
                dominant_model: None,
                status: None,
            })
            .unwrap();

        let now = Utc::now().timestamp_millis();
        let turns: Vec<TurnRecord> = (0..6)
            .map(|i| TurnRecord {
                conversation_id: "s1".into(),
                step_index: i,
                source_kind: SourceKind::ConvDb,
                timestamp_ms: Some(now - 60_000),
                hour_bucket: Some("2026-12-30T10".into()),
                model_raw: Some("m".into()),
                model_canonical: Some("m".into()),
                model_enum: None,
                new_input_tokens: Some(30_000),
                cache_read_tokens: Some(1_000),
                cache_creation_tokens: None,
                thinking_tokens: Some(10),
                candidate_tokens: Some(20),
                total_output_tokens: Some(30),
                context_max_tokens: None,
                ttft_ns: None,
                stream_ns: None,
                total_ns: None,
                decode_tps: None,
                tps_reject_reason: None,
                is_checkpoint: false,
                is_sidechain: false,
                is_image_gen: false,
                prompt_chars: None,
                prompt_text: None,
                error_code: None,
                measurement_kind: MeasurementKind::Observed,
                parser_version: PARSER_VERSION,
            })
            .collect();
        store.upsert_turns_batch(&turns).unwrap();

        let t1 = compute_tips(&store, 7).unwrap();
        assert!(t1.iter().any(|t| t.key == "cache:demo"));
        assert!(t1.iter().any(|t| t.key == "waste-aborted:demo"));

        dismiss_tip(&store, "cache:demo").unwrap();
        let t2 = compute_tips(&store, 7).unwrap();
        assert!(!t2.iter().any(|t| t.key == "cache:demo"));
        assert!(t2.iter().any(|t| t.key == "waste-aborted:demo"));
    }
}
