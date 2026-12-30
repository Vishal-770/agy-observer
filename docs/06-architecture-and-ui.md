# 06 — Cargo Architecture, SQLite DDL & Multi-Surface UI Design

---

## 1. Cargo Workspace Layout & Dependency DAG

Edition **2024**, `#![forbid(unsafe_code)]` enforced at workspace level. Release profile: `opt-level = "s"`, `lto = true`, `codegen-units = 1`, `strip = true`.

```text
/home/vishal/Projects/agy-token-usage/
├── Cargo.toml
├── docs/                              # This specification suite
├── crates/
│   ├── agy-core/                      # Domain types, MeasurementKind, model normalizer,
│   │                                  # pricing catalog, secret redaction, atomic fs_safe I/O
│   ├── agy-proto/                     # Zero-alloc protobuf wire decoder (10-byte varint cap)
│   │                                  # + Connect 5-byte stream frame codec
│   ├── agy-collect/                   # Multi-client discovery, WAL-safe read-only SQLite reader,
│   │                                  # incremental transcript.jsonl + lazy transcript_full.jsonl,
│   │                                  # deduper, notify watcher, optional hardlink archiver
│   ├── agy-rpc/                       # 4-tier LS discovery, strict-allowlist Connect-RPC client,
│   │                                  # JetboxSubscribeToSummaries / StreamAgentStateUpdates,
│   │                                  # safe `agy -p /usage` & `agy models` runner, multi-account
│   ├── agy-store/                     # Normalized SQLite (observer.db), WAL, 64MB cap,
│   │                                  # trigger-maintained usage_hourly, FTS5, checkpoints
│   ├── agy-analytics/                 # Heatmaps, Magpie TPS, 10-cat context, cache-miss attribution,
│   │                                  # WLS forecasting, reset waves, subagent/tool attribution,
│   │                                  # 10-rule tips engine, text/json/csv/md/HTML exporters
│   ├── agy-sidecar/                   # Loopback HTTP server for Antigravity Sidecar (AUX_PANE /
│   │                                  # FULL_PANE), X-Sidecar-Token, stepDelta, lease arbitration
│   ├── agy-mcp/                       # Stdio JSON-RPC 2.0 MCP server + SEP-1865 MCP App (ui://
│   │                                  # aux_pane + global) + zero-token tools + lease handoff
│   ├── agy-cli/                       # Lightweight binary `agy-observer` (~6-8 MB, <15 MB RSS)
│   │                                  # CLI + ratatui TUI + statusline + hook + serve + mcp + timer
│   └── agy-desktop/                   # Dedicated 120 FPS GPUI + gpui-component binary
│                                      # `agy-observer-desktop` (shares 100% of core crates)
├── web/                               # Single-file zero-CDN theme-synced UI embedded via include_str!
│                                      # (shared by Sidecar, MCP App, and `agy-observer html`)
└── plugin/                            # Official Antigravity plugin templates (plugin.json,
                                       # mcp_config.json, sidecars/observer/sidecar.json, assets/)
```

### Dependency Direction (Strictly Acyclic)
```text
agy-core ──┬── agy-proto
           ├── agy-store
           ├── agy-rpc   (depends on agy-core, agy-proto)
           ├── agy-collect (depends on agy-core, agy-proto, agy-store)
           └── agy-analytics (depends on agy-core, agy-store)
                 ├── agy-sidecar (agy-collect, agy-rpc, agy-analytics, agy-store)
                 ├── agy-mcp     (agy-collect, agy-rpc, agy-analytics, agy-store)
                 ├── agy-cli     (all non-GPU crates)
                 └── agy-desktop (agy-core, agy-store, agy-analytics, agy-rpc, gpui, gpui-component)
```

---

## 2. Normalized SQLite Schema (`observer.db`)

Stored at `~/.gemini/config/plugin_data/agy-observer/observer.db` (fallback `~/.local/share/agy-observer/observer.db`).

### Performance & Safety PRAGMAs (`Arylmera` battle-tested)
```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA journal_size_limit = 67108864;   -- 64 MB cap prevents multi-GB WAL bloat
PRAGMA mmap_size = 268435456;           -- 256 MB mmap
PRAGMA cache_size = -65536;             -- 64 MB reader (-262144 writer during bulk backfill)
PRAGMA temp_store = MEMORY;
PRAGMA recursive_triggers = ON;         -- REQUIRED so INSERT OR REPLACE fires DELETE triggers
PRAGMA busy_timeout = 30000;
```
Bulk ingest commits in **`BATCH_ROWS = 2_000`** `BEGIN IMMEDIATE` transactions (never per-row, never per-300MB-file). Run `PRAGMA analysis_limit = 400; ANALYZE;` on initial backfill and `PRAGMA optimize;` after scans with new rows.

