use serde::{Deserialize, Serialize};

const MAX_DELTA_EDITS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepItem {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepDelta {
    pub base_revision: String,
    pub new_revision: String,
    pub start: usize,
    pub delete_count: usize,
    pub insert: Vec<StepItem>,
}

/// Deterministic 64-bit FNV-1a hex revision over a slice of `StepItem`s.
pub fn hash_steps_revision(steps: &[StepItem]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    mix(&mut h, &(steps.len() as u64).to_le_bytes());
    for s in steps {
        mix(&mut h, &s.step_index.to_le_bytes());
        mix(&mut h, &s.timestamp_ms.unwrap_or(-1).to_le_bytes());
        if let Some(m) = &s.model {
            mix(&mut h, m.as_bytes());
        }
        mix(&mut h, &[0xff]);
        mix(
            &mut h,
            &s.new_input_tokens.unwrap_or(u64::MAX).to_le_bytes(),
        );
        mix(
            &mut h,
            &s.cache_read_tokens.unwrap_or(u64::MAX).to_le_bytes(),
        );
        mix(&mut h, &s.thinking_tokens.unwrap_or(u64::MAX).to_le_bytes());
        mix(
            &mut h,
            &s.candidate_tokens.unwrap_or(u64::MAX).to_le_bytes(),
        );
        mix(
            &mut h,
            &s.total_output_tokens.unwrap_or(u64::MAX).to_le_bytes(),
        );
        mix(&mut h, &[u8::from(s.is_checkpoint)]);
        mix(&mut h, s.measurement_kind.as_bytes());
        mix(&mut h, &[0xfe]);
    }
    format!("{h:016x}")
}

/// Computes a minimal single-splice patch `(start, delete_count, insert)` using common
/// prefix and suffix scanning.
///
/// Returns `None` (signaling caller to send the full `steps` array) when
/// `changed > 128` or `changed * 2 >= curr.len().max(1)`.
pub fn compute_step_delta(
    prev: &[StepItem],
    curr: &[StepItem],
    base_rev: &str,
    new_rev: &str,
) -> Option<StepDelta> {
    let min_len = prev.len().min(curr.len());
    let mut prefix = 0usize;
    while prefix < min_len && prev[prefix] == curr[prefix] {
        prefix += 1;
    }

    let max_suffix = min_len.saturating_sub(prefix);
    let mut suffix = 0usize;
    while suffix < max_suffix && prev[prev.len() - 1 - suffix] == curr[curr.len() - 1 - suffix] {
        suffix += 1;
    }

    let delete_count = prev.len() - prefix - suffix;
    let insert_len = curr.len() - prefix - suffix;
    let changed = delete_count.max(insert_len);

    if changed > MAX_DELTA_EDITS || changed.saturating_mul(2) >= curr.len().max(1) {
        return None;
    }

    Some(StepDelta {
        base_revision: base_rev.to_string(),
        new_revision: new_rev.to_string(),
        start: prefix,
        delete_count,
        insert: curr[prefix..prefix + insert_len].to_vec(),
    })
}

pub fn apply_step_delta(prev: &[StepItem], delta: &StepDelta) -> Vec<StepItem> {
    let mut out = prev.to_vec();
    let end = delta
        .start
        .saturating_add(delta.delete_count)
        .min(out.len());
    out.splice(delta.start..end, delta.insert.iter().cloned());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_step(idx: i64, tok: u64) -> StepItem {
        StepItem {
            step_index: idx,
            timestamp_ms: Some(1_000 + idx),
            model: Some("model-a".to_string()),
            new_input_tokens: Some(tok),
            cache_read_tokens: Some(0),
            thinking_tokens: Some(0),
            candidate_tokens: Some(10),
            total_output_tokens: Some(10),
            is_checkpoint: false,
            measurement_kind: "observed".to_string(),
        }
    }

    #[test]
    fn step_delta_append_edit_truncate_and_fallback() {
        let base: Vec<StepItem> = (0..10).map(|i| mk_step(i, 100)).collect();
        let rev0 = hash_steps_revision(&base);

        // Append 1 step
        let mut appended = base.clone();
        appended.push(mk_step(10, 200));
        let rev1 = hash_steps_revision(&appended);
        let d_app = compute_step_delta(&base, &appended, &rev0, &rev1).expect("append delta");
        assert_eq!(d_app.start, 10);
        assert_eq!(d_app.delete_count, 0);
        assert_eq!(d_app.insert.len(), 1);
        assert_eq!(apply_step_delta(&base, &d_app), appended);

        // Middle edit
        let mut edited = base.clone();
        edited[4] = mk_step(4, 999);
        let rev2 = hash_steps_revision(&edited);
        let d_edit = compute_step_delta(&base, &edited, &rev0, &rev2).expect("edit delta");
        assert_eq!(d_edit.start, 4);
        assert_eq!(d_edit.delete_count, 1);
        assert_eq!(d_edit.insert.len(), 1);
        assert_eq!(apply_step_delta(&base, &d_edit), edited);

        // Truncate tail
        let truncated = base[..8].to_vec();
        let rev3 = hash_steps_revision(&truncated);
        let d_trunc = compute_step_delta(&base, &truncated, &rev0, &rev3).expect("trunc delta");
        assert_eq!(d_trunc.start, 8);
        assert_eq!(d_trunc.delete_count, 2);
        assert!(d_trunc.insert.is_empty());
        assert_eq!(apply_step_delta(&base, &d_trunc), truncated);

        // >128 edits falls back to None (full snapshot)
        let big_prev: Vec<StepItem> = (0..400).map(|i| mk_step(i, 1)).collect();
        let mut big_curr = big_prev.clone();
        for s in big_curr.iter_mut().take(150) {
            s.new_input_tokens = Some(2);
        }
        assert!(compute_step_delta(&big_prev, &big_curr, "a", "b").is_none());
    }
}
