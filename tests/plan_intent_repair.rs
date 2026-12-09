//! Hồi quy NHAT-KY 136 (G): intent không tồn tại (`practice`) phải sửa được một vòng.
//!
//! Dữ liệu thật (lượt 10): model trả `{"type":"practice"}` — biến thể **không có** trong
//! `ActionIntent` — vì hai câu prompt cũ tự viết tay `(move/attack/interact/practice)`.
//! `is_reference_error()` trả `false` cho `InvalidIntent`, nên lượt chết ngay với
//! `Kế hoạch AI đề xuất không dựng được thành đồ thị hợp lệ` mà không có vòng sửa nào
//! (10 394 token, 0 dòng truyện).
//!
//! Kỳ vọng mới: một vòng sửa liệt kê nhãn hợp lệ **sinh từ enum**, mẫu trong prompt sửa
//! tự dựng được thành `PlanGraph`, và prompt không còn gợi ý `practice`.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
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

const REQ_ID: &str = "turn_intentrepair_001";

/// Đúng dữ liệu thật: `practice` — một biến thể không tồn tại.
const NEED_SIM_WITH_PRACTICE: &str = r#"{
  "protocol_version": 2,
  "type": "need_simulation",
  "request_id": "turn_intentrepair_001",
  "loop_flag": "loop_1",
  "plan": {
    "nodes": [
      {"id": "n1", "actor_id": "player_1",
       "intent": {"type": "practice", "duration_ms": 3600000},
       "depends_on": []}
    ],
    "goal": "Tĩnh tâm tu luyện"
  },
  "reason": "Cần mô phỏng thời gian tu luyện."
}"#;

/// Bản sửa đúng: `cultivate` là biến thể thật, kèm trường bắt buộc.
///
/// Cờ là `loop_2` vì thông điệp sửa được dựng với cờ của vòng **sắp** gửi, và model phải
/// giữ đúng cờ đó — đây chính là hành vi mà `plan_intent_repair_message` dạy.
const NEED_SIM_WITH_CULTIVATE: &str = r#"{
  "protocol_version": 2,
  "type": "need_simulation",
  "request_id": "turn_intentrepair_001",
  "loop_flag": "loop_2",
  "plan": {
    "nodes": [
      {"id": "n1", "actor_id": "player_1",
       "intent": {"type": "cultivate", "duration_ms": 3600000},
       "depends_on": []}
    ],
    "goal": "Tĩnh tâm tu luyện"
  },
  "reason": "Cần mô phỏng thời gian tu luyện."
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

/// Model **không chịu sửa** `practice`: vòng sửa cũng phải có trần, không lặp tới hết
/// `MAX_ROUNDS` và đốt ngân sách như F.
#[tokio::test]
async fn repeated_bad_intent_stops_bounded() {
    let h = setup();
    for _ in 0..6 {
        h.provider.queue_step(MockStep::RawString {
            payload: NEED_SIM_WITH_PRACTICE.to_string(),
            delay: Duration::from_millis(1),
        });
    }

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
    let (approval_tx, approval_rx) = tokio::sync::mpsc::channel(4);
    drop(approval_tx);
    let gate_progress = progress.clone();
    let ctx = TurnExecutionContext {
        save_id: h.save_id.clone(),
        request_id: req_id,
        expected_base_revision: base.revision,
        // Không khớp địa điểm/NPC/động từ tu luyện nào ⇒ router trả `NeedsSimulation`.
        text_original: "Bậc đá ngàn cấp phủ rêu phong".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: Some(PlanApprovalReceiver::new(approval_rx, gate_progress)),
    };

    let outcome = h
        .backend
        .execute_turn(ctx, progress, CancellationToken::new())
        .await;

    let calls = h.provider.recorded_requests().len();
    assert_eq!(
        calls, 3,
        "lỗi intent lặp phải dừng sau 3 lần gọi, provider gọi {calls} lần"
    );
    let TurnBackendOutcome::Failed { error, .. } = outcome else {
        panic!("kỳ vọng Failed sau khi hết trần sửa, nhận {outcome:?}");
    };
    let text = format!("{error:?}");
    assert!(
        text.contains("Kế hoạch AI đề xuất không dựng được thành đồ thị hợp lệ"),
        "phải nêu đúng lỗi dựng kế hoạch: {text}"
    );
    assert!(
        !text.contains("TOKEN_BUDGET_EXCEEDED"),
        "không được chết vì hết ngân sách token: {text}"
    );
}

