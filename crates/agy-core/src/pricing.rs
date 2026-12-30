use std::collections::BTreeMap;

use chrono::DateTime;
use serde::{Deserialize, Serialize};

use crate::model::normalize_model_slug;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PricingPhase {
    pub from: Option<String>,
    pub until: Option<String>,
    pub input: f64,
    #[serde(default)]
    pub cache: Option<f64>,
    #[serde(default, rename = "cacheWrite")]
    pub cache_write: Option<f64>,
    pub output: f64,
    #[serde(default)]
    pub reasoning: Option<f64>,
    #[serde(default, rename = "imageOutput")]
    pub image_output: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelPricing {
    pub input: f64,
    #[serde(default)]
    pub cache: Option<f64>,
    #[serde(default, rename = "cacheWrite")]
    pub cache_write: Option<f64>,
    pub output: f64,
    #[serde(default)]
    pub reasoning: Option<f64>,
    #[serde(default, rename = "imageOutput")]
    pub image_output: Option<f64>,
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default)]
    pub phases: Vec<PricingPhase>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedPricing {
    pub input: f64,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
    pub output: f64,
    pub reasoning: Option<f64>,
    pub image_output: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PricingCatalog {
    #[serde(default, rename = "schemaVersion")]
    pub schema_version: u32,
    #[serde(default, rename = "catalogVersion")]
    pub catalog_version: String,
    #[serde(default, rename = "updatedAt")]
    pub updated_at: String,
    #[serde(default)]
    pub pricing: BTreeMap<String, ModelPricing>,
}

fn valid_rate(r: f64) -> bool {
    r.is_finite() && (0.0..=10_000.0).contains(&r)
}

pub fn validate_entry_rates(input: f64, output: f64) -> bool {
    if !valid_rate(input) || !valid_rate(output) {
        return false;
    }
    // Reject pseudo-zero entries (`input == 0 && output == 0`).
    !(input == 0.0 && output == 0.0)
}

fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

impl PricingCatalog {
    /// Parses JSON and drops invalid entries (non-finite, negative, >10k, or 0/0).
    pub fn from_json_str(json: &str) -> Result<Self, serde_json::Error> {
        let mut cat: Self = serde_json::from_str(json)?;
        let cleaned = cat
            .pricing
            .into_iter()
            .filter_map(|(k, mut v)| {
                v.phases.retain(|p| validate_entry_rates(p.input, p.output));
                if validate_entry_rates(v.input, v.output) {
                    Some((k.to_ascii_lowercase(), v))
                } else {
                    None
                }
            })
            .collect();
        cat.pricing = cleaned;
        Ok(cat)
    }

    /// Resolves pricing using exact/tiered keys before canonical/base slugs.
    /// Returns `None` if no matching rate exists (strict-null rule).
    pub fn resolve_pricing(
        &self,
        raw_model: &str,
        canonical_model: &str,
        at_ms: Option<i64>,
    ) -> Option<ResolvedPricing> {
        let raw_l = raw_model.trim().to_ascii_lowercase();
        let raw_no_prefix = raw_l.strip_prefix("models/").unwrap_or(&raw_l);
        let raw_after_slash = raw_no_prefix
            .rsplit_once('/')
            .map(|(_, tail)| tail)
            .unwrap_or(raw_no_prefix);
        let can_l = canonical_model.trim().to_ascii_lowercase();
        let norm_raw = normalize_model_slug(raw_no_prefix);

        let candidates = [
            raw_l.as_str(),
            raw_no_prefix,
            raw_after_slash,
            can_l.as_str(),
            norm_raw.as_str(),
        ];

        let entry = candidates.iter().find_map(|k| {
            if k.is_empty() {
                None
            } else {
                self.pricing.get(*k)
            }
        })?;

        if let Some(ts) = at_ms {
            for phase in &entry.phases {
                let from_ok = match &phase.from {
                    Some(s) => parse_rfc3339_ms(s).is_some_and(|f| ts >= f),
                    None => true,
                };
                let until_ok = match &phase.until {
                    Some(s) => parse_rfc3339_ms(s).is_some_and(|u| ts < u),
                    None => true,
                };
                if from_ok && until_ok {
                    return Some(ResolvedPricing {
                        input: phase.input,
                        cache_read: phase.cache.filter(|r| valid_rate(*r)),
                        cache_write: phase.cache_write.filter(|r| valid_rate(*r)),
                        output: phase.output,
                        reasoning: phase.reasoning.filter(|r| valid_rate(*r)),
                        image_output: phase.image_output.filter(|r| valid_rate(*r)),
                    });
                }
            }
        }

        Some(ResolvedPricing {
            input: entry.input,
            cache_read: entry.cache.filter(|r| valid_rate(*r)),
            cache_write: entry.cache_write.filter(|r| valid_rate(*r)),
            output: entry.output,
            reasoning: entry.reasoning.filter(|r| valid_rate(*r)),
            image_output: entry.image_output.filter(|r| valid_rate(*r)),
        })
    }

    /// Estimates USD cost using the 5-category formula.
    /// Strict-null: returns `None` when the model is unpriced.
    #[allow(clippy::too_many_arguments)]
    pub fn estimate_cost_usd(
        &self,
        raw_model: &str,
        canonical_model: &str,
        at_ms: Option<i64>,
        new_input: u64,
        cache_read: u64,
        cache_write: u64,
        candidate_out: Option<u64>,
        thinking_out: Option<u64>,
        total_out: u64,
        is_image_gen: bool,
    ) -> Option<f64> {
        let p = self.resolve_pricing(raw_model, canonical_model, at_ms)?;
        let out_rate = if is_image_gen {
            p.image_output.unwrap_or(p.output)
        } else {
            p.output
        };
        let cache_read_rate = p.cache_read.unwrap_or(p.input);
        let cache_write_rate = p.cache_write.unwrap_or(p.input);
        let reasoning_rate = p.reasoning.unwrap_or(out_rate);

        let output_cost = match (candidate_out, thinking_out) {
            (Some(c), Some(t)) => (c as f64 * out_rate) + (t as f64 * reasoning_rate),
            _ => total_out as f64 * out_rate,
        };

        let total = (new_input as f64 * p.input)
            + (cache_read as f64 * cache_read_rate)
            + (cache_write as f64 * cache_write_rate)
            + output_cost;

        Some(total / 1_000_000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_zero_and_resolves_time_phases_and_strict_null() {
        let raw = r#"{
            "schemaVersion": 1,
            "catalogVersion": "test",
            "updatedAt": "2026-12-30T00:00:00Z",
            "pricing": {
                "bad-free": { "input": 0.0, "output": 0.0 },
                "model-a": {
                    "input": 2.0,
                    "cache": 0.2,
                    "output": 8.0,
                    "phases": [
                        {
                            "from": "2026-01-01T00:00:00Z",
                            "until": "2026-06-01T00:00:00Z",
                            "input": 1.0,
                            "cache": 0.1,
                            "output": 4.0
                        }
                    ]
                },
                "model-a-high": { "input": 3.0, "cache": 0.3, "output": 12.0 }
            }
        }"#;

        let cat = PricingCatalog::from_json_str(raw).unwrap();
        assert!(!cat.pricing.contains_key("bad-free"));

        // Exact tiered match wins over canonical base.
        let tiered = cat
            .resolve_pricing("model-a-high", "model-a", None)
            .unwrap();
        assert_eq!(tiered.input, 3.0);

        // Half-open [from, until): inside phase uses promo rate.
        let in_phase_ms = parse_rfc3339_ms("2026-03-15T12:00:00Z");
        let p_in = cat
            .resolve_pricing("model-a", "model-a", in_phase_ms)
            .unwrap();
        assert_eq!(p_in.input, 1.0);

        // Exact boundary `until` falls outside phase -> base rate.
        let at_until_ms = parse_rfc3339_ms("2026-06-01T00:00:00Z");
        let p_out = cat
            .resolve_pricing("model-a", "model-a", at_until_ms)
            .unwrap();
        assert_eq!(p_out.input, 2.0);

        // Unknown model returns None (strict-null).
        assert!(
            cat.resolve_pricing("future-model-z", "future-model-z", None)
                .is_none()
        );
        assert!(
            cat.estimate_cost_usd(
                "future-model-z",
                "future-model-z",
                None,
                1000,
                0,
                0,
                Some(500),
                Some(100),
                600,
                false,
            )
            .is_none()
        );

        let cost = cat
            .estimate_cost_usd(
                "model-a",
                "model-a",
                in_phase_ms,
                1_000_000,
                1_000_000,
                0,
                Some(500_000),
                Some(500_000),
                1_000_000,
                false,
            )
            .unwrap();
        assert!((cost - 5.1).abs() < 1e-9);
    }
}
