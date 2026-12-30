use std::collections::BTreeMap;

use agy_core::QuotaSnapshotRecord;
use serde::{Deserialize, Serialize};

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
const RESET_JITTER_TOLERANCE_MS: i64 = 60_000;
const MIN_FORECAST_SPAN_MS: i64 = 15 * 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForecastStatus {
    Disabled,
    Collecting,
    WillRunOut,
    Tight,
    OnTrack,
}

impl ForecastStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "DISABLED",
            Self::Collecting => "COLLECTING",
            Self::WillRunOut => "WILL_RUN_OUT",
            Self::Tight => "TIGHT",
            Self::OnTrack => "ON_TRACK",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BucketForecast {
    pub group_name: String,
    pub bucket_id: String,
    pub window_label: String,
    pub display_label: String,
    pub remaining_fraction: Option<f64>,
    pub reset_time_ms: Option<i64>,
    pub disabled: bool,
    pub status: ForecastStatus,
    pub rate_per_hour: Option<f64>,
    pub hours_left: Option<f64>,
    pub budget_now: Option<f64>,
    pub safe_rate_per_hour: Option<f64>,
    pub at_reset_fraction: Option<f64>,
    pub empty_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CyclePoint {
    pub elapsed_hours: f64,
    pub used_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CycleCurve {
    pub reset_time_ms: i64,
    pub points: Vec<CyclePoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EarlyResetEvent {
    pub group_name: String,
    pub bucket_id: String,
    pub detected_at_ms: i64,
    pub prev_remaining: f64,
    pub curr_remaining: f64,
    pub prev_reset_ms: i64,
    pub curr_reset_ms: Option<i64>,
}

/// Parses window durations dynamically: `"weekly"` -> 7d, `"daily"` -> 24h,
/// or `<n>h | <n>d | <n>w` (rejects `0`, leading zeros, signs, caps at `<= 7d`).
pub fn window_length_ms(window: &str) -> Option<i64> {
    let w = window.trim().to_ascii_lowercase();
    let ms = match w.as_str() {
        "weekly" => 7 * DAY_MS,
        "daily" => DAY_MS,
        _ => {
            let (num_s, unit) = w.split_at_checked(w.len().checked_sub(1)?)?;
            if num_s.is_empty()
                || num_s.starts_with('0')
                || !num_s.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let n = num_s.parse::<i64>().ok()?;
            if n <= 0 {
                return None;
            }
            match unit {
                "h" => n.checked_mul(HOUR_MS)?,
                "d" => n.checked_mul(DAY_MS)?,
                "w" => n.checked_mul(7 * DAY_MS)?,
                _ => return None,
            }
        }
    };
    (ms <= 7 * DAY_MS).then_some(ms)
}

/// Dynamic lookback: `(window_len / 5).clamp(15m, 24h)`.
pub fn lookback_ms(window: &str) -> i64 {
    let raw = window_length_ms(window)
        .map(|len| len / 5)
        .unwrap_or(HOUR_MS);
    raw.clamp(15 * 60_000, DAY_MS)
}

/// Extracts the quota family prefix by trimming `-<window>` or `_<window>` from the right.
pub fn bucket_family(bucket_id: &str, window: &str) -> Option<String> {
    let id_l = bucket_id.to_ascii_lowercase();
    let w_l = window.to_ascii_lowercase();
    if w_l.is_empty() {
        return None;
    }
    for (idx, _) in id_l.rmatch_indices(&w_l) {
        if idx + w_l.len() == id_l.len() && idx > 0 {
            let sep = id_l.as_bytes()[idx - 1];
            if sep == b'-' || sep == b'_' {
                return Some(bucket_id[..idx - 1].to_string());
            }
        }
    }
    None
}

/// Formats `"{group} · {window}"`, appending `" ({bucket_id})"` ONLY on `(group, window)` collision.
pub fn format_bucket_label(
    group: &str,
    window: &str,
    bucket_id: &str,
    has_collision: bool,
) -> String {
    if has_collision {
        format!("{group} · {window} ({bucket_id})")
    } else {
        format!("{group} · {window}")
    }
}

/// Detects window boundaries / reset rollovers with `<= 60s` server jitter tolerance.
pub fn detect_window_boundaries(samples: &[QuotaSnapshotRecord]) -> Vec<usize> {
    let mut boundaries = Vec::new();
    for i in 1..samples.len() {
        let prev = &samples[i - 1];
        let curr = &samples[i];
        let (Some(pr), Some(cr)) = (prev.remaining_fraction, curr.remaining_fraction) else {
            continue;
        };
        let quota_increased = cr > pr + 0.005;
        let large_quota_jump = cr > pr + 0.10;
        let reset_moved = match (prev.reset_time_ms, curr.reset_time_ms) {
            (Some(p), Some(c)) => c > p + RESET_JITTER_TOLERANCE_MS,
            _ => false,
        };
        let reset_cleared = prev.reset_time_ms.is_some() && curr.reset_time_ms.is_none();
        let reset_expired = prev.reset_time_ms.is_some_and(|p| p <= curr.timestamp_ms);
        let disabled_changed = prev.disabled != curr.disabled;
        let both_full = pr >= 0.995 && cr >= 0.995 && !prev.disabled && !curr.disabled;

        if disabled_changed
            || (!both_full
                && (((reset_moved || reset_cleared) && (reset_expired || quota_increased))
                    || large_quota_jump))
        {
            boundaries.push(i);
        }
    }
    boundaries
}

/// Reverse-pass non-increasing upper envelope smoothing transient in-flight reservation dips.
pub fn smooth_window_holds(samples: &mut [QuotaSnapshotRecord]) {
    if samples.len() < 2 {
        return;
    }
    for i in (0..samples.len() - 1).rev() {
        if !samples[i].disabled
            && !samples[i + 1].disabled
            && let (Some(curr), Some(next)) = (
                samples[i].remaining_fraction,
                samples[i + 1].remaining_fraction,
            )
            && curr < next
        {
            samples[i].remaining_fraction = Some(next);
        }
    }
}

/// Computes an exponentially weighted least squares (WLS) burn-rate forecast for one bucket.
pub fn compute_bucket_forecast(
    raw_samples: &[QuotaSnapshotRecord],
    now_ms: i64,
    tight_threshold: f64,
    has_collision: bool,
) -> Option<BucketForecast> {
    let last = raw_samples.last()?;
    let display_label = format_bucket_label(
        &last.group_name,
        &last.window_label,
        &last.bucket_id,
        has_collision,
    );

    if last.disabled {
        return Some(BucketForecast {
            group_name: last.group_name.clone(),
            bucket_id: last.bucket_id.clone(),
            window_label: last.window_label.clone(),
            display_label,
            remaining_fraction: last.remaining_fraction,
            reset_time_ms: last.reset_time_ms,
            disabled: true,
            status: ForecastStatus::Disabled,
            rate_per_hour: None,
            hours_left: None,
            budget_now: None,
            safe_rate_per_hour: None,
            at_reset_fraction: None,
            empty_at_ms: None,
        });
    }

    let Some(r0) = last.remaining_fraction else {
        return Some(BucketForecast {
            group_name: last.group_name.clone(),
            bucket_id: last.bucket_id.clone(),
            window_label: last.window_label.clone(),
            display_label,
            remaining_fraction: None,
            reset_time_ms: last.reset_time_ms,
            disabled: false,
            status: ForecastStatus::Collecting,
            rate_per_hour: None,
            hours_left: None,
            budget_now: None,
            safe_rate_per_hour: None,
            at_reset_fraction: None,
            empty_at_ms: None,
        });
    };

    let boundaries = detect_window_boundaries(raw_samples);
    let win_start_idx = boundaries.last().copied().unwrap_or(0);
    let window_slice = &raw_samples[win_start_idx..];

    let win_len_ms = window_length_ms(&last.window_label);
    let lb_ms = lookback_ms(&last.window_label);
    let t0 = last.timestamp_ms;
    let hours_left = last
        .reset_time_ms
        .map(|rt| ((rt - t0).max(0) as f64) / HOUR_MS as f64);
    let budget_now = match (hours_left, win_len_ms) {
        (Some(hl), Some(wl)) if wl > 0 => Some((hl / (wl as f64 / HOUR_MS as f64)).clamp(0.0, 1.0)),
        _ => None,
    };
    let safe_rate_per_hour = hours_left.filter(|&hl| hl > 0.0).map(|hl| r0.max(0.0) / hl);

    // Exhausted right now.
    if r0 <= 0.0 {
        return Some(BucketForecast {
            group_name: last.group_name.clone(),
            bucket_id: last.bucket_id.clone(),
            window_label: last.window_label.clone(),
            display_label,
            remaining_fraction: Some(0.0),
            reset_time_ms: last.reset_time_ms,
            disabled: false,
            status: ForecastStatus::WillRunOut,
            rate_per_hour: None,
            hours_left,
            budget_now,
            safe_rate_per_hour,
            at_reset_fraction: Some(0.0),
            empty_at_ms: Some(now_ms.max(t0)),
        });
    }

    // Untouched 100% plateau -> OnTrack (rate = 0.0) rather than stuck Collecting.
    let all_full = window_slice
        .iter()
        .all(|s| s.remaining_fraction.is_some_and(|r| r >= 0.995));
    if all_full && r0 >= 0.995 {
        return Some(BucketForecast {
            group_name: last.group_name.clone(),
            bucket_id: last.bucket_id.clone(),
            window_label: last.window_label.clone(),
            display_label,
            remaining_fraction: Some(r0),
            reset_time_ms: last.reset_time_ms,
            disabled: false,
            status: ForecastStatus::OnTrack,
            rate_per_hour: Some(0.0),
            hours_left,
            budget_now,
            safe_rate_per_hour,
            at_reset_fraction: Some(r0),
            empty_at_ms: None,
        });
    }

    let rate_samples: Vec<(i64, f64)> = window_slice
        .iter()
        .filter(|s| s.timestamp_ms >= t0 - lb_ms)
        .filter_map(|s| s.remaining_fraction.map(|r| (s.timestamp_ms, r)))
        .collect();

    if rate_samples.len() < 2
        || rate_samples.last().unwrap().0 - rate_samples[0].0 < MIN_FORECAST_SPAN_MS
    {
        return Some(BucketForecast {
            group_name: last.group_name.clone(),
            bucket_id: last.bucket_id.clone(),
            window_label: last.window_label.clone(),
            display_label,
            remaining_fraction: Some(r0),
            reset_time_ms: last.reset_time_ms,
            disabled: false,
            status: ForecastStatus::Collecting,
            rate_per_hour: None,
            hours_left,
            budget_now,
            safe_rate_per_hour,
            at_reset_fraction: None,
            empty_at_ms: None,
        });
    }

    // Exponential WLS when lookback >= 6h, unweighted OLS otherwise.
    let use_decay = lb_ms >= 6 * HOUR_MS;
    let tau = (lb_ms as f64) / 4.0;
    let t_end = rate_samples.last().unwrap().0;

    let mut sw = 0.0f64;
    let mut sx = 0.0f64;
    let mut sy = 0.0f64;
    for &(ts, rem) in &rate_samples {
        let w = if use_decay {
            (-((t_end - ts).max(0) as f64) / tau).exp()
        } else {
            1.0
        };
        let x = (ts - t0) as f64 / HOUR_MS as f64;
        sw += w;
        sx += w * x;
        sy += w * rem;
    }
    let mx = sx / sw;
    let my = sy / sw;
    let mut num = 0.0f64;
    let mut den = 0.0f64;
    for &(ts, rem) in &rate_samples {
        let w = if use_decay {
            (-((t_end - ts).max(0) as f64) / tau).exp()
        } else {
            1.0
        };
        let dx = (ts - t0) as f64 / HOUR_MS as f64 - mx;
        num += w * dx * (rem - my);
        den += w * dx * dx;
    }

    let slope = if den > 0.0 { num / den } else { 0.0 };
    let rate = if !slope.is_finite() || slope.abs() < 1e-6 {
        0.0
    } else {
        (-slope).max(0.0)
    };

    let at_reset = hours_left.map(|hl| (r0 - rate * hl).max(0.0));
    let empty_at_ms = match (rate > 0.0, hours_left, last.reset_time_ms) {
        (true, Some(hl), Some(rt)) if r0 / rate < hl => {
            let eta = t0 + ((r0 / rate) * HOUR_MS as f64).round() as i64;
            (eta < rt).then_some(eta)
        }
        _ => None,
    };

    let status = if empty_at_ms.is_some() {
        ForecastStatus::WillRunOut
    } else if at_reset.is_some_and(|ar| ar < tight_threshold) {
        ForecastStatus::Tight
    } else {
        ForecastStatus::OnTrack
    };

    Some(BucketForecast {
        group_name: last.group_name.clone(),
        bucket_id: last.bucket_id.clone(),
        window_label: last.window_label.clone(),
        display_label,
        remaining_fraction: Some(r0),
        reset_time_ms: last.reset_time_ms,
        disabled: false,
        status,
        rate_per_hour: Some(rate),
        hours_left,
        budget_now,
        safe_rate_per_hour,
        at_reset_fraction: at_reset,
        empty_at_ms,
    })
}

/// Groups snapshots into normalized cycles tolerating `<= 60s` server `reset_time` jitter.
pub fn compute_cycle_overlay(
    samples: &[QuotaSnapshotRecord],
    max_cycles: usize,
) -> Vec<CycleCurve> {
    let mut cycles: Vec<(i64, Vec<&QuotaSnapshotRecord>)> = Vec::new();
    for s in samples {
        let Some(rt) = s.reset_time_ms else {
            continue;
        };
        if let Some((cur_rt, list)) = cycles.last_mut()
            && (rt - *cur_rt).abs() <= RESET_JITTER_TOLERANCE_MS
        {
            list.push(s);
            continue;
        }
        cycles.push((rt, vec![s]));
    }

    let start = cycles.len().saturating_sub(max_cycles);
    let mut out = Vec::new();
    for (rt, list) in cycles.into_iter().skip(start) {
        if list.is_empty() {
            continue;
        }
        let win_ms = window_length_ms(&list[0].window_label).unwrap_or(5 * DAY_MS);
        let first_ts = list[0].timestamp_ms;
        let cycle_start = first_ts.min(rt - win_ms);
        let points = list
            .into_iter()
            .filter_map(|s| {
                s.remaining_fraction.map(|rem| CyclePoint {
                    elapsed_hours: ((s.timestamp_ms - cycle_start).max(0) as f64) / HOUR_MS as f64,
                    used_pct: ((1.0 - rem) * 100.0).clamp(0.0, 100.0),
                })
            })
            .collect();
        out.push(CycleCurve {
            reset_time_ms: rt,
            points,
        });
    }
    out
}

/// Detects unexpected mid-week bonus refills on weekly buckets (`bush-le` rules).
pub fn detect_early_reset_waves(samples: &[QuotaSnapshotRecord]) -> Vec<EarlyResetEvent> {
    let mut events = Vec::new();
    for i in 1..samples.len() {
        let prev = &samples[i - 1];
        let curr = &samples[i];
        if !prev.window_label.eq_ignore_ascii_case("weekly") {
            continue;
        }
        let (Some(pr), Some(cr), Some(prt)) = (
            prev.remaining_fraction,
            curr.remaining_fraction,
            prev.reset_time_ms,
        ) else {
            continue;
        };
        if pr >= 0.999 || curr.timestamp_ms >= prt - 300_000 {
            continue;
        }
        let is_full_refill = pr < 0.90 && cr >= 0.95;
        let is_huge_jump = cr - pr >= 0.25;
        let is_cycle_shift = curr
            .reset_time_ms
            .is_some_and(|crt| crt - prt >= DAY_MS && (cr >= 0.95 || cr > pr));

        if is_full_refill || is_huge_jump || is_cycle_shift {
            events.push(EarlyResetEvent {
                group_name: curr.group_name.clone(),
                bucket_id: curr.bucket_id.clone(),
                detected_at_ms: curr.timestamp_ms,
                prev_remaining: pr,
                curr_remaining: cr,
                prev_reset_ms: prt,
                curr_reset_ms: curr.reset_time_ms,
            });
        }
    }
    events
}

/// Computes forecasts for every distinct `(group_name, bucket_id)` preserving first-seen order.
pub fn compute_all_forecasts(
    samples: &[QuotaSnapshotRecord],
    now_ms: i64,
    tight_threshold: f64,
) -> Vec<BucketForecast> {
    let mut by_key: BTreeMap<(String, String), Vec<QuotaSnapshotRecord>> = BTreeMap::new();
    for s in samples {
        by_key
            .entry((s.group_name.clone(), s.bucket_id.clone()))
            .or_default()
            .push(s.clone());
    }

    // Count collisions per `(group_name, window_label)`.
    let mut gw_counts: BTreeMap<(String, String), usize> = BTreeMap::new();
    for list in by_key.values() {
        if let Some(last) = list.last() {
            *gw_counts
                .entry((last.group_name.clone(), last.window_label.clone()))
                .or_insert(0) += 1;
        }
    }

    let mut out = Vec::new();
    for mut list in by_key.into_values() {
        list.sort_by_key(|s| s.timestamp_ms);
        let has_collision = list
            .last()
            .and_then(|l| gw_counts.get(&(l.group_name.clone(), l.window_label.clone())))
            .is_some_and(|&c| c > 1);
        if let Some(f) = compute_bucket_forecast(&list, now_ms, tight_threshold, has_collision) {
            out.push(f);
        }
    }
    out.sort_by(|a, b| {
        let al = window_length_ms(&a.window_label).unwrap_or(0);
        let bl = window_length_ms(&b.window_label).unwrap_or(0);
        a.group_name
            .cmp(&b.group_name)
            .then_with(|| bl.cmp(&al))
            .then_with(|| a.bucket_id.cmp(&b.bucket_id))
    });
    out
}

/// Renders an 8-step Unicode fractional block progress bar (`▏▎▍▌▋▊▉█░`).
pub fn render_quota_bar(fraction: f64, width: usize) -> String {
    const PARTIALS: [&str; 8] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];
    let clamped = fraction.clamp(0.0, 1.0);
    let eighths = (clamped * (width * 8) as f64).round() as usize;
    let full = eighths / 8;
    let rem = eighths % 8;

    let mut s = String::new();
    for _ in 0..full.min(width) {
        s.push('█');
    }
    let mut used = full.min(width);
    if used < width && rem > 0 {
        s.push_str(PARTIALS[rem]);
        used += 1;
    }
    for _ in used..width {
        s.push('░');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_core::SourceKind;

    fn snap(ts_ms: i64, rem: f64, reset_ms: Option<i64>, window: &str) -> QuotaSnapshotRecord {
        QuotaSnapshotRecord {
            account_label: "host".into(),
            timestamp_ms: ts_ms,
            group_name: "Gemini Models".into(),
            bucket_id: format!("gemini-{window}"),
            window_label: window.into(),
            remaining_fraction: Some(rem),
            reset_time_ms: reset_ms,
            disabled: false,
            tier_name: None,
            tier_multiplier: None,
            source_kind: SourceKind::Rpc,
        }
    }

    #[test]
    fn dynamic_window_lengths_and_lookbacks() {
        assert_eq!(window_length_ms("weekly"), Some(7 * DAY_MS));
        assert_eq!(window_length_ms("daily"), Some(DAY_MS));
        assert_eq!(window_length_ms("5h"), Some(5 * HOUR_MS));
        assert_eq!(window_length_ms("3d"), Some(3 * DAY_MS));
        assert_eq!(window_length_ms("0h"), None);
        assert_eq!(window_length_ms("05h"), None);
        assert_eq!(window_length_ms("2w"), None); // > 7d cap
        assert_eq!(lookback_ms("weekly"), DAY_MS);
        assert_eq!(lookback_ms("5h"), HOUR_MS);
        assert_eq!(lookback_ms("1h"), 15 * 60_000);
        assert_eq!(
            bucket_family("gemini-argon-weekly", "weekly").as_deref(),
            Some("gemini-argon")
        );
    }

    #[test]
    fn smooth_holds_and_wls_forecast_states() {
        let base = 1_767_225_600_000i64;
        let reset = base + 5 * HOUR_MS;

        // Transient reservation dip gets smoothed up without touching final sample.
        let mut dipped = vec![
            snap(base, 0.90, Some(reset), "5h"),
            snap(base + 600_000, 0.70, Some(reset), "5h"), // temp hold dip
            snap(base + 1_200_000, 0.85, Some(reset), "5h"),
        ];
        smooth_window_holds(&mut dipped);
        assert_eq!(dipped[1].remaining_fraction, Some(0.85));
        assert_eq!(dipped[2].remaining_fraction, Some(0.85));

        // 1 sample -> Collecting
        let f_col =
            compute_bucket_forecast(&[snap(base, 0.80, Some(reset), "5h")], base, 0.10, false)
                .unwrap();
        assert_eq!(f_col.status, ForecastStatus::Collecting);

        // Untouched 100% plateau -> OnTrack (rate = 0)
        let f_full = compute_bucket_forecast(
            &[
                snap(base, 1.0, Some(reset), "5h"),
                snap(base + HOUR_MS, 1.0, Some(reset + HOUR_MS), "5h"),
            ],
            base + HOUR_MS,
            0.10,
            false,
        )
        .unwrap();
        assert_eq!(f_full.status, ForecastStatus::OnTrack);
        assert_eq!(f_full.rate_per_hour, Some(0.0));

        // Steady fast burn (0.20/h with 0.40 left & 4h to reset) -> WillRunOut in ~2h!
        let burn = vec![
            snap(base, 0.60, Some(reset), "5h"),
            snap(base + HOUR_MS / 2, 0.50, Some(reset), "5h"),
            snap(base + HOUR_MS, 0.40, Some(reset), "5h"),
        ];
        let f_burn = compute_bucket_forecast(&burn, base + HOUR_MS, 0.10, false).unwrap();
        assert_eq!(f_burn.status, ForecastStatus::WillRunOut);
        assert!((f_burn.rate_per_hour.unwrap() - 0.20).abs() < 1e-4);
        assert!(f_burn.empty_at_ms.is_some());
    }

    #[test]
    fn cycle_overlay_tolerates_reset_jitter_and_detects_early_reset() {
        let base = 1_767_225_600_000i64;
        let rt1 = base + 7 * DAY_MS;
        let samples = vec![
            snap(base, 0.60, Some(rt1), "weekly"),
            snap(base + 30_000, 0.55, Some(rt1 + 25_000), "weekly"), // 25s jitter -> SAME cycle!
            snap(base + 60_000, 0.99, Some(rt1 + 2 * DAY_MS), "weekly"), // bonus refill!
        ];
        let cycles = compute_cycle_overlay(&samples, 4);
        assert_eq!(cycles.len(), 2);
        assert_eq!(cycles[0].points.len(), 2);

        let waves = detect_early_reset_waves(&samples);
        assert_eq!(waves.len(), 1);
    }

    #[test]
    fn fractional_quota_bar_length() {
        let b = render_quota_bar(0.5, 10);
        assert_eq!(b.chars().count(), 10);
        assert_eq!(b, "█████░░░░░");
    }
}
