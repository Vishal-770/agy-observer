# 02 — Local Storage Formats & Verified Protobuf Wire Schemas

All schemas below were verified directly against read-only `~/.gemini/` databases on Linux and cross-checked with `Sethu-madhav/antigravity-usage`, `Nir-Bhay/antigravity-usage-intelligence`, `jkfujinami/antigravity-client`, `lolerco/agy-dashboard`, and `izomondo/antimetro`.

---

## 1. Multi-Client On-Disk Layout & Deduplication

### Standard Roots (Cross-Platform)

| Client / Store | Path Relative to Home (`~` / `%USERPROFILE%`) | Contents Observed on Linux | Default Scan |
|---|---|---|---|
| **Antigravity Desktop / Shared** | `.gemini/antigravity/` | `conversation_summaries.db`, `conversations/*.db` (`+ -wal/-shm`), `conversations/*.pb`, `brain/<id>/.system_generated/logs/transcript{,_full}.jsonl`, `annotations/*.pbtxt`, `presence/*.lock`, `daemon/*.json` | **Yes** |
| **Antigravity CLI (`agy`)** | `.gemini/antigravity-cli/` | `conversation_summaries.db`, `conversations/*.db`, `brain/<id>/.system_generated/logs/transcript{,_full}.jsonl`, `annotations/*.pbtxt`, `presence/*.lock`, `settings.json`, `history.jsonl` | **Yes** |
| **Antigravity IDE (legacy/split)** | `.gemini/antigravity-ide/` | `conversations/*.pb` (100% overlapped with `antigravity/` on inspected host) | **Yes** |
| **Backup directory** | `.gemini/antigravity-backup/` | Backup copies | **No** (excluded by default to prevent double-counting) |
| **Isolated multi-account profiles** | `.gemini-pro*/`, `.agy-profile*/` (configurable) | Full isolated `.gemini/antigravity-cli/` trees | **Opt-in / auto-discover** |

> Override env var: respect `ANTIGRAVITY_APP_DATA_DIR` and `ANTIGRAVITY_GEMINI_DIR` when present.

### Observed Overlap & Global Deduplication Rules

Measured on the inspected machine:
- `antigravity/` (`205` conversations: `112 .db`, `93 .pb`, `188 transcript.jsonl`)
- `antigravity-cli/` (`10` conversations: `10 .db`, `6 transcript.jsonl`) — **0 file overlap** with `antigravity/conversations/`, **but** `antigravity/conversation_summaries.db` already indexes those 10 CLI rows (`app_data_dir = 'antigravity-cli'`, `source = 'CORTEX_TRAJECTORY_SOURCE_CLI'`).
- `antigravity-ide/` (`9 .pb`) — **9/9 (100%) overlap** with `antigravity/conversations/`.

**Canonical Deduplication Law:**
1. Deduplicate sessions globally by `conversation_id`.
2. Record all observed surfaces in `sessions.client_surfaces_json` (e.g. `["desktop","ide"]`).
3. Source priority per conversation/step for **token metrics**:
   `conversations/<id>.db` (exact, includes `thinking_tokens`) **>** `transcript.jsonl` / `transcript_full.jsonl` (exact when fields present, no `thinking_tokens` split) **>** `conversations/<id>.pb` (legacy fallback) **>** RPC recovery (when local file missing/incomplete).
4. Tie-breaker across duplicate copies of the same source kind: highest `(last_modified_time, step_count, file_size)`.
5. `presence/*.lock` indicates live active IDE/CLI sessions with zero tokens spent (used purely for live session badge counts).

---

## 2. `conversation_summaries.db` Schema (Metadata & Subagent Tree)

`conversation_summaries.db` supplies authoritative session titles, workspace URIs, client origin, and parent ↔ subagent hierarchy.

