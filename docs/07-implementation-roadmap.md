# 07 — Phased Implementation Roadmap

Build strictly **collector → analytics → RPC/quota → TUI → Plugin → GPUI**. Never build UI before accuracy tests pass against real data.

---

## Phase 1 — Foundation, Protobuf Decoder, Collector & SQLite Store
- **Crates:** `agy-core`, `agy-proto`, `agy-collect`, `agy-store`
- **Deliverables:**
  - Workspace root `Cargo.toml` (Edition 2024, `#![forbid(unsafe_code)]`, release profile `opt-level = "s"`, `lto = true`, `strip = true`).
  - `agy-core`: canonical types, `MeasurementKind` (`observed`/`derived`/`estimated`/`unknown`), generic variant normalizer, time-phased `pricing-catalog.json` loader (strict-null rule), log/path redactor, `fs_safe` atomic writes (`NamedTempFile` + `sync_all` + `parent_dir.sync_all`) & dual `flock`.
  - `agy-proto`: zero-alloc protobuf wire decoder (10-byte varint cap, `u64` mask, partial recovery) for `steps.metadata`, `gen_metadata`, `trajectory_metadata_blob`, `steps.step_payload`; Connect 5-byte stream frame codec.
  - `agy-collect`: multi-client discovery (`antigravity`, `antigravity-cli`, `antigravity-ide`, excluding `antigravity-backup`); percent-encoded `?mode=ro` SQLite reader; cross-session `gen_metadata` enum→slug learning; incremental `transcript.jsonl` + lazy `transcript_full.jsonl` resolver; `CHECKPOINT` & branch-rewind handler; neighbor timestamp fill + 5m skew guard; global `conversation_id` deduplicator; `notify` watcher; opt-in hardlink archiver.
  - `agy-store`: full `observer.db` DDL, PRAGMAs (`journal_size_limit=64MB`, `recursive_triggers=ON`), `2,000`-row `BEGIN IMMEDIATE` batcher, trigger-maintained `usage_hourly` + startup self-heal check, external-content FTS5, `index_checkpoints` with `(st_dev, st_ino, size, mtime_ns, wal_size, wal_mtime_ns, parser_version)`.
- **Exit Gate:** `cargo test --workspace` green; live read-only scan of `~/.gemini/` confirms 0 double-counting across overlapping stores, `f9 + f10 == f3`, honest `unknown` for missing fields, and warm no-op re-index `< 50 ms`.

---

## Phase 2 — Analytics Engine, Heatmaps & Fast CLI
- **Crates:** `agy-analytics`, `agy-cli` (initial subcommands)
- **Deliverables:**
  - `agy-analytics`: 16/26/52w GitHub calendar heatmap + 7×24 matrix (TrueColor/256/ASCII + weighted ratio summaries + month-header alignment); 2×3 KPI & streaks; daily/weekly/monthly/hourly rollups; model distribution & efficiency leaderboard (`cost_per_accepted_edit`, Plan vs Execute split); parent ↔ subagent/Swarm trees; O(N) tool/MCP attribution; Magpie Pure Decode TPS + 2% log-binned mergeable median; 10-category context breakdown; 5-reason cache-miss attribution; 10-rule optimization tips engine + verbosity view; `text`/`json`/`csv`/`md` exporters; LiteLLM optional pricing cache sync (6h TTL + `inFlight` dedup).
  - `agy-cli`: `overview` (default), `heatmap`, `models`, `sessions`, `session <id>`, `subagents`, `daily`/`weekly`/`monthly`, `activity`, `cost`, `tips`, `search`, `export`, `doctor`.
  - 100% offline HTML dashboard generator (`agy-observer html`) with plateau compression & synchronized hover crosshairs.
- **Exit Gate:** Parsed totals match direct SQLite sums to the exact token; warm CLI latency `< 20 ms`; `cargo clippy --all-targets -- -D warnings` clean; HTML `</script>` breakout test passes.

---

