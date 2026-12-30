# 08 — Testing, Accuracy Validation & Benchmark Plan

Accuracy is the #1 product feature. Every parser, accounting rule, RPC handler, forecast formula, and UI surface must have automated verification before progressing phases.

---

## 1. Automated Test Matrix

### A. Protobuf & Transcript Parser Fixtures (`agy-proto`, `agy-collect`)
Use **sanitized, synthetic fixtures** checked into `tests/fixtures/` (zero personal prompts, emails, or tokens):
- `UsageMetadata` wire round-trip verifying **`f9 = thinking_tokens`**, **`f10 = candidate_tokens`**, **`f3 == f9 + f10`**, `f2` excludes `f5`, optional `f4` maps to `Some(v)` vs `None` (`unknown`, never `0`).
- Candidate fallback test: `f3 > 0 && f10 == 0` → `candidate = max(0, f3 - f9)`.
- Overlong varint (>10 bytes), truncated message, and unknown wire type tests (clean partial recovery, zero panics, zero `unsafe`).
- `gen_metadata` step-index join test: dense `gen_metadata.idx` (`0,1,2`) paired against sparse `steps.idx` (`1,5,12,19`) via `"last_step_index"` — must match exact steps!
- Dynamic `model_enum` cross-session learning test: Session A carries `f1->f19="brand-new-model-x"` + `model_enum="MODEL_PLACEHOLDER_M999"`; Session B carries only enum `1999` → must resolve `"brand-new-model-x"`. Unseen enum `1888` → must emit `"unknown-model-1888"`, NOT `"gemini-3.8-flash"`.
- `transcript.jsonl` tests: `CHECKPOINT` flagged `is_checkpoint = 1` (not double-counted), Go nanosecond ISO timestamps, `truncated_fields` lazy resolution into `transcript_full.jsonl`, branch rewind (`step_index <= last_seen`) truncation/replay, incomplete trailing EOF line held back without advancing `last_byte_offset`, legacy rows lacking token fields preserved as `unknown`.
- Timestamp neighbor-fill & clock-skew tests: untimestamped step inherits nearest preceding/following step (never `db_mtime`); step at `now + 2m` clamped to `now`; step at `now + 10m` excluded from live window.

### B. Deduplication, WAL Safety & SQLite Store (`agy-collect`, `agy-store`)
- Overlapping fixtures: identical `conversation_id` across `antigravity/`, `antigravity-cli/`, and `antigravity-ide/` → **1** session row, merged `client_surfaces_json`, priority `.db > transcript.jsonl > .pb`, zero token double-counting.
- `antigravity-backup/` present alongside live stores → **ignored** by default.
- Percent-encoded URI test: DB path containing `#`, `?`, `%`, and spaces opens cleanly read-only (`?mode=ro`).
- Live WAL test: open DB in WAL mode with writer committing new rows without checkpointing → collector detects `(wal_size, wal_mtime_ns)` change and indexes committed WAL rows immediately.
- File rotation/truncation tests: (a) append-only JSONL truncated to smaller size resets offset to `0`; (b) file replaced with same size but new `(st_dev, st_ino)` re-indexes; (c) JSONL touched (`mtime` updated) with identical `(ino, size)` is skipped.
- `usage_hourly` trigger invariant test: sequence of inserts, `INSERT OR REPLACE` updates, and deletes must preserve `SUM(n) == COUNT(*)` and exact token sums; corrupting a rollup row triggers automatic startup self-heal rebuild.
- `parser_version` bump test: incrementing `PARSER_VERSION` triggers selective re-index of stale checkpoints.

### C. Mock Connect-RPC, CLI Quota & Zero-Hardcoding (`agy-rpc`)
- Loopback mock HTTP server tests:
  - 4-tier discovery order (`env` → `daemon/*.json` → fallback).
  - `GetUserStatus`: verifies `userTier.name` wins over `planInfo.planName`; extracts `5x`/`20x`.
  - `RetrieveUserQuotaSummary`:
    - `disabled: true` preserved (not dropped).
    - Proto3 omitted `remainingFraction` with `resetTime > now` → `0.0`.
    - Empty `groups: []` (Team/Enterprise/PAYG) → informational empty state, NOT exhausted.
  - `GetAvailableModels`: dynamically registers brand-new model ID, `max_tokens`, and `deprecated_model_ids` reroute.
  - `StreamAgentStateUpdates`: asserts unique `subscriber_id` generated per client; sparse `StepsUpdate` overwrites `indices[i]` without duplicating; decodes `uint64` string counters cleanly.