### `conversation_summaries` Table
| Column | Type | Purpose in AGY Observer |
|---|---|---|
| `conversation_id` | `TEXT PK` | Global deduplication key |
| `title` | `TEXT` | Display title (overridable from `annotations/<id>.pbtxt` or first user prompt) |
| `preview` | `TEXT` | Short preview text |
| `step_count` | `INTEGER` | Expected step count (tie-breaker & drift check) |
| `last_modified_time` | `DATETIME` | Recency sort & sync check |
| `workspace_uris` | `TEXT` | Project attribution |
| `status` | `TEXT` | e.g. `CASCADE_RUN_STATUS_IDLE`, `CASCADE_RUN_STATUS_RUNNING` |
| `source` | `TEXT` | e.g. `''` (Desktop/IDE), `'CORTEX_TRAJECTORY_SOURCE_CLI'` |
| `project_id` | `TEXT` | Project grouping |
| `agent_name` | `TEXT` | `''` (root), `'research'`, `'browser'`, `'self'`, `'docs-writer'`, `'image-generator'`, etc. |
| `parent_conversation_id` | `TEXT` | Parent session link |
| `spawner_conversation_id` | `TEXT` | Spawning session link (Swarm/subagents) |
| `nesting_depth` | `INTEGER` | `0` = root, `1+` = subagent |
| `battle_id`, `winning_conversation_id` | `TEXT` | Battle mode metadata |
| `not_fully_idle`, `killed`, `pinned`, `coordinator`, `has_waiting_steps` | `NUMERIC` | Live state flags |
| `last_user_input_time`, `last_user_input_step_index` | `DATETIME` / `INT` | Active turn tracking |
| `app_data_dir` | `TEXT` | e.g. `'antigravity'`, `'antigravity-cli'` |
| `raw_summary`, `group_id`, `non_top_level` | `BLOB`/`TEXT`/`NUM` | Optional extra metadata |

Additional tables observed in `conversation_summaries.db`: `conversations_fts` (FTS5), `conversation_parents(conversation_id, parent_id)`, `summarystore_meta(key, value)`, `search_schema_version(version)`.

---

## 3. `conversations/<id>.db` Table Map

| Table | Columns | Current Status |
|---|---|---|
| `trajectory_meta` | `trajectory_id PK, cascade_id, trajectory_type, source` | Available (unparsed by all 5 Python/Rust parser repos — read for provenance!) |
| `steps` | `idx PK, step_type, status, has_subtrajectory, metadata BLOB, error_details BLOB, permissions BLOB, task_details BLOB, render_info BLOB, step_payload BLOB, step_format` | **Primary token & timing source** |
| `gen_metadata` | `idx PK, data BLOB, size INT` | **Primary model-enum ↔ slug anchor source** |
| `executor_metadata` | `idx PK, data BLOB` | Supplementary model/termination metadata |
| `parent_references` | `idx PK, data BLOB` | Subagent/parent reference link (read for attribution) |
| `trajectory_metadata_blob` | `id PK, data BLOB` | Workspace URI + session start timestamp |
| `battle_mode_infos` | `idx PK, data BLOB` | Optional battle fork metadata |

---

## 4. Exact Verified Protobuf Wire Schemas

All wire numbers below are **empirically verified** against live local SQLite blobs (`conversations/*.db`) and `codeium_common.proto`.

### 4.1 `UsageMetadata` / `ModelUsageStats`
Located at **`steps.metadata` Field `9`** (preferred — exact `steps.idx` alignment) AND **`gen_metadata.data` Field `1` → Subfield `4`**:

