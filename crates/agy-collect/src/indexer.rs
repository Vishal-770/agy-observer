use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use agy_core::{
    BillingChannel, CheckpointRecord, ClientType, MeasurementKind, ModelRegistryEntry,
    PARSER_VERSION, SessionRecord, SourceKind, SourceRecord,
};
use agy_store::ObserverStore;
use anyhow::Result;
use chrono::Utc;

use crate::conv_db::{parse_conv_db, stat_conv_db};
use crate::discovery::{DiscoveredRoot, discover_default_roots, discover_roots};
use crate::summaries::read_conversation_summaries;
use crate::transcript::{extract_transcript_step_models, parse_transcript_incremental};

#[derive(Debug, Clone, Default)]
pub struct SyncReport {
    pub roots_scanned: usize,
    pub summaries_seen: usize,
    pub conv_dbs_indexed: usize,
    pub conv_dbs_skipped: usize,
    pub transcripts_indexed: usize,
    pub transcripts_skipped: usize,
    pub legacy_pbs_registered: usize,
    pub turns_written: usize,
    pub enums_learned: usize,
    pub enums_backfilled: usize,
    pub errors: Vec<String>,
    pub elapsed_ms: u128,
}

#[derive(Debug, Clone)]
pub struct Collector {
    roots: Vec<DiscoveredRoot>,
}

impl Collector {
    pub fn new(roots: Vec<DiscoveredRoot>) -> Self {
        Self { roots }
    }

    pub fn from_home(home_dir: &Path, include_backup: bool) -> Self {
        Self::new(discover_roots(home_dir, include_backup))
    }

    pub fn from_default_env(include_backup: bool) -> Self {
        Self::new(discover_default_roots(include_backup))
    }

    pub fn roots(&self) -> &[DiscoveredRoot] {
        &self.roots
    }

