use std::collections::{HashMap, HashSet};
use std::io::{self, IsTerminal};
use std::path::Path;
use std::time::{Duration, Instant};

use agy_analytics::export::fmt_num;
use agy_analytics::{
    BucketForecast, CalendarHeatmap, ForecastStatus, HeatmapMetric, HourOfDayHeatmap, KpiSummary,
    ModelBreakdownRow, QuantizeMode, QueryFilter, SessionSummaryRow, Tip, compute_all_forecasts,
    compute_calendar_heatmap, compute_hour_of_day_heatmap, compute_kpi_summary,
    compute_model_breakdown, compute_subagent_trees, compute_tips, compute_top_sessions,
    dismiss_tip, render_quota_bar,
};
use agy_collect::Collector;
use agy_core::{QuotaSnapshotRecord, redact_sensitive};
use agy_rpc::{BestAccountRec, rank_best_accounts};
use agy_store::{ObserverStore, StoreSummary};
use anyhow::Result;
use chrono::{Datelike, Duration as ChronoDuration, Local, NaiveDate, Utc};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::{CrosstermBackend, TestBackend};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Padding, Paragraph, Row, Table, TableState, Tabs, Wrap,
};
use ratatui::{Frame, Terminal};

use crate::quota_cmds;

const TAB_TITLES: [&str; 5] = ["1 Overview", "2 Quota", "3 Models", "4 Sessions", "5 Tips"];
const MAX_EXPIRED_TRIGGERS: usize = 256;
const QUOTA_LOOKBACK_DAYS: i64 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeriodFilter {
    All,
    Today,
    Days7,
    Days14,
    Days30,
}

impl PeriodFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Today => "Today",
            Self::Days7 => "7d",
            Self::Days14 => "14d",
            Self::Days30 => "30d",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Today,
            Self::Today => Self::Days7,
            Self::Days7 => Self::Days14,
            Self::Days14 => Self::Days30,
            Self::Days30 => Self::All,
        }
    }

    pub fn to_query_filter(self, today: NaiveDate) -> QueryFilter {
        match self {
            Self::All => QueryFilter::default(),
            Self::Today => {
                let d = today.format("%Y-%m-%d").to_string();
                QueryFilter::from_dates(Some(&d), Some(&d), None, None).unwrap_or_default()
            }
            Self::Days7 => {
                let s = (today - ChronoDuration::days(6))
                    .format("%Y-%m-%d")
                    .to_string();
                QueryFilter::from_dates(Some(&s), None, None, None).unwrap_or_default()
            }
            Self::Days14 => {
                let s = (today - ChronoDuration::days(13))
                    .format("%Y-%m-%d")
                    .to_string();
                QueryFilter::from_dates(Some(&s), None, None, None).unwrap_or_default()
            }
            Self::Days30 => {
                let s = (today - ChronoDuration::days(29))
                    .format("%Y-%m-%d")
                    .to_string();
                QueryFilter::from_dates(Some(&s), None, None, None).unwrap_or_default()
            }
        }
    }
}

pub fn next_metric(m: HeatmapMetric) -> HeatmapMetric {
    match m {
        HeatmapMetric::Total => HeatmapMetric::NewInput,
        HeatmapMetric::NewInput => HeatmapMetric::CacheRead,
        HeatmapMetric::CacheRead => HeatmapMetric::Output,
        HeatmapMetric::Output => HeatmapMetric::Thinking,
        HeatmapMetric::Thinking => HeatmapMetric::CacheEfficiency,
        HeatmapMetric::CacheEfficiency => HeatmapMetric::Sessions,
        HeatmapMetric::Sessions => HeatmapMetric::Total,
    }
}

#[derive(Debug, Clone)]
pub struct TuiConfig {
    pub once: bool,
    pub mono: bool,
    pub refresh_secs: u64,
    pub initial_period: PeriodFilter,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            once: false,
            mono: false,
            refresh_secs: 60,
            initial_period: PeriodFilter::All,
        }
    }
}

/// Native terminal ANSI palette (zero hardcoded RGB or neon colors).
/// When `mono` is true, emits no colors and switches glyphs to plain ASCII.
#[derive(Debug, Clone, Copy)]
pub struct TuiPalette {
    pub mono: bool,
}

impl TuiPalette {
    pub fn fg(self) -> Color {
        Color::Reset
    }

    pub fn muted(self) -> Color {
        if self.mono {
            Color::Reset
        } else {
            Color::DarkGray
        }
    }

    pub fn accent(self) -> Color {
        if self.mono { Color::Reset } else { Color::Cyan }
    }

    pub fn ok(self) -> Color {
        if self.mono {
            Color::Reset
        } else {
            Color::Green
        }
    }

    pub fn ok_bright(self) -> Color {
        if self.mono {
            Color::Reset
        } else {
            Color::LightGreen
        }
    }

    pub fn warn(self) -> Color {
        if self.mono {
            Color::Reset
        } else {
            Color::Yellow
        }
    }

    pub fn danger(self) -> Color {
        if self.mono { Color::Reset } else { Color::Red }
    }

    pub fn heat_level_style(self, level: u8) -> Style {
        if self.mono {
            return Style::default();
        }
        // Single calm hue (GitHub-style 4-step green ramp on neutral empty tile).
        match level {
            0 => Style::default().fg(Color::Indexed(238)),
            1 => Style::default().fg(Color::Indexed(22)),
            2 => Style::default().fg(Color::Indexed(28)),
            3 => Style::default().fg(Color::Indexed(35)),
            _ => Style::default().fg(Color::Indexed(41)),
        }
    }

    pub fn heat_glyph(self, level: u8) -> &'static str {
        if self.mono {
            match level {
                0 => ".",
                1 => "-",
                2 => "=",
                3 => "+",
                _ => "#",
            }
        } else {
            // Crisp centered square cell: even padding on all 4 sides, never fuses vertically.
            "■"
        }
    }

    pub fn panel<'a>(self, title: impl Into<String>) -> Block<'a> {
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .padding(Padding::horizontal(1))
            .title(title.into())
            .border_style(Style::default().fg(self.muted()))
    }

    pub fn status_style(self, status: ForecastStatus) -> Style {
        match status {
            ForecastStatus::OnTrack => Style::default().fg(self.ok()),
            ForecastStatus::Tight => Style::default().fg(self.warn()),
            ForecastStatus::WillRunOut => Style::default()
                .fg(self.danger())
                .add_modifier(Modifier::BOLD),
            ForecastStatus::Collecting | ForecastStatus::Disabled => {
                Style::default().fg(self.muted())
            }
        }
    }

    pub fn quota_bar(self, remaining_fraction: f64, width: usize) -> String {
        if self.mono {
            let clamped = remaining_fraction.clamp(0.0, 1.0);
            let filled = (clamped * width as f64).round() as usize;
            let empty = width.saturating_sub(filled);
            format!("[{}{}]", "#".repeat(filled), "-".repeat(empty))
        } else {
            render_quota_bar(remaining_fraction, width)
        }
    }
}

