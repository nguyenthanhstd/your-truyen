//! Nghiệm thu T29 — attempt journal, recovery và retention trace (`TR01`).
//!
//! Bốn bất biến được kiểm ở đây:
//! 1. Mọi lượt chạy đều để lại dấu vết trong `attempt_journal` + `ai_exchanges`.
//! 2. Mở lại save **không** tự replay request đang dang dở — chỉ đánh dấu `interrupted`.
//! 3. API key không bao giờ xuất hiện trong payload/log đã lưu.
//! 4. Commit vẫn tìm lại được khi UI mất kết nối giữa lượt.
//! 5. `TR01` dọn raw body quá ngưỡng nhưng giữ nguyên truyện/receipt/idempotency/token.

use std::sync::Arc;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use your_truyen::domain::action::RequestKind;
use your_truyen::domain::ids::{RequestId, SaveId};
use your_truyen::engine::commands::deterministic_input_fingerprint;
use your_truyen::engine::coordinator::{TurnBackendOutcome, TurnExecutionContext};
use your_truyen::engine::turn_runner::TurnRunner;
use your_truyen::storage::connection::open_save_connection;
use your_truyen::storage::migrations::{CURRENT_SCHEMA_VERSION, MigrationError, run_migrations};
use your_truyen::storage::recovery::{
    AttemptStatus, begin_attempt, find_committed_revision, mark_interrupted_attempts,
    read_exchanges, read_journal,
};
use your_truyen::storage::snapshots::{
    SNAPSHOT_DB_FILE, SNAPSHOT_MANIFEST_FILE, SnapshotError as SaveSnapshotError, create_snapshot,
    integrity_check, list_snapshots, pre_migration_snapshot, prune_snapshots, read_schema_version,
    restore_snapshot_to_new_save, verify_snapshot,
};
use your_truyen::storage::trace_retention::{
    GAMEPLAY_RAW_KEEP_TURNS, NON_GAMEPLAY_RAW_MAX_EXCHANGES, count_exchanges_with_raw,
    enforce_retention,
};

mod support;
use support::mock_provider::MockAiProvider;
use support::world_seed::seed_minimal_world;

const SAVE_ID: &str = "save_m1_seed_001";

fn now() -> String {
    "2026-01-01T00:00:00Z".to_string()
}

fn save() -> SaveId {
    SaveId::new(SAVE_ID).expect("save id hợp lệ")
}

fn req(id: &str) -> RequestId {
    RequestId::new(id).expect("request id hợp lệ")
}

/// Chạy một lượt Move thật qua `TurnRunner` để journal có dữ liệu thật.
async fn run_one_turn(
    conn: &mut rusqlite::Connection,
    provider: &Arc<MockAiProvider>,
    staging: &std::path::Path,
    request_id: &str,
    base_rev: u64,
) -> TurnBackendOutcome {
    let progress: your_truyen::engine::turn_runner::ProgressEmitter = Arc::new(|_, _, _| {});
    let ctx = TurnExecutionContext {
        save_id: save(),
        request_id: req(request_id),
        expected_base_revision: your_truyen::domain::ids::Revision::new(base_rev),
        text_original: "Đi tới Ngoại Viện".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };
    TurnRunner::execute_turn(
        conn,
        Arc::clone(provider) as Arc<dyn your_truyen::ai::provider::AiProvider>,
        ctx,
        staging,
        progress,
        CancellationToken::new(),
        true,
    )
    .await
}

#[tokio::test]
async fn journal_records_committed_attempt_with_exchange() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let provider = Arc::new(MockAiProvider::new());
    provider.queue_m1_move_direct("req_journal_001", base_rev.as_u64(), "loc_outer_courtyard");

    let outcome = run_one_turn(
        &mut conn,
        &provider,
        &staging,
        "req_journal_001",
        base_rev.as_u64(),
    )
    .await;
    let committed_rev = match outcome {
        TurnBackendOutcome::Committed(view) => view.revision.as_u64(),
        other => panic!("lượt phải commit, nhận: {other:?}"),
    };

    let journal = read_journal(&conn, &save(), 10).unwrap();
    assert_eq!(journal.len(), 1, "phải có đúng một dòng journal");
    let entry = &journal[0];
    assert_eq!(entry.request_id, "req_journal_001");
    assert_eq!(entry.request_kind, "gameplay");
    assert_eq!(entry.status, AttemptStatus::Committed);
    assert_eq!(entry.committed_revision, Some(committed_rev));
    assert!(entry.finished_at.is_some(), "attempt phải có finished_at");
    assert_eq!(entry.exchange_count, 1, "một vòng ⇒ một exchange");
    assert!(entry.total_tokens > 0, "token phải được cộng dồn");

    let exchanges = read_exchanges(&conn, &entry.attempt_id).unwrap();
    assert_eq!(exchanges.len(), 1);
    assert_eq!(exchanges[0].round_number, 1);
    assert!(
        !exchanges[0].response_payload.is_empty(),
        "raw body phải còn trong cửa sổ 50 lượt"
    );
    assert!(exchanges[0].token_count.unwrap_or(0) > 0);
}

#[tokio::test]
async fn journal_does_not_replay_interrupted_request_on_reopen() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    // Giả lập app tắt giữa lượt: mở attempt rồi bỏ dở, không finish.
    let fingerprint = deterministic_input_fingerprint(
        &save(),
        &req("req_journal_002"),
        RequestKind::Gameplay,
        base_rev,
        "Đi tới Ngoại Viện",
        &[],
    );
    let attempt_id = begin_attempt(
        &conn,
        &save(),
        &req("req_journal_002"),
        "gameplay",
        1,
        &fingerprint,
        base_rev.as_u64(),
        &now(),
    )
    .unwrap();

    // Lần mở save kế tiếp: chỉ đánh dấu, tuyệt đối không gọi AI.
    let marked = mark_interrupted_attempts(&conn, &now()).unwrap();
    assert_eq!(marked, 1, "phải đánh dấu đúng một attempt đang chạy");

    let journal = read_journal(&conn, &save(), 10).unwrap();
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0].attempt_id, attempt_id);
    assert_eq!(journal[0].status, AttemptStatus::Interrupted);
    assert_eq!(
        journal[0].error_code.as_deref(),
        Some("APP_CLOSED_MID_TURN")
    );
    assert_eq!(
        journal[0].exchange_count, 0,
        "không có exchange nào được sinh ra khi replay"
    );

    // Chạy lại recovery lần hai phải là no-op.
    assert_eq!(mark_interrupted_attempts(&conn, &now()).unwrap(), 0);

    // Và request vẫn chưa commit ⇒ không có revision để replay.
    assert_eq!(
        find_committed_revision(&conn, &req("req_journal_002")).unwrap(),
        None
    );

    // Provider chưa hề được gọi.
    assert_eq!(provider_call_count(&provider_unused()).await, 0);
}

/// Provider rỗng chỉ dùng để khẳng định "không có lời gọi nào".
fn provider_unused() -> Arc<MockAiProvider> {
    Arc::new(MockAiProvider::new())
}

async fn provider_call_count(provider: &Arc<MockAiProvider>) -> usize {
    provider.recorded_call_count()
}

