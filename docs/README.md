# AGY Observer — Engineering Specification Suite

Authoritative reference and build blueprint for **AGY Observer** (`agy-observer` + `agy-observer-desktop`): a local-first, update-safe, zero-hardcoding Rust usage monitor and analytics suite for **Google Antigravity Desktop**, **Antigravity IDE**, **`agy` CLI**, and **VS Code (official extension)** — plus agent sessions, subagents, and Swarm workflows.

> [!NOTE]
> Every schema, protobuf tag, Connect-RPC endpoint, discovery order, formula, and bug warning in this directory is grounded in source-level audits of 18 cloned reference repositories and read-only inspection of live `~/.gemini/` databases on Linux (Fedora Wayland, Rust `1.100.1`). No speculative field numbers or unverified APIs are included.

---

## Core Design Principles

1. **Collector-first, single normalized store.** One Rust collector feeds one WAL-mode SQLite database (`observer.db`). The CLI, `ratatui` TUI, Antigravity Sidecar (`AUX_PANE`), MCP App (`global` / inline), offline HTML report, and GPUI desktop app all read the same normalized dataset.
2. **Update-safe by design (zero binary/asar patching).** Integrates exclusively via official Antigravity plugin contracts (`plugin.json`, `sidecars/observer/sidecar.json`, `mcp_config.json`), documented loopback Connect-RPCs (with automatic fallback to `agy -p "/usage"` and local files), and native `agy` CLI `statusLine` / opt-in `PreInvocation` hooks.
3. **Zero hardcoding for future models, pools, and prices.** Dynamically discovers model IDs, display labels, enum mappings, context limits, quota pools, window lengths, Ultra multipliers, and API pricing. Unknown models are surfaced honestly as `unknown-model-<enum>` / `unpriced` — never silently misattributed to Flash or fabricated as `$0`.
4. **Honest provenance and exact accounting.** Every metric carries an explicit `MeasurementKind` (`observed` | `derived` | `estimated` | `unknown`). Non-cached input, cache read, cache creation (nullable when absent), thinking/reasoning, and visible response output are tracked separately.
5. **Memory-safe, ultra-light, and privacy-preserving.** `#![forbid(unsafe_code)]` across the workspace. Strictly read-only against Antigravity stores. Zero credential, CSRF token, or OAuth token logging or cloud transmission.
6. **Two-binary split for maximum performance and compatibility.**
   - `agy-observer` (~6–8 MB stripped, `< 15 MB` idle RSS, zero GPU deps): headless CLI, `ratatui` TUI, Sidecar HTTP server, SEP-1865 MCP server/App, `statusLine`, `PreInvocation` hook, offline HTML generator, `systemd`/`launchd` timer.
   - `agy-observer-desktop` (GPUI `0.3.0` + `gpui-component` `1.2.0`): dedicated 120 FPS Vulkan/Metal/DX11 native desktop dashboard sharing 100% of the core crates and reading the same `observer.db` + live delta feed.

---

## Documentation Index

| # | Document | What It Covers |
|---|---|---|
| 01 | [01-repo-audit.md](./01-repo-audit.md) | Complete audit of all 18 cloned reference repos + `kenn-io/agentsview`, best ideas adopted, and 8 critical bugs/protocol quirks caught |
| 02 | [02-local-storage-and-protobuf.md](./02-local-storage-and-protobuf.md) | On-disk layouts, overlap/dedup rules, `conversation_summaries.db`, `conversations/*.db`, exact verified protobuf wire tags, `transcript.jsonl`/`transcript_full.jsonl`, WAL safety, and optional archiver |
| 03 | [03-rpc-and-discovery.md](./03-rpc-and-discovery.md) | 4-tier LS discovery, Connect-RPC wire format & streaming, exact `LanguageServerService` method/message specs, safe `agy -p "/usage"` runner, and security/redaction rules |
| 04 | [04-zero-hardcoding-engine.md](./04-zero-hardcoding-engine.md) | Dynamic model/enum/context-limit resolution, dynamic quota pools & windows, dual-layer time-phased pricing engine, multi-account isolation, and Best Account ranking |
| 05 | [05-analytics-and-algorithms.md](./05-analytics-and-algorithms.md) | Magpie Pure Decode TPS + 2% log-binned median, 10-category context breakdown, 5-reason cache-miss attribution, WLS quota forecasting & cycle overlay, heatmaps, subagent/tool attribution, and 10-rule tips engine |
| 06 | [06-architecture-and-ui.md](./06-architecture-and-ui.md) | Cargo workspace layout & dependency DAG, complete `observer.db` SQLite DDL, Sidecar/MCP App/CLI/TUI/GPUI/HTML multi-surface design, delta protocol, and performance budgets |
| 07 | [07-implementation-roadmap.md](./07-implementation-roadmap.md) | Ordered Phases 1–6 with exact crate deliverables, dependencies, resource targets, and exit gates |
| 08 | [08-testing-and-verification.md](./08-testing-and-verification.md) | Fixture design, protobuf/WAL/dedup/mock-RPC/forecast/UI tests, live read-only validation against `~/.gemini/`, benchmarks, and zero-credential-leak audit |
| 09 | [09-lessons-and-changelog.md](./09-lessons-and-changelog.md) | Persistent log of bugs caught during build/CI, live verification baselines, and cross-phase follow-up optimizations |

---

## Verified Local Environment Baseline

Recorded on Linux (Fedora, Wayland) prior to Phase 1:

- **Toolchain:** `rustc 1.100.1`, `cargo 1.100.1` (Edition 2024 ready)
- **Display & GPU stack:** `XDG_SESSION_TYPE=wayland`, `wayland-client`, `fontconfig`, `freetype2`, `libxkbcommon`, Mesa Vulkan drivers (`libvulkan_radeon`, `libvulkan_intel`, `libvulkan_nouveau`, `libvulkan_lvp`, etc.)
- **Verified crates.io versions (as of Dec 2026):** `gpui 0.3.0`, `gpui-component 1.2.0`, `gpui-kit 1.2.0`, `iced 0.14.0`, `eframe 0.38.1`, `ratatui 0.30`
- **Local Antigravity stores inspected (read-only):**
  - `~/.gemini/antigravity/`: 205 conversations (`112 .db`, `93 .pb`, `188 transcript.jsonl`, `conversation_summaries.db` with 215 rows including 10 CLI rows)
  - `~/.gemini/antigravity-cli/`: 10 conversations (`10 .db`, `6 transcript.jsonl`, `conversation_summaries.db`) — zero file overlap with `antigravity/conversations/`
  - `~/.gemini/antigravity-ide/`: 9 `.pb` files — 100% overlap with `antigravity/conversations/`
  - `~/.gemini/antigravity-backup/`: exists — excluded by default to prevent double-counting
