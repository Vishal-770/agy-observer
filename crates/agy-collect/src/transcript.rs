use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;

use agy_core::{
    MeasurementKind, PARSER_VERSION, SourceKind, TurnRecord, file_fingerprint, is_valid_model_slug,
    normalize_model_slug,
};
use anyhow::Result;
use chrono::DateTime;
use serde_json::Value;

use crate::conv_db::ms_to_local_hour_bucket;

#[derive(Debug, Clone, Default)]
pub struct TranscriptBatch {
    pub turns: Vec<TurnRecord>,
    pub new_offset: u64,
    pub last_step_index: i64,
    pub file_dev: u64,
    pub file_ino: u64,
    pub file_size: u64,
    pub mtime_ns: i128,
    pub rewound_from_step: Option<i64>,
    pub skipped_unchanged: bool,
    pub reset_from_start: bool,
    pub first_user_title: Option<String>,
}

/// Incrementally parses `transcript.jsonl` from `prev_offset`:
/// - Skips immediately if `(dev, ino)` matches and `file_size == prev_offset` (immune to mtime churn).
/// - Resets offset to `0` on truncation (`file_size < prev_offset`) or inode swap.
/// - Holds back trailing partial line lacking `\n`.
/// - Marks `CHECKPOINT` lines with `is_checkpoint = true` (never double-counted).
/// - Detects branch rewind (`step_index <= prev_last_step_index`).
/// - Lazily resolves `truncated_fields` via sibling `transcript_full.jsonl` when present.
#[allow(clippy::too_many_arguments)]
pub fn parse_transcript_incremental(
    transcript_path: &Path,
    conversation_id: &str,
    prev_dev: u64,
    prev_ino: u64,
    prev_offset: u64,
    prev_last_step: i64,
    force_rescan: bool,
) -> Result<TranscriptBatch> {
    let (id, file_size, mtime_ns) = file_fingerprint(transcript_path)?;

    let identity_matches = prev_dev == id.dev && prev_ino == id.ino;
    if !force_rescan && identity_matches && file_size == prev_offset {
        return Ok(TranscriptBatch {
            new_offset: prev_offset,
            last_step_index: prev_last_step,
            file_dev: id.dev,
            file_ino: id.ino,
            file_size,
            mtime_ns,
            skipped_unchanged: true,
            ..Default::default()
        });
    }

    let reset_from_start = force_rescan || !identity_matches || file_size < prev_offset;
    let start_offset = if reset_from_start { 0 } else { prev_offset };

    let mut file = File::open(transcript_path)?;
    file.seek(SeekFrom::Start(start_offset))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);

    let full_path = transcript_path.with_file_name("transcript_full.jsonl");
    let mut full_resolver: Option<FullTranscriptResolver> = None;

    let mut batch = TranscriptBatch {
        new_offset: start_offset,
        last_step_index: if reset_from_start { -1 } else { prev_last_step },
        file_dev: id.dev,
        file_ino: id.ino,
        file_size,
        mtime_ns,
        reset_from_start,
        ..Default::default()
    };

    let mut line_buf = Vec::new();
    let mut cursor = start_offset;

    loop {
        line_buf.clear();
        let bytes_read = reader.read_until(b'\n', &mut line_buf)?;
        if bytes_read == 0 {
            break;
        }
        // Hold back incomplete trailing line without trailing newline.
        if !line_buf.ends_with(b"\n") {
            break;
        }
        cursor += bytes_read as u64;

        let Ok(line_str) = std::str::from_utf8(&line_buf) else {
            continue;
        };
        let trimmed = line_str.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(mut obj) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let step_index = obj.get("step_index").and_then(|v| v.as_i64()).unwrap_or(-1);

        // Branch rewind detection: if step_index <= last_step_index, flag rewind.
        if step_index >= 0 && batch.last_step_index >= 0 && step_index <= batch.last_step_index {
            batch.rewound_from_step = Some(
                batch
                    .rewound_from_step
                    .map_or(step_index, |prev| prev.min(step_index)),
            );
            batch.turns.retain(|t| t.step_index < step_index);
        }
        if step_index > batch.last_step_index {
            batch.last_step_index = step_index;
        }

        // Lazy resolution for truncated fields via sibling transcript_full.jsonl.
        if step_index >= 0
            && obj
                .get("truncated_fields")
                .and_then(|v| v.as_array())
                .is_some_and(|a| !a.is_empty())
            && full_path.is_file()
        {
            let resolver = full_resolver.get_or_insert_with(|| {
                FullTranscriptResolver::build(&full_path).unwrap_or_default()
            });
            if let Some(full_obj) = resolver.fetch_step(&full_path, step_index) {
                merge_truncated_fields(&mut obj, &full_obj);
            }
        }

        let entry_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if entry_type == "USER_INPUT" && batch.first_user_title.is_none() {
            batch.first_user_title = obj
                .get("content")
                .and_then(|v| v.as_str())
                .and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty()))
                .map(|l| l.chars().take(80).collect());
        }

        if entry_type != "PLANNER_RESPONSE" && entry_type != "CHECKPOINT" {
            continue;
        }

        let is_checkpoint = entry_type == "CHECKPOINT";
        let ts_ms = obj
            .get("created_at")
            .and_then(|v| v.as_str())
            .and_then(parse_iso_any_frac_ms);
        let hour_bucket = ts_ms.map(ms_to_local_hour_bucket);

        let new_input = obj.get("input_tokens").and_then(|v| v.as_u64());
        let cache_read = obj.get("cache_read_tokens").and_then(|v| v.as_u64());
        let total_output = obj.get("output_tokens").and_then(|v| v.as_u64());
        let has_tokens = new_input.is_some() || cache_read.is_some() || total_output.is_some();

        let model_raw = obj
            .get("model")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let model_canonical = model_raw.as_deref().map(normalize_model_slug);

        batch.turns.push(TurnRecord {
            conversation_id: conversation_id.to_string(),
            step_index,
            source_kind: SourceKind::Transcript,
            timestamp_ms: ts_ms,
            hour_bucket,
            model_raw,
            model_canonical,
            model_enum: None,
            new_input_tokens: new_input,
            cache_read_tokens: cache_read,
            cache_creation_tokens: None, // honest NULL
            thinking_tokens: None,       // transcript.jsonl does not split thinking tokens
            candidate_tokens: None,
            total_output_tokens: total_output,
            context_max_tokens: None,
            ttft_ns: None,
            stream_ns: None,
            total_ns: None,
            decode_tps: None,
            tps_reject_reason: None,
            is_checkpoint,
            is_sidechain: false,
            is_image_gen: false,
            prompt_chars: None,
            prompt_text: None,
            error_code: obj
                .get("error_code")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            measurement_kind: if has_tokens {
                MeasurementKind::Observed
            } else {
                MeasurementKind::Unknown
            },
            parser_version: PARSER_VERSION,
        });
    }

    batch.new_offset = cursor;
    Ok(batch)
}