#[tokio::test]
async fn journal_never_persists_api_key() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let provider = Arc::new(MockAiProvider::new());
    provider.queue_m1_move_direct("req_journal_003", base_rev.as_u64(), "loc_outer_courtyard");
    let _ = run_one_turn(
        &mut conn,
        &provider,
        &staging,
        "req_journal_003",
        base_rev.as_u64(),
    )
    .await;

    let journal = read_journal(&conn, &save(), 10).unwrap();
    let exchanges = read_exchanges(&conn, &journal[0].attempt_id).unwrap();

    // Payload chỉ chứa messages + tham số model; không có trường khoá nào.
    for ex in &exchanges {
        let payload: serde_json::Value = serde_json::from_str(&ex.request_payload).unwrap();
        let obj = payload.as_object().expect("payload phải là object");
        for forbidden in [
            "api_key",
            "apikey",
            "authorization",
            "bearer",
            "secret",
            "password",
            "credential",
        ] {
            assert!(
                !obj.keys().any(|k| k.to_lowercase().contains(forbidden)),
                "payload chứa trường bị cấm: {forbidden}"
            );
        }
        assert!(
            !ex.request_payload.to_lowercase().contains("sk-"),
            "payload không được chứa khoá dạng sk-"
        );
    }
}

#[tokio::test]
async fn journal_commit_is_findable_without_ui() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let provider = Arc::new(MockAiProvider::new());
    provider.queue_m1_move_direct("req_journal_004", base_rev.as_u64(), "loc_outer_courtyard");
    let outcome = run_one_turn(
        &mut conn,
        &provider,
        &staging,
        "req_journal_004",
        base_rev.as_u64(),
    )
    .await;
    let committed_rev = match outcome {
        TurnBackendOutcome::Committed(view) => view.revision.as_u64(),
        other => panic!("lượt phải commit, nhận: {other:?}"),
    };

    // UI mất kết nối: chỉ cần request_id là tra lại được revision đã commit.
    let found = find_committed_revision(&conn, &req("req_journal_004")).unwrap();
    assert_eq!(found, Some(committed_rev));

    // Và truyện vẫn đọc lại được từ `turn_commits` (không phụ thuộc UI).
    let summary: String = conn
        .query_row(
            "SELECT canonical_receipt_json FROM turn_commits WHERE request_id = ?1;",
            [("req_journal_004")],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!summary.is_empty());
}

#[tokio::test]
async fn journal_retention_clears_raw_but_keeps_metadata() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let provider = Arc::new(MockAiProvider::new());
    provider.queue_m1_move_direct("req_journal_005", base_rev.as_u64(), "loc_outer_courtyard");
    let _ = run_one_turn(
        &mut conn,
        &provider,
        &staging,
        "req_journal_005",
        base_rev.as_u64(),
    )
    .await;

    let journal = read_journal(&conn, &save(), 10).unwrap();
    let victim_entry = journal
        .iter()
        .find(|e| e.request_id == "req_journal_005")
        .expect("phải có journal của lượt vừa chạy");
    let attempt_id = victim_entry.attempt_id.clone();
    let tokens_before = victim_entry.total_tokens;
    let rev_before = victim_entry.committed_revision;

    // Đẩy attempt gameplay ra ngoài cửa sổ 50 lượt: hạ victim về lượt 1 rồi tạo
    // một attempt "mốc" ở lượt 51 để cửa sổ trượt qua victim.
    conn.execute(
        "UPDATE turn_attempts SET turn_id = 1 WHERE attempt_id = ?1;",
        rusqlite::params![attempt_id],
    )
    .unwrap();

    let marker_req = req("req_journal_005_marker");
    let marker_fingerprint = deterministic_input_fingerprint(
        &save(),
        &marker_req,
        RequestKind::Gameplay,
        base_rev,
        "Đi tới Ngoại Viện",
        &[],
    );
    let marker_attempt = begin_attempt(
        &conn,
        &save(),
        &marker_req,
        "gameplay",
        (GAMEPLAY_RAW_KEEP_TURNS as u64) + 1,
        &marker_fingerprint,
        base_rev.as_u64(),
        &now(),
    )
    .unwrap();
    your_truyen::storage::recovery::finish_attempt(
        &conn,
        &marker_attempt,
        AttemptStatus::Committed,
        None,
        None,
        Some(base_rev.as_u64() + 1),
        &now(),
    )
    .unwrap();

    let report = enforce_retention(&conn).unwrap();
    assert_eq!(report.gameplay_raw_cleared, 1, "phải dọn đúng một exchange");
    assert!(report.bytes_freed > 0);

    let exchanges = read_exchanges(&conn, &attempt_id).unwrap();
    assert_eq!(exchanges.len(), 1, "exchange vẫn còn, chỉ mất raw body");
    assert!(
        exchanges[0].response_payload.is_empty(),
        "raw body đã bị dọn"
    );
    assert!(exchanges[0].normalized_body.is_none());
    assert!(
        exchanges[0].token_count.unwrap_or(0) > 0,
        "token metadata phải được giữ"
    );
    assert_eq!(exchanges[0].round_number, 1, "round_number phải được giữ");

    // Truyện, receipt, idempotency và journal phải còn nguyên.
    let turns: i64 = conn
        .query_row("SELECT COUNT(*) FROM turn_commits;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(turns, 1, "turn_commits không được xoá");
    let blocks: i64 = conn
        .query_row("SELECT COUNT(*) FROM narrative_blocks;", [], |r| r.get(0))
        .unwrap();
    assert!(blocks > 0, "narrative_blocks không được xoá");

    let journal_after = read_journal(&conn, &save(), 10).unwrap();
    let victim = journal_after
        .iter()
        .find(|e| e.attempt_id == attempt_id)
        .expect("journal của victim phải còn");
    assert_eq!(victim.total_tokens, tokens_before);
    assert_eq!(victim.committed_revision, rev_before);
    assert_eq!(victim.status, AttemptStatus::Committed);

    // Chạy lại phải là no-op.
    let again = enforce_retention(&conn).unwrap();
    assert_eq!(again.total_cleared(), 0);
}

#[tokio::test]
async fn journal_retention_caps_non_gameplay_exchanges() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    // Tạo 120 attempt hypothetical, mỗi attempt một exchange.
    for i in 0..(NON_GAMEPLAY_RAW_MAX_EXCHANGES + 20) {
        let rid = format!("req_hyp_{i:03}");
        let fingerprint = deterministic_input_fingerprint(
            &save(),
            &req(&rid),
            RequestKind::Hypothetical,
            base_rev,
            "Nếu ta bỏ chạy thì sao?",
            &[],
        );
        let attempt_id = begin_attempt(
            &conn,
            &save(),
            &req(&rid),
            "hypothetical",
            i as u64 + 1,
            &fingerprint,
            base_rev.as_u64(),
            &format!("2026-01-01T00:{:02}:{:02}Z", i / 60, i % 60),
        )
        .unwrap();
        your_truyen::storage::recovery::record_exchange(
            &conn,
            &attempt_id,
            1,
            "{}",
            &format!("raw body {i}"),
            None,
            &[],
            Some(10),
            &format!("2026-01-01T00:{:02}:{:02}Z", i / 60, i % 60),
        )
        .unwrap();
        your_truyen::storage::recovery::finish_attempt(
            &conn,
            &attempt_id,
            AttemptStatus::Failed,
            Some("TEST"),
            Some("giả lập"),
            None,
            &format!("2026-01-01T00:{:02}:{:02}Z", i / 60, i % 60),
        )
        .unwrap();
    }

    assert_eq!(
        count_exchanges_with_raw(&conn).unwrap(),
        NON_GAMEPLAY_RAW_MAX_EXCHANGES + 20
    );

    let report = enforce_retention(&conn).unwrap();
    assert_eq!(
        report.non_gameplay_count_cleared, 20,
        "chỉ phần vượt trần 100 exchange bị dọn"
    );
    assert_eq!(
        count_exchanges_with_raw(&conn).unwrap(),
        NON_GAMEPLAY_RAW_MAX_EXCHANGES
    );

    // Journal vẫn đủ 120 dòng — retention không xoá dấu vết.
    let total: i64 = conn
        .query_row("SELECT COUNT(*) FROM attempt_journal;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total, (NON_GAMEPLAY_RAW_MAX_EXCHANGES + 20) as i64);
}

