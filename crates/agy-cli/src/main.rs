mod plugin_cmd;
mod quota_cmds;
mod tui;
mod update_cmd;

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use agy_analytics::{
    ColorMode, ExportFormat, HeatmapMetric, HtmlPayload, QuantizeMode, QueryFilter,
    RollupGranularity, compute_calendar_heatmap, compute_hour_of_day_heatmap, compute_kpi_summary,
    compute_model_breakdown, compute_session_detail, compute_subagent_trees, compute_time_rollups,
    compute_tips, compute_top_sessions, dismiss_tip, export_daily, export_models, export_overview,
    export_sessions, render_calendar_terminal, render_hour_of_day_terminal, render_offline_html,
};
use agy_collect::{Collector, SyncReport, discover_default_roots};
use agy_core::{PricingCatalog, atomic_write_bytes, redact_sensitive};
use agy_store::ObserverStore;
use anyhow::{Context, Result};
use chrono::{Local, Utc};
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "agy-observer",
    version,
    about = "Local-first, zero-hardcoding usage analytics for Google Antigravity"
)]
struct Cli {
    /// Path to normalized observer SQLite database.
    #[arg(long, global = true)]
    db: Option<PathBuf>,

    /// Skip incremental collector sync before querying.
    #[arg(long, global = true)]
    no_sync: bool,

    /// Inclusive start date (YYYY-MM-DD, local timezone).
    #[arg(long, global = true)]
    since: Option<String>,

    /// Inclusive end date (YYYY-MM-DD, local timezone).
    #[arg(long, global = true)]
    until: Option<String>,

    /// Filter by canonical model slug.
    #[arg(long, global = true)]
    model: Option<String>,

    /// Filter by project name.
    #[arg(long, global = true)]
    project: Option<String>,

    /// Emit JSON output.
    #[arg(long, global = true)]
    json: bool,

