<div align="center">

<img src="plugin/assets/logo.svg" alt="AGY Observer logo" width="64" height="64" />

# AGY Observer

**Local-first token usage, heatmaps, session & context analytics, live quota forecasting, and one-command updates for Google Antigravity.**

[![CI](https://github.com/Vishal-770/agy-observer/actions/workflows/ci.yml/badge.svg)](https://github.com/Vishal-770/agy-observer/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Vishal-770/agy-observer?style=flat)](https://github.com/Vishal-770/agy-observer/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-edition%202024-orange.svg)](Cargo.toml)

[Install](#install) · [Updating](#updating) · [What's Inside](#whats-ready) · [In Development](#in-development) · [Guarantees](#guarantees)

</div>

> **Current Status:** **AGY Observer** is released and ready to install as an **Antigravity Plugin** with built-in SHA-256 verified **self-update** (`agy-observer update`). Other surfaces (standalone TUI, GPUI desktop app, offline HTML export, statusline/hook/timer) are currently in the **building & testing phase**.

<p align="center">
  <img src="docs/assets/overview.png" alt="AGY Observer overview dashboard" width="880" />
</p>

## Screenshots

| **Sessions** | **Dedicated Session Page (`#/session/<id>`)** |
| :---: | :---: |
| <img src="docs/assets/sessions.png" alt="Sessions tab with sorting and search" width="440" /> | <img src="docs/assets/session-detail.png" alt="Dedicated session analytics page" width="440" /> |

<p align="center">
  <strong>Skills &amp; Plugins</strong><br />
  <img src="docs/assets/skills-plugins.png" alt="Skills and Plugins token breakdown" width="880" />
</p>

---

## What's Ready

| Feature | Command | Status |
| :--- | :--- | :--- |
| **Antigravity Plugin** | `agy-observer install-plugin` | **Ready** — Live sidecar (`AUX_PANE`), MCP App (`ui://observer/app.html`), and multi-tab dashboard |
| **Self-Update** | `agy-observer update` | **Ready** — Downloads latest release, verifies SHA-256, updates binary + plugin atomically |
| **Diagnostics & Live Context** | `agy-observer doctor` / `context` / `quota` | **Ready** — Sync health, live context split, quota & burn-rate forecast |
| **Standalone TUI** | `agy-observer tui` | *In building / testing* |
| **GPUI Desktop App** | `agy-observer-desktop` | *In building / testing* |
| **Offline HTML & Exports** | `agy-observer html` / `export` | *In building / testing* |
| **CLI Integrations** | `statusline` / `hook` / `timer` | *In building / testing* |

### Dashboard Tabs (Plugin UI)
- **Overview** — KPI summary bar, live quota pools & burn-rate forecast, context window split & growth chart, yearly token heatmap, 7×24 hourly rhythm, and top models.
- **Skills & Plugins** — Installed `SKILL.md` scan with per-turn & cumulative estimates, category filters, and per-plugin rollups.
- **Tools & MCP** — Grouped MCP servers, exact observed tool schema token counts, and system prompt section breakdown.
- **Sessions** — Full searchable session list with sorting (`Tokens`, `Recent`, `Turns`, `Cache hit %`), pagination, and a **dedicated page per session** (`#/session/<id>`) with step charts, per-model breakdown, plugins/MCP/skills/tools distribution, and paginated step logs.
- **Models & Tips** — Per-model efficiency table and dismissible optimization tips.

---

## Install

### 1. Download `agy-observer`

Grab the prebuilt binary for your OS from [GitHub Releases](https://github.com/Vishal-770/agy-observer/releases):

| Platform | Asset |
| :--- | :--- |
| **Linux** (`x86_64`) | `agy-observer-linux-x86_64` |
| **macOS** (`arm64`) | `agy-observer-macos-arm64` |
| **Windows** (`x86_64`) | `agy-observer-windows-x86_64.exe` |

**Linux / macOS**
```bash
chmod +x agy-observer-linux-x86_64
mv agy-observer-linux-x86_64 ~/.local/bin/agy-observer
agy-observer doctor
```

**Windows (PowerShell)**
Rename `agy-observer-windows-x86_64.exe` to `agy-observer.exe`, place it in a folder on your `PATH`, and run:
```powershell
agy-observer doctor
```

*(Optional)* Verify checksums before running:
```bash
sha256sum -c SHA256SUMS.txt --ignore-missing
```

### 2. Install & Enable the Antigravity Plugin

```bash
agy-observer install-plugin
```

This atomically installs the bundle into `~/.gemini/config/plugins/agy-observer/` with resolved absolute binary paths:
- `plugin.json`
- `mcp_config.json`
- `sidecars/observer/sidecar.json`
- `assets/logo.svg`
- `bin/agy-observer`

Open **Plugins / Customizations** in Antigravity and enable **AGY Observer** (restart Antigravity if it does not appear immediately).

- **Antigravity Desktop:** Uses the `AUX_PANE` sidecar with live `stepDelta` updates + MCP App.
- **Antigravity IDE:** Uses the SEP-1865 MCP App (`ui://observer/app.html`).
- **MCP tools exposed:** `open_observer`, `get_quota_status`, `get_session_telemetry`, `get_usage_report`.

**Uninstall** *(preserves `config.json` and `observer.db`)*:
```bash
agy-observer install-plugin --uninstall
```

<details>
<summary><b>Build from source (optional, Rust stable)</b></summary>

```bash
git clone https://github.com/Vishal-770/agy-observer.git
cd agy-observer
cargo build --release --locked -p agy-cli
cp target/release/agy-observer ~/.local/bin/agy-observer
agy-observer install-plugin
```

</details>

---

## Updating

Updating is a core built-in feature. Keep both the binary and installed plugin bundle current in one command:

```bash
agy-observer update               # Download, verify SHA-256, update binary + plugin
agy-observer update --check       # Check for a newer release without installing
agy-observer update --skip-plugin # Update the binary only
```

- Verifies the downloaded artifact against `SHA256SUMS.txt` before replacing anything.
- Never touches `~/.gemini/config/plugin_data/agy-observer/observer.db` or `config.json`.
- Restart or reload Antigravity after updating so the sidecar launches the new binary.

---

## In Development

> The surfaces below exist in the repository for active development and testing. They are **not yet recommended as primary installs**.

<details>
<summary><b>View experimental commands (TUI, GPUI desktop app, CLI exports, hooks)</b></summary>

### Interactive TUI
```bash
agy-observer tui                    # 5-tab terminal dashboard
agy-observer tui --once             # Render one frame and exit
agy-observer tui --mono             # Plain ASCII, no ANSI colors
agy-observer tui --refresh-secs 30  # Custom refresh interval
```

### Native GPUI Desktop App (Wayland / Linux)
Excluded from the default workspace so `agy-observer` stays lightweight with zero GPU dependencies.
```bash
# Fedora packages:
# sudo dnf install wayland-devel libxkbcommon-devel fontconfig-devel freetype-devel

cargo build --manifest-path crates/agy-desktop/Cargo.toml --release
./crates/agy-desktop/target/release/agy-observer-desktop
```

### Extra CLI, Export & Hook Commands
```bash
agy-observer heatmap -w 26                  # GitHub-style calendar heatmap (4..=52 weeks)
agy-observer models                         # Per-model token & cache-hit breakdown
agy-observer sessions --limit 20            # Top sessions by total tokens
agy-observer html --out report.html -w 52   # Single-file offline HTML dashboard
agy-observer export --target overview --format json
agy-observer statusline                     # One-line status formatter
agy-observer timer install --interval 5     # systemd --user (Linux) or launchd (macOS)
```

*To iterate on `web/observer.html` without rebuilding, set `AGY_OBSERVER_APP_HTML=/path/to/web/observer.html`.*

</details>

---

## Guarantees

- **Strictly read-only on `~/.gemini/`:** Opens source SQLite databases with `?mode=ro` URI mode (WAL-safe). Excludes `antigravity-backup/` by default.
- **Zero double-counting:** Deduplicates globally by `conversation_id` across Desktop, IDE, and CLI (`.db > transcript.jsonl > .pb`).
- **Accurate token accounting:** Uses verified `UsageMetadata` fields (`f9` thinking, `f10` candidate, `f3 == f9 + f10`). Missing fields remain `NULL`/`unknown`.
- **Zero hardcoding & theme-synced:** No fallback model names or fake `$0` prices. Web UI binds directly to host `--color-*` CSS tokens with neutral `Canvas`/`CanvasText` fallbacks.
- **Memory & secret safety:** `#![forbid(unsafe_code)]` workspace-wide. Redacts CSRF/OAuth tokens, API keys, and home paths.

---

## Architecture & Contributing

```text
crates/
├── agy-core/       # Domain types, model normalizer, pricing, redactor, atomic I/O
├── agy-proto/      # Protobuf wire decoder + Connect 5-byte frame codec
├── agy-store/      # SQLite store (WAL, usage_hourly trigger, FTS5)
├── agy-collect/    # Multi-client discovery, read-only SQLite opener, transcript parser
├── agy-analytics/  # Heatmaps, KPIs, TPS, tips, quota forecasting, exports, HTML
├── agy-rpc/        # Loopback LS discovery, Connect-RPC client, `agy /usage` fallback
├── agy-sidecar/    # Loopback HTTP server, X-Sidecar-Token, stepDelta, leader lease
├── agy-mcp/        # Stdio JSON-RPC 2.0 MCP server + SEP-1865 MCP App
├── agy-cli/        # `agy-observer` binary (plugin installer, updater, CLI, experimental TUI)
└── agy-desktop/    # Experimental standalone crate: `agy-observer-desktop` (GPUI + Wayland)
web/observer.html   # Single-file theme-synced plugin UI (embedded via include_str!)
plugin/             # Antigravity plugin manifests & logo
docs/               # Design & specification suite (01..09)
```

### Local CI Check
```bash
cargo fmt --all -- --check && \
cargo clippy --workspace --all-targets --locked -- -D warnings && \
cargo test --workspace --locked
```

### Cutting a Release
[`.github/workflows/release.yml`](.github/workflows/release.yml) builds Linux (`x86_64`), macOS (`arm64`), and Windows (`x86_64`) binaries, generates `SHA256SUMS.txt`, and publishes a GitHub Release on any `v*` tag:

```bash
git checkout main && git pull --ff-only
git tag -a v0.2.0 -m "Release v0.2.0"
git push origin v0.2.0
```

See [docs/README.md](docs/README.md) for design specs and [CONTRIBUTING.md](CONTRIBUTING.md) to contribute.

## License

MIT — see [LICENSE](LICENSE).