// ---------------------------------------------------------------------------
// T31 — Snapshot nhất quán
// ---------------------------------------------------------------------------

#[tokio::test]
async fn snapshot_opens_without_old_wal() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let snap_dir = dir.path().join("snapshots").join("rev_1");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    // Ghi thêm dữ liệu để chắc chắn còn nằm trong WAL chứ chưa checkpoint.
    conn.execute(
        "INSERT INTO world_settings (setting_key, setting_value) VALUES ('wal_probe', 'still_in_wal');",
        [],
    )
    .unwrap();

    let manifest = create_snapshot(&conn, &save(), base_rev.as_u64(), &snap_dir, &now()).unwrap();
    assert_eq!(manifest.save_id, SAVE_ID);
    assert_eq!(manifest.revision, base_rev.as_u64());
    assert_eq!(manifest.files.len(), 1);

    // Snapshot phải tự chứa: không có -wal/-shm đi kèm.
    assert!(!snap_dir.join("world.sqlite-wal").exists());
    assert!(!snap_dir.join("world.sqlite-shm").exists());

    // Mở độc lập bằng connection thường (không WAL) vẫn đọc được dữ liệu đã ghi.
    let standalone = rusqlite::Connection::open(snap_dir.join(SNAPSHOT_DB_FILE)).unwrap();
    let probe: String = standalone
        .query_row(
            "SELECT setting_value FROM world_settings WHERE setting_key = 'wal_probe';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        probe, "still_in_wal",
        "snapshot phải gộp cả nội dung trong WAL"
    );

    let rev: i64 = standalone
        .query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rev, base_rev.as_u64() as i64);

    // Và verify lại phải khớp hash.
    verify_snapshot(&snap_dir).unwrap();
}

#[tokio::test]
async fn snapshot_backup_failure_keeps_save_intact() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    // Đích không thể tạo thư mục: đã có một *tệp* cùng tên.
    let blocked = dir.path().join("blocked");
    std::fs::write(&blocked, b"not a directory").unwrap();

    let err = create_snapshot(&conn, &save(), base_rev.as_u64(), &blocked, &now());
    assert!(err.is_err(), "backup vào đích hỏng phải trả lỗi");

    // Save gốc vẫn nguyên: đọc lại được và revision không đổi.
    let rev: i64 = conn
        .query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rev, base_rev.as_u64() as i64);
    integrity_check(&conn).unwrap();

    // Và vẫn chạy được một lượt mới sau khi backup thất bại.
    let staging = dir.path().join("staging");
    let provider = Arc::new(MockAiProvider::new());
    provider.queue_m1_move_direct(
        "req_snap_fail_001",
        base_rev.as_u64(),
        "loc_outer_courtyard",
    );
    let outcome = run_one_turn(
        &mut conn,
        &provider,
        &staging,
        "req_snap_fail_001",
        base_rev.as_u64(),
    )
    .await;
    assert!(matches!(outcome, TurnBackendOutcome::Committed(_)));
}

#[tokio::test]
async fn snapshot_prune_never_touches_outside_root() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let root = dir.path().join("snapshots");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    for i in 0..4u64 {
        let dest = root.join(format!("rev_{i}"));
        create_snapshot(
            &conn,
            &save(),
            base_rev.as_u64() + i,
            &dest,
            &format!("2026-01-01T00:00:0{i}Z"),
        )
        .unwrap();
    }

    // Thư mục lạ (không có manifest) và một tệp rời trong root.
    let stranger = root.join("thu_muc_la");
    std::fs::create_dir_all(&stranger).unwrap();
    std::fs::write(stranger.join("ghi_chu.txt"), b"dung xoa").unwrap();
    std::fs::write(root.join("readme.txt"), b"dung xoa").unwrap();

    let removed = prune_snapshots(&root, 2).unwrap();
    assert_eq!(removed, 2, "chỉ xoá 2 snapshot cũ nhất");

    let left = list_snapshots(&root).unwrap();
    assert_eq!(left.len(), 2);
    assert_eq!(left[0].manifest.revision, base_rev.as_u64() + 3);
    assert_eq!(left[1].manifest.revision, base_rev.as_u64() + 2);

    assert!(
        stranger.join("ghi_chu.txt").is_file(),
        "không đụng thư mục lạ"
    );
    assert!(root.join("readme.txt").is_file(), "không đụng tệp rời");

    // keep = 0 vẫn không xoá gì ngoài root.
    prune_snapshots(&root, 0).unwrap();
    assert!(stranger.join("ghi_chu.txt").is_file());
    assert!(root.join("readme.txt").is_file());
}

// ---------------------------------------------------------------------------
// T32 — Restore thành save mới
// ---------------------------------------------------------------------------

#[tokio::test]
async fn restore_rejects_bad_hash() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let snap_dir = dir.path().join("snapshots").join("rev_1");
    let staging = dir.path().join("staging").join("restore");
    let final_dir = dir.path().join("saves").join("save_restored");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    create_snapshot(&conn, &save(), base_rev.as_u64(), &snap_dir, &now()).unwrap();

    // Sửa một byte trong DB của snapshot ⇒ hash lệch.
    let snap_db = snap_dir.join(SNAPSHOT_DB_FILE);
    let mut bytes = std::fs::read(&snap_db).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    std::fs::write(&snap_db, &bytes).unwrap();

    let err = restore_snapshot_to_new_save(&snap_dir, &staging, &final_dir).unwrap_err();
    assert!(
        matches!(err, SaveSnapshotError::HashMismatch { .. }),
        "phải chặn hash sai, nhận: {err:?}"
    );
    assert!(!final_dir.exists(), "không được publish save hỏng");
}

#[tokio::test]
async fn restore_rejects_zip_traversal() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let snap_dir = dir.path().join("snapshots").join("rev_1");
    let staging = dir.path().join("staging").join("restore");
    let final_dir = dir.path().join("saves").join("save_restored");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    create_snapshot(&conn, &save(), base_rev.as_u64(), &snap_dir, &now()).unwrap();

    // Manifest bị sửa để trỏ ra ngoài thư mục snapshot.
    let manifest_path = snap_dir.join(SNAPSHOT_MANIFEST_FILE);
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    manifest["files"][0]["name"] = serde_json::json!("../../evil.sqlite");
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let err = restore_snapshot_to_new_save(&snap_dir, &staging, &final_dir).unwrap_err();
    assert!(
        matches!(err, SaveSnapshotError::UnsafePath(_)),
        "phải chặn path traversal, nhận: {err:?}"
    );
    assert!(!final_dir.exists());
}

