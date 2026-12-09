//! Khung chạy phiên chơi dài qua **backend thật** (`DatabaseCoordinatorBackend`):
//! tạo thế giới tối thiểu, nạp bản lưu (để `knowledge_backfill` đổ đầy FTS), rồi chạy
//! từng lượt với `request_id` riêng và revision nối tiếp.
//!
//! Tách khỏi tệp test để `tests/long_session_20_turns.rs` giữ dưới trần 300 dòng.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use rusqlite::Connection;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use your_truyen::domain::action::RequestKind;
use your_truyen::domain::cultivation_resolver::{CultivationRules, resolve_practice};
use your_truyen::domain::ids::{EntityId, PlanNodeId, RequestId, Revision, SaveId};
use your_truyen::domain::outcome::{EffectAtom, EffectCause};
use your_truyen::domain::world::WorldSnapshot;
use your_truyen::engine::coordinator::{
    CoordinatorBackend, ProgressEmitter, TurnBackendOutcome, TurnExecutionContext,
};
use your_truyen::engine::database_backend::DatabaseCoordinatorBackend;
use your_truyen::engine::view_models::TurnView;
use your_truyen::platform::paths::AppPaths;
use your_truyen::storage::connection::open_save_connection;

use super::TestUiWaker;
use super::mock_provider::{MockAiProvider, MockStep};
use super::world_seed::seed_minimal_world;

/// `save_meta.save_id` trong fixture — `requests.save_id` là khoá ngoại nên phải trùng.
pub const HARNESS_SAVE_ID: &str = "save_m1_seed_001";

/// Độ trễ giả lập cho mỗi lời gọi model; đủ nhỏ để 20 lượt vẫn nhanh.
const STEP_DELAY: Duration = Duration::from_millis(1);

/// Một phiên chơi dài: giữ backend, provider, đường dẫn DB và revision hiện tại.
pub struct LongSession {
    pub temp_dir: TempDir,
    pub db_path: PathBuf,
    pub save_id: SaveId,
    pub provider: Arc<MockAiProvider>,
    pub backend: DatabaseCoordinatorBackend,
    pub revision: u64,
}

impl LongSession {
    /// Dựng thế giới tối thiểu (rev 1) rồi `load_save` để backfill FTS cho RAG.
    pub async fn new() -> Self {
        let temp_dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_custom_root(temp_dir.path());
        let save_id = SaveId::new(HARNESS_SAVE_ID).unwrap();
        let db_path = paths.save_world_db_path(&save_id);
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

        let mut conn = open_save_connection(&db_path).unwrap();
        let base_rev = seed_minimal_world(&mut conn).unwrap();
        assert_eq!(base_rev.as_u64(), 1, "thế giới tối thiểu bắt đầu ở rev 1");
        drop(conn);

        let provider = Arc::new(MockAiProvider::new());
        let backend = DatabaseCoordinatorBackend::new(paths, provider.clone());
        backend.load_save(save_id.clone()).await.unwrap();

        Self {
            temp_dir,
            db_path,
            save_id,
            provider,
            backend,
            revision: 1,
        }
    }

    /// Mở lại DB để kiểm chứng trạng thái bền vững trên đĩa.
    pub fn reopen(&self) -> Connection {
        open_save_connection(&self.db_path).unwrap()
    }

    /// Snapshot ở revision hiện tại — đọc lại từ đĩa để thấy đúng dữ liệu đã commit.
    pub fn snapshot(&self) -> WorldSnapshot {
        let conn = self.reopen();
        your_truyen::storage::snapshot_reader::read_world_snapshot(
            &conn,
            Revision::new(self.revision),
        )
        .unwrap()
    }

    /// Xếp hàng một lời đáp `final_result` thô cho lượt kế tiếp.
    pub fn queue_payload(&self, payload: serde_json::Value) {
        self.provider.queue_step(MockStep::RawString {
            payload: payload.to_string(),
            delay: STEP_DELAY,
        });
    }

    /// Xếp hàng một lượt di chuyển tất định (`from` → `to`, 3000 ms).
    pub fn queue_move(&self, req_id: &str, from: &str, to: &str) {
        self.provider
            .queue_m1_move_direct_from(req_id, self.revision, from, to);
    }

