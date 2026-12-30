use std::collections::{BTreeMap, HashMap};

const BIN_OFFSET: i64 = 400;
const LOG_BASE: f64 = 1.02;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TpsRejection {
    MissingTtft,
    InconsistentTiming,
    ShortDecode,
    HeldBurst,
    SpeedOutlier,
    RelativeHeldBurst,
}

#[derive(Debug, Clone)]
pub struct TpsSample {
    pub model_key: String,
    pub output_tokens: u64,
    pub total_ns: i64,
    pub ttft_ns: Option<i64>,
    pub decode_tps: Option<f64>,
    pub reject: Option<TpsRejection>,
}

/// Magpie Pure Decode TPS (pass 1): nanosecond-exact filtering.
pub fn compute_pure_decode_tps(
    output_tokens: u64,
    total_ns: i64,
    ttft_ns: Option<i64>,
) -> Result<f64, TpsRejection> {
    let Some(ttft) = ttft_ns else {
        return Err(TpsRejection::MissingTtft);
    };
    if ttft < 0 || ttft > total_ns + 10_000_000 {
        return Err(TpsRejection::InconsistentTiming);
    }
    let decode_ns = total_ns - ttft;
    if decode_ns < 100_000_000 {
        return Err(TpsRejection::ShortDecode);
    }
    if decode_ns < 1_000_000_000 && ttft > 4 * decode_ns {
        return Err(TpsRejection::HeldBurst);
    }
    // Reject > 10,000 tok/s using integer arithmetic: output_tokens * 100_000 > decode_ns.
    if i128::from(output_tokens) * 100_000 > i128::from(decode_ns) {
        return Err(TpsRejection::SpeedOutlier);
    }
    Ok(output_tokens as f64 / (decode_ns as f64 / 1e9))
}

/// Magpie pass 2: per-model relative held-burst filter.
/// For any model with `>= 3` eligible samples, rejects samples where
/// `rate > 3.0 * median && ttft_ns > 4 * decode_ns`.
pub fn filter_relative_held_bursts(samples: &mut [TpsSample]) {
    let mut by_model: HashMap<String, Vec<f64>> = HashMap::new();
    for s in samples.iter() {
        if let Some(rate) = s.decode_tps {
            by_model.entry(s.model_key.clone()).or_default().push(rate);
        }
    }

    let medians: HashMap<String, f64> = by_model
        .into_iter()
        .filter(|(_, v)| v.len() >= 3)
        .map(|(k, mut v)| {
            v.sort_by(f64::total_cmp);
            let m = v[v.len() / 2];
            (k, m)
        })
        .collect();

    for s in samples.iter_mut() {
        if let (Some(rate), Some(ttft), Some(&baseline)) =
            (s.decode_tps, s.ttft_ns, medians.get(&s.model_key))
        {
            let decode_ns = s.total_ns - ttft;
            if rate > 3.0 * baseline && ttft > 4 * decode_ns {
                s.decode_tps = None;
                s.reject = Some(TpsRejection::RelativeHeldBurst);
            }
        }
    }
}

/// Mergeable 2% log-binned histogram for O(1)-memory median TPS across sessions.
#[derive(Debug, Clone, Default)]
pub struct LogHistogram {
    bins: BTreeMap<i64, u64>,
    total: u64,
}

impl LogHistogram {
    pub fn record(&mut self, rate: f64) {
        if !rate.is_finite() || rate <= 0.0 {
            return;
        }
        let ln_base = LOG_BASE.ln();
        let bin = ((rate.ln() / ln_base).floor() as i64 + BIN_OFFSET).max(0);
        *self.bins.entry(bin).or_insert(0) += 1;
        self.total += 1;
    }

    pub fn merge(&mut self, other: &Self) {
        for (&bin, &cnt) in &other.bins {
            *self.bins.entry(bin).or_insert(0) += cnt;
            self.total += cnt;
        }
    }

    pub fn median(&self) -> Option<f64> {
        if self.total == 0 {
            return None;
        }
        let target = self.total / 2;
        let mut seen = 0u64;
        let ln_base = LOG_BASE.ln();
        for (&bin, &cnt) in &self.bins {
            seen += cnt;
            if seen > target {
                return Some(
                    ((bin - BIN_OFFSET) as f64 + 0.5)
                        .mul_add(ln_base, 0.0)
                        .exp(),
                );
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magpie_rejects_outliers_and_bursts() {
        assert_eq!(
            compute_pure_decode_tps(100, 1_000_000_000, None),
            Err(TpsRejection::MissingTtft)
        );
        assert_eq!(
            compute_pure_decode_tps(100, 1_000_000_000, Some(1_100_000_000)),
            Err(TpsRejection::InconsistentTiming)
        );
        assert_eq!(
            compute_pure_decode_tps(50, 500_000_000, Some(450_000_000)),
            Err(TpsRejection::ShortDecode)
        );
        assert_eq!(
            compute_pure_decode_tps(50, 5_000_000_000, Some(4_500_000_000)),
            Err(TpsRejection::HeldBurst)
        );
        assert_eq!(
            compute_pure_decode_tps(20_000, 1_500_000_000, Some(500_000_000)),
            Err(TpsRejection::SpeedOutlier)
        );
        let ok = compute_pure_decode_tps(100, 2_500_000_000, Some(500_000_000)).unwrap();
        assert!((ok - 50.0).abs() < 1e-6);
    }

    #[test]
    fn pass2_relative_held_burst_and_log_histogram_median() {
        let mut samples = vec![
            TpsSample {
                model_key: "m".into(),
                output_tokens: 100,
                total_ns: 2_500_000_000,
                ttft_ns: Some(500_000_000),
                decode_tps: Some(50.0),
                reject: None,
            },
            TpsSample {
                model_key: "m".into(),
                output_tokens: 110,
                total_ns: 2_500_000_000,
                ttft_ns: Some(500_000_000),
                decode_tps: Some(55.0),
                reject: None,
            },
            TpsSample {
                model_key: "m".into(),
                output_tokens: 120,
                total_ns: 2_500_000_000,
                ttft_ns: Some(500_000_000),
                decode_tps: Some(60.0),
                reject: None,
            },
            // 4x baseline with ttft > 4*decode -> rejected!
            TpsSample {
                model_key: "m".into(),
                output_tokens: 440,
                total_ns: 12_000_000_000,
                ttft_ns: Some(10_000_000_000),
                decode_tps: Some(220.0),
                reject: None,
            },
        ];
        filter_relative_held_bursts(&mut samples);
        assert_eq!(samples[3].decode_tps, None);
        assert_eq!(samples[3].reject, Some(TpsRejection::RelativeHeldBurst));

        let mut h1 = LogHistogram::default();
        let mut h2 = LogHistogram::default();
        for r in [40.0, 50.0, 60.0] {
            h1.record(r);
        }
        for r in [100.0, 120.0] {
            h2.record(r);
        }
        h1.merge(&h2);
        let med = h1.median().unwrap();
        assert!((med - 60.0).abs() / 60.0 < 0.02, "median was {med}");
    }
}