#[derive(Debug, Clone)]
pub struct AccountForecastGroup {
    pub account_label: String,
    pub tier_badge: String,
    pub forecasts: Vec<BucketForecast>,
}

/// Memoized TUI state: idle frames read zero SQLite rows.
pub struct AppState {
    pub tab: usize,
    pub period: PeriodFilter,
    pub metric: HeatmapMetric,
    pub palette: TuiPalette,
    pub selected_model: usize,
    pub selected_session: usize,
    pub selected_tip: usize,
    pub search_mode: bool,
    pub search_query: String,
    pub show_help: bool,

    pub kpi: KpiSummary,
    pub calendar: Option<CalendarHeatmap>,
    pub hour_matrix: Option<HourOfDayHeatmap>,
    pub models: Vec<ModelBreakdownRow>,
    pub sessions: Vec<SessionSummaryRow>,
    pub subagent_node_count: usize,
    pub account_forecasts: Vec<AccountForecastGroup>,
    pub best_accounts: Vec<BestAccountRec>,
    pub tips: Vec<Tip>,
    pub store_stats: Option<StoreSummary>,
    pub unknown_enum_turns: i64,
    pub unknown_enum_distinct: i64,
    pub db_path_display: String,
    pub db_bytes: u64,

    pub last_sync_ms: Option<i64>,
    pub ls_status_label: String,
    pub status_msg: Option<String>,
    pub expired_triggered: HashSet<String>,
}

impl AppState {
    pub fn new(cfg: &TuiConfig, db_path: &Path) -> Self {
        let db_bytes = std::fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);
        Self {
            tab: 0,
            period: cfg.initial_period,
            metric: HeatmapMetric::Total,
            palette: TuiPalette { mono: cfg.mono },
            selected_model: 0,
            selected_session: 0,
            selected_tip: 0,
            search_mode: false,
            search_query: String::new(),
            show_help: false,

            kpi: KpiSummary::default(),
            calendar: None,
            hour_matrix: None,
            models: Vec::new(),
            sessions: Vec::new(),
            subagent_node_count: 0,
            account_forecasts: Vec::new(),
            best_accounts: Vec::new(),
            tips: Vec::new(),
            store_stats: None,
            unknown_enum_turns: 0,
            unknown_enum_distinct: 0,
            db_path_display: redact_sensitive(&db_path.to_string_lossy()),
            db_bytes,

            last_sync_ms: None,
            ls_status_label: "cached".to_string(),
            status_msg: None,
            expired_triggered: HashSet::new(),
        }
    }

    pub fn reload(&mut self, store: &ObserverStore) -> Result<()> {
        let today = Local::now().date_naive();
        let now_ms = Utc::now().timestamp_millis();
        let filter = self.period.to_query_filter(today);

        self.kpi = compute_kpi_summary(store, &filter, None)?;
        self.calendar = Some(compute_calendar_heatmap(
            store,
            52,
            self.metric,
            QuantizeMode::Quartiles,
            today,
        )?);
        self.hour_matrix = Some(compute_hour_of_day_heatmap(store, 12)?);
        self.models = compute_model_breakdown(store, &filter, None)?;

        let all_sessions = compute_top_sessions(store, &filter, 100)?;
        if self.search_query.trim().is_empty() {
            self.sessions = all_sessions;
        } else {
            match store.search_sessions_fts(self.search_query.trim(), 100) {
                Ok(ids) => {
                    let allowed: HashSet<String> = ids.into_iter().collect();
                    self.sessions = all_sessions
                        .into_iter()
                        .filter(|s| allowed.contains(&s.conversation_id))
                        .collect();
                }
                Err(e) => {
                    self.status_msg = Some(format!("Search syntax error: {e}"));
                    self.sessions = Vec::new();
                }
            }
        }

        let trees = compute_subagent_trees(store).unwrap_or_default();
        self.subagent_node_count = trees.iter().map(count_tree_nodes).sum();

        // Quota forecasts across all cached accounts (8-day window).
        let since_8d = now_ms - QUOTA_LOOKBACK_DAYS * 24 * 3_600_000;
        let all_snaps = store
            .load_quota_snapshots(None, Some(since_8d))
            .unwrap_or_default();
        let mut by_acct: HashMap<String, Vec<QuotaSnapshotRecord>> = HashMap::new();
        for s in all_snaps {
            by_acct.entry(s.account_label.clone()).or_default().push(s);
        }
        let mut acct_entries: Vec<_> = by_acct.into_iter().collect();
        acct_entries.sort_by(|a, b| a.0.cmp(&b.0));

        self.account_forecasts = acct_entries
            .into_iter()
            .map(|(acct, snaps)| {
                let tier = snaps
                    .iter()
                    .rev()
                    .find_map(|s| s.tier_name.as_deref())
                    .unwrap_or("");
                let mult = snaps
                    .iter()
                    .rev()
                    .find_map(|s| s.tier_multiplier.as_deref())
                    .unwrap_or("");
                let tier_badge = match (tier.is_empty(), mult.is_empty()) {
                    (false, false) => format!("{tier} {mult}"),
                    (false, true) => tier.to_string(),
                    _ => String::new(),
                };
                let forecasts = compute_all_forecasts(&snaps, now_ms, 0.10);
                AccountForecastGroup {
                    account_label: acct,
                    tier_badge,
                    forecasts,
                }
            })
            .collect();

        let latest_all = store.latest_quota_batch(None).unwrap_or_default();
        let mut latest_by_acct: HashMap<String, Vec<QuotaSnapshotRecord>> = HashMap::new();
        for s in latest_all {
            latest_by_acct
                .entry(s.account_label.clone())
                .or_default()
                .push(s);
        }
        self.best_accounts = if latest_by_acct.len() > 1 {
            rank_best_accounts(&latest_by_acct)
        } else {
            Vec::new()
        };

        self.tips = compute_tips(store, 14).unwrap_or_default();
        self.store_stats = store.summary_stats().ok();
        self.unknown_enum_turns = store
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM turns WHERE is_checkpoint = 0 AND model_canonical LIKE 'unknown-model-%'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        self.unknown_enum_distinct = store
            .connection()
            .query_row(
                "SELECT COUNT(DISTINCT model_enum) FROM turns WHERE is_checkpoint = 0 AND model_canonical LIKE 'unknown-model-%'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);

        self.clamp_selections();
        Ok(())
    }

    pub fn clamp_selections(&mut self) {
        self.selected_model = if self.models.is_empty() {
            0
        } else {
            self.selected_model.min(self.models.len() - 1)
        };
        self.selected_session = if self.sessions.is_empty() {
            0
        } else {
            self.selected_session.min(self.sessions.len() - 1)
        };
        self.selected_tip = if self.tips.is_empty() {
            0
        } else {
            self.selected_tip.min(self.tips.len() - 1)
        };
    }

    /// Checks whether any non-full bucket has crossed its `reset_time_ms` and has not
    /// already triggered an automatic re-poll.
    pub fn should_auto_repoll_expired(&mut self, now_ms: i64) -> bool {
        let mut triggered = false;
        for grp in &self.account_forecasts {
            for f in &grp.forecasts {
                if f.disabled {
                    continue;
                }
                let Some(rem) = f.remaining_fraction else {
                    continue;
                };
                let Some(rt) = f.reset_time_ms else {
                    continue;
                };
                if rem < 0.995 && rt <= now_ms {
                    let key = format!("{}:{}:{rt}", grp.account_label, f.bucket_id);
                    if !self.expired_triggered.contains(&key) {
                        if self.expired_triggered.len() >= MAX_EXPIRED_TRIGGERS {
                            self.expired_triggered.clear();
                        }
                        self.expired_triggered.insert(key);
                        triggered = true;
                    }
                }
            }
        }
        triggered
    }
}

