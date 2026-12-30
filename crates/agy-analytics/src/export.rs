use std::fmt::Write;

use anyhow::Result;

use crate::kpi::KpiSummary;
use crate::rollups::{ModelBreakdownRow, SessionSummaryRow, TimeBucketRow};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Text,
    Json,
    Csv,
    Markdown,
}

pub fn export_overview(kpi: &KpiSummary, format: ExportFormat) -> Result<String> {
    match format {
        ExportFormat::Json => Ok(serde_json::to_string_pretty(kpi)?),
        ExportFormat::Csv => Ok(format!(
            "sessions,turns,new_input,cache_read,cache_create,thinking,candidate,output,total,cache_hit_pct,active_days,current_streak,longest_streak\n{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
            kpi.sessions,
            kpi.turns,
            kpi.totals.new_input_tokens,
            kpi.totals.cache_read_tokens,
            kpi.totals.cache_creation_tokens,
            kpi.totals.thinking_tokens,
            kpi.totals.candidate_tokens,
            kpi.totals.total_output_tokens,
            kpi.totals.total_tokens(),
            kpi.cache_hit_pct
                .map_or(String::new(), |v| format!("{v:.2}")),
            kpi.active_days,
            kpi.current_streak_days,
            kpi.longest_streak_days,
        )),
        ExportFormat::Markdown => Ok(format!(
            "| Metric | Value |\n|---|---|\n| Sessions | {} |\n| Turns | {} |\n| Total Tokens | {} |\n| New Input | {} |\n| Cache Read | {} |\n| Thinking | {} |\n| Candidate | {} |\n| Output | {} |\n| Cache Hit % | {} |\n| Active Days | {} |\n| Streak (cur/best) | {} / {} |\n| Favorite Model | {} |\n",
            kpi.sessions,
            kpi.turns,
            kpi.totals.total_tokens(),
            kpi.totals.new_input_tokens,
            kpi.totals.cache_read_tokens,
            kpi.totals.thinking_tokens,
            kpi.totals.candidate_tokens,
            kpi.totals.total_output_tokens,
            kpi.cache_hit_pct
                .map_or("N/A".into(), |v| format!("{v:.1}%")),
            kpi.active_days,
            kpi.current_streak_days,
            kpi.longest_streak_days,
            kpi.favorite_model.as_deref().unwrap_or("unknown"),
        )),
        ExportFormat::Text => Ok(format!(
            "Sessions: {}  Turns: {}  Active Days: {}  Streak: {}d (best {}d)\nTotal: {}  New In: {}  Cache Read: {} ({})  Out: {} (Think: {} + Cand: {})\nFavorite Model: {}\n",
            kpi.sessions,
            kpi.turns,
            kpi.active_days,
            kpi.current_streak_days,
            kpi.longest_streak_days,
            fmt_num(kpi.totals.total_tokens()),
            fmt_num(kpi.totals.new_input_tokens),
            fmt_num(kpi.totals.cache_read_tokens),
            kpi.cache_hit_pct
                .map_or("N/A".into(), |v| format!("{v:.1}%")),
            fmt_num(kpi.totals.total_output_tokens),
            fmt_num(kpi.totals.thinking_tokens),
            fmt_num(kpi.totals.candidate_tokens),
            kpi.favorite_model.as_deref().unwrap_or("unknown"),
        )),
    }
}

pub fn export_models(rows: &[ModelBreakdownRow], format: ExportFormat) -> Result<String> {
    match format {
        ExportFormat::Json => Ok(serde_json::to_string_pretty(rows)?),
        ExportFormat::Csv => {
            let mut s = String::from(
                "model,sessions,turns,new_input,cache_read,thinking,candidate,output,total,cache_hit_pct,share_pct,est_cost_usd\n",
            );
            for r in rows {
                let _ = writeln!(
                    s,
                    "{},{},{},{},{},{},{},{},{},{},{:.2},{}",
                    csv_escape(&r.model),
                    r.sessions,
                    r.turns,
                    r.totals.new_input_tokens,
                    r.totals.cache_read_tokens,
                    r.totals.thinking_tokens,
                    r.totals.candidate_tokens,
                    r.totals.total_output_tokens,
                    r.totals.total_tokens(),
                    r.cache_hit_pct.map_or(String::new(), |v| format!("{v:.2}")),
                    r.share_pct,
                    r.estimated_cost_usd
                        .map_or(String::new(), |v| format!("{v:.4}")),
                );
            }
            Ok(s)
        }
        ExportFormat::Markdown => {
            let mut s = String::from(
                "| Model | Sessions | Turns | Total | Cache % | Share | Think |\n|---|---:|---:|---:|---:|---:|---:|\n",
            );
            for r in rows {
                let _ = writeln!(
                    s,
                    "| {} | {} | {} | {} | {} | {:.1}% | {} |",
                    r.model,
                    r.sessions,
                    r.turns,
                    fmt_num(r.totals.total_tokens()),
                    r.cache_hit_pct.map_or("N/A".into(), |v| format!("{v:.1}%")),
                    r.share_pct,
                    fmt_num(r.totals.thinking_tokens),
                );
            }
            Ok(s)
        }
        ExportFormat::Text => {
            let mut s = format!(
                "{:<30} {:>6} {:>7} {:>10} {:>8} {:>7} {:>9}\n",
                "MODEL", "SESS", "TURNS", "TOTAL", "CACHE%", "SHARE", "THINK"
            );
            for r in rows {
                let _ = writeln!(
                    s,
                    "{:<30} {:>6} {:>7} {:>10} {:>8} {:>6.1}% {:>9}",
                    r.model,
                    r.sessions,
                    r.turns,
                    fmt_num(r.totals.total_tokens()),
                    r.cache_hit_pct.map_or("N/A".into(), |v| format!("{v:.1}%")),
                    r.share_pct,
                    fmt_num(r.totals.thinking_tokens),
                );
            }
            Ok(s)
        }
    }
}

