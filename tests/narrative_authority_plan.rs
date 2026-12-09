//! Hồi quy NHAT-KY 162: kế hoạch đã duyệt mà **rỗng hiệu lực** không được chặn thẩm
//! quyền tường thuật.
//!
//! Dữ liệu thật (save `f1cb281f-…`, rev 13): người chơi tự đâm dao vào ngực. Vòng 1 model
//! trả `need_simulation` với **một** node `{"type":"wait","duration_ms":0}`; `wait` không có
//! resolver tất định nên `NodeExecution::empty()` trả `elapsed 0`, `effects []`. Người chơi
//! bấm duyệt ⇒ `approved_authority = Some((receipt_rỗng, patch_rỗng))` ⇒ nhánh
//! `NeedsSimulation` **không bao giờ chạy** ⇒ `state_updates` của model bị vứt, đồng hồ
//! đứng yên, `Sinh lực` vẫn 18/37 dù lời kể nói "máu đã ngừng trào".
//!
//! Kỳ vọng nay: kế hoạch không sinh hiệu lực và không trôi thời gian thì **không** chốt
//! receipt rỗng; thẩm quyền chuyển về tường thuật (+15 phút, `stat_delta` bị kẹp biên).

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use your_truyen::domain::ids::{RequestId, Revision, SaveId};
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

const REQ_ID: &str = "turn_narrplan_001";

/// Đúng dữ liệu thật: hai node `wait` (buộc cổng duyệt mở vì kế hoạch nhiều bước), không
/// node nào có resolver tất định ⇒ 0 ms, 0 hiệu lực.
const NEED_SIM_EMPTY_PLAN: &str = r#"{
  "protocol_version": 2,
  "type": "need_simulation",
  "request_id": "turn_narrplan_001",
  "loop_flag": "loop_1",
  "plan": {
    "nodes": [
      {"id": "n1", "actor_id": "player_1",
       "intent": {"type": "wait", "duration_ms": 0},
       "depends_on": []},
      {"id": "n2", "actor_id": "player_1",
       "intent": {"type": "wait", "duration_ms": 0},
       "depends_on": ["n1"]}
    ],
    "goal": "Đứng yên chờ"
  },
  "reason": "Văn bản người chơi không khớp thao tác tất định nào."
}"#;

