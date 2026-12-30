#![forbid(unsafe_code)]

mod data;

use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use agy_analytics::export::fmt_num;
use agy_analytics::{ForecastStatus, HeatmapMetric, dismiss_tip};
use agy_store::ObserverStore;
use chrono::Utc;
use data::{
    DesktopSnapshot, HEATMAP_METRICS, PeriodOption, default_db_path, fmt_countdown, load_snapshot,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, Theme, ThemeMode};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavTab {
    Overview,
    Quota,
    Models,
    Sessions,
    Tips,
}

impl NavTab {
    const ALL: [Self; 5] = [
        Self::Overview,
        Self::Quota,
        Self::Models,
        Self::Sessions,
        Self::Tips,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Quota => "Quota",
            Self::Models => "Models",
            Self::Sessions => "Sessions",
            Self::Tips => "Tips",
        }
    }
}

enum WorkerCmd {
    Reload {
        period: PeriodOption,
        metric: HeatmapMetric,
        force_sync: bool,
    },
    DismissTip {
        key: String,
        period: PeriodOption,
        metric: HeatmapMetric,
    },
}

struct ObserverApp {
    tab: NavTab,
    period: PeriodOption,
    metric: HeatmapMetric,
    syncing: bool,
    snapshot: Option<Arc<DesktopSnapshot>>,
    status_note: SharedString,
    cmd_tx: mpsc::Sender<WorkerCmd>,
    snap_rx: mpsc::Receiver<Result<DesktopSnapshot, String>>,
}

