pub const INIT_PRAGMAS: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA journal_size_limit = 67108864;
PRAGMA mmap_size = 268435456;
PRAGMA cache_size = -65536;
PRAGMA temp_store = MEMORY;
PRAGMA recursive_triggers = ON;
PRAGMA busy_timeout = 30000;
";

pub const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS sources (
  id             INTEGER PRIMARY KEY,
  client_type    TEXT NOT NULL,
  root_path      TEXT NOT NULL UNIQUE,
  account_label  TEXT NOT NULL DEFAULT 'host',
  last_seen_at   INTEGER NOT NULL,
  status         TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS model_registry (
  model_key         TEXT PRIMARY KEY,
  enum_id           INTEGER,
  raw_id            TEXT,
  display_name      TEXT,
  provider          TEXT,
  billing_channel   TEXT,
  max_tokens        INTEGER,
  max_output_tokens INTEGER,
  pricing_type      TEXT,
  deprecated_by     TEXT,
  source_kind       TEXT NOT NULL,
  last_seen_at      INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_model_registry_enum ON model_registry(enum_id) WHERE enum_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS sessions (
  conversation_id         TEXT PRIMARY KEY,
  primary_source_id       INTEGER NOT NULL REFERENCES sources(id),
  client_surfaces_json    TEXT NOT NULL,
  account_label           TEXT NOT NULL DEFAULT 'host',
  title                   TEXT,
  workspace_uri           TEXT,
  project_name            TEXT,
  agent_name              TEXT,
  parent_conversation_id  TEXT,
  spawner_conversation_id TEXT,
  nesting_depth           INTEGER NOT NULL DEFAULT 0,
  is_coordinator          INTEGER NOT NULL DEFAULT 0,
  started_at              INTEGER,
  last_activity_at        INTEGER,
  dominant_model          TEXT,
  status                  TEXT
);

CREATE TABLE IF NOT EXISTS turns (
  id                      INTEGER PRIMARY KEY,
  conversation_id         TEXT NOT NULL REFERENCES sessions(conversation_id),
  step_index              INTEGER NOT NULL,
  source_kind             TEXT NOT NULL,
  timestamp_ms            INTEGER,
  hour_bucket             TEXT,
  model_raw               TEXT,
  model_canonical         TEXT,
  model_enum              INTEGER,
  new_input_tokens        INTEGER,
  cache_read_tokens       INTEGER,
  cache_creation_tokens   INTEGER,
  thinking_tokens         INTEGER,
  candidate_tokens        INTEGER,
  total_output_tokens     INTEGER,
  context_max_tokens      INTEGER,
  ttft_ns                 INTEGER,
  stream_ns               INTEGER,
  total_ns                INTEGER,
  decode_tps              REAL,
  tps_reject_reason       TEXT,
  is_checkpoint           INTEGER NOT NULL DEFAULT 0,
  is_sidechain            INTEGER NOT NULL DEFAULT 0,
  is_image_gen            INTEGER NOT NULL DEFAULT 0,
  prompt_chars            INTEGER,
  prompt_text             TEXT,
  error_code              TEXT,
  measurement_kind        TEXT NOT NULL,
  parser_version          INTEGER NOT NULL,
  UNIQUE(conversation_id, step_index, source_kind)
);

CREATE INDEX IF NOT EXISTS idx_turns_usage ON turns(
  timestamp_ms, is_sidechain, model_canonical, conversation_id,
  new_input_tokens, cache_read_tokens, thinking_tokens, candidate_tokens, total_output_tokens
) WHERE is_checkpoint = 0;

CREATE INDEX IF NOT EXISTS idx_turns_day ON turns(substr(hour_bucket, 1, 10), source_kind);
CREATE INDEX IF NOT EXISTS idx_turns_conv_step ON turns(conversation_id, step_index);
CREATE INDEX IF NOT EXISTS idx_turns_unknown_enum ON turns(model_enum)
  WHERE model_canonical LIKE 'unknown-model-%';

CREATE TABLE IF NOT EXISTS tool_calls (
  id               INTEGER PRIMARY KEY,
  conversation_id  TEXT NOT NULL,
  step_index       INTEGER NOT NULL,
  use_id           TEXT,
  timestamp_ms     INTEGER,
  tool_name        TEXT NOT NULL,
  mcp_server       TEXT,
  target           TEXT,
  is_error         INTEGER NOT NULL DEFAULT 0,
  result_tokens    INTEGER,
  is_sidechain     INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_tools_usage ON tool_calls(
  timestamp_ms, tool_name, is_error, result_tokens, conversation_id, mcp_server
);

CREATE TABLE IF NOT EXISTS quota_snapshots (
  id                 INTEGER PRIMARY KEY,
  account_label      TEXT NOT NULL DEFAULT 'host',
  timestamp_ms       INTEGER NOT NULL,
  group_name         TEXT NOT NULL,
  bucket_id          TEXT NOT NULL,
  window_label       TEXT NOT NULL,
  remaining_fraction REAL,
  reset_time_ms      INTEGER,
  disabled           INTEGER NOT NULL DEFAULT 0,
  tier_name          TEXT,
  tier_multiplier    TEXT,
  source_kind        TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_quota_lookup ON quota_snapshots(
  account_label, group_name, bucket_id, timestamp_ms DESC
);

CREATE TABLE IF NOT EXISTS index_checkpoints (
  file_path        TEXT PRIMARY KEY,
  file_dev         INTEGER NOT NULL,
  file_ino         INTEGER NOT NULL,
  file_size        INTEGER NOT NULL,
  mtime_ns         INTEGER NOT NULL,
  wal_size         INTEGER,
  wal_mtime_ns     INTEGER,
  last_byte_offset INTEGER NOT NULL DEFAULT 0,
  last_step_index  INTEGER NOT NULL DEFAULT -1,
  parser_version   INTEGER NOT NULL,
  status           TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS dismissed_tips (
  tip_key      TEXT PRIMARY KEY,
  dismissed_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS usage_hourly (
  hour_bucket       TEXT NOT NULL,
  conversation_id   TEXT NOT NULL,
  project_name      TEXT NOT NULL DEFAULT '',
  model_canonical   TEXT NOT NULL DEFAULT 'unknown',
  source_kind       TEXT NOT NULL,
  is_sidechain      INTEGER NOT NULL DEFAULT 0,
  n                 INTEGER NOT NULL DEFAULT 0,
  new_input_sum     INTEGER NOT NULL DEFAULT 0,
  cache_read_sum    INTEGER NOT NULL DEFAULT 0,
  cache_create_sum  INTEGER NOT NULL DEFAULT 0,
  thinking_sum      INTEGER NOT NULL DEFAULT 0,
  candidate_sum     INTEGER NOT NULL DEFAULT 0,
  output_sum        INTEGER NOT NULL DEFAULT 0,
  first_ts          INTEGER,
  last_ts           INTEGER,
  PRIMARY KEY (hour_bucket, conversation_id, project_name, model_canonical, source_kind, is_sidechain)
) WITHOUT ROWID;

CREATE VIRTUAL TABLE IF NOT EXISTS sessions_fts USING fts5(
  conversation_id UNINDEXED,
  title,
  workspace_uri,
  prompt_text,
  tokenize='unicode61 remove_diacritics 2'
);

CREATE TRIGGER IF NOT EXISTS trg_turns_hourly_ai
AFTER INSERT ON turns
WHEN NEW.is_checkpoint = 0
BEGIN
  INSERT INTO usage_hourly (
    hour_bucket, conversation_id, project_name, model_canonical, source_kind, is_sidechain,
    n, new_input_sum, cache_read_sum, cache_create_sum, thinking_sum, candidate_sum, output_sum,
    first_ts, last_ts
  )
  VALUES (
    COALESCE(NEW.hour_bucket, 'unknown'),
    NEW.conversation_id,
    COALESCE((SELECT project_name FROM sessions WHERE conversation_id = NEW.conversation_id), ''),
    COALESCE(NEW.model_canonical, 'unknown'),
    NEW.source_kind,
    NEW.is_sidechain,
    1,
    COALESCE(NEW.new_input_tokens, 0),
    COALESCE(NEW.cache_read_tokens, 0),
    COALESCE(NEW.cache_creation_tokens, 0),
    COALESCE(NEW.thinking_tokens, 0),
    COALESCE(NEW.candidate_tokens, 0),
    COALESCE(NEW.total_output_tokens, 0),
    NEW.timestamp_ms,
    NEW.timestamp_ms
  )
  ON CONFLICT (hour_bucket, conversation_id, project_name, model_canonical, source_kind, is_sidechain)
  DO UPDATE SET
    n                = n + 1,
    new_input_sum    = new_input_sum + COALESCE(NEW.new_input_tokens, 0),
    cache_read_sum   = cache_read_sum + COALESCE(NEW.cache_read_tokens, 0),
    cache_create_sum = cache_create_sum + COALESCE(NEW.cache_creation_tokens, 0),
    thinking_sum     = thinking_sum + COALESCE(NEW.thinking_tokens, 0),
    candidate_sum    = candidate_sum + COALESCE(NEW.candidate_tokens, 0),
    output_sum       = output_sum + COALESCE(NEW.total_output_tokens, 0),
    first_ts         = CASE
                         WHEN first_ts IS NULL THEN NEW.timestamp_ms
                         WHEN NEW.timestamp_ms IS NULL THEN first_ts
                         ELSE MIN(first_ts, NEW.timestamp_ms)
                       END,
    last_ts          = CASE
                         WHEN last_ts IS NULL THEN NEW.timestamp_ms
                         WHEN NEW.timestamp_ms IS NULL THEN last_ts
                         ELSE MAX(last_ts, NEW.timestamp_ms)
                       END;
END;

CREATE TRIGGER IF NOT EXISTS trg_turns_hourly_ad
AFTER DELETE ON turns
WHEN OLD.is_checkpoint = 0
BEGIN
  UPDATE usage_hourly
  SET
    n                = n - 1,
    new_input_sum    = new_input_sum - COALESCE(OLD.new_input_tokens, 0),
    cache_read_sum   = cache_read_sum - COALESCE(OLD.cache_read_tokens, 0),
    cache_create_sum = cache_create_sum - COALESCE(OLD.cache_creation_tokens, 0),
    thinking_sum     = thinking_sum - COALESCE(OLD.thinking_tokens, 0),
    candidate_sum    = candidate_sum - COALESCE(OLD.candidate_tokens, 0),
    output_sum       = output_sum - COALESCE(OLD.total_output_tokens, 0)
  WHERE hour_bucket     = COALESCE(OLD.hour_bucket, 'unknown')
    AND conversation_id = OLD.conversation_id
    AND project_name    = COALESCE((SELECT project_name FROM sessions WHERE conversation_id = OLD.conversation_id), '')
    AND model_canonical = COALESCE(OLD.model_canonical, 'unknown')
    AND source_kind     = OLD.source_kind
    AND is_sidechain    = OLD.is_sidechain;

  DELETE FROM usage_hourly
  WHERE hour_bucket     = COALESCE(OLD.hour_bucket, 'unknown')
    AND conversation_id = OLD.conversation_id
    AND project_name    = COALESCE((SELECT project_name FROM sessions WHERE conversation_id = OLD.conversation_id), '')
    AND model_canonical = COALESCE(OLD.model_canonical, 'unknown')
    AND source_kind     = OLD.source_kind
    AND is_sidechain    = OLD.is_sidechain
    AND n <= 0;
END;
";

pub const REBUILD_HOURLY_SQL: &str = "
DELETE FROM usage_hourly;
INSERT INTO usage_hourly (
  hour_bucket, conversation_id, project_name, model_canonical, source_kind, is_sidechain,
  n, new_input_sum, cache_read_sum, cache_create_sum, thinking_sum, candidate_sum, output_sum,
  first_ts, last_ts
)
SELECT
  COALESCE(t.hour_bucket, 'unknown'),
  t.conversation_id,
  COALESCE(s.project_name, ''),
  COALESCE(t.model_canonical, 'unknown'),
  t.source_kind,
  t.is_sidechain,
  COUNT(*),
  SUM(COALESCE(t.new_input_tokens, 0)),
  SUM(COALESCE(t.cache_read_tokens, 0)),
  SUM(COALESCE(t.cache_creation_tokens, 0)),
  SUM(COALESCE(t.thinking_tokens, 0)),
  SUM(COALESCE(t.candidate_tokens, 0)),
  SUM(COALESCE(t.total_output_tokens, 0)),
  MIN(t.timestamp_ms),
  MAX(t.timestamp_ms)
FROM turns t
LEFT JOIN sessions s ON s.conversation_id = t.conversation_id
WHERE t.is_checkpoint = 0
GROUP BY
  COALESCE(t.hour_bucket, 'unknown'),
  t.conversation_id,
  COALESCE(s.project_name, ''),
  COALESCE(t.model_canonical, 'unknown'),
  t.source_kind,
  t.is_sidechain;
";