| Field # | Wire Type | Meaning | Verification Note |
|---|---|---|---|
| `1` | `0` (varint) | `model_enum` integer (e.g., `1532`, `1318`, `1298`, often `1000 + M_num`) | Joined dynamically via `gen_metadata` / RPC |
| `2` | `0` (varint) | `new_input_tokens` (**excludes** `cache_read_tokens`) | Confirmed live |
| `3` | `0` (varint) | `total_output_tokens` (**equals `f9 + f10`**) | Confirmed live: `593+1199=1792`, `697+1556=2253` |
| `4` | `0` (varint) | `cache_write_tokens` (optional — absent on current Gemini DBs) | From `codeium_common.proto:3656`; store `NULL` (`unknown`) if omitted |
| `5` | `0` (varint) | `cache_read_tokens` (prompt cache read hits) | Confirmed live |
| `6` | `0` (varint) | Observed (e.g., `24` — maps to `api_provider` enum in `codeium_common.proto:3656`) | Preserve raw int for diagnostics |
| `7` | `2` (bytes) | `message_id` string (observed 23 bytes in live DB) | Dedup/correlation hint |
| `8` | `2` (bytes) | Metadata/ID bytes (observed 32 bytes in live DB) | Optional |
| `9` | `0` (varint) | **`thinking_output_tokens`** (reasoning tokens) | **Verified live** (`f9` tiny on tool-heavy/zero-think steps; `Nir-Bhay` inverted this!) |
| `10` | `0` (varint) | **`response_output_tokens`** (visible text + tool calls) | **Verified live** (`f9 + f10 == f3` identically) |
| `11` | `2` (bytes) | `response_id` string (observed 23 bytes in live DB) | Optional |
| `12` | `2` (bytes) | `provider_assigned_message_id` (observed 23 bytes in live DB) | Optional |

> [!WARNING]
> Do NOT confuse `steps.metadata` Field `9` (`UsageMetadata`) with `UsageMetadata` Field `9` (`thinking_output_tokens`). Also note: in some earlier live inspections `steps.metadata[9]` bytes(23) entries at tags `7, 11, 12` are ASCII IDs (`message_id`/`response_id`), while step timestamps live on outer `steps.metadata` fields `1, 6, 7, 8, 32` (`google.protobuf.Timestamp`). Verify length-delimited subfields by checking `google.protobuf.Timestamp` wire shape (`{1: seconds_varint, 2: nanos_varint}`) rather than assuming every `bytes` field is a timestamp!

### 4.2 Outer `steps.metadata` (`CortexStepMetadata`)
| Field # | Wire Type | Meaning |
|---|---|---|
| `1` | `2` (bytes) | `created_at` (`google.protobuf.Timestamp { 1: sec, 2: nanos }`) |
| `6` | `2` (bytes) | `viewable_at` (`Timestamp`) |
| `7` | `2` (bytes) | `finished_generating_at` (`Timestamp`) |
| `8` | `2` (bytes) | `completed_at` (`Timestamp`) |
| `9` | `2` (bytes) | **`UsageMetadata`** (see §4.1) |
| `10` | `float` | `model_cost` (often `0` depending on plan) |
| `11` | `2` (bytes) | `generator_model` |
| `13` | `2` (bytes) | `requested_model` |
| `14` | `0` (varint) | `flow_credits_used` |
| `15` | `0` (varint) | `prompt_credits_used` |
| `22` | `2` (bytes) | `last_completed_chunk_at` (`Timestamp`) |
| `23` | `0` (varint) | `tool_call_output_tokens` |
| `24` | `2` (bytes) | `model_info` (`ModelInfo`: `max_tokens`, `max_output_tokens`, `model_name`, `display_name`, `vertex_model_id`) |
| `28` | `2` (bytes, rep) | `retry_infos` (each carries its own `usage: ModelUsageStats`) |
| `32` | `2` (bytes) | `started_at` (`Timestamp`) |

Timestamp extraction order for a step (when `created_at` missing): probe `(1, 6, 7, 8, 32)`.

### 4.3 `gen_metadata.data` (`WHERE size > 0 ORDER BY idx ASC`)
| Path | Wire Type | Meaning |
|---|---|---|
| `Field 1` (repeated) | `2` (bytes) | Generation record (contains `chat_model` / usage / metadata) |
| `Field 1 → 4` | `2` (bytes) | `UsageMetadata` (same wire format as §4.1) |
| `Field 1 → 19` | `2` (bytes) | Canonical/runtime model slug UTF-8 string (e.g. `gemini-4-neon`, `claude-sonnet-5-5`) |
| `Field 1 → 20` (repeated) | `2` (bytes) | Map entry `{ 1: key_str, 2: val_str }`: **`"last_step_index"`** → step idx anchor in `steps.idx`; **`"model_enum"`** → e.g. `"MODEL_PLACEHOLDER_M298"` |