    /// Optional custom pricing-catalog.json path.
    #[arg(long, global = true)]
    pricing_file: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Summary KPIs, mini heatmap, top models, and recent sessions (default).
    Overview,
    /// GitHub-style calendar heatmap or 7x24 hour-of-day rhythm.
    Heatmap {
        /// Number of weeks (4..=52).
        #[arg(short = 'w', long, default_value_t = 26)]
        weeks: usize,
        /// Heatmap metric.
        #[arg(long, value_enum, default_value_t = MetricArg::Total)]
        metric: MetricArg,
        /// Show 7x24 day-of-week x hour-of-day grid instead of calendar.
        #[arg(long)]
        hours: bool,
        /// Use plain ASCII/Unicode blocks instead of TrueColor ANSI.
        #[arg(long)]
        ascii: bool,
    },
    /// Per-model token distribution and share.
    Models,
    /// Top sessions ranked by total tokens.
    Sessions {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Step-by-step breakdown for a single conversation ID or prefix.
    Session { id: String },
    /// Parent <-> subagent/Swarm token trees.
    Subagents,
    /// Daily token rollup.
    Daily,
    /// ISO weekly token rollup.
    Weekly,
    /// Monthly token rollup.
    Monthly,
    /// Optimization tips (supports dismissing a tip key for 14 days).
    Tips {
        #[arg(long, default_value_t = 7)]
        days: i64,
        #[arg(long)]
        dismiss: Option<String>,
    },
    /// Full-text search across indexed titles & workspaces.
    Search {
        query: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Export overview, models, daily, or sessions in text/json/csv/md.
    Export {
        #[arg(long, value_enum, default_value_t = ExportTarget::Overview)]
        target: ExportTarget,
        #[arg(long, value_enum, default_value_t = FormatArg::Json)]
        format: FormatArg,
    },
    /// Write a 100% offline, zero-CDN interactive HTML dashboard.
    Html {
        #[arg(long, default_value = "agy-observer-report.html")]
        out: PathBuf,
        #[arg(short = 'w', long, default_value_t = 52)]
        weeks: usize,
    },
    /// Diagnostics: roots, DB health, sync timing, LS status, and dynamic model coverage.
    Doctor,
    /// Live 5h/weekly quota pools, burn-rate forecast, and Best Account ranking.
    Quota {
        /// Force fresh quota fetch from Language Server / agy CLI.
        #[arg(long)]
        refresh: bool,
        /// Show cached SQLite quota snapshots only (no network/subprocess).
        #[arg(long)]
        offline: bool,
        /// Also poll isolated multi-account profiles (`~/.gemini-pro*`, `~/.agy-profile*`).
        #[arg(long)]
        all_accounts: bool,
    },
    /// Compact one-line statusline formatter for `agy` CLI / tmux (always exits 0).
    Statusline,
    /// Opt-in PreInvocation hook handling `#usage`, `#quota`, `#models`, `#heatmap` (0 LLM tokens).
    Hook,
    /// Install, inspect, or remove periodic background quota sampler timer.
    Timer {
        /// Action: install, status, or uninstall.
        action: String,
        /// Sampling interval in minutes (divisor of 60).
        #[arg(long, default_value_t = 5)]
        interval: u32,
    },
    /// Interactive 5-tab terminal dashboard (native ANSI colors, zero hardcoded RGB).
    Tui {
        /// Render one static frame and exit (useful for pipes/snapshots).
        #[arg(long)]
        once: bool,
        /// Disable ANSI colors and use plain ASCII blocks/bars.
        #[arg(long)]
        mono: bool,
        /// Background sync & quota refresh interval in seconds.
        #[arg(long, default_value_t = 60)]
        refresh_secs: u64,
    },
    /// Run loopback HTTP sidecar server (AUX_PANE / FULL_PANE web view).
    Serve {
        /// Run in Antigravity sidecar mode (reads ANTIGRAVITY_SIDECAR_* env vars).
        #[arg(long)]
        sidecar: bool,
        /// Optional loopback port override (default: env or ephemeral 0).
        #[arg(long)]
        port: Option<u16>,
        /// Optional X-Sidecar-Token override (default: ANTIGRAVITY_SIDECAR_UI_TOKEN).
        #[arg(long)]
        token: Option<String>,
    },
    /// Inspect live context split, installed skill token costs, MCP servers, and tool schemas.
    Context {
        /// Optional conversation ID (defaults to most recent session).
        id: Option<String>,
    },
    /// Run stdio JSON-RPC 2.0 MCP server + SEP-1865 MCP App (`ui://observer/app.html`).
    Mcp,
    /// Atomically install or uninstall the official Antigravity plugin bundle.
    InstallPlugin {
        /// Target plugin directory (default: ~/.gemini/config/plugins/agy-observer).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Remove installed plugin files (never touches config.json or observer.db).
        #[arg(long)]
        uninstall: bool,
    },
    /// Check for and install the latest GitHub Release (verifies SHA-256 checksum).
    Update {
        /// Only check if a newer release is available without installing.
        #[arg(long)]
        check: bool,
        /// Do not refresh the installed Antigravity plugin binary.
        #[arg(long)]
        skip_plugin: bool,
    },
}

#[derive(Copy, Clone, ValueEnum)]
enum MetricArg {
    Total,
    Input,
    Cached,
    Output,
    Thinking,
    CacheEfficiency,
    Sessions,
}

impl From<MetricArg> for HeatmapMetric {
    fn from(m: MetricArg) -> Self {
        match m {
            MetricArg::Total => Self::Total,
            MetricArg::Input => Self::NewInput,
            MetricArg::Cached => Self::CacheRead,
            MetricArg::Output => Self::Output,
            MetricArg::Thinking => Self::Thinking,
            MetricArg::CacheEfficiency => Self::CacheEfficiency,
            MetricArg::Sessions => Self::Sessions,
        }
    }
}

#[derive(Copy, Clone, ValueEnum)]
enum FormatArg {
    Text,
    Json,
    Csv,
    Md,
}

impl From<FormatArg> for ExportFormat {
    fn from(f: FormatArg) -> Self {
        match f {
            FormatArg::Text => Self::Text,
            FormatArg::Json => Self::Json,
            FormatArg::Csv => Self::Csv,
            FormatArg::Md => Self::Markdown,
        }
    }
}

#[derive(Copy, Clone, ValueEnum)]
enum ExportTarget {
    Overview,
    Models,
    Daily,
    Sessions,
}

fn default_db_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".gemini")
        .join("config")
        .join("plugin_data")
        .join("agy-observer")
        .join("observer.db")
}