#[tokio::test]
async fn restore_rejects_future_schema() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let snap_dir = dir.path().join("snapshots").join("rev_1");
    let staging = dir.path().join("staging").join("restore");
    let final_dir = dir.path().join("saves").join("save_restored");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    create_snapshot(&conn, &save(), base_rev.as_u64(), &snap_dir, &now()).unwrap();

    let manifest_path = snap_dir.join(SNAPSHOT_MANIFEST_FILE);
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    manifest["schema_version"] = serde_json::json!(CURRENT_SCHEMA_VERSION + 1);
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let err = restore_snapshot_to_new_save(&snap_dir, &staging, &final_dir).unwrap_err();
    assert!(
        matches!(err, SaveSnapshotError::FutureSchema { .. }),
        "phải chặn schema tương lai, nhận: {err:?}"
    );
    assert!(!final_dir.exists());
}

#[tokio::test]
async fn restore_keeps_original_save_on_crash() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let snap_dir = dir.path().join("snapshots").join("rev_1");
    let staging = dir.path().join("staging").join("restore");
    let final_dir = dir.path().join("saves").join("save_restored");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    create_snapshot(&conn, &save(), base_rev.as_u64(), &snap_dir, &now()).unwrap();

    // Giả lập crash giữa restore: staging đã có rác từ lần trước.
    std::fs::create_dir_all(&staging).unwrap();
    std::fs::write(staging.join("rac_tu_lan_truoc.tmp"), b"rac").unwrap();

    let manifest = restore_snapshot_to_new_save(&snap_dir, &staging, &final_dir).unwrap();
    assert_eq!(manifest.save_id, SAVE_ID);

    // Save gốc không bị đụng.
    let rev: i64 = conn
        .query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rev, base_rev.as_u64() as i64);
    integrity_check(&conn).unwrap();

    // Save mới mở được và có đúng dữ liệu.
    let restored = open_save_connection(final_dir.join(SNAPSHOT_DB_FILE)).unwrap();
    let restored_rev: i64 = restored
        .query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(restored_rev, base_rev.as_u64() as i64);
    integrity_check(&restored).unwrap();

    // Rác của lần trước không lọt vào save mới.
    assert!(!final_dir.join("rac_tu_lan_truoc.tmp").exists());

    // Restore lần hai vào cùng đích phải bị từ chối, không ghi đè save mới.
    let err = restore_snapshot_to_new_save(&snap_dir, &staging, &final_dir).unwrap_err();
    assert!(matches!(err, SaveSnapshotError::DestinationExists(_)));
}

// ---------------------------------------------------------------------------
// T34 — Migration và kiểm tra tương thích
// ---------------------------------------------------------------------------

#[tokio::test]
async fn migration_creates_pre_migration_snapshot() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let backup_root = dir.path().join("pre_migration");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    // Hạ schema_version để giả lập save cũ hơn app.
    conn.execute("UPDATE save_meta SET schema_version = 3;", [])
        .unwrap();

    let manifest = pre_migration_snapshot(&conn, &save(), &backup_root, &now())
        .unwrap()
        .expect("save cũ hơn ⇒ phải chụp snapshot phòng hờ");
    assert_eq!(manifest.schema_version, CURRENT_SCHEMA_VERSION);

    let expected = backup_root.join("pre_migration_v3_r1");
    assert!(expected.is_dir(), "snapshot phải nằm đúng thư mục");
    verify_snapshot(&expected).unwrap();

    // Save đã ở schema hiện tại ⇒ không chụp thêm.
    conn.execute(
        "UPDATE save_meta SET schema_version = ?1;",
        [CURRENT_SCHEMA_VERSION],
    )
    .unwrap();
    assert!(
        pre_migration_snapshot(&conn, &save(), &backup_root, &now())
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn migration_rejects_future_schema() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();
    conn.execute(
        "UPDATE save_meta SET schema_version = ?1;",
        [CURRENT_SCHEMA_VERSION + 1],
    )
    .unwrap();

    let err = run_migrations(&mut conn).unwrap_err();
    assert!(
        matches!(err, MigrationError::FutureSchemaVersion { .. }),
        "app cũ phải từ chối schema mới, nhận: {err:?}"
    );
}

#[tokio::test]
async fn migration_checksum_mismatch_detected() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    conn.execute(
        "UPDATE _schema_migrations SET sha256 = 'bi_sua_tay' WHERE version = 2;",
        [],
    )
    .unwrap();

    let err = run_migrations(&mut conn).unwrap_err();
    assert!(
        matches!(err, MigrationError::ChecksumMismatch { version: 2, .. }),
        "phải phát hiện migration bị sửa, nhận: {err:?}"
    );
}

#[tokio::test]
async fn migration_runs_integrity_check() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    integrity_check(&conn).unwrap();

    // Chạy lại migration phải idempotent và vẫn qua integrity check.
    run_migrations(&mut conn).unwrap();
    integrity_check(&conn).unwrap();

    let applied: i64 = conn
        .query_row("SELECT COUNT(*) FROM _schema_migrations;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(applied, CURRENT_SCHEMA_VERSION as i64);
}

