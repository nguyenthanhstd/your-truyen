//! Hồi quy F16 + F14 (báo cáo QA vòng 7).
//!
//! **F16** — thời lượng khai trên node kế hoạch (`duration_ms`) từng bị bỏ qua:
//! `resolve_practice` luôn trả `elapsed_game_ms: 0`, và `ActionIntent::Rest` không có
//! resolver nào (rơi vào nhánh `_ =>` trả node rỗng). Hệ quả: "Ta bế quan một canh giờ" chỉ
//! trôi 15 phút tường thuật dự phòng, còn "Ta nằm nghỉ" không trôi phút nào và không hồi máu.
//! Nay một buổi = 15 phút, `duration_ms` quyết số buổi, và `Rest` cũng trôi đồng hồ.
//!
//! **F14** — `turn_runner` dựng `TimelineEvent` cho từng node rồi gọi `resolve_timeline`
//! nhưng **vứt** kết quả (chỉ log số lượng), nên bảng `timeline_events` chưa bao giờ có dòng
//! nào do đường chạy thật sinh ra. Nay lịch đó được ghi trong cùng transaction commit.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use your_truyen::domain::cultivation_resolver::{
    CultivationRules, PRACTICE_SESSION_MS, resolve_practice_for,
};
use your_truyen::domain::ids::{EntityId, PlanNodeId, RequestId, Revision, SaveId};
use your_truyen::domain::level_curve::practice_gain;
use your_truyen::domain::outcome::EffectAtom;
use your_truyen::domain::plan_approval_gate::{ApprovalCommand, ApprovalIdentity};
use your_truyen::engine::coordinator::{
    CoordinatorBackend, PlanApprovalReceiver, ProgressEmitter, TurnBackendOutcome,
    TurnExecutionContext,
};
use your_truyen::engine::database_backend::DatabaseCoordinatorBackend;
use your_truyen::engine::events::UiEvent;
use your_truyen::engine::view_models::TurnView;
use your_truyen::platform::paths::AppPaths;
use your_truyen::storage::connection::open_save_connection;

mod support;

use support::TestUiWaker;
use support::mock_provider::MockAiProvider;
use support::world_seed::seed_minimal_world;

const REQ_ID: &str = "turn_dwell_001";

/// Câu người chơi không khớp địa điểm / NPC / động từ tu luyện nào, nên router trả
/// `NeedsSimulation` và kế hoạch của model mới là thứ được thi hành. Tránh `tu`, `luyện`,
/// `thiền`, `tọa` vì chúng khớp nhánh practice tất định (F26).
const NEUTRAL_INPUT: &str = "Bậc đá ngàn cấp phủ rêu phong";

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

/// Kế hoạch **một actor, một node**. Một actor ⇒ `requires_player_approval()` sai ⇒ cổng tự
/// duyệt, nhưng đường thực thi node vẫn chạy đủ — đúng đường mà F16/F14 nằm trên.
fn plan_with(intent_json: &str) -> String {
    format!(
        r#"{{
  "protocol_version": 2,
  "type": "need_simulation",
  "request_id": "{REQ_ID}",
  "loop_flag": "loop_1",
  "plan": {{
    "nodes": [
      {{"id": "n1", "actor_id": "player_1", "intent": {intent_json}, "depends_on": []}}
    ],
    "goal": "Thử mốc thời gian"
  }},
  "reason": "Văn bản người chơi không khớp thao tác tất định nào."
}}"#
    )
}

/// `final_result` khai đúng `elapsed_game_ms` mà lời nhắc sau duyệt yêu cầu và chép lại
/// **nguyên văn** danh sách `state_updates` mà Rust sẽ ghi.
///
/// Vì sao phải truyền vào: `final_verifier` khớp `state_updates` với
/// `canonical_receipt.effects` theo multiset 1-1. Một node `cultivate` đủ dài để đột phá
/// sinh 5–6 `StatDelta` (cộng tiến độ, tiêu tiến độ, hồi đầy ba bể, cộng điểm thuộc
/// tính), nên `state_updates: []` bị từ chối thẳng — đúng lỗi F16 khiến lượt thật chết
/// ở vòng duyệt. Fixture vì thế phải tự tính danh sách đó, không được viết tay.
fn final_result_with(intent_json: &str, elapsed_ms: u64, state_updates_json: &str) -> String {
    format!(
        r#"{{
  "protocol_version": 2,
  "type": "final_result",
  "request_id": "{REQ_ID}",
  "loop_flag": "loop_2",
  "base_revision": 1,
  "blocks": [{{
    "id": "b1", "kind": "action",
    "text": "Ngươi ngồi xuống, khép mắt, hơi thở chậm dần rồi đều lại.",
    "reader_visibility": "player_scene",
    "known_by_entity_ids": ["player_1"]
  }}],
  "action_result": {{"status": "success", "summary": "Ngươi tĩnh tọa một lúc lâu"}},
  "plan": {{
    "goal": "Thử mốc thời gian",
    "nodes": [
      {{"id": "n1", "actor_id": "player_1", "intent": {intent_json}, "depends_on": []}}
    ]
  }},
  "proposed_outcomes": {{"elapsed_game_ms": {elapsed_ms}, "nodes": [
    {{"plan_node_id": "n1", "status": "success"}}
  ]}},
  "state_updates": {state_updates_json},
  "entities": [],
  "scene_updates": {{}},
  "memory_updates": {{"facts": [], "claims": [], "beliefs": []}},
  "cited_files": [],
  "simulation_receipt_id": null,
  "suggested_actions": []
}}"#
    )
}

