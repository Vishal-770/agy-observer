use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use agy_store::ObserverStore;
use anyhow::Result;
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Timelike, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HeatmapMetric {
    Total,
    NewInput,
    CacheRead,
    Output,
    Thinking,
    CacheEfficiency,
    Sessions,
}

impl HeatmapMetric {
    pub fn label(self) -> &'static str {
        match self {
            Self::Total => "Total Tokens",
            Self::NewInput => "New Input Tokens",
            Self::CacheRead => "Cache Read Tokens",
            Self::Output => "Output Tokens",
            Self::Thinking => "Thinking Tokens",
            Self::CacheEfficiency => "Cache Hit %",
            Self::Sessions => "Sessions",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuantizeMode {
    Quartiles,
    MaxRelative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    TrueColor,
    Ansi256,
    Ascii,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarCell {
    pub date: String,
    pub value: u64,
    /// Quantized level `0..=4`. `None` for future cells in the final partial week.
    pub level: Option<u8>,
    pub total_tokens: u64,
    pub new_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
    pub sessions: u64,
    pub cache_hit_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarHeatmap {
    pub metric: HeatmapMetric,
    pub weeks: usize,
    /// `7` rows (Mon=0 .. Sun=6) × `weeks` columns.
    pub grid: Vec<Vec<CalendarCell>>,
    pub active_days: u64,
    pub total_value: u64,
    /// Weighted cache hit % across the full window (NOT sum of daily %).
    pub window_cache_hit_pct: Option<f64>,
    pub max_value: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HourOfDayHeatmap {
    /// `7` rows (Mon=0 .. Sun=6) × `24` local hours (0..23).
    pub grid: Vec<Vec<u64>>,
    pub levels: Vec<Vec<u8>>,
    pub max_value: u64,
}

#[derive(Default)]
struct DayAccum {
    new_in: u64,
    cache_read: u64,
    output: u64,
    thinking: u64,
    convs: HashSet<String>,
}

pub fn compute_calendar_heatmap(
    store: &ObserverStore,
    weeks: usize,
    metric: HeatmapMetric,
    quantize: QuantizeMode,
    end_date: NaiveDate,
) -> Result<CalendarHeatmap> {
    let clamped_weeks = weeks.clamp(4, 52);
    // Align end to Sunday of end_date's week (Mon=0 .. Sun=6).
    let end_wd = end_date.weekday().num_days_from_monday() as i64;
    let end_sunday = end_date + Duration::days(6 - end_wd);
    let start_monday = end_sunday - Duration::days((clamped_weeks * 7 - 1) as i64);

    let start_str = start_monday.format("%Y-%m-%d").to_string();
    let end_str = end_date.format("%Y-%m-%d").to_string();

    let mut by_day: HashMap<NaiveDate, DayAccum> = HashMap::new();
    let mut win_new_in = 0u64;
    let mut win_cache_read = 0u64;

    {
        let mut stmt = store.connection().prepare(
            "SELECT substr(hour_bucket, 1, 10) AS day,
                    conversation_id,
                    new_input_sum,
                    cache_read_sum,
                    output_sum,
                    thinking_sum
             FROM usage_hourly
             WHERE hour_bucket != 'unknown'
               AND substr(hour_bucket, 1, 10) >= ?1
               AND substr(hour_bucket, 1, 10) <= ?2",
        )?;
        let rows = stmt.query_map([start_str, end_str], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? as u64,
                r.get::<_, i64>(3)? as u64,
                r.get::<_, i64>(4)? as u64,
                r.get::<_, i64>(5)? as u64,
            ))
        })?;
        for row in rows {
            let (day_s, cid, ni, cr, out, th) = row?;
            let Ok(d) = NaiveDate::parse_from_str(&day_s, "%Y-%m-%d") else {
                continue;
            };
            let acc = by_day.entry(d).or_default();
            acc.new_in += ni;
            acc.cache_read += cr;
            acc.output += out;
            acc.thinking += th;
            acc.convs.insert(cid);
            win_new_in += ni;
            win_cache_read += cr;
        }
    }

    // Collect nonzero day values for quantization.
    let mut nonzero: Vec<u64> = Vec::new();
    let mut active_days = 0u64;
    let mut total_value = 0u64;
    let mut max_value = 0u64;

    for col in 0..clamped_weeks {
        for row in 0..7 {
            let d = start_monday + Duration::days((col * 7 + row) as i64);
            if d > end_date {
                continue;
            }
            let Some(acc) = by_day.get(&d) else {
                continue;
            };
            let val = metric_value(metric, acc);
            let is_active = match metric {
                HeatmapMetric::CacheEfficiency => acc.new_in + acc.cache_read > 0,
                _ => val > 0,
            };
            if is_active {
                active_days += 1;
            }
            if val > 0 {
                nonzero.push(val);
            }
            if metric != HeatmapMetric::CacheEfficiency {
                total_value += val;
            }
            max_value = max_value.max(val);
        }
    }

    let thresholds = compute_thresholds(&mut nonzero, max_value, quantize);

    let mut grid: Vec<Vec<CalendarCell>> =
        (0..7).map(|_| Vec::with_capacity(clamped_weeks)).collect();

    for col in 0..clamped_weeks {
        for (row, row_vec) in grid.iter_mut().enumerate() {
            let d = start_monday + Duration::days((col * 7 + row) as i64);
            if d > end_date {
                row_vec.push(CalendarCell {
                    date: d.format("%Y-%m-%d").to_string(),
                    value: 0,
                    level: None,
                    total_tokens: 0,
                    new_input_tokens: 0,
                    cache_read_tokens: 0,
                    output_tokens: 0,
                    thinking_tokens: 0,
                    sessions: 0,
                    cache_hit_pct: None,
                });
                continue;
            }
            let acc = by_day.get(&d);
            let (ni, cr, out, th, sess) = match acc {
                Some(a) => (
                    a.new_in,
                    a.cache_read,
                    a.output,
                    a.thinking,
                    a.convs.len() as u64,
                ),
                None => (0, 0, 0, 0, 0),
            };
            let total_tok = ni + cr + out;
            let prompt = ni + cr;
            let cache_pct = if prompt > 0 {
                Some((cr as f64 / prompt as f64) * 100.0)
            } else {
                None
            };
            let val = acc.map_or(0, |a| metric_value(metric, a));
            let lvl = quantize_value(val, thresholds);

            row_vec.push(CalendarCell {
                date: d.format("%Y-%m-%d").to_string(),
                value: val,
                level: Some(lvl),
                total_tokens: total_tok,
                new_input_tokens: ni,
                cache_read_tokens: cr,
                output_tokens: out,
                thinking_tokens: th,
                sessions: sess,
                cache_hit_pct: cache_pct,
            });
        }
    }

    let win_prompt = win_new_in + win_cache_read;
    let window_cache_hit_pct = if win_prompt > 0 {
        Some((win_cache_read as f64 / win_prompt as f64) * 100.0)
    } else {
        None
    };

    Ok(CalendarHeatmap {
        metric,
        weeks: clamped_weeks,
        grid,
        active_days,
        total_value,
        window_cache_hit_pct,
        max_value,
    })
}

fn metric_value(metric: HeatmapMetric, a: &DayAccum) -> u64 {
    match metric {
        HeatmapMetric::Total => a.new_in + a.cache_read + a.output,
        HeatmapMetric::NewInput => a.new_in,
        HeatmapMetric::CacheRead => a.cache_read,
        HeatmapMetric::Output => a.output,
        HeatmapMetric::Thinking => a.thinking,
        HeatmapMetric::CacheEfficiency => {
            let p = a.new_in + a.cache_read;
            if p == 0 {
                0
            } else {
                ((a.cache_read as f64 / p as f64) * 100.0).round() as u64
            }
        }
        HeatmapMetric::Sessions => a.convs.len() as u64,
    }
}

pub fn compute_thresholds(nonzero: &mut [u64], max_val: u64, mode: QuantizeMode) -> [u64; 3] {
    if max_val == 0 || nonzero.is_empty() {
        return [1, 2, 3];
    }
    match mode {
        QuantizeMode::MaxRelative => [
            ((max_val as f64 * 0.15) as u64).max(1),
            ((max_val as f64 * 0.35) as u64).max(2),
            ((max_val as f64 * 0.65) as u64).max(3),
        ],
        QuantizeMode::Quartiles => {
            nonzero.sort_unstable();
            let n = nonzero.len();
            if n >= 4 {
                [nonzero[n / 4], nonzero[n / 2], nonzero[(3 * n) / 4]]
            } else {
                [
                    (max_val / 4).max(1),
                    (max_val / 2).max(2),
                    ((3 * max_val) / 4).max(3),
                ]
            }
        }
    }
}

pub fn quantize_value(val: u64, t: [u64; 3]) -> u8 {
    if val == 0 {
        0
    } else if val < t[0] {
        1
    } else if val < t[1] {
        2
    } else if val < t[2] {
        3
    } else {
        4
    }
}

/// Renders the 7-row GitHub-style calendar heatmap with month headers (drift-fixed).
pub fn render_calendar_terminal(hm: &CalendarHeatmap, color: ColorMode) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "  {}", hm.metric.label());

