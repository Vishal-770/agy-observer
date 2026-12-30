use std::collections::{BTreeSet, HashMap};

use agy_core::{PricingCatalog, UsageTotals};
use agy_store::ObserverStore;
use anyhow::Result;
use chrono::{DateTime, Duration, Local, NaiveDate, Timelike, Utc};
use rusqlite::params_from_iter;
use serde::{Deserialize, Serialize};

use crate::filter::QueryFilter;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KpiSummary {
    pub sessions: u64,
    pub turns: u64,
    pub totals: UsageTotals,
    pub cache_hit_pct: Option<f64>,
    pub active_days: u64,
    pub current_streak_days: u64,
    pub longest_streak_days: u64,
    pub peak_hour: Option<u32>,
    pub favorite_model: Option<String>,
    pub estimated_cost_usd: Option<f64>,
    pub estimated_cache_savings_usd: Option<f64>,
    pub unpriced_models: Vec<String>,
}

pub fn compute_kpi_summary(
    store: &ObserverStore,
    filter: &QueryFilter,
    pricing: Option<&PricingCatalog>,
) -> Result<KpiSummary> {
    let conn = store.connection();
    let (where_sql, params) = filter.build_turns_where("t", "s");

    let sql = format!(
        "SELECT COUNT(DISTINCT t.conversation_id),
                COUNT(*),
                COALESCE(SUM(t.new_input_tokens), 0),
                COALESCE(SUM(t.cache_read_tokens), 0),
                COALESCE(SUM(t.cache_creation_tokens), 0),
                COALESCE(SUM(t.thinking_tokens), 0),
                COALESCE(SUM(t.candidate_tokens), 0),
                COALESCE(SUM(t.total_output_tokens), 0)
         FROM turns t
         LEFT JOIN sessions s ON s.conversation_id = t.conversation_id
         WHERE {where_sql}"
    );

    let (sessions, turns, totals) = conn.query_row(&sql, params_from_iter(params.iter()), |r| {
        Ok((
            r.get::<_, i64>(0)? as u64,
            r.get::<_, i64>(1)? as u64,
            UsageTotals {
                new_input_tokens: r.get::<_, i64>(2)? as u64,
                cache_read_tokens: r.get::<_, i64>(3)? as u64,
                cache_creation_tokens: r.get::<_, i64>(4)? as u64,
                thinking_tokens: r.get::<_, i64>(5)? as u64,
                candidate_tokens: r.get::<_, i64>(6)? as u64,
                total_output_tokens: r.get::<_, i64>(7)? as u64,
            },
        ))
    })?;

    let cache_hit_pct = totals.cache_hit_ratio().map(|r| r * 100.0);

    // Active days, streaks, and peak local hour.
    let mut active_dates: BTreeSet<NaiveDate> = BTreeSet::new();
    let mut hour_counts: [u64; 24] = [0; 24];
    {
        let sql_ts = format!(
            "SELECT t.timestamp_ms
             FROM turns t
             LEFT JOIN sessions s ON s.conversation_id = t.conversation_id
             WHERE {where_sql} AND t.timestamp_ms IS NOT NULL"
        );
        let mut stmt = conn.prepare(&sql_ts)?;
        let rows = stmt.query_map(params_from_iter(params.iter()), |r| r.get::<_, i64>(0))?;
        for row in rows {
            let ms = row?;
            if let Some(dt) = DateTime::<Utc>::from_timestamp_millis(ms) {
                let local = dt.with_timezone(&Local);
                active_dates.insert(local.date_naive());
                hour_counts[local.hour() as usize] += 1;
            }
        }
    }

    let (current_streak_days, longest_streak_days) =
        compute_streaks(&active_dates, Local::now().date_naive());
    let peak_hour = hour_counts
        .iter()
        .enumerate()
        .filter(|(_, c)| **c > 0)
        .max_by_key(|(_, c)| **c)
        .map(|(h, _)| h as u32);

    // Favorite model (by total tokens).
    let fav_sql = format!(
        "SELECT COALESCE(t.model_canonical, 'unknown'),
                SUM(COALESCE(t.new_input_tokens,0) + COALESCE(t.cache_read_tokens,0) + COALESCE(t.total_output_tokens,0)) AS tok
         FROM turns t
         LEFT JOIN sessions s ON s.conversation_id = t.conversation_id
         WHERE {where_sql}
         GROUP BY COALESCE(t.model_canonical, 'unknown')
         ORDER BY tok DESC LIMIT 1"
    );
    let favorite_model: Option<String> = conn
        .query_row(&fav_sql, params_from_iter(params.iter()), |r| r.get(0))
        .ok();

    // Optional strict-null cost & cache savings calculation.
    let (estimated_cost_usd, estimated_cache_savings_usd, unpriced_models) =
        if let Some(cat) = pricing {
            let mut cost_sum = 0.0f64;
            let mut any_priced = false;
            let mut savings_sum = 0.0f64;
            let mut any_savings = false;
            let mut unpriced: BTreeSet<String> = BTreeSet::new();

            let cost_sql = format!(
                "SELECT COALESCE(t.model_raw, t.model_canonical, 'unknown'),
                        COALESCE(t.model_canonical, 'unknown'),
                        t.timestamp_ms,
                        COALESCE(t.new_input_tokens, 0),
                        COALESCE(t.cache_read_tokens, 0),
                        COALESCE(t.cache_creation_tokens, 0),
                        t.candidate_tokens,
                        t.thinking_tokens,
                        COALESCE(t.total_output_tokens, 0),
                        t.is_image_gen
                 FROM turns t
                 LEFT JOIN sessions s ON s.conversation_id = t.conversation_id
                 WHERE {where_sql}"
            );
            let mut stmt = conn.prepare(&cost_sql)?;
            let mut seen_unpriced: HashMap<String, bool> = HashMap::new();
            let rows = stmt.query_map(params_from_iter(params.iter()), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, i64>(3)? as u64,
                    r.get::<_, i64>(4)? as u64,
                    r.get::<_, i64>(5)? as u64,
                    r.get::<_, Option<i64>>(6)?.map(|v| v as u64),
                    r.get::<_, Option<i64>>(7)?.map(|v| v as u64),
                    r.get::<_, i64>(8)? as u64,
                    r.get::<_, i64>(9)? != 0,
                ))
            })?;
            for row in rows {
                let (raw_m, can_m, ts, new_in, cache_r, cache_w, cand, think, out, is_img) = row?;
                if let Some(p) = cat.resolve_pricing(&raw_m, &can_m, ts) {
                    if let Some(c) = cat.estimate_cost_usd(
                        &raw_m, &can_m, ts, new_in, cache_r, cache_w, cand, think, out, is_img,
                    ) {
                        cost_sum += c;
                        any_priced = true;
                    }
                    if cache_r > 0
                        && let Some(cr_rate) = p.cache_read
                        && p.input > cr_rate
                    {
                        savings_sum += (cache_r as f64 * (p.input - cr_rate)) / 1_000_000.0;
                        any_savings = true;
                    }
                } else if seen_unpriced.insert(can_m.clone(), true).is_none() {
                    unpriced.insert(can_m);
                }
            }
            (
                any_priced.then_some(cost_sum),
                any_savings.then_some(savings_sum),
                unpriced.into_iter().collect(),
            )
        } else {
            (None, None, Vec::new())
        };

    Ok(KpiSummary {
        sessions,
        turns,
        totals,
        cache_hit_pct,
        active_days: active_dates.len() as u64,
        current_streak_days,
        longest_streak_days,
        peak_hour,
        favorite_model,
        estimated_cost_usd,
        estimated_cache_savings_usd,
        unpriced_models,
    })
}

pub fn compute_streaks(dates: &BTreeSet<NaiveDate>, today: NaiveDate) -> (u64, u64) {
    if dates.is_empty() {
        return (0, 0);
    }
    let mut longest = 0u64;
    let mut run = 0u64;
    let mut prev: Option<NaiveDate> = None;
    for &d in dates {
        if prev.is_some_and(|p| p + Duration::days(1) == d) {
            run += 1;
        } else {
            run = 1;
        }
        longest = longest.max(run);
        prev = Some(d);
    }

    // Current streak counts backwards from today or yesterday (if user hasn't coded yet today).
    let mut anchor = if dates.contains(&today) {
        Some(today)
    } else if dates.contains(&(today - Duration::days(1))) {
        Some(today - Duration::days(1))
    } else {
        None
    };

    let mut current = 0u64;
    while let Some(d) = anchor {
        if dates.contains(&d) {
            current += 1;
            anchor = Some(d - Duration::days(1));
        } else {
            break;
        }
    }
    (current, longest)
}
