# AGY Observer

An **Antigravity plugin** for local-first, read-only token usage, heatmaps, session & context analytics, live quota forecasting, and one-command SHA-256 verified updates. Built in pure Rust (`Edition 2024`, `#![forbid(unsafe_code)]`).

> **Status:** The **Antigravity Plugin** (`install-plugin`), its **live dashboard & MCP App**, and **self-update** (`agy-observer update`) are **ready to install and use**. Other surfaces (standalone TUI, GPUI desktop app, offline HTML export, statusline/hook/timer) are currently in the **building & testing phase**.

All data stays local in one normalized SQLite database (`~/.gemini/config/plugin_data/agy-observer/observer.db`) — zero double-counting, zero hardcoded fallback models, and zero credential logging.

![AGY Observer UI](docs/assets/observer-ui.png)

---

## What's Ready vs. In Development

| Feature / Surface | Command | Status |
| --- | --- | --- |
| **Antigravity Plugin** | `agy-observer install-plugin` | **Ready** — Sidecar (`AUX_PANE`) + MCP App (`ui://observer/app.html`) + multi-tab dashboard |
| **Self-Update** | `agy-observer update` | **Ready** — SHA-256 verified upgrade for both binary and plugin bundle |
| **Plugin Diagnostics & Context** | `agy-observer doctor` / `context` / `quota` | **Ready** — Sync health, live context split, quota & burn-rate forecast |
| **Interactive TUI** | `agy-observer tui` | *In building / testing* |
| **GPUI Desktop App** | `agy-observer-desktop` | *In building / testing* |
| **Offline HTML & Exports** | `agy-observer html` / `export` | *In building / testing* |
| **CLI Integrations** | `statusline` / `hook` / `timer` | *In building / testing* |

---

## 1. Install the Plugin

