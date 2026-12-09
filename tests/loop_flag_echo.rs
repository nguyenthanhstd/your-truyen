//! Hồi quy NHAT-KY 112: echo `loop_flag` không được biến thành "cua vong".
//!
//! Dữ liệu thật (save `59400021-…`): model trả `need_simulation` vòng 1, rồi
//! `final_result` **đúng nội dung** nhưng echo cờ của vòng trước. Mỗi lần sửa cờ lại
//! tăng vòng, nên cờ đích trôi `loop_3 → loop_4 → loop_5` và lượt chết ở vòng 6 với
//! "loop_flag trong phản hồi ('loop_5') không khớp vòng hiện tại 'loop_6'".
//!
//! Kỳ vọng mới: cờ ở vòng trước **của cùng lượt** (request_id đã khớp) được chấp nhận;
//! cờ của lượt khác/tương lai/sai dạng được sửa lại **trong cùng vòng**, có giới hạn.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use your_truyen::domain::ids::{LocationId, RequestId, Revision, SaveId};
use your_truyen::domain::plan_approval_gate::{ApprovalCommand, ApprovalIdentity};
use your_truyen::engine::coordinator::{
    CoordinatorBackend, PlanApprovalReceiver, ProgressEmitter, TurnBackendOutcome,
    TurnExecutionContext,
};
use your_truyen::engine::database_backend::DatabaseCoordinatorBackend;
use your_truyen::engine::events::UiEvent;
use your_truyen::platform::paths::AppPaths;
use your_truyen::storage::connection::open_save_connection;

mod support;

use support::TestUiWaker;
use support::mock_provider::MockAiProvider;
use support::world_seed::seed_minimal_world;

const REQ_ID: &str = "turn_echo_001";

/// `need_simulation` đúng cờ vòng 1, di chuyển Sơn Môn → Ngoại Viện.
const NEED_SIM: &str = r#"{
  "protocol_version": 2,
  "type": "need_simulation",
  "request_id": "turn_echo_001",
  "loop_flag": "loop_1",
  "plan": {
    "nodes": [
      {"id": "n1", "actor_id": "player_1",
       "intent": {"type": "move", "to_location_id": "loc_outer_courtyard"},
       "depends_on": []}
    ],
    "goal": "Rời sơn môn"
  },
  "reason": "Cần mô phỏng đường đi."
}"#;

/// `final_result` đúng nội dung với cờ cho trước (echo cờ cũ như model thật).
fn final_with_flag(flag: &str) -> String {
    format!(
        r#"{{
  "protocol_version": 2,
  "type": "final_result",
  "request_id": "{REQ_ID}",
  "loop_flag": "{flag}",
  "base_revision": 1,
  "blocks": [{{
    "id": "b1", "kind": "action",
    "text": "Lâm Phong men theo bậc đá tiến vào Ngoại Viện.",
    "reader_visibility": "player_scene",
    "known_by_entity_ids": ["player_1"]
  }}],
  "action_result": {{"status": "success", "summary": "Đi tới Ngoại Viện"}},
  "plan": {{
    "goal": "Di chuyển",
    "nodes": [{{
      "id": "n1", "actor_id": "player_1",
      "intent": {{"type": "move", "to_location_id": "loc_outer_courtyard"}},
      "depends_on": []
    }}]
  }},
  "proposed_outcomes": {{
    "elapsed_game_ms": 3000,
    "nodes": [{{"plan_node_id": "n1", "status": "success"}}]
  }},
  "state_updates": [{{
    "type": "move_character", "source_plan_node_id": "n1",
    "character_id": "player_1",
    "from_location_id": "loc_sect_gate",
    "to_location_id": "loc_outer_courtyard"
  }}],
  "entities": [],
  "scene_updates": {{}},
  "memory_updates": {{"facts": [], "claims": [], "beliefs": []}},
  "cited_files": [],
  "simulation_receipt_id": null,
  "suggested_actions": []
}}"#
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
    let (evt_tx, mut _evt_rx) = std::sync::mpsc::channel();
    let progress = ProgressEmitter::new(
        evt_tx,
        Arc::new(TestUiWaker::default()),
        Arc::new(AtomicU64::new(0)),
        h.save_id.clone(),
        req_id.clone(),
        1,
    );
    let (approval_tx, approval_rx) = tokio::sync::mpsc::channel(4);
    let gate_progress = progress.clone();
    let ctx = TurnExecutionContext {
        save_id: h.save_id.clone(),
        request_id: req_id,
        expected_base_revision: base.revision,
        // Không khớp địa điểm/NPC/động từ tu luyện nào ⇒ router trả `NeedsSimulation`
        // (đúng nhánh model thật). Câu cũ "Ta ngồi thiền tĩnh tâm" nay khớp `thiền` (F26).
        text_original: "Bậc đá ngàn cấp phủ rêu phong".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: Some(PlanApprovalReceiver::new(approval_rx, gate_progress)),
    };
    // Đóng vai người chơi: duyệt kế hoạch ngay khi cổng mở, đúng hash cổng trao.
    // Chặn (blocking) trong `spawn_blocking`: `_evt_rx` là kênh `std::mpsc` và
    // `execute_turn` không thể chạy tiếp khi cổng duyệt chưa có quyết định.
    let save_id = h.save_id.clone();
    let approver = tokio::task::spawn_blocking(move || {
        while let Ok(env) = _evt_rx.recv() {
            let UiEvent::PlanApprovalRequested(req) = env.event else {
                continue;
            };
            let command = ApprovalCommand::Approve {
                identity: ApprovalIdentity {
                    save_id: save_id.clone(),
                    request_id: RequestId::new(REQ_ID).unwrap(),
                    expected_base_revision: Revision::new(1),
                    generation: env.generation,
                },
                approved_plan_hash: req.candidate_plan_hash,
            };
            let _ = approval_tx.blocking_send(command);
        }
    });
    let outcome = h
        .backend
        .execute_turn(ctx, progress, CancellationToken::new())
        .await;
    approver.abort();
    outcome
}

