use anyhow::Result;
use serde::Serialize;

use crate::heatmap::{CalendarHeatmap, HourOfDayHeatmap};
use crate::kpi::KpiSummary;
use crate::rollups::{ModelBreakdownRow, SessionSummaryRow, TimeBucketRow};
use crate::tips::Tip;

const TEMPLATE: &str = include_str!("assets/dashboard.html");
const DATA_MARKER: &str = "/*__AGY_DATA__*/null";

#[derive(Debug, Clone, Serialize)]
pub struct HtmlPayload {
    pub generated_at: String,
    pub kpi: KpiSummary,
    pub calendar: CalendarHeatmap,
    pub hourly_matrix: HourOfDayHeatmap,
    pub daily: Vec<TimeBucketRow>,
    pub models: Vec<ModelBreakdownRow>,
    pub sessions: Vec<SessionSummaryRow>,
    pub tips: Vec<Tip>,
}

/// Renders a 100% offline, zero-CDN interactive HTML dashboard using single-pass
/// marker replacement and `<` -> `\u003c` JSON escaping (prevents `</script>` breakout).
pub fn render_offline_html(payload: &HtmlPayload) -> Result<String> {
    let raw_json = serde_json::to_string(payload)?;
    let safe_json = raw_json.replace('<', "\\u003c");

    // Single-pass replacement so substituted values containing markers are never re-scanned.
    let Some(idx) = TEMPLATE.find(DATA_MARKER) else {
        return Ok(TEMPLATE.to_string());
    };
    let mut out = String::with_capacity(TEMPLATE.len() + safe_json.len());
    out.push_str(&TEMPLATE[..idx]);
    out.push_str(&safe_json);
    out.push_str(&TEMPLATE[idx + DATA_MARKER.len()..]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heatmap::{HeatmapMetric, HourOfDayHeatmap};
    use agy_core::UsageTotals;

    #[test]
    fn html_escapes_script_breakout_and_prevents_double_expansion() {
        let payload = HtmlPayload {
            generated_at: "2026-12-30T00:00:00Z".into(),
            kpi: KpiSummary::default(),
            calendar: CalendarHeatmap {
                metric: HeatmapMetric::Total,
                weeks: 0,
                grid: vec![],
                active_days: 0,
                total_value: 0,
                window_cache_hit_pct: None,
                max_value: 0,
            },
            hourly_matrix: HourOfDayHeatmap {
                grid: vec![vec![0; 24]; 7],
                levels: vec![vec![0; 24]; 7],
                max_value: 0,
            },
            daily: vec![],
            models: vec![],
            sessions: vec![SessionSummaryRow {
                conversation_id: "s1".into(),
                title: Some("</script><img src=x> /*__AGY_DATA__*/null".into()),
                project_name: Some("p</script>".into()),
                agent_name: None,
                client_surfaces: vec!["desktop".into()],
                dominant_model: None,
                turns: 1,
                totals: UsageTotals::default(),
                cache_hit_pct: None,
                last_activity_at: None,
            }],
            tips: vec![],
        };

        let html = render_offline_html(&payload).unwrap();
        assert!(!html.contains("</script><img"));
        assert!(html.contains("\\u003c/script>"));
        // Exactly one occurrence of the template's closing script tag at the end.
        assert_eq!(html.matches("</script>").count(), 1);
    }
}