### Step 1 — Download `agy-observer`
Download the latest release binary for your OS from [GitHub Releases](https://github.com/Vishal-770/agy-observer/releases):

- **Linux (`x86_64`):** `agy-observer-linux-x86_64`
- **macOS (`arm64`):** `agy-observer-macos-arm64`
- **Windows (`x86_64`):** `agy-observer-windows-x86_64.exe`

**Linux / macOS:**
```bash
chmod +x agy-observer-linux-x86_64
mv agy-observer-linux-x86_64 ~/.local/bin/agy-observer
agy-observer doctor
```

**Windows (PowerShell):**
Move `agy-observer-windows-x86_64.exe` into a directory on your `PATH` (renamed to `agy-observer.exe`) and run:
```powershell
agy-observer doctor
```

**Verify SHA-256 checksum (optional):**
```bash
sha256sum -c SHA256SUMS.txt --ignore-missing
```

### Step 2 — Install & enable in Antigravity
```bash
agy-observer install-plugin
```

This atomically installs the bundle into `~/.gemini/config/plugins/agy-observer/`:
- `plugin.json`
- `mcp_config.json` (with resolved absolute binary path)
- `sidecars/observer/sidecar.json` (with resolved absolute binary path)
- `assets/logo.svg`
- `bin/agy-observer`

Open Antigravity's **Plugins / Customizations** page and enable **AGY Observer** (restart Antigravity if it does not show up immediately).

- **Antigravity Desktop:** Runs both the `AUX_PANE` sidecar (live `stepDelta` updates) and the MCP App.
- **Antigravity IDE:** Automatically uses the SEP-1865 MCP App (`ui://observer/app.html`).
- **Dashboard tabs:** Overview, Skills & Plugins, Tools & MCP, Sessions (with dedicated per-session detail pages at `#/session/<id>`), and Models & Tips.
- **MCP tools:** `open_observer`, `get_quota_status`, `get_session_telemetry`, `get_usage_report`.

**Uninstall plugin** (keeps `config.json` and `observer.db` safe):
```bash
agy-observer install-plugin --uninstall
```

### Build from Source (optional, Rust stable)
```bash
git clone https://github.com/Vishal-770/agy-observer.git
cd agy-observer
cargo build --release --locked -p agy-cli
cp target/release/agy-observer ~/.local/bin/agy-observer
agy-observer install-plugin
```

---

## 2. Updating (`agy-observer update`)

Updating is a core built-in feature. Pull the latest GitHub Release in one command — verifies SHA-256 against `SHA256SUMS.txt` before replacing the binary, and refreshes the installed plugin bundle with the new release's manifests:

```bash
agy-observer update               # Download, verify SHA-256, update binary + plugin
agy-observer update --check       # Check only without installing
agy-observer update --skip-plugin # Update binary only
```

Your existing `observer.db` and `config.json` are never touched. Restart or reload Antigravity after updating so the plugin sidecar loads the new binary.

---

## 3. Experimental / In Building Phase

> These surfaces exist in the repository for early development and testing. They are **not yet recommended as primary installs**.

### Interactive TUI (building / testing)
```bash
agy-observer tui                    # 5-tab interactive dashboard
agy-observer tui --once             # Render one frame and exit
agy-observer tui --mono             # Plain ASCII, zero ANSI colors
agy-observer tui --refresh-secs 30  # Custom refresh interval
```

### Native GPUI Desktop App (building / testing, Wayland / Linux)
`crates/agy-desktop` is excluded from the default workspace so `agy-observer` stays small with zero GPU dependencies.

```bash
# Fedora system packages:
# sudo dnf install wayland-devel libxkbcommon-devel fontconfig-devel freetype-devel

cargo build --manifest-path crates/agy-desktop/Cargo.toml --release
./crates/agy-desktop/target/release/agy-observer-desktop
```

### Additional CLI, Export & Hook Commands (building / testing)
```bash
agy-observer doctor                         # Roots, DB stats, sync timing, LS RPC status
agy-observer context [id]                   # Live context breakdown (skills, plugins, MCP, tools)
agy-observer quota --refresh                # Live LS Connect-RPC (fallback: `agy -p /usage`)
agy-observer heatmap -w 26                  # GitHub-style calendar heatmap (4..=52 weeks)
agy-observer models                         # Per-model token & cache-hit breakdown
agy-observer sessions --limit 20            # Top sessions by total tokens
agy-observer html --out report.html -w 52   # Single-file offline HTML dashboard
agy-observer export --target overview --format json
agy-observer statusline                     # One-line formatter
agy-observer timer install --interval 5     # systemd --user (Linux) or launchd (macOS)
```

*(To iterate on `web/observer.html` without rebuilding, set `AGY_OBSERVER_APP_HTML=/path/to/web/observer.html`.)*

---

## Core Guarantees

- **Read-only on `~/.gemini/`:** Opens source SQLite DBs in `?mode=ro` URI mode (WAL-safe). Excludes `antigravity-backup/` by default.
- **No double-counting:** Deduplicates globally by `conversation_id` across Desktop, IDE, and CLI (`.db > transcript.jsonl > .pb`).
- **Accurate token accounting:** Uses verified `UsageMetadata` fields (`f9` thinking, `f10` candidate, `f3 == f9 + f10`). Missing fields stay `NULL`/`unknown`.
- **Zero hardcoding & theme-synced:** No fallback model names or fake `$0` prices. Web UI binds to host `--color-*` CSS variables with neutral `Canvas`/`CanvasText` fallbacks.
- **Memory & secret safety:** `#![forbid(unsafe_code)]` workspace-wide. Redacts CSRF/OAuth tokens, API keys, and home paths.

---

## Releases, Architecture & CI

### Cutting a Release
The workflow at [`.github/workflows/release.yml`](.github/workflows/release.yml) builds Linux (`x86_64`), macOS (`arm64`), and Windows (`x86_64`) binaries, generates `SHA256SUMS.txt`, and publishes a GitHub Release on any `v*` tag:

```bash
git checkout main && git pull --ff-only
git tag -a v0.2.0 -m "Release v0.2.0"
git push origin v0.2.0
```

### Repository Layout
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

See [`docs/README.md`](docs/README.md) for the full design documentation.

## License

MIT — see [LICENSE](LICENSE).