### Tables
```sql
CREATE TABLE sources (
  id             INTEGER PRIMARY KEY,
  client_type    TEXT NOT NULL,          -- desktop | ide | cli | vscode
  root_path      TEXT NOT NULL UNIQUE,
  account_label  TEXT NOT NULL DEFAULT 'host',
  last_seen_at   INTEGER NOT NULL,
  status         TEXT NOT NULL
);

CREATE TABLE model_registry (
  model_key         TEXT PRIMARY KEY,    -- canonical slug or enum:<n>
  enum_id           INTEGER,             -- e.g. 1532 (nullable)
  raw_id            TEXT,
  display_name      TEXT,
  provider          TEXT,
  billing_channel   TEXT,                -- official | external_custom | gemini_api | vertex_ai
  max_tokens        INTEGER,             -- NULL = unknown
  max_output_tokens INTEGER,
  pricing_type      TEXT,
  deprecated_by     TEXT,
  source_kind       TEXT NOT NULL,       -- rpc | gen_metadata | step_info | transcript | cli_models
  last_seen_at      INTEGER NOT NULL
);

CREATE TABLE sessions (
  conversation_id         TEXT PRIMARY KEY,   -- global dedup key
  primary_source_id       INTEGER NOT NULL REFERENCES sources(id),
  client_surfaces_json    TEXT NOT NULL,      -- e.g. ["desktop","ide"]
  account_label           TEXT NOT NULL DEFAULT 'host',
  title                   TEXT,
  workspace_uri           TEXT,
  project_name            TEXT,
  agent_name              TEXT,               -- NULL/'' = root; else subagent role
  parent_conversation_id  TEXT,
  spawner_conversation_id TEXT,
  nesting_depth           INTEGER NOT NULL DEFAULT 0,
  is_coordinator          INTEGER NOT NULL DEFAULT 0,
  started_at              INTEGER,            -- epoch ms UTC
  last_activity_at        INTEGER,
  dominant_model          TEXT,
  status                  TEXT
);

CREATE TABLE turns (
  id                      INTEGER PRIMARY KEY,
  conversation_id         TEXT NOT NULL REFERENCES sessions(conversation_id),
  step_index              INTEGER NOT NULL,
  source_kind             TEXT NOT NULL,      -- conv_db | transcript | legacy_pb | rpc
  timestamp_ms            INTEGER,
  hour_bucket             TEXT,               -- YYYY-MM-DDTHH (local TZ for rollups)
  model_raw               TEXT,
  model_canonical         TEXT,
  model_enum              INTEGER,
  new_input_tokens        INTEGER,            -- NULL = unknown (never silently 0)
  cache_read_tokens       INTEGER,
  cache_creation_tokens   INTEGER,            -- NULL on Antigravity Gemini DBs
  thinking_tokens         INTEGER,            -- UsageMetadata field 9
  candidate_tokens        INTEGER,            -- UsageMetadata field 10
  total_output_tokens     INTEGER,            -- UsageMetadata field 3 == f9 + f10
  context_max_tokens      INTEGER,
  ttft_ns                 INTEGER,
  stream_ns               INTEGER,
  total_ns                INTEGER,
  decode_tps              REAL,
  tps_reject_reason       TEXT,
  is_checkpoint           INTEGER NOT NULL DEFAULT 0,
  is_sidechain            INTEGER NOT NULL DEFAULT 0,
  is_image_gen            INTEGER NOT NULL DEFAULT 0,
  prompt_chars            INTEGER,
  prompt_text             TEXT,               -- nullable (respect redaction config)
  error_code              TEXT,
  measurement_kind        TEXT NOT NULL,      -- observed | derived | estimated | unknown
  parser_version          INTEGER NOT NULL,
  UNIQUE(conversation_id, step_index, source_kind)
);

CREATE TABLE tool_calls (
  id               INTEGER PRIMARY KEY,
  conversation_id  TEXT NOT NULL,
  step_index       INTEGER NOT NULL,
  use_id           TEXT,
  timestamp_ms     INTEGER,
  tool_name        TEXT NOT NULL,
  mcp_server       TEXT,
  target           TEXT,                      -- Unicode-safe <= 500 chars
  is_error         INTEGER NOT NULL DEFAULT 0,
  result_tokens    INTEGER,
  is_sidechain     INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE quota_snapshots (
  id                 INTEGER PRIMARY KEY,
  account_label      TEXT NOT NULL DEFAULT 'host',
  timestamp_ms       INTEGER NOT NULL,
  group_name         TEXT NOT NULL,
  bucket_id          TEXT NOT NULL,
  window_label       TEXT NOT NULL,           -- "5h", "weekly", "daily", "<n>h/d/w"
  remaining_fraction REAL,                    -- 0.0..=1.0 (NULL if unknown)
  reset_time_ms      INTEGER,                 -- NULL if unset/epoch<=0
  disabled           INTEGER NOT NULL DEFAULT 0,
  tier_name          TEXT,
  tier_multiplier    TEXT,                    -- "5x", "20x", NULL
  source_kind        TEXT NOT NULL            -- ls_rpc | cli_usage
);

CREATE TABLE index_checkpoints (
  file_path        TEXT PRIMARY KEY,
  file_dev         INTEGER NOT NULL,
  file_ino         INTEGER NOT NULL,
  file_size        INTEGER NOT NULL,
  mtime_ns         INTEGER NOT NULL,
  wal_size         INTEGER,
  wal_mtime_ns     INTEGER,
  last_byte_offset INTEGER NOT NULL DEFAULT 0,
  last_step_index  INTEGER NOT NULL DEFAULT -1,
  parser_version   INTEGER NOT NULL,
  status           TEXT NOT NULL
);

CREATE TABLE dismissed_tips (
  tip_key      TEXT PRIMARY KEY,
  dismissed_at INTEGER NOT NULL
);

-- Trigger-maintained WITHOUT ROWID hourly rollup (fast heatmaps & range queries)
CREATE TABLE usage_hourly (
  hour_bucket       TEXT NOT NULL,
  conversation_id   TEXT NOT NULL,
  project_name      TEXT NOT NULL DEFAULT '',
  model_canonical   TEXT NOT NULL DEFAULT 'unknown',
  source_kind       TEXT NOT NULL,
  is_sidechain      INTEGER NOT NULL DEFAULT 0,
  n                 INTEGER NOT NULL DEFAULT 0,
  new_input_sum     INTEGER NOT NULL DEFAULT 0,
  cache_read_sum    INTEGER NOT NULL DEFAULT 0,
  cache_create_sum  INTEGER NOT NULL DEFAULT 0,
  thinking_sum      INTEGER NOT NULL DEFAULT 0,
  candidate_sum     INTEGER NOT NULL DEFAULT 0,
  output_sum        INTEGER NOT NULL DEFAULT 0,
  first_ts          INTEGER,
  last_ts           INTEGER,
  PRIMARY KEY (hour_bucket, conversation_id, project_name, model_canonical, source_kind, is_sidechain)
) WITHOUT ROWID;

-- External-content FTS5 (no duplicated storage)
CREATE VIRTUAL TABLE sessions_fts USING fts5(
  title, workspace_uri, prompt_text,
  content='',
  tokenize='unicode61 remove_diacritics 2'
);
```