impl ObserverApp {
    fn new(db_path: PathBuf, cx: &mut Context<Self>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (snap_tx, snap_rx) = mpsc::channel::<Result<DesktopSnapshot, String>>();

        let worker_db = db_path.clone();
        thread::spawn(move || {
            let mut cur_period = PeriodOption::All;
            let mut cur_metric = HeatmapMetric::Total;

            // Instant initial paint from cached DB.
            let _ = snap_tx.send(
                load_snapshot(&worker_db, cur_period, cur_metric, "", false)
                    .map_err(|e| e.to_string()),
            );

            loop {
                match cmd_rx.recv_timeout(Duration::from_secs(60)) {
                    Ok(WorkerCmd::Reload {
                        period,
                        metric,
                        force_sync,
                    }) => {
                        cur_period = period;
                        cur_metric = metric;
                        let _ = snap_tx.send(
                            load_snapshot(&worker_db, cur_period, cur_metric, "", force_sync)
                                .map_err(|e| e.to_string()),
                        );
                    }
                    Ok(WorkerCmd::DismissTip {
                        key,
                        period,
                        metric,
                    }) => {
                        cur_period = period;
                        cur_metric = metric;
                        if let Ok(store) = ObserverStore::open(&worker_db) {
                            let _ = dismiss_tip(&store, &key);
                        }
                        let _ = snap_tx.send(
                            load_snapshot(&worker_db, cur_period, cur_metric, "", false)
                                .map_err(|e| e.to_string()),
                        );
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let _ = snap_tx.send(
                            load_snapshot(&worker_db, cur_period, cur_metric, "", true)
                                .map_err(|e| e.to_string()),
                        );
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        // Poll background worker results on the GPUI foreground executor (zero blocking I/O on UI thread).
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let keep_going = this
                    .update(cx, |app, cx| {
                        let mut changed = false;
                        while let Ok(res) = app.snap_rx.try_recv() {
                            app.syncing = false;
                            match res {
                                Ok(snap) => {
                                    app.status_note = match &snap.sync_error {
                                        Some(err) => err.clone().into(),
                                        None => format!(
                                            "{} sessions · {} turns",
                                            fmt_num(snap.kpi.sessions),
                                            fmt_num(snap.kpi.turns)
                                        )
                                        .into(),
                                    };
                                    app.snapshot = Some(Arc::new(snap));
                                }
                                Err(err) => {
                                    app.status_note = format!("Error: {err}").into();
                                }
                            }
                            changed = true;
                        }
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        Self {
            tab: NavTab::Overview,
            period: PeriodOption::All,
            metric: HeatmapMetric::Total,
            syncing: true,
            snapshot: None,
            status_note: "Loading...".into(),
            cmd_tx,
            snap_rx,
        }
    }

    fn request_reload(&mut self, force_sync: bool, cx: &mut Context<Self>) {
        self.syncing = force_sync;
        if force_sync {
            self.status_note = "Syncing...".into();
        }
        let _ = self.cmd_tx.send(WorkerCmd::Reload {
            period: self.period,
            metric: self.metric,
            force_sync,
        });
        cx.notify();
    }

    fn render_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut period_row = div().flex().items_center().gap_1();
        for p in PeriodOption::ALL {
            let active = self.period == p;
            let btn = Button::new(SharedString::from(format!("period-{}", p.label())))
                .xsmall()
                .label(p.label())
                .when(active, |b| b.primary())
                .when(!active, |b| b.ghost())
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.period = p;
                    app.request_reload(false, cx);
                }));
            period_row = period_row.child(btn);
        }

        let is_dark = theme.is_dark();
        let theme_btn = Button::new("theme-toggle")
            .xsmall()
            .ghost()
            .label(if is_dark { "Light" } else { "Dark" })
            .on_click(move |_, window, cx| {
                let next = if is_dark {
                    ThemeMode::Light
                } else {
                    ThemeMode::Dark
                };
                Theme::change(next, Some(window), cx);
            });

        let sync_btn = Button::new("sync-now")
            .xsmall()
            .primary()
            .label(if self.syncing { "Syncing..." } else { "Sync" })
            .on_click(cx.listener(|app, _, _, cx| {
                app.request_reload(true, cx);
            }));

        div()
            .flex()
            .items_center()
            .justify_between()
            .px_4()
            .py_2p5()
            .bg(theme.title_bar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child("AGY Observer"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(self.status_note.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(period_row)
                    .child(theme_btn)
                    .child(sync_btn),
            )
    }

    fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut col = div()
            .w(px(156.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border);

        for t in NavTab::ALL {
            let active = self.tab == t;
            let btn = Button::new(SharedString::from(format!("nav-{}", t.label())))
                .small()
                .label(t.label())
                .w_full()
                .when(active, |b| b.primary())
                .when(!active, |b| b.ghost())
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.tab = t;
                    cx.notify();
                }));
            col = col.child(btn);
        }

        if let Some(snap) = &self.snapshot {
            col = col.child(
                div()
                    .mt_auto()
                    .p_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("DB {}", fmt_bytes(snap.db_bytes))),
            );
        }
        col
    }

    fn render_overview(
        &mut self,
        snap: &DesktopSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let k = &snap.kpi;
        let cache_pct = k
            .cache_hit_pct
            .map_or("N/A".to_string(), |c| format!("{c:.1}%"));
        let fav = k.favorite_model.as_deref().unwrap_or("—").to_string();

        let kpi_cards = [
            (
                "Total Tokens",
                fmt_num(k.totals.total_tokens()),
                "observed + normalized".to_string(),
            ),
            (
                "Input / Cache",
                format!(
                    "{} / {}",
                    fmt_num(k.totals.new_input_tokens),
                    fmt_num(k.totals.cache_read_tokens)
                ),
                "new vs cache-read".to_string(),
            ),
            (
                "Output / Think",
                format!(
                    "{} / {}",
                    fmt_num(k.totals.total_output_tokens),
                    fmt_num(k.totals.thinking_tokens)
                ),
                "f9 + f10 == f3".to_string(),
            ),
            (
                "Sessions / Turns",
                format!("{} / {}", fmt_num(k.sessions), fmt_num(k.turns)),
                format!("{} active days", k.active_days),
            ),
            (
                "Cache Hit Rate",
                cache_pct,
                "weighted prompt ratio".to_string(),
            ),
            (
                "Streak / Top",
                format!(
                    "{}d (best {}d)",
                    k.current_streak_days, k.longest_streak_days
                ),
                fav,
            ),
        ];

        let mut grid_r1 = div().flex().gap_2p5();
        let mut grid_r2 = div().flex().gap_2p5();
        for (i, (label, val, sub)) in kpi_cards.into_iter().enumerate() {
            let card = div()
                .flex_1()
                .min_w_0()
                .p_3()
                .rounded_lg()
                .bg(theme.secondary)
                .border_1()
                .border_color(theme.border)
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(val),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(sub),
                );
            if i < 3 {
                grid_r1 = grid_r1.child(card);
            } else {
                grid_r2 = grid_r2.child(card);
            }
        }

        // Metric pills for calendar heatmap
        let mut metric_pills = div().flex().items_center().gap_1();
        for (m, label) in HEATMAP_METRICS {
            let active = self.metric == m;
            let btn = Button::new(SharedString::from(format!("metric-{label}")))
                .xsmall()
                .label(label)
                .when(active, |b| b.primary())
                .when(!active, |b| b.ghost())
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.metric = m;
                    app.request_reload(false, cx);
                }));
            metric_pills = metric_pills.child(btn);
        }

        // GPU-rendered 52-week calendar heatmap (columns x 7 rows)
        let hm = &snap.calendar;
        let cols = hm.grid.first().map_or(0, Vec::len);
        let mut hm_cols = div().flex().gap(px(2.0)).overflow_x_hidden();
        for c in 0..cols {
            let mut col_div = div().flex().flex_col().gap(px(2.0));
            for row in hm.grid.iter().take(7) {
                let lvl = row[c].level;
                let cell_color = match lvl {
                    None => theme.transparent,
                    Some(0) => theme.muted,
                    Some(1) => theme.success.opacity(0.32),
                    Some(2) => theme.success.opacity(0.55),
                    Some(3) => theme.success.opacity(0.78),
                    Some(_) => theme.success,
                };
                col_div = col_div.child(
                    div()
                        .w(px(11.0))
                        .h(px(11.0))
                        .rounded(px(2.0))
                        .bg(cell_color),
                );
            }
            hm_cols = hm_cols.child(col_div);
        }

        // GPU-rendered 7x24 hour-of-day rhythm matrix
        let day_names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
        let mut hour_rows = div().flex().flex_col().gap(px(2.0));
        for (d, name) in day_names.iter().enumerate() {
            let mut row_div = div().flex().items_center().gap(px(2.0)).child(
                div()
                    .w(px(28.0))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(*name),
            );
            for &lvl in snap.hour_matrix.levels[d].iter().take(24) {
                let color = match lvl {
                    0 => theme.muted,
                    1 => theme.success.opacity(0.30),
                    2 => theme.success.opacity(0.52),
                    3 => theme.success.opacity(0.76),
                    _ => theme.success,
                };
                row_div = row_div.child(div().flex_1().h(px(11.0)).rounded(px(2.0)).bg(color));
            }
            hour_rows = hour_rows.child(row_div);
        }

        // Compact Top Models card
        let mut top_models = div()
            .p_3()
            .rounded_lg()
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child("Top Models"),
            );
        for m in snap.models.iter().take(6) {
            let hit = m
                .cache_hit_pct
                .map_or("—".to_string(), |c| format!("{c:.1}%"));
            top_models = top_models.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .py_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_xs()
                    .child(div().text_color(theme.foreground).child(m.model.clone()))
                    .child(
                        div()
                            .flex()
                            .gap_4()
                            .text_color(theme.muted_foreground)
                            .child(format!("{} turns", fmt_num(m.turns)))
                            .child(fmt_num(m.totals.total_tokens()))
                            .child(format!("hit {hit}"))
                            .child(format!("{:.1}%", m.share_pct)),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(grid_r1)
            .child(grid_r2)
            .child(
                div()
                    .p_3()
                    .rounded_lg()
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .child(format!(
                                        "Activity Heatmap · {} ({} active days)",
                                        self.metric.label(),
                                        hm.active_days
                                    )),
                            )
                            .child(metric_pills),
                    )
                    .child(hm_cols)
                    .child(
                        div()
                            .mt_1()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Hourly Rhythm (Mon-Sun × 00-23)"),
                    )
                    .child(hour_rows),
            )
            .child(top_models)
    }

    fn render_quota(&self, snap: &DesktopSnapshot, cx: &App) -> impl IntoElement {
        let theme = cx.theme().clone();
        let now_ms = Utc::now().timestamp_millis();
        let mut col = div().flex().flex_col().gap_3();

        if !snap.best_accounts.is_empty() {
            let summary = snap
                .best_accounts
                .iter()
                .map(|r| {
                    format!(
                        "{} -> {} (eff {:.0}%)",
                        r.group_name, r.account_label, r.effective_pct
                    )
                })
                .collect::<Vec<_>>()
                .join("  ·  ");
            col = col.child(
                div()
                    .p_3()
                    .rounded_lg()
                    .bg(theme.success.opacity(0.12))
                    .border_1()
                    .border_color(theme.success.opacity(0.35))
                    .text_sm()
                    .text_color(theme.foreground)
                    .child(format!("Best Account: {summary}")),
            );
        }

        if snap.account_forecasts.is_empty() {
            return col.child(
                div()
                    .p_4()
                    .rounded_lg()
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("No quota snapshots recorded yet. Click Sync to poll Language Server or agy CLI."),
            );
        }

        for grp in &snap.account_forecasts {
            let title = if grp.tier_badge.is_empty() {
                grp.account_label.clone()
            } else {
                format!("{} · {}", grp.account_label, grp.tier_badge)
            };
            let mut card = div()
                .p_3()
                .rounded_lg()
                .bg(theme.secondary)
                .border_1()
                .border_color(theme.border)
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(title),
                );

            for f in &grp.forecasts {
                if f.disabled {
                    card = card.child(
                        div()
                            .flex()
                            .justify_between()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(f.display_label.clone())
                            .child("DISABLED"),
                    );
                    continue;
                }
                let frac = f.remaining_fraction.unwrap_or(0.0).clamp(0.0, 1.0);
                let fill_color = match f.status {
                    ForecastStatus::WillRunOut => theme.danger,
                    ForecastStatus::Tight => theme.warning,
                    ForecastStatus::OnTrack => theme.success,
                    _ => theme.muted_foreground,
                };
                let rst = f
                    .reset_time_ms
                    .map(|rt| fmt_countdown(rt - now_ms))
                    .unwrap_or_else(|| "N/A".to_string());
                let rate = f
                    .rate_per_hour
                    .map(|r| format!(" · {:.1}%/h", r * 100.0))
                    .unwrap_or_default();

                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .text_xs()
                                .child(
                                    div()
                                        .text_color(theme.foreground)
                                        .child(f.display_label.clone()),
                                )
                                .child(div().text_color(theme.muted_foreground).child(format!(
                                    "{:.1}% · reset {rst} · {}{rate}",
                                    frac * 100.0,
                                    f.status.as_str()
                                ))),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(8.0))
                                .rounded_full()
                                .bg(theme.muted)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(frac as f32))
                                        .rounded_full()
                                        .bg(fill_color),
                                ),
                        ),
                );
            }
            col = col.child(card);
        }
        col
    }

    fn render_models(&self, snap: &DesktopSnapshot, cx: &App) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut card = div()
            .p_3()
            .rounded_lg()
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(format!("Models ({})", snap.models.len())),
            );

        for m in &snap.models {
            let hit = m
                .cache_hit_pct
                .map_or("—".to_string(), |c| format!("{c:.1}%"));
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .py_1p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_xs()
                    .child(div().text_color(theme.foreground).child(m.model.clone()))
                    .child(
                        div()
                            .flex()
                            .gap_4()
                            .text_color(theme.muted_foreground)
                            .child(format!("{} sess", fmt_num(m.sessions)))
                            .child(format!("{} turns", fmt_num(m.turns)))
                            .child(format!("in {}", fmt_num(m.totals.new_input_tokens)))
                            .child(format!("cache {}", fmt_num(m.totals.cache_read_tokens)))
                            .child(format!("out {}", fmt_num(m.totals.total_output_tokens)))
                            .child(format!("think {}", fmt_num(m.totals.thinking_tokens)))
                            .child(format!("hit {hit}"))
                            .child(format!("{:.1}%", m.share_pct)),
                    ),
            );
        }
        card
    }

    fn render_sessions(&self, snap: &DesktopSnapshot, cx: &App) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut card = div()
            .p_3()
            .rounded_lg()
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(format!(
                        "Sessions ({}) · Subagent nodes: {}",
                        snap.sessions.len(),
                        snap.subagent_node_count
                    )),
            );

        for s in snap.sessions.iter().take(60) {
            let short: String = s.conversation_id.chars().take(8).collect();
            let title = s.title.as_deref().unwrap_or("(untitled)").to_string();
            let model = s.dominant_model.as_deref().unwrap_or("—").to_string();
            let hit = s
                .cache_hit_pct
                .map_or("—".to_string(), |c| format!("{c:.1}%"));
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .py_1p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_xs()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .min_w_0()
                            .child(div().text_color(theme.muted_foreground).child(short))
                            .child(div().text_color(theme.foreground).child(title)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_3()
                            .flex_shrink_0()
                            .text_color(theme.muted_foreground)
                            .child(model)
                            .child(format!("{} turns", fmt_num(s.turns)))
                            .child(fmt_num(s.totals.total_tokens()))
                            .child(format!("hit {hit}")),
                    ),
            );
        }
        card
    }

    fn render_tips(&mut self, snap: &DesktopSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mut col = div().flex().flex_col().gap_3();

        let mut tips_card = div()
            .p_3()
            .rounded_lg()
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(format!("Optimization Tips ({})", snap.tips.len())),
            );

        if snap.tips.is_empty() {
            tips_card = tips_card.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("No active optimization tips."),
            );
        } else {
            for t in &snap.tips {
                let key = t.key.clone();
                let dismiss_btn = Button::new(SharedString::from(format!("dismiss-{key}")))
                    .xsmall()
                    .ghost()
                    .label("Dismiss")
                    .on_click(cx.listener(move |app, _, _, cx| {
                        let _ = app.cmd_tx.send(WorkerCmd::DismissTip {
                            key: key.clone(),
                            period: app.period,
                            metric: app.metric,
                        });
                        cx.notify();
                    }));
                tips_card = tips_card.child(
                    div()
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap_3()
                        .p_2p5()
                        .rounded_md()
                        .bg(theme.background)
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(format!(
                                            "[{}] {}",
                                            t.severity.to_uppercase(),
                                            t.title
                                        )),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(t.detail.clone()),
                                ),
                        )
                        .child(dismiss_btn),
                );
            }
        }

        let sys_card = div()
            .p_3()
            .rounded_lg()
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap_1()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child("Store & System"),
            )
            .child(format!(
                "DB: {} ({})",
                snap.db_path_display,
                fmt_bytes(snap.db_bytes)
            ))
            .child(format!(
                "Sessions: {} · Turns: {} · Checkpoints: {}",
                snap.store_stats.sessions_count,
                snap.store_stats.non_checkpoint_turns,
                snap.store_stats.checkpoints_count
            ));

        col = col.child(tips_card).child(sys_card);
        col
    }
}

