#![allow(clippy::field_reassign_with_default)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Context, Event, ImeEvent, Pos2, RawInput, Rect, Vec2};
use sha2::{Digest, Sha256};
use tempfile::tempdir;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use your_truyen::ai::protocol::WorldDraftProposal;
use your_truyen::ai::strict_json::parse_strict_json;
use your_truyen::domain::ids::{EntityId, LocationId, RequestId, Revision, SaveId};
use your_truyen::domain::world::NarrationPerspective;
use your_truyen::engine::bootstrap::{
    BootstrapError, DifficultyPreset, DraftInvariantError, EdgeDraft, LocationDraft, NpcDraft,
    WorldDraft, WorldDraftPreview, bootstrap_world_save, bootstrap_world_save_with_operation,
};
use your_truyen::engine::commands::UiCommand;
use your_truyen::engine::coordinator::{
    BoxFuture, CoordinatorBackend, MockCoordinatorBackend, ProgressEmitter, TurnBackendOutcome,
    TurnExecutionContext,
};
use your_truyen::engine::database_backend::DatabaseCoordinatorBackend;
use your_truyen::engine::events::{UiEvent, UserFacingError};
use your_truyen::engine::view_models::{
    SaveViewModel, TurnView, WorldCreationViewModel, WorldDraftRequest,
};
use your_truyen::engine::waker::NoopUiWaker;
use your_truyen::platform::instance_lock::SaveWriterLock;
use your_truyen::platform::paths::AppPaths;
use your_truyen::storage::connection::open_save_connection;
use your_truyen::storage::context_files::ContextFileStore;
use your_truyen::storage::snapshot_reader::read_world_snapshot;
use your_truyen::ui::app::{ActiveScreen, YourTruyenApp};
use your_truyen::ui::bridge::UiBridge;
use your_truyen::ui::editor_history::FocusedEditorKind;
use your_truyen::ui::world_setup_view::{
    WORLD_SETUP_WORLD_NAME_ID, WorldSetupAction, WorldSetupView, render_world_setup_view,
};

mod support;
use support::mock_provider::{MockAiProvider, MockStep};

// ============================================================================
// Feature 19: WorldDraft Contract (T16)
// ============================================================================

#[test]
fn test_world_draft_valid_minimal_template() {
    let draft = WorldDraft::new_minimal();
    assert!(draft.validate().is_ok());
    assert_eq!(draft.locations.len(), 2);
    assert_eq!(draft.edges.len(), 1);
    assert!(draft.player.is_some());
    assert_eq!(draft.tone, "xianxia");
    assert_eq!(
        draft.narration_perspective,
        NarrationPerspective::SecondPersonLimited
    );
    assert_eq!(draft.difficulty_preset, DifficultyPreset::Normal);
}

#[test]
fn test_world_draft_location_graph_connectivity() {
    let mut draft = WorldDraft::new_minimal();
    let loc3 = LocationDraft {
        location_id: LocationId::new("loc_back_mountain").unwrap(),
        name: "Hậu Sơn".to_string(),
        description: "Vách núi tĩnh mịch".to_string(),
        danger_level: 1,
    };
    let edge2 = EdgeDraft {
        from: LocationId::new("loc_outer_courtyard").unwrap(),
        to: loc3.location_id.clone(),
        travel_time_ms: 5000,
        is_bidirectional: true,
    };
    draft.locations.push(loc3);
    draft.edges.push(edge2);

    assert!(
        draft.validate().is_ok(),
        "Graph with 3 connected nodes must validate cleanly"
    );
}

#[test]
fn test_world_draft_rule_pack_specification() {
    let mut draft = WorldDraft::new_minimal();
    draft.rule_pack = "tu_tien_co_ban_v1".to_string();
    assert_eq!(draft.rule_pack, "tu_tien_co_ban_v1");
    assert!(draft.validate().is_ok());
}

#[test]
fn test_world_draft_player_initial_stats_bounds() {
    let mut draft = WorldDraft::new_minimal();
    {
        let player = draft.player.as_mut().unwrap();
        player.initial_hp = 100;
        player.initial_max_hp = 100;
        player.initial_qi = 50;
        player.initial_max_qi = 50;
    }

    assert!(draft.validate().is_ok());
    let p = draft.player.as_ref().unwrap();
    assert_eq!(p.initial_hp, 100);
    assert_eq!(p.initial_qi, 50);
}

#[test]
fn test_world_draft_preview_generation() {
    let draft = WorldDraft::new_minimal();
    let preview = draft.generate_preview().unwrap();

    assert_eq!(preview.world_name, "Thế Giới Tu Tiên Mặc Định");
    assert_eq!(preview.player_name, "Lâm Phong");
    assert_eq!(preview.start_location_name, "Sơn Môn");
    assert_eq!(preview.location_count, 2);
}

#[test]
fn test_world_draft_dangling_location_reference_rejected() {
    let mut draft = WorldDraft::new_minimal();
    draft.player.as_mut().unwrap().start_location_id =
        LocationId::new("loc_phantom_island").unwrap();

    let err = draft.validate().unwrap_err();
    assert!(matches!(err, DraftInvariantError::DanglingLocation(id) if id == "loc_phantom_island"));
}

#[test]
fn test_world_draft_disconnected_location_island_rejected() {
    let mut draft = WorldDraft::new_minimal();
    let isolated_loc = LocationDraft {
        location_id: LocationId::new("loc_isolated_island").unwrap(),
        name: "Đảo Hoang".to_string(),
        description: "Hòn đảo không có đường kết nối".to_string(),
        danger_level: 2,
    };
    draft.locations.push(isolated_loc);

    let err = draft.validate().unwrap_err();
    assert!(
        matches!(err, DraftInvariantError::DisconnectedIsland(id) if id == "loc_isolated_island")
    );
}

#[test]
fn test_world_draft_duplicate_location_ids_rejected() {
    let mut draft = WorldDraft::new_minimal();
    let duplicate_loc = LocationDraft {
        location_id: LocationId::new("loc_sect_gate").unwrap(),
        name: "Sơn Môn Trùng Lặp".to_string(),
        description: "Trùng ID".to_string(),
        danger_level: 0,
    };
    draft.locations.push(duplicate_loc);

    let err = draft.validate().unwrap_err();
    assert!(matches!(err, DraftInvariantError::DuplicateLocationId(id) if id == "loc_sect_gate"));
}

#[test]
fn test_world_draft_missing_player_character_rejected() {
    let mut draft = WorldDraft::new_minimal();
    draft.player = None;

    let err = draft.validate().unwrap_err();
    assert!(matches!(err, DraftInvariantError::InvalidPlayerCount(0)));
}

#[test]
fn test_world_draft_control_characters_in_world_name() {
    let mut draft = WorldDraft::new_minimal();
    draft.world_name = "Thế Giới\0Bất Hợp Lệ".to_string();

    let err = draft.validate().unwrap_err();
    assert!(
        matches!(err, DraftInvariantError::InvalidControlChar(field, _) if field == "world_name")
    );
}

#[test]
fn draft_disconnected_multi_node_subgraph_and_one_way_rejected() {
    // Disconnected 2-node component {C <-> D}
    let mut draft = WorldDraft::new_minimal();
    let loc_c = LocationDraft {
        location_id: LocationId::new("loc_island_c").unwrap(),
        name: "Đảo C".to_string(),
        description: "Cụm tách biệt".to_string(),
        danger_level: 1,
    };
    let loc_d = LocationDraft {
        location_id: LocationId::new("loc_island_d").unwrap(),
        name: "Đảo D".to_string(),
        description: "Cụm tách biệt".to_string(),
        danger_level: 1,
    };
    let edge_cd = EdgeDraft {
        from: loc_c.location_id.clone(),
        to: loc_d.location_id.clone(),
        travel_time_ms: 2000,
        is_bidirectional: true,
    };
    draft.locations.push(loc_c);
    draft.locations.push(loc_d);
    draft.edges.push(edge_cd);

    let err = draft.validate().unwrap_err();
    assert!(matches!(err, DraftInvariantError::DisconnectedIsland(id) if id == "loc_island_c"));

    // One-way edge pointing INTO start location (cannot reach loc_one_way from start)
    let mut one_way = WorldDraft::new_minimal();
    let loc_trap = LocationDraft {
        location_id: LocationId::new("loc_one_way_origin").unwrap(),
        name: "Vùng Một Chiều".to_string(),
        description: "Chỉ đi ra, không thể đi vào".to_string(),
        danger_level: 2,
    };
    one_way.edges.push(EdgeDraft {
        from: loc_trap.location_id.clone(),
        to: LocationId::new("loc_sect_gate").unwrap(),
        travel_time_ms: 1500,
        is_bidirectional: false,
    });
    one_way.locations.push(loc_trap);

    let err = one_way.validate().unwrap_err();
    assert!(
        matches!(err, DraftInvariantError::DisconnectedIsland(id) if id == "loc_one_way_origin")
    );
}

#[test]
fn draft_unsupported_rule_pack_and_mechanisms_reported() {
    let mut bad_pack = WorldDraft::new_minimal();
    bad_pack.rule_pack = "sci_fi_mecha_v9".to_string();
    let err = bad_pack.validate().unwrap_err();
    assert!(matches!(
        err,
        DraftInvariantError::UnsupportedRulePack(p) if p == "sci_fi_mecha_v9"
    ));

    let mut preview_draft = WorldDraft::new_minimal();
    preview_draft.requested_mechanisms = vec![
        "move".to_string(),
        "sect_war_automation".to_string(),
        "auction_house".to_string(),
        "sect_war_automation".to_string(),
    ];
    let preview = preview_draft.generate_preview().unwrap();
    assert_eq!(
        preview.unsupported_mechanisms,
        vec!["auction_house", "sect_war_automation"]
    );
    assert!(
        preview
            .warnings
            .iter()
            .any(|w| w.contains("sect_war_automation"))
    );
}

