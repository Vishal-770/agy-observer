# 09 — Lessons Learned, Bugs Caught & Phase Changelog

Persistent log of real bugs caught during implementation/CI, live verification baselines, and deferred optimizations so nothing gets forgotten across phases.

---

## Phase 1 — Core Collector, Protobuf Decoder & SQLite Store (PR #1, merged `522bf54`)

### Real Bugs Caught & Fixed
1. **Unseen explicit `model_enum` shadowing (`crates/agy-collect/src/conv_db.rs`)**
   - *Symptom:* A later step carrying an explicit unseen `model_enum` (e.g. `1888`) fell through to `nearest_preceding_anchor`, falsely inheriting the previous step's model (`brand-new-model-x`).
   - *Fix:* Reordered model resolution priority so: (1) explicit `model_enum` known in `session_enum_map` → (2) direct `gen_metadata` anchor at `idx` → (3) valid `steps.metadata.generator_model` → (4) honest `unknown-model-<enum>` when an unseen enum is explicitly present → (5) `nearest_preceding_anchor` only when no enum is present.
2. **SQLite 0-byte `-wal` creation on read-only open (`crates/agy-collect/src/indexer.rs`)**
   - *Symptom:* Opening a checkpointed WAL-mode DB via `?mode=ro` creates an empty 0-byte `-wal` (and 32 KB `-shm`), so the next sync saw `wal_size: Some(0) != None` and needlessly re-indexed every DB once.
   - *Fix:* Added `wal_fingerprint_matches()`, treating absent (`None`) and 0-byte (`Some(0)`) WAL files identically while still re-indexing whenever real WAL frames (`> 0` bytes) or different mtimes appear.
3. **Windows NTFS invalid `?` in filenames (`crates/agy-collect/src/sqlite_ro.rs`)**
   - *Symptom:* `test (windows-latest)` failed on PR #1 because NTFS rejects `?` in directory/file names (`Os { code: 123, InvalidFilename }`).
   - *Fix:* Added `#[cfg(windows)]` test filenames (`#`, `%`, spaces) while keeping `?` on Unix, plus a cross-platform `formats_unix_and_windows_readonly_uris` unit test verifying `file:///C:/...` formatting.

### Live Read-Only Baseline Verified on `~/.gemini/`
- **Roots discovered (backup excluded):** 3 (`antigravity`, `antigravity-cli`, `antigravity-ide`), **0 backup leaks**, **0 errors**.
- **Counts:** `219` unique sessions, `68,137` non-checkpoint turns (`114` checkpoint turns separated), `64` enums learned.
- **Totals:** `6,182,584,049` tokens (`429,640,024` new input, `5,733,550,430` cache read, `5,789,566` thinking, `13,417,793` candidate, `19,393,595` total output).
- **Raw DB parity (`126` unique `.db`, `40,103` DB turns):**
  - `f9 + f10 != f3` mismatches: **`0`**
  - Delta (`turns`, `in`, `cache`, `think`, `cand`, `out`): **`0`** (exact parity!)
- **Rollup self-heal triggered:** `false`
- **Phase 1 timings (pre-optimization):** cold `9,794 ms`, warm `314 ms` (1 active DB + uncheckpointed `conversation_summaries.db` + full `rebuild_rollups()`).

### Follow-Up Items Captured for Phase 2 & Phase 3
- **[Phase 2 — Done]** Add `"-n"` to `EFFORT_SUFFIXES` in `agy-core::model` so `gemini-3.8-flash-n` groups under `gemini-3.8-flash` (raw preserved).
- **[Phase 2 — Done]** Cross-pollinate `transcript.jsonl` `model` slugs onto matching `(conversation_id, step_index)` DB turns with `unknown-model-<enum>` to dynamically learn new model enums across all sessions without hardcoding.
- **[Phase 2 — Done]** Checkpoint `conversation_summaries.db` via `wal_fingerprint_matches` and skip full `rebuild_rollups()` when `enums_backfilled == 0` (triggers keep `usage_hourly` exact) to push idle warm sync `< 50 ms`.
- **[Phase 3 — Queued]** Resolve any remaining `unknown-model-<enum>` IDs live from Connect-RPC `GetAvailableModels` & `GetCascadeModelConfigs`.

### UI Theme & Anti-Slop Rule (Phase 2+)
- All UI surfaces must match the host application's actual colors instead of hardcoded neon/AI-slop palettes:
  - Plugin Sidecar / MCP App: Antigravity host CSS tokens (`--color-background-*`, `--color-text-*`, `--color-border-*`, `--font-sans`) synced live via `onhostcontextchanged`.
  - Offline HTML: exact same `--color-*` tokens with neutral OS `prefers-color-scheme` / `AccentColor` fallbacks (`dashboard.html` updated on PR #2).
  - Terminal TUI: default to native terminal ANSI palette (`Color::Reset` + 16-color slots).
  - GPUI Desktop: follow OS/host dark-light appearance through `gpui-component` theme tokens.