    // Month header row with BUG-006 (`cols_skip = ceil(len/2)`) & BUG-025 (drop partial col 0).
    let mut header = String::from("    ");
    let mut last_month = 0u32;
    let mut col = 0usize;
    while col < hm.weeks {
        let cell_date = NaiveDate::parse_from_str(&hm.grid[0][col].date, "%Y-%m-%d").ok();
        let next_date = if col + 1 < hm.weeks {
            NaiveDate::parse_from_str(&hm.grid[0][col + 1].date, "%Y-%m-%d").ok()
        } else {
            None
        };
        if let Some(d) = cell_date {
            let m = d.month();
            let suppress_partial = col == 0 && next_date.is_some_and(|nd| nd.month() != m);
            if m != last_month && !suppress_partial {
                let name = d.format("%b").to_string();
                let cols_span = name.len().div_ceil(2);
                if col + cols_span <= hm.weeks {
                    header.push_str(&name);
                    if name.len() % 2 == 1 {
                        header.push(' ');
                    }
                    last_month = m;
                    col += cols_span;
                    continue;
                }
            }
            last_month = m;
        }
        header.push_str("  ");
        col += 1;
    }
    let _ = writeln!(out, "{header}");

    let day_labels = ["Mon", "   ", "Wed", "   ", "Fri", "   ", "Sun"];
    for (r, label) in day_labels.iter().enumerate() {
        let _ = write!(out, "{label} ");
        for cell in &hm.grid[r] {
            match cell.level {
                None => out.push_str("  "),
                Some(lvl) => out.push_str(&color_cell(lvl, color)),
            }
        }
        out.push('\n');
    }