impl Render for ObserverApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let body = match self.snapshot.clone() {
            None => div()
                .p_6()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child("Loading AGY Observer database...")
                .into_any_element(),
            Some(snap) => match self.tab {
                NavTab::Overview => self.render_overview(&snap, cx).into_any_element(),
                NavTab::Quota => self.render_quota(&snap, cx).into_any_element(),
                NavTab::Models => self.render_models(&snap, cx).into_any_element(),
                NavTab::Sessions => self.render_sessions(&snap, cx).into_any_element(),
                NavTab::Tips => self.render_tips(&snap, cx).into_any_element(),
            },
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(self.render_header(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.render_sidebar(cx))
                    .child(div().flex_1().min_w_0().p_4().child(body)),
            )
    }
}

fn fmt_bytes(b: u64) -> String {
    if b >= 1_048_576 {
        format!("{:.1} MB", b as f64 / 1_048_576.0)
    } else if b >= 1024 {
        format!("{:.1} KB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let db_path = args
        .windows(2)
        .find(|w| w[0] == "--db")
        .map(|w| PathBuf::from(&w[1]))
        .unwrap_or_else(default_db_path);

    if args.iter().any(|a| a == "--snapshot-check") {
        match load_snapshot(&db_path, PeriodOption::All, HeatmapMetric::Total, "", false) {
            Ok(snap) => {
                println!(
                    "{}",
                    serde_json::json!({
                        "ok": true,
                        "sessions": snap.kpi.sessions,
                        "turns": snap.kpi.turns,
                        "total_tokens": snap.kpi.totals.total_tokens(),
                        "models": snap.models.len(),
                        "quota_accounts": snap.account_forecasts.len(),
                    })
                );
                return;
            }
            Err(e) => {
                eprintln!("snapshot-check error: {e}");
                std::process::exit(1);
            }
        }
    }

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::sync_system_appearance(None, cx);

            let bounds = Bounds::centered(None, size(px(1220.0), px(780.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            let db_for_win = db_path.clone();
            gpui_kit::open_window(options, cx, move |_, cx| {
                cx.new(|cx| ObserverApp::new(db_for_win, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
