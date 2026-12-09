//! Hồi quy NHAT-KY 136 (F): model lặp **cùng một** lỗi JSON thì lượt phải dừng sớm.
//!
//! Dữ liệu thật (save `2b953846-…`, lượt 5): mọi vòng đều trả `final_result` có khoá
//! `type` xuất hiện hai lần — một ở đầu object, một ở cuối sau `suggested_actions`.
//! Engine gửi lại phản hồi cũ + nguyên mẫu 12 block mỗi vòng, nên request phình
//! 26 149 → 77 285 ký tự và lượt đốt **103 397 token** mà không ra một dòng truyện nào.
//!
//! Kỳ vọng mới: vân tay lỗi được đếm; sau `MAX_SAME_DEFECT_RETRIES` lần gửi lại, lượt
//! dừng với thông điệp nêu rõ "lặp lại cùng một lỗi JSON", **không** phải
//! `TOKEN_BUDGET_EXCEEDED`. Parser vẫn từ chối khoá lặp (bất biến 5) — test này chỉ
//! chứng minh engine thôi đốt ngân sách vào một lỗi bất trị.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use your_truyen::domain::ids::{RequestId, SaveId};
use your_truyen::engine::coordinator::{
    CoordinatorBackend, ProgressEmitter, TurnBackendOutcome, TurnExecutionContext,
};
use your_truyen::engine::database_backend::DatabaseCoordinatorBackend;
use your_truyen::platform::paths::AppPaths;
use your_truyen::storage::connection::open_save_connection;

mod support;

use support::TestUiWaker;
use support::mock_provider::MockAiProvider;
use support::world_seed::seed_minimal_world;

const REQ_ID: &str = "turn_dupkey_001";

/// Đúng hình dạng model thật gửi: khoá `type` viết lại ở **cuối** object, sau
/// `suggested_actions`. `loop_flag` cũng lặp (model thật lặp cả hai).
fn duplicate_key_final_result() -> String {
    format!(
        r#"{{
  "protocol_version": 2,
  "type": "final_result",
  "request_id": "{REQ_ID}",
  "loop_flag": "loop_1",
  "base_revision": 1,
  "blocks": [{{"id":"b1","kind":"scene","text":"Trời chiều buông xuống sơn môn.",
    "reader_visibility":"player_scene","known_by_entity_ids":["player_1"]}}],
  "action_result": {{"status":"success","summary":"Nhân vật tĩnh tâm."}},
  "plan": {{"goal":"Tĩnh tâm","nodes":[]}},
  "proposed_outcomes": {{"elapsed_game_ms":60000,"nodes":[]}},
  "state_updates": [],
  "entities": [],
  "scene_updates": {{}},
  "memory_updates": {{"facts":[],"claims":[],"beliefs":[]}},
  "cited_files": [],
  "simulation_receipt_id": null,
  "suggested_actions": [],
  "loop_flag": "loop_1",
  "type": "final_result"
}}"#
    )
}

/// Cùng nội dung nhưng **hợp lệ** về khoá, chỉ thừa dữ liệu sau object — vân tay khác
/// hẳn lỗi khoá lặp.
fn trailing_data_final_result() -> String {
    format!(
        r#"{{
  "protocol_version": 2,
  "type": "final_result",
  "request_id": "{REQ_ID}",
  "loop_flag": "loop_1",
  "base_revision": 1,
  "blocks": [{{"id":"b1","kind":"scene","text":"Trời chiều buông xuống sơn môn.",
    "reader_visibility":"player_scene","known_by_entity_ids":["player_1"]}}],
  "action_result": {{"status":"success","summary":"Nhân vật tĩnh tâm."}},
  "plan": {{"goal":"Tĩnh tâm","nodes":[]}},
  "proposed_outcomes": {{"elapsed_game_ms":60000,"nodes":[]}},
  "state_updates": [],
  "entities": [],
  "scene_updates": {{}},
  "memory_updates": {{"facts":[],"claims":[],"beliefs":[]}},
  "cited_files": [],
  "simulation_receipt_id": null,
  "suggested_actions": []
}}
Hy vọng bạn thích!"#
    )
}

struct Harness {
    _temp: tempfile::TempDir,
    backend: Arc<DatabaseCoordinatorBackend>,
    provider: Arc<MockAiProvider>,
    save_id: SaveId,
    db_path: std::path::PathBuf,
}

fn setup() -> Harness {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();
    drop(conn);

    let provider = Arc::new(MockAiProvider::new());
    let backend = Arc::new(DatabaseCoordinatorBackend::new(
        paths.clone(),
        provider.clone(),
    ));
    Harness {
        _temp: temp_dir,
        backend,
        provider,
        save_id,
        db_path,
    }
}

