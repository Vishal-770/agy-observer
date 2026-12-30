use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use agy_core::{
    MeasurementKind, PARSER_VERSION, SourceKind, TurnRecord, file_fingerprint, format_unknown_enum,
    is_valid_model_slug, normalize_model_slug, parse_model_enum_str,
};
use agy_proto::{
    decode_gen_metadata_anchors, decode_step_metadata, decode_trajectory_meta_blob,
    extract_step_payload_title,
};
use anyhow::Result;
use chrono::{DateTime, Local, Utc};

use crate::sqlite_ro::open_readonly_sqlite;

/// Max allowed future clock skew for clamping step timestamps.
const FUTURE_SKEW_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Clone)]
pub struct ConvDbFingerprint {
    pub file_dev: u64,
    pub file_ino: u64,
    pub file_size: u64,
    pub mtime_ns: i128,
    pub wal_size: Option<u64>,
    pub wal_mtime_ns: Option<i128>,
}

pub fn stat_conv_db(path: &Path) -> Result<ConvDbFingerprint> {
    let (id, size, mtime_ns) = file_fingerprint(path)?;
    let wal_path = path.with_extension("db-wal");
    let (wal_size, wal_mtime_ns) = match file_fingerprint(&wal_path) {
        Ok((_, ws, wm)) => (Some(ws), Some(wm)),
        Err(_) => (None, None),
    };
    Ok(ConvDbFingerprint {
        file_dev: id.dev,
        file_ino: id.ino,
        file_size: size,
        mtime_ns,
        wal_size,
        wal_mtime_ns,
    })
}

#[derive(Debug, Clone, Default)]
pub struct ParsedConvDb {
    pub conversation_id: String,
    pub title: Option<String>,
    pub workspace_uri: Option<String>,
    pub started_at_ms: Option<i64>,
    pub last_activity_ms: Option<i64>,
    pub dominant_model: Option<String>,
    pub learned_enums: Vec<(u64, String)>,
    pub turns: Vec<TurnRecord>,
    pub last_step_index: i64,
}