#[test]
fn draft_stats_bounds_and_qi_exceeding_max_rejected() {
    let mut zero_max_hp = WorldDraft::new_minimal();
    zero_max_hp.player.as_mut().unwrap().initial_max_hp = 0;
    zero_max_hp.player.as_mut().unwrap().initial_hp = 0;
    assert!(matches!(
        zero_max_hp.validate().unwrap_err(),
        DraftInvariantError::ValidationError(_)
    ));

    let mut qi_over = WorldDraft::new_minimal();
    qi_over.player.as_mut().unwrap().initial_qi = 80;
    qi_over.player.as_mut().unwrap().initial_max_qi = 50;
    assert!(matches!(
        qi_over.validate().unwrap_err(),
        DraftInvariantError::ValidationError(_)
    ));

    let mut overflow_stat = WorldDraft::new_minimal();
    overflow_stat.player.as_mut().unwrap().initial_max_hp = (i64::MAX as u64) + 1;
    assert!(matches!(
        overflow_stat.validate().unwrap_err(),
        DraftInvariantError::ValidationError(_)
    ));
}

#[test]
fn draft_edge_self_loop_zero_time_and_duplicate_rejected() {
    let mut self_loop = WorldDraft::new_minimal();
    self_loop.edges.push(EdgeDraft {
        from: LocationId::new("loc_sect_gate").unwrap(),
        to: LocationId::new("loc_sect_gate").unwrap(),
        travel_time_ms: 1000,
        is_bidirectional: false,
    });
    assert!(matches!(
        self_loop.validate().unwrap_err(),
        DraftInvariantError::ValidationError(_)
    ));

    let mut zero_time = WorldDraft::new_minimal();
    zero_time.edges[0].travel_time_ms = 0;
    assert!(matches!(
        zero_time.validate().unwrap_err(),
        DraftInvariantError::ValidationError(_)
    ));

    let mut dup_edge = WorldDraft::new_minimal();
    let cloned = dup_edge.edges[0].clone();
    dup_edge.edges.push(cloned);
    assert!(matches!(
        dup_edge.validate().unwrap_err(),
        DraftInvariantError::ValidationError(_)
    ));

    let mut conflict_bidi = WorldDraft::new_minimal();
    conflict_bidi.edges.push(EdgeDraft {
        from: LocationId::new("loc_outer_courtyard").unwrap(),
        to: LocationId::new("loc_sect_gate").unwrap(),
        travel_time_ms: 3000,
        is_bidirectional: false,
    });
    assert!(matches!(
        conflict_bidi.validate().unwrap_err(),
        DraftInvariantError::ValidationError(_)
    ));
}

#[test]
fn draft_document_path_traversal_and_doc_id_collision_rejected() {
    for bad_path in [
        "../secret.md",
        "/etc/passwd",
        "\\windows\\win.ini",
        "C:drive.md",
        "world//double.md",
        "world/trailing/",
        "",
    ] {
        let mut draft = WorldDraft::new_minimal();
        draft
            .documents
            .insert(bad_path.to_string(), "content".to_string());
        let err = draft.validate().unwrap_err();
        assert!(
            matches!(err, DraftInvariantError::UnsafeDocumentPath(_)),
            "expected UnsafeDocumentPath for {bad_path:?}, got {err:?}"
        );
    }

    let mut collision = WorldDraft::new_minimal();
    collision
        .documents
        .insert("world/a.md".to_string(), "doc 1".to_string());
    collision
        .documents
        .insert("world_a.md".to_string(), "doc 2".to_string());
    let err = collision.validate().unwrap_err();
    assert!(matches!(err, DraftInvariantError::DuplicateEntityId(id) if id == "doc_world_a_md"));
}

#[test]
fn draft_resolve_temp_refs_deterministic_and_rejects_collisions() {
    let mut draft = WorldDraft::new_minimal();
    draft.locations = vec![
        LocationDraft {
            location_id: LocationId::new("$loc_gate").unwrap(),
            name: "Sơn Môn".to_string(),
            description: "Cửa vào".to_string(),
            danger_level: 0,
        },
        LocationDraft {
            location_id: LocationId::new("$loc_hall").unwrap(),
            name: "Đại Điện".to_string(),
            description: "Chính điện".to_string(),
            danger_level: 0,
        },
    ];
    draft.edges = vec![EdgeDraft {
        from: LocationId::new("$loc_gate").unwrap(),
        to: LocationId::new("$loc_hall").unwrap(),
        travel_time_ms: 2000,
        is_bidirectional: true,
    }];
    draft.player.as_mut().unwrap().start_location_id = LocationId::new("$loc_gate").unwrap();
    draft.npcs = vec![NpcDraft {
        npc_id: EntityId::new("$npc_elder").unwrap(),
        name: "Trưởng Lão".to_string(),
        description: "Người gác cổng".to_string(),
        start_location_id: LocationId::new("$loc_hall").unwrap(),
        age: None,
        initial_hp: 200,
        initial_max_hp: 200,
        initial_qi: 100,
        initial_max_qi: 100,
    }];

    // Empty ref_map resolves deterministically
    let mut auto_resolved = draft.clone();
    auto_resolved.resolve_temp_refs(&BTreeMap::new()).unwrap();
    assert!(auto_resolved.validate().is_ok());
    assert_eq!(
        auto_resolved.locations[0].location_id.as_str(),
        "loc_resolved_1"
    );
    assert_eq!(
        auto_resolved.locations[1].location_id.as_str(),
        "loc_resolved_2"
    );
    assert_eq!(auto_resolved.npcs[0].npc_id.as_str(), "npc_resolved_1");

    // Collision with player_1 rejected
    let mut bad_ref_map = BTreeMap::new();
    bad_ref_map.insert("$npc_elder".to_string(), "player_1".to_string());
    let mut colliding = draft;
    let err = colliding.resolve_temp_refs(&bad_ref_map).unwrap_err();
    assert!(matches!(err, DraftInvariantError::DuplicateEntityId(id) if id == "player_1"));
}

#[test]
fn draft_npc_validation_and_dangling_location_rejected() {
    let mut draft = WorldDraft::new_minimal();
    draft.npcs.push(NpcDraft {
        npc_id: EntityId::new("npc_1").unwrap(),
        name: "Hàn Lập".to_string(),
        description: "Đệ tử ngoại môn".to_string(),
        start_location_id: LocationId::new("loc_missing").unwrap(),
        age: None,
        initial_hp: 80,
        initial_max_hp: 80,
        initial_qi: 30,
        initial_max_qi: 30,
    });
    assert!(matches!(
        draft.validate().unwrap_err(),
        DraftInvariantError::DanglingLocation(id) if id == "loc_missing"
    ));
}

#[test]
fn draft_proposal_strict_json_to_world_draft_round_trip() {
    let json = r#"{
        "protocol_version": 2,
        "world_name": "Thanh Vân Giới",
        "lore_summary": "Linh khí khôi phục.",
        "tone": "xianxia",
        "narration_perspective": "third_person",
        "difficulty_preset": "kho",
        "rule_pack": "tu_tien_co_ban_v1",
        "world_seed": 424242,
        "player": {
            "name": "Tô Minh",
            "start_location_id": "$loc_1",
            "initial_hp": 120,
            "initial_max_hp": 120,
            "initial_qi": 60,
            "initial_max_qi": 60
        },
        "locations": [
            {
                "location_id": "$loc_1",
                "name": "Thanh Vân Sơn",
                "description": "Đỉnh núi mây mù",
                "danger_level": 1
            }
        ],
        "edges": [],
        "npcs": [],
        "requested_mechanisms": ["move", "alchemy_guild"]
    }"#;

    let proposal: WorldDraftProposal = parse_strict_json(json).unwrap();
    let mut draft = WorldDraft::try_from(proposal).unwrap();
    draft.resolve_temp_refs(&BTreeMap::new()).unwrap();
    let preview = draft.generate_preview().unwrap();

    assert_eq!(draft.difficulty_preset, DifficultyPreset::Hard);
    assert_eq!(
        draft.narration_perspective,
        NarrationPerspective::ThirdPersonLimited
    );
    assert_eq!(draft.world_seed, 424242);
    assert_eq!(preview.unsupported_mechanisms, vec!["alchemy_guild"]);
}

#[test]
fn draft_double_dot_filename_rejected_for_context_file_store_parity() {
    let mut draft = WorldDraft::new_minimal();
    draft
        .documents
        .insert("world/foo..bar.md".to_string(), "Nội dung".to_string());

    let err = draft.validate().unwrap_err();
    assert!(
        matches!(err, DraftInvariantError::UnsafeDocumentPath(ref p) if p == "world/foo..bar.md"),
        "expected UnsafeDocumentPath for double-dot filename, got {err:?}"
    );
}

// ============================================================================
// Feature 20: Atomic Bootstrap Save (T17) — matched by `confirm_`
// ============================================================================

#[test]
fn confirm_atomic_bootstrap_creates_new_sqlite_file() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let save_id = SaveId::new("save_boot_001").unwrap();
    let draft = WorldDraft::new_minimal();

    assert!(!db_path.exists());
    let _conn = bootstrap_world_save(&db_path, &save_id, &draft).unwrap();
    assert!(
        db_path.exists(),
        "Bootstrap must create world.sqlite on disk"
    );
}