/// Danh sách `state_updates` mà Rust sẽ đòi model chép lại, tính bằng chính resolver sản
/// phẩm trên snapshot đã seed. Chỉ giữ `StatDelta` vì `CultivationAdvance` là
/// `is_writer_internal` — model không được khai nó.
fn expected_state_updates(db_path: &std::path::Path, duration_ms: u64) -> String {
    let conn = open_save_connection(db_path).unwrap();
    let world = your_truyen::storage::read_world_snapshot(&conn, Revision::new(1)).unwrap();
    let (receipt, _patch, _outcome) = resolve_practice_for(
        &world,
        &CultivationRules::default(),
        &EntityId::new("player_1").unwrap(),
        &PlanNodeId::new("n1").unwrap(),
        &RequestId::new(REQ_ID).unwrap(),
        Revision::new(1),
        duration_ms,
    )
    .unwrap();
    let updates: Vec<serde_json::Value> = receipt
        .effects
        .iter()
        .filter(|eff| !your_truyen::domain::outcome::is_writer_internal(&eff.atom))
        .filter_map(|eff| match &eff.atom {
            EffectAtom::StatDelta(d) => Some(serde_json::json!({
                "type": "stat_delta",
                "source_plan_node_id": "n1",
                "character_id": d.target.as_str(),
                "stat": d.stat,
                "delta": d.applied_delta,
            })),
            _ => None,
        })
        .collect();
    serde_json::Value::Array(updates).to_string()
}