fn assert_committed_to_outer_courtyard(h: &Harness, outcome: TurnBackendOutcome) {
    let TurnBackendOutcome::Committed(view) = outcome else {
        let flags = h.provider.recorded_loop_flags();
        panic!("kỳ vọng lượt commit thành công, nhận {outcome:?}; flags model thấy: {flags:?}");
    };
    assert_eq!(view.revision.as_u64(), 2, "phải commit đúng 1 revision");
    let conn = open_save_connection(&h.db_path).unwrap();
    let loc: String = conn
        .query_row(
            "SELECT location_id FROM characters WHERE character_id = 'player_1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        loc,
        LocationId::new("loc_outer_courtyard").unwrap().as_str(),
        "nhân vật phải di chuyển sang Ngoại Viện"
    );
}

#[tokio::test]
async fn older_flag_of_same_turn_is_accepted_and_commits() {
    let h = setup();
    // Đúng chuỗi thật: need_sim loop_1 → final loop_1 (sau lỗi JSON, chưa sửa cờ).
    h.provider.push_ok_content(NEED_SIM);
    h.provider.push_ok_content(final_with_flag("loop_1"));

    let outcome = run_turn(&h).await;
    assert_committed_to_outer_courtyard(&h, outcome);

    // Model chỉ phải gọi 2 lần: không có vòng nào bị đốt chỉ vì cờ.
    assert_eq!(h.provider.recorded_requests().len(), 2);
    // Không có prompt sửa cờ nào được phát.
    let repaired = h.provider.recorded_requests().iter().any(|r| {
        r.messages
            .iter()
            .any(|m| m.content.contains("loop_flag trong phản hồi không hợp lệ"))
    });
    assert!(
        !repaired,
        "cờ cũ của cùng lượt không được kích hoạt vòng sửa"
    );
}

#[tokio::test]
async fn foreign_turn_flag_is_repaired_in_same_round() {
    let h = setup();
    h.provider.push_ok_content(NEED_SIM);
    // Cờ không tồn tại trong lượt này (không phải loop_1..loop_now) ⇒ phải sửa lại,
    // nhưng **không** được tăng vòng: lời nhắc phải vẫn đòi `loop_2`, không phải `loop_3`.
    h.provider.push_ok_content(final_with_flag("loop_99"));
    h.provider.push_ok_content(final_with_flag("loop_2"));

    let outcome = run_turn(&h).await;
    assert_committed_to_outer_courtyard(&h, outcome);

    let requests = h.provider.recorded_requests();
    assert_eq!(
        requests.len(),
        3,
        "need_sim + final cờ rác + one same-round repair"
    );
    // Lời nhắc sửa nói đích là loop_2 (vòng hiện tại), không phải loop_3: vòng không trôi.
    let repair = &requests[2]
        .messages
        .iter()
        .rev()
        .find(|m| m.content.contains("loop_flag trong phản hồi không hợp lệ"))
        .expect("prompt sửa")
        .content;
    assert!(
        repair.contains("loop_2") && repair.contains("BẮT BUỘC giữ nguyên"),
        "prompt sửa phải nói rõ cờ cố định của lượt: {repair}"
    );
}

#[tokio::test]
async fn echo_retries_are_bounded() {
    let h = setup();
    h.provider.push_ok_content(NEED_SIM);
    // Model không chịu sửa: mọi lần đều gửi cờ rác.
    for _ in 0..5 {
        h.provider.push_ok_content(final_with_flag("loop_99"));
    }

    let outcome = run_turn(&h).await;
    let TurnBackendOutcome::Failed { error, .. } = outcome else {
        panic!("kỳ vọng Failed khi model không sửa cờ, nhận {outcome:?}");
    };
    assert!(
        error.message.contains("loop_flag"),
        "lỗi phải nêu cờ sai: {}",
        error.message
    );
    // 1 call need_sim + tối đa 1 call gốc + MAX_ECHO_RETRIES lần sửa.
    assert_eq!(h.provider.recorded_requests().len(), 1 + 1 + 2);
    let conn = open_save_connection(&h.db_path).unwrap();
    let rev: i64 = conn
        .query_row("SELECT revision FROM save_meta", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rev, 1, "lượt thất bại không được tăng revision");
}