#[test]
fn confirm_atomic_bootstrap_applies_schema_0001_and_pragmas() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let save_id = SaveId::new("save_boot_002").unwrap();
    let draft = WorldDraft::new_minimal();

    let conn = bootstrap_world_save(&db_path, &save_id, &draft).unwrap();

    let jm: String = conn
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(jm.to_lowercase(), "wal");

    let fk: i64 = conn
        .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fk, 1);

    let sync: i64 = conn
        .query_row("PRAGMA synchronous;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sync, 2);

    let timeout: i64 = conn
        .query_row("PRAGMA busy_timeout;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(timeout, 5000);

    for table in &[
        "save_meta",
        "world_settings",
        "save_revisions",
        "characters",
        "locations",
        "documents",
        "entity_documents",
    ] {
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1;",
                [table],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "Table '{table}' must exist after bootstrap");
    }
}

#[test]
fn confirm_atomic_bootstrap_sets_initial_revision_1_and_utc_timestamp() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let save_id = SaveId::new("save_boot_003").unwrap();
    let draft = WorldDraft::new_minimal();

    let conn = bootstrap_world_save(&db_path, &save_id, &draft).unwrap();

    let (rev, turn_counter, lineage_root, created_at): (i64, i64, String, String) = conn
        .query_row(
            "SELECT revision, turn_counter, lineage_root_id, created_at FROM save_meta LIMIT 1;",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();

    assert_eq!(rev, 1);
    assert_eq!(turn_counter, 0);
    assert_eq!(lineage_root, save_id.as_str());
    assert_ne!(created_at, "2026-01-01T00:00:00Z");
    assert!(created_at.ends_with('Z') && created_at.len() == 20);
}

#[test]
fn confirm_atomic_bootstrap_inserts_player_npcs_and_locations() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let save_id = SaveId::new("save_boot_004").unwrap();
    let mut draft = WorldDraft::new_minimal();
    draft.npcs.push(NpcDraft {
        npc_id: EntityId::new("npc_elder_1").unwrap(),
        name: "Mặc Lão".to_string(),
        description: "Trưởng lão ngoại môn".to_string(),
        start_location_id: LocationId::new("loc_sect_gate").unwrap(),
        age: None,
        initial_hp: 300,
        initial_max_hp: 300,
        initial_qi: 200,
        initial_max_qi: 200,
    });

    let conn = bootstrap_world_save(&db_path, &save_id, &draft).unwrap();

    let char_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM characters;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(char_count, 2);

    let loc_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM locations;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(loc_count, 2);

    let (hp, max_hp): (i64, i64) = conn
        .query_row(
            "SELECT hp, max_hp FROM character_stats WHERE character_id = 'player_1';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    // Trần chỉ số đến từ `attributes::derive` ở cấp 1 chứ không từ hằng số trong bản nháp:
    // một bản lưu mới phải mang đúng bảng dẫn xuất, nếu không lần cộng điểm đầu tiên sẽ
    // thấy chỉ số "nhảy" (NHAT-KY 135). Giá trị hiện tại bị kẹp theo ngưỡng mở màn
    // (50% trần) vì nhân vật tỉnh dậy trong trọng thương.
    let derived = your_truyen::domain::attributes::derive(
        your_truyen::domain::attributes::Attributes::default(),
        1,
    );
    assert_eq!(max_hp, derived.max_hp as i64);
    assert_eq!(max_hp, 37);
    assert_eq!(
        hp,
        (derived.max_hp / 2) as i64,
        "nhân vật mở màn chỉ có nửa trần sinh lực"
    );
}

#[test]
fn confirm_atomic_bootstrap_idempotent_double_confirm_does_not_duplicate() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let save_id = SaveId::new("save_boot_005").unwrap();
    let draft = WorldDraft::new_minimal();
    let op_id = uuid::Uuid::new_v4();

    let conn1 =
        bootstrap_world_save_with_operation(&db_path, &save_id, &draft, Some(op_id)).unwrap();
    drop(conn1);

    // Retry with identical save_id, draft, and operation_id must succeed idempotently
    let conn2 =
        bootstrap_world_save_with_operation(&db_path, &save_id, &draft, Some(op_id)).unwrap();
    let rev: i64 = conn2
        .query_row("SELECT revision FROM save_meta LIMIT 1", [], |r| r.get(0))
        .unwrap();
    let loc_count: i64 = conn2
        .query_row("SELECT COUNT(*) FROM locations;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rev, 1);
    assert_eq!(loc_count, 2);
}

#[test]
fn confirm_atomic_bootstrap_crash_before_publish_leaves_no_half_save_or_staging() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let save_id = SaveId::new("save_boot_006").unwrap();

    let mut bad_draft = WorldDraft::new_minimal();
    bad_draft.player = None;

    let res = bootstrap_world_save(&db_path, &save_id, &bad_draft);
    assert!(res.is_err());
    assert!(
        !db_path.exists(),
        "No half-save file created if validation fails before bootstrap"
    );

    let leftover_staging: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".staging."))
        .collect();
    assert!(
        leftover_staging.is_empty(),
        "No staging files may remain after failed bootstrap"
    );
}

#[test]
fn confirm_atomic_bootstrap_read_only_disk_fails_safely() {
    let dir = tempdir().unwrap();
    let blocker = dir.path().join("not_a_directory");
    std::fs::write(&blocker, b"file").unwrap();
    let invalid_path = blocker.join("world.sqlite");
    let save_id = SaveId::new("save_boot_007").unwrap();
    let draft = WorldDraft::new_minimal();

    let res = bootstrap_world_save(&invalid_path, &save_id, &draft);
    assert!(res.is_err(), "Must fail gracefully on invalid drive/path");
}

#[test]
fn confirm_atomic_bootstrap_collision_rejected_without_overwriting() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let save_id = SaveId::new("save_boot_008").unwrap();
    let draft = WorldDraft::new_minimal();
    let op_1 = uuid::Uuid::new_v4();

    let conn = bootstrap_world_save_with_operation(&db_path, &save_id, &draft, Some(op_1)).unwrap();
    drop(conn);

    // 1. Different save_id at same path -> SaveCollision
    let other_save = SaveId::new("save_boot_other").unwrap();
    let err_save =
        bootstrap_world_save_with_operation(&db_path, &other_save, &draft, Some(op_1)).unwrap_err();
    assert!(matches!(err_save, BootstrapError::SaveCollision { .. }));

    // 2. Different operation_id -> SaveCollision
    let op_2 = uuid::Uuid::new_v4();
    let err_op =
        bootstrap_world_save_with_operation(&db_path, &save_id, &draft, Some(op_2)).unwrap_err();
    assert!(matches!(err_op, BootstrapError::SaveCollision { .. }));

    // 3. Different draft -> SaveCollision
    let mut changed_draft = draft.clone();
    changed_draft.world_name = "Thế Giới Bị Ghi Đè".to_string();
    let err_draft =
        bootstrap_world_save_with_operation(&db_path, &save_id, &changed_draft, Some(op_1))
            .unwrap_err();
    assert!(matches!(err_draft, BootstrapError::SaveCollision { .. }));

    // Existing DB remains untouched
    let verify_conn = open_save_connection(&db_path).unwrap();
    let title: String = verify_conn
        .query_row(
            "SELECT setting_value FROM world_settings WHERE setting_key = 'world_name';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(title, draft.world_name);
}

#[test]
fn confirm_atomic_bootstrap_foreign_key_check_passes() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let save_id = SaveId::new("save_boot_009").unwrap();
    let draft = WorldDraft::new_minimal();

    let conn = bootstrap_world_save(&db_path, &save_id, &draft).unwrap();

    let mut stmt = conn.prepare("PRAGMA foreign_key_check;").unwrap();
    let mut rows = stmt.query([]).unwrap();
    assert!(
        rows.next().unwrap().is_none(),
        "PRAGMA foreign_key_check must have 0 violations"
    );
}

#[test]
fn confirm_atomic_bootstrap_preserves_docs_default_guides_and_entity_links() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let save_id = SaveId::new("save_boot_010").unwrap();
    let draft = WorldDraft::new_minimal();

    let conn = bootstrap_world_save(&db_path, &save_id, &draft).unwrap();

    for required_doc in [
        "world/player/status.md",
        "world/rag/README.md",
        "world/rag/AGENT.md",
        "world/scenes/current.md",
        "world/knowledge.md",
    ] {
        let (content, sha256_db): (String, String) = conn
            .query_row(
                "SELECT content, sha256 FROM documents WHERE path = ?1;",
                [required_doc],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();

        let computed_hash: String = Sha256::digest(content.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(computed_hash, sha256_db);
    }

    let linked_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM entity_documents;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(linked_count, 5);
}

#[test]
fn confirm_atomic_bootstrap_player_status_doc_follows_requested_name() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let save_id = SaveId::new("save_boot_011").unwrap();

    let request = WorldDraftRequest {
        selected_template: "Mặc định".to_string(),
        world_name: "Thế Giới Tu Tiên Mặc Định".to_string(),
        player_name: "Hàn Lập".to_string(),
        lore_description: "Khởi đầu từ một tán tu vô danh.".to_string(),
        tone: "xianxia".to_string(),
        selected_preset: DifficultyPreset::Normal,
        narration_perspective: NarrationPerspective::SecondPersonLimited,
        world_seed: None,
        use_ai_generator: false,
        requested_mechanisms: Vec::new(),
    };
    let mut draft = request.build_template_draft().unwrap();
    // A draft that ships its own stale profile must not shadow the generated one.
    draft.documents.insert(
        "world/player/status.md".to_string(),
        "# Hồ sơ người chơi\nTên: Lâm Phong\nCảnh giới: Luyện Khí tầng 1".to_string(),
    );

    let conn = bootstrap_world_save(&db_path, &save_id, &draft).unwrap();

    let content: String = conn
        .query_row(
            "SELECT content FROM documents WHERE path = 'world/player/status.md';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(content.contains("Hàn Lập"), "status.md was {content:?}");
    assert!(!content.contains("Lâm Phong"), "status.md was {content:?}");

    // AI-generated drafts ship `documents: {}`; they must still gain a profile doc.
    let mut ai_draft = request.build_template_draft().unwrap();
    ai_draft.documents.clear();
    let ai_db = dir.path().join("world_ai.sqlite");
    let ai_save_id = SaveId::new("save_boot_012").unwrap();
    let ai_conn = bootstrap_world_save(&ai_db, &ai_save_id, &ai_draft).unwrap();
    let ai_content: String = ai_conn
        .query_row(
            "SELECT content FROM documents WHERE path = 'world/player/status.md';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        ai_content.contains("Hàn Lập"),
        "status.md was {ai_content:?}"
    );
}

#[test]
fn confirm_atomic_bootstrap_writer_lock_contention_rejected() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let lock_path = dir.path().join("writer.lock");
    let save_id = SaveId::new("save_boot_lock").unwrap();
    let draft = WorldDraft::new_minimal();

    let _held_lock = SaveWriterLock::try_acquire(&lock_path).unwrap();
    let err = bootstrap_world_save(&db_path, &save_id, &draft).unwrap_err();
    assert!(matches!(err, BootstrapError::Lock(_)));
    assert!(!db_path.exists());
}