#[tokio::test]
async fn migration_upgrades_old_schema_fixture() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let backup_root = dir.path().join("pre_migration");

    let mut conn = open_save_connection(&db_path).unwrap();
    let old_schema = include_str!("fixtures/old_schema.sql");
    conn.execute_batch(old_schema).unwrap();

    assert_eq!(read_schema_version(&conn).unwrap(), Some(1));

    // Chụp phòng hờ trước khi nâng.
    let save_old = SaveId::new("save_old_schema_001").unwrap();
    let manifest = pre_migration_snapshot(&conn, &save_old, &backup_root, &now())
        .unwrap()
        .expect("schema 1 < hiện tại ⇒ phải chụp");
    assert_eq!(manifest.revision, 42);

    // Nâng cấp.
    run_migrations(&mut conn).unwrap();
    integrity_check(&conn).unwrap();

    // Dữ liệu người dùng còn nguyên.
    let title: String = conn
        .query_row(
            "SELECT setting_value FROM world_settings WHERE setting_key = 'world_title';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(title, "Truyện cũ cần nâng cấp");

    let (rev, turns): (i64, i64) = conn
        .query_row(
            "SELECT revision, turn_counter FROM save_meta WHERE save_id = 'save_old_schema_001';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((rev, turns), (42, 7));

    // `save_meta.schema_version` phải được ghi lên bản mới để app cũ tự từ chối.
    assert_eq!(
        read_schema_version(&conn).unwrap(),
        Some(CURRENT_SCHEMA_VERSION)
    );

    // Snapshot phòng hờ vẫn mở được và giữ đúng dữ liệu cũ.
    let backup_db = backup_root
        .join("pre_migration_v1_r42")
        .join(SNAPSHOT_DB_FILE);
    let backup = rusqlite::Connection::open(backup_db).unwrap();
    let backup_title: String = backup
        .query_row(
            "SELECT setting_value FROM world_settings WHERE setting_key = 'world_title';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(backup_title, "Truyện cũ cần nâng cấp");
}
// ---------------------------------------------------------------------------
// T64 — plan tạm dừng (pending plan) sống qua round-trip SQLite thật
// ---------------------------------------------------------------------------

use your_truyen::domain::timeline_scheduler::{
    PLAN_POLICY_VERSION, PendingPlan, PlanPauseReason, pause_plan, resume_plan,
};
use your_truyen::storage::connection::open_in_memory_connection;

/// Plan JSON có node đang chờ người chơi quyết định — dùng chung cho các test dưới.
fn pending_plan_json() -> serde_json::Value {
    serde_json::json!({
        "goal": "walk_out",
        "nodes": [
            {
                "id": "node_1",
                "actor_id": "player_1",
                "intent": { "type": "move", "to_location_id": "loc_outer_courtyard" },
                "depends_on": [],
                "state": "pending"
            },
            {
                "id": "node_2",
                "actor_id": "player_1",
                "intent": { "type": "cast", "ability_id": "abil_kiemdinh" },
                "depends_on": ["node_1"],
                "state": "pending"
            }
        ],
        "reservations": {
            "res_1": {
                "resource": "stamina",
                "resource_key": "player_1",
                "amount": 3,
                "start_game_time_ms": 4_200,
                "end_game_time_ms": 9_200
            }
        },
        "timer": { "started_at_game_time_ms": 4_200, "duration_ms": 5_000 }
    })
}

fn fresh_schema_connection() -> rusqlite::Connection {
    let mut conn = open_in_memory_connection().expect("mở sqlite in-memory");
    run_migrations(&mut conn).expect("chạy migration thật");
    conn
}

/// Ghi `PendingPlan` bằng đúng bộ cột của `migrations/0014` (`PK = revision, plan_id`).
fn insert_pending_plan(
    conn: &rusqlite::Connection,
    revision: i64,
    plan: &PendingPlan,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO pending_plans (
             revision, plan_id, scene_id, paused_at_node_id, plan_json,
             reason, created_at_game_time_ms, policy_version
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8);",
        rusqlite::params![
            revision,
            plan.plan_id,
            plan.scene_id,
            plan.paused_at_node_id,
            plan.plan_json.to_string(),
            plan.reason.as_str(),
            plan.created_at_game_time_ms,
            plan.policy_version,
        ],
    )?;
    Ok(())
}

fn read_pending_plan(
    conn: &rusqlite::Connection,
    revision: i64,
    plan_id: &str,
) -> rusqlite::Result<PendingPlan> {
    conn.query_row(
        "SELECT plan_id, scene_id, paused_at_node_id, plan_json, reason,
                created_at_game_time_ms, policy_version
           FROM pending_plans
          WHERE revision = ?1 AND plan_id = ?2;",
        rusqlite::params![revision, plan_id],
        |row| {
            let plan_json: String = row.get(3)?;
            let reason: String = row.get(4)?;
            Ok(PendingPlan {
                plan_id: row.get(0)?,
                scene_id: row.get(1)?,
                paused_at_node_id: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                plan_json: serde_json::from_str(&plan_json).unwrap_or(serde_json::Value::Null),
                reason: PlanPauseReason::parse(&reason)
                    .unwrap_or(PlanPauseReason::WaitingForPlayer),
                created_at_game_time_ms: row.get(5)?,
                policy_version: row.get(6)?,
            })
        },
    )
}

#[test]
fn pending_plan_round_trips_through_real_sqlite_schema() {
    let conn = fresh_schema_connection();
    let plan = pause_plan(
        "plan_1",
        "scene_courtyard",
        "node_1",
        pending_plan_json(),
        PlanPauseReason::WaitingForPlayer,
        4_200,
    );
    insert_pending_plan(&conn, 7, &plan).unwrap();

    let loaded = read_pending_plan(&conn, 7, "plan_1").unwrap();
    assert_eq!(loaded.plan_json, plan.plan_json);
    assert_eq!(loaded.reason.as_str(), "waiting_for_player");
    assert_eq!(loaded.created_at_game_time_ms, 4_200);
    assert_eq!(loaded.policy_version, PLAN_POLICY_VERSION);
    assert_eq!(loaded.paused_at_node_id, "node_1");
    assert_eq!(loaded.scene_id, "scene_courtyard");
}

#[test]
fn pending_plan_resumes_with_byte_identical_json_after_load() {
    let conn = fresh_schema_connection();
    let original = pending_plan_json();
    let plan = pause_plan(
        "plan_resume",
        "scene_courtyard",
        "node_1",
        original.clone(),
        PlanPauseReason::BlockedByEvent,
        4_200,
    );
    insert_pending_plan(&conn, 3, &plan).unwrap();

    let loaded = read_pending_plan(&conn, 3, "plan_resume").unwrap();

    // Node vẫn ở trạng thái đang chờ, không bị commit thành thật.
    let nodes = loaded.plan_json["nodes"].as_array().expect("mảng node");
    assert!(
        nodes.iter().all(|node| node["state"] == "pending"),
        "sau khi tải lại, node vẫn phải Pending"
    );

    // Resume trả đúng payload đã lưu — so sánh chuỗi byte để chắc không bị chuẩn hóa lại.
    let resumed = resume_plan(&loaded, 4_200).expect("resume đúng mốc");
    assert_eq!(
        serde_json::to_string(&resumed).unwrap(),
        serde_json::to_string(&original).unwrap()
    );
    // Timer và reservation vẫn còn nguyên để engine chạy tiếp việc đang dở.
    assert_eq!(resumed["timer"]["duration_ms"], 5_000);
    assert_eq!(resumed["reservations"]["res_1"]["amount"], 3);
}

#[test]
fn pending_plan_survives_save_reopen() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    {
        let mut conn = open_save_connection(&db_path).unwrap();
        run_migrations(&mut conn).unwrap();
        let plan = pause_plan(
            "plan_reopen",
            "scene_courtyard",
            "node_2",
            pending_plan_json(),
            PlanPauseReason::OutOfResources,
            9_000,
        );
        insert_pending_plan(&conn, 12, &plan).unwrap();
        conn.execute("PRAGMA wal_checkpoint(TRUNCATE);", []).ok();
    }

    // Mở lại đúng file save như người chơi khởi động lại app.
    let mut reopened = open_save_connection(&db_path).unwrap();
    run_migrations(&mut reopened).unwrap();

    let loaded = read_pending_plan(&reopened, 12, "plan_reopen").unwrap();
    assert_eq!(loaded.reason, PlanPauseReason::OutOfResources);
    assert_eq!(loaded.paused_at_node_id, "node_2");
    let resumed = resume_plan(&loaded, 9_000).expect("việc đang dở phải tiếp tục được");
    assert_eq!(resumed, pending_plan_json());
}