/// Parses a single `conversations/<id>.db` strictly read-only.
///
/// Uses:
/// - Pass 1: `gen_metadata` (`WHERE size > 0 ORDER BY idx ASC`) to learn `(enum_id -> slug)`
///   pairs and `last_step_index` anchors (NEVER joining `gen_metadata.idx == steps.idx`).
/// - Pass 2: `steps` reading `steps.metadata[9]` (`UsageMetadata`) directly.
/// - Neighbor timestamp fill + 5-minute future clock-skew clamp.
pub fn parse_conv_db(
    db_path: &Path,
    conversation_id: &str,
    global_enum_map: &HashMap<u64, String>,
    db_mtime_ms: Option<i64>,
) -> Result<ParsedConvDb> {
    let conn = open_readonly_sqlite(db_path)?;
    let mut parsed = ParsedConvDb {
        conversation_id: conversation_id.to_string(),
        last_step_index: -1,
        ..Default::default()
    };

    let mut tables = std::collections::HashSet::new();
    {
        let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for r in rows {
            tables.insert(r?);
        }
    }

    // 1. Optional trajectory_metadata_blob
    if tables.contains("trajectory_metadata_blob")
        && let Ok(blob) = conn.query_row(
            "SELECT data FROM trajectory_metadata_blob LIMIT 1",
            [],
            |r| r.get::<_, Vec<u8>>(0),
        )
    {
        let meta = decode_trajectory_meta_blob(&blob);
        parsed.workspace_uri = meta.workspace_uri;
        parsed.started_at_ms = meta.started_at_ms;
    }

    // 2. Pass 1: gen_metadata -> session enum_map + step anchors
    let mut session_enum_map: HashMap<u64, String> = global_enum_map.clone();
    let mut raw_anchors: Vec<(Option<i64>, Option<u64>, Option<String>)> = Vec::new();
    let mut learned_pairs: BTreeMap<u64, String> = BTreeMap::new();

    if tables.contains("gen_metadata") {
        let mut stmt =
            conn.prepare("SELECT data FROM gen_metadata WHERE size > 0 ORDER BY idx ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))?;
        for row in rows {
            let blob = row?;
            for anchor in decode_gen_metadata_anchors(&blob) {
                let valid_slug = anchor
                    .model_slug
                    .as_deref()
                    .filter(|s| is_valid_model_slug(s))
                    .map(|s| s.trim().to_string());

                let enum_num = anchor
                    .model_enum_raw
                    .as_deref()
                    .and_then(parse_model_enum_str)
                    .or_else(|| anchor.usage.as_ref().and_then(|u| u.model_enum));

                if let (Some(slug), Some(eid)) = (&valid_slug, enum_num) {
                    session_enum_map.insert(eid, slug.clone());
                    learned_pairs.insert(eid, slug.clone());
                    if eid < 1000 {
                        session_enum_map.insert(1000 + eid, slug.clone());
                        learned_pairs.insert(1000 + eid, slug.clone());
                    }
                }
                raw_anchors.push((anchor.last_step_index, enum_num, valid_slug));
            }
        }
    }

    let mut step_to_model: HashMap<i64, String> = HashMap::new();
    let mut anchor_positions: BTreeMap<i64, String> = BTreeMap::new();

    for (last_step_opt, enum_opt, slug_opt) in raw_anchors {
        let resolved =
            slug_opt.or_else(|| enum_opt.and_then(|eid| session_enum_map.get(&eid).cloned()));
        if let (Some(step_idx), Some(model_raw)) = (last_step_opt, resolved) {
            step_to_model.insert(step_idx, model_raw.clone());
            step_to_model.insert(step_idx + 1, model_raw.clone());
            anchor_positions.insert(step_idx, model_raw);
        }
    }
    let sorted_anchors: Vec<(i64, String)> = anchor_positions.into_iter().collect();

    parsed.learned_enums = learned_pairs.into_iter().collect();

    // 3. Pass 2: steps -> UsageMetadata + timestamps + title fallback
    if !tables.contains("steps") {
        return Ok(parsed);
    }

    struct RawStep {
        idx: i64,
        ts_ms: Option<i64>,
        usage: agy_proto::UsageMetadata,
        model_raw: Option<String>,
        model_enum: Option<u64>,
    }

    let mut raw_steps: Vec<RawStep> = Vec::new();
    {
        let mut stmt =
            conn.prepare("SELECT idx, metadata, step_payload FROM steps ORDER BY idx ASC")?;
        let rows = stmt.query_map([], |r| {
            let idx: i64 = r.get(0)?;
            let meta: Option<Vec<u8>> = r.get(1)?;
            let payload: Option<Vec<u8>> = r.get(2)?;
            Ok((idx, meta, payload))
        })?;

        for row in rows {
            let (idx, meta_opt, payload_opt) = row?;
            if idx > parsed.last_step_index {
                parsed.last_step_index = idx;
            }
            if parsed.title.is_none()
                && (0..=3).contains(&idx)
                && let Some(pl) = payload_opt.as_deref()
            {
                parsed.title = extract_step_payload_title(pl);
            }
            let Some(meta_bytes) = meta_opt.as_deref() else {
                continue;
            };
            let sm = decode_step_metadata(meta_bytes);
            let Some(usage) = sm.usage.clone() else {
                continue;
            };
            let ts_ms = sm.best_timestamp_ms();
            let u_enum = usage.model_enum;

            // 4-tier dynamic model resolution (ZERO hardcoded default model!)
            // 1. Explicit `model_enum` known in session/global registry
            // 2. Direct `gen_metadata` anchor at `idx`
            // 3. Valid `steps.metadata.generator_model`
            // 4. Honest `unknown-model-<enum>` if step explicitly carried an unseen enum
            //    (never misattribute an unseen enum to an earlier step's anchor!)
            // 5. Nearest preceding anchor when no enum was present
            let resolved_raw = u_enum
                .and_then(|eid| session_enum_map.get(&eid).cloned())
                .or_else(|| step_to_model.get(&idx).cloned())
                .or_else(|| {
                    sm.generator_model
                        .as_deref()
                        .filter(|s| is_valid_model_slug(s))
                        .map(|s| s.to_string())
                })
                .or_else(|| u_enum.map(format_unknown_enum))
                .or_else(|| nearest_preceding_anchor(&sorted_anchors, idx));

            raw_steps.push(RawStep {
                idx,
                ts_ms,
                usage,
                model_raw: resolved_raw,
                model_enum: u_enum,
            });
        }
    }

    // 4. Neighbor timestamp inference (BUG-018) + 5-min future clock-skew clamp.
    let now_ms = Utc::now().timestamp_millis();
    let fallback_ts = parsed
        .started_at_ms
        .or_else(|| db_mtime_ms.map(|m| m.min(now_ms)));
    let filled_ts = fill_missing_timestamps(
        &raw_steps.iter().map(|s| s.ts_ms).collect::<Vec<_>>(),
        fallback_ts,
        now_ms,
    );

    let mut model_totals: HashMap<String, u64> = HashMap::new();
    for (rs, ts_opt) in raw_steps.into_iter().zip(filled_ts) {
        let model_raw = rs.model_raw;
        let model_canonical = model_raw.as_deref().map(|raw| {
            if raw.starts_with("unknown-model-") {
                raw.to_string()
            } else {
                normalize_model_slug(raw)
            }
        });
        if let Some(ref mc) = model_canonical {
            *model_totals.entry(mc.clone()).or_insert(0) += rs.usage.total_tokens();
        }
        if let Some(ts) = ts_opt {
            parsed.started_at_ms = Some(parsed.started_at_ms.map_or(ts, |a| a.min(ts)));
            parsed.last_activity_ms = Some(parsed.last_activity_ms.map_or(ts, |a| a.max(ts)));
        }

        let hour_bucket = ts_opt.map(ms_to_local_hour_bucket);

        parsed.turns.push(TurnRecord {
            conversation_id: conversation_id.to_string(),
            step_index: rs.idx,
            source_kind: SourceKind::ConvDb,
            timestamp_ms: ts_opt,
            hour_bucket,
            model_raw,
            model_canonical,
            model_enum: rs.model_enum,
            new_input_tokens: Some(rs.usage.new_input_tokens),
            cache_read_tokens: Some(rs.usage.cache_read_tokens),
            cache_creation_tokens: rs.usage.cache_write_tokens, // honest NULL when absent
            thinking_tokens: Some(rs.usage.thinking_tokens),
            candidate_tokens: Some(rs.usage.candidate_tokens),
            total_output_tokens: Some(rs.usage.total_output_tokens),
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
        });
    }

    parsed.dominant_model = model_totals
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map(|(m, _)| m);

    Ok(parsed)
}

fn nearest_preceding_anchor(anchors: &[(i64, String)], step_idx: i64) -> Option<String> {
    if anchors.is_empty() {
        return None;
    }
    let pos = anchors.partition_point(|(idx, _)| *idx <= step_idx);
    if pos == 0 {
        None
    } else {
        Some(anchors[pos - 1].1.clone())
    }
}

/// Fills missing step timestamps via nearest preceding -> nearest following -> fallback.
/// Clamps timestamps in `(now, now + 5m]` to `now`; drops timestamps `> now + 5m`.
pub fn fill_missing_timestamps(
    raw: &[Option<i64>],
    fallback_ms: Option<i64>,
    now_ms: i64,
) -> Vec<Option<i64>> {
    let n = raw.len();
    let mut out = vec![None; n];

    // Forward pass: carry nearest preceding timestamp.
    let mut prev: Option<i64> = None;
    for i in 0..n {
        if let Some(t) = raw[i] {
            prev = Some(t);
            out[i] = Some(t);
        } else {
            out[i] = prev;
        }
    }

    // Backward pass: fill leading gaps from nearest following timestamp.
    let mut next: Option<i64> = None;
    for i in (0..n).rev() {
        if let Some(t) = raw[i] {
            next = Some(t);
        } else if out[i].is_none() {
            out[i] = next.or(fallback_ms);
        }
    }

    // Apply 5-minute future clock-skew guard.
    for slot in &mut out {
        if let Some(t) = *slot {
            if t > now_ms + FUTURE_SKEW_MS {
                *slot = None;
            } else if t > now_ms {
                *slot = Some(now_ms);
            }
        }
    }

    out
}

pub fn ms_to_local_hour_bucket(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|dt| dt.with_timezone(&Local).format("%Y-%m-%dT%H").to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbor_timestamp_fill_and_future_skew_guard() {
        let now = 1_767_225_600_000i64;
        let raw = vec![
            None,
            Some(now - 60_000),
            None,
            Some(now + 120_000), // +2m -> clamp to now
            Some(now + 600_000), // +10m -> drop (None)
        ];
        let filled = fill_missing_timestamps(&raw, Some(now - 999_999), now);
        assert_eq!(
            filled,
            vec![
                Some(now - 60_000),
                Some(now - 60_000),
                Some(now - 60_000),
                Some(now),
                None,
            ]
        );
    }
}