fn read_clock(db_path: &std::path::Path) -> i64 {
    let conn = open_save_connection(db_path).unwrap();
    conn.query_row(
        "SELECT game_time_ms FROM world_state_revisions ORDER BY revision DESC LIMIT 1",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

fn read_hp(db_path: &std::path::Path) -> i64 {
    let conn = open_save_connection(db_path).unwrap();
    conn.query_row(
        "SELECT hp FROM character_stats WHERE character_id = 'player_1'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

fn read_committed_receipt(db_path: &std::path::Path) -> serde_json::Value {
    let conn = open_save_connection(db_path).unwrap();
    let json: String = conn
        .query_row(
            "SELECT canonical_receipt_json FROM turn_commits WHERE revision_after = 2",
            [],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&json).unwrap()
}
fn read_timeline(db_path: &std::path::Path) -> Vec<(String, String, i64)> {
    let conn = open_save_connection(db_path).unwrap();
    conn.prepare(
        "SELECT event_uid, kind, game_time_ms FROM timeline_events \
         WHERE revision = 2 ORDER BY game_time_ms, phase, event_uid",
    )
    .unwrap()
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

/// Chạy đúng một lượt: model trả kế hoạch, cổng tự duyệt (một actor), model trả
/// `final_result` khai `elapsed_ms` + `state_updates_json`. Trả về `view` của lượt đã commit.
async fn run_turn(
    h: &Harness,
    intent_json: &str,
    elapsed_ms: u64,
    state_updates_json: &str,
) -> TurnView {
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
        text_original: NEUTRAL_INPUT.to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: Some(PlanApprovalReceiver::new(approval_rx, gate_progress)),
    };
    // Cổng vẫn mở cho trường hợp kế hoạch bị coi là phối hợp; tự duyệt để test không treo.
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

    h.provider.push_ok_content(plan_with(intent_json));
    h.provider.push_ok_content(final_result_with(
        intent_json,
        elapsed_ms,
        state_updates_json,
    ));

    let outcome = h
        .backend
        .execute_turn(ctx, progress, CancellationToken::new())
        .await;
    approver.abort();

    let TurnBackendOutcome::Committed(view) = outcome else {
        let reqs = h.provider.recorded_requests();
        let mut trace = String::new();
        for (i, r) in reqs.iter().enumerate() {
            let last = r
                .messages
                .last()
                .map(|m| m.content.clone())
                .unwrap_or_default();
            trace.push_str(&format!(
                "\n=== call {i} ({} msg) LAST: {}",
                r.messages.len(),
                last.chars().take(700).collect::<String>()
            ));
        }
        panic!(
            "kỳ vọng lượt commit, nhận {outcome:?}; số lượt gọi: {}; còn lại: {}{trace}",
            reqs.len(),
            h.provider.pending_response_count()
        );
    };
    assert_eq!(view.revision.as_u64(), 2, "phải commit đúng 1 revision");
    view
}

#[tokio::test]
async fn cultivate_duration_drives_game_clock_and_progress() {
    let h = setup();
    let one_hour_ms: u64 = 3_600_000;
    let intent = format!(r#"{{"type": "cultivate", "duration_ms": {one_hour_ms}}}"#);

    let clock_before = read_clock(&h.db_path);
    let updates = expected_state_updates(&h.db_path, one_hour_ms);
    run_turn(&h, &intent, one_hour_ms, &updates).await;

    // 1) Đồng hồ truyện trôi đúng một giờ, không phải 15 phút tường thuật dự phòng.
    assert_eq!(
        read_clock(&h.db_path) - clock_before,
        one_hour_ms as i64,
        "node cultivate 1 giờ phải trôi đúng 3 600 000 ms"
    );

    // 2) Biên nhận mang cùng con số, không phải 0.
    let receipt = read_committed_receipt(&h.db_path);
    assert_eq!(
        receipt["elapsed_game_ms"].as_u64(),
        Some(one_hour_ms),
        "biên nhận phải ghi đúng thời lượng node: {receipt}"
    );

    // 3) Tiến độ bằng `practice_gain` × số buổi; một giờ = 4 buổi × 15 phút.
    let sessions = one_hour_ms / PRACTICE_SESSION_MS;
    assert_eq!(sessions, 4, "fixture phải là 4 buổi");
    let expected = (practice_gain(1) * sessions) as i64;
    let conn = open_save_connection(&h.db_path).unwrap();
    let progress_after: i64 = conn
        .query_row(
            "SELECT cultivation_progress FROM character_stats WHERE character_id = 'player_1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    // Vượt ngưỡng thì tiến độ bị tiêu và chỉ còn phần dư (nhỏ hơn ngưỡng cấp đã đạt).
    let healed = progress_after == expected;
    let promoted = progress_after < expected;
    assert!(
        healed || promoted,
        "tiến độ sau lượt phải bằng {expected} (chưa đột phá) hoặc nhỏ hơn vì đã tiêu khi đột \
         phá, nhận {progress_after}"
    );

    // 4) F14: lịch sự kiện được ghi thật, đúng uid/kind/mốc.
    let timeline = read_timeline(&h.db_path);
    assert_eq!(
        timeline.len(),
        1,
        "kế hoạch một node phải sinh đúng một dòng timeline_events: {timeline:?}"
    );
    assert_eq!(timeline[0].0, "plan_turn_dwell_001:n1");
    assert!(
        ["cast", "move", "attack", "effect", "interrupt", "tick"].contains(&timeline[0].1.as_str()),
        "kind phải nằm trong tập schema cho phép, nhận {}",
        timeline[0].1
    );
    assert_eq!(
        timeline[0].2 - clock_before,
        one_hour_ms as i64,
        "mốc trong timeline phải là đồng hồ truyện sau node"
    );
}

#[tokio::test]
async fn rest_duration_advances_the_clock_without_spending_hp() {
    let h = setup();
    let two_hours_ms: u64 = 7_200_000;
    let intent = format!(r#"{{"type": "rest", "duration_ms": {two_hours_ms}}}"#);

    let clock_before = read_clock(&h.db_path);
    let hp_before = read_hp(&h.db_path);
    run_turn(&h, &intent, two_hours_ms, "[]").await;

    assert_eq!(
        read_clock(&h.db_path) - clock_before,
        two_hours_ms as i64,
        "node rest 2 giờ phải trôi đúng 7 200 000 ms"
    );

    // `Rest` không tự sinh hiệu lực nào; phần hồi do `vital_recovery` lo theo elapsed.
    let receipt = read_committed_receipt(&h.db_path);
    let effects = receipt["effects"].as_array().unwrap();
    assert!(
        effects
            .iter()
            .all(|e| e["atom"]["type"] == "vital_recovery"),
        "nghỉ ngơi chỉ được sinh hiệu lực hồi phục theo đồng hồ: {receipt}"
    );

    assert!(
        read_hp(&h.db_path) >= hp_before,
        "nghỉ ngơi không được làm giảm máu"
    );
}
