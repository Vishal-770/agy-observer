use crate::types::BillingChannel;

const EFFORT_SUFFIXES: &[&str] = &[
    "-xhigh",
    "-thinking",
    "-control",
    "-tiered",
    "-medium",
    "-agent",
    "-high",
    "-low",
    "-n",
];

/// Returns true if `s` looks like a genuine human/canonical model slug
/// rather than a placeholder, bare enum integer, or empty value.
pub fn is_valid_model_slug(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    let upper = t.to_ascii_uppercase();
    if upper == "UNKNOWN"
        || upper == "MODEL_UNKNOWN"
        || upper == "MODEL_UNSPECIFIED"
        || upper.starts_with("MODEL_PLACEHOLDER_")
        || upper.starts_with("MODEL_INTERNAL_")
        || upper.ends_with("_INTERNAL_BYOM")
    {
        return false;
    }
    // Reject bare integers ("1532") or bare M<digits> ("M298", "m33").
    if t.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if let Some(rest) = t.strip_prefix('M').or_else(|| t.strip_prefix('m'))
        && !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    // Must contain at least one ASCII letter and no control chars.
    t.bytes().any(|b| b.is_ascii_alphabetic()) && !t.bytes().any(|b| b < 0x20 || b == 0x7f)
}

/// Normalizes a raw model slug by lowercasing and stripping ONLY end-anchored
/// effort/routing suffixes so novel version tags (e.g. `gemini-4-ultra-v2`) stay intact.
pub fn normalize_model_slug(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    if let Some(stripped) = s.strip_prefix("models/") {
        s = stripped.to_string();
    }
    loop {
        let mut stripped_any = false;
        for suf in EFFORT_SUFFIXES {
            if let Some(head) = s.strip_suffix(suf)
                && !head.is_empty()
                && !head.ends_with('-')
            {
                s = head.to_string();
                stripped_any = true;
                break;
            }
        }
        if !stripped_any {
            break;
        }
    }
    s
}

/// Formats an unseen model enum honestly without fabricating a hardcoded model name.
pub fn format_unknown_enum(enum_id: u64) -> String {
    format!("unknown-model-{enum_id}")
}

/// Parses model enum identifiers such as `"MODEL_PLACEHOLDER_M298"`, `"M298"`, or `"1298"`.
pub fn parse_model_enum_str(s: &str) -> Option<u64> {
    let mut t = s.trim();
    if let Some(rest) = t.strip_prefix("MODEL_PLACEHOLDER_") {
        t = rest;
    }
    if let Some(rest) = t.strip_prefix('M').or_else(|| t.strip_prefix('m')) {
        t = rest;
    }
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    t.parse::<u64>().ok()
}

/// Classifies billing channel dynamically from model ID, label, and pricing type.
pub fn classify_billing_channel(
    raw_id: &str,
    label: Option<&str>,
    pricing_type: Option<&str>,
) -> BillingChannel {
    let lower = raw_id.to_ascii_lowercase();
    if let Some(pt) = pricing_type {
        let pt_u = pt.to_ascii_uppercase();
        if pt_u.contains("BYOK") {
            return BillingChannel::ExternalCustom;
        }
        if pt_u.contains("API") {
            return BillingChannel::GeminiApi;
        }
    }
    if lower.starts_with("agy-ext-") || lower.starts_with("custom-") || lower.ends_with("_byok") {
        return BillingChannel::ExternalCustom;
    }
    if let Some(lbl) = label
        && let Some((_, src)) = lbl.split_once(" · ")
    {
        let src_l = src.to_ascii_lowercase();
        if src_l.contains("vertex") {
            return BillingChannel::VertexAi;
        }
        if src_l.contains("gemini api") || src_l.contains("ai studio") {
            return BillingChannel::GeminiApi;
        }
        return BillingChannel::ExternalCustom;
    }
    if lower.starts_with("vertex/") || lower.starts_with("vertex_ai/") {
        return BillingChannel::VertexAi;
    }
    if let Some(num) = parse_model_enum_str(raw_id)
        && (1200..=1650).contains(&num)
        && raw_id
            .to_ascii_uppercase()
            .starts_with("MODEL_PLACEHOLDER_")
    {
        return BillingChannel::ExternalCustom;
    }
    if is_valid_model_slug(raw_id) {
        BillingChannel::Official
    } else {
        BillingChannel::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_slug_filters_placeholders_and_digits() {
        assert!(!is_valid_model_slug(""));
        assert!(!is_valid_model_slug("   "));
        assert!(!is_valid_model_slug("1532"));
        assert!(!is_valid_model_slug("M298"));
        assert!(!is_valid_model_slug("m33"));
        assert!(!is_valid_model_slug("MODEL_PLACEHOLDER_M298"));
        assert!(!is_valid_model_slug("MODEL_UNSPECIFIED"));
        assert!(!is_valid_model_slug("MODEL_UNKNOWN"));
        assert!(!is_valid_model_slug("MODEL_GOOGLE_INTERNAL_BYOM"));
        assert!(is_valid_model_slug("gemini-4-neon-medium"));
        assert!(is_valid_model_slug("claude-sonnet-5-5-thinking"));
        assert!(is_valid_model_slug("brand-new-model-x"));
    }

    #[test]
    fn normalize_preserves_novel_version_tags() {
        assert_eq!(
            normalize_model_slug("gemini-4-ultra-v2"),
            "gemini-4-ultra-v2"
        );
        assert_eq!(
            normalize_model_slug("gemini-4-neon-medium"),
            "gemini-4-neon"
        );
        assert_eq!(
            normalize_model_slug("models/gemini-4-hydrogen-tiered-high"),
            "gemini-4-hydrogen"
        );
        assert_eq!(
            normalize_model_slug("claude-opus-5-5-xhigh"),
            "claude-opus-5-5"
        );
        assert_eq!(
            normalize_model_slug("gemini-high-capacity-v3"),
            "gemini-high-capacity-v3"
        );
        assert_eq!(
            normalize_model_slug("gemini-3.8-flash-n"),
            "gemini-3.8-flash"
        );
    }

    #[test]
    fn parse_enum_handles_all_formats() {
        assert_eq!(parse_model_enum_str("MODEL_PLACEHOLDER_M298"), Some(298));
        assert_eq!(parse_model_enum_str("MODEL_PLACEHOLDER_33"), Some(33));
        assert_eq!(parse_model_enum_str("M999"), Some(999));
        assert_eq!(parse_model_enum_str("1532"), Some(1532));
        assert_eq!(parse_model_enum_str("gemini-4-neon"), None);
    }

    #[test]
    fn unknown_enum_format_is_honest() {
        assert_eq!(format_unknown_enum(1888), "unknown-model-1888");
    }

    #[test]
    fn billing_channel_classification() {
        assert_eq!(
            classify_billing_channel("gemini-4-neon", None, None),
            BillingChannel::Official
        );
        assert_eq!(
            classify_billing_channel("agy-ext-foo", None, None),
            BillingChannel::ExternalCustom
        );
        assert_eq!(
            classify_billing_channel("foo", Some("Foo · Vertex AI"), None),
            BillingChannel::VertexAi
        );
        assert_eq!(
            classify_billing_channel("foo", None, Some("MODEL_PRICING_TYPE_BYOK")),
            BillingChannel::ExternalCustom
        );
    }
}