### Covering Partial Indexes
- `idx_turns_usage ON turns(timestamp_ms, is_sidechain, model_canonical, conversation_id, new_input_tokens, cache_read_tokens, thinking_tokens, candidate_tokens, total_output_tokens) WHERE is_checkpoint = 0`
- `idx_turns_day ON turns(substr(hour_bucket, 1, 10), source_kind)`
- `idx_tools_usage ON tool_calls(timestamp_ms, tool_name, is_error, result_tokens, conversation_id, mcp_server)`
- `idx_quota_lookup ON quota_snapshots(account_label, group_name, bucket_id, timestamp_ms DESC)`

On startup, verify `usage_hourly` health (`SELECT SUM(n) FROM usage_hourly` == `SELECT COUNT(*) FROM turns WHERE is_checkpoint = 0`, ~40ms on 1M rows); rebuild atomically inside `BEGIN IMMEDIATE` if skewed or trigger SQL changed.

### Atomic Write & Locking Rules
- Always write state/cache/config files via `NamedTempFile::new_in(parent)` (or `O_EXCL|O_NOFOLLOW` mode `0600` with PID+nanos+seq) → `sync_all()` → `persist/rename()` → `parent_dir.sync_all()`.
- JSONL append+prune stores use dual sidecar `flock` (`Exclusive(sidecar) -> Exclusive(data)` for writers, `Shared(sidecar)` for readers) opened with `O_NONBLOCK | O_NOFOLLOW`.