#[tokio::test]
async fn unknown_intent_variant_opens_one_repair_round_listing_real_tags() {
    let h = setup();
    h.provider.queue_step(MockStep::RawString {
        payload: NEED_SIM_WITH_PRACTICE.to_string(),
        delay: Duration::from_millis(1),
    });
    // Vòng 2 sửa đúng ⇒ cổng duyệt mở ra (lượt dừng chờ duyệt, chưa commit).
    h.provider.queue_step(MockStep::RawString {
        payload: NEED_SIM_WITH_CULTIVATE.to_string(),
        delay: Duration::from_millis(1),
    });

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
    // Không ai duyệt: đóng đầu gửi để `recv()` trả `None` ngay sau khi cổng mở.
    // Nhờ vậy test dừng **sau** bước dựng đồ thị (điều cần chứng minh) mà không treo.
    let (approval_tx, approval_rx) = tokio::sync::mpsc::channel(4);
    drop(approval_tx);
    let gate_progress = progress.clone();
    let ctx = TurnExecutionContext {
        save_id: h.save_id.clone(),
        request_id: req_id.clone(),
        expected_base_revision: base.revision,
        // Không khớp địa điểm/NPC/động từ tu luyện nào ⇒ router trả `NeedsSimulation`
        // (câu cũ "Ta ngồi thiền tĩnh tâm" nay khớp `thiền` — F26).
        text_original: "Bậc đá ngàn cấp phủ rêu phong".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: Some(PlanApprovalReceiver::new(approval_rx, gate_progress)),
    };

    let outcome = h
        .backend
        .execute_turn(ctx, progress, CancellationToken::new())
        .await;

    let requests = h.provider.recorded_requests();
    // Lượt phải **đi tiếp được** sau lỗi intent: ít nhất 2 lần gọi (1 vòng sửa), và
    // i các vòng sau đó là do mock trả `{}` khi hết kịch bản — không phải do intent.
    assert!(
        requests.len() >= 2,
        "phải có ít nhất một vòng sửa, provider gọi {} lần; cờ: {:?}",
        requests.len(),
        h.provider.recorded_loop_flags()
    );

    // Vòng 1: prompt KHÔNG được gợi ý `practice`.
    let first = requests[0]
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !first.contains("interact/practice"),
        "prompt cũ gợi ý `practice` phải biến mất"
    );
    assert!(
        first.contains("attempt_breakthrough"),
        "prompt phải liệt kê nhãn intent thật (attempt_breakthrough)"
    );

    // Vòng 2: thông điệp sửa nêu node hỏng + danh sách nhãn thật.
    let repair = requests[1]
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        repair.contains("có intent không hợp lệ"),
        "thông điệp sửa phải nêu lỗi intent"
    );
    assert!(
        repair.contains("'n1'"),
        "thông điệp sửa phải nêu đúng node hỏng"
    );
    assert!(
        repair.contains("cultivate") && repair.contains("attempt_breakthrough"),
        "thông điệp sửa phải liệt kê nhãn hợp lệ"
    );
    assert!(
        repair.contains("KHÔNG có intent `practice`"),
        "thông điệp sửa phải nói rõ `practice` không tồn tại"
    );

    // Bằng chứng mạnh nhất: kế hoạch **sửa** (cultivate) đã qua cổng dựng đồ thị và
    // được Rust thực thi. Kế hoạch một actor đi thẳng, không cần hộp duyệt, nên vòng
    // thứ ba là thông điệp "đã duyệt … đã thực thi 1 bước".
    let approved_prompt = requests[2]
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        approved_prompt.contains("đã duyệt kế hoạch"),
        "kế hoạch sửa phải qua cổng dựng đồ thị và được thực thi"
    );
    assert!(
        approved_prompt.contains("\"character_id\":\"player_1\"")
            && approved_prompt.contains("Rust đã thực thi 1 bước"),
        "hiệu lực của `cultivate` phải có trong thẩm quyền Rust trao cho model"
    );

    // Không còn chết vì lỗi intent chí tử như hành vi cũ.
    if let TurnBackendOutcome::Failed { error, .. } = &outcome {
        let text = format!("{error:?}");
        assert!(
            !text.contains("không dựng được thành đồ thị hợp lệ"),
            "kế hoạch sửa đúng không được bị coi là chí tử: {text}"
        );
        assert!(
            !text.contains("unknown variant 'practice'"),
            "lỗi intent không được lặp lại sau vòng sửa: {text}"
        );
    }

    // Kịch bản mock cạn ở đây (trả `{}`) nên lượt không commit được — nhưng **không**
    // phải vì intent.
    let conn = open_save_connection(&h.db_path).unwrap();
    let rev: i64 = conn
        .query_row("SELECT revision FROM save_meta", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rev, 1, "không có final_result hợp lệ nên chưa commit");
}
