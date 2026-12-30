# AGY Observer

[![CI](https://github.com/Vishal-770/agy-observer/actions/workflows/ci.yml/badge.svg)](https://github.com/Vishal-770/agy-observer/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Local-first, zero-hardcoding, memory-safe Rust (`#![forbid(unsafe_code)]`) usage and quota monitor for **Google Antigravity Desktop**, **Antigravity IDE**, **`agy` CLI**, and **VS Code (official extension)** — including agent sessions and subagents.

## Core Principles

- **Single normalized local store:** One collector feeds one WAL-mode SQLite database (`observer.db`) with trigger-maintained hourly rollups and FTS5 search.
- **Strictly read-only against Antigravity data:** Opens local DBs via percent-encoded `file:...?mode=ro` URIs; never mutates client stores or logs credentials.
- **Zero hardcoding for future models & pools:** Dynamically learns `model_enum -> slug` mappings across sessions (and live RPC in Phase 3); emits honest `unknown-model-<enum>` / `unpriced` values rather than fabricating data.
- **Update-safe integration:** Uses official Antigravity plugin contracts (`sidecar.json` + SEP-1865 MCP App) with zero binary/`app.asar` patching.
- **Cross-platform & ultra-light:** Pure safe Rust (Edition 2024), optional 120 FPS GPUI desktop app in a separate workspace binary.

## Architecture & Specs

Full source-grounded engineering specifications live in [`docs/README.md`](docs/README.md):

1. [Repository Audit & 8 Critical Bugs Caught](docs/01-repo-audit.md)
2. [Local Storage Formats & Verified Protobuf Wire Schemas](docs/02-local-storage-and-protobuf.md)
3. [Language Server Discovery, Connect-RPC & Safe CLI Fallback](docs/03-rpc-and-discovery.md)
4. [Zero-Hardcoding Engine](docs/04-zero-hardcoding-engine.md)
5. [Analytics Engines, Formulas & Algorithms](docs/05-analytics-and-algorithms.md)
6. [Cargo Architecture, SQLite DDL & Multi-Surface UI](docs/06-architecture-and-ui.md)
7. [Phased Implementation Roadmap](docs/07-implementation-roadmap.md)
8. [Testing, Accuracy Validation & Benchmark Plan](docs/08-testing-and-verification.md)

## Status

- **Phase 1 (Complete):** `agy-core`, `agy-proto`, `agy-store`, `agy-collect` — verified with 0-token delta against live read-only `~/.gemini/` stores.
- **Upcoming:** Phase 2 (`agy-analytics` + `agy-cli`), Phase 3 (`agy-rpc` + quota forecasting), Phase 4 (`ratatui` TUI), Phase 5 (Antigravity Sidecar + MCP App plugin), Phase 6 (`agy-desktop` GPUI app).

## Development

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Verify read-only against your local `~/.gemini/` data (writes only to a temporary DB):

```bash
cargo run --release -p agy-collect --example verify_local
```

## License

MIT — see [LICENSE](LICENSE).