- Mock `agy` CLI script tests:
  - Noisy stdout prefix/suffix before/after JSON still parses cleanly.
  - Missing `command.data.groups` triggers tab-separated `response` fallback.
  - Invalid reset timestamps (`null`, `""`, epoch `0`, `0001-01-01T00:00:00Z`) map to `None`.
  - Hung subprocess triggers timeout and kills entire process group (zero orphan children).
  - Dynamic `<n>{h,d,w}` window parsing, collision-only label disambiguation, and 2-pass group-to-model matching against synthetic unseen pool `"Gemini 9 Nebula"`.
- Zero-credential-leak test: assert logs, error strings, and exports contain `[REDACTED]` and never contain synthetic `csrf-secret-test-value` or `/home/testuser/`.

### D. Forecasting, Analytics, Tips & Delta Protocol (`agy-analytics`, `agy-sidecar`)
- **WLS forecasting:**
  - `< 2` samples or `< 15m` span → `Collecting`.
  - Untouched 100% plateau (with and without sliding `reset_time`) → `OnTrack (rate = 0)`.
  - Reset jitter of `±45s` stays in same cycle; `> 60s` + quota rise or expiry starts new cycle.
  - Mid-window refill anchors `window_start` and rescales `budget_now`.
  - Reverse-pass `smooth_window_holds` lifts transient dip cleanly without mutating latest sample.
  - Early-reset wave correlation groups `>= 2` profiles within `1800s` without transitive chaining.
- **Magpie Pure Decode TPS:** verifies nanosecond boundary precision (`499.9ms` vs `500.0ms`), rejects `<100ms` decode, `held_burst`, `>10k tok/s`, and pass-2 `>3× median` bursts; verifies 2% log-binned histogram merge matches expected midpoint within `±1%`.
- **10-category context breakdown:** verifies proportional scaling sums strictly to `gTokens` when `children` absent.
- **5-reason cache-miss attribution:** priority order tests (`compaction` overrides `model_switch` overrides `ttl_expired` overrides `prefix_changed` overrides `upstream_miss`).
- **Heatmaps:** 52-week Monday alignment, blank future cells, month-header drift fix, weighted `cache_hit_pct` summary, quartile ramp with `0`, `1–3`, and `4+` active days.
- **Pricing catalog:** time-phased `[from, until)` flips rate and increments `phase_epoch`; `0/0` entries rejected; unknown model returns `None` (`unpriced`) and appears in `unpriced_models`.
- **10 tips rules:** positive + negative fixture for every rule, specifically verifying `stuck-loop` ignores consecutive *successful* `Edit`/`Read` calls on one file while flagging consecutive *errors*.
- **Sidecar `stepDelta` equivalence:** over synthetic 100 / 1,000 / 5,000-step sessions undergoing append, rewrite, rewind, and delete, verify applying `stepDelta` matches full snapshot field-for-field; corrupted base forces clean full resync.
- **UI tests:** `ratatui::backend::TestBackend` snapshots (`80×24`, `160×48`); offline HTML single-pass template test verifying group name containing `</script>` or `/*__AGY_DATA__*/` cannot break out or trigger double-expansion.

---

## 2. Live Read-Only Validation Against `~/.gemini/`

After Phase 1 and Phase 2, execute read-only verification on the real local machine:
1. Run `agy-observer doctor` — verify all discovered stores, counts, WAL status, and excluded backup dir.
2. Run a SQLite cross-check script comparing `agy-observer` totals directly against raw SQLite sums from `conversations/*.db` (`steps.metadata[9]` tags `2, 3, 5, 9, 10`) — expect **exact 0-token delta** on observed steps.
3. Verify total unique `conversation_id` count equals the union of `antigravity/` + `antigravity-cli/` + `antigravity-ide/` (zero double-counting on the 9 overlapping `.pb` files and 10 CLI summary rows).
4. Verify `observer.db` contains zero `antigravity-backup/` paths.

---

## 3. Benchmarks & CI Quality Gates

Run on every phase completion:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Performance measurements (release build):
- **Binary size:** `ls -lh target/release/agy-observer` (target `< 8 MB` stripped).
- **Cold full index:** time first scan of all local `.db` + `transcript.jsonl` files.
- **Warm incremental index:** time second scan with zero dirty files (target `< 50 ms`).
- **Warm CLI latency:** `overview`, `heatmap`, `quota --offline` (target `< 20 ms`).
- **Idle RSS:** `/usr/bin/time -v` / `/proc/<pid>/status` `VmRSS` for `agy-observer serve` (target `< 15 MB`).
- **Sidecar payload:** measure UTF-8 JSON bytes on unchanged hot poll (`< 10 KB`) vs 5,000-step +1 delta (`< 30 KB`).
- **GPUI desktop (Phase 6):** `cargo build --release -p agy-desktop`, launch on Wayland/Vulkan, verify RSS (`~35–60 MB`), smooth resize/scroll/hover.
