# AGY Observer

Local-first, read-only token usage, heatmap, and live quota monitor for **Google Antigravity** (Desktop, IDE, `agy` CLI, and VS Code extension). Built in pure Rust (`Edition 2024`, `#![forbid(unsafe_code)]`).

All surfaces share one normalized SQLite database (`~/.gemini/config/plugin_data/agy-observer/observer.db`) — zero double-counting, zero hardcoded fallback models, and zero credential logging.

![AGY Observer UI](docs/assets/observer-ui.png)

---

## Surfaces at a Glance

| Surface | How to Run | Notes |
| --- | --- | --- |
| **CLI** | `agy-observer` | Usage reports, heatmaps, quotas, exports (~5 MB binary) |
| **Antigravity Plugin** | `agy-observer install-plugin` | Sidecar (`AUX_PANE`) + MCP App (`ui://observer/app.html`) |
| **Interactive TUI** | `agy-observer tui` | 5-tab terminal dashboard (native ANSI / `--mono`) |
| **Offline HTML** | `agy-observer html` | Zero-CDN, single-file shareable dashboard |
| **CLI Integrations** | `statusline` / `hook` / `timer` | Live bar, zero-token `#quota` hook, periodic sampling |
| **GPUI Desktop App** | `agy-observer-desktop` | Standalone native Wayland GPU window (separate crate) |

---

## 1. Install the CLI (`agy-observer`)