> Always join `gen_metadata` rows to `steps` using `"last_step_index"` (registering both `last_step_idx` and `last_step_idx + 1`), NEVER by `gen_metadata.idx == steps.idx`.

### 4.4 `trajectory_metadata_blob.data` & `steps.step_payload`
- `trajectory_metadata_blob.data`:
  - `Field 1 → 1` (UTF-8 string): `file:///...` workspace URI (percent-decode before display).
  - `Field 2` (`google.protobuf.Timestamp`): session start timestamp.
- `steps.step_payload` (checked on `idx IN (1, 0, 2, 3)` for title fallback):
  - `Field 19 → 2` (UTF-8 string): structured user prompt text (strip `<ADDITIONAL_METADATA>`, `<USER_SETTINGS_CHANGE>`, `<EPHEMERAL_MESSAGE>`, `<USER_REQUEST>`, `/goal`).

### 4.5 Calibrated Token Accounting Semantics
```text
total_prompt_tokens   = new_input_tokens (f2) + cache_read_tokens (f5)
total_output_tokens   = output_tokens (f3)   [invariant: f9 + f10 == f3]
  where if f3 > 0 and f10 == 0: candidate = max(0, f3 - f9)
total_tokens          = new_input_tokens + cache_read_tokens + total_output_tokens
billable_new_tokens   = new_input_tokens + total_output_tokens
cache_creation_tokens = f4 if explicitly present else NULL ("unknown", NOT 0)
```
- **Context occupancy** on a step = `new_input_tokens + cache_read_tokens` (NOT cumulative across turns!).
- **Varint safety (`agy-proto`)**:
  - Max 10 bytes per varint (`shift >= 70` → `Err(OverlongVarint)`).
  - Mask to `u64`.
  - On corrupt/unknown wire type inside a message, keep all cleanly decoded preceding fields and stop parsing that submessage cleanly (`partial recovery`).
  - Zero heap allocations during scanning (`&[u8]` slice cursors).

### 4.6 Timestamp Fallback & Clock-Skew Guard
Never fall back straight to `db_mtime` for an individual untimestamped step (touching an old DB would falsely drag historical steps into the live 5h quota window):
1. Nearest **preceding** timestamped step in the same session.
2. Nearest **following** timestamped step in the same session.
3. If zero steps have timestamps: `trajectory_metadata_blob` Field `2`, else `min(db_mtime, now)`.
4. Drop step timestamp if still `None`.
5. For rolling quota windows, clamp steps in `(now, now + 5m]` to `now` and ignore steps `> now + 5m`.

---

## 5. `transcript.jsonl` & Lazy `transcript_full.jsonl`

Path: `<root>/brain/<conversation_id>/.system_generated/logs/transcript.jsonl` (compact) and sibling `transcript_full.jsonl` (untruncated).

### Observed Event Types in Live `transcript.jsonl`
`USER_INPUT`, `PLANNER_RESPONSE`, `CHECKPOINT`, `GENERIC`, `RUN_COMMAND`, `VIEW_FILE`, `CODE_ACTION`, `GREP_SEARCH`, `FIND`, `LIST_DIRECTORY`, `SEARCH_WEB`, `READ_URL_CONTENT`, `GENERATE_IMAGE`, `INVOKE_SUBAGENT`, `ASK_QUESTION`, `CONVERSATION_HISTORY`, `EPHEMERAL_MESSAGE`, `SYSTEM_MESSAGE`, `ERROR_MESSAGE`.

