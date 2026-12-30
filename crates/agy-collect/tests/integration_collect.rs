use std::fs;
use std::path::Path;

use agy_collect::Collector;
use agy_store::ObserverStore;
use rusqlite::{Connection, params};

fn enc_varint(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let mut b = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn enc_v(field: u32, v: u64, out: &mut Vec<u8>) {
    enc_varint(u64::from(field) << 3, out);
    enc_varint(v, out);
}

fn enc_b(field: u32, data: &[u8], out: &mut Vec<u8>) {
    enc_varint((u64::from(field) << 3) | 2, out);
    enc_varint(data.len() as u64, out);
    out.extend_from_slice(data);
}

fn build_ts(sec: u64) -> Vec<u8> {
    let mut b = Vec::new();
    enc_v(1, sec, &mut b);
    b
}

fn build_step_meta(
    sec: u64,
    enum_id: u64,
    new_in: u64,
    cache_read: u64,
    think: u64,
    cand: u64,
) -> Vec<u8> {
    let mut u = Vec::new();
    enc_v(1, enum_id, &mut u);
    enc_v(2, new_in, &mut u);
    enc_v(3, think + cand, &mut u);
    enc_v(5, cache_read, &mut u);
    enc_v(9, think, &mut u);
    enc_v(10, cand, &mut u);

    let mut m = Vec::new();
    enc_b(1, &build_ts(sec), &mut m);
    enc_b(9, &u, &mut m);
    m
}

fn build_gen_meta(slug: Option<&str>, last_step_idx: i64, enum_str: &str) -> Vec<u8> {
    let mut kv_step = Vec::new();
    enc_b(1, b"last_step_index", &mut kv_step);
    enc_b(2, last_step_idx.to_string().as_bytes(), &mut kv_step);

    let mut kv_enum = Vec::new();
    enc_b(1, b"model_enum", &mut kv_enum);
    enc_b(2, enum_str.as_bytes(), &mut kv_enum);

    let mut rec = Vec::new();
    if let Some(s) = slug {
        enc_b(19, s.as_bytes(), &mut rec);
    }
    enc_b(20, &kv_step, &mut rec);
    enc_b(20, &kv_enum, &mut rec);

    let mut outer = Vec::new();
    enc_b(1, &rec, &mut outer);
    outer
}

fn create_conv_db(path: &Path) -> Connection {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE steps (
           idx INTEGER PRIMARY KEY,
           step_type INTEGER NOT NULL DEFAULT 0,
           status INTEGER NOT NULL DEFAULT 0,
           metadata BLOB,
           step_payload BLOB
         );
         CREATE TABLE gen_metadata (
           idx INTEGER PRIMARY KEY,
           data BLOB,
           size INTEGER NOT NULL DEFAULT 0
         );",
    )
    .unwrap();
    conn
}

#[test]
fn cross_session_enum_learning_sparse_steps_and_no_hardcoded_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let conv_dir = home.join(".gemini/antigravity/conversations");

    // Session A: dense gen_metadata.idx (0) teaches M999 -> brand-new-model-x at sparse step 5.
    let db_a = create_conv_db(&conv_dir.join("sess-a.db"));
    let gm_a = build_gen_meta(Some("brand-new-model-x"), 5, "MODEL_PLACEHOLDER_M999");
    db_a.execute(
        "INSERT INTO gen_metadata VALUES (0, ?1, ?2)",
        params![gm_a, gm_a.len() as i64],
    )
    .unwrap();
    let meta_a5 = build_step_meta(1_767_225_600, 1999, 1000, 2000, 300, 700);
    db_a.execute(
        "INSERT INTO steps VALUES (5, 1, 1, ?1, NULL)",
        params![meta_a5],
    )
    .unwrap();
    drop(db_a);

    // Session B: omits f19 completely! Uses enum 1999 (learned from A) and unseen enum 1888.
    let db_b = create_conv_db(&conv_dir.join("sess-b.db"));
    let gm_b = build_gen_meta(None, 12, "MODEL_PLACEHOLDER_M999");
    db_b.execute(
        "INSERT INTO gen_metadata VALUES (0, ?1, ?2)",
        params![gm_b, gm_b.len() as i64],
    )
    .unwrap();
    let meta_b12 = build_step_meta(1_767_225_700, 1999, 400, 100, 50, 150);
    let meta_b19 = build_step_meta(1_767_225_800, 1888, 200, 0, 20, 80);
    db_b.execute(
        "INSERT INTO steps VALUES (12, 1, 1, ?1, NULL)",
        params![meta_b12],
    )
    .unwrap();
    db_b.execute(
        "INSERT INTO steps VALUES (19, 1, 1, ?1, NULL)",
        params![meta_b19],
    )
    .unwrap();
    drop(db_b);

    let collector = Collector::from_home(home, false);
    let mut store = ObserverStore::open_in_memory().unwrap();
    let r1 = collector.sync_all(&mut store).unwrap();
    assert_eq!(r1.conv_dbs_indexed, 2);
    assert!(r1.errors.is_empty());

    let m_b12: String = store
        .connection()
        .query_row(
            "SELECT model_canonical FROM turns WHERE conversation_id = 'sess-b' AND step_index = 12",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let m_b19: String = store
        .connection()
        .query_row(
            "SELECT model_canonical FROM turns WHERE conversation_id = 'sess-b' AND step_index = 19",
            [],
            |r| r.get(0),
        )
        .unwrap();

    assert_eq!(m_b12, "brand-new-model-x");
    assert_eq!(m_b19, "unknown-model-1888");

    // Warm re-index skips both DBs cleanly.
    let r2 = collector.sync_all(&mut store).unwrap();
    assert_eq!(r2.conv_dbs_indexed, 0);
    assert_eq!(r2.conv_dbs_skipped, 2);
}

