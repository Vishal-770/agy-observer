use percent_encoding::percent_decode_str;

use crate::wire::{WireValue, parse_fields, parse_timestamp_ms};

/// Decoded `UsageMetadata` / `ModelUsageStats` from `steps.metadata[9]`
/// or `gen_metadata.data[1->4]`.
///
/// Empirically verified against live Antigravity DBs and `codeium_common.proto`:
/// - field `9` = `thinking_tokens` (reasoning)
/// - field `10` = `candidate_tokens` (visible text + tool calls)
/// - field `3` = `total_output_tokens` (`== f9 + f10`)
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageMetadata {
    pub model_enum: Option<u64>,
    pub new_input_tokens: u64,
    pub total_output_tokens: u64,
    pub cache_write_tokens: Option<u64>,
    pub cache_read_tokens: u64,
    pub api_provider: Option<u64>,
    pub message_id: Option<String>,
    pub thinking_tokens: u64,
    pub candidate_tokens: u64,
    pub response_id: Option<String>,
    pub provider_assigned_message_id: Option<String>,
}

impl UsageMetadata {
    pub fn total_tokens(&self) -> u64 {
        self.new_input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens.unwrap_or(0))
            .saturating_add(self.total_output_tokens)
    }

    pub fn is_empty(&self) -> bool {
        self.total_tokens() == 0
    }
}

