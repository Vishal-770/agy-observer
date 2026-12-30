use std::collections::HashSet;
use std::fs;
use std::time::Instant;

use agy_collect::{Collector, discover_default_roots, open_readonly_sqlite};
use agy_proto::decode_step_metadata;
use agy_store::ObserverStore;
use anyhow::Result;

fn main() -> Result<()> {
    let roots = discover_default_roots(false);
    println!("Discovered {} roots (backup excluded):", roots.len());
    for r in &roots {
        println!("  - {:?}: {}", r.client_type, r.path.display());
    }

    let tmp = tempfile::tempdir()?;
    let db_path = tmp.path().join("observer.db");
    let mut store = ObserverStore::open(&db_path)?;
    let collector = Collector::from_default_env(false);

    // Cold full index
    let r_cold = collector.sync_all(&mut store)?;
    println!(
        "\nCold sync: {} ms | summaries={} db_idx={} db_skip={} tr_idx={} tr_skip={} pb={} turns={} enums_learned={} enums_backfilled={} errors={}",
        r_cold.elapsed_ms,
        r_cold.summaries_seen,
        r_cold.conv_dbs_indexed,
        r_cold.conv_dbs_skipped,
        r_cold.transcripts_indexed,
        r_cold.transcripts_skipped,
        r_cold.legacy_pbs_registered,
        r_cold.turns_written,
        r_cold.enums_learned,
        r_cold.enums_backfilled,
        r_cold.errors.len(),
    );
    if !r_cold.errors.is_empty() {
        for e in r_cold.errors.iter().take(10) {
            println!("  ERR: {}", agy_core::redact_sensitive(e));
        }
    }

    // Warm no-op re-index
    let r_warm = collector.sync_all(&mut store)?;
    println!(
        "Warm sync: {} ms | db_idx={} db_skip={} tr_idx={} tr_skip={} turns={}",
        r_warm.elapsed_ms,
        r_warm.conv_dbs_indexed,
        r_warm.conv_dbs_skipped,
        r_warm.transcripts_indexed,
        r_warm.transcripts_skipped,
        r_warm.turns_written,
    );

    // Rollup self-check
    let healed = store.verify_and_heal_rollups()?;
    println!("Rollup self-heal triggered: {healed}");

    let stats = store.summary_stats()?;
    println!(
        "\nStore summary: sources={} sessions={} turns={} checkpoint_turns={} checkpoints={}",
        stats.sources_count,
        stats.sessions_count,
        stats.non_checkpoint_turns,
        stats.checkpoint_turns,
        stats.checkpoints_count,
    );
    println!(
        "Totals: new_in={} cache_read={} cache_create={} thinking={} candidate={} output={} total={}",
        stats.totals.new_input_tokens,
        stats.totals.cache_read_tokens,
        stats.totals.cache_creation_tokens,
        stats.totals.thinking_tokens,
        stats.totals.candidate_tokens,
        stats.totals.total_output_tokens,
        stats.totals.total_tokens(),
    );
    println!("By source_kind:");
    for (sk, cnt, tot) in &stats.by_source_kind {
        println!(
            "  {sk:12} turns={cnt:6} new_in={} cache_read={} think={} cand={} out={}",
            tot.new_input_tokens,
            tot.cache_read_tokens,
            tot.thinking_tokens,
            tot.candidate_tokens,
            tot.total_output_tokens,
        );
    }
    println!("Top models:");
    for (m, cnt, tot) in stats.by_model.iter().take(15) {
        println!(
            "  {m:30} turns={cnt:5} total={} think={} cand={}",
            tot.total_tokens(),
            tot.thinking_tokens,
            tot.candidate_tokens,
        );
    }

    // Independent raw SQLite cross-check over all conversations/*.db (exact parity check!)
    let t0 = Instant::now();
    let mut seen_conv = HashSet::new();
    let mut raw_turns = 0u64;
    let mut raw_in = 0u64;
    let mut raw_cache = 0u64;
    let mut raw_think = 0u64;
    let mut raw_cand = 0u64;
    let mut raw_out = 0u64;
    let mut sum_mismatch = 0u64;

    for r in &roots {
        let conv_dir = r.path.join("conversations");
        if !conv_dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&conv_dir)?.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("db") {
                continue;
            }
            let Some(cid) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if !seen_conv.insert(cid.to_string()) {
                continue;
            }
            let conn = open_readonly_sqlite(&p)?;
            let has_steps: bool = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type='table' AND name='steps'",
                    [],
                    |_| Ok(true),
                )
                .unwrap_or(false);
            if !has_steps {
                continue;
            }
            let mut stmt = conn.prepare("SELECT metadata FROM steps WHERE metadata IS NOT NULL")?;
            let rows = stmt.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
            for row in rows {
                let blob = row?;
                if let Some(u) = decode_step_metadata(&blob).usage {
                    raw_turns += 1;
                    raw_in += u.new_input_tokens;
                    raw_cache += u.cache_read_tokens;
                    raw_think += u.thinking_tokens;
                    raw_cand += u.candidate_tokens;
                    raw_out += u.total_output_tokens;
                    if u.thinking_tokens + u.candidate_tokens != u.total_output_tokens {
                        sum_mismatch += 1;
                    }
                }
            }
        }
    }

    let (db_turns, db_in, db_cache, db_think, db_cand, db_out): (i64, i64, i64, i64, i64, i64) =
        store.connection().query_row(
            "SELECT COUNT(*),
                    COALESCE(SUM(new_input_tokens),0),
                    COALESCE(SUM(cache_read_tokens),0),
                    COALESCE(SUM(thinking_tokens),0),
                    COALESCE(SUM(candidate_tokens),0),
                    COALESCE(SUM(total_output_tokens),0)
             FROM turns WHERE source_kind = 'conv_db' AND is_checkpoint = 0",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )?;

    println!(
        "\nRaw DB cross-check ({} ms, {} unique .db): f9+f10!=f3 mismatches={sum_mismatch}",
        t0.elapsed().as_millis(),
        seen_conv.len(),
    );
    println!(
        "  delta turns={} in={} cache={} think={} cand={} out={}",
        db_turns as i128 - raw_turns as i128,
        db_in as i128 - raw_in as i128,
        db_cache as i128 - raw_cache as i128,
        db_think as i128 - raw_think as i128,
        db_cand as i128 - raw_cand as i128,
        db_out as i128 - raw_out as i128,
    );

    // Ensure zero antigravity-backup paths leaked into sources.
    let backup_leaks: i64 = store.connection().query_row(
        "SELECT COUNT(*) FROM sources WHERE root_path LIKE '%antigravity-backup%'",
        [],
        |r| r.get(0),
    )?;
    println!("Backup source leaks: {backup_leaks}");

    Ok(())
}
