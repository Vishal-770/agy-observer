# GEMINI.md — AGY Observer Engineering Rules

Follow these rules on **every** task in this repository.

## 1. Check Reference Repos & Docs Before Guessing
Whenever you are unsure about **reading, writing, parsing, RPC schemas, fallback chains, titles, project attribution, subagent links, or token fields**, stop and check our research docs and reference repositories first — **never invent fields or guess formats**:

- **Local research docs:** `docs/01-repo-audit.md` through `docs/08-testing-and-verification.md`
- **Reference repositories:**
  - `yuhuan-dev/antigravity-usage-monitor` — cross-client architecture & discovery
  - `rhymesofrivia/antigravity-token-usage-tracker` — transcript parsing & incremental cache
  - `ddarkr/antigravity-token-monitor` — VS Code extension, RPC & session recovery
  - `infinitex233/AGY-Monitor` — live telemetry, TTFT, TPS, cache ratio & context channels
  - `Sethu-madhav/antigravity-usage` — `UsageMetadata` fields (`f9`/`f10`), `gen_metadata` anchors, heatmaps
  - `lolerco/agy-dashboard` — `transcript_full.jsonl` lazy resolver & title tag stripping
  - `NaxonM/agy-token-monitor` — `daemon/*.json` discovery & MCP contract
  - `izomondo/antimetro` — official Antigravity sidecar (`AUX_PANE`, `X-Sidecar-Token`, `stepDelta`)
  - `jkfujinami/antigravity-client` — Connect-RPC methods & protobuf schemas (`GetCascadeTrajectory*`, `TokenBreakdown`, `QuotaSummary`)
  - `mesomya/openusage-windows` — LS discovery & Connect-RPC quota protocol
  - `orrisroot/agy-usage` — Rust CLI, atomic cache writes, account isolation

When local data looks empty or unexpected, **inspect the actual local read-only schema/tables/RPC response** (without printing any tokens or secrets) before writing a fallback.

## 2. Always Write Proper Tests
Every bug fix, parser change, fallback chain, rollup, or RPC decoder **must** ship with targeted tests so nothing regresses:
- Test the exact bug / edge case (empty fields, missing tags, nested depth `2+`, cycle guards, zero double-counting, truncation, unknown enums).
- Run all checks locally before pushing:
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets --locked -- -D warnings
  cargo test --workspace --locked
  ```

## 3. Always Review Code & Attach UI Screenshots on PRs
After opening or pushing to a PR:
1. Wait for all **7 CI checks** to pass (`fmt`, `clippy`, `safety`, `test` on Ubuntu/macOS/Windows, GitGuardian).
2. **Run a review agent** (invoke the `code-reviewer` subagent on the PR diff) to catch bugs, dead code, duplicate functions, undefined CSS variables, type mismatches, hardcoded fallbacks, and accidental credential exposure — and fix real issues before merging.
3. **Attach actual UI screenshots (using dummy data only!)** to the PR description (or a PR comment) whenever you change UI (`crates/agy-sidecar/src/assets/observer.html`, layouts, charts, tables, theme tokens, or logo). **Never** commit or post screenshots containing real personal project names, session titles, conversation IDs, or credentials — always generate/seed dummy demo data for public screenshots.
4. Never push directly to `main` and never merge unreviewed/failing PRs.

## 4. Core Product & Safety Guarantees
- **Strictly read-only on `~/.gemini/`** (`?mode=ro` SQLite URI, WAL-safe). Exclude `antigravity-backup/` by default.
- **`#![forbid(unsafe_code)]`** workspace-wide.
- **Zero credential logging:** never print, commit, or expose CSRF tokens, OAuth tokens, API keys, or home paths.
- **Zero hardcoded fallback models or fake `$0` prices:** unknown enums emit `unknown-model-<enum>`; missing token fields stay `NULL`/`unknown`, never silently coerced to `0`.
- **No double-counting:** deduplicate globally by `conversation_id` across Desktop, IDE, and CLI; roll subagents into their root parent session exactly once.
- **Theme-synced, anti-slop UI:** bind `crates/agy-sidecar/src/assets/observer.html` to Antigravity `--color-*` host tokens with neutral `Canvas`/`CanvasText` fallbacks. No neon gradients, emoji labels, or inline layout clutter. Always use `--line` (never undefined `--border`).

## 5. Release Hygiene
- Keep `Cargo.toml`, `Cargo.lock`, `plugin/plugin.json`, and `npm/package.json` at the exact same version before tagging `v*` (otherwise `agy-observer update` loops).
- Keep the README focused strictly on the **Antigravity plugin** and `agy-observer update`; note standalone surfaces (TUI, desktop app, extra CLI integrations) as in progress.