fn count_tree_nodes(node: &agy_analytics::SubagentTreeNode) -> usize {
    1 + node.children.iter().map(count_tree_nodes).sum::<usize>()
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<(Self, Terminal<CrosstermBackend<io::Stdout>>)> {
        enable_raw_mode()?;
        let guard = Self;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend)?;
        Ok((guard, terminal))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

pub fn run_tui(store: &mut ObserverStore, db_path: &Path, cfg: TuiConfig) -> Result<()> {
    let mut app = AppState::new(&cfg, db_path);

    if cfg.once {
        let (cols, rows) = if io::stdout().is_terminal() {
            crossterm::terminal::size().unwrap_or((120, 34))
        } else {
            (120, 34)
        };
        let w = cols.max(80);
        let h = rows.max(24);
        app.last_sync_ms = Some(Utc::now().timestamp_millis());
        app.reload(store)?;
        let out = render_once_text(&app, w, h, Utc::now().timestamp_millis())?;
        print!("{out}");
        return Ok(());
    }

    if !io::stdout().is_terminal() {
        anyhow::bail!("stdin/stdout is not a terminal; pass --once for non-interactive output");
    }

    let (_guard, mut terminal) = TerminalGuard::enter()?;

    // Initial quota/status load without blocking if already cached.
    app.last_sync_ms = Some(Utc::now().timestamp_millis());
    app.reload(store)?;

    let refresh_interval = Duration::from_secs(cfg.refresh_secs.max(5));
    let mut last_refresh = Instant::now();
    let mut last_tick = Instant::now();
    let mut dirty = true;

    loop {
        let now_ms = Utc::now().timestamp_millis();

        if app.should_auto_repoll_expired(now_ms) {
            do_refresh(store, db_path, &mut app, false);
            last_refresh = Instant::now();
            dirty = true;
        }

        if dirty || last_tick.elapsed() >= Duration::from_secs(1) {
            terminal.draw(|frame| draw(frame, &app, now_ms))?;
            dirty = false;
            last_tick = Instant::now();
        }

        if event::poll(Duration::from_millis(250))?
            && let Event::Key(key) = event::read()?
        {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            if key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C'))
            {
                break;
            }

            if app.show_help {
                if matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter
                ) {
                    app.show_help = false;
                    dirty = true;
                }
                continue;
            }

            if app.search_mode {
                match key.code {
                    KeyCode::Esc => {
                        app.search_mode = false;
                        app.search_query.clear();
                        app.status_msg = None;
                        let _ = app.reload(store);
                        dirty = true;
                    }
                    KeyCode::Enter => {
                        app.search_mode = false;
                        app.status_msg = None;
                        let _ = app.reload(store);
                        dirty = true;
                    }
                    KeyCode::Backspace => {
                        app.search_query.pop();
                        let _ = app.reload(store);
                        dirty = true;
                    }
                    KeyCode::Char(c) => {
                        app.search_query.push(c);
                        dirty = true;
                    }
                    _ => {}
                }
                continue;
            }

            match key.code {
                KeyCode::Char('q') => break,
                KeyCode::Char('?') => {
                    app.show_help = true;
                    dirty = true;
                }
                KeyCode::Char('1') => {
                    app.tab = 0;
                    dirty = true;
                }
                KeyCode::Char('2') => {
                    app.tab = 1;
                    dirty = true;
                }
                KeyCode::Char('3') => {
                    app.tab = 2;
                    dirty = true;
                }
                KeyCode::Char('4') => {
                    app.tab = 3;
                    dirty = true;
                }
                KeyCode::Char('5') => {
                    app.tab = 4;
                    dirty = true;
                }
                KeyCode::Tab | KeyCode::Right => {
                    app.tab = (app.tab + 1) % TAB_TITLES.len();
                    dirty = true;
                }
                KeyCode::BackTab | KeyCode::Left => {
                    app.tab = (app.tab + TAB_TITLES.len() - 1) % TAB_TITLES.len();
                    dirty = true;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    move_selection(&mut app, -1);
                    dirty = true;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    move_selection(&mut app, 1);
                    dirty = true;
                }
                KeyCode::Char('p') => {
                    app.period = app.period.next();
                    app.status_msg = Some(format!("Period: {}", app.period.label()));
                    let _ = app.reload(store);
                    dirty = true;
                }
                KeyCode::Char('m') => {
                    app.metric = next_metric(app.metric);
                    app.status_msg = Some(format!("Heatmap metric: {}", app.metric.label()));
                    let _ = app.reload(store);
                    dirty = true;
                }
                KeyCode::Char('/') => {
                    app.tab = 3;
                    app.search_mode = true;
                    app.status_msg = None;
                    dirty = true;
                }
                KeyCode::Esc => {
                    if !app.search_query.is_empty() {
                        app.search_query.clear();
                        let _ = app.reload(store);
                        dirty = true;
                    }
                }
                KeyCode::Char('d') => {
                    if app.tab == 4
                        && let Some(tip) = app.tips.get(app.selected_tip)
                    {
                        let key_s = tip.key.clone();
                        if let Err(e) = dismiss_tip(store, &key_s) {
                            app.status_msg = Some(format!("Dismiss failed: {e}"));
                        } else {
                            app.status_msg = Some(format!("Dismissed '{key_s}' for 14d"));
                            let _ = app.reload(store);
                        }
                        dirty = true;
                    }
                }
                KeyCode::Char('r') => {
                    do_refresh(store, db_path, &mut app, true);
                    last_refresh = Instant::now();
                    dirty = true;
                }
                _ => {}
            }
        }

        if last_refresh.elapsed() >= refresh_interval {
            do_refresh(store, db_path, &mut app, false);
            last_refresh = Instant::now();
            dirty = true;
        }
    }

    drop(terminal);
    Ok(())
}