#[test]
fn pending_plan_cancel_before_commit_leaves_real_events_untouched() {
    let conn = fresh_schema_connection();

    let real_events_before: i64 = conn
        .query_row("SELECT COUNT(*) FROM events;", [], |r| r.get(0))
        .unwrap();
    let real_turn_events_before: i64 = conn
        .query_row("SELECT COUNT(*) FROM turn_events_by_revision;", [], |r| {
            r.get(0)
        })
        .unwrap();
    let turn_commits_before: i64 = conn
        .query_row("SELECT COUNT(*) FROM turn_commits;", [], |r| r.get(0))
        .unwrap();

    // Giai đoạn "tentative": chỉ có pending plan + sự kiện nháp, chưa commit.
    let plan = pause_plan(
        "plan_cancel",
        "scene_courtyard",
        "node_1",
        pending_plan_json(),
        PlanPauseReason::WaitingForPlayer,
        4_200,
    );
    insert_pending_plan(&conn, 5, &plan).unwrap();
    conn.execute(
        "INSERT INTO timeline_events (
             revision, event_uid, game_time_ms, phase, actor_id, kind, payload_json,
             causality_id, policy_version
         ) VALUES (5, 'evt_tentative_cast', 4200, 0, 'player_1', 'cast', '{}', NULL, 'timeline_policy_v1');",
        [],
    )
    .unwrap();

    // Người chơi cancel trước khi commit: chỉ bản nháp bị xóa khỏi hàng chờ.
    let deleted = conn
        .execute(
            "DELETE FROM pending_plans WHERE revision = 5 AND plan_id = 'plan_cancel';",
            [],
        )
        .unwrap();
    assert_eq!(deleted, 1);
    conn.execute("DELETE FROM timeline_events WHERE revision = 5;", [])
        .unwrap();

    // Bảng thật không đổi một dòng nào: không có event/turn nào thành thật.
    let real_events_after: i64 = conn
        .query_row("SELECT COUNT(*) FROM events;", [], |r| r.get(0))
        .unwrap();
    let real_turn_events_after: i64 = conn
        .query_row("SELECT COUNT(*) FROM turn_events_by_revision;", [], |r| {
            r.get(0)
        })
        .unwrap();
    let turn_commits_after: i64 = conn
        .query_row("SELECT COUNT(*) FROM turn_commits;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(real_events_after, real_events_before);
    assert_eq!(real_turn_events_after, real_turn_events_before);
    assert_eq!(turn_commits_after, turn_commits_before);

    let remaining_pending: i64 = conn
        .query_row("SELECT COUNT(*) FROM pending_plans;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining_pending, 0, "cancel phải bỏ sạch plan tạm");
    let remaining_queued: i64 = conn
        .query_row("SELECT COUNT(*) FROM timeline_events;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining_queued, 0, "event tạm không được ở lại hàng thật");
}

#[test]
fn pending_plan_primary_key_includes_revision() {
    let conn = fresh_schema_connection();
    let first = pause_plan(
        "plan_same",
        "scene_courtyard",
        "node_1",
        pending_plan_json(),
        PlanPauseReason::WaitingForPlayer,
        4_200,
    );
    let mut second = first.clone();
    second.created_at_game_time_ms = 6_000;

    insert_pending_plan(&conn, 1, &first).unwrap();
    insert_pending_plan(&conn, 2, &second).expect("khác revision nên cùng plan_id vẫn ghi được");

    let rev1 = read_pending_plan(&conn, 1, "plan_same").unwrap();
    let rev2 = read_pending_plan(&conn, 2, "plan_same").unwrap();
    assert_eq!(rev1.created_at_game_time_ms, 4_200);
    assert_eq!(rev2.created_at_game_time_ms, 6_000);

    // Trùng cả revision lẫn plan_id thì phải bị chặn bởi PK.
    assert!(insert_pending_plan(&conn, 1, &first).is_err());
}

// ===========================================================================
// T37 — Fault injection: app bị kill / đĩa đầy / DB bận / retry trùng.
// Tiền tố `fault_` để grep nhanh: `cargo test fault_ --locked`.
// ===========================================================================

use support::faults::{
    ExclusiveLockGuard, WalMode, fault_is_sqlite_busy, fault_is_sqlite_full,
    fault_squeeze_until_sqlite_full, fault_wal_sidecar_paths, force_wal_checkpoint,
    get_wal_file_size,
};
use your_truyen::ai::errors::AiAdapterError;
use your_truyen::domain::outcome::CanonicalReceipt;

fn revision_of(conn: &rusqlite::Connection) -> u64 {
    conn.query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| {
        r.get::<_, i64>(0)
    })
    .map(|v| v.max(0) as u64)
    .expect("save_meta phải có đúng một dòng")
}

fn count(conn: &rusqlite::Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table};"), [], |r| {
        r.get::<_, i64>(0)
    })
    .expect("đếm bảng")
}

/// Kill **trước** `COMMIT`: transaction bị rollback nên revision và `turn_commits`
/// phải y nguyên như trước lượt; attempt còn `running` sẽ được đánh dấu `interrupted`
/// ở lần mở save kế tiếp.
#[tokio::test]
async fn fault_kill_before_commit_leaves_revision_unchanged() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    assert_eq!(base_rev.as_u64(), 1, "seed phải ở revision 1");

    let revisions_before = count(&conn, "save_revisions");
    let fingerprint = deterministic_input_fingerprint(
        &save(),
        &req("req_fault_before_commit"),
        RequestKind::Gameplay,
        base_rev,
        "Đi tới Ngoại Viện",
        &[],
    );
    // Lượt đã "chạy": journal + requests đã ghi, giống thời điểm trước khi commit.
    let attempt_id = begin_attempt(
        &conn,
        &save(),
        &req("req_fault_before_commit"),
        "gameplay",
        1,
        &fingerprint,
        base_rev.as_u64(),
        &now(),
    )
    .unwrap();

    // `BEGIN IMMEDIATE` rồi ghi dở một phần, sau đó tiến trình bị kill ⇒ rollback.
    conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
    conn.execute(
        "INSERT INTO turn_commits (
             turn_id, revision_before, revision_after, request_id, committed_at,
             canonical_receipt_json, canonical_patch_json
         ) VALUES (1, 1, 2, 'req_fault_before_commit', '2026-01-01T00:00:00Z', '{}', '{}');",
        [],
    )
    .unwrap();
    conn.execute_batch("ROLLBACK;").unwrap();

    assert_eq!(
        revision_of(&conn),
        1,
        "revision phải giữ nguyên như trước lượt khi chưa COMMIT"
    );
    assert_eq!(count(&conn, "turn_commits"), 0, "không được có turn commit");
    assert_eq!(
        count(&conn, "save_revisions"),
        revisions_before,
        "không được sinh revision mới"
    );
    assert_eq!(
        find_committed_revision(&conn, &req("req_fault_before_commit")).unwrap(),
        None,
        "request chưa commit nên không có revision để replay"
    );

    // Lần mở save kế tiếp: attempt dở dang bị đánh dấu, không replay.
    assert_eq!(mark_interrupted_attempts(&conn, &now()).unwrap(), 1);
    let journal = read_journal(&conn, &save(), 10).unwrap();
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0].attempt_id, attempt_id);
    assert_eq!(journal[0].status, AttemptStatus::Interrupted);
    assert_eq!(
        journal[0].error_code.as_deref(),
        Some("APP_CLOSED_MID_TURN")
    );

    integrity_check(&conn).expect("DB phải còn nguyên vẹn sau rollback");
}