    /// Runs an incremental, read-only sync across all configured roots into `store`.
    /// Priority per conversation: `conv_db` > `transcript` > `legacy_pb`.
    pub fn sync_all(&self, store: &mut ObserverStore) -> Result<SyncReport> {
        let start = Instant::now();
        let now_ms = Utc::now().timestamp_millis();
        let mut report = SyncReport {
            roots_scanned: self.roots.len(),
            ..Default::default()
        };

        // 1. Register sources & read conversation_summaries.db
        let mut source_ids: Vec<(DiscoveredRoot, i64)> = Vec::with_capacity(self.roots.len());
        let mut summary_source_map: HashMap<String, i64> = HashMap::new();

        for root in &self.roots {
            let sid = store.upsert_source(&SourceRecord {
                id: None,
                client_type: root.client_type,
                root_path: root.path.to_string_lossy().to_string(),
                account_label: root.account_label.clone(),
                last_seen_at: now_ms,
                status: "ok".to_string(),
            })?;
            summary_source_map.insert(
                root.path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string(),
                sid,
            );
            source_ids.push((root.clone(), sid));
        }

        // Load summaries from all roots (checkpointed via WAL fingerprint for fast warm sync).
        for (root, sid) in &source_ids {
            let sum_path = root.path.join("conversation_summaries.db");
            if !sum_path.is_file() {
                continue;
            }
            let sum_key = sum_path.to_string_lossy().to_string();
            let sum_fp = stat_conv_db(&sum_path).ok();
            if let Some(fp) = &sum_fp
                && let Some(cp) = store.get_checkpoint(&sum_key)?
                && cp.file_dev == fp.file_dev
                && cp.file_ino == fp.file_ino
                && cp.file_size == fp.file_size
                && cp.mtime_ns == fp.mtime_ns
                && wal_fingerprint_matches(
                    cp.wal_size,
                    cp.wal_mtime_ns,
                    fp.wal_size,
                    fp.wal_mtime_ns,
                )
                && cp.parser_version == PARSER_VERSION
            {
                continue;
            }

            match read_conversation_summaries(&sum_path) {
                Ok(rows) => {
                    report.summaries_seen += rows.len();
                    for row in rows {
                        let primary_sid = row
                            .app_data_dir
                            .as_deref()
                            .and_then(|d| summary_source_map.get(d).copied())
                            .unwrap_or(*sid);
                        let surface = client_surface_label(
                            root.client_type,
                            row.source.as_deref(),
                            row.app_data_dir.as_deref(),
                        );
                        let project_name =
                            row.workspace_uri.as_deref().and_then(project_name_from_uri);
                        store.upsert_session(&SessionRecord {
                            conversation_id: row.conversation_id,
                            primary_source_id: primary_sid,
                            client_surfaces: vec![surface],
                            account_label: root.account_label.clone(),
                            title: row.title,
                            workspace_uri: row.workspace_uri,
                            project_name,
                            agent_name: row.agent_name,
                            parent_conversation_id: row.parent_conversation_id,
                            spawner_conversation_id: row.spawner_conversation_id,
                            nesting_depth: row.nesting_depth,
                            is_coordinator: row.is_coordinator,
                            started_at: None,
                            last_activity_at: row.last_modified_ms,
                            dominant_model: None,
                            status: row.status,
                        })?;
                    }
                    if let Some(fp) = sum_fp {
                        store.upsert_checkpoint(&CheckpointRecord {
                            file_path: sum_key,
                            file_dev: fp.file_dev,
                            file_ino: fp.file_ino,
                            file_size: fp.file_size,
                            mtime_ns: fp.mtime_ns,
                            wal_size: fp.wal_size,
                            wal_mtime_ns: fp.wal_mtime_ns,
                            last_byte_offset: 0,
                            last_step_index: -1,
                            parser_version: PARSER_VERSION,
                            status: "ok".to_string(),
                        })?;
                    }
                }
                Err(e) => {
                    report
                        .errors
                        .push(format!("summaries {}: {e}", sum_path.display()));
                }
            }
        }

        let mut enum_map = store.load_enum_map()?;
        let mut conv_db_covered: HashSet<String> = HashSet::new();
        let mut newly_learned: HashMap<u64, String> = HashMap::new();

        // 2. Index conversations/*.db FIRST (highest accuracy + teaches model_enum registry)
        let mut db_files: Vec<(DiscoveredRoot, i64, String, PathBuf)> = Vec::new();
        for (root, sid) in &source_ids {
            let conv_dir = root.path.join("conversations");
            if !conv_dir.is_dir() {
                continue;
            }
            if let Ok(entries) = fs::read_dir(&conv_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) == Some("db")
                        && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                    {
                        db_files.push((root.clone(), *sid, stem.to_string(), path));
                    }
                }
            }
        }
        // Deterministic ordering; newest mtime last isn't needed since we dedupe by conv_id.
        db_files.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.3.cmp(&b.3)));

        for (root, sid, conv_id, path) in db_files {
            conv_db_covered.insert(conv_id.clone());
            let key = path.to_string_lossy().to_string();
            let fp = match stat_conv_db(&path) {
                Ok(f) => f,
                Err(e) => {
                    report.errors.push(format!("stat {}: {e}", path.display()));
                    continue;
                }
            };

            if let Some(cp) = store.get_checkpoint(&key)?
                && cp.file_dev == fp.file_dev
                && cp.file_ino == fp.file_ino
                && cp.file_size == fp.file_size
                && cp.mtime_ns == fp.mtime_ns
                && wal_fingerprint_matches(
                    cp.wal_size,
                    cp.wal_mtime_ns,
                    fp.wal_size,
                    fp.wal_mtime_ns,
                )
                && cp.parser_version == PARSER_VERSION
            {
                report.conv_dbs_skipped += 1;
                continue;
            }

            let db_mtime_ms = (fp.mtime_ns / 1_000_000) as i64;
            match parse_conv_db(&path, &conv_id, &enum_map, Some(db_mtime_ms)) {
                Ok(mut parsed) => {
                    for (eid, slug) in &parsed.learned_enums {
                        let is_new = enum_map.get(eid) != Some(slug);
                        enum_map.insert(*eid, slug.clone());
                        if is_new {
                            newly_learned.insert(*eid, slug.clone());
                            report.enums_learned += 1;
                        }
                        store.upsert_model_registry(&ModelRegistryEntry {
                            model_key: slug.clone(),
                            enum_id: Some(*eid),
                            raw_id: Some(slug.clone()),
                            display_name: None,
                            provider: None,
                            billing_channel: agy_core::classify_billing_channel(slug, None, None),
                            max_tokens: None,
                            max_output_tokens: None,
                            pricing_type: None,
                            deprecated_by: None,
                            source_kind: SourceKind::GenMetadata,
                            last_seen_at: now_ms,
                        })?;
                    }

                    // Optimization: cross-pollinate `transcript.jsonl` model slugs onto any
                    // `unknown-model-<enum>` turns so new models resolve dynamically across all DBs.
                    let has_unknown_enum = parsed.turns.iter().any(|t| {
                        t.model_enum.is_some()
                            && t.model_canonical
                                .as_deref()
                                .is_some_and(|m| m.starts_with("unknown-model-"))
                    });
                    if has_unknown_enum {
                        let sibling_tp = source_ids.iter().find_map(|(r, _)| {
                            let cand = r
                                .path
                                .join("brain")
                                .join(&conv_id)
                                .join(".system_generated")
                                .join("logs")
                                .join("transcript.jsonl");
                            cand.is_file().then_some(cand)
                        });
                        if let Some(tp_path) = sibling_tp {
                            let tp_models = extract_transcript_step_models(&tp_path);
                            let mut cross_learned = Vec::new();
                            for t in &mut parsed.turns {
                                if let Some(eid) = t.model_enum
                                    && t.model_canonical
                                        .as_deref()
                                        .is_some_and(|m| m.starts_with("unknown-model-"))
                                    && let Some(slug) = tp_models.get(&t.step_index)
                                {
                                    let canonical = agy_core::normalize_model_slug(slug);
                                    t.model_raw = Some(slug.clone());
                                    t.model_canonical = Some(canonical.clone());
                                    if let std::collections::hash_map::Entry::Vacant(e) =
                                        enum_map.entry(eid)
                                    {
                                        e.insert(slug.clone());
                                        newly_learned.insert(eid, slug.clone());
                                        report.enums_learned += 1;
                                        cross_learned.push((eid, slug.clone()));
                                    }
                                }
                            }
                            for (eid, slug) in cross_learned {
                                store.upsert_model_registry(&ModelRegistryEntry {
                                    model_key: slug.clone(),
                                    enum_id: Some(eid),
                                    raw_id: Some(slug.clone()),
                                    display_name: None,
                                    provider: None,
                                    billing_channel: agy_core::classify_billing_channel(
                                        &slug, None, None,
                                    ),
                                    max_tokens: None,
                                    max_output_tokens: None,
                                    pricing_type: None,
                                    deprecated_by: None,
                                    source_kind: SourceKind::Transcript,
                                    last_seen_at: now_ms,
                                })?;
                            }
                        }
                    }

                    let project_name = parsed
                        .workspace_uri
                        .as_deref()
                        .and_then(project_name_from_uri);
                    store.upsert_session(&SessionRecord {
                        conversation_id: conv_id.clone(),
                        primary_source_id: sid,
                        client_surfaces: vec![root.client_type.as_str().to_string()],
                        account_label: root.account_label.clone(),
                        title: parsed.title.clone(),
                        workspace_uri: parsed.workspace_uri.clone(),
                        project_name,
                        agent_name: None,
                        parent_conversation_id: None,
                        spawner_conversation_id: None,
                        nesting_depth: 0,
                        is_coordinator: false,
                        started_at: parsed.started_at_ms,
                        last_activity_at: parsed.last_activity_ms,
                        dominant_model: parsed.dominant_model.clone(),
                        status: None,
                    })?;

                    if parsed.title.is_some() || parsed.workspace_uri.is_some() {
                        store.index_session_fts(
                            &conv_id,
                            parsed.title.as_deref(),
                            parsed.workspace_uri.as_deref(),
                            None,
                        )?;
                    }

                    // Replace conv_db turns cleanly so rewinds/re-indexes never leave ghosts.
                    store.delete_turns_for_source(&conv_id, SourceKind::ConvDb.as_str())?;
                    if !parsed.turns.is_empty() {
                        // Drop any lower-priority transcript turns now superseded by conv_db.
                        store.delete_turns_for_source(&conv_id, SourceKind::Transcript.as_str())?;
                        report.turns_written += store.upsert_turns_batch(&parsed.turns)?;
                    }

                    store.upsert_checkpoint(&CheckpointRecord {
                        file_path: key,
                        file_dev: fp.file_dev,
                        file_ino: fp.file_ino,
                        file_size: fp.file_size,
                        mtime_ns: fp.mtime_ns,
                        wal_size: fp.wal_size,
                        wal_mtime_ns: fp.wal_mtime_ns,
                        last_byte_offset: 0,
                        last_step_index: parsed.last_step_index,
                        parser_version: PARSER_VERSION,
                        status: "ok".to_string(),
                    })?;
                    report.conv_dbs_indexed += 1;
                }
                Err(e) => {
                    report
                        .errors
                        .push(format!("conv_db {}: {e}", path.display()));
                }
            }
        }

        // Backfill any turns recorded earlier in this pass as `unknown-model-<enum>`.
        if !newly_learned.is_empty() {
            report.enums_backfilled = store.backfill_unknown_enums(&newly_learned)?;
        }

        // 3. Index brain/*/transcript.jsonl ONLY for conversations lacking conv_db turns.
        for (root, sid) in &source_ids {
            let brain_dir = root.path.join("brain");
            if !brain_dir.is_dir() {
                continue;
            }
            let Ok(entries) = fs::read_dir(&brain_dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let conv_dir = entry.path();
                if !conv_dir.is_dir() {
                    continue;
                }
                let conv_id = entry.file_name().to_string_lossy().to_string();
                let tp = conv_dir
                    .join(".system_generated")
                    .join("logs")
                    .join("transcript.jsonl");
                if !tp.is_file() {
                    continue;
                }
                if conv_db_covered.contains(&conv_id) && store.has_conv_db_turns(&conv_id)? {
                    continue;
                }

                let key = tp.to_string_lossy().to_string();
                let prev = store.get_checkpoint(&key)?;
                let (p_dev, p_ino, p_off, p_step, force) = match &prev {
                    Some(cp) => (
                        cp.file_dev,
                        cp.file_ino,
                        cp.last_byte_offset,
                        cp.last_step_index,
                        cp.parser_version != PARSER_VERSION,
                    ),
                    None => (0, 0, 0, -1, false),
                };

                match parse_transcript_incremental(
                    &tp, &conv_id, p_dev, p_ino, p_off, p_step, force,
                ) {
                    Ok(batch) => {
                        if batch.skipped_unchanged {
                            report.transcripts_skipped += 1;
                            continue;
                        }
                        if batch.reset_from_start {
                            store.delete_turns_for_source(
                                &conv_id,
                                SourceKind::Transcript.as_str(),
                            )?;
                        } else if let Some(rw) = batch.rewound_from_step {
                            store.delete_turns_after_step(
                                &conv_id,
                                SourceKind::Transcript.as_str(),
                                rw,
                            )?;
                        }

                        store.upsert_session(&SessionRecord {
                            conversation_id: conv_id.clone(),
                            primary_source_id: *sid,
                            client_surfaces: vec![root.client_type.as_str().to_string()],
                            account_label: root.account_label.clone(),
                            title: batch.first_user_title,
                            workspace_uri: None,
                            project_name: None,
                            agent_name: None,
                            parent_conversation_id: None,
                            spawner_conversation_id: None,
                            nesting_depth: 0,
                            is_coordinator: false,
                            started_at: None,
                            last_activity_at: Some((batch.mtime_ns / 1_000_000) as i64),
                            dominant_model: None,
                            status: None,
                        })?;

                        if !batch.turns.is_empty() {
                            report.turns_written += store.upsert_turns_batch(&batch.turns)?;
                        }

                        store.upsert_checkpoint(&CheckpointRecord {
                            file_path: key,
                            file_dev: batch.file_dev,
                            file_ino: batch.file_ino,
                            file_size: batch.file_size,
                            mtime_ns: batch.mtime_ns,
                            wal_size: None,
                            wal_mtime_ns: None,
                            last_byte_offset: batch.new_offset,
                            last_step_index: batch.last_step_index,
                            parser_version: PARSER_VERSION,
                            status: "ok".to_string(),
                        })?;
                        report.transcripts_indexed += 1;
                    }
                    Err(e) => {
                        report
                            .errors
                            .push(format!("transcript {}: {e}", tp.display()));
                    }
                }
            }
        }

        // 4. Register legacy .pb conversations not already represented (honest Unknown tokens).
        let mut pb_seen: HashSet<String> = HashSet::new();
        for (root, sid) in &source_ids {
            let conv_dir = root.path.join("conversations");
            if !conv_dir.is_dir() {
                continue;
            }
            if let Ok(entries) = fs::read_dir(&conv_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) != Some("pb") {
                        continue;
                    }
                    let Some(conv_id) = path.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if conv_db_covered.contains(conv_id) {
                        continue;
                    }
                    let is_first = pb_seen.insert(conv_id.to_string());
                    let mtime_ms = agy_core::file_fingerprint(&path)
                        .ok()
                        .map(|(_, _, m)| (m / 1_000_000) as i64);
                    store.upsert_session(&SessionRecord {
                        conversation_id: conv_id.to_string(),
                        primary_source_id: *sid,
                        client_surfaces: vec![root.client_type.as_str().to_string()],
                        account_label: root.account_label.clone(),
                        title: None,
                        workspace_uri: None,
                        project_name: None,
                        agent_name: None,
                        parent_conversation_id: None,
                        spawner_conversation_id: None,
                        nesting_depth: 0,
                        is_coordinator: false,
                        started_at: None,
                        last_activity_at: mtime_ms,
                        dominant_model: None,
                        status: Some(MeasurementKind::Unknown.as_str().to_string()),
                    })?;
                    if is_first {
                        report.legacy_pbs_registered += 1;
                    }
                }
            }
        }

        // Ensure BillingChannel import stays meaningful if future RPC writes go here.
        let _ = BillingChannel::Unknown;

        // Normal INSERT/DELETE triggers keep `usage_hourly` exact; only do a full
        // rebuild when `backfill_unknown_enums` mutated model_canonical in place.
        if report.enums_backfilled > 0 {
            store.rebuild_rollups()?;
        }
        if report.turns_written > 0 || report.enums_backfilled > 0 {
            store.optimize()?;
        }

        report.elapsed_ms = start.elapsed().as_millis();
        Ok(report)
    }
}