/// `final_result` kể chuyện bị thương và **có** khai `stat_delta` — đúng thứ model phải
/// làm theo luật 7. `elapsed_game_ms` phải bằng nhịp tường thuật 15 phút.
const FINAL_WITH_HARM: &str = r#"{
  "protocol_version": 2,
  "type": "final_result",
  "request_id": "turn_narrplan_001",
  "loop_flag": "loop_2",
  "base_revision": 1,
  "blocks": [{
    "id": "b1", "kind": "action",
    "text": "Ngươi rút dao găm đâm thẳng vào ngực. Máu trào ra, một vệt mảnh bên cổ áo.",
    "reader_visibility": "player_scene",
    "known_by_entity_ids": ["player_1"]
  }],
  "action_result": {"status": "success", "summary": "Ngươi tự đâm vào ngực, máu trào ra"},
  "plan": {
    "goal": "Đứng yên chờ",
    "nodes": [
      {"id": "n1", "actor_id": "player_1",
       "intent": {"type": "wait", "duration_ms": 0}, "depends_on": []},
      {"id": "n2", "actor_id": "player_1",
       "intent": {"type": "wait", "duration_ms": 0}, "depends_on": ["n1"]}
    ]
  },
  "proposed_outcomes": {"elapsed_game_ms": 900000, "nodes": [
    {"plan_node_id": "n1", "status": "success"},
    {"plan_node_id": "n2", "status": "success"}
  ]},
  "state_updates": [{
    "type": "stat_delta", "source_plan_node_id": "n1",
    "character_id": "player_1", "stat": "hp", "delta": -500
  }],
  "entities": [],
  "scene_updates": {},
  "memory_updates": {"facts": [], "claims": [], "beliefs": []},
  "cited_files": [],
  "simulation_receipt_id": null,
  "suggested_actions": []
}"#;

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
    let (evt_tx, evt_rx) = std::sync::mpsc::channel();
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
        // Không khớp địa điểm/NPC/động từ tu luyện nào ⇒ router trả `NeedsSimulation`.
        // (Câu cũ "Ta ngồi thiền tĩnh tâm" nay khớp `thiền` nên đi đường tất định — F26.)
        text_original: "Bậc đá ngàn cấp phủ rêu phong".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: Some(PlanApprovalReceiver::new(approval_rx, gate_progress)),
    };
    let save_id = h.save_id.clone();
    let approver = tokio::task::spawn_blocking(move || {
        while let Ok(env) = evt_rx.recv() {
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

#[tokio::test]
async fn approved_plan_without_effects_hands_authority_back_to_narration() {
    let h = setup();
    h.provider.push_ok_content(NEED_SIM_EMPTY_PLAN);
    // Model trả `final_result` ngay, cờ vòng 2.
    h.provider.push_ok_content(FINAL_WITH_HARM);

    let outcome = run_turn(&h).await;
    let TurnBackendOutcome::Committed(view) = outcome else {
        let flags = h.provider.recorded_loop_flags();
        let calls = h.provider.recorded_call_count();
        panic!(
            "kỳ vọng lượt commit, nhận {outcome:?}; flags model thấy: {flags:?}; số lượt gọi: {calls}"
        );
    };
    assert_eq!(view.revision.as_u64(), 2, "phải commit đúng 1 revision");

    // 1) Thanh máu phải tụt thật: trần 60% của max 100 = 60, sàn 0 ⇒ 90 - 60 = 30.
    //    Rồi writer cộng phần hồi phục theo đồng hồ của chính lượt đó (NHAT-KY 169):
    //    15 phút trên nền 8 giờ đầy máu ⇒ 100 × 900000 / 28800000 = 3 ⇒ 33.
    let conn = open_save_connection(&h.db_path).unwrap();
    let hp_after: i64 = conn
        .query_row(
            "SELECT hp FROM character_stats WHERE character_id = 'player_1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        hp_after, 33,
        "kế hoạch rỗng không được chặn thẩm quyền tường thuật — máu phải tụt rồi hồi theo giờ"
    );

    // 2) Đồng hồ truyện phải trôi đúng một nhịp tường thuật (15 phút), không phải 0.
    let (elapsed, receipt_json): (i64, String) = conn
        .query_row(
            "SELECT json_extract(canonical_receipt_json, '$.elapsed_game_ms'), \
                    canonical_receipt_json \
             FROM turn_commits WHERE revision_after = 2",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(elapsed, 900_000, "lượt tường thuật phải trôi 15 phút");

    let receipt: serde_json::Value = serde_json::from_str(&receipt_json).unwrap();
    let effects = receipt["effects"].as_array().expect("phải có effects");
    assert_eq!(
        effects.len(),
        2,
        "hai hiệu lực: mất máu của model + phần hồi theo đồng hồ của writer"
    );
    let delta = &effects[0]["atom"];
    assert_eq!(delta["type"], "stat_delta");
    assert_eq!(delta["target"], "player_1");
    assert_eq!(delta["requested_delta"], -500, "phải giữ số model xin");
    assert_eq!(delta["applied_delta"], -60, "phải ghi số Rust thật sự áp");
    let recovery = &effects[1]["atom"];
    assert_eq!(recovery["type"], "vital_recovery");
    assert_eq!(recovery["character"], "player_1");
    assert_eq!(recovery["hp"], 3, "15 phút trên nền 8 giờ, max 100 ⇒ +3");

    // 3) Lời nhắc sau khi duyệt phải nói đúng chế độ **không có thẩm quyền tất định**
    //    (luật 7) và nêu con số 900000, thay vì bắt model chép receipt rỗng 0 ms.
    let requests = h.provider.recorded_requests();
    assert_eq!(
        requests.len(),
        2,
        "không được đốt thêm vòng nào: need_simulation + final_result là đủ"
    );
    let approved_prompt = requests[1]
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        approved_prompt.contains("Kế hoạch không có bước nào để Rust mô phỏng"),
        "phải nói rõ kế hoạch rỗng hiệu lực: {approved_prompt}"
    );
    assert!(
        approved_prompt.contains("900000"),
        "phải nêu mốc thời gian tường thuật 900000: {approved_prompt}"
    );
    assert!(
        !approved_prompt.contains("Rust đã thực thi"),
        "không được giả vờ đã mô phỏng bước nào: {approved_prompt}"
    );
}