---

## 3. Update-Safe Multi-Surface UI Architecture

### 3.1 Official Antigravity Plugin (`~/.gemini/config/plugins/agy-observer/`)
```text
agy-observer/
├── plugin.json                     # name, displayName, version, description, logo, suggestedPrompts
├── mcp_config.json                 # stdio -> agy-observer mcp (IDE/CLI keepalive + SEP-1865 MCP App)
├── pricing-catalog.json            # bundled time-phased USD/1M catalog
├── assets/logo.svg
└── sidecars/observer/
    └── sidecar.json                # command: agy-observer serve --sidecar, AUX_PANE/FULL_PANE
```

- **Sidecar Contract (`agy-sidecar`):**
  - Reads `ANTIGRAVITY_SIDECAR_WEB_PORT`, `ANTIGRAVITY_SIDECAR_UI_TOKEN`, `ANTIGRAVITY_CONVERSATION_ID`, `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, `ANTIGRAVITY_EXECUTABLE_DATA_DIR`.
  - Binds `127.0.0.1:<port>`, validates `Host` loopback + constant-time `X-Sidecar-Token` header (or `?token=`), prints **`[sidecar] listening on 127.0.0.1:{bound_port}`** to stdout and flushes.
  - Injects `window.sidecar` shim if `preload.js` is absent.
  - Capped concurrency (`MAX_ACTIVE_CONNECTIONS = 32`), strict `512 KB` request body cap.
- **Delta Protocol & Adaptive Polling (`AGY-Monitor`):**
  - `GET /api/snapshot?scope=capsule|full&stepRevision=<uuid>`:
    - Unchanged revision → `stepsUnchanged: true` (~6.7 KB).
    - Changed with matching base & `<= 128` edits (`edits * 2 < total`) → single-splice `stepDelta { base, patches }` (~22 KB on 5,000-step session).
    - Mismatch / first load → full snapshot.
  - Adaptive client delay (chained `setTimeout` after completion): `1.5s` active running full view, `2.0s` foreground idle, `8.0s` hidden window, immediate wakeup on visibility/focus.
- **MCP Server & App (`agy-mcp`):**
  - Covers **Antigravity IDE** (where `enable-sidecars = false`) and **Global Left Sidebar** via SEP-1865 `ui://observer/app.html` (`text/html;profile=mcp-app`, `entrypoints: ["aux_pane", "global"]`, CSP `default-src 'none'`, theme-synced via `--color-background-*` / `--color-text-*` / `--font-sans`).
  - Zero-token agent tools: `get_quota_status`, `get_session_telemetry`, `get_usage_report` (accept explicit `conversation_id`, never assume per-turn env var in long-lived stdio process).
  - **Lease arbitration (`window-bridge-lease.json`, TTL `12s`):** If Desktop Sidecar holds the active leader lease, MCP process forwards read-only queries to it instead of spawning a second collector.
  - **One-shot CLI guard:** Skip background collector/watcher spawn when parent cmdline is headless `agy -p` / `--print`.