pub fn export_daily(rows: &[TimeBucketRow], format: ExportFormat) -> Result<String> {
    match format {
        ExportFormat::Json => Ok(serde_json::to_string_pretty(rows)?),
        ExportFormat::Csv => {
            let mut s = String::from(
                "bucket,sessions,turns,new_input,cache_read,thinking,candidate,output,total,cache_hit_pct\n",
            );
            for r in rows {
                let _ = writeln!(
                    s,
                    "{},{},{},{},{},{},{},{},{},{}",
                    csv_escape(&r.bucket),
                    r.sessions,
                    r.turns,
                    r.totals.new_input_tokens,
                    r.totals.cache_read_tokens,
                    r.totals.thinking_tokens,
                    r.totals.candidate_tokens,
                    r.totals.total_output_tokens,
                    r.totals.total_tokens(),
                    r.cache_hit_pct.map_or(String::new(), |v| format!("{v:.2}")),
                );
            }
            Ok(s)
        }
        ExportFormat::Markdown => {
            let mut s = String::from(
                "| Period | Sessions | Turns | Total | New In | Cache Read | Think | Out |\n|---|---:|---:|---:|---:|---:|---:|---:|\n",
            );
            for r in rows {
                let _ = writeln!(
                    s,
                    "| {} | {} | {} | {} | {} | {} | {} | {} |",
                    r.bucket,
                    r.sessions,
                    r.turns,
                    fmt_num(r.totals.total_tokens()),
                    fmt_num(r.totals.new_input_tokens),
                    fmt_num(r.totals.cache_read_tokens),
                    fmt_num(r.totals.thinking_tokens),
                    fmt_num(r.totals.total_output_tokens),
                );
            }
            Ok(s)
        }
        ExportFormat::Text => {
            let mut s = format!(
                "{:<18} {:>5} {:>6} {:>10} {:>9} {:>10} {:>8} {:>8}\n",
                "PERIOD", "SESS", "TURNS", "TOTAL", "NEW_IN", "CACHE_RD", "THINK", "OUT"
            );
            for r in rows {
                let _ = writeln!(
                    s,
                    "{:<18} {:>5} {:>6} {:>10} {:>9} {:>10} {:>8} {:>8}",
                    r.bucket,
                    r.sessions,
                    r.turns,
                    fmt_num(r.totals.total_tokens()),
                    fmt_num(r.totals.new_input_tokens),
                    fmt_num(r.totals.cache_read_tokens),
                    fmt_num(r.totals.thinking_tokens),
                    fmt_num(r.totals.total_output_tokens),
                );
            }
            Ok(s)
        }
    }
}

pub fn export_sessions(rows: &[SessionSummaryRow], format: ExportFormat) -> Result<String> {
    match format {
        ExportFormat::Json => Ok(serde_json::to_string_pretty(rows)?),
        ExportFormat::Csv => {
            let mut s =
                String::from("conversation_id,title,project,model,turns,total,cache_hit_pct\n");
            for r in rows {
                let _ = writeln!(
                    s,
                    "{},{},{},{},{},{},{}",
                    csv_escape(&r.conversation_id),
                    csv_escape(r.title.as_deref().unwrap_or("")),
                    csv_escape(r.project_name.as_deref().unwrap_or("")),
                    csv_escape(r.dominant_model.as_deref().unwrap_or("")),
                    r.turns,
                    r.totals.total_tokens(),
                    r.cache_hit_pct.map_or(String::new(), |v| format!("{v:.2}")),
                );
            }
            Ok(s)
        }
        ExportFormat::Markdown => {
            let mut s = String::from(
                "| ID | Turns | Total | Cache % | Model | Title |\n|---|---:|---:|---:|---|---|\n",
            );
            for r in rows {
                let short: String = r.conversation_id.chars().take(8).collect();
                let _ = writeln!(
                    s,
                    "| {} | {} | {} | {} | {} | {} |",
                    short,
                    r.turns,
                    fmt_num(r.totals.total_tokens()),
                    r.cache_hit_pct.map_or("N/A".into(), |v| format!("{v:.1}%")),
                    r.dominant_model.as_deref().unwrap_or("?"),
                    r.title.as_deref().unwrap_or("(untitled)").replace('|', " "),
                );
            }
            Ok(s)
        }
        ExportFormat::Text => {
            let mut s = format!(
                "{:<10} {:>6} {:>10} {:>8} {:<22} {}\n",
                "ID", "TURNS", "TOTAL", "CACHE%", "MODEL", "TITLE"
            );
            for r in rows {
                let short: String = r.conversation_id.chars().take(8).collect();
                let _ = writeln!(
                    s,
                    "{:<10} {:>6} {:>10} {:>8} {:<22} {}",
                    short,
                    r.turns,
                    fmt_num(r.totals.total_tokens()),
                    r.cache_hit_pct.map_or("N/A".into(), |v| format!("{v:.1}%")),
                    r.dominant_model.as_deref().unwrap_or("?"),
                    r.title.as_deref().unwrap_or("(untitled)"),
                );
            }
            Ok(s)
        }
    }
}

pub fn fmt_num(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.2}B", n as f64 / 1e9)
    } else if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

fn csv_escape(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}
