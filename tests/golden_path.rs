use std::sync::Arc;
use std::time::Duration;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use your_truyen::ai::errors::AiAdapterError;
use your_truyen::domain::ids::{LocationId, RequestId, Revision, SaveId};
use your_truyen::engine::commands::UiCommand;
use your_truyen::engine::coordinator::{
    CoordinatorBackend, ProgressEmitter, TurnBackendOutcome, TurnExecutionContext,
};
use your_truyen::engine::database_backend::DatabaseCoordinatorBackend;
use your_truyen::engine::events::UiEvent;
use your_truyen::platform::paths::AppPaths;
use your_truyen::storage::connection::open_save_connection;
use your_truyen::storage::snapshot_reader::{
    TRANSCRIPT_PAGE_SIZE, read_transcript_page, read_world_snapshot,
};
use your_truyen::ui::bridge::UiBridge;

mod support;

use support::faults::fault_db_total_bytes;
use support::mock_provider::MockAiProvider;
use support::world_seed::seed_minimal_world;
use support::{TestUiWaker, assert_idempotency_cached, assert_player_location, assert_revision};

#[tokio::test]
async fn test_golden_path_move_turn_e2e() {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    // 1. Seed minimal world
    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    assert_eq!(base_rev.as_u64(), 1);
    drop(conn);

    // 2. Setup Mock Provider
    let provider = Arc::new(MockAiProvider::new());
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let final_json = cases["standard_move_final_result"].as_str().unwrap();
    provider.push_ok_content(final_json);

    // 3. Setup Backend
    let backend = Arc::new(DatabaseCoordinatorBackend::new(
        paths.clone(),
        provider.clone(),
    ));

    // 4. Load save via backend
    let initial_vm = backend.load_save(save_id.clone()).await.unwrap();
    assert_eq!(initial_vm.save_id, save_id);
    assert_eq!(initial_vm.revision.as_u64(), 1);
    assert_eq!(initial_vm.player_name, "Lâm Phong");
    assert_eq!(initial_vm.location_name, "Sơn Môn");
    assert!(initial_vm.recent_turns.is_empty());

    // 5. Execute Move turn ("Đi tới Ngoại Viện")
    let req_id = RequestId::new("turn_m1_move_001").unwrap();
    let ctx = TurnExecutionContext {
        save_id: save_id.clone(),
        request_id: req_id.clone(),
        expected_base_revision: base_rev,
        text_original: "Đi tới Ngoại Viện".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let (evt_tx, _evt_rx) = std::sync::mpsc::channel();
    let waker = Arc::new(TestUiWaker::default());
    let progress = ProgressEmitter::new(
        evt_tx,
        waker.clone(),
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
        save_id.clone(),
        req_id.clone(),
        1,
    );

    let cancel = CancellationToken::new();
    let outcome = backend.execute_turn(ctx, progress, cancel).await;

    // Verify execution outcome is committed
    let turn_view = match outcome {
        TurnBackendOutcome::Committed(view) => view,
        other => panic!("Expected TurnBackendOutcome::Committed, got {:?}", other),
    };

    assert_eq!(turn_view.revision.as_u64(), 2);
    assert_eq!(turn_view.turn_id.as_u64(), 1);
    assert_eq!(turn_view.request_id, req_id);
    assert_eq!(turn_view.blocks.len(), 1);

    // 6. Verify SQLite database directly
    let check_conn = open_save_connection(&db_path).unwrap();
    assert_revision(&check_conn, Revision::new(2));
    assert_player_location(
        &check_conn,
        "player_1",
        &LocationId::new("loc_outer_courtyard").unwrap(),
    );
    assert_idempotency_cached(&check_conn, &req_id, Revision::new(2));

    let snap_after = read_world_snapshot(&check_conn, Revision::new(2)).unwrap();
    assert_eq!(snap_after.revision.as_u64(), 2);
    let player_after = snap_after
        .get_character(&snap_after.player_character_id)
        .unwrap();
    assert_eq!(player_after.location_id.as_str(), "loc_outer_courtyard");
    drop(check_conn);

    // 7. Re-open connection, load save again via backend to verify persistent view
    let loaded_vm = backend.load_save(save_id.clone()).await.unwrap();
    assert_eq!(loaded_vm.revision.as_u64(), 2);
    assert_eq!(loaded_vm.location_name, "Ngoại Viện");
    assert_eq!(loaded_vm.recent_turns.len(), 1);
    assert_eq!(loaded_vm.recent_turns[0].turn_id.as_u64(), 1);
    assert_eq!(loaded_vm.recent_turns[0].request_id, req_id);
    assert_eq!(loaded_vm.recent_turns[0].blocks.len(), 1);

    // F17: cảnh mở đầu phải neo vào **chỗ đã thức dậy**, không trôi theo chân người chơi.
    // Trước khi sửa, dòng "tỉnh dậy giữa …" đổi thành "Ngoại Viện" sau khi nhân vật đi.
    let opening = loaded_vm
        .opening_scene
        .as_ref()
        .expect("bản lưu đã khởi tạo phải có cảnh mở đầu");
    assert_eq!(
        opening.location_name, "Sơn Môn",
        "cảnh mở đầu phải kể nơi xuất phát (revision 1)"
    );
    assert!(
        !opening.blocks.iter().any(|b| b.text.contains("Ngoại Viện")),
        "cảnh mở đầu không được kể địa điểm người chơi đang đứng"
    );
}

/// Bug 6: `narrative_blocks.speaker_id` lưu **entity id** thô (`npc_1`). Đường nạp lại
/// transcript phải dịch sang tên trong bảng `entities`, nếu không UI in ra `npc_1:`.
#[tokio::test]
async fn test_transcript_speaker_id_is_resolved_to_entity_name() {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    // Phải trùng `save_meta.save_id` của fixture, nếu không `requests.save_id` vi phạm FK.
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    drop(conn);

    let provider = Arc::new(MockAiProvider::new());
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    provider.push_ok_content(cases["standard_move_final_result"].as_str().unwrap());

    let backend = Arc::new(DatabaseCoordinatorBackend::new(
        paths.clone(),
        provider.clone(),
    ));

    // Fixture `standard_move_final_result` khai báo `request_id = turn_m1_move_001`,
    // phải dùng đúng id đó nếu không pipeline từ chối phản hồi.
    let req_id = RequestId::new("turn_m1_move_001").unwrap();
    let ctx = TurnExecutionContext {
        save_id: save_id.clone(),
        request_id: req_id.clone(),
        expected_base_revision: base_rev,
        text_original: "Đi tới Ngoại Viện".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };
    let (evt_tx, _evt_rx) = std::sync::mpsc::channel();
    let progress = ProgressEmitter::new(
        evt_tx,
        Arc::new(TestUiWaker::default()),
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
        save_id.clone(),
        req_id,
        1,
    );
    let outcome = backend
        .execute_turn(ctx, progress, CancellationToken::new())
        .await;
    assert!(
        matches!(outcome, TurnBackendOutcome::Committed(_)),
        "lượt mồi phải commit được, nhận {outcome:?}"
    );

    // Ghi thẳng một block có `speaker_id = npc_1` để không phụ thuộc việc model có trả
    // speaker hay không — bất biến cần kiểm là tầng đọc transcript, không phải model.
    let conn = open_save_connection(&db_path).unwrap();
    // Entity chỉ cần tồn tại trước lúc nạp transcript. Chèn sau khi lượt mồi commit để
    // không can thiệp vào journal/FK của pipeline.
    conn.execute(
        "INSERT INTO entities (entity_id, kind, name, description)
         VALUES ('npc_1', 'character', 'Lão Hắc', 'lão già giữ cửa');",
        [],
    )
    .unwrap();
    let turn_id: i64 = conn
        .query_row(
            "SELECT turn_id FROM turn_commits ORDER BY turn_id LIMIT 1;",
            [],
            |r| r.get(0),
        )
        .unwrap();
    conn.execute(
        "INSERT INTO narrative_blocks
             (block_id, turn_id, ordinal, kind, text, speaker_id, channel, reader_visibility,
              epistemic_status, known_by_entities_json)
         VALUES ('blk_speaker_probe', ?1, 99, 'dialogue', 'Ngươi muốn gì?', 'npc_1', 'scene',
                 'player_scene', 'objective', '[]');",
        [turn_id],
    )
    .unwrap();
    drop(conn);

    let loaded_vm = backend.load_save(save_id).await.unwrap();
    let blocks = &loaded_vm.recent_turns[0].blocks;
    let probe = blocks
        .iter()
        .find(|b| b.id == "blk_speaker_probe")
        .expect("block vừa ghi phải nạp lại được");
    assert_eq!(
        probe.speaker_label.as_deref(),
        Some("Lão Hắc"),
        "speaker_id thô `npc_1` phải được dịch sang tên trong bảng entities, không lộ id ra UI"
    );
}

#[tokio::test]
async fn test_golden_path_idempotency_cached_response() {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    drop(conn);

    let provider = Arc::new(MockAiProvider::new());
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let final_json = cases["standard_move_final_result"].as_str().unwrap();
    provider.push_ok_content(final_json);

    let backend = Arc::new(DatabaseCoordinatorBackend::new(
        paths.clone(),
        provider.clone(),
    ));
    let req_id = RequestId::new("turn_m1_move_001").unwrap();

    // First execution
    let ctx = TurnExecutionContext {
        save_id: save_id.clone(),
        request_id: req_id.clone(),
        expected_base_revision: base_rev,
        text_original: "Đi tới Ngoại Viện".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let (evt_tx, _evt_rx) = std::sync::mpsc::channel();
    let waker = Arc::new(TestUiWaker::default());
    let progress = ProgressEmitter::new(
        evt_tx.clone(),
        waker.clone(),
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
        save_id.clone(),
        req_id.clone(),
        1,
    );

    let outcome1 = backend
        .execute_turn(ctx.clone(), progress.clone(), CancellationToken::new())
        .await;

    match outcome1 {
        TurnBackendOutcome::Committed(ref view) => {
            assert_eq!(view.revision.as_u64(), 2);
        }
        other => panic!("Expected first execution Committed, got {:?}", other),
    }

    // Query get_turn_result
    let query_result = backend
        .get_turn_result(save_id.clone(), req_id.clone())
        .await
        .unwrap();
    assert!(query_result.is_some());
    let cached_turn = query_result.unwrap();
    assert_eq!(cached_turn.revision.as_u64(), 2);
    assert_eq!(cached_turn.request_id, req_id);

    // Second execution with identical input and request_id (idempotency trigger)
    let outcome2 = backend
        .execute_turn(ctx, progress, CancellationToken::new())
        .await;

    match outcome2 {
        TurnBackendOutcome::Committed(view) => {
            // Revision must remain 2, not increment to 3
            assert_eq!(view.revision.as_u64(), 2);
            assert_eq!(view.request_id, req_id);
        }
        other => panic!("Expected idempotent execution Committed, got {:?}", other),
    }

    // Database check: revision remains 2
    let check_conn = open_save_connection(&db_path).unwrap();
    assert_revision(&check_conn, Revision::new(2));
}

#[tokio::test]
async fn test_golden_path_network_error_leaves_db_clean() {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    drop(conn);

    let provider = Arc::new(MockAiProvider::new());
    // Simulate network error from provider
    provider.push_response(Err(AiAdapterError::Network(
        "Connection reset by peer".to_string(),
    )));

    let backend = Arc::new(DatabaseCoordinatorBackend::new(
        paths.clone(),
        provider.clone(),
    ));
    let req_id = RequestId::new("turn_m1_fail_001").unwrap();

    let ctx = TurnExecutionContext {
        save_id: save_id.clone(),
        request_id: req_id.clone(),
        expected_base_revision: base_rev,
        text_original: "Đi tới Chấp Pháp Đường".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let (evt_tx, _evt_rx) = std::sync::mpsc::channel();
    let waker = Arc::new(TestUiWaker::default());
    let progress = ProgressEmitter::new(
        evt_tx,
        waker,
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
        save_id.clone(),
        req_id.clone(),
        1,
    );

    let outcome = backend
        .execute_turn(ctx, progress, CancellationToken::new())
        .await;

    match outcome {
        TurnBackendOutcome::Failed {
            error,
            recoverable_input,
        } => {
            assert_eq!(error.code, "NETWORK_ERROR");
            assert_eq!(recoverable_input, "Đi tới Chấp Pháp Đường");
        }
        other => panic!("Expected TurnBackendOutcome::Failed, got {:?}", other),
    }

    // Verify database state is untouched (revision 1, still at Cổng Phái)
    let check_conn = open_save_connection(&db_path).unwrap();
    assert_revision(&check_conn, Revision::new(1));
    assert_player_location(
        &check_conn,
        "player_1",
        &LocationId::new("loc_sect_gate").unwrap(),
    );
}

#[tokio::test]
async fn test_golden_path_ui_bridge_coordinator_flow() {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    let mut conn = open_save_connection(&db_path).unwrap();
    let _base_rev = seed_minimal_world(&mut conn).unwrap();
    drop(conn);

    let provider = Arc::new(MockAiProvider::new());
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let final_json = cases["standard_move_final_result"].as_str().unwrap();
    provider.push_ok_content(final_json);

    let waker = Arc::new(TestUiWaker::default());
    let mut bridge =
        UiBridge::with_database_backend(waker.clone(), paths.clone(), provider.clone());

    // 1. Send LoadSave command
    let target_gen = bridge.switch_save(save_id.clone()).unwrap();
    assert_eq!(target_gen, 2);

    // Wait for save to load (generous timeout for busy CI runners)
    let mut save_loaded = false;
    for _ in 0..500 {
        let events = bridge.drain_matching_events();
        for env in events {
            if let UiEvent::SaveLoaded(vm) = env.event {
                assert_eq!(vm.save_id, save_id);
                assert_eq!(vm.revision.as_u64(), 1);
                save_loaded = true;
                break;
            }
        }
        if save_loaded {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        save_loaded,
        "SaveLoaded event must be delivered to UiBridge"
    );

    // 2. Submit player movement command. Fixture mang request_id "turn_m1_move_001" —
    // echo-check của engine từ chối id khác, nên nạp lại đúng một phản hồi cho lượt này.
    let req_id = RequestId::new("turn_m1_move_001").unwrap();
    provider.push_ok_content(final_json);
    bridge
        .try_send_command(UiCommand::SubmitAction {
            save_id: save_id.clone(),
            request_id: req_id.clone(),
            expected_base_revision: Revision::new(1),
            text_original: "Đi tới Ngoại Viện".to_string(),
            segments: vec![],
        })
        .unwrap();

    // 3. Receive events until TurnCommitted
    let mut turn_committed = false;
    for _ in 0..500 {
        let events = bridge.drain_matching_events();
        for env in events {
            match env.event {
                UiEvent::TurnCommitted { turn_view } => {
                    assert_eq!(turn_view.revision.as_u64(), 2);
                    assert_eq!(turn_view.turn_id.as_u64(), 1);
                    turn_committed = true;
                    break;
                }
                UiEvent::TurnFailed { error, .. } => {
                    panic!("Turn unexpectedly failed: {:?}", error);
                }
                _ => {}
            }
        }
        if turn_committed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(turn_committed, "TurnCommitted event must be received");

    // 4. Verify DB state has advanced
    let check_conn = open_save_connection(&db_path).unwrap();
    assert_revision(&check_conn, Revision::new(2));
    assert_player_location(
        &check_conn,
        "player_1",
        &LocationId::new("loc_outer_courtyard").unwrap(),
    );

    bridge.shutdown();
}

// ---------------------------------------------------------------------------
// T25 — tuyến nhiệm vụ mẫu "Thử thách Sơn Môn" xuyên qua engine thật:
// nhận → 4 bước tiến → nộp tại Sơn Môn → thưởng một lần, nộp lại bị chặn.
// ---------------------------------------------------------------------------

fn quest_final_result(
    request_id: &str,
    base_revision: u64,
    quest_json: Option<&str>,
    extra_json: &[&str],
) -> String {
    let plan_node = serde_json::json!({
        "id": "n1",
        "actor_id": "player_1",
        "intent": {"type": "quest"},
        "depends_on": []
    });
    let state_updates: Vec<serde_json::Value> = match quest_json {
        Some(q) => {
            let mut v: Vec<serde_json::Value> = vec![serde_json::from_str(q).unwrap()];
            for r in extra_json {
                v.push(serde_json::from_str(r).unwrap());
            }
            v
        }
        None => vec![],
    };
    serde_json::json!({
        "protocol_version": 2,
        "type": "final_result",
        "request_id": request_id,
        "loop_flag": "loop_1",
        "base_revision": base_revision,
        "blocks": [{
            "id": "b1",
            "kind": "action",
            "text": "Ngươi ghi nhớ lời dặn của trưởng môn.",
            "reader_visibility": "player_scene",
            "known_by_entity_ids": ["player_1"]
        }],
        "action_result": {"status": "success", "summary": "Nhiệm vụ Sơn Môn tiến triển"},
        "plan": {"nodes": [plan_node], "goal": "Theo đuổi thử thách Sơn Môn"},
        "proposed_outcomes": {"elapsed_game_ms": 0, "nodes": [{"plan_node_id": "n1", "status": "success"}]},
        "state_updates": state_updates,
        "entities": [],
        "scene_updates": {},
        "memory_updates": {"facts": [], "claims": [], "beliefs": []},
        "cited_files": [],
        "simulation_receipt_id": null,
        "suggested_actions": []
    })
    .to_string()
}

/// Thưởng khi nộp khớp `QuestCatalog::tu_tien_default` (2 Hồi Linh Đan + 20 linh thạch).
const QUEST_REWARD_UPDATES: &[&str] = &[
    r#"{"type": "grant_item", "source_plan_node_id": "n1", "owner_id": "player_1", "item_definition_id": "item_hoi_linh_dan", "quantity": 2}"#,
];

fn quest_state_update(quest_id: &str, state: &str, step: u16) -> String {
    serde_json::json!({
        "type": "quest_progress",
        "source_plan_node_id": "n1",
        "quest_id": quest_id,
        "state": state,
        "step": step
    })
    .to_string()
}

#[tokio::test]
async fn quest_son_mon_chain_commits_progress_and_rewards_once() {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    drop(conn);

    let provider = Arc::new(MockAiProvider::new());
    let backend = Arc::new(DatabaseCoordinatorBackend::new(
        paths.clone(),
        provider.clone(),
    ));
    let _ = backend.load_save(save_id.clone()).await.unwrap();

    let quest_id = "quest_son_mon_thu_thach";
    // (câu lệnh, state/step kỳ vọng sau lượt)
    // Bước / trạng thái quest sau mỗi lượt (model đề xuất, verifier đối chiếu 1-1).
    let steps: Vec<(&str, &str, u16)> = vec![
        ("Nhận nhiệm vụ Thử thách Sơn Môn", "active", 1),
        ("Tiếp tục nhiệm vụ Sơn Môn", "active", 2),
        ("Tiếp tục nhiệm vụ Sơn Môn", "active", 3),
        ("Tiếp tục nhiệm vụ Sơn Môn", "active", 4),
        ("Tiếp tục nhiệm vụ Sơn Môn", "ready_to_turn_in", 4),
        ("Nộp nhiệm vụ Thử thách Sơn Môn", "completed", 4),
    ];
    let mut rev = base_rev.as_u64();
    for (i, (text, state, step)) in steps.iter().copied().enumerate() {
        let req = RequestId::new(format!("turn_quest_{:02}", i + 1)).unwrap();
        // Model đọc danh sách hiệu lực Rust sẽ ghi trong hint nên đề xuất đủ mục.
        let payload = quest_final_result(
            req.as_str(),
            rev,
            Some(&quest_state_update(quest_id, state, step)),
            if step == 4 && state == "completed" {
                QUEST_REWARD_UPDATES
            } else {
                &[]
            },
        );
        provider.push_ok_content(payload);
        let (evt_tx, _evt_rx) = std::sync::mpsc::channel();
        let progress = ProgressEmitter::new(
            evt_tx,
            Arc::new(TestUiWaker::default()),
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            save_id.clone(),
            req.clone(),
            i as u64 + 1,
        );
        let ctx = TurnExecutionContext {
            save_id: save_id.clone(),
            request_id: req,
            expected_base_revision: Revision::new(rev),
            text_original: text.to_string(),
            segments: vec![],
            request_kind: your_truyen::domain::action::RequestKind::Gameplay,
            plan_approval: None,
        };
        let outcome = backend
            .execute_turn(ctx, progress, CancellationToken::new())
            .await;
        let view = match outcome {
            TurnBackendOutcome::Committed(v) => v,
            other => panic!("lượt '{text}' phải commit, nhận {other:?}"),
        };
        rev = view.revision.as_u64();
        assert_eq!(
            rev,
            base_rev.as_u64() + i as u64 + 1,
            "revision sau lượt '{text}'"
        );
    }

    let check = open_save_connection(&db_path).unwrap();
    let snap = read_world_snapshot(&check, Revision::new(rev)).unwrap();
    let progress = snap
        .quest_progress(quest_id)
        .expect("quest có trong snapshot");
    assert_eq!(
        progress.state,
        your_truyen::domain::quest::QuestState::Completed
    );
    assert_eq!(
        snap.inventory
            .get(&your_truyen::domain::ids::ItemDefId::new("item_hoi_linh_dan").unwrap())
            .copied(),
        Some(2),
        "thưởng vật phẩm một lần"
    );
    assert_eq!(
        snap.wallet.get(your_truyen::domain::item::DEFAULT_CURRENCY),
        Some(&20),
        "thưởng tiền một lần"
    );
    // Revision trước vẫn giữ trạng thái cũ (snapshot bất biến theo revision).
    let prev = read_world_snapshot(&check, Revision::new(rev - 1)).unwrap();
    assert_ne!(
        prev.quest_progress(quest_id).map(|p| p.state),
        Some(your_truyen::domain::quest::QuestState::Completed)
    );
    assert!(
        !prev
            .inventory
            .contains_key(&your_truyen::domain::ids::ItemDefId::new("item_hoi_linh_dan").unwrap())
    );
}

// ---------------------------------------------------------------------------
// T35 / GL02 — đổi nhà cung cấp AI giữa chừng: tiến trình 10 lượt phải còn nguyên
// khi mở lại bản lưu bằng provider khác và chơi tiếp lượt 11.
// ---------------------------------------------------------------------------

/// Chạy một lượt Move qua backend thật, trả về revision sau khi commit.
async fn run_move_turn(
    backend: &DatabaseCoordinatorBackend,
    save_id: &SaveId,
    req_id: &str,
    base_rev: u64,
    to_loc: &str,
) -> Revision {
    let request_id = RequestId::new(req_id).unwrap();
    let ctx = TurnExecutionContext {
        save_id: save_id.clone(),
        request_id: request_id.clone(),
        expected_base_revision: Revision::new(base_rev),
        text_original: format!("Đi tới {to_loc}"),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let (evt_tx, _evt_rx) = std::sync::mpsc::channel();
    let waker = Arc::new(TestUiWaker::default());
    let progress = ProgressEmitter::new(
        evt_tx,
        waker,
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
        save_id.clone(),
        request_id,
        1,
    );

    let outcome = backend
        .execute_turn(ctx, progress, CancellationToken::new())
        .await;
    match outcome {
        TurnBackendOutcome::Committed(view) => view.revision,
        other => panic!("Lượt {req_id} phải commit, nhận {:?}", other),
    }
}

#[tokio::test]
async fn continue_after_provider_switch() {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    assert_eq!(base_rev.as_u64(), 1);
    drop(conn);

    // --- Provider A: 10 lượt đi lại giữa Sơn Môn và Ngoại Viện ---
    let provider_a = Arc::new(MockAiProvider::new());
    let backend_a = DatabaseCoordinatorBackend::new(paths.clone(), provider_a.clone());

    let mut expected_rev = 1u64;
    for turn in 1..=10u64 {
        let (from_loc, to_loc) = if turn % 2 == 1 {
            ("loc_sect_gate", "loc_outer_courtyard")
        } else {
            ("loc_outer_courtyard", "loc_sect_gate")
        };
        let req_id = format!("turn_switch_{turn:02}");
        provider_a.queue_m1_move_direct_from(&req_id, expected_rev, from_loc, to_loc);
        let rev = run_move_turn(&backend_a, &save_id, &req_id, expected_rev, to_loc).await;
        expected_rev += 1;
        assert_eq!(rev.as_u64(), expected_rev, "lượt {turn} phải tăng revision");
    }
    assert_eq!(expected_rev, 11);

    // Đóng "phiên" cũ: backend A và provider A bị drop hoàn toàn.
    drop(backend_a);
    drop(provider_a);

    // --- Provider B: mở lại bản lưu bằng provider khác, chơi tiếp lượt 11 ---
    let provider_b = Arc::new(MockAiProvider::new());
    let backend_b = DatabaseCoordinatorBackend::new(paths.clone(), provider_b.clone());

    let reloaded = backend_b.load_save(save_id.clone()).await.unwrap();
    assert_eq!(reloaded.revision.as_u64(), 11);
    assert_eq!(reloaded.recent_turns.len(), 10, "phải thấy đủ 10 lượt cũ");
    assert_eq!(reloaded.location_name, "Sơn Môn");

    provider_b.queue_m1_move_direct_from(
        "turn_switch_11",
        11,
        "loc_sect_gate",
        "loc_outer_courtyard",
    );
    let rev = run_move_turn(
        &backend_b,
        &save_id,
        "turn_switch_11",
        11,
        "loc_outer_courtyard",
    )
    .await;
    assert_eq!(rev.as_u64(), 12);

    // Provider B phải nhận được ngữ cảnh lịch sử, không phải lượt đầu tiên.
    let requests = provider_b.recorded_requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].messages.len() > 2,
        "lượt 11 phải mang theo lịch sử, nhận {} message",
        requests[0].messages.len()
    );

    // --- Kiểm chứng trạng thái bền vững trên đĩa ---
    let check = open_save_connection(&db_path).unwrap();
    assert_revision(&check, Revision::new(12));
    assert_player_location(
        &check,
        "player_1",
        &LocationId::new("loc_outer_courtyard").unwrap(),
    );

    let turn_counter: i64 = check
        .query_row("SELECT turn_counter FROM save_meta", [], |r| r.get(0))
        .unwrap();
    assert_eq!(turn_counter, 11, "turn_counter phải tiếp nối, không reset");

    let snap = read_world_snapshot(&check, Revision::new(12)).unwrap();
    let player = snap.get_character(&snap.player_character_id).unwrap();
    assert_eq!(player.location_id.as_str(), "loc_outer_courtyard");

    // Revision cũ vẫn bất biến: rev 11 là Sơn Môn, rev 12 mới sang Ngoại Viện.
    let prev = read_world_snapshot(&check, Revision::new(11)).unwrap();
    let prev_player = prev.get_character(&prev.player_character_id).unwrap();
    assert_eq!(prev_player.location_id.as_str(), "loc_sect_gate");
}

// ===========================================================================
// T38 — Bản lưu dài 1000 lượt: thời gian nạp, phân trang transcript, index.
// Kiểm chứng theo `.plan/01` (ngân sách hiệu năng) và `.plan/10` T38.
// ===========================================================================

use rusqlite::params as sql_params;

/// Số lượt dựng trong fixture T38.
const LONG_SAVE_TURNS: i64 = 1_000;

/// Ngân sách nạp màn hình đầu cho bản lưu 1000 lượt (`.plan/01`, mục hiệu năng):
/// "< 2 s trên SSD khi phân trang, không render toàn bộ lịch sử".
const LONG_SAVE_LOAD_BUDGET_MS: u128 = 2_000;

/// Dựng fixture bản lưu 1000 lượt bằng bulk-insert trong MỘT transaction.
///
/// Không chạy 1000 lượt LLM mock (sẽ mất hàng giờ); thay vào đó ghi thẳng các
/// bảng mà `read_world_snapshot` / `read_transcript_page` thật sự đọc, theo
/// đúng thứ tự thoả khoá ngoại: `requests` → `turn_commits` → `messages`
/// + `narrative_blocks` → `save_revisions` → `save_meta`.
fn build_long_save_fixture(db_path: &std::path::Path, turns: i64) {
    let mut conn = open_save_connection(db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let created_at = "2026-01-01T00:00:00Z";
    let tx = conn.transaction().unwrap();
    for turn in 1..=turns {
        let request_id = format!("turn_long_{turn:04}");

        tx.execute(
            "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind,
                 expected_base_revision, status, committed_revision, created_at)
             VALUES (?1, ?2, ?3, 'gameplay', ?4, 'committed', ?5, ?6);",
            sql_params![
                request_id,
                "save_m1_seed_001",
                vec![0u8; 32],
                turn,
                turn + 1,
                created_at
            ],
        )
        .unwrap();

        let receipt = serde_json::json!({
            "request_id": &request_id,
            "base_revision": turn,
            "new_revision": turn + 1,
            "elapsed_game_ms": 1_000,
            "action_result": {"status": "success", "summary": format!("Lượt {turn}")},
            "effects": [],
            "locked_plan_hash": serde_json::Value::Null,
            "rules_version": "rules_v1",
        });
        let patch = serde_json::json!({
            "effects": [],
            "elapsed_game_ms": 1_000,
            "system_blocks": [],
        });

        tx.execute(
            "INSERT INTO turn_commits (turn_id, revision_before, revision_after, request_id,
                 committed_at, canonical_receipt_json, canonical_patch_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
            sql_params![
                turn,
                turn,
                turn + 1,
                request_id,
                created_at,
                receipt.to_string(),
                patch.to_string()
            ],
        )
        .unwrap();

        // Hai message mỗi lượt (người chơi + người kể) ⇒ 2000 dòng ở lượt thứ 1000.
        tx.execute(
            "INSERT INTO messages (message_id, turn_id, role, content, created_at)
             VALUES (?1, ?2, 'player', ?3, ?4);",
            sql_params![
                format!("msg_{turn}_player"),
                turn,
                format!("Lượt {turn}: ta tiếp tục bước tới."),
                created_at
            ],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO messages (message_id, turn_id, role, content, created_at)
             VALUES (?1, ?2, 'narrator', ?3, ?4);",
            sql_params![
                format!("msg_{turn}_narrator"),
                turn,
                format!("Lượt {turn}: sương mù cuộn quanh sân."),
                created_at
            ],
        )
        .unwrap();

        tx.execute(
            "INSERT INTO narrative_blocks (block_id, turn_id, ordinal, kind, text,
                 reader_visibility, epistemic_status, known_by_entities_json)
             VALUES (?1, ?2, 0, 'scene', ?3, 'player_scene', 'fact', '[]');",
            sql_params![
                format!("{turn}_0"),
                turn,
                format!("Lượt {turn}: sương mù cuộn quanh sân.")
            ],
        )
        .unwrap();

        tx.execute(
            "INSERT INTO save_revisions (revision, committed_at, request_id, turn_id, summary)
             VALUES (?1, ?2, ?3, ?4, ?5);",
            sql_params![
                turn + 1,
                created_at,
                request_id,
                turn,
                format!("Lượt {turn}: ta tiếp tục bước tới.")
            ],
        )
        .unwrap();
    }

    tx.execute(
        "UPDATE save_meta SET revision = ?1, turn_counter = ?2, updated_at = ?3;",
        sql_params![turns + 1, turns, created_at],
    )
    .unwrap();
    tx.commit().unwrap();

    let violations: i64 = conn
        .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check;", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(violations, 0, "fixture 1000 lượt vi phạm khoá ngoại");
}

/// Dựng bản lưu 1000 lượt rồi đo thời gian nạp + chứng minh UI phân trang.
#[tokio::test]
async fn long_save_1000_turns_load_time_and_paging() {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    build_long_save_fixture(&db_path, LONG_SAVE_TURNS);
    let conn = open_save_connection(&db_path).unwrap();

    let revision: i64 = conn
        .query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(revision, LONG_SAVE_TURNS + 1);

    let message_rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM messages;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(message_rows, LONG_SAVE_TURNS * 2);

    // (1) Đo `read_world_snapshot` — đường đọc trạng thái thế giới của UI.
    let started = std::time::Instant::now();
    let snapshot = read_world_snapshot(&conn, Revision::new(revision as u64)).unwrap();
    let snapshot_elapsed = started.elapsed();

    assert_eq!(snapshot.turn_counter, LONG_SAVE_TURNS as u64);
    assert!(
        !snapshot.characters.is_empty(),
        "snapshot phải có nhân vật sau 1000 lượt"
    );

    // (2) Đo đường nạp màn hình đầu thật của UI (`DatabaseCoordinatorBackend::load_save`).
    let provider = Arc::new(MockAiProvider::new());
    let backend = Arc::new(DatabaseCoordinatorBackend::new(
        paths.clone(),
        provider.clone(),
    ));
    let started = std::time::Instant::now();
    let view_model = backend.load_save(save_id.clone()).await.unwrap();
    let load_save_elapsed = started.elapsed();
    assert_eq!(view_model.revision.as_u64(), revision as u64);

    // (3) Phân trang: mỗi lần gọi trả tối đa `TRANSCRIPT_PAGE_SIZE` lượt.
    let page1 = read_transcript_page(&conn, None, TRANSCRIPT_PAGE_SIZE).unwrap();
    assert_eq!(
        page1.len(),
        TRANSCRIPT_PAGE_SIZE,
        "trang đầu phải đúng {TRANSCRIPT_PAGE_SIZE} lượt, không nạp hết {LONG_SAVE_TURNS}"
    );
    let last_turn_id = page1.last().unwrap().turn_id;
    let page2 = read_transcript_page(&conn, Some(last_turn_id), TRANSCRIPT_PAGE_SIZE).unwrap();
    assert_eq!(page2.len(), TRANSCRIPT_PAGE_SIZE);
    assert!(
        page2.iter().all(|row| row.turn_id < last_turn_id),
        "trang 2 phải cũ hơn trang 1 (con trỏ turn_id giảm dần)"
    );

    let pages_needed = (LONG_SAVE_TURNS as usize).div_ceil(TRANSCRIPT_PAGE_SIZE);
    assert!(
        pages_needed > 1,
        "phải cần nhiều trang cho {LONG_SAVE_TURNS} lượt"
    );

    let db_bytes = fault_db_total_bytes(&db_path);

    // Không đo được RSS working set trên Windows ở đây: workspace không có
    // `windows-sys`/`GetProcessMemoryInfo` trong dev-dependencies. Thay bằng
    // dung lượng lưu trữ thật + số trang phải nạp (proxy cho "không tải hết").
    println!("=== T38 long_save 1000 turns ===");
    println!(
        "read_world_snapshot : {:?} (ngân sách {LONG_SAVE_LOAD_BUDGET_MS} ms)",
        snapshot_elapsed
    );
    println!("load_save (UI boot)  : {:?}", load_save_elapsed);
    println!("db+wal+shm bytes    : {db_bytes}");
    println!("messages rows       : {message_rows} (UI chỉ nạp {TRANSCRIPT_PAGE_SIZE} lượt/trang)");
    println!("pages needed        : {pages_needed} trang cho {LONG_SAVE_TURNS} lượt");
    println!("RSS                 : không đo (thiếu windows-sys trong dev-deps)");

    assert!(
        snapshot_elapsed.as_millis() < LONG_SAVE_LOAD_BUDGET_MS,
        "read_world_snapshot cho 1000 lượt mất {} ms, vượt ngân sách {} ms của .plan/01",
        snapshot_elapsed.as_millis(),
        LONG_SAVE_LOAD_BUDGET_MS
    );
    assert!(
        load_save_elapsed.as_millis() < LONG_SAVE_LOAD_BUDGET_MS,
        "load_save (màn hình đầu) cho 1000 lượt mất {} ms, vượt ngân sách {} ms của .plan/01",
        load_save_elapsed.as_millis(),
        LONG_SAVE_LOAD_BUDGET_MS
    );
}

/// Truy vấn phân trang transcript phải dùng index/rowid, không quét toàn bảng.
#[test]
fn long_save_indexes_cover_transcript_queries() {
    let temp_dir = tempdir().unwrap();
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = temp_dir
        .path()
        .join("saves")
        .join(save_id.as_str())
        .join("world.sqlite");
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    build_long_save_fixture(&db_path, LONG_SAVE_TURNS);
    let conn = open_save_connection(&db_path).unwrap();

    // Đúng câu SQL mà `snapshot_reader::read_transcript_page` dùng.
    let sql = "SELECT tc.turn_id, tc.revision_after, sr.summary
         FROM turn_commits tc
         LEFT JOIN save_revisions sr ON sr.revision = tc.revision_after
         WHERE tc.turn_id < ?1 ORDER BY tc.turn_id DESC LIMIT ?2;";

    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let plan: Vec<String> = stmt
        .query_map(sql_params![i64::MAX, TRANSCRIPT_PAGE_SIZE as i64], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    let joined = plan.join("\n");

    println!("=== EXPLAIN QUERY PLAN: read_transcript_page ===");
    for line in &plan {
        println!("{line}");
    }

    assert!(
        !joined.contains("SCAN messages"),
        "truy vấn transcript không được quét bảng messages. Kế hoạch:\n{joined}"
    );
    assert!(
        !joined.contains("SCAN tc") && !joined.contains("SCAN turn_commits"),
        "truy vấn transcript không được quét toàn bảng turn_commits. Kế hoạch:\n{joined}"
    );
    assert!(
        joined.contains("INTEGER PRIMARY KEY") || joined.contains("USING INDEX"),
        "phân trang phải dùng rowid/index. Kế hoạch:\n{joined}"
    );
    assert_eq!(
        plan.len(),
        2,
        "phân trang chỉ được mở đúng 2 nhánh (turn_commits + save_revisions). Kế hoạch:\n{joined}"
    );
}