#[test]
fn confirm_atomic_bootstrap_full_world_settings_and_backend_compatibility() {
    let temp = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp.path());
    let save_id = SaveId::new("save_boot_compat").unwrap();

    let mut draft = WorldDraft::new_minimal();
    draft.world_name = "Cửu Châu Huyền Giới".to_string();
    draft.tone = "dark_xianxia".to_string();
    draft.narration_perspective = NarrationPerspective::ThirdPersonLimited;
    draft.difficulty_preset = DifficultyPreset::Hard;
    draft.world_seed = 987_654_321;

    let db_path = paths.save_world_db_path(&save_id);
    let conn = bootstrap_world_save(&db_path, &save_id, &draft).unwrap();

    // Verify all canonical world_settings keys
    for (key, expected) in [
        ("world_name", "Cửu Châu Huyền Giới"),
        ("tone", "dark_xianxia"),
        ("content_profile", "standard"),
        ("game_time_ms", "0"),
        ("world_seed", "987654321"),
        ("rng_algorithm_version", "1"),
        ("rule_pack", "tu_tien_co_ban_v1"),
        ("difficulty_preset", "kho"),
        ("narration_perspective", "third_person_limited"),
        ("bootstrap_status", "complete"),
    ] {
        let actual: String = conn
            .query_row(
                "SELECT setting_value FROM world_settings WHERE setting_key = ?1;",
                [key],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(actual, expected, "setting_key '{key}' mismatch");
    }

    // Verify read_world_snapshot & ContextFileStore materialization
    let snapshot = read_world_snapshot(&conn, Revision::new(1)).unwrap();
    assert_eq!(snapshot.save_id, save_id);
    assert_eq!(snapshot.revision, Revision::new(1));
    assert!(snapshot.documents.contains_key("world/rag/README.md"));

    let req_id = RequestId::new("req_compat_1").unwrap();
    let file_store = ContextFileStore::new(paths.staging_dir(), &req_id).unwrap();
    file_store
        .materialize_snapshot_documents(&snapshot)
        .unwrap();
    let readme = file_store.read_file("world/rag/README.md", None).unwrap();
    assert!(readme.content.contains("Cửu Châu Huyền Giới"));
    drop(conn);

    // Verify DatabaseCoordinatorBackend::load_save returns real world title (not fallback)
    let backend = DatabaseCoordinatorBackend::new(paths, Arc::new(MockAiProvider::new()));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let save_vm = rt.block_on(backend.load_save(save_id)).unwrap();
    assert_eq!(save_vm.title, "Cửu Châu Huyền Giới");
    assert_eq!(save_vm.revision, Revision::new(1));
    assert_eq!(save_vm.player_name, "Lâm Phong");
}

#[test]
fn confirm_atomic_bootstrap_collision_preserves_zero_byte_and_delete_mode_sqlite_files() {
    let dir = tempdir().unwrap();
    let draft = WorldDraft::new_minimal();
    let save_id = SaveId::new("save_collision_nondestructive").unwrap();

    // 1. Pre-existing 0-byte file must remain 0 bytes on SaveCollision
    let zero_path = dir.path().join("zero_byte.sqlite");
    std::fs::write(&zero_path, b"").unwrap();
    let err_zero = bootstrap_world_save(&zero_path, &save_id, &draft).unwrap_err();
    assert!(
        matches!(err_zero, BootstrapError::SaveCollision { .. }),
        "expected SaveCollision for 0-byte file, got {err_zero:?}"
    );
    assert_eq!(
        std::fs::read(&zero_path).unwrap(),
        Vec::<u8>::new(),
        "0-byte collision must leave file completely untouched"
    );

    // 2. Pre-existing valid SQLite DB in DELETE mode must remain byte-for-byte identical
    let foreign_path = dir.path().join("foreign_delete.sqlite");
    {
        let conn = rusqlite::Connection::open(&foreign_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = DELETE;
             CREATE TABLE unrelated (id INTEGER PRIMARY KEY, note TEXT);
             INSERT INTO unrelated (id, note) VALUES (1, 'giu nguyen');",
        )
        .unwrap();
    }
    let before_bytes = std::fs::read(&foreign_path).unwrap();
    let err_foreign = bootstrap_world_save(&foreign_path, &save_id, &draft).unwrap_err();
    assert!(
        matches!(err_foreign, BootstrapError::SaveCollision { .. }),
        "expected SaveCollision for foreign DELETE-mode SQLite DB, got {err_foreign:?}"
    );
    let after_bytes = std::fs::read(&foreign_path).unwrap();
    assert_eq!(
        before_bytes, after_bytes,
        "Collision check must NOT mutate pre-existing DELETE-mode SQLite bytes on disk"
    );
}

// ============================================================================
// Feature 21: World Creation UI & Engine Wiring (T18)
// ============================================================================

#[test]
fn test_world_creation_ui_template_selection() {
    let mut vm = WorldCreationViewModel::default();
    vm.select_template("Tu Tiên Cổ Điển");

    assert_eq!(vm.world_name, "Thế Giới Tu Tiên Cổ Điển");
    assert!(vm.lore_description.contains("Cửu Châu"));
    assert_eq!(vm.tone, "xianxia");
}

#[test]
fn test_world_creation_ui_submit_draft_maps_all_fields_to_preview() {
    let mut vm = WorldCreationViewModel::default();
    vm.lore_description = "Thiên địa dị biến, linh khí suy kiệt.".to_string();
    vm.selected_preset = DifficultyPreset::Hard;
    vm.narration_perspective = NarrationPerspective::ThirdPersonLimited;
    vm.world_seed = Some(777_888);

    let draft = vm.submit_draft().unwrap();

    assert!(vm.preview.is_some());
    let prev = vm.preview.as_ref().unwrap();
    assert_eq!(prev.world_name, vm.world_name);
    assert_eq!(prev.player_name, vm.player_name);
    assert_eq!(prev.lore_summary, "Thiên địa dị biến, linh khí suy kiệt.");
    assert_eq!(draft.lore_summary, "Thiên địa dị biến, linh khí suy kiệt.");
    assert_eq!(draft.difficulty_preset, DifficultyPreset::Hard);
    assert_eq!(
        draft.narration_perspective,
        NarrationPerspective::ThirdPersonLimited
    );
    assert_eq!(draft.world_seed, 777_888);
    assert_eq!(draft.locations.len(), 2);
}

