pub mod export;
pub mod filter;
pub mod forecast;
pub mod heatmap;
pub mod html;
pub mod kpi;
pub mod rollups;
pub mod tips;
pub mod tps;

pub use export::{ExportFormat, export_daily, export_models, export_overview, export_sessions};
pub use filter::{QueryFilter, parse_local_date_end_ms, parse_local_date_start_ms};
pub use forecast::{
    BucketForecast, CycleCurve, CyclePoint, EarlyResetEvent, ForecastStatus, bucket_family,
    compute_all_forecasts, compute_bucket_forecast, compute_cycle_overlay,
    detect_early_reset_waves, detect_window_boundaries, format_bucket_label, lookback_ms,
    render_quota_bar, smooth_window_holds, window_length_ms,
};
pub use heatmap::{
    CalendarCell, CalendarHeatmap, ColorMode, HeatmapMetric, HourOfDayHeatmap, QuantizeMode,
    compute_calendar_heatmap, compute_hour_of_day_heatmap, render_calendar_terminal,
    render_hour_of_day_terminal,
};
pub use html::{HtmlPayload, render_offline_html};
pub use kpi::{KpiSummary, compute_kpi_summary};
pub use rollups::{
    GroupedSessionRow, ModelBreakdownRow, ProjectSummaryRow, RollupGranularity, SessionDetail,
    SessionStepRow, SessionSummaryRow, SubagentChildSummary, SubagentTreeNode, TimeBucketRow,
    compute_grouped_sessions_and_projects, compute_model_breakdown, compute_session_detail,
    compute_subagent_trees, compute_time_rollups, compute_top_sessions,
};
pub use tips::{Tip, compute_tips, dismiss_tip};
pub use tps::{
    LogHistogram, TpsRejection, TpsSample, compute_pure_decode_tps, filter_relative_held_bursts,
};
