pub mod schema;

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use agy_core::{
    CheckpointRecord, ModelRegistryEntry, QuotaSnapshotRecord, SessionRecord, SourceKind,
    SourceRecord, TurnRecord, UsageTotals,
};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

const BATCH_ROWS: usize = 2_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreSummary {
    pub sources_count: u64,
    pub sessions_count: u64,
    pub non_checkpoint_turns: u64,
    pub checkpoint_turns: u64,
    pub checkpoints_count: u64,
    pub totals: UsageTotals,
    pub by_source_kind: Vec<(String, u64, UsageTotals)>,
    pub by_model: Vec<(String, u64, UsageTotals)>,
}

pub struct ObserverStore {
    conn: Connection,
}

impl ObserverStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create store dir {}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open observer store {}", path.display()))?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("failed to open in-memory store")?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(schema::INIT_PRAGMAS)
            .context("failed to apply PRAGMAs")?;
        conn.execute_batch(schema::SCHEMA_SQL)
            .context("failed to initialize observer schema")?;
        Ok(Self { conn })
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Checks `usage_hourly` consistency (`SUM(n) == COUNT(*)`) and rebuilds atomically if skewed.
    /// Returns `true` if a rebuild occurred.
    pub fn verify_and_heal_rollups(&mut self) -> Result<bool> {
        let hourly_sum: i64 =
            self.conn
                .query_row("SELECT COALESCE(SUM(n), 0) FROM usage_hourly", [], |r| {
                    r.get(0)
                })?;
        let turns_count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM turns WHERE is_checkpoint = 0",
            [],
            |r| r.get(0),
        )?;

        if hourly_sum == turns_count {
            return Ok(false);
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(schema::REBUILD_HOURLY_SQL)?;
        tx.commit()?;
        Ok(true)
    }

    pub fn rebuild_rollups(&mut self) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(schema::REBUILD_HOURLY_SQL)?;
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_source(&self, rec: &SourceRecord) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO sources (client_type, root_path, account_label, last_seen_at, status)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(root_path) DO UPDATE SET
               client_type   = excluded.client_type,
               account_label = excluded.account_label,
               last_seen_at  = excluded.last_seen_at,
               status        = excluded.status",
            params![
                rec.client_type.as_str(),
                rec.root_path,
                rec.account_label,
                rec.last_seen_at,
                rec.status,
            ],
        )?;
        let id: i64 = self.conn.query_row(
            "SELECT id FROM sources WHERE root_path = ?1",
            params![rec.root_path],
            |r| r.get(0),
        )?;
        Ok(id)
    }

    pub fn upsert_model_registry(&self, entry: &ModelRegistryEntry) -> Result<()> {
        self.conn.execute(
            "INSERT INTO model_registry (
               model_key, enum_id, raw_id, display_name, provider, billing_channel,
               max_tokens, max_output_tokens, pricing_type, deprecated_by, source_kind, last_seen_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(model_key) DO UPDATE SET
               enum_id           = COALESCE(excluded.enum_id, model_registry.enum_id),
               raw_id            = COALESCE(excluded.raw_id, model_registry.raw_id),
               display_name      = COALESCE(excluded.display_name, model_registry.display_name),
               provider          = COALESCE(excluded.provider, model_registry.provider),
               billing_channel   = COALESCE(excluded.billing_channel, model_registry.billing_channel),
               max_tokens        = COALESCE(excluded.max_tokens, model_registry.max_tokens),
               max_output_tokens = COALESCE(excluded.max_output_tokens, model_registry.max_output_tokens),
               pricing_type      = COALESCE(excluded.pricing_type, model_registry.pricing_type),
               deprecated_by     = COALESCE(excluded.deprecated_by, model_registry.deprecated_by),
               last_seen_at      = MAX(model_registry.last_seen_at, excluded.last_seen_at)",
            params![
                entry.model_key,
                entry.enum_id.map(|v| v as i64),
                entry.raw_id,
                entry.display_name,
                entry.provider,
                entry.billing_channel.as_str(),
                entry.max_tokens,
                entry.max_output_tokens,
                entry.pricing_type,
                entry.deprecated_by,
                entry.source_kind.as_str(),
                entry.last_seen_at,
            ],
        )?;
        Ok(())
    }

    /// Loads global learned `enum_id -> model_key` mappings across all scanned sessions.
    pub fn load_enum_map(&self) -> Result<HashMap<u64, String>> {
        let mut stmt = self.conn.prepare(
            "SELECT enum_id, model_key FROM model_registry
             WHERE enum_id IS NOT NULL ORDER BY last_seen_at ASC",
        )?;
        let mut map = HashMap::new();
        let rows = stmt.query_map([], |r| {
            let eid: i64 = r.get(0)?;
            let key: String = r.get(1)?;
            Ok((eid, key))
        })?;
        for row in rows {
            let (eid, key) = row?;
            if eid >= 0 {
                map.insert(eid as u64, key);
            }
        }
        Ok(map)
    }

    /// Inserts or merges a session record, keeping the union of `client_surfaces`.
    pub fn upsert_session(&self, rec: &SessionRecord) -> Result<()> {
        let existing_surfaces: Option<String> = self
            .conn
            .query_row(
                "SELECT client_surfaces_json FROM sessions WHERE conversation_id = ?1",
                params![rec.conversation_id],
                |r| r.get(0),
            )
            .optional()?;

        let mut merged: BTreeSet<String> = BTreeSet::new();
        if let Some(json) = existing_surfaces
            && let Ok(list) = serde_json::from_str::<Vec<String>>(&json)
        {
            merged.extend(list);
        }
        merged.extend(rec.client_surfaces.iter().cloned());
        let surfaces_json = serde_json::to_string(&merged.into_iter().collect::<Vec<_>>())?;

        self.conn.execute(
            "INSERT INTO sessions (
               conversation_id, primary_source_id, client_surfaces_json, account_label,
               title, workspace_uri, project_name, agent_name, parent_conversation_id,
               spawner_conversation_id, nesting_depth, is_coordinator, started_at,
               last_activity_at, dominant_model, status
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT(conversation_id) DO UPDATE SET
               client_surfaces_json    = excluded.client_surfaces_json,
               title                   = COALESCE(NULLIF(excluded.title, ''), sessions.title),
               workspace_uri           = COALESCE(NULLIF(excluded.workspace_uri, ''), sessions.workspace_uri),
               project_name            = COALESCE(NULLIF(excluded.project_name, ''), sessions.project_name),
               agent_name              = COALESCE(NULLIF(excluded.agent_name, ''), sessions.agent_name),
               parent_conversation_id  = COALESCE(NULLIF(excluded.parent_conversation_id, ''), sessions.parent_conversation_id),
               spawner_conversation_id = COALESCE(NULLIF(excluded.spawner_conversation_id, ''), sessions.spawner_conversation_id),
               nesting_depth           = MAX(sessions.nesting_depth, excluded.nesting_depth),
               is_coordinator          = MAX(sessions.is_coordinator, excluded.is_coordinator),
               started_at              = CASE
                                           WHEN sessions.started_at IS NULL THEN excluded.started_at
                                           WHEN excluded.started_at IS NULL THEN sessions.started_at
                                           ELSE MIN(sessions.started_at, excluded.started_at)
                                         END,
               last_activity_at        = CASE
                                           WHEN sessions.last_activity_at IS NULL THEN excluded.last_activity_at
                                           WHEN excluded.last_activity_at IS NULL THEN sessions.last_activity_at
                                           ELSE MAX(sessions.last_activity_at, excluded.last_activity_at)
                                         END,
               dominant_model          = COALESCE(NULLIF(excluded.dominant_model, ''), sessions.dominant_model),
               status                  = COALESCE(NULLIF(excluded.status, ''), sessions.status)",
            params![
                rec.conversation_id,
                rec.primary_source_id,
                surfaces_json,
                rec.account_label,
                rec.title,
                rec.workspace_uri,
                rec.project_name,
                rec.agent_name,
                rec.parent_conversation_id,
                rec.spawner_conversation_id,
                rec.nesting_depth,
                rec.is_coordinator as i64,
                rec.started_at,
                rec.last_activity_at,
                rec.dominant_model,
                rec.status,
            ],
        )?;
        Ok(())
    }

    pub fn index_session_fts(
        &self,
        conversation_id: &str,
        title: Option<&str>,
        workspace_uri: Option<&str>,
        prompt_text: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "DELETE FROM sessions_fts WHERE conversation_id = ?1",
            params![conversation_id],
        )?;
        self.conn.execute(
            "INSERT INTO sessions_fts (conversation_id, title, workspace_uri, prompt_text)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                conversation_id,
                title.unwrap_or(""),
                workspace_uri.unwrap_or(""),
                prompt_text.unwrap_or(""),
            ],
        )?;
        Ok(())
    }

    pub fn search_sessions_fts(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT conversation_id FROM sessions_fts
             WHERE sessions_fts MATCH ?1 LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![query, limit as i64], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Batch-upserts turns in `BATCH_ROWS`-sized `BEGIN IMMEDIATE` transactions.
    pub fn upsert_turns_batch(&mut self, turns: &[TurnRecord]) -> Result<usize> {
        let mut written = 0usize;
        for chunk in turns.chunks(BATCH_ROWS) {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT OR REPLACE INTO turns (
                       conversation_id, step_index, source_kind, timestamp_ms, hour_bucket,
                       model_raw, model_canonical, model_enum,
                       new_input_tokens, cache_read_tokens, cache_creation_tokens,
                       thinking_tokens, candidate_tokens, total_output_tokens,
                       context_max_tokens, ttft_ns, stream_ns, total_ns,
                       decode_tps, tps_reject_reason,
                       is_checkpoint, is_sidechain, is_image_gen,
                       prompt_chars, prompt_text, error_code,
                       measurement_kind, parser_version
                     ) VALUES (
                       ?1, ?2, ?3, ?4, ?5,
                       ?6, ?7, ?8,
                       ?9, ?10, ?11,
                       ?12, ?13, ?14,
                       ?15, ?16, ?17, ?18,
                       ?19, ?20,
                       ?21, ?22, ?23,
                       ?24, ?25, ?26,
                       ?27, ?28
                     )",
                )?;
                for t in chunk {
                    stmt.execute(params![
                        t.conversation_id,
                        t.step_index,
                        t.source_kind.as_str(),
                        t.timestamp_ms,
                        t.hour_bucket,
                        t.model_raw,
                        t.model_canonical,
                        t.model_enum.map(|v| v as i64),
                        t.new_input_tokens.map(|v| v as i64),
                        t.cache_read_tokens.map(|v| v as i64),
                        t.cache_creation_tokens.map(|v| v as i64),
                        t.thinking_tokens.map(|v| v as i64),
                        t.candidate_tokens.map(|v| v as i64),
                        t.total_output_tokens.map(|v| v as i64),
                        t.context_max_tokens.map(|v| v as i64),
                        t.ttft_ns,
                        t.stream_ns,
                        t.total_ns,
                        t.decode_tps,
                        t.tps_reject_reason,
                        t.is_checkpoint as i64,
                        t.is_sidechain as i64,
                        t.is_image_gen as i64,
                        t.prompt_chars,
                        t.prompt_text,
                        t.error_code,
                        t.measurement_kind.as_str(),
                        t.parser_version,
                    ])?;
                    written += 1;
                }
            }
            tx.commit()?;
        }
        Ok(written)
    }

    pub fn delete_turns_after_step(
        &self,
        conversation_id: &str,
        source_kind: &str,
        after_step_inclusive: i64,
    ) -> Result<usize> {
        let count = self.conn.execute(
            "DELETE FROM turns
             WHERE conversation_id = ?1 AND source_kind = ?2 AND step_index >= ?3",
            params![conversation_id, source_kind, after_step_inclusive],
        )?;
        Ok(count)
    }

    pub fn delete_turns_for_source(
        &self,
        conversation_id: &str,
        source_kind: &str,
    ) -> Result<usize> {
        let count = self.conn.execute(
            "DELETE FROM turns WHERE conversation_id = ?1 AND source_kind = ?2",
            params![conversation_id, source_kind],
        )?;
        Ok(count)
    }

    pub fn has_conv_db_turns(&self, conversation_id: &str) -> Result<bool> {
        let exists: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM turns WHERE conversation_id = ?1 AND source_kind = 'conv_db' LIMIT 1",
                params![conversation_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(exists.is_some())
    }

    /// Backfills `unknown-model-<enum>` turns once a later session teaches that enum.
    pub fn backfill_unknown_enums(&mut self, enum_map: &HashMap<u64, String>) -> Result<usize> {
        let mut updated = 0usize;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE turns SET model_canonical = ?1, model_raw = ?2
                 WHERE model_enum = ?3 AND model_canonical LIKE 'unknown-model-%'",
            )?;
            for (eid, raw_slug) in enum_map {
                let canonical = agy_core::normalize_model_slug(raw_slug);
                updated += stmt.execute(params![canonical, raw_slug, *eid as i64])?;
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    pub fn get_checkpoint(&self, file_path: &str) -> Result<Option<CheckpointRecord>> {
        self.conn
            .query_row(
                "SELECT file_path, file_dev, file_ino, file_size, mtime_ns,
                        wal_size, wal_mtime_ns, last_byte_offset, last_step_index,
                        parser_version, status
                 FROM index_checkpoints WHERE file_path = ?1",
                params![file_path],
                |r| {
                    Ok(CheckpointRecord {
                        file_path: r.get(0)?,
                        file_dev: r.get::<_, i64>(1)? as u64,
                        file_ino: r.get::<_, i64>(2)? as u64,
                        file_size: r.get::<_, i64>(3)? as u64,
                        mtime_ns: r.get::<_, i64>(4)? as i128,
                        wal_size: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
                        wal_mtime_ns: r.get::<_, Option<i64>>(6)?.map(|v| v as i128),
                        last_byte_offset: r.get::<_, i64>(7)? as u64,
                        last_step_index: r.get(8)?,
                        parser_version: r.get(9)?,
                        status: r.get(10)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn upsert_checkpoint(&self, cp: &CheckpointRecord) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO index_checkpoints (
               file_path, file_dev, file_ino, file_size, mtime_ns,
               wal_size, wal_mtime_ns, last_byte_offset, last_step_index,
               parser_version, status
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                cp.file_path,
                cp.file_dev as i64,
                cp.file_ino as i64,
                cp.file_size as i64,
                cp.mtime_ns.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
                cp.wal_size.map(|v| v as i64),
                cp.wal_mtime_ns
                    .map(|v| v.clamp(i64::MIN as i128, i64::MAX as i128) as i64),
                cp.last_byte_offset as i64,
                cp.last_step_index,
                cp.parser_version,
                cp.status,
            ],
        )?;
        Ok(())
    }

    /// Inserts a batch of quota snapshots inside a `BEGIN IMMEDIATE` transaction.
    pub fn insert_quota_snapshots(&mut self, snaps: &[QuotaSnapshotRecord]) -> Result<usize> {
        if snaps.is_empty() {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut written = 0usize;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO quota_snapshots (
                   account_label, timestamp_ms, group_name, bucket_id, window_label,
                   remaining_fraction, reset_time_ms, disabled, tier_name, tier_multiplier,
                   source_kind
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            for s in snaps {
                stmt.execute(params![
                    s.account_label,
                    s.timestamp_ms,
                    s.group_name,
                    s.bucket_id,
                    s.window_label,
                    s.remaining_fraction,
                    s.reset_time_ms,
                    s.disabled as i64,
                    s.tier_name,
                    s.tier_multiplier,
                    s.source_kind.as_str(),
                ])?;
                written += 1;
            }
        }
        tx.commit()?;
        Ok(written)
    }

    /// Loads quota snapshots ordered by `timestamp_ms ASC`, optionally filtered by account & time.
    pub fn load_quota_snapshots(
        &self,
        account_label: Option<&str>,
        since_ms: Option<i64>,
    ) -> Result<Vec<QuotaSnapshotRecord>> {
        let mut clauses: Vec<&str> = Vec::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(acct) = account_label {
            clauses.push("account_label = ?");
            values.push(rusqlite::types::Value::Text(acct.to_string()));
        }
        if let Some(since) = since_ms {
            clauses.push("timestamp_ms >= ?");
            values.push(rusqlite::types::Value::Integer(since));
        }
        let where_sql = if clauses.is_empty() {
            "1 = 1".to_string()
        } else {
            clauses.join(" AND ")
        };
        let sql = format!(
            "SELECT account_label, timestamp_ms, group_name, bucket_id, window_label,
                    remaining_fraction, reset_time_ms, disabled, tier_name, tier_multiplier,
                    source_kind
             FROM quota_snapshots WHERE {where_sql}
             ORDER BY timestamp_ms ASC, id ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(values.iter()), |r| {
            let sk_str: String = r.get(10)?;
            Ok(QuotaSnapshotRecord {
                account_label: r.get(0)?,
                timestamp_ms: r.get(1)?,
                group_name: r.get(2)?,
                bucket_id: r.get(3)?,
                window_label: r.get(4)?,
                remaining_fraction: r.get(5)?,
                reset_time_ms: r.get(6)?,
                disabled: r.get::<_, i64>(7)? != 0,
                tier_name: r.get(8)?,
                tier_multiplier: r.get(9)?,
                source_kind: SourceKind::parse(&sk_str).unwrap_or(SourceKind::CliUsage),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Returns the most recent snapshot batch per account (preserving original insertion order).
    pub fn latest_quota_batch(
        &self,
        account_label: Option<&str>,
    ) -> Result<Vec<QuotaSnapshotRecord>> {
        let sql = if account_label.is_some() {
            "SELECT account_label, timestamp_ms, group_name, bucket_id, window_label,
                    remaining_fraction, reset_time_ms, disabled, tier_name, tier_multiplier,
                    source_kind
             FROM quota_snapshots
             WHERE account_label = ?1
               AND timestamp_ms = (SELECT MAX(timestamp_ms) FROM quota_snapshots WHERE account_label = ?1)
             ORDER BY id ASC"
        } else {
            "SELECT q.account_label, q.timestamp_ms, q.group_name, q.bucket_id, q.window_label,
                    q.remaining_fraction, q.reset_time_ms, q.disabled, q.tier_name, q.tier_multiplier,
                    q.source_kind
             FROM quota_snapshots q
             INNER JOIN (
               SELECT account_label, MAX(timestamp_ms) AS max_ts
               FROM quota_snapshots GROUP BY account_label
             ) m ON q.account_label = m.account_label AND q.timestamp_ms = m.max_ts
             ORDER BY q.account_label ASC, q.id ASC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let mapper = |r: &rusqlite::Row<'_>| {
            let sk_str: String = r.get(10)?;
            Ok(QuotaSnapshotRecord {
                account_label: r.get(0)?,
                timestamp_ms: r.get(1)?,
                group_name: r.get(2)?,
                bucket_id: r.get(3)?,
                window_label: r.get(4)?,
                remaining_fraction: r.get(5)?,
                reset_time_ms: r.get(6)?,
                disabled: r.get::<_, i64>(7)? != 0,
                tier_name: r.get(8)?,
                tier_multiplier: r.get(9)?,
                source_kind: SourceKind::parse(&sk_str).unwrap_or(SourceKind::CliUsage),
            })
        };
        let mut out = Vec::new();
        if let Some(acct) = account_label {
            for r in stmt.query_map(params![acct], mapper)? {
                out.push(r?);
            }
        } else {
            for r in stmt.query_map([], mapper)? {
                out.push(r?);
            }
        }
        Ok(out)
    }

    pub fn optimize(&self) -> Result<()> {
        self.conn.execute_batch("PRAGMA optimize;")?;
        Ok(())
    }

    pub fn summary_stats(&self) -> Result<StoreSummary> {
        let sources_count: u64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM sources", [], |r| r.get::<_, i64>(0))?
            as u64;
        let sessions_count: u64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get::<_, i64>(0))?
            as u64;
        let checkpoints_count: u64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM index_checkpoints", [], |r| {
                    r.get::<_, i64>(0)
                })? as u64;
        let non_checkpoint_turns: u64 = self.conn.query_row(
            "SELECT COUNT(*) FROM turns WHERE is_checkpoint = 0",
            [],
            |r| r.get::<_, i64>(0),
        )? as u64;
        let checkpoint_turns: u64 = self.conn.query_row(
            "SELECT COUNT(*) FROM turns WHERE is_checkpoint = 1",
            [],
            |r| r.get::<_, i64>(0),
        )? as u64;

        let totals = self.conn.query_row(
            "SELECT COALESCE(SUM(new_input_tokens),0),
                    COALESCE(SUM(cache_read_tokens),0),
                    COALESCE(SUM(cache_creation_tokens),0),
                    COALESCE(SUM(thinking_tokens),0),
                    COALESCE(SUM(candidate_tokens),0),
                    COALESCE(SUM(total_output_tokens),0)
             FROM turns WHERE is_checkpoint = 0",
            [],
            |r| {
                Ok(UsageTotals {
                    new_input_tokens: r.get::<_, i64>(0)? as u64,
                    cache_read_tokens: r.get::<_, i64>(1)? as u64,
                    cache_creation_tokens: r.get::<_, i64>(2)? as u64,
                    thinking_tokens: r.get::<_, i64>(3)? as u64,
                    candidate_tokens: r.get::<_, i64>(4)? as u64,
                    total_output_tokens: r.get::<_, i64>(5)? as u64,
                })
            },
        )?;

        let mut by_source_kind = Vec::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT source_kind, COUNT(*),
                        COALESCE(SUM(new_input_tokens),0),
                        COALESCE(SUM(cache_read_tokens),0),
                        COALESCE(SUM(cache_creation_tokens),0),
                        COALESCE(SUM(thinking_tokens),0),
                        COALESCE(SUM(candidate_tokens),0),
                        COALESCE(SUM(total_output_tokens),0)
                 FROM turns WHERE is_checkpoint = 0
                 GROUP BY source_kind ORDER BY COUNT(*) DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)? as u64,
                    UsageTotals {
                        new_input_tokens: r.get::<_, i64>(2)? as u64,
                        cache_read_tokens: r.get::<_, i64>(3)? as u64,
                        cache_creation_tokens: r.get::<_, i64>(4)? as u64,
                        thinking_tokens: r.get::<_, i64>(5)? as u64,
                        candidate_tokens: r.get::<_, i64>(6)? as u64,
                        total_output_tokens: r.get::<_, i64>(7)? as u64,
                    },
                ))
            })?;
            for r in rows {
                by_source_kind.push(r?);
            }
        }

        let mut by_model = Vec::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT COALESCE(model_canonical, 'unknown'), COUNT(*),
                        COALESCE(SUM(new_input_tokens),0),
                        COALESCE(SUM(cache_read_tokens),0),
                        COALESCE(SUM(cache_creation_tokens),0),
                        COALESCE(SUM(thinking_tokens),0),
                        COALESCE(SUM(candidate_tokens),0),
                        COALESCE(SUM(total_output_tokens),0)
                 FROM turns WHERE is_checkpoint = 0
                 GROUP BY COALESCE(model_canonical, 'unknown')
                 ORDER BY (COALESCE(SUM(new_input_tokens),0) + COALESCE(SUM(cache_read_tokens),0) + COALESCE(SUM(total_output_tokens),0)) DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)? as u64,
                    UsageTotals {
                        new_input_tokens: r.get::<_, i64>(2)? as u64,
                        cache_read_tokens: r.get::<_, i64>(3)? as u64,
                        cache_creation_tokens: r.get::<_, i64>(4)? as u64,
                        thinking_tokens: r.get::<_, i64>(5)? as u64,
                        candidate_tokens: r.get::<_, i64>(6)? as u64,
                        total_output_tokens: r.get::<_, i64>(7)? as u64,
                    },
                ))
            })?;
            for r in rows {
                by_model.push(r?);
            }
        }

        Ok(StoreSummary {
            sources_count,
            sessions_count,
            non_checkpoint_turns,
            checkpoint_turns,
            checkpoints_count,
            totals,
            by_source_kind,
            by_model,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_core::{ClientType, MeasurementKind, PARSER_VERSION, SourceKind};

    fn mk_turn(conv: &str, step: i64, inp: u64, think: u64, cand: u64, cp: bool) -> TurnRecord {
        TurnRecord {
            conversation_id: conv.into(),
            step_index: step,
            source_kind: SourceKind::ConvDb,
            timestamp_ms: Some(1_767_225_600_000 + step * 1000),
            hour_bucket: Some("2026-01-01T00".into()),
            model_raw: Some("model-x-high".into()),
            model_canonical: Some("model-x".into()),
            model_enum: Some(1999),
            new_input_tokens: Some(inp),
            cache_read_tokens: Some(50),
            cache_creation_tokens: None,
            thinking_tokens: Some(think),
            candidate_tokens: Some(cand),
            total_output_tokens: Some(think + cand),
            context_max_tokens: None,
            ttft_ns: None,
            stream_ns: None,
            total_ns: None,
            decode_tps: None,
            tps_reject_reason: None,
            is_checkpoint: cp,
            is_sidechain: false,
            is_image_gen: false,
            prompt_chars: None,
            prompt_text: None,
            error_code: None,
            measurement_kind: MeasurementKind::Observed,
            parser_version: PARSER_VERSION,
        }
    }

    #[test]
    fn hourly_rollup_triggers_survive_insert_replace_delete_and_self_heal() {
        let mut store = ObserverStore::open_in_memory().unwrap();
        let src_id = store
            .upsert_source(&SourceRecord {
                id: None,
                client_type: ClientType::Desktop,
                root_path: "/tmp/test-root".into(),
                account_label: "host".into(),
                last_seen_at: 1,
                status: "ok".into(),
            })
            .unwrap();

        store
            .upsert_session(&SessionRecord {
                conversation_id: "c1".into(),
                primary_source_id: src_id,
                client_surfaces: vec!["desktop".into()],
                account_label: "host".into(),
                title: Some("Alpha".into()),
                workspace_uri: Some("file:///work/alpha".into()),
                project_name: Some("alpha".into()),
                agent_name: None,
                parent_conversation_id: None,
                spawner_conversation_id: None,
                nesting_depth: 0,
                is_coordinator: false,
                started_at: Some(1_767_225_600_000),
                last_activity_at: Some(1_767_225_605_000),
                dominant_model: Some("model-x".into()),
                status: None,
            })
            .unwrap();

        store
            .upsert_turns_batch(&[
                mk_turn("c1", 1, 100, 10, 20, false),
                mk_turn("c1", 2, 200, 30, 40, false),
                mk_turn("c1", 3, 999, 1, 1, true), // checkpoint excluded from rollup!
            ])
            .unwrap();

        let (n, inp, out): (i64, i64, i64) = store
            .connection()
            .query_row(
                "SELECT SUM(n), SUM(new_input_sum), SUM(output_sum) FROM usage_hourly",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((n, inp, out), (2, 300, 100));

        // Replace step 1 -> recursive_triggers must fire DELETE + INSERT!
        store
            .upsert_turns_batch(&[mk_turn("c1", 1, 500, 50, 50, false)])
            .unwrap();
        let (n2, inp2, out2): (i64, i64, i64) = store
            .connection()
            .query_row(
                "SELECT SUM(n), SUM(new_input_sum), SUM(output_sum) FROM usage_hourly",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((n2, inp2, out2), (2, 700, 170));

        // Delete step 2 -> n drops to 1
        store.delete_turns_after_step("c1", "conv_db", 2).unwrap();
        let n3: i64 = store
            .connection()
            .query_row("SELECT SUM(n) FROM usage_hourly", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n3, 1);

        // Corrupt rollup and verify self-heal fixes it.
        store
            .connection()
            .execute("UPDATE usage_hourly SET n = 999", [])
            .unwrap();
        assert!(store.verify_and_heal_rollups().unwrap());
        let n4: i64 = store
            .connection()
            .query_row("SELECT SUM(n) FROM usage_hourly", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n4, 1);
        assert!(!store.verify_and_heal_rollups().unwrap());

        // FTS5 check
        store
            .index_session_fts(
                "c1",
                Some("Alpha Rust Parser"),
                Some("file:///work/alpha"),
                None,
            )
            .unwrap();
        assert_eq!(store.search_sessions_fts("Parser", 10).unwrap(), vec!["c1"]);
    }

    #[test]
    fn quota_snapshots_persist_disabled_and_latest_batch() {
        let mut store = ObserverStore::open_in_memory().unwrap();
        let snaps = vec![
            QuotaSnapshotRecord {
                account_label: "host".into(),
                timestamp_ms: 1_000,
                group_name: "Gemini Models".into(),
                bucket_id: "gemini-weekly".into(),
                window_label: "weekly".into(),
                remaining_fraction: Some(0.8),
                reset_time_ms: Some(9_000),
                disabled: false,
                tier_name: Some("Ultra".into()),
                tier_multiplier: Some("20x".into()),
                source_kind: SourceKind::Rpc,
            },
            QuotaSnapshotRecord {
                account_label: "host".into(),
                timestamp_ms: 2_000,
                group_name: "Gemini Models".into(),
                bucket_id: "gemini-5h".into(),
                window_label: "5h".into(),
                remaining_fraction: Some(1.0),
                reset_time_ms: None,
                disabled: true,
                tier_name: Some("Ultra".into()),
                tier_multiplier: Some("20x".into()),
                source_kind: SourceKind::CliUsage,
            },
        ];
        assert_eq!(store.insert_quota_snapshots(&snaps).unwrap(), 2);

        let all = store.load_quota_snapshots(Some("host"), None).unwrap();
        assert_eq!(all.len(), 2);
        assert!(all[1].disabled);
        assert_eq!(all[1].reset_time_ms, None);

        let latest = store.latest_quota_batch(Some("host")).unwrap();
        assert_eq!(latest.len(), 1);
        assert_eq!(latest[0].bucket_id, "gemini-5h");
        assert_eq!(latest[0].timestamp_ms, 2_000);
    }
}