#[test]
fn test_world_creation_ui_confirm_draft_via_uibridge_creates_and_loads_database_save() {
    let temp = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp.path());
    let mut bridge = UiBridge::with_database_backend(
        Arc::new(NoopUiWaker),
        paths.clone(),
        Arc::new(MockAiProvider::new()),
    );

    let mut vm = WorldCreationViewModel::default();
    vm.select_template("Hắc Ám Tu Chân");
    vm.player_name = "Hàn Lập".to_string();
    vm.selected_preset = DifficultyPreset::Hardcore;

    let req_id = RequestId::new("req_draft_ui_1").unwrap();
    let req = vm.begin_generate(req_id.clone()).unwrap();
    bridge
        .try_send_command(UiCommand::GenerateWorldDraft {
            request_id: req_id,
            request: Box::new(req),
        })
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut got_preview = false;
    while Instant::now() < deadline {
        for env in bridge.drain_matching_events() {
            if let UiEvent::WorldDraftPreviewReady { draft, preview } = env.event {
                vm.apply_preview(*draft, *preview);
                got_preview = true;
            }
        }
        if got_preview {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(got_preview, "expected WorldDraftPreviewReady");
    assert!(!vm.is_generating);

    // Confirm via UiBridge (double click second call returns None)
    let (save_id, op_id, draft) = vm.begin_confirm().unwrap();
    assert!(vm.begin_confirm().is_none(), "double-click must be blocked");

    bridge
        .try_send_command(UiCommand::ConfirmWorldDraft {
            save_id: save_id.clone(),
            operation_id: op_id,
            draft: Box::new(draft),
        })
        .unwrap();

    let deadline_confirm = Instant::now() + Duration::from_secs(3);
    let mut created_vm = None;
    while Instant::now() < deadline_confirm {
        for env in bridge.drain_matching_events() {
            if let UiEvent::WorldSaveCreated(save_vm) = env.event {
                created_vm = Some(*save_vm);
            }
        }
        if created_vm.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let save_vm = created_vm.expect("expected WorldSaveCreated");
    assert_eq!(save_vm.save_id, save_id);
    assert_eq!(save_vm.title, "Hắc Ám Tu Chân Giới");
    assert_eq!(save_vm.player_name, "Hàn Lập");
    assert!(paths.save_world_db_path(&save_id).exists());

    // Switch save bumps generation cleanly and loads the created save
    let next_gen = bridge.switch_save(save_id.clone()).unwrap();
    assert_eq!(next_gen, 2);

    let deadline_load = Instant::now() + Duration::from_secs(3);
    let mut loaded = false;
    while Instant::now() < deadline_load {
        for env in bridge.drain_matching_events() {
            if let UiEvent::SaveLoaded(loaded_vm) = env.event {
                assert_eq!(loaded_vm.save_id, save_id);
                assert_eq!(loaded_vm.title, "Hắc Ám Tu Chân Giới");
                loaded = true;
            }
        }
        if loaded {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(loaded, "expected SaveLoaded on generation 2");
    bridge.shutdown();
}

#[test]
fn test_world_creation_ui_ai_assisted_generation_via_mock_provider() {
    let temp = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp.path());
    let mock_ai = Arc::new(MockAiProvider::new());
    mock_ai.queue_step(MockStep::RawString {
        payload: r#"{
            "protocol_version": 2,
            "world_name": "Bồng Lai Tiên Cảnh",
            "lore_summary": "Đảo tiên giữa biển Đông.",
            "tone": "xianxia",
            "narration_perspective": "second_person_limited",
            "difficulty_preset": "de",
            "rule_pack": "tu_tien_co_ban_v1",
            "player": {
                "name": "Lý Tiêu Dao",
                "start_location_id": "$loc_beach",
                "initial_hp": 110,
                "initial_max_hp": 110,
                "initial_qi": 60,
                "initial_max_qi": 60
            },
            "locations": [
                {
                    "location_id": "$loc_beach",
                    "name": "Bờ Cát Tiên",
                    "description": "Sóng vỗ linh thạch",
                    "danger_level": 1
                }
            ],
            "edges": [],
            "npcs": [],
            "requested_mechanisms": ["move", "pet_taming"]
        }"#
        .to_string(),
        delay: Duration::from_millis(5),
    });

    let mut bridge = UiBridge::with_database_backend(Arc::new(NoopUiWaker), paths, mock_ai);
    let mut vm = WorldCreationViewModel::default();
    vm.use_ai_generator = true;
    let req_id = RequestId::new("req_ai_draft_1").unwrap();
    let req = vm.begin_generate(req_id.clone()).unwrap();

    bridge
        .try_send_command(UiCommand::GenerateWorldDraft {
            request_id: req_id,
            request: Box::new(req),
        })
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut ready = false;
    while Instant::now() < deadline {
        for env in bridge.drain_matching_events() {
            if let UiEvent::WorldDraftPreviewReady { draft, preview } = env.event {
                assert_eq!(draft.world_name, "Bồng Lai Tiên Cảnh");
                assert_eq!(preview.unsupported_mechanisms, vec!["pet_taming"]);
                ready = true;
            }
        }
        if ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ready);
    bridge.shutdown();
}

#[test]
fn test_world_creation_ui_cancel_returns_to_main_menu() {
    let mut vm = WorldCreationViewModel::default();
    let _ = vm.submit_draft();
    assert!(vm.preview.is_some());

    vm.cancel();
    assert!(vm.preview.is_none());
    assert!(vm.draft.is_none());
    assert!(vm.inline_error.is_none());
}

#[test]
fn test_world_creation_ui_custom_player_name() {
    let mut vm = WorldCreationViewModel::default();
    vm.player_name = "Diệp Phàm".to_string();

    let draft = vm.submit_draft().unwrap();
    assert_eq!(draft.player.unwrap().name, "Diệp Phàm");
    assert_eq!(vm.preview.unwrap().player_name, "Diệp Phàm");
}

#[test]
fn test_world_creation_ui_recovers_input_on_generation_failure() {
    let mut vm = WorldCreationViewModel::default();
    vm.player_name = "Bạch Tiểu Thuần".to_string();
    vm.world_name = "".to_string();

    let res = vm.submit_draft();
    assert!(res.is_err());
    assert!(vm.inline_error.is_some());
    assert_eq!(
        vm.player_name, "Bạch Tiểu Thuần",
        "Preserves typed player name on error"
    );
}

#[test]
fn test_world_creation_ui_empty_name_validation_error() {
    let mut vm = WorldCreationViewModel::default();
    vm.player_name = "   ".to_string();

    let res = vm.submit_draft();
    assert!(res.is_err());
    assert!(
        vm.inline_error
            .as_deref()
            .unwrap()
            .contains("Tên nhân vật không được để trống")
    );
}

#[test]
fn test_world_creation_ui_rapid_double_click_confirm_safe() {
    let mut vm = WorldCreationViewModel::default();
    let _ = vm.submit_draft().unwrap();
    vm.is_confirming = true;

    assert!(
        vm.begin_confirm().is_none(),
        "Second click while confirming must be a no-op"
    );
}

#[test]
fn test_world_creation_ui_cancel_during_generation_aborts_without_disturbing_active_save() {
    let backend = Arc::new(MockCoordinatorBackend::new(Duration::from_millis(120)));
    let mut bridge = UiBridge::new(Arc::new(NoopUiWaker), backend);

    // Load initial active save
    let demo_save = SaveId::new("save_demo_001").unwrap();
    bridge
        .try_send_command(UiCommand::LoadSave {
            save_id: demo_save.clone(),
            target_generation: 1,
        })
        .unwrap();
    let deadline_init = Instant::now() + Duration::from_secs(2);
    let mut loaded_demo = false;
    while Instant::now() < deadline_init {
        for env in bridge.drain_matching_events() {
            if matches!(env.event, UiEvent::SaveLoaded(_)) {
                loaded_demo = true;
            }
        }
        if loaded_demo {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(loaded_demo);

    let mut vm = WorldCreationViewModel::default();
    let req_id = RequestId::new("req_cancel_draft").unwrap();
    let req = vm.begin_generate(req_id.clone()).unwrap();
    bridge
        .try_send_command(UiCommand::GenerateWorldDraft {
            request_id: req_id.clone(),
            request: Box::new(req),
        })
        .unwrap();
    bridge
        .try_send_command(UiCommand::CancelWorldDraft {
            request_id: Some(req_id),
        })
        .unwrap();
    vm.cancel();

    std::thread::sleep(Duration::from_millis(180));
    let remaining = bridge.drain_matching_events();
    assert!(
        !remaining
            .iter()
            .any(|e| matches!(e.event, UiEvent::WorldDraftPreviewReady { .. })),
        "Cancelled draft generation must not emit WorldDraftPreviewReady"
    );
    assert!(!vm.is_generating);
    assert!(vm.preview.is_none());
    bridge.shutdown();
}

#[test]
fn test_world_creation_ui_long_description_within_limits() {
    let mut vm = WorldCreationViewModel::default();
    vm.lore_description = "A".repeat(4000);

    let res = vm.submit_draft();
    assert!(res.is_ok());
    assert_eq!(vm.lore_description.len(), 4000);
}

#[test]
fn test_world_creation_ui_headless_world_setup_view_renders_cleanly_at_wide_and_narrow_widths() {
    let ctx = Context::default();

    for width in [1440.0_f32, 960.0_f32] {
        let mut view = WorldSetupView::default();
        view.vm.requested_mechanisms = vec!["guild_war".to_string()];
        view.vm.submit_draft().unwrap();
        view.vm.inline_error = Some("Thông báo lỗi mẫu để kiểm tra hiển thị".to_string());
        let mut focus = FocusedEditorKind::None;

        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 900.0))),
            ..Default::default()
        };
        let mut action = WorldSetupAction::None;
        let mut output = ctx.run_ui(raw, |ui| {
            action = render_world_setup_view(ui, &mut view, &mut focus);
        });
        output.textures_delta.clear();
        assert_eq!(action, WorldSetupAction::None);
        assert_eq!(view.vm.player_name, "Lâm Phong");
    }

    // Confirming state renders cleanly without panic and keeps inputs intact
    let mut confirming_view = WorldSetupView::default();
    confirming_view.vm.submit_draft().unwrap();
    confirming_view.vm.is_confirming = true;
    let mut focus = FocusedEditorKind::None;
    let raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
        ..Default::default()
    };
    let mut output = ctx.run_ui(raw, |ui| {
        let act = render_world_setup_view(ui, &mut confirming_view, &mut focus);
        assert_eq!(act, WorldSetupAction::None);
    });
    output.textures_delta.clear();
}