pub fn decode_usage_metadata(buf: &[u8]) -> UsageMetadata {
    let mut u = UsageMetadata::default();
    for (fnum, val) in parse_fields(buf) {
        match (fnum, val) {
            (1, WireValue::Varint(v)) => u.model_enum = Some(v),
            (2, WireValue::Varint(v)) => u.new_input_tokens = v,
            (3, WireValue::Varint(v)) => u.total_output_tokens = v,
            (4, WireValue::Varint(v)) => u.cache_write_tokens = Some(v),
            (5, WireValue::Varint(v)) => u.cache_read_tokens = v,
            (6, WireValue::Varint(v)) => u.api_provider = Some(v),
            (7, WireValue::Bytes(b)) => u.message_id = bytes_to_ascii_opt(b),
            (9, WireValue::Varint(v)) => u.thinking_tokens = v,
            (10, WireValue::Varint(v)) => u.candidate_tokens = v,
            (11, WireValue::Bytes(b)) => u.response_id = bytes_to_ascii_opt(b),
            (12, WireValue::Bytes(b)) => u.provider_assigned_message_id = bytes_to_ascii_opt(b),
            _ => {}
        }
    }
    // Derive candidate_tokens when total_output_tokens is populated without tag 10.
    if u.total_output_tokens > 0 && u.candidate_tokens == 0 {
        u.candidate_tokens = u.total_output_tokens.saturating_sub(u.thinking_tokens);
    }
    u
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepMetadata {
    pub created_at_ms: Option<i64>,
    pub viewable_at_ms: Option<i64>,
    pub finished_generating_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub started_at_ms: Option<i64>,
    pub usage: Option<UsageMetadata>,
    pub generator_model: Option<String>,
    pub requested_model: Option<String>,
    pub tool_call_output_tokens: Option<u64>,
}

impl StepMetadata {
    /// Returns best available timestamp probing `(1, 6, 7, 8, 32)`.
    pub fn best_timestamp_ms(&self) -> Option<i64> {
        self.created_at_ms
            .or(self.viewable_at_ms)
            .or(self.finished_generating_at_ms)
            .or(self.completed_at_ms)
            .or(self.started_at_ms)
    }
}

pub fn decode_step_metadata(buf: &[u8]) -> StepMetadata {
    let mut m = StepMetadata::default();
    for (fnum, val) in parse_fields(buf) {
        match (fnum, val) {
            (1, WireValue::Bytes(b)) => m.created_at_ms = parse_timestamp_ms(b),
            (6, WireValue::Bytes(b)) => m.viewable_at_ms = parse_timestamp_ms(b),
            (7, WireValue::Bytes(b)) => m.finished_generating_at_ms = parse_timestamp_ms(b),
            (8, WireValue::Bytes(b)) => m.completed_at_ms = parse_timestamp_ms(b),
            (9, WireValue::Bytes(b)) => {
                let u = decode_usage_metadata(b);
                if !u.is_empty() {
                    m.usage = Some(u);
                }
            }
            (11, WireValue::Bytes(b)) => m.generator_model = bytes_to_utf8_opt(b),
            (13, WireValue::Bytes(b)) => m.requested_model = bytes_to_utf8_opt(b),
            (23, WireValue::Varint(v)) => m.tool_call_output_tokens = Some(v),
            (32, WireValue::Bytes(b)) => m.started_at_ms = parse_timestamp_ms(b),
            _ => {}
        }
    }
    m
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GenMetadataAnchor {
    pub usage: Option<UsageMetadata>,
    pub model_slug: Option<String>,
    pub last_step_index: Option<i64>,
    pub model_enum_raw: Option<String>,
}

/// Decodes all repeated Field `1` generation records from `gen_metadata.data`.
pub fn decode_gen_metadata_anchors(buf: &[u8]) -> Vec<GenMetadataAnchor> {
    let mut anchors = Vec::new();
    for (fnum, val) in parse_fields(buf) {
        if fnum != 1 {
            continue;
        }
        let WireValue::Bytes(rec_bytes) = val else {
            continue;
        };
        let mut anchor = GenMetadataAnchor::default();
        for (sf, sv) in parse_fields(rec_bytes) {
            match (sf, sv) {
                (4, WireValue::Bytes(b)) => {
                    let u = decode_usage_metadata(b);
                    if !u.is_empty() {
                        anchor.usage = Some(u);
                    }
                }
                (19, WireValue::Bytes(b)) => {
                    anchor.model_slug = bytes_to_utf8_opt(b);
                }
                (20, WireValue::Bytes(kv_bytes)) => {
                    let mut key: Option<&str> = None;
                    let mut val_s: Option<&str> = None;
                    for (kf, kv) in parse_fields(kv_bytes) {
                        if let WireValue::Bytes(kb) = kv {
                            match kf {
                                1 => key = std::str::from_utf8(kb).ok(),
                                2 => val_s = std::str::from_utf8(kb).ok(),
                                _ => {}
                            }
                        }
                    }
                    if let (Some(k), Some(v)) = (key, val_s) {
                        match k {
                            "last_step_index" => {
                                anchor.last_step_index = v.trim().parse::<i64>().ok();
                            }
                            "model_enum" => {
                                let trimmed = v.trim();
                                if !trimmed.is_empty() {
                                    anchor.model_enum_raw = Some(trimmed.to_string());
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        if anchor.usage.is_some()
            || anchor.model_slug.is_some()
            || anchor.last_step_index.is_some()
            || anchor.model_enum_raw.is_some()
        {
            anchors.push(anchor);
        }
    }
    anchors
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrajectoryMetaBlob {
    pub workspace_uri: Option<String>,
    pub started_at_ms: Option<i64>,
}

/// Decodes `trajectory_metadata_blob.data`:
/// - Field `1 -> 1`: workspace URI (percent-decoded)
/// - Field `2`: `google.protobuf.Timestamp` session start
pub fn decode_trajectory_meta_blob(buf: &[u8]) -> TrajectoryMetaBlob {
    let mut out = TrajectoryMetaBlob::default();
    for (fnum, val) in parse_fields(buf) {
        match (fnum, val) {
            (1, WireValue::Bytes(sub)) => {
                for (sf, sv) in parse_fields(sub) {
                    if sf == 1
                        && let WireValue::Bytes(uri_bytes) = sv
                        && let Ok(raw) = std::str::from_utf8(uri_bytes)
                    {
                        let decoded = percent_decode_str(raw).decode_utf8_lossy();
                        let trimmed = decoded.trim();
                        if !trimmed.is_empty() {
                            out.workspace_uri = Some(trimmed.to_string());
                        }
                    }
                }
            }
            (2, WireValue::Bytes(ts_bytes)) => {
                out.started_at_ms = parse_timestamp_ms(ts_bytes);
            }
            _ => {}
        }
    }
    out
}

/// Extracts a clean short title from `steps.step_payload` (`Field 19 -> 2`).
pub fn extract_step_payload_title(buf: &[u8]) -> Option<String> {
    let mut raw_text: Option<&str> = None;
    for (fnum, val) in parse_fields(buf) {
        if fnum == 19
            && let WireValue::Bytes(sub) = val
        {
            for (sf, sv) in parse_fields(sub) {
                if sf == 2
                    && let WireValue::Bytes(tb) = sv
                    && let Ok(s) = std::str::from_utf8(tb)
                {
                    raw_text = Some(s);
                    break;
                }
            }
        }
    }
    let text = raw_text?;
    let cleaned = strip_wrapper_tags(text);
    let first_line = cleaned
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('/'))?;
    let truncated: String = first_line.chars().take(80).collect();
    if truncated.is_empty() {
        None
    } else {
        Some(truncated)
    }
}

fn strip_wrapper_tags(s: &str) -> String {
    let mut text = s.to_string();
    for tag in [
        "ADDITIONAL_METADATA",
        "USER_SETTINGS_CHANGE",
        "EPHEMERAL_MESSAGE",
    ] {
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
    text
}

fn bytes_to_utf8_opt(b: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(b).ok()?.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn bytes_to_ascii_opt(b: &[u8]) -> Option<String> {
    if b.is_empty() || !b.iter().all(|c| (0x20..0x7f).contains(c)) {
        return None;
    }
    bytes_to_utf8_opt(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn enc_v(field: u32, v: u64, out: &mut Vec<u8>) {
        enc_varint(u64::from(field) << 3, out);
        enc_varint(v, out);
    }

    fn enc_b(field: u32, data: &[u8], out: &mut Vec<u8>) {
        enc_varint((u64::from(field) << 3) | 2, out);
        enc_varint(data.len() as u64, out);
        out.extend_from_slice(data);
    }

    #[test]
    fn usage_metadata_field_9_is_thinking_and_10_is_candidate() {
        let mut msg = Vec::new();
        enc_v(1, 1532, &mut msg); // model_enum
        enc_v(2, 9360, &mut msg); // new_input_tokens
        enc_v(3, 1792, &mut msg); // total_output_tokens == 593 + 1199
        // tag 4 (cache_write_tokens) intentionally omitted -> must stay None!
        enc_v(5, 23862, &mut msg); // cache_read_tokens
        enc_v(6, 24, &mut msg); // api_provider
        enc_b(7, b"msg-abc", &mut msg);
        enc_v(9, 593, &mut msg); // thinking_tokens
        enc_v(10, 1199, &mut msg); // candidate_tokens

        let u = decode_usage_metadata(&msg);
        assert_eq!(u.model_enum, Some(1532));
        assert_eq!(u.new_input_tokens, 9360);
        assert_eq!(u.cache_read_tokens, 23862);
        assert_eq!(u.cache_write_tokens, None);
        assert_eq!(u.thinking_tokens, 593);
        assert_eq!(u.candidate_tokens, 1199);
        assert_eq!(u.total_output_tokens, 1792);
        assert_eq!(
            u.thinking_tokens + u.candidate_tokens,
            u.total_output_tokens
        );
        assert_eq!(u.message_id.as_deref(), Some("msg-abc"));
    }

    #[test]
    fn usage_metadata_derives_candidate_when_tag_10_absent() {
        let mut msg = Vec::new();
        enc_v(2, 100, &mut msg);
        enc_v(3, 500, &mut msg);
        enc_v(4, 250, &mut msg); // cache_write explicitly present
        enc_v(9, 120, &mut msg);

        let u = decode_usage_metadata(&msg);
        assert_eq!(u.cache_write_tokens, Some(250));
        assert_eq!(u.thinking_tokens, 120);
        assert_eq!(u.candidate_tokens, 380);
    }

    #[test]
    fn decodes_gen_metadata_anchors_and_kv_map() {
        let mut kv_step = Vec::new();
        enc_b(1, b"last_step_index", &mut kv_step);
        enc_b(2, b"12", &mut kv_step);

        let mut kv_enum = Vec::new();
        enc_b(1, b"model_enum", &mut kv_enum);
        enc_b(2, b"MODEL_PLACEHOLDER_M999", &mut kv_enum);

        let mut rec = Vec::new();
        enc_b(19, b"brand-new-model-x", &mut rec);
        enc_b(20, &kv_step, &mut rec);
        enc_b(20, &kv_enum, &mut rec);

        let mut outer = Vec::new();
        enc_b(1, &rec, &mut outer);

        let anchors = decode_gen_metadata_anchors(&outer);
        assert_eq!(anchors.len(), 1);
        assert_eq!(anchors[0].model_slug.as_deref(), Some("brand-new-model-x"));
        assert_eq!(anchors[0].last_step_index, Some(12));
        assert_eq!(
            anchors[0].model_enum_raw.as_deref(),
            Some("MODEL_PLACEHOLDER_M999")
        );
    }

    #[test]
    fn extracts_cleaned_step_payload_title() {
        let mut sub = Vec::new();
        enc_b(
            2,
            b"<ADDITIONAL_METADATA>time</ADDITIONAL_METADATA><USER_REQUEST>\n/goal\nBuild clean Rust parser\n</USER_REQUEST>",
            &mut sub,
        );
        let mut outer = Vec::new();
        enc_b(19, &sub, &mut outer);
        assert_eq!(
            extract_step_payload_title(&outer).as_deref(),
            Some("Build clean Rust parser")
        );
    }
}
