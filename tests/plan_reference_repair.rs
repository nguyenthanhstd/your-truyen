//! Vòng sửa kế hoạch khi model dùng tên hiển thị thay vì ID (NHAT-KY 108).
//!
//! Trước đây `prepare_simulation_gate` từ chối `actor_id: "Lâm Phong"` và **bỏ cả lượt**:
//! người chơi thấy `[ENGINE_ERROR] Kế hoạch AI đề xuất không dựng được thành đồ thị hợp lệ`.
//! Giờ lượt mở một vòng sửa có giới hạn, gửi lại danh sách ID hợp lệ, giống nhánh lỗi JSON.

use std::sync::Arc;
use std::time::Duration;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use your_truyen::domain::ids::{RequestId, SaveId};
use your_truyen::engine::coordinator::{
    CoordinatorBackend, PlanApprovalReceiver, ProgressEmitter, TurnBackendOutcome,
    TurnExecutionContext,
};
use your_truyen::engine::database_backend::DatabaseCoordinatorBackend;
use your_truyen::platform::paths::AppPaths;
use your_truyen::storage::connection::open_save_connection;

mod support;

use support::TestUiWaker;
use support::mock_provider::{MockAiProvider, MockStep};
use support::world_seed::seed_minimal_world;

/// Cùng nội dung với `provider_cases.json::need_simulation_round5` nhưng `actor_id` là
/// **tên hiển thị** — đúng dạng model thật đã trả.
const NEED_SIM_WITH_DISPLAY_NAME: &str = r#"{
  "protocol_version": 2,
  "type": "need_simulation",
  "request_id": "turn_refrepair_001",
  "loop_flag": "loop_1",
  "plan": {
    "nodes": [
      {"id": "n1", "actor_id": "Lâm Phong",
       "intent": {"type": "move", "to_location_id": "loc_outer_courtyard"},
       "depends_on": []}
    ],
    "goal": "Rời sơn môn"
  },
  "reason": "Cần mô phỏng đường đi."
}"#;

/// Lấy đúng object JSON mà prompt sửa trao cho model (mẫu đứng cuối prompt).
fn echo_example_from(requests: &[your_truyen::ai::provider::AgentRequest]) -> String {
    // Chọn đúng vòng mang thông điệp sửa ID (sau đó có thể còn vòng nhắc cờ).
    let repair = requests
        .iter()
        .rfind(|r| {
            r.messages
                .iter()
                .any(|m| m.content.contains("không dựng được"))
        })
        .expect("phải có ít nhất một prompt sửa ID");
    let prompt = &repair
        .messages
        .iter()
        .rev()
        .find(|m| m.content.contains("không dựng được"))
        .expect("prompt sửa ID")
        .content;
    // Mẫu đứng cuối prompt: duyệt mọi `{` từ phải sang trái, object **ngoài cùng**
    // là `{` mà phần đuôi từ đó tới hết prompt cân bằng ngoặc.
    let chars: Vec<char> = prompt.chars().collect();
    let mut depth = 0i32;
    for i in (0..chars.len()).rev() {
        match chars[i] {
            '}' => depth += 1,
            '{' => {
                depth -= 1;
                if depth == 0 {
                    let byte_start: usize = chars[..i].iter().map(|c| c.len_utf8()).sum();
                    let byte_end: usize = chars.iter().map(|c| c.len_utf8()).sum();
                    return prompt[byte_start..byte_end].to_string();
                }
            }
            _ => {}
        }
    }
    panic!("prompt sửa không có object JSON cân bằng ngoặc");
}

