# AGY Observer

A fast, local-first, read-only usage and quota monitor for **Google Antigravity** (Desktop, IDE, `agy` CLI, and VS Code extension), written in pure Rust (`Edition 2024`, `#![forbid(unsafe_code)]`).

Everything reads from the same normalized local SQLite store (`~/.gemini/config/plugin_data/agy-observer/observer.db`) — one collector, zero double-counting, zero hardcoded fallback models, and zero credential logging.

![AGY Observer UI](docs/assets/observer-ui.png)

---

## What's Included

| Surface | Binary / Command | Size | Best For |
| --- | --- | --- | --- |
| **CLI + Analytics** | `agy-observer <cmd>` | ~5.0 MB | Fast terminal reports, heatmaps, exports, scripting |
| **Interactive TUI** | `agy-observer tui` | ~5.0 MB | 5-tab keyboard dashboard (native terminal colors) |
| **Offline HTML** | `agy-observer html` | ~5.0 MB | Zero-CDN shareable single-file report |
| **Antigravity Plugin** | `agy-observer install-plugin` | ~5.0 MB | Sidecar (`AUX_PANE`) + MCP App (`aux_pane` & `global`) |
| **CLI Integrations** | `statusline` / `hook` / `timer` | ~5.0 MB | Live bar in `agy` CLI, zero-token `#quota` hook, periodic sampling |
| **GPUI Desktop App** | `agy-observer-desktop` | ~23 MB | Standalone native 120 FPS Wayland GPU window |

---

## Core Guarantees

- **Read-only on `~/.gemini/`:** Opens live Antigravity SQLite databases in `?mode=ro` URI mode (handles WAL safely without modifying source files). `antigravity-backup/` is excluded by default.
- **No double-counting:** Deduplicates globally by `conversation_id` across Desktop, IDE, and CLI (`.db > transcript.jsonl > .pb`).
- **Accurate token accounting:** Verified `UsageMetadata` fields (`f9` = thinking, `f10` = candidate, `f3 == f9 + f10`). Missing fields stay `NULL`/`unknown` instead of silently becoming `0`.
- **Zero hardcoding:** No fallback model names or fake `$0` prices. Unseen models surface honestly as `unknown-model-<enum>` until resolved via transcript cross-pollination or live `GetAvailableModels` RPC.
- **No AI-slop / hardcoded themes:**
  - Web UI / Plugin / Offline HTML bind to Antigravity's `--color-*` host CSS tokens with neutral `prefers-color-scheme` fallbacks.
  - TUI uses native terminal ANSI colors (`Color::Reset` + 16-color slots) and supports `--mono` ASCII-only mode.
  - GPUI Desktop uses `gpui-component` semantic theme tokens synced with OS dark/light mode.
- **Memory & secret safety:** `#![forbid(unsafe_code)]` across the entire repo. CSRF tokens, OAuth tokens, API keys, and home paths are redacted (`[REDACTED]`).

---

## Installation