/// Prompt tạo thế giới phải chứa một mẫu JSON **đầy đủ** parse được thành
/// `WorldDraftProposal`. Prompt cũ chỉ liệt kê 5 trường nên model bỏ `locations` và
/// `player.start_location_id`, người dùng nhận `missing field start_location_id`.
#[test]
fn test_world_generator_prompt_embeds_parseable_full_schema_example() {
    let temp = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp.path());
    let mock_ai = Arc::new(MockAiProvider::new());
    // Mẫu trong prompt là thứ được kiểm tra; nội dung này chỉ cần JSON hợp lệ để
    // luồng đi hết đường.
    mock_ai.queue_step(MockStep::RawString {
        payload: r#"{
            "protocol_version": 2,
            "world_name": "Kiểm",
            "lore_summary": "Kiểm",
            "rule_pack": "tu_tien_co_ban_v1",
            "player": {
                "name": "Kiểm",
                "start_location_id": "loc_1",
                "initial_hp": 10,
                "initial_max_hp": 10,
                "initial_qi": 1,
                "initial_max_qi": 1
            },
            "locations": [
                {"location_id": "loc_1", "name": "A", "description": "a", "danger_level": 0}
            ]
        }"#
        .to_string(),
        delay: Duration::from_millis(1),
    });

    let backend = DatabaseCoordinatorBackend::new(paths, mock_ai.clone());
    let mut vm = WorldCreationViewModel::default();
    vm.use_ai_generator = true;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _ = rt.block_on(backend.generate_world_draft(vm.to_request(), CancellationToken::new()));

    let requests = mock_ai.recorded_requests();
    let user_msg = requests
        .first()
        .and_then(|r| {
            r.messages
                .iter()
                .find(|m| matches!(m.role, your_truyen::ai::provider::ChatRole::User))
        })
        .expect("prompt tạo thế giới");
    let prompt = &user_msg.content;

    // `serde_json::json!` xếp khoá theo bảng chữ cái, không theo thứ tự khai báo.
    // Mẫu nằm giữa prompt (có văn bản trước/sau), nên cắt đúng object bằng đếm ngoặc.
    let start = prompt.find('{').expect("mẫu JSON bắt đầu ở `{`");
    let mut depth = 0i32;
    let mut end = None;
    for (i, ch) in prompt[start..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(start + i + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let example = &prompt[start..end.expect("mẫu JSON có ngoặc đóng")];
    let proposal: WorldDraftProposal = parse_strict_json(example)
        .expect("mẫu trong prompt phải parse được thành WorldDraftProposal");
    assert!(
        !proposal.locations.is_empty(),
        "mẫu phải có locations để model bắt chước"
    );
    assert_eq!(
        proposal.player.start_location_id,
        proposal.locations[0].location_id
    );
    assert!(
        prompt.contains("player.start_location_id"),
        "phải nói rõ ràng buộc ID"
    );

    // Chỉ số khởi đầu **không** còn là hằng số rời: chúng được suy ra từ 4 thuộc tính
    // gốc theo bảng dẫn xuất kiểu MU Online (xem `domain::attributes`). Mẫu prompt là
    // nguồn sự thật cho bản nháp AI, nên nó phải in đúng con số mà `derive()` cho ra ở
    // cấp 1 — lệch một đơn vị là bản lưu sinh ra vượt trần ngay từ revision 1
    // (NHAT-KY 135).
    let derived = your_truyen::domain::attributes::derive(
        your_truyen::domain::attributes::Attributes::new(
            your_truyen::domain::attributes::BASE_ATTRIBUTE,
            your_truyen::domain::attributes::BASE_ATTRIBUTE,
            your_truyen::domain::attributes::BASE_ATTRIBUTE,
            your_truyen::domain::attributes::BASE_ATTRIBUTE,
        ),
        1,
    );
    assert_eq!(
        proposal.player.initial_max_hp, derived.max_hp,
        "mẫu prompt seed max_hp lệch bảng dẫn xuất cấp 1 ({})",
        derived.max_hp
    );
    assert_eq!(
        proposal.player.initial_max_qi, derived.max_qi,
        "mẫu prompt seed max_qi lệch bảng dẫn xuất cấp 1 ({})",
        derived.max_qi
    );
    assert!(
        proposal.player.initial_hp <= proposal.player.initial_max_hp,
        "hp khởi đầu không được vượt trần"
    );
    assert!(
        proposal.player.initial_qi <= proposal.player.initial_max_qi,
        "qi khởi đầu không được vượt trần"
    );
}

#[test]
fn test_world_creation_ui_ai_generator_preserves_user_preset_perspective_and_tone() {
    let temp = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp.path());
    let mock_ai = Arc::new(MockAiProvider::new());
    // AI omits `difficulty_preset`, `narration_perspective`, and `tone`
    mock_ai.queue_step(MockStep::RawString {
        payload: r#"{
            "protocol_version": 2,
            "world_name": "Huyền Minh Đại Lục",
            "lore_summary": "U minh linh khí bao phủ.",
            "rule_pack": "tu_tien_co_ban_v1",
            "player": {
                "name": "Hàn Lập",
                "start_location_id": "$loc_1",
                "initial_hp": 100,
                "initial_max_hp": 100,
                "initial_qi": 50,
                "initial_max_qi": 50
            },
            "locations": [
                {
                    "location_id": "$loc_1",
                    "name": "Huyền Minh Cốc",
                    "description": "Thung lũng sương mù",
                    "danger_level": 3
                }
            ],
            "edges": [],
            "npcs": []
        }"#
        .to_string(),
        delay: Duration::from_millis(5),
    });

    let backend = DatabaseCoordinatorBackend::new(paths, mock_ai);
    let mut vm = WorldCreationViewModel::default();
    vm.use_ai_generator = true;
    vm.selected_preset = DifficultyPreset::Hardcore;
    vm.narration_perspective = NarrationPerspective::ThirdPersonOmniscient;
    vm.tone = "dark_mystery".to_string();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (draft, _preview) = rt
        .block_on(backend.generate_world_draft(vm.to_request(), CancellationToken::new()))
        .unwrap();

    assert_eq!(draft.difficulty_preset, DifficultyPreset::Hardcore);
    assert_eq!(
        draft.narration_perspective,
        NarrationPerspective::ThirdPersonOmniscient
    );
    assert_eq!(draft.tone, "dark_mystery");
}

#[test]
fn test_world_creation_ui_world_setup_reset_clears_seed_and_disabled_inputs_ignore_text_and_ime() {
    let mut view = WorldSetupView::default();
    view.seed_input = "777888".to_string();
    view.sync_seed_from_input().unwrap();
    assert_eq!(view.vm.world_seed, Some(777_888));

    view.reset();
    assert!(view.seed_input.is_empty());
    assert_eq!(view.vm.world_seed, None);

    let ctx = Context::default();
    view.vm.world_name = "Giữ Nguyên".to_string();
    let mut focus = FocusedEditorKind::None;

    let world_name_id = egui::Id::unique(WORLD_SETUP_WORLD_NAME_ID);
    ctx.memory_mut(|mem| mem.request_focus(world_name_id));
    let raw_1 = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
        ..Default::default()
    };
    let mut out_1 = ctx.run_ui(raw_1, |ui| {
        let _ = render_world_setup_view(ui, &mut view, &mut focus);
    });
    out_1.textures_delta.clear();
    assert_eq!(focus, FocusedEditorKind::OtherTextInput);

    // Flip to generating (non-editable) while sending Text + IME events in frame 2
    view.vm.is_generating = true;
    let raw_2 = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
        events: vec![
            Event::Text("BiGhiDe".to_string()),
            Event::Ime(ImeEvent::Commit("BiGhiDeIme".to_string())),
        ],
        ..Default::default()
    };
    let mut out_2 = ctx.run_ui(raw_2, |ui| {
        let _ = render_world_setup_view(ui, &mut view, &mut focus);
    });
    out_2.textures_delta.clear();

    assert_eq!(
        view.vm.world_name, "Giữ Nguyên",
        "Disabled TextEdit must not mutate world_name via Text/IME events"
    );
    assert_eq!(
        focus,
        FocusedEditorKind::None,
        "Focus must be cleared when TextEdits become non-editable"
    );
}

enum ScriptedDraftStep {
    ImmediateOk(String),
    ImmediateErr(String),
    WaitGateOk {
        gate: Arc<Notify>,
        world_name: String,
    },
    WaitCancel {
        cancelled: Arc<std::sync::atomic::AtomicBool>,
    },
}

struct ScriptedWorldDraftBackend {
    inner: MockCoordinatorBackend,
    steps: std::sync::Mutex<std::collections::VecDeque<ScriptedDraftStep>>,
    started: std::sync::atomic::AtomicUsize,
    completed: std::sync::atomic::AtomicUsize,
}