### Prebuilt Binary (recommended)
Download the latest release for your OS from [GitHub Releases](https://github.com/Vishal-770/agy-observer/releases):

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

### Build from Source (Rust stable)
```bash
git clone https://github.com/Vishal-770/agy-observer.git
cd agy-observer
cargo build --release --locked -p agy-cli
cp target/release/agy-observer ~/.local/bin/agy-observer
agy-observer doctor
```

---

## 2. Install the Antigravity Plugin

Once `agy-observer` is installed:

```bash
agy-observer install-plugin
```

This atomically installs the bundle into `~/.gemini/config/plugins/agy-observer/`:
- `plugin.json`
- `mcp_config.json` (with resolved absolute binary path)
- `sidecars/observer/sidecar.json` (with resolved absolute binary path)
- `assets/logo.svg`
- `bin/agy-observer`

**Enable it:** Open Antigravity's **Plugins / Customizations** page and enable **AGY Observer** (restart Antigravity if it does not show up immediately).

- **Antigravity Desktop:** Runs both the `AUX_PANE` sidecar (live `stepDelta` updates) and the MCP App.
- **Antigravity IDE:** Automatically uses the SEP-1865 MCP App (`ui://observer/app.html`).
- **MCP tools:** `open_observer`, `get_quota_status`, `get_session_telemetry`, `get_usage_report`.

**Uninstall plugin** (keeps `config.json` and `observer.db` safe):
```bash
agy-observer install-plugin --uninstall
```

---

## 3. Install the Native GPUI Desktop App (Wayland / Linux)

`crates/agy-desktop` is intentionally excluded from the default workspace so `agy-observer` stays small with zero GPU dependencies.

```bash
# Fedora system packages:
# sudo dnf install wayland-devel libxkbcommon-devel fontconfig-devel freetype-devel

cargo build --manifest-path crates/agy-desktop/Cargo.toml --release
./crates/agy-desktop/target/release/agy-observer-desktop
```

Headless check (prints JSON summary, no display required):
```bash
./crates/agy-desktop/target/release/agy-observer-desktop --snapshot-check
```

---

## 4. Interactive TUI

```bash
agy-observer tui                    # 5-tab interactive dashboard
agy-observer tui --once             # Render one frame and exit
agy-observer tui --mono             # Plain ASCII, zero ANSI colors
agy-observer tui --refresh-secs 30  # Custom refresh interval
```

**Keys:** `1`–`5` / `Tab` / `←` `→` switch tabs · `j`/`k` or `↑`/`↓` scroll · `p` period · `m` heatmap metric · `/` search · `d` dismiss tip · `r` refresh · `?` help · `q` quit.

---

## 5. Offline HTML, CLI & Quota Commands

### Usage & Analytics
```bash
agy-observer                     # Overview KPIs + heatmap + top models
agy-observer heatmap -w 26       # GitHub-style calendar heatmap (4..=52 weeks)
agy-observer heatmap --hours     # 7x24 hour-of-day rhythm
agy-observer models              # Per-model token & cache-hit breakdown
agy-observer sessions --limit 20 # Top sessions by total tokens
agy-observer session <id>        # Step-by-step breakdown for one session
agy-observer subagents           # Parent <-> subagent token trees
agy-observer daily               # Daily rollup (also: weekly, monthly)
agy-observer tips                # Optimization tips (--dismiss <key> for 14d)
agy-observer search "<query>"    # Full-text FTS5 search
agy-observer doctor              # Roots, DB stats, sync timing, LS RPC status
```

Global filters work on all analytics commands:
```bash
agy-observer --since 2026-12-01 --until 2026-12-30 --model <slug> --project <name> --json
```

### Exports & Offline HTML
```bash
agy-observer export --target overview --format json   # text | json | csv | md
agy-observer export --target models --format csv
agy-observer html --out report.html -w 52             # 100% offline HTML dashboard
```

### Quota, Statusline, Hook & Timer
```bash
agy-observer quota --refresh              # Live LS Connect-RPC (fallback: `agy -p /usage`)
agy-observer quota --offline              # Cached SQLite snapshots only
agy-observer quota --all-accounts         # Poll ~/.gemini-pro* / ~/.agy-profile*
agy-observer statusline                   # One-line formatter (always exits 0)
agy-observer timer install --interval 5   # systemd --user (Linux) or launchd (macOS)
agy-observer timer status
agy-observer timer uninstall
```

---

## 6. Updating

Update to the latest GitHub Release in one command (verifies SHA-256 against `SHA256SUMS.txt` before replacing the binary, and refreshes the installed plugin bundle with the new release's own manifests):

```bash
agy-observer update               # Download, verify SHA-256, update CLI + plugin
agy-observer update --check       # Check only without installing
agy-observer update --skip-plugin # Update CLI binary only
```

Your existing `observer.db` and `config.json` are never touched. Restart or reload Antigravity after updating so the plugin sidecar runs the new binary.

*(To iterate on `web/observer.html` without rebuilding, set `AGY_OBSERVER_APP_HTML=/path/to/web/observer.html`.)*

---

## Core Guarantees

- **Read-only on `~/.gemini/`:** Opens source SQLite DBs in `?mode=ro` URI mode (WAL-safe). Excludes `antigravity-backup/` by default.
- **No double-counting:** Deduplicates globally by `conversation_id` across Desktop, IDE, and CLI (`.db > transcript.jsonl > .pb`).
- **Accurate token accounting:** Uses verified `UsageMetadata` fields (`f9` thinking, `f10` candidate, `f3 == f9 + f10`). Missing fields stay `NULL`/`unknown`.
- **Zero hardcoding & theme-synced:** No fallback model names or fake `$0` prices. Web UI binds to host `--color-*` CSS variables with neutral `Canvas`/`CanvasText` fallbacks; TUI uses native terminal colors; Desktop uses `gpui-component` semantic tokens.
- **Memory & secret safety:** `#![forbid(unsafe_code)]` workspace-wide. Redacts CSRF/OAuth tokens, API keys, and home paths.

---

## Releases, Architecture & CI

### Cutting a Release
The workflow at [`.github/workflows/release.yml`](.github/workflows/release.yml) builds Linux (`x86_64`), macOS (`arm64`), and Windows (`x86_64`) binaries, generates `SHA256SUMS.txt`, and publishes a GitHub Release on any `v*` tag:

```bash
git checkout main && git pull --ff-only
git tag -a v0.1.4 -m "Release v0.1.4"
git push origin v0.1.4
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
├── agy-cli/        # `agy-observer` binary (CLI, TUI, plugin installer, updater)
└── agy-desktop/    # Standalone crate: `agy-observer-desktop` (GPUI + Wayland)
web/observer.html   # Single-file theme-synced UI (embedded via include_str!)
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