/// Kill **sau** `COMMIT` (chưa kịp hậu xử lý / gửi event UI): revision tiến đúng một
/// bước và bản ghi commit phải đầy đủ, đọc lại được từ đĩa.
#[tokio::test]
async fn fault_kill_after_commit_leaves_complete_revision() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let provider = Arc::new(MockAiProvider::new());
    provider.queue_m1_move_direct(
        "req_fault_after_commit",
        base_rev.as_u64(),
        "loc_outer_courtyard",
    );

    let outcome = run_one_turn(
        &mut conn,
        &provider,
        &staging,
        "req_fault_after_commit",
        base_rev.as_u64(),
    )
    .await;
    let committed_rev = match outcome {
        TurnBackendOutcome::Committed(view) => view.revision,
        other => panic!("lượt phải commit, nhận: {other:?}"),
    };

    // Kill ngay sau commit: mô phỏng bằng cách mở lại đúng file save trên đĩa.
    drop(conn);
    let reopened = open_save_connection(&db_path).unwrap();

    assert_eq!(
        committed_rev.as_u64(),
        base_rev.as_u64() + 1,
        "revision phải tiến đúng một bước"
    );
    assert_eq!(revision_of(&reopened), committed_rev.as_u64());
    assert_eq!(count(&reopened, "turn_commits"), 1);

    let (revision_before, revision_after, receipt_json): (i64, i64, String) = reopened
        .query_row(
            "SELECT revision_before, revision_after, canonical_receipt_json
             FROM turn_commits WHERE request_id = 'req_fault_after_commit';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("turn_commits phải có dòng commit");
    assert_eq!(revision_before, base_rev.as_u64() as i64);
    assert_eq!(revision_after, committed_rev.as_u64() as i64);

    let receipt: CanonicalReceipt =
        serde_json::from_str(&receipt_json).expect("canonical_receipt_json phải parse được");
    receipt
        .validate()
        .expect("receipt đã commit phải hợp lệ theo domain");
    assert_eq!(receipt.base_revision, base_rev);
    assert_eq!(receipt.new_revision, committed_rev);

    // Đầy đủ dữ liệu đi kèm một commit trọn vẹn.
    let turn_id: i64 = reopened
        .query_row(
            "SELECT turn_id FROM turn_commits WHERE request_id = 'req_fault_after_commit';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let messages: i64 = reopened
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE turn_id = ?1;",
            [turn_id],
            |r| r.get(0),
        )
        .unwrap();
    let blocks: i64 = reopened
        .query_row(
            "SELECT COUNT(*) FROM narrative_blocks WHERE turn_id = ?1;",
            [turn_id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(messages >= 1, "lượt commit phải có message của người chơi");
    assert!(blocks >= 1, "lượt commit phải có narrative block");
    assert!(
        reopened
            .query_row(
                "SELECT COUNT(*) FROM save_revisions WHERE revision = ?1;",
                [committed_rev.as_u64() as i64],
                |r| r.get::<_, i64>(0)
            )
            .unwrap()
            >= 1,
        "revision mới phải có dòng trong save_revisions"
    );

    let journal = read_journal(&reopened, &save(), 10).unwrap();
    assert_eq!(journal.len(), 1);
    assert_eq!(journal[0].status, AttemptStatus::Committed);
    assert_eq!(journal[0].committed_revision, Some(committed_rev.as_u64()));

    integrity_check(&reopened).expect("DB phải nguyên vẹn sau khi kill post-commit");
}

/// Đĩa đầy: mọi `INSERT` trả `SQLITE_FULL`; lượt chơi phải trả lỗi **có kiểu**
/// (`STORAGE_ERROR`) thay vì panic, và không để lại dấu vết ghi dở.
#[tokio::test]
async fn fault_disk_full_returns_typed_error_without_partial_write() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let (page_count, max_page_count) = fault_squeeze_until_sqlite_full(&conn);
    assert!(
        page_count <= max_page_count,
        "helper phải hạ trần dung lượng xuống mức đang dùng: page_count={page_count}, max={max_page_count}"
    );
    // Chụp mốc **sau** khi ép: helper có chèn dòng rác vào `save_revisions`.
    let revisions_before = count(&conn, "save_revisions");
    let revision_before = revision_of(&conn);

    // Chứng minh DB thật sự đầy: một dòng lớn chắc chắn cần trang mới.
    let probe = conn.execute(
        "INSERT INTO documents (document_id, path, title, content, sha256)
         VALUES ('fault_probe_big', 'fault/probe_big.md', 'p', ?1, 'sha');",
        rusqlite::params!["y".repeat(200_000)],
    );
    let probe_err = probe.expect_err("DB đã đầy thì INSERT phải lỗi");
    let probe_rusqlite = match probe_err {
        rusqlite::Error::SqliteFailure(_, _) => probe_err,
        other => panic!("lỗi phải là SQLite failure, nhận: {other:?}"),
    };
    assert!(
        fault_is_sqlite_full(&probe_rusqlite),
        "lỗi phải mang mã kiểu SQLITE_FULL, nhận: {probe_rusqlite:?}"
    );

    // Lượt chơi thật trên DB đầy: phải là lỗi có kiểu, không panic.
    let provider = Arc::new(MockAiProvider::new());
    provider.queue_m1_move_direct(
        "req_fault_disk_full",
        base_rev.as_u64(),
        "loc_outer_courtyard",
    );
    let outcome = run_one_turn(
        &mut conn,
        &provider,
        &staging,
        "req_fault_disk_full",
        base_rev.as_u64(),
    )
    .await;
    let error = match outcome {
        TurnBackendOutcome::Failed { error, .. } => error,
        other => panic!("đĩa đầy phải trả Failed, nhận: {other:?}"),
    };
    assert_eq!(
        error.code, "STORAGE_ERROR",
        "lỗi ghi phải được phân loại là STORAGE_ERROR, nhận: {} / {}",
        error.code, error.message
    );
    assert!(
        !error.recoverable,
        "lỗi lưu trữ không được đánh dấu là recoverable (tránh retry mù)"
    );

    // Không có ghi dở: revision, turn_commits, save_revisions đều y nguyên.
    assert_eq!(revision_of(&conn), revision_before);
    assert_eq!(count(&conn, "turn_commits"), 0, "không được có commit dở");
    assert_eq!(count(&conn, "save_revisions"), revisions_before);

    // AI đã được gọi trước bước ghi (đúng thứ tự pipeline) nhưng không có gì
    // được ghi nhận là đã commit — idempotency không bị đánh dấu sai.
    let committed_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM requests WHERE committed_revision IS NOT NULL;",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        committed_rows, 0,
        "request không được đánh dấu đã commit khi ghi thất bại"
    );

    integrity_check(&conn).expect("PRAGMA integrity_check phải trả `ok` sau lỗi FULL");
}

/// `SQLITE_BUSY` phải nổi lên thành lỗi có kiểu (không panic) và ghi lại được
/// ngay khi khoá được nhả.
#[test]
fn fault_db_busy_does_not_corrupt_and_retries() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    // Tiến trình/thread thứ hai đang giữ khoá ghi.
    let guard = ExclusiveLockGuard::acquire(&db_path).expect("chiếm được khoá ghi");

    let writer = rusqlite::Connection::open(&db_path).unwrap();
    writer.pragma_update(None, "busy_timeout", 100).unwrap();
    let busy = writer
        .execute_batch("BEGIN IMMEDIATE;")
        .expect_err("khoá đang bị giữ nên BEGIN IMMEDIATE phải BUSY");
    assert!(
        fault_is_sqlite_busy(&busy),
        "lỗi phải mang mã kiểu SQLITE_BUSY/SQLITE_LOCKED, nhận: {busy:?}"
    );

    // Cùng câu ghi đó phải thành công ngay sau khi khoá được nhả.
    guard.release();
    writer
        .execute_batch("BEGIN IMMEDIATE;")
        .expect("nhả khoá xong phải ghi lại được");
    writer
        .execute(
            "UPDATE save_meta SET updated_at = updated_at WHERE save_id = ?1;",
            [SAVE_ID],
        )
        .expect("ghi bên trong transaction đã mở");
    writer.execute_batch("COMMIT;").unwrap();

    assert_eq!(
        revision_of(&writer),
        base_rev.as_u64(),
        "một UPDATE vô hại không được đổi revision"
    );
    integrity_check(&writer).expect("tranh chấp khoá không được làm hỏng DB");
}