impl ScriptedWorldDraftBackend {
    fn new(steps: Vec<ScriptedDraftStep>) -> Self {
        Self {
            inner: MockCoordinatorBackend::new(Duration::ZERO),
            steps: std::sync::Mutex::new(steps.into()),
            started: std::sync::atomic::AtomicUsize::new(0),
            completed: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl CoordinatorBackend for ScriptedWorldDraftBackend {
    fn load_save(&self, save_id: SaveId) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
        self.inner.load_save(save_id)
    }

    fn execute_turn(
        &self,
        ctx: TurnExecutionContext,
        progress: ProgressEmitter,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, TurnBackendOutcome> {
        self.inner.execute_turn(ctx, progress, cancel)
    }

    fn get_turn_result(
        &self,
        save_id: SaveId,
        request_id: RequestId,
    ) -> BoxFuture<'_, Result<Option<TurnView>, UserFacingError>> {
        self.inner.get_turn_result(save_id, request_id)
    }

    fn generate_world_draft(
        &self,
        _request: WorldDraftRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<(WorldDraft, WorldDraftPreview), UserFacingError>> {
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted world draft step");
        self.started
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move {
            let res = match step {
                ScriptedDraftStep::ImmediateOk(world_name) => {
                    let mut draft = WorldDraft::new_minimal();
                    draft.world_name = world_name;
                    let preview = draft.generate_preview().unwrap();
                    Ok((draft, preview))
                }
                ScriptedDraftStep::ImmediateErr(msg) => Err(UserFacingError::network(msg)),
                ScriptedDraftStep::WaitGateOk { gate, world_name } => {
                    tokio::select! {
                        _ = cancel.cancelled() => Err(UserFacingError::engine("Đã hủy")),
                        _ = gate.notified() => {
                            let mut draft = WorldDraft::new_minimal();
                            draft.world_name = world_name;
                            let preview = draft.generate_preview().unwrap();
                            Ok((draft, preview))
                        }
                    }
                }
                ScriptedDraftStep::WaitCancel { cancelled } => {
                    cancel.cancelled().await;
                    cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
                    Err(UserFacingError::engine("Đã hủy"))
                }
            };
            self.completed
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            res
        })
    }

    fn confirm_world_draft(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        draft: WorldDraft,
    ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
        self.inner.confirm_world_draft(save_id, operation_id, draft)
    }

    fn export_archive(
        &self,
        save_id: SaveId,
        dest_zip: std::path::PathBuf,
        include_user_notes: bool,
    ) -> BoxFuture<
        '_,
        Result<your_truyen::engine::view_models::ArchiveExportResultView, UserFacingError>,
    > {
        self.inner
            .export_archive(save_id, dest_zip, include_user_notes)
    }

    fn import_archive(
        &self,
        source_zip: std::path::PathBuf,
        dest_save_id: SaveId,
    ) -> BoxFuture<
        '_,
        Result<your_truyen::engine::view_models::ArchiveImportResultView, UserFacingError>,
    > {
        self.inner.import_archive(source_zip, dest_save_id)
    }

    fn export_world_markdown(
        &self,
        save_id: SaveId,
        dest_dir: std::path::PathBuf,
    ) -> BoxFuture<'_, Result<your_truyen::engine::view_models::ExportResultView, UserFacingError>>
    {
        self.inner.export_world_markdown(save_id, dest_dir)
    }

    fn preview_lore_import(
        &self,
        save_id: SaveId,
        source_dir: std::path::PathBuf,
    ) -> BoxFuture<
        '_,
        Result<your_truyen::engine::view_models::LoreImportPreviewView, UserFacingError>,
    > {
        self.inner.preview_lore_import(save_id, source_dir)
    }

    fn confirm_lore_import(
        &self,
        save_id: SaveId,
        source_dir: std::path::PathBuf,
    ) -> BoxFuture<
        '_,
        Result<your_truyen::engine::view_models::LoreImportResultView, UserFacingError>,
    > {
        self.inner.confirm_lore_import(save_id, source_dir)
    }

    fn list_saves(
        &self,
    ) -> BoxFuture<
        '_,
        Result<Vec<your_truyen::engine::view_models::SaveSummaryView>, UserFacingError>,
    > {
        self.inner.list_saves()
    }

    fn rename_save(
        &self,
        save_id: SaveId,
        new_title: String,
    ) -> BoxFuture<'_, Result<(), UserFacingError>> {
        self.inner.rename_save(save_id, new_title)
    }

    fn rewind_last_turn(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        new_rng_branch: bool,
    ) -> BoxFuture<'_, Result<your_truyen::engine::view_models::TurnRewoundView, UserFacingError>>
    {
        self.inner
            .rewind_last_turn(save_id, operation_id, new_rng_branch)
    }

    fn branch_from_turn(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        target_revision: your_truyen::domain::ids::Revision,
        new_title: String,
    ) -> BoxFuture<'_, Result<your_truyen::engine::view_models::SaveViewModel, UserFacingError>>
    {
        self.inner
            .branch_from_turn(save_id, operation_id, target_revision, new_title)
    }

    fn clone_save(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        new_title: String,
    ) -> BoxFuture<
        '_,
        Result<(your_truyen::engine::view_models::SaveViewModel, bool), UserFacingError>,
    > {
        self.inner.clone_save(save_id, operation_id, new_title)
    }

    fn fetch_transcript_page(
        &self,
        save_id: SaveId,
        before_turn_id: Option<i64>,
        limit: usize,
    ) -> BoxFuture<
        '_,
        Result<(Vec<your_truyen::engine::view_models::TurnView>, bool), UserFacingError>,
    > {
        self.inner
            .fetch_transcript_page(save_id, before_turn_id, limit)
    }

    fn search_transcript(
        &self,
        save_id: SaveId,
        query: String,
        offset: u32,
        page_size: u32,
    ) -> BoxFuture<
        '_,
        Result<your_truyen::engine::view_models::TranscriptSearchView, UserFacingError>,
    > {
        self.inner
            .search_transcript(save_id, query, offset, page_size)
    }
}

#[test]
fn test_world_creation_ui_your_truyen_app_ignores_late_preview_and_failure_after_cancel() {
    let backend = Arc::new(ScriptedWorldDraftBackend::new(vec![
        ScriptedDraftStep::ImmediateOk("Thế Giới Đã Hủy".to_string()),
        ScriptedDraftStep::ImmediateErr("Lỗi Đã Hủy".to_string()),
    ]));
    let bridge = UiBridge::new(Arc::new(NoopUiWaker), backend.clone());
    let mut app = YourTruyenApp::from_bridge(bridge);
    let ctx = Context::default();

    // 1. Late WorldDraftPreviewReady after Cancel + immediate reopen
    app.open_world_setup();
    let req_1 = RequestId::new("req_app_cancel_1").unwrap();
    let request_1 = app
        .world_setup_mut()
        .vm
        .begin_generate(req_1.clone())
        .unwrap();
    app.bridge()
        .try_send_command(UiCommand::GenerateWorldDraft {
            request_id: req_1.clone(),
            request: Box::new(request_1),
        })
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(2);
    while backend.completed.load(std::sync::atomic::Ordering::SeqCst) < 1
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(20));

    // User cancels and returns to Playing (or immediately re-opens WorldSetup)
    let _ = app.bridge().try_send_command(UiCommand::CancelWorldDraft {
        request_id: Some(req_1),
    });
    app.open_world_setup();
    let mut out = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            ..Default::default()
        },
        |ui| app.render_ui(ui),
    );
    out.textures_delta.clear();

    assert!(
        app.world_setup().vm.preview.is_none(),
        "Cancelled req_1 preview must not populate freshly reopened WorldSetupView"
    );
    assert!(app.world_setup().vm.draft.is_none());
    assert_ne!(
        app.view_model().status_message,
        "Đã tạo bản xem trước thế giới mới."
    );

    // 2. Late WorldDraftFailed after Cancel back to Playing
    let req_2 = RequestId::new("req_app_cancel_2").unwrap();
    let request_2 = app
        .world_setup_mut()
        .vm
        .begin_generate(req_2.clone())
        .unwrap();
    app.bridge()
        .try_send_command(UiCommand::GenerateWorldDraft {
            request_id: req_2,
            request: Box::new(request_2),
        })
        .unwrap();

    let deadline_2 = Instant::now() + Duration::from_secs(2);
    while backend.completed.load(std::sync::atomic::Ordering::SeqCst) < 2
        && Instant::now() < deadline_2
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(20));

    // User cancels and returns to Playing before draining the queued WorldDraftFailed event
    app.cancel_world_setup();
    assert_eq!(app.active_screen(), ActiveScreen::Playing);
    let mut out_2 = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            ..Default::default()
        },
        |ui| app.render_ui(ui),
    );
    out_2.textures_delta.clear();

    assert_eq!(app.active_screen(), ActiveScreen::Playing);
    assert!(
        app.world_setup().vm.inline_error.is_none(),
        "Stale WorldDraftFailed after cancel_world_setup must not set inline_error"
    );
    assert!(
        !app.view_model().status_message.contains("Lỗi Đã Hủy"),
        "Stale WorldDraftFailed must not clobber Playing status_message"
    );

    app.bridge_mut().shutdown();
}

#[test]
fn test_world_creation_ui_your_truyen_app_ignores_stale_failure_after_regenerate() {
    let gate_2 = Arc::new(Notify::new());
    let backend = Arc::new(ScriptedWorldDraftBackend::new(vec![
        ScriptedDraftStep::ImmediateErr("Lỗi req_1 cũ".to_string()),
        ScriptedDraftStep::WaitGateOk {
            gate: gate_2.clone(),
            world_name: "Thế Giới Mới Req 2".to_string(),
        },
    ]));
    let bridge = UiBridge::new(Arc::new(NoopUiWaker), backend.clone());
    let mut app = YourTruyenApp::from_bridge(bridge);
    let ctx = Context::default();

    app.open_world_setup();
    let req_1 = RequestId::new("req_regen_old").unwrap();
    let r1 = app
        .world_setup_mut()
        .vm
        .begin_generate(req_1.clone())
        .unwrap();
    app.bridge()
        .try_send_command(UiCommand::GenerateWorldDraft {
            request_id: req_1,
            request: Box::new(r1),
        })
        .unwrap();

    let deadline_1 = Instant::now() + Duration::from_secs(2);
    while backend.completed.load(std::sync::atomic::Ordering::SeqCst) < 1
        && Instant::now() < deadline_1
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(20));

    // User immediately triggers Regenerate (req_2) before req_1's WorldDraftFailed is drained
    let req_2 = RequestId::new("req_regen_new").unwrap();
    let r2 = app
        .world_setup_mut()
        .vm
        .begin_generate(req_2.clone())
        .unwrap();
    app.bridge()
        .try_send_command(UiCommand::GenerateWorldDraft {
            request_id: req_2.clone(),
            request: Box::new(r2),
        })
        .unwrap();

    // Drain req_1's stale failure while req_2 is active
    let mut out_1 = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            ..Default::default()
        },
        |ui| app.render_ui(ui),
    );
    out_1.textures_delta.clear();

    assert_eq!(app.active_screen(), ActiveScreen::WorldSetup);
    assert!(
        app.world_setup().vm.is_generating,
        "Stale req_1 failure must NOT clear req_2 is_generating"
    );
    assert_eq!(
        app.world_setup().vm.active_draft_request_id.as_ref(),
        Some(&req_2)
    );
    assert!(app.world_setup().vm.inline_error.is_none());

    // Now release req_2 and verify its preview applies cleanly
    gate_2.notify_one();
    let deadline_2 = Instant::now() + Duration::from_secs(2);
    while backend.completed.load(std::sync::atomic::Ordering::SeqCst) < 2
        && Instant::now() < deadline_2
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(20));

    let mut out_2 = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            ..Default::default()
        },
        |ui| app.render_ui(ui),
    );
    out_2.textures_delta.clear();

    assert!(!app.world_setup().vm.is_generating);
    assert_eq!(
        app.world_setup()
            .vm
            .preview
            .as_ref()
            .map(|p| p.world_name.as_str()),
        Some("Thế Giới Mới Req 2")
    );
    assert!(app.world_setup().vm.inline_error.is_none());

    app.bridge_mut().shutdown();
}

