pub mod export;
pub mod filter;
pub mod heatmap;
pub mod html;
pub mod kpi;
pub mod rollups;
pub mod tips;
pub mod tps;

pub use export::{ExportFormat, export_daily, export_models, export_overview, export_sessions};
pub use filter::{QueryFilter, parse_local_date_end_ms, parse_local_date_start_ms};
pub use heatmap::{
    CalendarCell, CalendarHeatmap, ColorMode, HeatmapMetric, HourOfDayHeatmap, QuantizeMode,
    compute_calendar_heatmap, compute_hour_of_day_heatmap, render_calendar_terminal,
    render_hour_of_day_terminal,
};
pub use html::{HtmlPayload, render_offline_html};
pub use kpi::{KpiSummary, compute_kpi_summary};
pub use rollups::{
    ModelBreakdownRow, RollupGranularity, SessionDetail, SessionStepRow, SessionSummaryRow,
    SubagentTreeNode, TimeBucketRow, compute_model_breakdown, compute_session_detail,
    compute_subagent_trees, compute_time_rollups, compute_top_sessions,
};
pub use tips::{Tip, compute_tips, dismiss_tip};
pub use tps::{
    LogHistogram, TpsRejection, TpsSample, compute_pure_decode_tps, filter_relative_held_bursts,
};