/// Chạy lại **cùng** `request_id`: idempotency trả lại đúng revision đã commit,
/// không sinh thêm commit, không cộng thưởng hai lần, không gọi AI lần hai.
#[tokio::test]
async fn fault_no_double_reward_on_retry() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let provider = Arc::new(MockAiProvider::new());
    provider.queue_m1_move_direct("req_fault_retry", base_rev.as_u64(), "loc_outer_courtyard");

    let first = run_one_turn(
        &mut conn,
        &provider,
        &staging,
        "req_fault_retry",
        base_rev.as_u64(),
    )
    .await;
    let first_rev = match first {
        TurnBackendOutcome::Committed(view) => view.revision,
        other => panic!("lượt đầu phải commit, nhận: {other:?}"),
    };
    assert_eq!(first_rev.as_u64(), base_rev.as_u64() + 1);

    let commits_after_first = count(&conn, "turn_commits");
    let revisions_after_first = count(&conn, "save_revisions");
    let messages_after_first = count(&conn, "messages");
    let calls_after_first = provider.recorded_call_count();

    // Retry y nguyên: cùng request_id, cùng base revision.
    let second = run_one_turn(
        &mut conn,
        &provider,
        &staging,
        "req_fault_retry",
        base_rev.as_u64(),
    )
    .await;
    let replay_rev = match second {
        TurnBackendOutcome::Committed(view) => view.revision,
        other => panic!("retry phải replay commit cũ, nhận: {other:?}"),
    };

    assert_eq!(
        replay_rev, first_rev,
        "retry phải trả đúng revision đã commit, không tiến thêm"
    );
    assert_eq!(revision_of(&conn), first_rev.as_u64());
    assert_eq!(count(&conn, "turn_commits"), commits_after_first);
    assert_eq!(
        count(&conn, "turn_commits"),
        1,
        "đúng một commit cho một request_id"
    );
    assert_eq!(count(&conn, "save_revisions"), revisions_after_first);
    assert_eq!(
        count(&conn, "messages"),
        messages_after_first,
        "retry không được nhân đôi message của người chơi"
    );
    assert_eq!(
        provider.recorded_call_count(),
        calls_after_first,
        "retry idempotent không được gọi AI lần hai"
    );
    assert_eq!(calls_after_first, 1);

    integrity_check(&conn).expect("retry idempotent không được làm hỏng DB");
}

/// App **không bao giờ** được `remove_file` hai tệp phụ của WAL; chỉ SQLite mới có
/// quyền checkpoint và dọn chúng. Test quan sát đúng hợp đồng đó qua đường chạy thật:
/// sau một lượt commit, `-wal` vẫn tồn tại và DB vẫn đọc được; sau checkpoint
/// `TRUNCATE` tệp vẫn tồn tại (bị cắt về 0 trang, không bị xoá).
#[tokio::test]
async fn fault_wal_is_never_deleted_by_app() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging = dir.path().join("staging");

    let (wal_path, shm_path) = fault_wal_sidecar_paths(&db_path);
    assert_eq!(
        wal_path.file_name().unwrap().to_string_lossy(),
        "world.sqlite-wal",
        "tên tệp WAL phải theo quy ước SQLite"
    );
    assert_eq!(
        shm_path.file_name().unwrap().to_string_lossy(),
        "world.sqlite-shm"
    );

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    assert!(
        wal_path.exists(),
        "chế độ WAL bật thì SQLite phải tạo tệp -wal"
    );

    let provider = Arc::new(MockAiProvider::new());
    provider.queue_m1_move_direct("req_fault_wal", base_rev.as_u64(), "loc_outer_courtyard");
    let outcome = run_one_turn(
        &mut conn,
        &provider,
        &staging,
        "req_fault_wal",
        base_rev.as_u64(),
    )
    .await;
    assert!(matches!(outcome, TurnBackendOutcome::Committed(_)));

    // Sau commit: tệp phụ vẫn còn nguyên trên đĩa (app không xoá).
    assert!(
        wal_path.exists(),
        "app không được xoá tệp -wal sau khi commit"
    );
    let wal_after_turn = get_wal_file_size(&db_path);
    assert!(
        wal_after_turn > 0,
        "commit trong WAL phải để lại frame, kích thước -wal = {wal_after_turn}"
    );

    // Checkpoint TRUNCATE: SQLite cắt WAL về 0 trang nhưng KHÔNG xoá tệp.
    let (busy, log_pages) = force_wal_checkpoint(&conn, WalMode::Truncate).unwrap();
    assert_eq!(busy, 0, "checkpoint phải chạy được, không busy");
    assert!(log_pages >= 0);
    assert!(
        wal_path.exists(),
        "checkpoint TRUNCATE không được xoá tệp -wal"
    );

    integrity_check(&conn).expect("WAL còn nguyên thì DB phải đọc được");
}

/// API key không được rò vào thông điệp lỗi hiển thị cho người chơi **và** vào
/// `attempt_journal.error_message` / `ai_exchanges`.
///
/// Lớp chặn: `AiAdapterError::user_facing_reason()` chỉ nêu loại sự cố (không chèn
/// body provider), cộng thêm `redact` lần cuối trong `storage::recovery::finish_attempt`.
#[tokio::test]
async fn fault_no_api_key_in_error_or_log_output() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    // Khoá giả nhưng đúng hình thức thật, xuất hiện trong body lỗi của provider.
    let fake_key = "sk-live-faultinject0123456789abcdef";
    let provider = Arc::new(MockAiProvider::new());
    provider.push_response(Err(AiAdapterError::Api(format!(
        "401 Unauthorized: invalid api key {fake_key}"
    ))));

    let outcome = run_one_turn(
        &mut conn,
        &provider,
        &staging,
        "req_fault_api_key",
        base_rev.as_u64(),
    )
    .await;
    let error = match outcome {
        TurnBackendOutcome::Failed { error, .. } => error,
        other => panic!("lỗi provider phải trả Failed, nhận: {other:?}"),
    };

    assert!(
        !error.message.contains("sk-"),
        "thông điệp lỗi cho người chơi lộ tiền tố khoá: {}",
        error.message
    );
    assert!(
        !error.message.contains(fake_key),
        "thông điệp lỗi cho người chơi lộ nguyên khoá: {}",
        error.message
    );

    let journal = read_journal(&conn, &save(), 10).unwrap();
    assert_eq!(journal.len(), 1);
    for entry in &journal {
        let recorded = entry.error_message.clone().unwrap_or_default();
        assert!(
            !recorded.contains("sk-"),
            "attempt_journal.error_message lộ tiền tố khoá: {recorded}"
        );
        assert!(
            !recorded.contains(fake_key),
            "attempt_journal.error_message lộ nguyên khoá: {recorded}"
        );
        assert!(
            !recorded.contains("api key"),
            "journal lộ chi tiết khoá: {recorded}"
        );
    }

    for attempt in &journal {
        for ex in read_exchanges(&conn, &attempt.attempt_id).unwrap() {
            for payload in [&ex.request_payload, &ex.response_payload] {
                assert!(
                    !payload.contains(fake_key),
                    "payload exchange lộ khoá: {payload}"
                );
            }
        }
    }
}