    /// Chạy một lượt thật qua backend; trả `TurnView` khi commit.
    pub async fn run_turn(&mut self, text: &str, req_id: &str) -> TurnView {
        let request_id = RequestId::new(req_id).unwrap();
        let ctx = TurnExecutionContext {
            save_id: self.save_id.clone(),
            request_id: request_id.clone(),
            expected_base_revision: Revision::new(self.revision),
            text_original: text.to_string(),
            segments: vec![],
            request_kind: RequestKind::Gameplay,
            plan_approval: None,
        };

        let (evt_tx, _evt_rx) = std::sync::mpsc::channel();
        let progress = ProgressEmitter::new(
            evt_tx,
            Arc::new(TestUiWaker::default()),
            Arc::new(AtomicU64::new(0)),
            self.save_id.clone(),
            request_id,
            1,
        );

        let outcome = self
            .backend
            .execute_turn(ctx, progress, CancellationToken::new())
            .await;
        match outcome {
            TurnBackendOutcome::Committed(view) => {
                assert_eq!(
                    view.revision.as_u64(),
                    self.revision + 1,
                    "lượt {req_id} phải tiến đúng 1 revision"
                );
                assert_eq!(
                    view.player_input, text,
                    "lượt {req_id} phải giữ câu người chơi"
                );
                self.revision = view.revision.as_u64();
                view
            }
            other => panic!("lượt {req_id} phải commit, nhận {other:?}"),
        }
    }