### Option 1: Download a Prebuilt Release Binary
Grab the latest binary for your OS from the [GitHub Releases](https://github.com/Vishal-770/agy-observer/releases) page:

- **Linux (`x86_64`):** `agy-observer-linux-x86_64`
- **macOS (`arm64`):** `agy-observer-macos-arm64`
- **Windows (`x86_64`):** `agy-observer-windows-x86_64.exe`

Linux / macOS:
```bash
chmod +x agy-observer-linux-x86_64
mv agy-observer-linux-x86_64 ~/.local/bin/agy-observer
agy-observer doctor
```

Verify checksum (optional):
```bash
sha256sum -c SHA256SUMS.txt --ignore-missing
```

### Option 2: Build from Source (Rust stable)
```bash
git clone https://github.com/Vishal-770/agy-observer.git
cd agy-observer
cargo build --release --locked -p agy-cli

# Binary is at: target/release/agy-observer
./target/release/agy-observer doctor
```

### Option 3: Build the Native GPUI Desktop App (Wayland / Linux)
`crates/agy-desktop` is intentionally excluded from the default workspace so `agy-observer` stays tiny (~5 MB) with zero GPU dependencies.

```bash
# Requires: wayland-devel libxkbcommon-devel fontconfig-devel freetype-devel (Fedora)
cargo build --manifest-path crates/agy-desktop/Cargo.toml --release

# Launch the native desktop window:
./crates/agy-desktop/target/release/agy-observer-desktop

# Optional headless check (prints JSON summary, no display needed):
./crates/agy-desktop/target/release/agy-observer-desktop --snapshot-check
```

---

## Quick Start & Commands

### Usage & Analytics
```bash
agy-observer                     # Overview KPIs + 16w heatmap + top models
agy-observer heatmap -w 26       # GitHub-style calendar heatmap (4..=52 weeks)
agy-observer heatmap --hours     # 7x24 day-of-week x hour-of-day rhythm
agy-observer models              # Per-model token & cache-hit breakdown
agy-observer sessions --limit 20 # Top sessions by total tokens
agy-observer session <id>        # Step-by-step breakdown for one session
agy-observer subagents           # Parent <-> subagent/Swarm token trees
agy-observer daily               # Daily rollup (also: weekly, monthly)
agy-observer tips                # Optimization tips (--dismiss <key> for 14d)
agy-observer search "<query>"    # Full-text FTS5 search over titles/workspaces
agy-observer doctor              # Roots, DB stats, sync timing, LS RPC status
```

Global filter flags work with all analytics commands:
```bash
agy-observer --since 2026-12-01 --until 2026-12-30 --model <slug> --project <name> --json
```

### Exports & Offline HTML
```bash
agy-observer export --target overview --format json   # text | json | csv | md
agy-observer export --target models --format csv
agy-observer html --out report.html -w 52             # 100% offline, zero-CDN HTML
```

### Interactive TUI
```bash
agy-observer tui                 # 5-tab interactive dashboard
agy-observer tui --once          # Render one snapshot frame and exit
agy-observer tui --mono          # Plain ASCII, zero ANSI colors
agy-observer tui --refresh-secs 30
```
TUI keys: `1`–`5` / `Tab` / `←` `→` switch tabs · `↑`/`↓`/`j`/`k` scroll · `p` cycle period · `m` cycle heatmap metric · `/` FTS5 search · `d` dismiss tip · `r` sync & refresh quota · `?` help · `q` quit.

### Quota, Statusline, Hook & Background Timer
```bash
agy-observer quota --refresh         # Live LS Connect-RPC (falls back to `agy -p /usage`)
agy-observer quota --offline         # Cached SQLite snapshots only
agy-observer quota --all-accounts    # Poll isolated profiles (~/.gemini-pro*, ~/.agy-profile*)
agy-observer statusline              # Compact one-line formatter (always exits 0)
agy-observer timer install --interval 5   # systemd --user (Linux) or launchd (macOS)
agy-observer timer status
agy-observer timer uninstall
```

---

## Install the Official Antigravity Plugin

Installs `plugin.json`, `mcp_config.json`, `sidecars/observer/sidecar.json`, `assets/logo.svg`, and a copy of `agy-observer` atomically into `~/.gemini/config/plugins/agy-observer/`:

```bash
agy-observer install-plugin
```

To uninstall plugin files (leaves `config.json` and `observer.db` untouched):
```bash
agy-observer install-plugin --uninstall
```

After installing, open **`agy-observer`** in Antigravity's Plugins / Customizations page to enable it (refresh/restart the desktop app if it does not appear immediately).

- **Antigravity Desktop:** supports both the `AUX_PANE` Sidecar (with `stepDelta` updates and `1.5s/2s/8s` adaptive polling) and the MCP App.
- **Antigravity IDE:** sidecars are disabled by default, so it uses the SEP-1865 MCP App (`ui://observer/app.html`) automatically.
- **Zero-token MCP tools:** `open_observer`, `get_quota_status`, `get_session_telemetry`, `get_usage_report` (plus app-only `observer_get_snapshot` and `observer_dismiss_tip`).

---

## How to Trigger a Release (GitHub Actions)

The release workflow at [`.github/workflows/release.yml`](.github/workflows/release.yml) automatically builds `agy-observer` for **Linux (`x86_64`)**, **macOS (`arm64`)**, and **Windows (`x86_64`)**, generates `SHA256SUMS.txt`, and publishes a GitHub Release with auto-generated release notes.

To cut a release (example: `v0.1.0`):
```bash
git checkout main
git pull --ff-only
git tag v0.1.0
git push origin v0.1.0
```

You can also run a dry-run build (without publishing a Release) from GitHub → **Actions** → **Release** → **Run workflow** (`workflow_dispatch`).

---

## Architecture & Crates

```text
crates/
├── agy-core/       # Domain types, model normalizer, pricing catalog, redactor, atomic I/O
├── agy-proto/      # Zero-alloc protobuf wire decoder + Connect 5-byte frame codec
├── agy-store/      # Normalized SQLite (WAL, trigger-maintained usage_hourly, FTS5)
├── agy-collect/    # Multi-client discovery, read-only SQLite URI opener, transcript parser
├── agy-analytics/  # Heatmaps, KPIs, TPS, tips, WLS quota forecasting, exporters, HTML
├── agy-rpc/        # Loopback LS discovery, Connect-RPC client, safe `agy /usage` fallback
├── agy-sidecar/    # Loopback HTTP server, X-Sidecar-Token, stepDelta, 12s leader lease
├── agy-mcp/        # Stdio JSON-RPC 2.0 MCP server + SEP-1865 MCP App (ui://)
├── agy-cli/        # `agy-observer` binary (CLI + ratatui TUI + plugin installer)
└── agy-desktop/    # Standalone excluded crate: `agy-observer-desktop` (GPUI + Wayland)
web/observer.html   # Single-file zero-CDN theme-synced UI (Sidecar + MCP App)
plugin/             # Official Antigravity plugin manifests & logo
docs/               # Full research & specification suite (01..09)
```

---

## Development & CI

Every PR to `main` must pass all required checks defined in [`.github/workflows/ci.yml`](.github/workflows/ci.yml):
- `fmt` (`cargo fmt --all -- --check`)
- `clippy` (`cargo clippy --workspace --all-targets --locked -- -D warnings`)
- `test` (`cargo test --workspace --locked` on Ubuntu, macOS, and Windows)
- `safety` (verifies `unsafe_code = "forbid"` and zero `unsafe` blocks in `crates/`)

Local check:
```bash
cargo fmt --all -- --check && \
cargo clippy --workspace --all-targets --locked -- -D warnings && \
cargo test --workspace --locked
```

See [`docs/README.md`](docs/README.md) for the full design and reverse-engineering specification suite.

---

## License

MIT — see [LICENSE](LICENSE).
