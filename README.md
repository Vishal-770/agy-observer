<div align="center">

<img src="plugin/assets/logo.svg" alt="AGY Observer logo" width="64" height="64" />

# AGY Observer

**An Antigravity plugin for local-first token usage, heatmaps, session & context analytics, and live quota forecasting.**

[![CI](https://github.com/Vishal-770/agy-observer/actions/workflows/ci.yml/badge.svg)](https://github.com/Vishal-770/agy-observer/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Vishal-770/agy-observer?style=flat)](https://github.com/Vishal-770/agy-observer/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-edition%202024-orange.svg)](Cargo.toml)

[Install](#install) · [Updating](#updating) · [What's Included](#whats-included) · [Guarantees](#guarantees)

</div>

<p align="center">
  <img src="docs/assets/overview.png" alt="AGY Observer plugin overview" width="880" />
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

## Install

### Quick install (recommended)

**macOS / Linux**
```bash
curl -fsSL https://raw.githubusercontent.com/Vishal-770/agy-observer/main/install.sh | sh
```

**Windows (PowerShell)**
```powershell
irm https://raw.githubusercontent.com/Vishal-770/agy-observer/main/install.ps1 | iex
```

**npm** *(Windows, macOS & Linux — installs the `agy-observer` command)*
```bash
npm i -g @agy-observer/cli
agy-observer install-plugin
```
Or one-shot without installing globally: `npx @agy-observer/cli install-plugin`

**Cargo** *(crates.io — or `cargo binstall agy-observer` for prebuilt binary)*
```bash
cargo install agy-observer
agy-observer install-plugin
```

All installers download or build `agy-observer`, verify its **SHA-256** checksum (for prebuilt downloads), and set up the plugin with `agy-observer install-plugin`.

Open **Plugins / Customizations** in Antigravity and enable **AGY Observer** (restart Antigravity if it does not appear immediately).

- **Antigravity Desktop:** Runs as a live sidecar (`AUX_PANE`) + MCP App.
- **Antigravity IDE:** Runs as a SEP-1865 MCP App (`ui://observer/app.html`).
- **Uninstall** *(keeps your local database safe)*: `agy-observer install-plugin --uninstall`

<details>
<summary><b>Manual download (GitHub Releases)</b></summary>

| Platform | Asset |
| :--- | :--- |
| **Linux** (`x86_64`) | `agy-observer-linux-x86_64` |
| **macOS** (`arm64`) | `agy-observer-macos-arm64` |
| **Windows** (`x86_64`) | `agy-observer-windows-x86_64.exe` |

Download from [GitHub Releases](https://github.com/Vishal-770/agy-observer/releases), verify with `sha256sum -c SHA256SUMS.txt --ignore-missing`, and run `agy-observer install-plugin`.

</details>

---

## Updating

Update both the binary and installed plugin bundle in one command (SHA-256 verified, never touches your local database):

```bash
agy-observer update               # Update binary + plugin
agy-observer update --check       # Check for updates only
```

Restart or reload Antigravity after updating so the sidecar launches the new binary.

---

## What's Included

- **Overview** — KPI summary bar, live quota pools & burn-rate forecast, context window split & growth chart, yearly token heatmap, 7×24 hourly rhythm, and top models.
- **Skills & Plugins** — Installed `SKILL.md` scan with per-turn & cumulative estimates, category filters, and per-plugin rollups.
- **Tools & MCP** — Grouped MCP servers, observed tool schema token counts, and system prompt breakdown.
- **Sessions** — Searchable, sortable session list with pagination and a **dedicated analytics page per session** (`#/session/<id>`).
- **Models & Tips** — Per-model efficiency breakdown and dismissible optimization tips.
- **MCP tools** — `open_observer`, `get_quota_status`, `get_session_telemetry`, `get_usage_report`.

> *Standalone surfaces (TUI, native desktop app, and additional CLI integrations) are still in progress and not part of the main plugin release yet.*

---

## Guarantees

- **Read-only on `~/.gemini/`:** Opens source SQLite databases in `?mode=ro` URI mode (WAL-safe) and excludes `antigravity-backup/` by default.
- **No double-counting:** Deduplicates globally by `conversation_id` across Desktop, IDE, and CLI.
- **Theme-synced:** Binds directly to Antigravity's `--color-*` host theme tokens with neutral light/dark fallbacks.
- **Safe & local-first:** `#![forbid(unsafe_code)]`, zero credential logging, and all data stays in `~/.gemini/config/plugin_data/agy-observer/observer.db`.

---

## Contributing & License

```bash
cargo fmt --all -- --check && \
cargo clippy --workspace --all-targets --locked -- -D warnings && \
cargo test --workspace --locked
```

See [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/README.md](docs/README.md). Licensed under [MIT](LICENSE).