fn do_refresh(
    store: &mut ObserverStore,
    db_path: &Path,
    app: &mut AppState,
    force_quota_refresh: bool,
) {
    let collector = Collector::from_default_env(false);
    let sync_res = collector.sync_all(store);
    let (_note, _notice, badge) = quota_cmds::poll_quota_once(store, force_quota_refresh, false);
    app.ls_status_label = badge;
    app.last_sync_ms = Some(Utc::now().timestamp_millis());
    app.db_bytes = std::fs::metadata(db_path)
        .map(|m| m.len())
        .unwrap_or(app.db_bytes);
    match (sync_res, app.reload(store)) {
        (Ok(sr), Ok(())) => {
            app.status_msg = Some(format!(
                "Synced {} ms (db+{} tr+{})",
                sr.elapsed_ms, sr.conv_dbs_indexed, sr.transcripts_indexed
            ));
        }
        (Err(e), _) | (_, Err(e)) => {
            app.status_msg = Some(format!(
                "Refresh error: {}",
                redact_sensitive(&e.to_string())
            ));
        }
    }
}

fn move_selection(app: &mut AppState, delta: isize) {
    match app.tab {
        2 => {
            if !app.models.is_empty() {
                app.selected_model = (app.selected_model as isize + delta)
                    .clamp(0, (app.models.len() - 1) as isize)
                    as usize;
            }
        }
        3 => {
            if !app.sessions.is_empty() {
                app.selected_session = (app.selected_session as isize + delta)
                    .clamp(0, (app.sessions.len() - 1) as isize)
                    as usize;
            }
        }
        4 if !app.tips.is_empty() => {
            app.selected_tip = (app.selected_tip as isize + delta)
                .clamp(0, (app.tips.len() - 1) as isize) as usize;
        }
        _ => {}
    }
}

/// Renders one snapshot into an offscreen `TestBackend` and returns plain text lines.
pub fn render_once_text(app: &AppState, width: u16, height: u16, now_ms: i64) -> Result<String> {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| draw(frame, app, now_ms))?;
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        let mut line = String::with_capacity(width as usize);
        for x in 0..width {
            line.push_str(buf[(x, y)].symbol());
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    Ok(out)
}

pub fn draw(frame: &mut Frame, app: &AppState, now_ms: i64) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(1),
        ])
        .split(area);

    draw_header(frame, app, chunks[0]);
    match app.tab {
        0 => draw_overview(frame, app, chunks[1]),
        1 => draw_quota(frame, app, chunks[1], now_ms),
        2 => draw_models(frame, app, chunks[1]),
        3 => draw_sessions(frame, app, chunks[1]),
        _ => draw_tips(frame, app, chunks[1]),
    }
    draw_footer(frame, app, chunks[2]);

    if app.show_help {
        draw_help_modal(frame, app, area);
    }
}

fn draw_header(frame: &mut Frame, app: &AppState, area: Rect) {
    let p = app.palette;
    let clock = Local::now().format("%H:%M:%S").to_string();
    let right_meta = if area.width < 96 {
        format!(" {} {} ", app.period.label(), clock)
    } else {
        format!(
            " [{}]  {}  {} ",
            app.period.label(),
            app.ls_status_label,
            clock
        )
    };
    let meta_w = (right_meta.len() as u16 + 2).min(area.width / 2);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(20), Constraint::Length(meta_w)])
        .split(area);

    let titles: Vec<Line> = TAB_TITLES
        .iter()
        .map(|t| Line::from(Span::raw(*t)))
        .collect();
    let tabs = Tabs::new(titles)
        .select(app.tab)
        .padding(" ", " ")
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .title(" AGY Observer ")
                .border_style(Style::default().fg(p.muted())),
        )
        .style(Style::default().fg(p.muted()))
        .highlight_style(
            Style::default()
                .fg(p.fg())
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )
        .divider("·");
    frame.render_widget(tabs, cols[0]);

    let meta = Paragraph::new(Line::from(Span::styled(
        right_meta,
        Style::default().fg(p.muted()),
    )))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(p.muted())),
    );
    frame.render_widget(meta, cols[1]);
}

fn draw_overview(frame: &mut Frame, app: &AppState, area: Rect) {
    let kpi_h = 6u16;
    let hm_h = if area.height >= 26 {
        11u16
    } else if area.height >= 24 {
        10u16
    } else {
        9u16
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(kpi_h),
            Constraint::Length(hm_h),
            Constraint::Min(4),
        ])
        .split(area);

    draw_kpi_cards(frame, app, chunks[0]);
    draw_calendar_panel(frame, app, chunks[1]);
    draw_top_models_compact(frame, app, chunks[2]);
}

fn draw_kpi_cards(frame: &mut Frame, app: &AppState, area: Rect) {
    let p = app.palette;
    let k = &app.kpi;
    let cache_txt = k
        .cache_hit_pct
        .map_or("N/A".to_string(), |c| format!("{c:.1}%"));
    let streak_txt = format!(
        "{}d / best {}d",
        k.current_streak_days, k.longest_streak_days
    );
    let fav_txt = k.favorite_model.as_deref().unwrap_or("—");
    let third_w = (area.width / 3).saturating_sub(4) as usize;
    let streak_val = if third_w > streak_txt.len() + 6 {
        format!(
            "{streak_txt} · {}",
            truncate_str(fav_txt, third_w - streak_txt.len() - 3)
        )
    } else {
        streak_txt
    };

    let cards: [[(&str, String); 3]; 2] = [
        [
            ("Total Tokens", fmt_num(k.totals.total_tokens())),
            (
                "Input / Cache",
                format!(
                    "{} / {}",
                    fmt_num(k.totals.new_input_tokens),
                    fmt_num(k.totals.cache_read_tokens)
                ),
            ),
            (
                "Output / Think",
                format!(
                    "{} / {}",
                    fmt_num(k.totals.total_output_tokens),
                    fmt_num(k.totals.thinking_tokens)
                ),
            ),
        ],
        [
            (
                "Sessions / Turns",
                format!("{} / {}", fmt_num(k.sessions), fmt_num(k.turns)),
            ),
            ("Cache Hit Rate", cache_txt),
            ("Streak / Top", streak_val),
        ],
    ];

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Length(3)])
        .split(area);

    for (r_idx, row_cards) in cards.iter().enumerate() {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Ratio(1, 3),
                Constraint::Ratio(1, 3),
                Constraint::Ratio(1, 3),
            ])
            .split(rows[r_idx]);
        for (c_idx, (label, val)) in row_cards.iter().enumerate() {
            let widget = Paragraph::new(Line::from(Span::styled(
                val.clone(),
                Style::default().fg(p.fg()).add_modifier(Modifier::BOLD),
            )))
            .block(p.panel(format!(" {label} ")));
            frame.render_widget(widget, cols[c_idx]);
        }
    }
}