fn load_pricing(path: Option<&Path>) -> Result<Option<PricingCatalog>> {
    let Some(p) = path else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(p)
        .with_context(|| format!("failed to read pricing catalog {}", p.display()))?;
    let cat = PricingCatalog::from_json_str(&text)
        .with_context(|| format!("failed to parse pricing catalog {}", p.display()))?;
    Ok(Some(cat))
}

fn pick_format(cli_json: bool) -> ExportFormat {
    if cli_json {
        ExportFormat::Json
    } else if std::io::stdout().is_terminal() {
        ExportFormat::Text
    } else {
        ExportFormat::Markdown
    }
}

fn pick_color(ascii: bool) -> ColorMode {
    if ascii || !std::io::stdout().is_terminal() {
        ColorMode::Ascii
    } else {
        ColorMode::TrueColor
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let db_path = cli.db.clone().unwrap_or_else(default_db_path);

    // Fast-path plugin/daemon subcommands BEFORE synchronous Collector::sync_all.
    match &cli.command {
        Some(Command::Serve {
            sidecar,
            port,
            token,
        }) => {
            let cfg = agy_sidecar::SidecarConfig::from_env(db_path, *port, token.clone(), *sidecar);
            return agy_sidecar::run_server(cfg);
        }
        Some(Command::Mcp) => {
            return agy_mcp::run_stdio(db_path, cli.no_sync);
        }
        Some(Command::InstallPlugin { dir, uninstall }) => {
            return plugin_cmd::run_install_plugin(dir.as_deref(), *uninstall);
        }
        Some(Command::Update { check, skip_plugin }) => {
            return update_cmd::run_update(*check, *skip_plugin);
        }
        _ => {}
    }

    let mut store = ObserverStore::open(&db_path)?;
    let _healed = store.verify_and_heal_rollups()?;

    let sync_report: Option<SyncReport> = if cli.no_sync {
        None
    } else {
        let collector = Collector::from_default_env(false);
        Some(collector.sync_all(&mut store)?)
    };

    let filter = QueryFilter::from_dates(
        cli.since.as_deref(),
        cli.until.as_deref(),
        cli.model.clone(),
        cli.project.clone(),
    )?;
    let pricing = load_pricing(cli.pricing_file.as_deref())?;
    let fmt = pick_format(cli.json);

    match cli.command.unwrap_or(Command::Overview) {
        Command::Overview => {
            let kpi = compute_kpi_summary(&store, &filter, pricing.as_ref())?;
            if fmt == ExportFormat::Json {
                let models = compute_model_breakdown(&store, &filter, pricing.as_ref())?;
                let sessions = compute_top_sessions(&store, &filter, 10)?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "kpi": kpi,
                        "models": models,
                        "top_sessions": sessions,
                    }))?
                );
            } else {
                println!("{}", export_overview(&kpi, fmt)?);
                if fmt == ExportFormat::Text {
                    let hm = compute_calendar_heatmap(
                        &store,
                        16,
                        HeatmapMetric::Total,
                        QuantizeMode::Quartiles,
                        Local::now().date_naive(),
                    )?;
                    print!("{}", render_calendar_terminal(&hm, pick_color(false)));
                }
                let models = compute_model_breakdown(&store, &filter, pricing.as_ref())?;
                let top_m: Vec<_> = models.into_iter().take(8).collect();
                println!("\n{}", export_models(&top_m, fmt)?);
            }
        }
        Command::Heatmap {
            weeks,
            metric,
            hours,
            ascii,
        } => {
            if hours {
                let hm = compute_hour_of_day_heatmap(&store, weeks)?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&hm)?);
                } else {
                    print!("{}", render_hour_of_day_terminal(&hm, pick_color(ascii)));
                }
            } else {
                let hm = compute_calendar_heatmap(
                    &store,
                    weeks,
                    metric.into(),
                    QuantizeMode::Quartiles,
                    Local::now().date_naive(),
                )?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&hm)?);
                } else {
                    print!("{}", render_calendar_terminal(&hm, pick_color(ascii)));
                }
            }
        }
        Command::Models => {
            let rows = compute_model_breakdown(&store, &filter, pricing.as_ref())?;
            print!("{}", export_models(&rows, fmt)?);
        }
        Command::Sessions { limit } => {
            let rows = compute_top_sessions(&store, &filter, limit)?;
            print!("{}", export_sessions(&rows, fmt)?);
        }
        Command::Session { id } => {
            let Some(detail) = compute_session_detail(&store, &id)? else {
                anyhow::bail!("no session matching '{id}'");
            };
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&detail)?);
            } else {
                println!(
                    "Session: {}\nTitle: {}\nModel: {}  Turns: {}  Total: {}",
                    detail.summary.conversation_id,
                    detail.summary.title.as_deref().unwrap_or("(untitled)"),
                    detail.summary.dominant_model.as_deref().unwrap_or("?"),
                    detail.summary.turns,
                    detail.summary.totals.total_tokens()
                );
                for st in detail.steps.iter().take(50) {
                    let kind = if st.is_checkpoint { "CP " } else { "   " };
                    println!(
                        "  {kind}#{:<4} {:<26} in={:?} cache={:?} think={:?} cand={:?} out={:?}",
                        st.step_index,
                        st.model.as_deref().unwrap_or("?"),
                        st.new_input_tokens,
                        st.cache_read_tokens,
                        st.thinking_tokens,
                        st.candidate_tokens,
                        st.total_output_tokens
                    );
                }
                if detail.steps.len() > 50 {
                    println!(
                        "  ... ({} total steps; use --json for all)",
                        detail.steps.len()
                    );
                }
            }
        }
        Command::Subagents => {
            let trees = compute_subagent_trees(&store)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&trees)?);
            } else if trees.is_empty() {
                println!("No parent -> subagent trees found.");
            } else {
                for node in &trees {
                    print_tree(node, 0);
                }
            }
        }
        Command::Daily => {
            let rows = compute_time_rollups(&store, &filter, RollupGranularity::Daily)?;
            print!("{}", export_daily(&rows, fmt)?);
        }
        Command::Weekly => {
            let rows = compute_time_rollups(&store, &filter, RollupGranularity::Weekly)?;
            print!("{}", export_daily(&rows, fmt)?);
        }
        Command::Monthly => {
            let rows = compute_time_rollups(&store, &filter, RollupGranularity::Monthly)?;
            print!("{}", export_daily(&rows, fmt)?);
        }
        Command::Tips { days, dismiss } => {
            if let Some(key) = dismiss {
                dismiss_tip(&store, &key)?;
                println!("Dismissed tip '{key}' for 14 days.");
                return Ok(());
            }
            let tips = compute_tips(&store, days)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&tips)?);
            } else if tips.is_empty() {
                println!("No active optimization tips.");
            } else {
                for t in tips {
                    println!(
                        "[{}] {} ({})\n  {}",
                        t.severity.to_uppercase(),
                        t.title,
                        t.key,
                        t.detail
                    );
                }
            }
        }
        Command::Search { query, limit } => {
            let ids = store.search_sessions_fts(&query, limit)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&ids)?);
            } else if ids.is_empty() {
                println!("No matching sessions.");
            } else {
                for id in ids {
                    println!("{id}");
                }
            }
        }
        Command::Export { target, format } => {
            let ef: ExportFormat = format.into();
            let out = match target {
                ExportTarget::Overview => {
                    let kpi = compute_kpi_summary(&store, &filter, pricing.as_ref())?;
                    export_overview(&kpi, ef)?
                }
                ExportTarget::Models => {
                    let rows = compute_model_breakdown(&store, &filter, pricing.as_ref())?;
                    export_models(&rows, ef)?
                }
                ExportTarget::Daily => {
                    let rows = compute_time_rollups(&store, &filter, RollupGranularity::Daily)?;
                    export_daily(&rows, ef)?
                }
                ExportTarget::Sessions => {
                    let rows = compute_top_sessions(&store, &filter, 100)?;
                    export_sessions(&rows, ef)?
                }
            };
            print!("{out}");
        }
        Command::Html { out, weeks } => {
            let kpi = compute_kpi_summary(&store, &filter, pricing.as_ref())?;
            let calendar = compute_calendar_heatmap(
                &store,
                weeks,
                HeatmapMetric::Total,
                QuantizeMode::Quartiles,
                Local::now().date_naive(),
            )?;
            let hourly_matrix = compute_hour_of_day_heatmap(&store, weeks)?;
            let daily = compute_time_rollups(&store, &filter, RollupGranularity::Daily)?;
            let models = compute_model_breakdown(&store, &filter, pricing.as_ref())?;
            let sessions = compute_top_sessions(&store, &filter, 25)?;
            let tips = compute_tips(&store, 14)?;
            let html = render_offline_html(&HtmlPayload {
                generated_at: Utc::now().to_rfc3339(),
                kpi,
                calendar,
                hourly_matrix,
                daily,
                models,
                sessions,
                tips,
            })?;
            atomic_write_bytes(&out, html.as_bytes())?;
            println!(
                "Wrote offline HTML dashboard ({} bytes) to {}",
                html.len(),
                out.display()
            );
        }
        Command::Doctor => {
            let roots = discover_default_roots(false);
            let stats = store.summary_stats()?;
            let db_size = std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
            let unknown_turns: i64 = store.connection().query_row(
                "SELECT COUNT(*) FROM turns WHERE is_checkpoint = 0 AND model_canonical LIKE 'unknown-model-%'",
                [],
                |r| r.get(0),
            )?;
            let unknown_enums: i64 = store.connection().query_row(
                "SELECT COUNT(DISTINCT model_enum) FROM turns WHERE is_checkpoint = 0 AND model_canonical LIKE 'unknown-model-%'",
                [],
                |r| r.get(0),
            )?;
            let reg_count: i64 =
                store
                    .connection()
                    .query_row("SELECT COUNT(*) FROM model_registry", [], |r| r.get(0))?;

            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "db_path": redact_sensitive(&db_path.to_string_lossy()),
                        "db_bytes": db_size,
                        "roots": roots.len(),
                        "sessions": stats.sessions_count,
                        "turns": stats.non_checkpoint_turns,
                        "checkpoint_turns": stats.checkpoint_turns,
                        "checkpoints": stats.checkpoints_count,
                        "model_registry_entries": reg_count,
                        "unknown_enum_distinct": unknown_enums,
                        "unknown_enum_turns": unknown_turns,
                        "sync_ms": sync_report.as_ref().map(|r| r.elapsed_ms),
                    }))?
                );
            } else {
                println!("AGY Observer Doctor");
                println!(
                    "  DB: {} ({} bytes)",
                    redact_sensitive(&db_path.to_string_lossy()),
                    db_size
                );
                println!("  Roots discovered (backup excluded): {}", roots.len());
                for r in &roots {
                    println!(
                        "    - {:?}: {}",
                        r.client_type,
                        redact_sensitive(&r.path.to_string_lossy())
                    );
                }
                if let Some(sr) = &sync_report {
                    println!(
                        "  Sync: {} ms | db_idx={} db_skip={} tr_idx={} tr_skip={} enums_learned={} enums_backfilled={} errors={}",
                        sr.elapsed_ms,
                        sr.conv_dbs_indexed,
                        sr.conv_dbs_skipped,
                        sr.transcripts_indexed,
                        sr.transcripts_skipped,
                        sr.enums_learned,
                        sr.enums_backfilled,
                        sr.errors.len(),
                    );
                }
                println!(
                    "  Store: sessions={} turns={} checkpoint_turns={} checkpoints={}",
                    stats.sessions_count,
                    stats.non_checkpoint_turns,
                    stats.checkpoint_turns,
                    stats.checkpoints_count,
                );
                println!(
                    "  Models: registry_entries={reg_count} unknown_enums={unknown_enums} ({unknown_turns} turns)"
                );
                let eps = agy_rpc::discover_default_endpoints();
                if let Some(client) = agy_rpc::LsClient::connect_first_alive(&eps) {
                    println!("  LS RPC: connected {}", client.endpoint().redacted_label());
                } else {
                    println!(
                        "  LS RPC: offline ({} candidate descriptors checked)",
                        eps.len()
                    );
                }
            }
        }
        Command::Quota {
            refresh,
            offline,
            all_accounts,
        } => {
            quota_cmds::run_quota_cmd(&mut store, refresh, offline, all_accounts, cli.json)?;
        }
        Command::Statusline => {
            quota_cmds::run_statusline_cmd(&store);
        }
        Command::Hook => {
            quota_cmds::run_hook_cmd(&mut store)?;
        }
        Command::Timer { action, interval } => {
            quota_cmds::run_timer_cmd(&action, interval)?;
        }
        Command::Tui {
            once,
            mono,
            refresh_secs,
        } => {
            tui::run_tui(
                &mut store,
                &db_path,
                tui::TuiConfig {
                    once,
                    mono,
                    refresh_secs,
                    initial_period: tui::PeriodFilter::All,
                },
            )?;
        }
        Command::Context { id } => {
            let stats = store.summary_stats()?;
            let target_cid = id.or_else(|| {
                store
                    .connection()
                    .query_row(
                        "SELECT conversation_id FROM sessions ORDER BY COALESCE(last_activity_at, 0) DESC LIMIT 1",
                        [],
                        |r| r.get::<_, String>(0),
                    )
                    .ok()
            });
            let live_ctx = target_cid.as_deref().and_then(|cid| {
                let eps = agy_rpc::discover_default_endpoints();
                agy_rpc::LsClient::connect_first_alive(&eps)
                    .and_then(|c| c.get_context_breakdown(cid).ok().flatten())
            });
            let rep = agy_sidecar::build_skills_and_tools_report(
                None,
                live_ctx,
                stats.non_checkpoint_turns,
            );
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                if let Some(ctx) = &rep.context {
                    let max_s = ctx
                        .max_context_tokens
                        .map(|m| format!(" / {}", agy_analytics::export::fmt_num(m)))
                        .unwrap_or_default();
                    println!(
                        "Context ({}): {}{max_s} tokens",
                        ctx.cascade_id.chars().take(8).collect::<String>(),
                        agy_analytics::export::fmt_num(ctx.total_tokens)
                    );
                    for g in &ctx.groups {
                        println!(
                            "  {:<18} {:>8}",
                            g.name,
                            agy_analytics::export::fmt_num(g.tokens)
                        );
                    }
                    println!();
                } else {
                    println!(
                        "Context: live Language Server unavailable (showing disk skill estimates)\n"
                    );
                }
                println!(
                    "Skills ({} installed, {} tokens/turn {}):",
                    rep.skills.len(),
                    agy_analytics::export::fmt_num(rep.skills_total_est),
                    if rep.skills_observed_total.is_some() {
                        "observed total"
                    } else {
                        "estimated"
                    }
                );
                for s in rep.skills.iter().take(15) {
                    let src = s.plugin_name.as_deref().unwrap_or(s.source.as_str());
                    println!(
                        "  {:<32} [{:<16}] {:>6}/turn  {:>8} all-sess  {:>6} full",
                        s.name,
                        src,
                        agy_analytics::export::fmt_num(s.prompt_tokens_est),
                        agy_analytics::export::fmt_num(s.all_sessions_tokens_est),
                        agy_analytics::export::fmt_num(s.full_tokens_est),
                    );
                }
                if !rep.mcp_servers.is_empty() {
                    println!("\nMCP Servers:");
                    for m in &rep.mcp_servers {
                        println!(
                            "  {:<28} {:>2} tools  {:>7} tok",
                            m.server,
                            m.tool_count,
                            agy_analytics::export::fmt_num(m.schema_tokens)
                        );
                    }
                }
                if !rep.tools.is_empty() {
                    println!("\nTop Tools:");
                    for t in rep.tools.iter().take(12) {
                        println!(
                            "  {:<48} {:>7} tok",
                            t.name,
                            agy_analytics::export::fmt_num(t.tokens)
                        );
                    }
                }
            }
        }
        Command::Serve { .. }
        | Command::Mcp
        | Command::InstallPlugin { .. }
        | Command::Update { .. } => {
            unreachable!("handled before synchronous collector sync")
        }
    }

    Ok(())
}

fn print_tree(node: &agy_analytics::SubagentTreeNode, depth: usize) {
    let indent = "  ".repeat(depth);
    let short: String = node.conversation_id.chars().take(8).collect();
    let role = node.agent_name.as_deref().unwrap_or("root");
    println!(
        "{indent}- {short} [{role}] direct={} subtree={} turns={} {}",
        agy_analytics::export::fmt_num(node.direct_tokens),
        agy_analytics::export::fmt_num(node.subtree_tokens),
        node.direct_turns,
        node.title.as_deref().unwrap_or("(untitled)")
    );
    for child in &node.children {
        print_tree(child, depth + 1);
    }
}