async fn run_turn(h: &Harness) -> TurnBackendOutcome {
    let base = h.backend.load_save(h.save_id.clone()).await.unwrap();
    let req_id = RequestId::new(REQ_ID).unwrap();
    let (evt_tx, _evt_rx) = std::sync::mpsc::channel();
    let progress = ProgressEmitter::new(
        evt_tx,
        Arc::new(TestUiWaker::default()),
        Arc::new(AtomicU64::new(0)),
        h.save_id.clone(),
        req_id.clone(),
        1,
    );
    let ctx = TurnExecutionContext {
        save_id: h.save_id.clone(),
        request_id: req_id,
        expected_base_revision: base.revision,
        // Không khớp địa điểm/NPC/động từ tu luyện nào ⇒ router trả `NeedsSimulation`
        // (câu cũ "Ta ngồi thiền tĩnh tâm" nay khớp `thiền` — F26).
        text_original: "Bậc đá ngàn cấp phủ rêu phong".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };
    let outcome = h
        .backend
        .execute_turn(ctx, progress, CancellationToken::new())
        .await;
    // Revision không đổi: lượt hỏng không được commit gì.
    let conn = open_save_connection(&h.db_path).unwrap();
    let rev: i64 = conn
        .query_row("SELECT revision FROM save_meta", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rev, 1, "lượt thất bại không được tăng revision");
    outcome
}

/// Cùng một lỗi `duplicate_key:type` lặp lại ⇒ dừng sau tối đa 3 lần gọi, không đốt
/// tới ngưỡng ngân sách token.
#[tokio::test]
async fn repeated_duplicate_key_stops_early_without_burning_budget() {
    let h = setup();
    // Nhiều hơn số lần được phép: nếu engine không dừng, nó sẽ tiêu hết 6 vòng.
    for _ in 0..6 {
        h.provider.push_ok_content(duplicate_key_final_result());
    }

    let outcome = run_turn(&h).await;
    let calls = h.provider.recorded_requests().len();
    // 3 lần gặp (1 lần đầu + MAX_SAME_DEFECT_RETRIES lần gửi lại) rồi dừng.
    assert_eq!(
        calls, 3,
        "phải dừng sau 3 lần gọi, provider được gọi {calls} lần"
    );

    let TurnBackendOutcome::Failed { error, .. } = outcome else {
        panic!("kỳ vọng Failed, nhận {outcome:?}");
    };
    let text = format!("{error:?}");
    assert!(
        text.contains("lặp lại cùng một lỗi JSON"),
        "thông điệp phải nêu lỗi lặp: {text}"
    );
    // Khoá nào bị lặp trước là do thứ tự trong phản hồi (ở đây `loop_flag` đứng trước
    // `type` lặp ở cuối), nên khẳng định theo **loại** lỗi chứ không theo tên khoá.
    assert!(
        text.contains("duplicate_key:"),
        "thông điệp phải nêu đúng vân tay lỗi: {text}"
    );
    assert!(
        !text.contains("TOKEN_BUDGET_EXCEEDED"),
        "không được chết vì hết ngân sách token: {text}"
    );
    // Lượt còn dư ngân sách đáng kể: 3 lần gọi thay vì 6.
    assert!(calls < 6, "không được dùng hết MAX_ROUNDS");
}

/// Hai lỗi **khác** vân tay không bị tính chung: vấp lỗi thứ nhất không tiêu mất
/// ngân sách sửa của lỗi thứ hai.
#[tokio::test]
async fn different_defects_get_separate_budgets() {
    let h = setup();
    // Lỗi 1 (`duplicate_key:type`) rồi lỗi 2 (`trailing_data`) thay phiên. Nếu hai lỗi
    // dùng chung một bộ đếm, lượt dừng ở lần gặp thứ 3; nếu đếm riêng thì mỗi vân tay
    // còn ngân sách nên lượt đi được xa hơn hẳn.
    for _ in 0..3 {
        h.provider.push_ok_content(duplicate_key_final_result());
        h.provider.push_ok_content(trailing_data_final_result());
    }

    let outcome = run_turn(&h).await;
    let calls = h.provider.recorded_requests().len();
    assert!(
        calls > 3,
        "hai vân tay khác nhau phải có ngân sách riêng, chỉ được gọi {calls} lần"
    );
    assert!(
        matches!(outcome, TurnBackendOutcome::Failed { .. }),
        "kỳ vọng Failed, nhận {outcome:?}"
    );
}