fn draw_calendar_panel(frame: &mut Frame, app: &AppState, area: Rect) {
    let p = app.palette;
    let title = format!(" Activity · {} (m cycle) ", app.metric.label());
    let block = p.panel(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(hm) = &app.calendar else {
        frame.render_widget(
            Paragraph::new("No activity recorded yet.").style(Style::default().fg(p.muted())),
            inner,
        );
        return;
    };

    // Reserve 4 chars for day labels ("Mon ") and 1 char trailing breathing room.
    let usable_w = inner.width.saturating_sub(5) as usize;
    let visible_weeks = (usable_w / 2).clamp(1, hm.weeks);
    let start_col = hm.weeks.saturating_sub(visible_weeks);

    let mut lines: Vec<Line> = Vec::with_capacity(9);
    // Month header row (only if room for 8 lines: 1 month + 7 days).
    if inner.height >= 8 {
        let mut month_s = String::from("    ");
        let mut last_m = 0u32;
        let mut c = start_col;
        while c < hm.weeks {
            if let Ok(d) = NaiveDate::parse_from_str(&hm.grid[0][c].date, "%Y-%m-%d") {
                let m = d.month();
                if m != last_m && c + 2 <= hm.weeks {
                    let name = d.format("%b").to_string();
                    month_s.push_str(&name);
                    if name.len() % 2 == 1 {
                        month_s.push(' ');
                    }
                    last_m = m;
                    c += name.len().div_ceil(2);
                    continue;
                }
                last_m = m;
            }
            month_s.push_str("  ");
            c += 1;
        }
        lines.push(Line::from(Span::styled(
            month_s,
            Style::default().fg(p.muted()),
        )));
    }

    let day_labels = ["Mon", "   ", "Wed", "   ", "Fri", "   ", "Sun"];
    for (r, label) in day_labels.iter().enumerate() {
        let mut spans = vec![Span::styled(
            format!("{label} "),
            Style::default().fg(p.muted()),
        )];
        for cell in &hm.grid[r][start_col..] {
            match cell.level {
                None => spans.push(Span::raw("  ")),
                Some(lvl) => {
                    let g = p.heat_glyph(lvl);
                    spans.push(Span::styled(format!("{g} "), p.heat_level_style(lvl)));
                }
            }
        }
        lines.push(Line::from(spans));
    }

    // Quiet inline legend row when vertical space allows.
    if inner.height >= 9 {
        let mut leg = vec![Span::styled("    Less ", Style::default().fg(p.muted()))];
        for lvl in 0..=4u8 {
            let g = p.heat_glyph(lvl);
            leg.push(Span::styled(format!("{g} "), p.heat_level_style(lvl)));
        }
        leg.push(Span::styled(
            format!("More   ·   {} active days", hm.active_days),
            Style::default().fg(p.muted()),
        ));
        lines.push(Line::from(leg));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_top_models_compact(frame: &mut Frame, app: &AppState, area: Rect) {
    let p = app.palette;
    let block = p.panel(" Top Models ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if app.models.is_empty() {
        frame.render_widget(
            Paragraph::new("No model usage recorded yet.").style(Style::default().fg(p.muted())),
            inner,
        );
        return;
    }

    let header = Row::new(["Model", "Turns", "Total", "Cache %", "Share"])
        .style(Style::default().fg(p.muted()).add_modifier(Modifier::BOLD));
    let rows: Vec<Row> = app
        .models
        .iter()
        .take(5)
        .map(|m| {
            let cache_s = m
                .cache_hit_pct
                .map_or("—".to_string(), |c| format!("{c:.1}%"));
            Row::new([
                Cell::from(truncate_str(&m.model, 34)),
                Cell::from(fmt_num(m.turns)),
                Cell::from(fmt_num(m.totals.total_tokens())),
                Cell::from(cache_s),
                Cell::from(format!("{:.1}%", m.share_pct)),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Min(18),
            Constraint::Length(8),
            Constraint::Length(10),
            Constraint::Length(9),
            Constraint::Length(7),
        ],
    )
    .header(header);
    frame.render_widget(table, inner);
}

fn draw_quota(frame: &mut Frame, app: &AppState, area: Rect, now_ms: i64) {
    let p = app.palette;
    let has_best = !app.best_accounts.is_empty();
    let best_h = if has_best {
        (app.best_accounts.len() as u16 + 2).min(6)
    } else {
        0
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(best_h), Constraint::Min(6)])
        .split(area);

    if has_best {
        let lines: Vec<Line> = app
            .best_accounts
            .iter()
            .map(|r| {
                let wk_s = r
                    .weekly_pct
                    .map_or(String::new(), |w| format!(" · Wk {w:.0}%"));
                Line::from(format!(
                    " {} -> {} (eff {:.0}%{wk_s})",
                    r.group_name, r.account_label, r.effective_pct
                ))
            })
            .collect();
        let best = Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .padding(Padding::horizontal(1))
                .title(" Best Account ")
                .border_style(Style::default().fg(p.ok())),
        );
        frame.render_widget(best, chunks[0]);
    }

    let block = p.panel(" Quota Pools & Burn-Rate Forecast ");
    let inner = block.inner(chunks[1]);
    frame.render_widget(block, chunks[1]);

    if app.account_forecasts.is_empty() {
        frame.render_widget(
            Paragraph::new("No quota snapshots yet. Press 'r' to poll Language Server or agy CLI.")
                .style(Style::default().fg(p.muted())),
            inner,
        );
        return;
    }

    let bar_w = if inner.width >= 110 { 16 } else { 10 };
    let mut lines: Vec<Line> = Vec::new();
    for grp in &app.account_forecasts {
        let hdr = if grp.tier_badge.is_empty() {
            format!("[{}]", grp.account_label)
        } else {
            format!("[{} · {}]", grp.account_label, grp.tier_badge)
        };
        lines.push(Line::from(Span::styled(
            hdr,
            Style::default().fg(p.accent()).add_modifier(Modifier::BOLD),
        )));

        for f in &grp.forecasts {
            if f.disabled {
                lines.push(Line::from(vec![
                    Span::raw(format!("  {:<28} ", truncate_str(&f.display_label, 28))),
                    Span::styled("[DISABLED]", Style::default().fg(p.muted())),
                ]));
                continue;
            }
            let frac = f.remaining_fraction.unwrap_or(0.0);
            let bar = p.quota_bar(frac, bar_w);
            let reset_txt = f
                .reset_time_ms
                .map(|rt| quota_cmds::format_countdown(rt - now_ms))
                .unwrap_or_else(|| "N/A".to_string());
            let rate_txt = f
                .rate_per_hour
                .map(|r| format!("{:.1}%/h", r * 100.0))
                .unwrap_or_default();
            let eta_txt = match (f.status, f.empty_at_ms) {
                (ForecastStatus::WillRunOut, Some(eta)) => {
                    format!(" empty {}", quota_cmds::format_countdown(eta - now_ms))
                }
                _ if !rate_txt.is_empty() => format!(" {rate_txt}"),
                _ => String::new(),
            };
            let bar_color = if frac < 0.15 {
                p.danger()
            } else if frac < 0.35 {
                p.warn()
            } else {
                p.ok_bright()
            };

            lines.push(Line::from(vec![
                Span::raw(format!("  {:<28} ", truncate_str(&f.display_label, 28))),
                Span::styled(bar, Style::default().fg(bar_color)),
                Span::raw(format!(" {:>5.1}%  rst {:<8} ", frac * 100.0, reset_txt)),
                Span::styled(
                    format!("[{}{eta_txt}]", f.status.as_str()),
                    p.status_style(f.status),
                ),
            ]));
        }
        lines.push(Line::from(""));
    }

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn draw_models(frame: &mut Frame, app: &AppState, area: Rect) {
    let p = app.palette;
    let block = p.panel(format!(" Models ({}) ", app.models.len()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if app.models.is_empty() {
        frame.render_widget(
            Paragraph::new("No model records found.").style(Style::default().fg(p.muted())),
            inner,
        );
        return;
    }

    let header = Row::new([
        "Model", "Sess", "Turns", "Input", "Cache", "Output", "Think", "Hit%", "Share",
    ])
    .style(Style::default().fg(p.muted()).add_modifier(Modifier::BOLD));

    let rows: Vec<Row> = app
        .models
        .iter()
        .map(|m| {
            let hit = m
                .cache_hit_pct
                .map_or("—".to_string(), |c| format!("{c:.1}%"));
            Row::new([
                Cell::from(m.model.clone()),
                Cell::from(fmt_num(m.sessions)),
                Cell::from(fmt_num(m.turns)),
                Cell::from(fmt_num(m.totals.new_input_tokens)),
                Cell::from(fmt_num(m.totals.cache_read_tokens)),
                Cell::from(fmt_num(m.totals.total_output_tokens)),
                Cell::from(fmt_num(m.totals.thinking_tokens)),
                Cell::from(hit),
                Cell::from(format!("{:.1}%", m.share_pct)),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Min(18),
            Constraint::Length(6),
            Constraint::Length(7),
            Constraint::Length(8),
            Constraint::Length(9),
            Constraint::Length(8),
            Constraint::Length(8),
            Constraint::Length(6),
            Constraint::Length(6),
        ],
    )
    .header(header)
    .row_highlight_style(Style::default().add_modifier(Modifier::REVERSED));

    let mut state = TableState::default().with_selected(Some(app.selected_model));
    frame.render_stateful_widget(table, inner, &mut state);
}

fn draw_sessions(frame: &mut Frame, app: &AppState, area: Rect) {
    let p = app.palette;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(6)])
        .split(area);

    let search_title = if app.search_mode {
        " FTS5 Search (Enter apply · Esc clear) "
    } else {
        " FTS5 Search (/ to edit · Esc clear) "
    };
    let search_border = if app.search_mode {
        p.accent()
    } else {
        p.muted()
    };
    let search_text = if app.search_query.is_empty() && !app.search_mode {
        Span::styled(
            format!("All sessions · {} subagent nodes", app.subagent_node_count),
            Style::default().fg(p.muted()),
        )
    } else {
        Span::raw(format!(
            "{}{}",
            app.search_query,
            if app.search_mode { "_" } else { "" }
        ))
    };
    frame.render_widget(
        Paragraph::new(Line::from(search_text)).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .padding(Padding::horizontal(1))
                .title(search_title)
                .border_style(Style::default().fg(search_border)),
        ),
        chunks[0],
    );

    let block = p.panel(format!(
        " Sessions ({}) · Subagent nodes: {} ",
        app.sessions.len(),
        app.subagent_node_count
    ));
    let inner = block.inner(chunks[1]);
    frame.render_widget(block, chunks[1]);

    if app.sessions.is_empty() {
        frame.render_widget(
            Paragraph::new("No matching sessions.").style(Style::default().fg(p.muted())),
            inner,
        );
        return;
    }

    let header = Row::new(["ID", "Title", "Model", "Turns", "Total", "Hit%"])
        .style(Style::default().fg(p.muted()).add_modifier(Modifier::BOLD));
    let rows: Vec<Row> = app
        .sessions
        .iter()
        .map(|s| {
            let id_short: String = s.conversation_id.chars().take(8).collect();
            let title = s.title.as_deref().unwrap_or("(untitled)");
            let model = s.dominant_model.as_deref().unwrap_or("—");
            let hit = s
                .cache_hit_pct
                .map_or("—".to_string(), |c| format!("{c:.1}%"));
            Row::new([
                Cell::from(id_short),
                Cell::from(truncate_str(title, 34)),
                Cell::from(truncate_str(model, 22)),
                Cell::from(fmt_num(s.turns)),
                Cell::from(fmt_num(s.totals.total_tokens())),
                Cell::from(hit),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(9),
            Constraint::Min(16),
            Constraint::Length(22),
            Constraint::Length(7),
            Constraint::Length(9),
            Constraint::Length(6),
        ],
    )
    .header(header)
    .row_highlight_style(Style::default().add_modifier(Modifier::REVERSED));

    let mut state = TableState::default().with_selected(Some(app.selected_session));
    frame.render_stateful_widget(table, inner, &mut state);
}

fn draw_tips(frame: &mut Frame, app: &AppState, area: Rect) {
    let p = app.palette;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(6), Constraint::Length(6)])
        .split(area);

    let block = p.panel(format!(
        " Optimization Tips ({}) · d dismiss 14d ",
        app.tips.len()
    ));
    let inner = block.inner(chunks[0]);
    frame.render_widget(block, chunks[0]);

    if app.tips.is_empty() {
        frame.render_widget(
            Paragraph::new("No active optimization tips.").style(Style::default().fg(p.muted())),
            inner,
        );
    } else {
        let mut lines: Vec<Line> = Vec::new();
        for (idx, t) in app.tips.iter().enumerate() {
            let selected = idx == app.selected_tip;
            let prefix = if selected { "> " } else { "  " };
            let sev_style = match t.severity.as_str() {
                "warn" => Style::default().fg(p.warn()),
                "error" => Style::default().fg(p.danger()),
                _ => Style::default().fg(p.accent()),
            };
            let title_style = if selected {
                Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
            } else {
                Style::default().fg(p.fg()).add_modifier(Modifier::BOLD)
            };
            lines.push(Line::from(vec![
                Span::raw(prefix),
                Span::styled(format!("[{}] ", t.severity.to_uppercase()), sev_style),
                Span::styled(t.title.clone(), title_style),
            ]));
            lines.push(Line::from(Span::styled(
                format!("    {}", t.detail),
                Style::default().fg(p.muted()),
            )));
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    }

    let stats_line = if let Some(st) = &app.store_stats {
        format!(
            "Store: {} sessions · {} turns · {} checkpoints · {} unknown enums ({} turns)",
            st.sessions_count,
            st.non_checkpoint_turns,
            st.checkpoints_count,
            app.unknown_enum_distinct,
            app.unknown_enum_turns
        )
    } else {
        "Store stats unavailable".to_string()
    };
    let db_line = format!("DB: {} ({} bytes)", app.db_path_display, app.db_bytes);
    let ls_line = format!(
        "LS/Source: {} · Last sync: {}",
        app.ls_status_label,
        app.last_sync_ms
            .map(|ms| format!(
                "{}s ago",
                ((Utc::now().timestamp_millis() - ms) / 1000).max(0)
            ))
            .unwrap_or_else(|| "never".to_string())
    );
    let sys = Paragraph::new(vec![
        Line::from(stats_line),
        Line::from(db_line),
        Line::from(ls_line),
    ])
    .block(p.panel(" Collector & System Status "));
    frame.render_widget(sys, chunks[1]);
}

fn draw_footer(frame: &mut Frame, app: &AppState, area: Rect) {
    let p = app.palette;
    let text = if let Some(msg) = &app.status_msg {
        format!(" {msg}  |  ? help  q quit")
    } else if area.width < 100 {
        " 1-5 tab · ↑↓ move · p period · m metric · / find · r sync · ? help · q quit".to_string()
    } else {
        " 1-5/Tab switch · ↑/↓ move · p period · m metric · / search · d dismiss · r refresh · ? help · q quit".to_string()
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            text,
            Style::default().fg(p.muted()),
        ))),
        area,
    );
}

fn draw_help_modal(frame: &mut Frame, app: &AppState, area: Rect) {
    let p = app.palette;
    let mw = 54u16.min(area.width.saturating_sub(4));
    let mh = 15u16.min(area.height.saturating_sub(4));
    let x = area.x + (area.width.saturating_sub(mw)) / 2;
    let y = area.y + (area.height.saturating_sub(mh)) / 2;
    let modal = Rect::new(x, y, mw, mh);

    frame.render_widget(Clear, modal);
    let lines = vec![
        Line::from("  1..5 / Tab / ← →   Switch tabs"),
        Line::from("  ↑ / ↓ / j / k      Scroll table / tips"),
        Line::from("  p                  Cycle period (All/Today/7d/14d/30d)"),
        Line::from("  m                  Cycle heatmap metric"),
        Line::from("  /                  FTS5 session search"),
        Line::from("  Esc                Exit search / clear filter"),
        Line::from("  d                  Dismiss selected tip (14d)"),
        Line::from("  r                  Sync local stores & refresh quota"),
        Line::from("  ?                  Toggle this help dialog"),
        Line::from("  q / Ctrl+C         Quit"),
        Line::from(""),
        Line::from(Span::styled(
            "  Press Esc or ? to close",
            Style::default().fg(p.muted()),
        )),
    ];
    let widget = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .padding(Padding::horizontal(1))
            .title(" Keybindings ")
            .border_style(Style::default().fg(p.accent())),
    );
    frame.render_widget(widget, modal);
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars <= 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_core::{
        ClientType, MeasurementKind, PARSER_VERSION, SessionRecord, SourceKind, SourceRecord,
        TurnRecord,
    };

    fn seed_store() -> ObserverStore {
        let mut store = ObserverStore::open_in_memory().expect("in-memory store");
        let now_ms = Utc::now().timestamp_millis();
        let src_id = store
            .upsert_source(&SourceRecord {
                id: None,
                client_type: ClientType::Desktop,
                root_path: "/tmp/fake-antigravity".into(),
                account_label: "host".into(),
                last_seen_at: now_ms,
                status: "ok".into(),
            })
            .expect("source");
        let hour_bucket = Some(Local::now().format("%Y-%m-%dT%H").to_string());

        store
            .upsert_session(&SessionRecord {
                conversation_id: "conv-alpha-1111".into(),
                primary_source_id: src_id,
                client_surfaces: vec!["desktop".into()],
                account_label: "host".into(),
                title: Some("Refactor heatmap renderer".into()),
                workspace_uri: Some("file:///repo/agy".into()),
                project_name: Some("agy-observer".into()),
                agent_name: None,
                parent_conversation_id: None,
                spawner_conversation_id: None,
                nesting_depth: 0,
                is_coordinator: false,
                started_at: Some(now_ms - 3_600_000),
                last_activity_at: Some(now_ms - 60_000),
                dominant_model: Some("model-alpha".into()),
                status: Some("done".into()),
            })
            .expect("session");
        store
            .index_session_fts(
                "conv-alpha-1111",
                Some("Refactor heatmap renderer"),
                Some("file:///repo/agy"),
                Some("heatmap"),
            )
            .expect("fts");

        let turns = vec![
            TurnRecord {
                conversation_id: "conv-alpha-1111".into(),
                step_index: 1,
                source_kind: SourceKind::ConvDb,
                timestamp_ms: Some(now_ms - 120_000),
                hour_bucket: hour_bucket.clone(),
                model_raw: Some("model-alpha".into()),
                model_canonical: Some("model-alpha".into()),
                model_enum: Some(100),
                new_input_tokens: Some(12_000),
                cache_read_tokens: Some(48_000),
                cache_creation_tokens: None,
                thinking_tokens: Some(1_000),
                candidate_tokens: Some(2_000),
                total_output_tokens: Some(3_000),
                context_max_tokens: None,
                ttft_ns: None,
                stream_ns: None,
                total_ns: None,
                decode_tps: None,
                tps_reject_reason: None,
                is_checkpoint: false,
                is_sidechain: false,
                is_image_gen: false,
                prompt_chars: Some(40),
                prompt_text: None,
                error_code: None,
                measurement_kind: MeasurementKind::Observed,
                parser_version: PARSER_VERSION,
            },
            TurnRecord {
                conversation_id: "conv-alpha-1111".into(),
                step_index: 2,
                source_kind: SourceKind::ConvDb,
                timestamp_ms: Some(now_ms - 60_000),
                hour_bucket,
                model_raw: Some("model-beta".into()),
                model_canonical: Some("model-beta".into()),
                model_enum: Some(101),
                new_input_tokens: Some(180_000),
                cache_read_tokens: Some(10_000),
                cache_creation_tokens: None,
                thinking_tokens: Some(500),
                candidate_tokens: Some(1_500),
                total_output_tokens: Some(2_000),
                context_max_tokens: None,
                ttft_ns: None,
                stream_ns: None,
                total_ns: None,
                decode_tps: None,
                tps_reject_reason: None,
                is_checkpoint: false,
                is_sidechain: false,
                is_image_gen: false,
                prompt_chars: Some(80),
                prompt_text: None,
                error_code: None,
                measurement_kind: MeasurementKind::Observed,
                parser_version: PARSER_VERSION,
            },
        ];
        store.upsert_turns_batch(&turns).expect("turns");

        let snaps = vec![
            QuotaSnapshotRecord {
                account_label: "host".into(),
                timestamp_ms: now_ms - 1_800_000,
                group_name: "Pool A".into(),
                bucket_id: "pool-a-5h".into(),
                window_label: "5h".into(),
                remaining_fraction: Some(0.80),
                reset_time_ms: Some(now_ms + 3 * 3_600_000),
                disabled: false,
                tier_name: Some("Plan X".into()),
                tier_multiplier: Some("1x".into()),
                source_kind: SourceKind::Rpc,
            },
            QuotaSnapshotRecord {
                account_label: "host".into(),
                timestamp_ms: now_ms - 60_000,
                group_name: "Pool A".into(),
                bucket_id: "pool-a-5h".into(),
                window_label: "5h".into(),
                remaining_fraction: Some(0.65),
                reset_time_ms: Some(now_ms + 3 * 3_600_000),
                disabled: false,
                tier_name: Some("Plan X".into()),
                tier_multiplier: Some("1x".into()),
                source_kind: SourceKind::Rpc,
            },
            QuotaSnapshotRecord {
                account_label: "agy2".into(),
                timestamp_ms: now_ms - 60_000,
                group_name: "Pool A".into(),
                bucket_id: "pool-a-5h".into(),
                window_label: "5h".into(),
                remaining_fraction: Some(0.95),
                reset_time_ms: Some(now_ms + 4 * 3_600_000),
                disabled: false,
                tier_name: Some("Plan X".into()),
                tier_multiplier: None,
                source_kind: SourceKind::CliUsage,
            },
        ];
        store.insert_quota_snapshots(&snaps).expect("snaps");
        store
    }

    #[test]
    fn renders_all_tabs_and_help_at_80x24_and_160x48() {
        let store = seed_store();
        let now_ms = Utc::now().timestamp_millis();
        let cfg = TuiConfig::default();
        let mut app = AppState::new(&cfg, Path::new("/tmp/observer.db"));
        app.reload(&store).expect("reload");

        for (w, h) in [(80u16, 24u16), (160u16, 48u16)] {
            for tab in 0..TAB_TITLES.len() {
                app.tab = tab;
                app.show_help = false;
                let text = render_once_text(&app, w, h, now_ms).expect("render");
                assert!(
                    text.contains("AGY Observer"),
                    "missing header on tab {tab} {w}x{h}"
                );
                assert!(
                    text.contains("5 Tips"),
                    "header clipped '5 Tips' on tab {tab} {w}x{h}"
                );
                match tab {
                    0 => assert!(
                        text.contains("Total Tokens"),
                        "missing KPI on tab 0 {w}x{h}"
                    ),
                    1 => {
                        assert!(text.contains("Best Account"), "missing best banner {w}x{h}");
                        assert!(text.contains("Pool A"), "missing quota pool {w}x{h}");
                    }
                    2 => assert!(text.contains("model-alpha"), "missing model row {w}x{h}"),
                    3 => assert!(text.contains("conv-alp"), "missing session row {w}x{h}"),
                    4 => assert!(
                        text.contains("Collector & System Status"),
                        "missing sys {w}x{h}"
                    ),
                    _ => {}
                }
            }

            app.show_help = true;
            let help_txt = render_once_text(&app, w, h, now_ms).expect("render help");
            assert!(
                help_txt.contains("Keybindings"),
                "missing help modal {w}x{h}"
            );
        }
    }

    #[test]
    fn mono_mode_uses_ascii_only_bars_and_glyphs() {
        let store = seed_store();
        let now_ms = Utc::now().timestamp_millis();
        let cfg = TuiConfig {
            mono: true,
            ..Default::default()
        };
        let mut app = AppState::new(&cfg, Path::new("/tmp/observer.db"));
        app.reload(&store).expect("reload");
        app.tab = 1;
        let quota_txt = render_once_text(&app, 120, 34, now_ms).expect("render quota mono");
        assert!(quota_txt.contains("[#"), "expected ASCII bar in mono mode");
        assert!(
            !quota_txt.contains('■'),
            "unexpected Unicode square in mono mode"
        );
        assert!(
            !quota_txt.contains('█'),
            "unexpected Unicode block in mono mode"
        );
        assert!(
            !quota_txt.contains('▓'),
            "unexpected Unicode block in mono mode"
        );

        let p = app.palette;
        assert_eq!(p.accent(), Color::Reset);
        assert_eq!(p.muted(), Color::Reset);
        assert_eq!(p.heat_glyph(4), "#");
    }

    #[test]
    fn period_and_metric_cycles_wrap_cleanly() {
        let start = PeriodFilter::All;
        let mut p = start;
        for _ in 0..5 {
            p = p.next();
        }
        assert_eq!(p, start);

        let today = NaiveDate::from_ymd_opt(2026, 6, 15).expect("date");
        assert!(PeriodFilter::All.to_query_filter(today).since_ms.is_none());
        assert!(
            PeriodFilter::Today
                .to_query_filter(today)
                .since_ms
                .is_some()
        );
        assert!(
            PeriodFilter::Days30
                .to_query_filter(today)
                .since_ms
                .is_some()
        );

        let m0 = HeatmapMetric::Total;
        let mut m = m0;
        for _ in 0..7 {
            m = next_metric(m);
        }
        assert_eq!(m, m0);
    }
}