fn client_surface_label(
    root_type: ClientType,
    source: Option<&str>,
    app_data_dir: Option<&str>,
) -> String {
    if source.is_some_and(|s| s.contains("CLI")) || app_data_dir.is_some_and(|d| d.contains("cli"))
    {
        return ClientType::Cli.as_str().to_string();
    }
    if app_data_dir.is_some_and(|d| d.contains("ide")) {
        return ClientType::Ide.as_str().to_string();
    }
    root_type.as_str().to_string()
}

fn wal_fingerprint_matches(
    cp_size: Option<u64>,
    cp_mtime: Option<i128>,
    fp_size: Option<u64>,
    fp_mtime: Option<i128>,
) -> bool {
    // SQLite creates an empty 0-byte `-wal` file when opening a WAL DB read-only.
    // Semantically, absent (`None`) and 0-byte (`Some(0)`) both contain zero WAL frames.
    match (cp_size.unwrap_or(0), fp_size.unwrap_or(0)) {
        (0, 0) => true,
        (a, b) if a == b => cp_mtime == fp_mtime,
        _ => false,
    }
}

fn project_name_from_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim().trim_end_matches('/');
    let tail = trimmed.rsplit('/').next()?;
    if tail.is_empty() {
        None
    } else {
        Some(tail.to_string())
    }
}