### 3.2 `agy` CLI Native Integration
- **`agy-observer statusline`:** Registered in `~/.gemini/antigravity-cli/settings.json` (`statusLine: { type: "command", command: "agy-observer statusline" }`). Always exits `0` (prevents CLI's 30-failure circuit breaker), `220ms` stdin timeout, merges live stdin JSON + freshest snapshot cache. Native Rust binary eliminates Node/Windows quoting bugs!
- **`agy-observer hook` (opt-in):** `PreInvocation` hook in `~/.gemini/config/hooks.json` answering `#usage`, `#quota`, `#models`, `#heatmap`, `#steps` instantly with `terminationBehavior: "terminate"` (0 LLM tokens, 0 quota).
- **`agy-observer timer install --interval 5`:** Installs `systemd --user` timer (Linux, proper `%`/`\`/`"`/`$` escaping, `Persistent=true`) or `launchd` LaunchAgent (macOS, `gui/{uid}` domain).

### 3.3 `ratatui` TUI (`agy-observer tui`)
- Built with `ratatui 0.30` (bundled crossterm, `unicode-width`).
- Tabs: **Overview + Heatmap**, **Live Monitor & Quota**, **Models & Cost**, **Sessions & Subagents**, **Activity & Tips**.
- 7 built-in RGB themes (`tokyo-night`, `catppuccin-mocha`, `dracula`, `nord`, `gruvbox`, `github-light`, `catppuccin-latte`).
- Braille `Chart` fixes: right-pad dataset legend labels to `max_width` (no bleed-through); split `Actual` line across reset boundaries (switch 1-pt segments to `Scatter`).
- Memoized frame state (zero recomputation on idle ticks), `1s` countdown redraw, automatic re-poll when any non-full bucket crosses `reset_time`, `TestBackend` one-shot ANSI/plain output (`--once`).

### 3.4 GPUI Native Desktop App (`agy-observer-desktop`)
- **Why GPUI (Zed's Rust UI framework, NOT Discord's Electron):**
  - `gpui 0.3.0` + `gpui-component 1.2.0` (75+ polished shadcn-style components, dock layouts, virtualized tables, charts, themes) verified on crates.io and ready for Fedora Wayland/Vulkan (`wayland-client`, `fontconfig`, `freetype2`, `libxkbcommon`, Mesa Vulkan).
  - True 120 FPS GPU-accelerated rendering, ~35–60 MB RAM vs 400+ MB Electron, zero Chromium bloat, `#![forbid(unsafe_code)]`.
- **Why separate workspace binary:**
  - Antigravity's plugin UI (`sidecar.json` / MCP App) only renders embedded HTML webviews.
  - Keeping GPU deps isolated in `agy-desktop` keeps `agy-observer` tiny (~6–8 MB, `< 15 MB` RSS) and fully headless/SSH-compatible.
- **Architecture:** Background polling/watcher thread pushes immutable `Arc<DashboardSnapshot>` to the GPUI thread via channel → `cx.notify()` re-renders only dirty entities. Reads exact same `observer.db` + connects to running `agy-observer` loopback delta stream when active.

### 3.5 100% Offline Interactive HTML Report (`agy-observer html`)
- Single-file zero-CDN bundle embedded with `include_str!`.
- Single-pass template substitution (no recursive marker expansion).
- Escapes `<` → `\u003c` in inline JSON (prevents `</script>` breakout).
- Compresses plateau series with `round4` + **15-minute heartbeat** inside each boundary-delimited run.
- Custom synchronized hover crosshair plugin (`afterEvent` + `afterDraw` binary-searching sibling charts within `min(15m, 5% span)`), light/dark toggle, `Window/5h/24h/7d/30d/All` range toggles, `visibilityState`-gated 60s auto-reload.

### 3.6 UI Theme & Anti-Slop Contract (Mandatory Across All Surfaces)
- **Zero AI-slop styling:** No purple/neon gradients, no glowing cards or drop-shadow halos, no emoji labels, no hardcoded brand palettes (no baked GitHub-dark `#0d1117` or neon `#39d353` / `#d2a8ff` / `#f778ba`).
- **Antigravity Plugin (Sidecar + MCP App, Phase 5):** Strictly bind to Antigravity's live host CSS tokens (`--color-background-{primary,secondary,tertiary,info,success,warning,danger}`, `--color-text-{primary,secondary,tertiary,info,success,warning,danger}`, `--color-border-{primary,secondary}`, `--color-ring-primary`, `--font-sans`), applied dynamically via `applyHostStyleVariables` and updated live on `onhostcontextchanged`.
- **Offline HTML (`agy-observer html`):** Use those exact same `--color-*` tokens with neutral `prefers-color-scheme` system fallbacks (`Canvas`, `CanvasText`, `AccentColor` / neutral monochrome surfaces), zero hardcoded neon colors, and initial theme auto-detected from `window.matchMedia('(prefers-color-scheme: light)')`.
- **Terminal TUI (Phase 4):** Default to the native terminal ANSI palette (`Color::Reset` + standard 16-color slots) so it inherits the user's terminal theme automatically (opt-in named themes only via flag/setting).
- **GPUI Desktop App (Phase 6):** Follow OS dark/light appearance and Antigravity's active theme tokens cleanly via `gpui-component` theme tokens — zero hardcoded neon/gradient palettes.

---

## 4. Resource & Latency Budgets

| Metric | Target |
|---|---|
| `agy-observer` stripped release binary | `< 6–8 MB` |
| Idle daemon / sidecar RSS | `< 15 MB` |
| Warm CLI report (`overview`, `heatmap`, `quota`) | `< 20 ms` |
| Warm incremental re-index (no dirty files) | `< 50 ms` |
| Hot unchanged sidecar poll payload | `< 10 KB` |
| `agy-observer-desktop` (GPUI) RAM | `~35–60 MB` (120 FPS Vulkan/Wayland) |
| Extra LLM tokens spent by telemetry / MCP tools | `0` |