    // Legend
    let _ = write!(out, "    Less ");
    for lvl in 0..=4u8 {
        out.push_str(&color_cell(lvl, color));
    }
    let _ = writeln!(out, "More  |  {} active days", hm.active_days);
    out
}

pub fn compute_hour_of_day_heatmap(
    store: &ObserverStore,
    weeks: usize,
) -> Result<HourOfDayHeatmap> {
    let clamped = weeks.clamp(1, 52) as i64;
    let cutoff_ms = (Utc::now() - Duration::days(clamped * 7)).timestamp_millis();

    let mut grid = vec![vec![0u64; 24]; 7];
    let mut stmt = store.connection().prepare(
        "SELECT timestamp_ms,
                COALESCE(new_input_tokens,0) + COALESCE(cache_read_tokens,0) + COALESCE(total_output_tokens,0)
         FROM turns
         WHERE is_checkpoint = 0 AND timestamp_ms >= ?1",
    )?;
    let rows = stmt.query_map([cutoff_ms], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u64))
    })?;
    let mut nonzero = Vec::new();
    let mut max_value = 0u64;
    for row in rows {
        let (ms, tok) = row?;
        if let Some(dt) = DateTime::<Utc>::from_timestamp_millis(ms) {
            let local = dt.with_timezone(&Local);
            let wd = local.weekday().num_days_from_monday() as usize;
            let hr = local.hour() as usize;
            grid[wd][hr] += tok;
        }
    }
    for row in &grid {
        for &v in row {
            if v > 0 {
                nonzero.push(v);
                max_value = max_value.max(v);
            }
        }
    }
    let t = compute_thresholds(&mut nonzero, max_value, QuantizeMode::MaxRelative);
    let levels = grid
        .iter()
        .map(|row| row.iter().map(|&v| quantize_value(v, t)).collect())
        .collect();

    Ok(HourOfDayHeatmap {
        grid,
        levels,
        max_value,
    })
}

pub fn render_hour_of_day_terminal(hm: &HourOfDayHeatmap, color: ColorMode) -> String {
    let mut out = String::from("    00  02  04  06  08  10  12  14  16  18  20  22\n");
    let days = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    for (r, name) in days.iter().enumerate() {
        let _ = write!(out, "{name} ");
        for &lvl in &hm.levels[r] {
            out.push_str(&color_cell(lvl, color));
        }
        out.push('\n');
    }
    out
}

fn color_cell(level: u8, mode: ColorMode) -> String {
    match mode {
        ColorMode::TrueColor => {
            const RGB: [(u8, u8, u8); 5] = [
                (22, 27, 34),
                (14, 68, 41),
                (0, 109, 50),
                (38, 166, 65),
                (57, 211, 83),
            ];
            let (r, g, b) = RGB[level.min(4) as usize];
            format!("\x1b[38;2;{r};{g};{b}m■\x1b[0m ")
        }
        ColorMode::Ansi256 => {
            const C256: [u8; 5] = [236, 22, 28, 35, 46];
            let c = C256[level.min(4) as usize];
            format!("\x1b[38;5;{c}m■\x1b[0m ")
        }
        ColorMode::Ascii => {
            const CH: [&str; 5] = ["·", "░", "▒", "▓", "█"];
            format!("{} ", CH[level.min(4) as usize])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quartiles_handle_0_small_and_4plus_active_days() {
        assert_eq!(
            compute_thresholds(&mut [], 0, QuantizeMode::Quartiles),
            [1, 2, 3]
        );
        assert_eq!(
            compute_thresholds(&mut [100, 200], 200, QuantizeMode::Quartiles),
            [50, 100, 150]
        );
        let mut vals = vec![10, 20, 30, 40, 50, 60, 70, 80];
        let t = compute_thresholds(&mut vals, 80, QuantizeMode::Quartiles);
        assert_eq!(t, [30, 50, 70]);
        assert_eq!(quantize_value(0, t), 0);
        assert_eq!(quantize_value(10, t), 1);
        assert_eq!(quantize_value(35, t), 2);
        assert_eq!(quantize_value(55, t), 3);
        assert_eq!(quantize_value(75, t), 4);
    }
}