#[test]
fn overlapping_roots_backup_excluded_and_live_wal_detected() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();

    // Primary desktop DB kept open with WAL mode so uncheckpointed writes live in -wal!
    let desktop_db_path = home.join(".gemini/antigravity/conversations/shared-1.db");
    let live_conn = create_conv_db(&desktop_db_path);
    let gm = build_gen_meta(Some("model-alpha"), 1, "MODEL_PLACEHOLDER_M700");
    live_conn
        .execute(
            "INSERT INTO gen_metadata VALUES (0, ?1, ?2)",
            params![gm, gm.len() as i64],
        )
        .unwrap();
    let m1 = build_step_meta(1_767_225_600, 1700, 100, 50, 10, 40);
    live_conn
        .execute("INSERT INTO steps VALUES (1, 1, 1, ?1, NULL)", params![m1])
        .unwrap();

    // Duplicate legacy .pb in antigravity-ide (must NOT double-count!)
    let ide_pb = home.join(".gemini/antigravity-ide/conversations/shared-1.pb");
    fs::create_dir_all(ide_pb.parent().unwrap()).unwrap();
    fs::write(&ide_pb, b"legacy-pb").unwrap();

    // Backup directory with fake DB (MUST be ignored!)
    let backup_db = create_conv_db(&home.join(".gemini/antigravity-backup/conversations/bak-1.db"));
    let mb = build_step_meta(1_767_225_600, 1700, 99999, 0, 0, 99999);
    backup_db
        .execute("INSERT INTO steps VALUES (1, 1, 1, ?1, NULL)", params![mb])
        .unwrap();
    drop(backup_db);

    // CLI root with transcript-only session (no .db)
    let cli_tp =
        home.join(".gemini/antigravity-cli/brain/cli-only/.system_generated/logs/transcript.jsonl");
    fs::create_dir_all(cli_tp.parent().unwrap()).unwrap();
    fs::write(
        &cli_tp,
        "{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"model\":\"model-cli\",\"input_tokens\":50,\"cache_read_tokens\":10,\"output_tokens\":20,\"created_at\":\"2026-12-01T10:00:00Z\"}\n",
    )
    .unwrap();

    let collector = Collector::from_home(home, false);
    let mut store = ObserverStore::open_in_memory().unwrap();
    collector.sync_all(&mut store).unwrap();

    let s1 = store.summary_stats().unwrap();
    assert_eq!(s1.sessions_count, 2); // shared-1 + cli-only (NO bak-1!)
    assert_eq!(s1.non_checkpoint_turns, 2);
    assert_eq!(s1.totals.new_input_tokens, 150);

    // Now commit step 2 into the LIVE WAL connection WITHOUT checkpointing!
    let m2 = build_step_meta(1_767_225_610, 1700, 200, 100, 25, 75);
    live_conn
        .execute("INSERT INTO steps VALUES (2, 1, 1, ?1, NULL)", params![m2])
        .unwrap();

    let r2 = collector.sync_all(&mut store).unwrap();
    assert_eq!(r2.conv_dbs_indexed, 1); // WAL change MUST be detected!
    let s2 = store.summary_stats().unwrap();
    assert_eq!(s2.non_checkpoint_turns, 3);
    assert_eq!(s2.totals.new_input_tokens, 350);
    assert_eq!(s2.totals.thinking_tokens, 35);
    assert_eq!(s2.totals.candidate_tokens, 115);

    drop(live_conn);
}

#[test]
fn transcript_cross_pollinates_unknown_enum_across_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let conv_dir = home.join(".gemini/antigravity/conversations");

    // Session 1 has unseen enum 1532 and NO gen_metadata slug,
    // but sibling transcript.jsonl reports `gemini-4-neon-medium` on step 7.
    let db1 = create_conv_db(&conv_dir.join("cp-1.db"));
    let m1 = build_step_meta(1_767_225_600, 1532, 500, 1000, 100, 200);
    db1.execute("INSERT INTO steps VALUES (7, 1, 1, ?1, NULL)", params![m1])
        .unwrap();
    drop(db1);

    let tp1 = home.join(".gemini/antigravity/brain/cp-1/.system_generated/logs/transcript.jsonl");
    fs::create_dir_all(tp1.parent().unwrap()).unwrap();
    fs::write(
        &tp1,
        "{\"step_index\":7,\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-4-neon-medium\",\"input_tokens\":500,\"cache_read_tokens\":1000,\"output_tokens\":300}\n",
    )
    .unwrap();

    // Session 2 has enum 1532 and NO transcript -> must inherit via global backfill!
    let db2 = create_conv_db(&conv_dir.join("cp-2.db"));
    let m2 = build_step_meta(1_767_225_700, 1532, 100, 0, 10, 40);
    db2.execute("INSERT INTO steps VALUES (3, 1, 1, ?1, NULL)", params![m2])
        .unwrap();
    drop(db2);

    let collector = Collector::from_home(home, false);
    let mut store = ObserverStore::open_in_memory().unwrap();
    let report = collector.sync_all(&mut store).unwrap();
    assert!(report.enums_learned >= 1);

    let m_cp1: String = store
        .connection()
        .query_row(
            "SELECT model_canonical FROM turns WHERE conversation_id = 'cp-1' AND step_index = 7",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let m_cp2: String = store
        .connection()
        .query_row(
            "SELECT model_canonical FROM turns WHERE conversation_id = 'cp-2' AND step_index = 3",
            [],
            |r| r.get(0),
        )
        .unwrap();

    assert_eq!(m_cp1, "gemini-4-neon");
    assert_eq!(m_cp2, "gemini-4-neon");
}