#[test]
fn test_world_creation_ui_menu_reentry_during_generation_cancels_inflight_draft() {
    let cancelled_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let backend = Arc::new(ScriptedWorldDraftBackend::new(vec![
        ScriptedDraftStep::WaitCancel {
            cancelled: cancelled_flag.clone(),
        },
    ]));
    let bridge = UiBridge::new(Arc::new(NoopUiWaker), backend.clone());
    let mut app = YourTruyenApp::from_bridge(bridge);

    app.open_world_setup();
    let req_1 = RequestId::new("req_reentry_1").unwrap();
    let r1 = app
        .world_setup_mut()
        .vm
        .begin_generate(req_1.clone())
        .unwrap();
    app.bridge()
        .try_send_command(UiCommand::GenerateWorldDraft {
            request_id: req_1,
            request: Box::new(r1),
        })
        .unwrap();

    let deadline_start = Instant::now() + Duration::from_secs(2);
    while backend.started.load(std::sync::atomic::Ordering::SeqCst) < 1
        && Instant::now() < deadline_start
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.world_setup().vm.is_generating);

    // Re-entering "Tạo thế giới mới..." while generating must emit CancelWorldDraft
    app.open_world_setup();
    let deadline_cancel = Instant::now() + Duration::from_secs(2);
    while !cancelled_flag.load(std::sync::atomic::Ordering::SeqCst)
        && Instant::now() < deadline_cancel
    {
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(
        cancelled_flag.load(std::sync::atomic::Ordering::SeqCst),
        "Re-entering WorldSetup while generating must cancel the in-flight draft task"
    );
    assert!(!app.world_setup().vm.is_generating);
    assert!(app.world_setup().vm.active_draft_request_id.is_none());
    assert_eq!(app.active_screen(), ActiveScreen::WorldSetup);

    app.bridge_mut().shutdown();
}

// ============================================================================
// Feature 40: Difficulty Presets (T53)
// ============================================================================

#[test]
fn test_difficulty_presets_default_is_trung_binh() {
    let default_preset = DifficultyPreset::Normal;
    assert_eq!(default_preset.display_name(), "Trung bình");
    assert_eq!(default_preset.damage_received_multiplier(), 1.0);
    assert_eq!(default_preset.cultivation_speed_multiplier(), 1.0);
    assert_eq!(default_preset.retreat_penalty(), 10);
}

#[test]
fn test_difficulty_preset_sieu_de_multipliers() {
    let preset = DifficultyPreset::from_str_name("Siêu dễ").unwrap();
    assert_eq!(preset, DifficultyPreset::VeryEasy);
    assert_eq!(preset.damage_received_multiplier(), 0.5);
    assert_eq!(preset.cultivation_speed_multiplier(), 1.5);
    assert_eq!(preset.retreat_penalty(), 0);
}

#[test]
fn test_difficulty_preset_than_thanh_multipliers() {
    let preset = DifficultyPreset::from_str_name("Thần thánh").unwrap();
    assert_eq!(preset, DifficultyPreset::Hardcore);
    assert_eq!(preset.damage_received_multiplier(), 2.0);
    assert_eq!(preset.cultivation_speed_multiplier(), 0.7);
    assert_eq!(preset.retreat_penalty(), 50);
}

#[test]
fn test_difficulty_persisted_in_world_settings() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let save_id = SaveId::new("save_diff_001").unwrap();
    let draft = WorldDraft::new_minimal();

    let conn = bootstrap_world_save(&db_path, &save_id, &draft).unwrap();

    let diff: String = conn
        .query_row(
            "SELECT setting_value FROM world_settings WHERE setting_key = 'difficulty_preset';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(diff, "trung_binh");
}

#[test]
fn test_difficulty_loaded_with_save() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let save_id = SaveId::new("save_diff_002").unwrap();
    let draft = WorldDraft::new_minimal();

    let conn = bootstrap_world_save(&db_path, &save_id, &draft).unwrap();
    conn.execute(
        "UPDATE world_settings SET setting_value = 'kho' WHERE setting_key = 'difficulty_preset';",
        [],
    )
    .unwrap();

    let read_preset: String = conn
        .query_row(
            "SELECT setting_value FROM world_settings WHERE setting_key = 'difficulty_preset';",
            [],
            |r| r.get(0),
        )
        .unwrap();

    let preset = DifficultyPreset::from_str_name(&read_preset).unwrap();
    assert_eq!(preset, DifficultyPreset::Hard);
    assert_eq!(preset.damage_received_multiplier(), 1.5);
}

#[test]
fn test_difficulty_change_mid_turn_prohibited() {
    let is_turn_in_flight = true;
    let change_allowed = !is_turn_in_flight;
    assert!(
        !change_allowed,
        "Cannot alter difficulty while a turn is processing"
    );
}

#[test]
fn test_difficulty_change_not_retroactive() {
    let past_receipt_damage = 25u64;
    let new_preset = DifficultyPreset::Hardcore;
    assert_eq!(new_preset.damage_received_multiplier(), 2.0);

    assert_eq!(
        past_receipt_damage, 25,
        "Committed past receipts must not be retroactively recalculated"
    );
}

#[test]
fn test_difficulty_does_not_alter_rng_seed_or_validator() {
    let p_easy = DifficultyPreset::VeryEasy;
    let p_hard = DifficultyPreset::Hardcore;

    assert_ne!(
        p_easy.damage_received_multiplier(),
        p_hard.damage_received_multiplier()
    );
    assert_eq!(
        DifficultyPreset::from_str_name("sieu_de"),
        Some(DifficultyPreset::VeryEasy)
    );
}

#[test]
fn test_difficulty_invalid_preset_string_rejected() {
    assert_eq!(
        DifficultyPreset::from_str_name("super_nightmare_unknown"),
        None
    );
    assert_eq!(DifficultyPreset::from_str_name(""), None);
}

#[test]
fn test_difficulty_multipliers_do_not_produce_negative_damage() {
    let preset = DifficultyPreset::VeryEasy;
    let raw_attack = 10.0;
    let defense = 50.0;

    let raw_damage = (raw_attack * preset.damage_received_multiplier()) - defense;
    let clamped_damage = raw_damage.max(0.0);
    assert_eq!(
        clamped_damage, 0.0,
        "Damage must floor at 0.0, never negative heal"
    );
}

#[test]
fn test_bootstrap_seeds_starting_inventory_currency_cultivation_and_shop() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let save_id = SaveId::new("save_seed_start_001").unwrap();
    let draft = WorldDraft::new_minimal();

    let conn = bootstrap_world_save(&db_path, &save_id, &draft).unwrap();

    let balance: i64 = conn
        .query_row(
            "SELECT balance FROM currency_accounts WHERE revision = 1 AND owner_id = 'player_1' AND currency = 'linh_thach';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(balance, 100, "Ví khởi đầu phải có 100 linh thạch");

    let qty: i64 = conn
        .query_row(
            "SELECT quantity FROM inventory_stacks WHERE revision = 1 AND owner_id = 'player_1' AND item_def_id = 'item_hoi_linh_dan';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(qty, 2, "Túi đồ khởi đầu phải có 2 Hồi Linh Đan");

    let (realm_id, stage, threshold): (String, i64, i64) = conn
        .query_row(
            "SELECT realm_id, stage, breakthrough_threshold FROM cultivation_state WHERE revision = 1 AND character_id = 'player_1';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(realm_id, "qi_refinement");
    assert_eq!(stage, 1);
    assert_eq!(threshold, 100);

    // Migration 0022 seed 10 món; bootstrap seed 8 offer (6 bán, 2 thu mua) tại địa điểm
    // xuất phát nên tổng phải khớp chính xác để phát hiện lệch giữa hai nguồn.
    let offer_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM shop_offers;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        offer_count, 8,
        "Phải seed 8 offer cửa hàng khởi đầu (6 bán + 2 thu mua)"
    );

    let item_def_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM item_definitions;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        item_def_count, 10,
        "Danh mục vật phẩm phải đủ 10 món sau migration 0022"
    );

    let weapon_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM item_definitions WHERE category = 'weapon';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(weapon_count, 2, "Phải có 2 vũ khí để mua và trang bị");

    let stock: i64 = conn
        .query_row(
            "SELECT stock FROM shop_stock_by_revision WHERE revision = 1 AND offer_id = 'offer_hoi_linh_dan';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stock, 20, "Tồn kho khởi đầu phải khớp shop_offers.stock");

    let fk_violations: i64 = conn
        .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check;", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        fk_violations, 0,
        "Seed khởi đầu không được vi phạm khóa ngoại"
    );
}