    /// Toàn bộ nội dung prompt model đã nhận, nối lại để tìm khối RAG.
    pub fn all_prompt_text(&self) -> String {
        self.provider
            .recorded_requests()
            .iter()
            .flat_map(|r| r.messages.iter().map(|m| m.content.clone()))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

// ---------------------------------------------------------------------------
// Ba khuôn `final_result` không phải Move. Mỗi khuôn chỉ phát đúng những hiệu lực mà
// resolver Rust đã tính, nên `FinalVerifier` chấp nhận ngay vòng đầu (không đốt vòng sửa).
// ---------------------------------------------------------------------------

/// Lượt tu luyện tại chỗ: dựng `state_updates` **từ chính biên nhận của
/// `resolve_practice`** thay vì viết tay hằng số.
///
/// Trước đây khuôn này hard-code `delta: 10`, nên khi
/// [`your_truyen::domain::level_curve::practice_gain`] đổi theo cấp (F25) thì mọi lượt tu
/// luyện đều bị `FinalVerifier` từ chối: số model khai không khớp `requested_delta` lẫn
/// `applied_delta`. Sinh từ biên nhận thì khuôn tự bám luật, không bao giờ lệch nữa.
///
/// Chỉ lấy `stat_delta` **không** phải `is_writer_internal` — đúng tập mà verifier đối
/// chiếu 1-1 (`CultivationAdvance` do writer tự áp nên model không khai).
pub fn practice_payload(
    snapshot: &WorldSnapshot,
    req_id: &str,
    base_revision: u64,
) -> serde_json::Value {
    let actor = EntityId::new("player_1").unwrap();
    let node_id = PlanNodeId::new("n1").unwrap();
    let request_id = RequestId::new(req_id).unwrap();
    let (receipt, _, _) = resolve_practice(
        snapshot,
        &CultivationRules::default(),
        &actor,
        &node_id,
        &request_id,
        Revision::new(base_revision),
    )
    .expect("lượt tu luyện trong khung phải luôn resolve được");

    // Một lượt "tu luyện" không kèm thời lượng = đúng một buổi 15 phút, nên
    // `resolve_practice` trả 900 000 ms chứ không phải 0 (F16). Khai lại đúng số đó:
    // `FinalVerifier` đối chiếu `proposed_outcomes.elapsed_game_ms` với biên nhận Rust.
    let elapsed_game_ms = receipt.elapsed_game_ms;

    let state_updates: Vec<serde_json::Value> = receipt
        .effects
        .iter()
        .filter(|e| !your_truyen::domain::outcome::is_writer_internal(&e.atom))
        .filter_map(|e| match (&e.cause, &e.atom) {
            (EffectCause::PlanNode(node), EffectAtom::StatDelta(d)) => Some(serde_json::json!({
                "type": "stat_delta",
                "source_plan_node_id": node.as_str(),
                "character_id": d.target.as_str(),
                "stat": d.stat,
                // Ghi số Rust **đã áp**, không phải số model xin: clamp đã xong.
                "delta": d.applied_delta
            })),
            _ => None,
        })
        .collect();

    serde_json::json!({
        "protocol_version": 2,
        "type": "final_result",
        "request_id": req_id,
        "loop_flag": "loop_1",
        "base_revision": base_revision,
        "blocks": [{
            "id": "b1",
            "kind": "action",
            "text": "Ngươi khoanh chân tĩnh tọa, từng sợi linh khí men theo kinh mạch tụ về đan điền.",
            "reader_visibility": "player_scene",
            "known_by_entity_ids": ["player_1"]
        }],
        "action_result": { "status": "success", "summary": "Ngươi tĩnh tọa tu luyện" },
        "plan": {
            "goal": "Tu luyện",
            "nodes": [{
                "id": "n1",
                "actor_id": "player_1",
                "intent": { "type": "cultivate", "duration_ms": 0 },
                "depends_on": []
            }]
        },
        "proposed_outcomes": {
            "elapsed_game_ms": elapsed_game_ms,
            "nodes": [{ "plan_node_id": "n1", "status": "success" }]
        },
        "state_updates": state_updates,
        "entities": [],
        "scene_updates": {},
        "memory_updates": { "facts": [], "claims": [], "beliefs": [] },
        "cited_files": ["world/player/status.md"],
        "simulation_receipt_id": null,
        "suggested_actions": []
    })
}

/// Lượt trò chuyện với NPC cùng địa điểm: `resolve_interaction` cho +5 thiện cảm, +2 tin tưởng.
pub fn interact_payload(req_id: &str, base_revision: u64) -> serde_json::Value {
    serde_json::json!({
        "protocol_version": 2,
        "type": "final_result",
        "request_id": req_id,
        "loop_flag": "loop_1",
        "base_revision": base_revision,
        "blocks": [{
            "id": "b1",
            "kind": "dialogue",
            "text": "\"Đệ tử bái kiến sư huynh.\" Người đệ tử trực cổng khom người, giọng cung kính.",
            "speaker_id": "npc_002",
            "reader_visibility": "player_scene",
            "known_by_entity_ids": ["player_1", "npc_002"]
        }],
        "action_result": { "status": "success", "summary": "Ngươi bắt chuyện với đệ tử trực cổng" },
        "plan": {
            "goal": "Trò chuyện",
            "nodes": [{
                "id": "n1",
                "actor_id": "player_1",
                "intent": { "type": "interact", "target_id": "npc_002" },
                "depends_on": []
            }]
        },
        "proposed_outcomes": {
            "elapsed_game_ms": 0,
            "nodes": [{ "plan_node_id": "n1", "status": "success" }]
        },
        "state_updates": [{
            "type": "relationship_change",
            "source_plan_node_id": "n1",
            "owner_id": "player_1",
            "target_id": "npc_002",
            "affinity_delta": 5,
            "trust_delta": 2
        }],
        "entities": [],
        "scene_updates": {},
        "memory_updates": { "facts": [], "claims": [], "beliefs": [] },
        "cited_files": ["world/player/status.md"],
        "simulation_receipt_id": null,
        "suggested_actions": []
    })
}

/// Lượt kể chuyện thuần: router không thấy thao tác tất định ⇒ thẩm quyền narrative của
/// Rust, trôi đúng `NARRATIVE_TURN_ELAPSED_MS` (15 phút).
pub fn informational_payload(req_id: &str, base_revision: u64, prose: &str) -> serde_json::Value {
    serde_json::json!({
        "protocol_version": 2,
        "type": "final_result",
        "request_id": req_id,
        "loop_flag": "loop_1",
        "base_revision": base_revision,
        "blocks": [{
            "id": "b1",
            "kind": "scene",
            "text": prose,
            "reader_visibility": "player_scene",
            "known_by_entity_ids": ["player_1"]
        }],
        "action_result": { "status": "informational", "summary": prose },
        "plan": { "goal": "Kể chuyện", "nodes": [] },
        "proposed_outcomes": { "elapsed_game_ms": 900000, "nodes": [] },
        "state_updates": [],
        "entities": [],
        "scene_updates": {},
        "memory_updates": { "facts": [], "claims": [], "beliefs": [] },
        "cited_files": [],
        "simulation_receipt_id": null,
        "suggested_actions": []
    })
}