#[tokio::test]
async fn display_name_actor_triggers_bounded_repair_round_with_valid_ids() {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();
    drop(conn);

    let provider = Arc::new(MockAiProvider::new());
    provider.queue_step(MockStep::RawString {
        payload: NEED_SIM_WITH_DISPLAY_NAME.to_string(),
        delay: Duration::from_millis(1),
    });
    // Vòng sửa: model trả lại đúng mẫu JSON trong prompt ⇒ kế hoạch phải dựng được
    // và cổng duyệt mở ra (lượt dừng chờ duyệt, chưa commit).
    // Vòng 2 vẫn sai để vòng lặp dừng có giới hạn; bằng chứng "vòng sửa hiệu quả" là
    // mẫu JSON trong prompt sửa tự nó dựng được thành plan (kiểm tra bên dưới).
    provider.queue_step(MockStep::RawString {
        payload: NEED_SIM_WITH_DISPLAY_NAME.to_string(),
        delay: Duration::from_millis(1),
    });

    let backend = Arc::new(DatabaseCoordinatorBackend::new(
        paths.clone(),
        provider.clone(),
    ));
    let base = backend.load_save(save_id.clone()).await.unwrap();

    let req_id = RequestId::new("turn_refrepair_001").unwrap();
    let (evt_tx, _evt_rx) = std::sync::mpsc::channel();
    let waker = Arc::new(TestUiWaker::default());
    let generation = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let progress = ProgressEmitter::new(
        evt_tx,
        waker,
        generation,
        save_id.clone(),
        req_id.clone(),
        1,
    );
    // Epoch dành cho cổng duyệt: mở kênh để `need_simulation` được xử lý như production
    // thay vì bị chặn ở nhánh "không có cổng duyệt".
    let (_approval_tx, approval_rx) = tokio::sync::mpsc::channel(4);
    let gate_progress = progress.clone();
    let ctx = TurnExecutionContext {
        save_id: save_id.clone(),
        request_id: req_id.clone(),
        expected_base_revision: base.revision,
        // Không khớp địa điểm/NPC/động từ tu luyện nào ⇒ router trả `NeedsSimulation`
        // (câu cũ "Ta ngồi thiền tĩnh tâm" nay khớp `thiền` — F26).
        text_original: "Bậc đá ngàn cấp phủ rêu phong".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: Some(PlanApprovalReceiver::new(approval_rx, gate_progress)),
    };

    let outcome = backend
        .execute_turn(ctx, progress, CancellationToken::new())
        .await;

    // Lượt vẫn thất bại (model không sửa) nhưng **sau khi** đã nhận một vòng sửa:
    // provider được gọi ít nhất 2 lần, và lần thứ 2 mang danh sách ID hợp lệ.
    let requests = provider.recorded_requests();
    assert!(
        requests.len() >= 2,
        "phải có vòng sửa thứ 2, provider chỉ được gọi {} lần",
        requests.len()
    );
    let repair_prompt = requests[1]
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        repair_prompt.contains("player_1"),
        "prompt sửa phải liệt kê ACTOR_ID hợp lệ (player_1)"
    );
    assert!(
        repair_prompt.contains("loc_outer_courtyard") || repair_prompt.contains("loc_sect_gate"),
        "prompt sửa phải liệt kê LOCATION_ID hợp lệ"
    );
    assert!(
        repair_prompt.contains("actor_id"),
        "prompt sửa phải nêu đúng trường sai"
    );

    // Mẫu JSON trong prompt sửa phải tự dựng được thành plan với ID thật: model chỉ
    // cần sửa intent là qua gate, không phải tự đoán lại envelope.
    let example = echo_example_from(&requests);
    let parsed: your_truyen::ai::protocol::AgentWireMessage =
        your_truyen::ai::strict_json::parse_strict_json(&example)
            .expect("mẫu trong prompt sửa phải là JSON wire hợp lệ");
    let your_truyen::ai::protocol::AgentWireMessage::NeedSimulation { plan, .. } = parsed else {
        panic!("mẫu phải là need_simulation");
    };
    let nodes = plan
        .nodes
        .iter()
        .map(|n| {
            (
                n.id.clone(),
                n.actor_id.clone(),
                serde_json::to_string(&n.intent).unwrap(),
                n.depends_on.clone(),
            )
        })
        .collect();
    let snap_conn = open_save_connection(&db_path).unwrap();
    let snapshot =
        your_truyen::storage::snapshot_reader::read_world_snapshot(&snap_conn, base.revision)
            .unwrap();
    let known: std::collections::BTreeSet<_> = snapshot.characters.keys().cloned().collect();
    your_truyen::domain::simulation_request::prepare_simulation_gate(
        &plan.goal,
        nodes,
        Some(&known),
    )
    .expect("mẫu trong prompt sửa phải qua cổng mô phỏng");

    // Lượt phải **không** bị bỏ ngay ở lần sai đầu như hành vi cũ: vòng sửa đã chạy.
    // (Model giả lập vẫn trả rác nên lượt vẫn kết thúc ở Failed — nhưng sau vòng sửa.)
    assert!(
        matches!(outcome, TurnBackendOutcome::Failed { .. }),
        "kỳ vọng Failed sau vòng sửa, nhận {outcome:?}"
    );
    // Không có thay đổi nào được commit.
    let rev: i64 = snap_conn
        .query_row("SELECT revision FROM save_meta", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rev, 1, "lượt thất bại không được tăng revision");
}