- **`PLANNER_RESPONSE`** keys: `step_index`, `source`, `type`, `status`, `created_at`, `model`, `input_tokens`, `cache_read_tokens`, `output_tokens`, `thinking`, `tool_calls`, `content`, `truncated_fields`.
  - Live measurement across 188 transcripts: **6,883** rows carry `model` + token counts; **62,950** older/intermediate rows omit them (`unknown`, never `0`).
  - `transcript.jsonl` does **not** separate `thinking_tokens` from `output_tokens` — `.db` is strictly preferred when available.
- **`CHECKPOINT`** carries `input_tokens`, `cache_read_tokens`, `output_tokens` — flag `is_checkpoint = true` so callers never double-count compaction summary tokens alongside `PLANNER_RESPONSE` totals unless explicitly inspecting compaction overhead.
- **Go nanosecond ISO-8601 timestamps**: parse RFC3339 with arbitrary fractional digits (truncate/round safely to nanoseconds).
- **Lazy `FullTranscriptResolver` (`lolerco` pattern)**: Only when a line lists non-empty `truncated_fields`, scan sibling `transcript_full.jsonl` raw bytes for `"step_index": <n>` to build a lazy byte-offset map, seek directly, and merge only the truncated keys.
- **Branch Rewind & `RevertCutoff` (`izomondo/antimetro` pattern)**: If a newly parsed line has `step_index <= last_seen.step_index`, truncate stored steps for that session past `step_index` and replay cleanly from the rewind point.
- **Partial EOF line guard**: Never advance `last_byte_offset` past a line missing a trailing `\n` — wait for the writer to finish flushing.

---

## 6. WAL-Safe Reading, Checkpointing & Optional Archiver

### Safe Read-Only SQLite Opening
- **Percent-encode** the filesystem path (`#`, `?`, `%`, spaces) before appending `?mode=ro` in a `file://` URI.
- **Never** fall back to read-write connect (a TOCTOU race can create empty zero-byte DB files inside Antigravity's directory).
- Set `busy_timeout = 5000` on readers.
- If a file is exclusively locked and fails normal `?mode=ro`, surface a warning status rather than silently using `immutable=1` (since `immutable=1` **ignores `-wal`** and drops committed live data).

### Change Detection & Incremental Checkpoint Key
Every tracked file in `index_checkpoints` stores:
- `file_path` (canonicalized, resolves macOS `/private/var/...` symlinks)
- `file_identity` (`(st_dev, st_ino)` — detects atomic replace/rotation even when size matches!)
- `file_size` + `mtime_ns`
- `wal_size` + `wal_mtime_ns` (for `.db` files — mandatory so live WAL commits trigger re-indexing!)
- `last_byte_offset` (for append-only `.jsonl`) + `last_step_index`
- `parser_version` (integer bumped whenever decoding logic improves, auto-triggering re-index)

**Fast skip rules:**
- **Append-only `.jsonl`**: if `file_identity` matches AND `file_size == last_byte_offset`, **skip even if `mtime_ns` changed** (immune to backup/sync mtime churn). If `file_size < last_byte_offset` OR `file_identity` changed → reset offset to `0` and re-parse session atomically.
- **SQLite `.db`**: skip if `(file_identity, file_size, mtime_ns, wal_size, wal_mtime_ns, parser_version)` all match.

### Optional Hardlink / Snapshot Archiver (`lolerco` Pattern)
Because Antigravity and ephemeral CLI scratch dirs can prune old session files, an opt-in background mode preserves history safely:
1. Immediately `hard_link` new/active `transcript{,_full}.jsonl` files into `~/.gemini/config/plugin_data/agy-observer/archive/brain/<conv_id>/` (copy fallback across filesystems; keep larger file on conflict).
2. **Pre-unlink guarantee:** Never compress or drop a staged file until `conversation_id` is confirmed committed in `observer.db`.
3. Only compress inactive sessions (`mtime` older than threshold, default `60s`, and ephemeral source dir gone) into `transcripts_archive.zip` (atomic repack via `.tmp.<pid>` + rename if an existing entry grew).