## Phase 3 — Live Connect-RPC, Multi-Account Quota & WLS Forecasting
- **Crates:** `agy-rpc` + additions to `agy-analytics` & `agy-cli`
- **Deliverables:**
  - 4-tier LS discovery (env → `daemon/*.json` → OS process/port with Windsurf disambiguation → WSL/offline fallback); multi-LS PID affinity map.
  - Strict-allowlist Connect-RPC client (`GetUserStatus`, `RetrieveUserQuotaSummary`, `GetAvailableModels`, `GetCascadeModelConfigs`, `GetAllCascadeTrajectories`, `GetCascadeTrajectory*`, `JetboxSubscribeToSummaries`, `StreamAgentStateUpdates` with unique `subscriber_id` + sparse `StepsUpdate`).
  - Dynamic quota pool/window engine (`(group, bucket_id)`, `<n>{h,d,w}`, collision disambiguation, `bucket_family`, dedicated pool synthesis, `5x`/`20x` tier extraction, 2-pass group-to-model matching).
  - Safe `agy -p "/usage"` & `agy models` runner (`0500` empty CWD, `process_group(0)` kill, `ETXTBSY` retry, noisy JSON slicing, tab fallback).
  - Multi-account profile discovery + `DBUS_SESSION_BUS_ADDRESS=""`/`SSH_CONNECTION` isolation + generalized Best Account ranking.
  - WLS burn-rate prognosis, hold smoothing, mid-window refill, untouched 100% plateau, 5-day pacing corridor, 0–120h cycle overlay, today-vs-yesterday local-TZ hourly profile, early-reset wave correlation.
  - CLI commands: `quota`, `statusline`, `hook` (opt-in `PreInvocation`), `timer` (`systemd`/`launchd`).
- **Exit Gate:** Mock RPC + mock CLI tests cover disabled buckets, proto3 omitted `0.0`, empty `groups: []`, jittered resets (`±60s`), mid-window refills, timeout process-group kill, and zero credential leaks in logs.

---

## Phase 4 — Interactive `ratatui` TUI Dashboard
- **Crate:** `agy-cli` (`tui` module)
- **Deliverables:**
  - `ratatui 0.30` 5-tab dashboard: **Overview + Heatmap**, **Live Monitor & Quota**, **Models & Cost**, **Sessions & Subagents**, **Activity & Tips**.
  - 7 RGB themes, Braille charts (legend padding + reset boundary splits), period switcher (`Today`/`7d`/`14d`/`30d`/`All`), heatmap metric switcher, multi-account Best Account banner, instant `/` search, 1s live countdowns, auto-re-poll on bucket expiry, memoized frame state, `--once` `TestBackend` mode.
- **Exit Gate:** `TestBackend` snapshot tests green across narrow (`80×24`) and wide (`160×48`) terminals; manual interactive verification shows zero flicker and low idle CPU.

---

## Phase 5 — Official Antigravity Plugin (Sidecar + MCP App)
- **Crates:** `agy-sidecar`, `agy-mcp`, `web/`, `plugin/`
- **Deliverables:**
  - Single-file, zero-CDN, Antigravity-theme-synced `web/` bundle embedded via `include_str!`.
  - Compact `AUX_PANE` view: live context gauge, 10-category breakdown, `5h`/`W` quota rings + per-session quota delta, live TPS/TTFT sparklines, cache hit/miss attribution.
  - Full-page `global` sidebar / inline view: 52-week heatmap, 7×24 matrix, multi-period charts, burn-rate prognosis, cycle overlay, model efficiency, subagent tree, FTS5 search, tips engine.
  - `agy-sidecar`: `ANTIGRAVITY_SIDECAR_WEB_PORT` + `X-Sidecar-Token` + stdout handshake + revision single-splice `stepDelta` + adaptive polling (`1.5s`/`2s`/`8s`).
  - `agy-mcp`: SEP-1865 `ui://` resource (`aux_pane` + `global`) + zero-token agent tools (`get_quota_status`, `get_session_telemetry`, `get_usage_report`) + `window-bridge-lease.json` (12s TTL) + one-shot CLI guard.
  - `agy-observer install-plugin` (atomic install into `~/.gemini/config/plugins/agy-observer/`).
- **Exit Gate:** Live install verified in Antigravity Desktop Side Panel + Global Sidebar + IDE MCP App; `stepDelta` equivalence tests pass; idle RSS `< 15 MB`.

---

## Phase 6 — Native 120 FPS GPUI Desktop App (`agy-observer-desktop`)
- **Crate:** `agy-desktop`
- **Deliverables:**
  - `gpui 0.3.0` + `gpui-component 1.2.0` native desktop window sharing `agy-core`, `agy-store`, `agy-analytics`, and `agy-rpc`.
  - Dockable Bento overview, interactive GPU-rendered 52-week & 7×24 heatmaps, live TPS/TTFT curves, quota ring gauges, burn-rate forecast charts, virtualized session/turn table, subagent tree explorer, FTS5 command palette, dark/light theme sync.
  - Decoupled background poll/watcher thread pushing immutable `Arc<DashboardSnapshot>` → `cx.notify()`.
- **Exit Gate:** Clean `cargo build --release -p agy-desktop` on Fedora Wayland/Vulkan; smooth 120 FPS scrolling/hover; RAM `~35–60 MB`; optional thin `vscode-extension/` evaluated only after Phase 6 ships.