/// Lightweight scan extracting `(step_index -> model_raw)` from `PLANNER_RESPONSE`
/// lines in `transcript.jsonl`. Used to cross-pollinate `unknown-model-<enum>` turns
/// parsed from `conversations/*.db` without hardcoding any model names.
pub fn extract_transcript_step_models(transcript_path: &Path) -> HashMap<i64, String> {
    let mut map = HashMap::new();
    let Ok(file) = File::open(transcript_path) else {
        return map;
    };
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut line = String::new();
    loop {
        line.clear();
        let Ok(n) = reader.read_line(&mut line) else {
            break;
        };
        if n == 0 {
            break;
        }
        if !line.contains("\"model\"") || !line.contains("PLANNER_RESPONSE") {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if obj.get("type").and_then(|v| v.as_str()) != Some("PLANNER_RESPONSE") {
            continue;
        }
        if let (Some(step_idx), Some(model)) = (
            obj.get("step_index").and_then(|v| v.as_i64()),
            obj.get("model").and_then(|v| v.as_str()),
        ) && is_valid_model_slug(model)
        {
            map.insert(step_idx, model.trim().to_string());
        }
    }
    map
}

/// Parses RFC3339 timestamps including arbitrary Go nanosecond fractional precision.
pub fn parse_iso_any_frac_ms(s: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(s.trim())
        .ok()
        .map(|dt| dt.timestamp_millis())
}

fn merge_truncated_fields(target: &mut Value, full: &Value) {
    let Some(fields) = target
        .get("truncated_fields")
        .and_then(|v| v.as_array())
        .cloned()
    else {
        return;
    };
    let (Some(t_map), Some(f_map)) = (target.as_object_mut(), full.as_object()) else {
        return;
    };
    for f in fields {
        if let Some(key) = f.as_str()
            && let Some(full_val) = f_map.get(key)
        {
            t_map.insert(key.to_string(), full_val.clone());
        }
    }
}

/// Lazy byte-offset index over sibling `transcript_full.jsonl` keyed by `step_index`.
#[derive(Default)]
struct FullTranscriptResolver {
    offsets: HashMap<i64, u64>,
}

impl FullTranscriptResolver {
    fn build(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let mut offsets = HashMap::new();
        let mut buf = Vec::new();
        let mut pos = 0u64;

        loop {
            buf.clear();
            let n = reader.read_until(b'\n', &mut buf)?;
            if n == 0 {
                break;
            }
            if let Some(step_idx) = find_step_index_bytes(&buf) {
                offsets.insert(step_idx, pos);
            }
            pos += n as u64;
        }
        Ok(Self { offsets })
    }

    fn fetch_step(&self, path: &Path, step_index: i64) -> Option<Value> {
        let &offset = self.offsets.get(&step_index)?;
        let mut file = File::open(path).ok()?;
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        serde_json::from_str::<Value>(line.trim()).ok()
    }
}

fn find_step_index_bytes(line: &[u8]) -> Option<i64> {
    let needle = b"\"step_index\"";
    let start = line.windows(needle.len()).position(|w| w == needle)?;
    let mut rest = &line[start + needle.len()..];
    while let Some(&b) = rest.first() {
        if b == b':' || b == b' ' || b == b'\t' {
            rest = &rest[1..];
        } else {
            break;
        }
    }
    let end = rest
        .iter()
        .position(|b| !(b.is_ascii_digit() || *b == b'-'))
        .unwrap_or(rest.len());
    let num_str = std::str::from_utf8(&rest[..end]).ok()?;
    num_str.parse::<i64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, OpenOptions};
    use std::io::Write;

    #[test]
    fn incremental_partial_eof_truncation_rewind_and_full_resolver() {
        let dir = tempfile::tempdir().unwrap();
        let tp = dir.path().join("transcript.jsonl");
        let fp = dir.path().join("transcript_full.jsonl");

        fs::write(
            &fp,
            "{\"step_index\":1,\"type\":\"USER_INPUT\",\"content\":\"full prompt text here\"}\n",
        )
        .unwrap();

        let line1 = "{\"step_index\":1,\"type\":\"USER_INPUT\",\"content\":\"trunc...\",\"truncated_fields\":[\"content\"]}\n";
        let line2_partial = "{\"step_index\":2,\"type\":\"PLANNER_RESPONSE\",\"model\":\"model-z\",\"input_tokens\":100";
        fs::write(&tp, format!("{line1}{line2_partial}")).unwrap();

        // First pass: stops before incomplete trailing line!
        let b1 = parse_transcript_incremental(&tp, "c1", 0, 0, 0, -1, false).unwrap();
        assert_eq!(b1.new_offset, line1.len() as u64);
        assert_eq!(
            b1.first_user_title.as_deref(),
            Some("full prompt text here")
        );
        assert!(b1.turns.is_empty());

        // Mtime churn with identical size & inode must skip immediately.
        let b_skip = parse_transcript_incremental(
            &tp,
            "c1",
            b1.file_dev,
            b1.file_ino,
            b1.file_size, // pretend previous offset equals file size
            b1.last_step_index,
            false,
        )
        .unwrap();
        assert!(b_skip.skipped_unchanged);

        // Complete line2 + add CHECKPOINT line3.
        let mut f = OpenOptions::new().append(true).open(&tp).unwrap();
        writeln!(f, ",\"cache_read_tokens\":50,\"output_tokens\":25,\"created_at\":\"2026-12-01T10:00:00.123456789Z\"}}").unwrap();
        writeln!(f, "{{\"step_index\":3,\"type\":\"CHECKPOINT\",\"input_tokens\":999,\"output_tokens\":100,\"created_at\":\"2026-12-01T10:01:00Z\"}}").unwrap();
        drop(f);

        let b2 = parse_transcript_incremental(
            &tp,
            "c1",
            b1.file_dev,
            b1.file_ino,
            b1.new_offset,
            b1.last_step_index,
            false,
        )
        .unwrap();
        assert_eq!(b2.turns.len(), 2);
        assert!(!b2.turns[0].is_checkpoint);
        assert_eq!(b2.turns[0].new_input_tokens, Some(100));
        assert_eq!(b2.turns[0].thinking_tokens, None); // honest unknown
        assert!(b2.turns[1].is_checkpoint);

        // Truncate file -> resets from start.
        fs::write(
            &tp,
            "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"model\":\"model-z\",\"input_tokens\":5,\"output_tokens\":2}\n",
        )
        .unwrap();
        let b3 = parse_transcript_incremental(
            &tp,
            "c1",
            b2.file_dev,
            b2.file_ino,
            b2.new_offset,
            b2.last_step_index,
            false,
        )
        .unwrap();
        assert!(b3.reset_from_start);
        assert_eq!(b3.turns.len(), 1);

        // Branch rewind (step_index <= prev_last_step).
        let mut f = OpenOptions::new().append(true).open(&tp).unwrap();
        writeln!(
            f,
            "{{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"model\":\"model-z\",\"input_tokens\":7,\"output_tokens\":3}}"
        )
        .unwrap();
        drop(f);
        let b4 = parse_transcript_incremental(
            &tp,
            "c1",
            b3.file_dev,
            b3.file_ino,
            b3.new_offset,
            b3.last_step_index,
            false,
        )
        .unwrap();
        assert_eq!(b4.rewound_from_step, Some(1));
    }
}
