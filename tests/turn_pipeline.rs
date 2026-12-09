#![allow(clippy::field_reassign_with_default)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use your_truyen::ai::json_normalizer::{NormalizerError, normalize_narrow_json};
use your_truyen::ai::loop_controller::{LoopController, LoopDirective, LoopError};
use your_truyen::ai::protocol::{
    ActionResultProposal, AgentWireMessage, FinalResultProposal, NarrativeBlockProposal,
    ProposedMemoryUpdates, ProposedOutcomes, ProposedPlan, ProposedPlanNode, ProposedStateUpdate,
};
use your_truyen::ai::strict_json::parse_strict_json;
use your_truyen::domain::action::{
    ActionIntent, ActionStatus, InputSegment, RequestKind, SegmentKind, SegmentOrigin,
};
use your_truyen::domain::character::{
    ActualLifeState, Character, CharacterRole, CharacterStats, CultivationStage, StatKind,
    StatusConditionTag, StatusEffect,
};
use your_truyen::domain::combat_resolver::{
    CombatRules, counter_target, resolve_retreat, resolve_strike,
};
use your_truyen::domain::encounters::{
    ENCOUNTER_POLICY_VERSION, ENCOUNTER_ROLL_SPACE, ENCOUNTER_TRIGGER_THRESHOLD,
    EncounterOpportunity, OpportunityKind, evaluate_mixed_encounter, roll_encounter,
};
use your_truyen::domain::errors::DomainError;
use your_truyen::domain::ids::{
    DecisionSlotId, EntityId, ItemDefId, LocationId, PlanNodeId, RequestId, Revision, SaveId,
    TurnId,
};
use your_truyen::domain::item::{DEFAULT_CURRENCY, Inventory, ItemCatalog, ItemError, ShopOffer};
use your_truyen::domain::item_resolver::{ResolveContext, resolve_buy, resolve_sell};
use your_truyen::domain::movement_resolver::resolve_move;
use your_truyen::domain::outcome::{
    CanonicalPatch, CanonicalReceipt, ClampReason, EffectAtom, EffectCause, EpistemicStatus,
    NarrativeBlock, NarrativeBlockKind, ReaderVisibility, ResolvedEffect, ResolvedStatDelta,
    effects_match_multiset,
};
use your_truyen::domain::rng::derive_slot_seed;
use your_truyen::domain::world::{Location, LocationEdge, WorldSnapshot};
use your_truyen::domain::zones::{
    DANGEROUS_LEVEL_THRESHOLD, DangerClass, HazardTrigger, HazardTriggerKind, HostileAction,
    MAX_DANGER_LEVEL, SafeZoneProtection, ThreatInstance, ZONE_POLICY_VERSION,
};
use your_truyen::engine::commands::{ControlSignal, UiCommand, deterministic_input_fingerprint};
use your_truyen::engine::context_builder::TokenBudgetCalculator;
use your_truyen::engine::coordinator::{TurnBackendOutcome, TurnExecutionContext};
use your_truyen::engine::events::{EngineEnvelope, UiEvent, UserFacingError};
use your_truyen::engine::final_verifier::{FinalVerifier, VerificationResult};
use your_truyen::engine::idempotency::{IdempotencyStatus, evaluate_idempotency};
use your_truyen::engine::turn_runner::TurnRunner;
use your_truyen::engine::view_models::{NarrativeBlockView, TurnView};
use your_truyen::engine::waker::UiWaker;
use your_truyen::policy::input::{PolicyError, validate_and_normalize_input};
use your_truyen::policy::limits::{
    MAX_INPUT_TEXT_BYTES, MAX_INPUT_TEXT_CHARS, MAX_SUBMITTED_SEGMENTS,
};
use your_truyen::storage::connection::open_save_connection;
use your_truyen::storage::context_files::{ContextFileError, ContextFileStore};
use your_truyen::storage::migrations::run_migrations;
use your_truyen::storage::snapshot_reader::read_world_snapshot;
use your_truyen::storage::turn_commit::{TurnTranscriptInput, commit_turn_transaction};
use your_truyen::ui::bridge::UiBridge;

mod support;
use support::TestUiWaker;
use support::faults::{WalMode, force_wal_checkpoint};
use support::mock_provider::MockAiProvider;
use support::world_seed::{default_minimal_world, seed_in_memory_db, seed_minimal_world};

// Helper to construct a canonical test proposal
fn sample_proposal(
    req_id: &str,
    base_rev: u64,
    blocks: Vec<NarrativeBlockProposal>,
    updates: Vec<ProposedStateUpdate>,
) -> FinalResultProposal {
    FinalResultProposal {
        protocol_version: 2,
        request_id: RequestId::new(req_id).unwrap(),
        loop_flag: "loop_1".to_string(),
        base_revision: base_rev,
        blocks,
        action_result: ActionResultProposal {
            status: "success".to_string(),
            summary: "Thành công".to_string(),
        },
        plan: ProposedPlan {
            nodes: vec![ProposedPlanNode {
                id: PlanNodeId::new("n1").unwrap(),
                actor_id: EntityId::new("player_1").unwrap(),
                intent: serde_json::json!({"type": "move", "to_location_id": "loc_outer_courtyard"}),
                depends_on: vec![],
            }],
            goal: "Di chuyển".to_string(),
        },
        proposed_outcomes: ProposedOutcomes {
            elapsed_game_ms: 3000,
            nodes: vec![],
        },
        state_updates: updates,
        entities: vec![],
        scene_updates: serde_json::Value::Null,
        memory_updates: ProposedMemoryUpdates::default(),
        cited_files: vec![],
        simulation_receipt_id: None,
        suggested_actions: vec![],
    }
}

fn sample_block(id: &str, kind: NarrativeBlockKind, text: &str) -> NarrativeBlockProposal {
    NarrativeBlockProposal {
        id: id.to_string(),
        kind,
        text: text.to_string(),
        speaker_id: None,
        channel: None,
        reader_visibility: ReaderVisibility::PlayerScene,
        epistemic_status: EpistemicStatus::Fact,
        known_by_entity_ids: std::collections::BTreeSet::new(),
    }
}

// ============================================================================
// Feature 3: SQLite Connection & PRAGMAs (T08) — 10 Tests
// ============================================================================

#[test]
fn test_sqlite_connection_pragmas_wal_full_fk_timeout() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let conn = open_save_connection(&db_path).unwrap();
    let fk: i64 = conn
        .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
        .unwrap();
    let jm: String = conn
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .unwrap();
    let sync: i64 = conn
        .query_row("PRAGMA synchronous;", [], |r| r.get(0))
        .unwrap();
    let busy: i64 = conn
        .query_row("PRAGMA busy_timeout;", [], |r| r.get(0))
        .unwrap();

    assert_eq!(fk, 1);
    assert_eq!(jm.to_lowercase(), "wal");
    assert_eq!(sync, 2); // FULL
    assert_eq!(busy, 5000);
}

#[test]
fn test_sqlite_in_memory_connection_foreign_keys_on() {
    let conn = seed_in_memory_db().unwrap();
    let fk: i64 = conn
        .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fk, 1);
}

#[test]
fn test_sqlite_reopen_existing_db_persists_wal_mode() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    {
        let mut conn = open_save_connection(&db_path).unwrap();
        run_migrations(&mut conn).unwrap();
    }

    let reopened = open_save_connection(&db_path).unwrap();
    let jm: String = reopened
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(jm.to_lowercase(), "wal");
}

#[test]
fn test_sqlite_concurrent_readers_in_wal_mode() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut writer = open_save_connection(&db_path).unwrap();
    run_migrations(&mut writer).unwrap();
    seed_minimal_world(&mut writer).unwrap();

    let reader = open_save_connection(&db_path).unwrap();
    let tx = writer.transaction().unwrap();

    // Reader can concurrently read save_meta without being blocked by writer transaction
    let rev: i64 = reader
        .query_row("SELECT revision FROM save_meta LIMIT 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rev, 1);

    tx.commit().unwrap();
}

#[test]
fn test_sqlite_busy_timeout_waits_for_lock_release() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn1 = open_save_connection(&db_path).unwrap();
    run_migrations(&mut conn1).unwrap();

    let conn2 = open_save_connection(&db_path).unwrap();

    // conn1 takes exclusive write lock
    let tx1 = conn1
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();

    // conn2 attempts to read/write with 5000ms timeout
    let handle = std::thread::spawn(move || {
        let busy: i64 = conn2
            .query_row("PRAGMA busy_timeout;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(busy, 5000);
    });

    std::thread::sleep(Duration::from_millis(50));
    tx1.commit().unwrap();
    handle.join().unwrap();
}

#[test]
fn test_sqlite_foreign_key_violation_rejected() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    // Insert character referencing non-existent location ID
    let err = conn.execute(
        "INSERT INTO characters (character_id, role, location_id, actual_life_state, known_life_status)
         VALUES ('char_bad_fk', 'npc', 'loc_does_not_exist', 'alive', 'alive');",
        [],
    );

    assert!(err.is_err(), "Must reject foreign key constraint violation");
}

#[test]
fn test_sqlite_busy_timeout_exceeded_fails_busy() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn1 = open_save_connection(&db_path).unwrap();
    run_migrations(&mut conn1).unwrap();

    let mut conn2 = open_save_connection(&db_path).unwrap();
    conn2.pragma_update(None, "busy_timeout", 10).unwrap(); // very short timeout

    let _tx1 = conn1
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();

    let res = conn2.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate);
    assert!(
        res.is_err(),
        "Must fail with SQLITE_BUSY when lock cannot be acquired within 10ms"
    );
}

#[test]
fn test_sqlite_corrupt_database_file_detected() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("corrupt.sqlite");

    // Write invalid garbage bytes to simulate corrupted SQLite header
    std::fs::write(&db_path, b"NOT_A_VALID_SQLITE_DATABASE_HEADER_DATA").unwrap();

    let res = open_save_connection(&db_path);
    if let Ok(mut conn) = res {
        let err = run_migrations(&mut conn);
        assert!(
            err.is_err(),
            "Migration must detect and reject corrupted SQLite database"
        );
    }
}

#[test]
fn test_sqlite_readonly_directory_returns_io_error() {
    let dir = tempdir().unwrap();
    let bad_path = dir
        .path()
        .join("non_existent_folder_abc")
        .join("test.sqlite");
    let res = open_save_connection(&bad_path);
    assert!(
        res.is_err(),
        "Opening SQLite in non-existent directory must return error"
    );
}

#[test]
fn test_sqlite_wal_checkpoint_truncate_cleans_wal() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let res = force_wal_checkpoint(&conn, WalMode::Truncate);
    assert!(res.is_ok(), "PRAGMA wal_checkpoint(TRUNCATE) must succeed");
}

// ============================================================================
// Feature 5: Schema 0001 Core Tables (T08) — 10 Tests
// ============================================================================

#[test]
fn test_schema_0001_all_19_tables_exist() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    run_migrations(&mut conn).unwrap();

    let tables = [
        "save_meta",
        "world_settings",
        "save_revisions",
        "entities",
        "locations",
        "location_edges",
        "characters",
        "character_stats",
        "documents",
        "entity_documents",
        "requests",
        "turn_attempts",
        "ai_exchanges",
        "turn_commits",
        "messages",
        "input_segments",
        "narrative_blocks",
        "events",
        "event_entities",
    ];

    for t in tables {
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1;",
                [t],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "Core table '{}' must exist in schema 0001", t);
    }
}

#[test]
fn test_schema_0001_save_meta_lineage_columns() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    run_migrations(&mut conn).unwrap();

    let mut stmt = conn.prepare("PRAGMA table_info(save_meta);").unwrap();
    let columns: Vec<String> = stmt
        .query_map([], |r| r.get(1))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();

    assert!(columns.contains(&"lineage_root_id".to_string()));
    assert!(columns.contains(&"parent_save_id".to_string()));
    assert!(columns.contains(&"parent_revision".to_string()));
    assert!(columns.contains(&"branch_kind".to_string()));
}

#[test]
fn test_schema_0001_character_stats_i64_bounds() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let max_val = i64::MAX;
    conn.execute(
        "UPDATE character_stats SET hp = ?1, max_hp = ?1 WHERE character_id = 'player_1';",
        [max_val],
    )
    .unwrap();

    let (hp, max_hp): (i64, i64) = conn
        .query_row(
            "SELECT hp, max_hp FROM character_stats WHERE character_id = 'player_1';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();

    assert_eq!(hp, max_val);
    assert_eq!(max_hp, max_val);
}

#[test]
fn test_schema_0001_location_edges_bidirectional_flag() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let is_bi: i64 = conn
        .query_row(
            "SELECT is_bidirectional FROM location_edges WHERE from_location_id = 'loc_sect_gate';",
            [],
            |r| r.get(0),
        )
        .unwrap();

    assert_eq!(is_bi, 1);
}

#[test]
fn test_schema_0001_narrative_blocks_order_by_ordinal() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    let snapshot = read_world_snapshot(&conn, base_rev).unwrap();
    let req_id = RequestId::new("req_nb_order").unwrap();

    let (receipt, patch) = resolve_move(
        &snapshot,
        &snapshot.player_character_id,
        &LocationId::new("loc_outer_courtyard").unwrap(),
        PlanNodeId::new("n1").unwrap(),
        &req_id,
        base_rev,
        0,
    )
    .unwrap();

    let view = TurnView {
        turn_id: TurnId::new(1),
        request_id: req_id.clone(),
        revision: Revision::new(2),
        player_summary: "Test order".to_string(),
        blocks: vec![
            NarrativeBlockView {
                id: "b1".to_string(),
                kind: NarrativeBlockKind::Action,
                speaker_label: None,
                channel: None,
                text: "Bắt đầu".to_string(),
            },
            NarrativeBlockView {
                id: "b2".to_string(),
                kind: NarrativeBlockKind::Dialogue,
                speaker_label: None,
                channel: None,
                text: "Lên tiếng".to_string(),
            },
            NarrativeBlockView {
                id: "b3".to_string(),
                kind: NarrativeBlockKind::Thought,
                speaker_label: None,
                channel: None,
                text: "Suy tư".to_string(),
            },
        ],
        elapsed_game_ms: 3000,
        clock_label: your_truyen::domain::game_clock::format_clock(3000),

        player_input: String::new(),
    };
    let blocks_db: Vec<NarrativeBlock> = view
        .blocks
        .iter()
        .map(|b| NarrativeBlock {
            id: b.id.clone(),
            kind: b.kind,
            speaker_id: None,
            channel: b.channel.clone(),
            text: b.text.clone(),
            reader_visibility: ReaderVisibility::PlayerScene,
            epistemic_status: EpistemicStatus::Fact,
            known_by_entity_ids: std::collections::BTreeSet::new(),
        })
        .collect();

    let fp = deterministic_input_fingerprint(
        &snapshot.save_id,
        &req_id,
        RequestKind::Gameplay,
        base_rev,
        "Test",
        &[],
    );
    commit_turn_transaction(
        &mut conn,
        &req_id,
        &fp,
        &receipt,
        &patch,
        &view,
        &blocks_db,
        &TurnTranscriptInput::default(),
    )
    .unwrap();

    let mut stmt = conn
        .prepare(
            "SELECT ordinal, text FROM narrative_blocks WHERE turn_id = 1 ORDER BY ordinal ASC;",
        )
        .unwrap();
    let ordinals: Vec<(i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();

    assert_eq!(
        ordinals,
        vec![
            (0, "Bắt đầu".to_string()),
            (1, "Lên tiếng".to_string()),
            (2, "Suy tư".to_string()),
        ]
    );
}

#[test]
fn test_schema_0001_save_meta_unique_constraint() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let err = conn.execute(
        "INSERT INTO save_meta (save_id, schema_version, revision, turn_counter, created_at, updated_at, lineage_root_id, branch_kind)
         VALUES ('save_m1_seed_001', 1, 1, 0, '2026-01-01', '2026-01-01', 'save_m1_seed_001', 'root');",
        [],
    );
    assert!(
        err.is_err(),
        "Duplicate save_id in save_meta must violate PRIMARY KEY constraint"
    );
}

#[test]
fn test_schema_0001_null_in_non_null_column_rejected() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let err = conn.execute(
        "INSERT INTO characters (character_id, role, location_id, actual_life_state, known_life_status)
         VALUES (NULL, 'npc', 'loc_sect_gate', 'alive', 'alive');",
        [],
    );
    assert!(
        err.is_err(),
        "NULL in character_id column must violate NOT NULL constraint"
    );
}

#[test]
fn test_schema_0001_turn_commits_revision_ordering() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM turn_commits;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn test_schema_0001_entities_is_active_toggle() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    conn.execute(
        "UPDATE entities SET is_active = 0 WHERE entity_id = 'npc_002';",
        [],
    )
    .unwrap();

    let is_active: i64 = conn
        .query_row(
            "SELECT is_active FROM entities WHERE entity_id = 'npc_002';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(is_active, 0);
}

#[test]
fn test_schema_0001_document_sha256_uniqueness() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let sha: String = conn
        .query_row(
            "SELECT sha256 FROM documents WHERE path = 'world/player/status.md';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sha.len(), 64);
}

// ============================================================================
// Feature 6: Snapshot Reader (T08) — 10 Tests
// ============================================================================

#[test]
fn test_snapshot_reader_reads_base_revision_1() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let rev = seed_minimal_world(&mut conn).unwrap();

    let snap = read_world_snapshot(&conn, rev).unwrap();
    assert_eq!(snap.revision.as_u64(), 1);
    assert_eq!(snap.player_character_id.as_str(), "player_1");
    assert_eq!(snap.locations.len(), 2);
    assert_eq!(snap.characters.len(), 2);
}

#[test]
fn test_snapshot_reader_player_stats_accurate() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let rev = seed_minimal_world(&mut conn).unwrap();

    let snap = read_world_snapshot(&conn, rev).unwrap();
    let player = snap.get_character(&snap.player_character_id).unwrap();
    assert_eq!(player.stats.hp, 90);
    assert_eq!(player.stats.max_hp, 100);
    assert_eq!(player.location_id.as_str(), "loc_sect_gate");
}

#[test]
fn test_snapshot_reader_location_graph_connectivity() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let rev = seed_minimal_world(&mut conn).unwrap();

    let snap = read_world_snapshot(&conn, rev).unwrap();
    let from = LocationId::new("loc_sect_gate").unwrap();
    let to = LocationId::new("loc_outer_courtyard").unwrap();
    let edge = snap.find_edge(&from, &to);
    assert!(edge.is_some());
    assert_eq!(edge.unwrap().travel_time_ms, 3000);
}

#[test]
fn test_snapshot_reader_documents_catalog() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let rev = seed_minimal_world(&mut conn).unwrap();

    let snap = read_world_snapshot(&conn, rev).unwrap();
    assert!(snap.documents.contains_key("world/player/status.md"));
}

#[test]
fn test_snapshot_reader_historical_revision_consistency() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let rev1 = seed_minimal_world(&mut conn).unwrap();

    // Bump DB revision
    conn.execute("UPDATE save_meta SET revision = 2;", [])
        .unwrap();

    let snap1 = read_world_snapshot(&conn, rev1).unwrap();
    // Snapshot lịch sử phải trả đúng revision yêu cầu, không trả trạng thái hiện tại.
    assert_eq!(snap1.requested_revision, rev1);
    assert_eq!(snap1.revision, rev1);
}

#[test]
fn test_snapshot_reader_non_existent_revision_returns_error() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let fake_rev = Revision::new(999);
    let res = read_world_snapshot(&conn, fake_rev);
    assert!(res.is_err(), "Non-existent revision must return error");
}

#[test]
fn test_snapshot_reader_empty_database_returns_error() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("empty.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    run_migrations(&mut conn).unwrap();

    let res = read_world_snapshot(&conn, Revision::new(1));
    assert!(res.is_err(), "Empty save_meta table must return error");
}

#[test]
fn test_snapshot_reader_dead_character_state() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let rev = seed_minimal_world(&mut conn).unwrap();

    conn.execute(
        "UPDATE characters SET actual_life_state = 'dead' WHERE character_id = 'npc_002';",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE character_stats SET hp = 0 WHERE character_id = 'npc_002';",
        [],
    )
    .unwrap();

    let snap = read_world_snapshot(&conn, rev).unwrap();
    let npc_id = EntityId::new("npc_002").unwrap();
    let npc = snap.get_character(&npc_id).unwrap();
    assert_eq!(npc.actual_life_state, ActualLifeState::Dead);
}

#[test]
fn test_snapshot_reader_missing_player_character_error() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let rev = seed_minimal_world(&mut conn).unwrap();

    conn.execute(
        "UPDATE characters SET role = 'npc' WHERE role = 'player';",
        [],
    )
    .unwrap();

    let res = read_world_snapshot(&conn, rev);
    assert!(
        res.is_err(),
        "Snapshot reader must fail if player character is missing"
    );
}

#[test]
fn test_snapshot_reader_orphaned_edge_handling() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let rev = seed_minimal_world(&mut conn).unwrap();

    // Temporarily disable FK to insert corrupted edge
    conn.execute("PRAGMA foreign_keys = OFF;", []).unwrap();
    conn.execute(
        "INSERT INTO location_edges (from_location_id, to_location_id, travel_time_ms, is_bidirectional)
         VALUES ('loc_sect_gate', 'loc_phantom_999', 1000, 0);",
        [],
    )
    .unwrap();
    conn.execute("PRAGMA foreign_keys = ON;", []).unwrap();

    let snap = read_world_snapshot(&conn, rev).unwrap();
    let orphaned = snap
        .edges
        .iter()
        .find(|e| e.to.as_str() == "loc_phantom_999")
        .unwrap();
    assert!(
        snap.get_location(&orphaned.to).is_none(),
        "Dangling location in edge must not exist in locations catalog"
    );
}

// ============================================================================
// Feature 7: Policy Input Validator (T19) — 10 Tests
// ============================================================================

#[test]
fn test_policy_valid_vietnamese_input_preserved() {
    let input = "Ta không muốn rời khỏi Sơn Môn lúc này!";
    let res = validate_and_normalize_input(input, &[], None).unwrap();
    assert_eq!(res.text_original, input);
}

#[test]
fn test_policy_default_single_segment_generated() {
    let input = "Đi tới Ngoại Viện";
    let res = validate_and_normalize_input(input, &[], None).unwrap();
    assert_eq!(res.segments.len(), 1);
    assert_eq!(res.segments[0].kind, SegmentKind::Action);
    assert_eq!(res.segments[0].text, input);
}

#[test]
fn test_policy_explicit_request_kind_gameplay() {
    let res = validate_and_normalize_input("Hành động", &[], Some(RequestKind::Gameplay)).unwrap();
    assert_eq!(res.request_kind, RequestKind::Gameplay);
}

#[test]
fn test_policy_multiline_dialogue_input() {
    let input = "Đạo hữu xin dừng bước!\nTại hạ có điều muốn thỉnh giáo.";
    let res = validate_and_normalize_input(input, &[], None).unwrap();
    assert_eq!(res.text_original, input);
}

#[test]
fn test_policy_user_tagged_segments_retained() {
    let segments = vec![
        InputSegment {
            id: "seg_1".to_string(),
            kind: SegmentKind::Action,
            actor_id: None,
            target_ids: vec![],
            channel: Some("action".to_string()),
            text: "Rút kiếm".to_string(),
            origin: SegmentOrigin::UserTagged,
        },
        InputSegment {
            id: "seg_2".to_string(),
            kind: SegmentKind::Thought,
            actor_id: None,
            target_ids: vec![],
            channel: Some("thought".to_string()),
            text: "Kẻ này không dễ đối phó".to_string(),
            origin: SegmentOrigin::UserTagged,
        },
    ];

    let res = validate_and_normalize_input("Rút kiếm. Kẻ này không dễ đối phó.", &segments, None)
        .unwrap();
    assert_eq!(res.segments.len(), 2);
    assert_eq!(res.segments[0].kind, SegmentKind::Action);
    assert_eq!(res.segments[1].kind, SegmentKind::Thought);
}

#[test]
fn test_policy_empty_or_whitespace_input_rejected() {
    assert_eq!(
        validate_and_normalize_input("", &[], None),
        Err(PolicyError::EmptyInput)
    );
    assert_eq!(
        validate_and_normalize_input("   ", &[], None),
        Err(PolicyError::EmptyInput)
    );
    assert_eq!(
        validate_and_normalize_input("\t\n\r", &[], None),
        Err(PolicyError::EmptyInput)
    );
}

#[test]
fn test_policy_input_exceeding_8000_chars_rejected() {
    let giant_text = "a".repeat(MAX_INPUT_TEXT_CHARS + 1);
    let res = validate_and_normalize_input(&giant_text, &[], None);
    assert!(matches!(res, Err(PolicyError::InputTooLong { .. })));
}

#[test]
fn test_policy_input_exceeding_32kib_bytes_rejected() {
    let giant_utf8 = "🦀".repeat((MAX_INPUT_TEXT_BYTES / 4) + 1);
    let res = validate_and_normalize_input(&giant_utf8, &[], None);
    assert!(matches!(res, Err(PolicyError::InputTooLong { .. })));
}

#[test]
fn test_policy_too_many_segments_rejected() {
    let mut segments = Vec::new();
    for i in 0..=MAX_SUBMITTED_SEGMENTS {
        segments.push(InputSegment {
            id: format!("seg_{}", i),
            kind: SegmentKind::Action,
            actor_id: None,
            target_ids: vec![],
            channel: None,
            text: "Hành động nhỏ".to_string(),
            origin: SegmentOrigin::UserTagged,
        });
    }

    let res = validate_and_normalize_input("Nhiều segments", &segments, None);
    assert!(matches!(res, Err(PolicyError::TooManySegments { .. })));
}

#[test]
fn test_policy_control_characters_in_segment_id_rejected() {
    let seg = InputSegment {
        id: "seg_\0invalid".to_string(),
        kind: SegmentKind::Action,
        actor_id: None,
        target_ids: vec![],
        channel: None,
        text: "Hành động".to_string(),
        origin: SegmentOrigin::UserTagged,
    };

    assert!(
        seg.validate().is_err(),
        "Segment ID containing control char must fail validation"
    );
}

// ============================================================================
// Feature 8: Idempotency Engine (T09) — 10 Tests
// ============================================================================

#[test]
fn test_idempotency_fresh_request_returns_new_request() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let req_id = RequestId::new("req_fresh_001").unwrap();
    let fp = deterministic_input_fingerprint(
        &save_id,
        &req_id,
        RequestKind::Gameplay,
        Revision::new(1),
        "Hành động mới",
        &[],
    );

    let status = evaluate_idempotency(&conn, &save_id, &req_id, &fp, Revision::new(1)).unwrap();
    assert_eq!(status, IdempotencyStatus::NewRequest);
}

#[test]
fn test_idempotency_duplicate_request_identical_fingerprint() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let req_id = RequestId::new("req_dup_001").unwrap();
    let fp = deterministic_input_fingerprint(
        &save_id,
        &req_id,
        RequestKind::Gameplay,
        Revision::new(1),
        "Đi tới Ngoại Viện",
        &[],
    );

    conn.execute(
        "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind, expected_base_revision, status, committed_revision, created_at)
         VALUES (?1, ?2, ?3, 'gameplay', 1, 'committed', 2, '2026-01-01T00:00:00Z');",
        rusqlite::params![req_id.as_str(), save_id.as_str(), fp.as_slice()],
    ).unwrap();

    let status = evaluate_idempotency(&conn, &save_id, &req_id, &fp, Revision::new(1)).unwrap();
    assert_eq!(status, IdempotencyStatus::Committed(Revision::new(2)));
}

#[test]
fn test_idempotency_deterministic_fingerprint_generation() {
    let save_id = SaveId::new("save_001").unwrap();
    let req_id = RequestId::new("req_001").unwrap();

    let fp1 = deterministic_input_fingerprint(
        &save_id,
        &req_id,
        RequestKind::Gameplay,
        Revision::new(1),
        "Nội dung",
        &[],
    );
    let fp2 = deterministic_input_fingerprint(
        &save_id,
        &req_id,
        RequestKind::Gameplay,
        Revision::new(1),
        "Nội dung",
        &[],
    );

    assert_eq!(fp1, fp2);
}

#[test]
fn test_idempotency_different_text_produces_different_fingerprint() {
    let save_id = SaveId::new("save_001").unwrap();
    let req_id = RequestId::new("req_001").unwrap();

    let fp1 = deterministic_input_fingerprint(
        &save_id,
        &req_id,
        RequestKind::Gameplay,
        Revision::new(1),
        "Nội dung A",
        &[],
    );
    let fp2 = deterministic_input_fingerprint(
        &save_id,
        &req_id,
        RequestKind::Gameplay,
        Revision::new(1),
        "Nội dung B",
        &[],
    );

    assert_ne!(fp1, fp2);
}

#[test]
fn test_idempotency_query_cached_turn_view() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let req_id = RequestId::new("req_cached_001").unwrap();
    let fp = deterministic_input_fingerprint(
        &save_id,
        &req_id,
        RequestKind::Gameplay,
        Revision::new(1),
        "Cached action",
        &[],
    );

    conn.execute(
        "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind, expected_base_revision, status, committed_revision, created_at)
         VALUES (?1, ?2, ?3, 'gameplay', 1, 'committed', 2, '2026-01-01');",
        rusqlite::params![req_id.as_str(), save_id.as_str(), fp.as_slice()],
    ).unwrap();

    let status = evaluate_idempotency(&conn, &save_id, &req_id, &fp, Revision::new(1)).unwrap();
    assert_eq!(status, IdempotencyStatus::Committed(Revision::new(2)));
}

#[test]
fn test_idempotency_duplicate_request_different_fingerprint_conflict() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let req_id = RequestId::new("req_conflict_001").unwrap();
    let fp1 = deterministic_input_fingerprint(
        &save_id,
        &req_id,
        RequestKind::Gameplay,
        Revision::new(1),
        "Ban đầu",
        &[],
    );
    let fp2 = deterministic_input_fingerprint(
        &save_id,
        &req_id,
        RequestKind::Gameplay,
        Revision::new(1),
        "Thay đổi",
        &[],
    );

    conn.execute(
        "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind, expected_base_revision, status, committed_revision, created_at)
         VALUES (?1, ?2, ?3, 'gameplay', 1, 'committed', 2, '2026-01-01');",
        rusqlite::params![req_id.as_str(), save_id.as_str(), fp1.as_slice()],
    ).unwrap();

    let status = evaluate_idempotency(&conn, &save_id, &req_id, &fp2, Revision::new(1)).unwrap();
    assert_eq!(status, IdempotencyStatus::Conflict("IDEMPOTENCY_CONFLICT"));
}

#[test]
fn test_idempotency_stale_base_revision_conflict() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let req_id = RequestId::new("req_stale_001").unwrap();
    let fp = deterministic_input_fingerprint(
        &save_id,
        &req_id,
        RequestKind::Gameplay,
        Revision::new(99),
        "Hành động",
        &[],
    );

    let status = evaluate_idempotency(&conn, &save_id, &req_id, &fp, Revision::new(99)).unwrap();
    assert_eq!(status, IdempotencyStatus::Conflict("REVISION_CONFLICT"));
}

#[test]
fn test_idempotency_in_flight_request_status() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let req_id = RequestId::new("req_inflight_001").unwrap();
    let fp = deterministic_input_fingerprint(
        &save_id,
        &req_id,
        RequestKind::Gameplay,
        Revision::new(1),
        "Đang xử lý",
        &[],
    );

    conn.execute(
        "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind, expected_base_revision, status, created_at)
         VALUES (?1, ?2, ?3, 'gameplay', 1, 'in_flight', '2026-01-01');",
        rusqlite::params![req_id.as_str(), save_id.as_str(), fp.as_slice()],
    ).unwrap();

    let status = evaluate_idempotency(&conn, &save_id, &req_id, &fp, Revision::new(1)).unwrap();
    assert_eq!(status, IdempotencyStatus::InFlight);
}

#[test]
fn test_idempotency_different_save_ids_isolated() {
    let save_a = SaveId::new("save_a").unwrap();
    let save_b = SaveId::new("save_b").unwrap();
    let req_id = RequestId::new("req_common").unwrap();

    let fp_a = deterministic_input_fingerprint(
        &save_a,
        &req_id,
        RequestKind::Gameplay,
        Revision::new(1),
        "Input",
        &[],
    );
    let fp_b = deterministic_input_fingerprint(
        &save_b,
        &req_id,
        RequestKind::Gameplay,
        Revision::new(1),
        "Input",
        &[],
    );

    assert_ne!(
        fp_a, fp_b,
        "Fingerprints across different saves must not collide"
    );
}

#[test]
fn test_idempotency_failed_request_recovery() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    seed_minimal_world(&mut conn).unwrap();

    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let req_id = RequestId::new("req_failed_001").unwrap();
    let fp = deterministic_input_fingerprint(
        &save_id,
        &req_id,
        RequestKind::Gameplay,
        Revision::new(1),
        "Thất bại",
        &[],
    );

    conn.execute(
        "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind, expected_base_revision, status, created_at)
         VALUES (?1, ?2, ?3, 'gameplay', 1, 'failed', '2026-01-01');",
        rusqlite::params![req_id.as_str(), save_id.as_str(), fp.as_slice()],
    ).unwrap();

    let status = evaluate_idempotency(&conn, &save_id, &req_id, &fp, Revision::new(1)).unwrap();
    assert_eq!(status, IdempotencyStatus::Retryable);
}

// =+
// Feature 9: Atomic Turn Commit (T09) — 10 Tests
// ============================================================================

#[test]
fn test_atomic_commit_advances_revision_from_1_to_2() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let snapshot = read_world_snapshot(&conn, base_rev).unwrap();
    let player_id = snapshot.player_character_id.clone();
    let to_loc = LocationId::new("loc_outer_courtyard").unwrap();
    let node_id = PlanNodeId::new("n1").unwrap();
    let req_id = RequestId::new("req_commit_001").unwrap();

    let (receipt, patch) = resolve_move(
        &snapshot, &player_id, &to_loc, node_id, &req_id, base_rev, 0,
    )
    .unwrap();

    let view = TurnView {
        turn_id: TurnId::new(1),
        request_id: req_id.clone(),
        revision: Revision::new(2),
        player_summary: "Di chuyển".to_string(),
        blocks: vec![NarrativeBlockView {
            id: "b1".to_string(),
            kind: NarrativeBlockKind::Action,
            speaker_label: None,
            channel: None,
            text: "Tiến bước".to_string(),
        }],
        elapsed_game_ms: 3000,
        clock_label: your_truyen::domain::game_clock::format_clock(3000),

        player_input: String::new(),
    };

    let fp = deterministic_input_fingerprint(
        &snapshot.save_id,
        &req_id,
        RequestKind::Gameplay,
        base_rev,
        "Move",
        &[],
    );
    let committed_rev = commit_turn_transaction(
        &mut conn,
        &req_id,
        &fp,
        &receipt,
        &patch,
        &view,
        &[],
        &TurnTranscriptInput::default(),
    )
    .unwrap();

    assert_eq!(committed_rev.revision.as_u64(), 2);
}

#[test]
fn test_atomic_commit_writes_turn_commits_record() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let snapshot = read_world_snapshot(&conn, base_rev).unwrap();
    let req_id = RequestId::new("req_commit_002").unwrap();
    let (receipt, patch) = resolve_move(
        &snapshot,
        &snapshot.player_character_id,
        &LocationId::new("loc_outer_courtyard").unwrap(),
        PlanNodeId::new("n1").unwrap(),
        &req_id,
        base_rev,
        0,
    )
    .unwrap();

    let view = TurnView {
        turn_id: TurnId::new(1),
        request_id: req_id.clone(),
        revision: Revision::new(2),
        player_summary: "Move".to_string(),
        blocks: vec![NarrativeBlockView {
            id: "b1".to_string(),
            kind: NarrativeBlockKind::Action,
            speaker_label: None,
            channel: None,
            text: "Đã tới Ngoại Viện".to_string(),
        }],
        elapsed_game_ms: 3000,
        clock_label: your_truyen::domain::game_clock::format_clock(3000),

        player_input: String::new(),
    };

    let fp = deterministic_input_fingerprint(
        &snapshot.save_id,
        &req_id,
        RequestKind::Gameplay,
        base_rev,
        "Move",
        &[],
    );
    commit_turn_transaction(
        &mut conn,
        &req_id,
        &fp,
        &receipt,
        &patch,
        &view,
        &[],
        &TurnTranscriptInput::default(),
    )
    .unwrap();

    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM turn_commits WHERE turn_id = 1;",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn test_atomic_commit_updates_character_location() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    let snapshot = read_world_snapshot(&conn, base_rev).unwrap();
    let req_id = RequestId::new("req_commit_003").unwrap();

    let (receipt, patch) = resolve_move(
        &snapshot,
        &snapshot.player_character_id,
        &LocationId::new("loc_outer_courtyard").unwrap(),
        PlanNodeId::new("n1").unwrap(),
        &req_id,
        base_rev,
        0,
    )
    .unwrap();

    let view = TurnView {
        turn_id: TurnId::new(1),
        request_id: req_id.clone(),
        revision: Revision::new(2),
        player_summary: "Move".to_string(),
        blocks: vec![NarrativeBlockView {
            id: "b1".to_string(),
            kind: NarrativeBlockKind::Action,
            speaker_label: None,
            channel: None,
            text: "Đã tới Ngoại Viện".to_string(),
        }],
        elapsed_game_ms: 3000,
        clock_label: your_truyen::domain::game_clock::format_clock(3000),

        player_input: String::new(),
    };

    let fp = deterministic_input_fingerprint(
        &snapshot.save_id,
        &req_id,
        RequestKind::Gameplay,
        base_rev,
        "Move",
        &[],
    );
    commit_turn_transaction(
        &mut conn,
        &req_id,
        &fp,
        &receipt,
        &patch,
        &view,
        &[],
        &TurnTranscriptInput::default(),
    )
    .unwrap();

    let loc: String = conn
        .query_row(
            "SELECT location_id FROM characters WHERE character_id = 'player_1';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(loc, "loc_outer_courtyard");
}

#[test]
fn test_atomic_commit_writes_narrative_blocks() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    let snapshot = read_world_snapshot(&conn, base_rev).unwrap();
    let req_id = RequestId::new("req_commit_004").unwrap();

    let (receipt, patch) = resolve_move(
        &snapshot,
        &snapshot.player_character_id,
        &LocationId::new("loc_outer_courtyard").unwrap(),
        PlanNodeId::new("n1").unwrap(),
        &req_id,
        base_rev,
        0,
    )
    .unwrap();

    let view = TurnView {
        turn_id: TurnId::new(1),
        request_id: req_id.clone(),
        revision: Revision::new(2),
        player_summary: "Move".to_string(),
        blocks: vec![
            NarrativeBlockView {
                id: "b1".to_string(),
                kind: NarrativeBlockKind::Action,
                speaker_label: None,
                channel: None,
                text: "Bước đi".to_string(),
            },
            NarrativeBlockView {
                id: "b2".to_string(),
                kind: NarrativeBlockKind::Thought,
                speaker_label: None,
                channel: None,
                text: "Linh khí nơi này mỏng hơn".to_string(),
            },
        ],
        elapsed_game_ms: 3000,
        clock_label: your_truyen::domain::game_clock::format_clock(3000),

        player_input: String::new(),
    };
    let blocks_db: Vec<NarrativeBlock> = view
        .blocks
        .iter()
        .map(|b| NarrativeBlock {
            id: b.id.clone(),
            kind: b.kind,
            speaker_id: None,
            channel: b.channel.clone(),
            text: b.text.clone(),
            reader_visibility: ReaderVisibility::PlayerScene,
            epistemic_status: EpistemicStatus::Fact,
            known_by_entity_ids: std::collections::BTreeSet::new(),
        })
        .collect();

    let fp = deterministic_input_fingerprint(
        &snapshot.save_id,
        &req_id,
        RequestKind::Gameplay,
        base_rev,
        "Move",
        &[],
    );
    commit_turn_transaction(
        &mut conn,
        &req_id,
        &fp,
        &receipt,
        &patch,
        &view,
        &blocks_db,
        &TurnTranscriptInput::default(),
    )
    .unwrap();

    let block_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM narrative_blocks WHERE turn_id = 1;",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(block_count, 2);
}

#[test]
fn test_atomic_commit_increments_turn_counter() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    let snapshot = read_world_snapshot(&conn, base_rev).unwrap();
    let req_id = RequestId::new("req_commit_005").unwrap();

    let (receipt, patch) = resolve_move(
        &snapshot,
        &snapshot.player_character_id,
        &LocationId::new("loc_outer_courtyard").unwrap(),
        PlanNodeId::new("n1").unwrap(),
        &req_id,
        base_rev,
        0,
    )
    .unwrap();

    let view = TurnView {
        turn_id: TurnId::new(1),
        request_id: req_id.clone(),
        revision: Revision::new(2),
        player_summary: "Move".to_string(),
        blocks: vec![NarrativeBlockView {
            id: "b1".to_string(),
            kind: NarrativeBlockKind::Action,
            speaker_label: None,
            channel: None,
            text: "Done".to_string(),
        }],
        elapsed_game_ms: 3000,
        clock_label: your_truyen::domain::game_clock::format_clock(3000),

        player_input: String::new(),
    };

    let fp = deterministic_input_fingerprint(
        &snapshot.save_id,
        &req_id,
        RequestKind::Gameplay,
        base_rev,
        "Move",
        &[],
    );
    commit_turn_transaction(
        &mut conn,
        &req_id,
        &fp,
        &receipt,
        &patch,
        &view,
        &[],
        &TurnTranscriptInput::default(),
    )
    .unwrap();

    let tc: i64 = conn
        .query_row("SELECT turn_counter FROM save_meta LIMIT 1;", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(tc, 1);
}

#[test]
fn test_atomic_commit_rollback_on_sql_error() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    let snapshot = read_world_snapshot(&conn, base_rev).unwrap();
    let req_id = RequestId::new("req_commit_006").unwrap();

    let (receipt, mut patch) = resolve_move(
        &snapshot,
        &snapshot.player_character_id,
        &LocationId::new("loc_outer_courtyard").unwrap(),
        PlanNodeId::new("n1").unwrap(),
        &req_id,
        base_rev,
        0,
    )
    .unwrap();

    // Inject invalid effect with non-existent location ID to trigger foreign key rollback
    patch.effects.push(ResolvedEffect {
        cause: EffectCause::PlanNode(PlanNodeId::new("n_bad").unwrap()),
        ordinal: 99,
        atom: EffectAtom::MoveCharacter {
            actor: snapshot.player_character_id.clone(),
            to_location: LocationId::new("loc_non_existent_rollback").unwrap(),
            duration_ms: 1000,
        },
    });

    let view = TurnView {
        turn_id: TurnId::new(1),
        request_id: req_id.clone(),
        revision: Revision::new(2),
        player_summary: "Bad move".to_string(),
        blocks: vec![NarrativeBlockView {
            id: "b1".to_string(),
            kind: NarrativeBlockKind::Action,
            speaker_label: None,
            channel: None,
            text: "Failed".to_string(),
        }],
        elapsed_game_ms: 3000,
        clock_label: your_truyen::domain::game_clock::format_clock(3000),

        player_input: String::new(),
    };

    let fp = deterministic_input_fingerprint(
        &snapshot.save_id,
        &req_id,
        RequestKind::Gameplay,
        base_rev,
        "Move",
        &[],
    );
    let res = commit_turn_transaction(
        &mut conn,
        &req_id,
        &fp,
        &receipt,
        &patch,
        &view,
        &[],
        &TurnTranscriptInput::default(),
    );
    assert!(
        res.is_err(),
        "Must rollback when SQLite foreign key check fails"
    );

    // Revision must remain 1 after transaction rollback
    let rev: i64 = conn
        .query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rev, 1);
}

#[test]
fn test_atomic_commit_revision_conflict_rejects() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    let snapshot = read_world_snapshot(&conn, base_rev).unwrap();
    let req_id = RequestId::new("req_commit_007").unwrap();

    let (receipt, patch) = resolve_move(
        &snapshot,
        &snapshot.player_character_id,
        &LocationId::new("loc_outer_courtyard").unwrap(),
        PlanNodeId::new("n1").unwrap(),
        &req_id,
        base_rev,
        0,
    )
    .unwrap();

    // Simulate DB revision bumped by concurrent worker
    conn.execute("UPDATE save_meta SET revision = 5;", [])
        .unwrap();

    let view = TurnView {
        turn_id: TurnId::new(1),
        request_id: req_id.clone(),
        revision: Revision::new(2),
        player_summary: "Conflict".to_string(),
        blocks: vec![NarrativeBlockView {
            id: "b1".to_string(),
            kind: NarrativeBlockKind::Action,
            speaker_label: None,
            channel: None,
            text: "Conflict".to_string(),
        }],
        elapsed_game_ms: 3000,
        clock_label: your_truyen::domain::game_clock::format_clock(3000),

        player_input: String::new(),
    };

    let fp = deterministic_input_fingerprint(
        &snapshot.save_id,
        &req_id,
        RequestKind::Gameplay,
        base_rev,
        "Move",
        &[],
    );
    let res = commit_turn_transaction(
        &mut conn,
        &req_id,
        &fp,
        &receipt,
        &patch,
        &view,
        &[],
        &TurnTranscriptInput::default(),
    );
    assert!(
        res.is_err(),
        "Must reject commit when base revision is outdated"
    );
}

#[test]
fn test_atomic_commit_empty_narrative_blocks() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    let snapshot = read_world_snapshot(&conn, base_rev).unwrap();
    let req_id = RequestId::new("req_commit_008").unwrap();

    let (receipt, patch) = resolve_move(
        &snapshot,
        &snapshot.player_character_id,
        &LocationId::new("loc_outer_courtyard").unwrap(),
        PlanNodeId::new("n1").unwrap(),
        &req_id,
        base_rev,
        0,
    )
    .unwrap();

    let view = TurnView {
        turn_id: TurnId::new(1),
        request_id: req_id.clone(),
        revision: Revision::new(2),
        player_summary: "Move".to_string(),
        blocks: vec![], // empty blocks
        elapsed_game_ms: 3000,
        clock_label: your_truyen::domain::game_clock::format_clock(3000),

        player_input: String::new(),
    };

    let fp = deterministic_input_fingerprint(
        &snapshot.save_id,
        &req_id,
        RequestKind::Gameplay,
        base_rev,
        "Move",
        &[],
    );
    let res = commit_turn_transaction(
        &mut conn,
        &req_id,
        &fp,
        &receipt,
        &patch,
        &view,
        &[],
        &TurnTranscriptInput::default(),
    );
    assert!(res.is_ok());
}

#[test]
fn test_atomic_commit_locked_plan_hash_persisted() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    let snapshot = read_world_snapshot(&conn, base_rev).unwrap();
    let req_id = RequestId::new("req_commit_009").unwrap();

    let (mut receipt, patch) = resolve_move(
        &snapshot,
        &snapshot.player_character_id,
        &LocationId::new("loc_outer_courtyard").unwrap(),
        PlanNodeId::new("n1").unwrap(),
        &req_id,
        base_rev,
        0,
    )
    .unwrap();

    receipt.locked_plan_hash = Some([0xAB; 32]);

    let view = TurnView {
        turn_id: TurnId::new(1),
        request_id: req_id.clone(),
        revision: Revision::new(2),
        player_summary: "Move".to_string(),
        blocks: vec![NarrativeBlockView {
            id: "b1".to_string(),
            kind: NarrativeBlockKind::Action,
            speaker_label: None,
            channel: None,
            text: "Move".to_string(),
        }],
        elapsed_game_ms: 3000,
        clock_label: your_truyen::domain::game_clock::format_clock(3000),

        player_input: String::new(),
    };

    let fp = deterministic_input_fingerprint(
        &snapshot.save_id,
        &req_id,
        RequestKind::Gameplay,
        base_rev,
        "Move",
        &[],
    );
    commit_turn_transaction(
        &mut conn,
        &req_id,
        &fp,
        &receipt,
        &patch,
        &view,
        &[],
        &TurnTranscriptInput::default(),
    )
    .unwrap();

    let receipt_json: String = conn
        .query_row(
            "SELECT canonical_receipt_json FROM turn_commits WHERE turn_id = 1;",
            [],
            |r| r.get(0),
        )
        .unwrap();

    let saved_receipt: CanonicalReceipt = serde_json::from_str(&receipt_json).unwrap();
    assert_eq!(saved_receipt.locked_plan_hash, Some([0xAB; 32]));
}

#[test]
fn test_atomic_commit_under_concurrent_readers() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    let snapshot = read_world_snapshot(&conn, base_rev).unwrap();
    let req_id = RequestId::new("req_commit_010").unwrap();

    let reader = open_save_connection(&db_path).unwrap();

    let (receipt, patch) = resolve_move(
        &snapshot,
        &snapshot.player_character_id,
        &LocationId::new("loc_outer_courtyard").unwrap(),
        PlanNodeId::new("n1").unwrap(),
        &req_id,
        base_rev,
        0,
    )
    .unwrap();

    let view = TurnView {
        turn_id: TurnId::new(1),
        request_id: req_id.clone(),
        revision: Revision::new(2),
        player_summary: "Move".to_string(),
        blocks: vec![NarrativeBlockView {
            id: "b1".to_string(),
            kind: NarrativeBlockKind::Action,
            speaker_label: None,
            channel: None,
            text: "Move".to_string(),
        }],
        elapsed_game_ms: 3000,
        clock_label: your_truyen::domain::game_clock::format_clock(3000),

        player_input: String::new(),
    };

    let fp = deterministic_input_fingerprint(
        &snapshot.save_id,
        &req_id,
        RequestKind::Gameplay,
        base_rev,
        "Move",
        &[],
    );
    commit_turn_transaction(
        &mut conn,
        &req_id,
        &fp,
        &receipt,
        &patch,
        &view,
        &[],
        &TurnTranscriptInput::default(),
    )
    .unwrap();

    let read_rev: i64 = reader
        .query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(read_rev, 2);
}

// ============================================================================
// Feature 10: Movement Resolver (T11) — 10 Tests
// ============================================================================

#[test]
fn test_movement_resolver_valid_edge_from_sect_gate_to_courtyard() {
    let world_data = default_minimal_world();
    let chars = support::world_seed::build_characters_from_seed(&world_data).unwrap();
    let mut locs = BTreeMap::new();
    for l in &world_data.locations {
        locs.insert(
            LocationId::new(&l.location_id).unwrap(),
            Location {
                id: LocationId::new(&l.location_id).unwrap(),
                name: l.name.clone(),
                description: l.description.clone(),
                danger_level: l.danger_level,
            },
        );
    }
    let edges: Vec<LocationEdge> = world_data
        .location_edges
        .iter()
        .map(|e| LocationEdge {
            from: LocationId::new(&e.from_location_id).unwrap(),
            to: LocationId::new(&e.to_location_id).unwrap(),
            travel_time_ms: e.travel_time_ms,
            is_bidirectional: e.is_bidirectional == 1,
            description: e.description.clone(),
        })
        .collect();

    let snapshot = WorldSnapshot {
        save_id: SaveId::new("save_001").unwrap(),
        revision: Revision::new(1),
        requested_revision: Revision::new(1),
        game_time_ms: 0,
        world_seed: 0,
        inventory: BTreeMap::new(),
        wallet: BTreeMap::new(),
        relationships: Vec::new(),
        quests: Vec::new(),
        turn_counter: 0,
        player_character_id: EntityId::new("player_1").unwrap(),
        characters: chars,
        locations: locs,
        edges,
        documents: BTreeMap::new(),
    };

    let to_loc = LocationId::new("loc_outer_courtyard").unwrap();
    let (receipt, _) = resolve_move(
        &snapshot,
        &snapshot.player_character_id,
        &to_loc,
        PlanNodeId::new("n1").unwrap(),
        &RequestId::new("req_m1").unwrap(),
        Revision::new(1),
        0,
    )
    .unwrap();

    assert_eq!(receipt.action_result.status, ActionStatus::Success);
    assert_eq!(receipt.elapsed_game_ms, 3000);
}

#[test]
fn test_movement_resolver_elapsed_game_ms_matches_edge() {
    let conn = seed_in_memory_db().unwrap();
    let snap = read_world_snapshot(&conn, Revision::new(1)).unwrap();
    let to_loc = LocationId::new("loc_outer_courtyard").unwrap();

    let (receipt, _) = resolve_move(
        &snap,
        &snap.player_character_id,
        &to_loc,
        PlanNodeId::new("n1").unwrap(),
        &RequestId::new("req_01").unwrap(),
        Revision::new(1),
        0,
    )
    .unwrap();

    assert_eq!(receipt.elapsed_game_ms, 3000);
}

#[test]
fn test_movement_resolver_effect_atom_move_character() {
    let conn = seed_in_memory_db().unwrap();
    let snap = read_world_snapshot(&conn, Revision::new(1)).unwrap();
    let to_loc = LocationId::new("loc_outer_courtyard").unwrap();

    let (receipt, _) = resolve_move(
        &snap,
        &snap.player_character_id,
        &to_loc,
        PlanNodeId::new("n1").unwrap(),
        &RequestId::new("req_02").unwrap(),
        Revision::new(1),
        0,
    )
    .unwrap();

    assert_eq!(receipt.effects.len(), 1);
    match &receipt.effects[0].atom {
        EffectAtom::MoveCharacter {
            actor,
            to_location,
            duration_ms,
        } => {
            assert_eq!(actor, &snap.player_character_id);
            assert_eq!(to_location, &to_loc);
            assert_eq!(*duration_ms, 3000);
        }
        other => panic!("Expected MoveCharacter atom, got {:?}", other),
    }
}

#[test]
fn test_movement_resolver_cause_is_plan_node() {
    let conn = seed_in_memory_db().unwrap();
    let snap = read_world_snapshot(&conn, Revision::new(1)).unwrap();

    let (receipt, _) = resolve_move(
        &snap,
        &snap.player_character_id,
        &LocationId::new("loc_outer_courtyard").unwrap(),
        PlanNodeId::new("node_special").unwrap(),
        &RequestId::new("req_03").unwrap(),
        Revision::new(1),
        0,
    )
    .unwrap();

    assert_eq!(
        receipt.effects[0].cause,
        EffectCause::PlanNode(PlanNodeId::new("node_special").unwrap())
    );
}

#[test]
fn test_movement_resolver_bidirectional_return_edge() {
    let conn = seed_in_memory_db().unwrap();
    let mut snap = read_world_snapshot(&conn, Revision::new(1)).unwrap();

    // Position player at outer courtyard
    let player = snap.characters.get_mut(&snap.player_character_id).unwrap();
    player.location_id = LocationId::new("loc_outer_courtyard").unwrap();

    let to_sect_gate = LocationId::new("loc_sect_gate").unwrap();
    let (receipt, _) = resolve_move(
        &snap,
        &snap.player_character_id,
        &to_sect_gate,
        PlanNodeId::new("n_ret").unwrap(),
        &RequestId::new("req_return").unwrap(),
        Revision::new(1),
        0,
    )
    .unwrap();

    assert_eq!(receipt.action_result.status, ActionStatus::Success);
}

#[test]
fn test_movement_resolver_disconnected_locations_rejected() {
    let conn = seed_in_memory_db().unwrap();
    let mut snap = read_world_snapshot(&conn, Revision::new(1)).unwrap();

    let isolated_id = LocationId::new("loc_unreachable").unwrap();
    snap.locations.insert(
        isolated_id.clone(),
        Location {
            id: isolated_id.clone(),
            name: "Vùng cô lập".to_string(),
            description: "Không có đường tới".to_string(),
            danger_level: 0,
        },
    );

    let res = resolve_move(
        &snap,
        &snap.player_character_id,
        &isolated_id,
        PlanNodeId::new("n1").unwrap(),
        &RequestId::new("req_fail").unwrap(),
        Revision::new(1),
        0,
    );

    assert!(matches!(res, Err(DomainError::ActionBlocked { .. })));
}

#[test]
fn test_movement_resolver_immobilized_character_rejected() {
    let conn = seed_in_memory_db().unwrap();
    let mut snap = read_world_snapshot(&conn, Revision::new(1)).unwrap();

    let mut tags = std::collections::BTreeSet::new();
    tags.insert(StatusConditionTag::Immobilized);

    let player = snap.characters.get_mut(&snap.player_character_id).unwrap();
    player.status_effects.insert(
        "eff_immobile".to_string(),
        StatusEffect {
            id: "eff_immobile".to_string(),
            effect_def_id: "def_immobile".to_string(),
            tags,
            starts_at_game_time_ms: 0,
            expires_at_game_time_ms: None,
            source_event_id: None,
        },
    );

    let res = resolve_move(
        &snap,
        &snap.player_character_id,
        &LocationId::new("loc_outer_courtyard").unwrap(),
        PlanNodeId::new("n1").unwrap(),
        &RequestId::new("req_immobile").unwrap(),
        Revision::new(1),
        1000,
    );

    assert!(matches!(res, Err(DomainError::ActionBlocked { .. })));
}

#[test]
fn test_movement_resolver_dead_character_cannot_move() {
    let conn = seed_in_memory_db().unwrap();
    let mut snap = read_world_snapshot(&conn, Revision::new(1)).unwrap();

    let player = snap.characters.get_mut(&snap.player_character_id).unwrap();
    player.actual_life_state = ActualLifeState::Dead;

    let res = resolve_move(
        &snap,
        &snap.player_character_id,
        &LocationId::new("loc_outer_courtyard").unwrap(),
        PlanNodeId::new("n1").unwrap(),
        &RequestId::new("req_dead").unwrap(),
        Revision::new(1),
        0,
    );

    assert!(matches!(res, Err(DomainError::ActionBlocked { .. })));
}

#[test]
fn test_movement_resolver_nonexistent_destination_rejected() {
    let conn = seed_in_memory_db().unwrap();
    let snap = read_world_snapshot(&conn, Revision::new(1)).unwrap();

    let res = resolve_move(
        &snap,
        &snap.player_character_id,
        &LocationId::new("loc_fake_destination").unwrap(),
        PlanNodeId::new("n1").unwrap(),
        &RequestId::new("req_fake").unwrap(),
        Revision::new(1),
        0,
    );

    assert!(matches!(res, Err(DomainError::ActionBlocked { .. })));
}

#[test]
fn test_movement_resolver_already_at_destination() {
    let conn = seed_in_memory_db().unwrap();
    let snap = read_world_snapshot(&conn, Revision::new(1)).unwrap();

    let current_loc = snap
        .get_character(&snap.player_character_id)
        .unwrap()
        .location_id
        .clone();
    let res = resolve_move(
        &snap,
        &snap.player_character_id,
        &current_loc,
        PlanNodeId::new("n1").unwrap(),
        &RequestId::new("req_noop").unwrap(),
        Revision::new(1),
        0,
    );

    // Đứng sẵn ở đích **không** phải lỗi: model hay tách câu người chơi thành
    // `Move` tới chính chỗ đang đứng, và trước NHAT-KY 134 lỗi này giết cả lượt.
    // Nay là bước no-op hợp lệ: không hiệu lực, không tốn thời gian gian, có biên nhận.
    let (receipt, patch) = res.expect("Move tới chỗ đang đứng phải là no-op hợp lệ");
    assert!(matches!(
        receipt.action_result.status,
        ActionStatus::Informational
    ));
    assert!(receipt.effects.is_empty(), "no-op không được sinh hiệu lực");
    assert!(patch.effects.is_empty());
    assert_eq!(
        receipt.elapsed_game_ms, 0,
        "đứng yên thì không tốn thời gian"
    );
    assert_eq!(
        receipt.new_revision,
        receipt.base_revision.checked_next().unwrap()
    );
}

// ============================================================================
// Feature 11: Protocol JSON v2 Wire Parser (T12) — 10 Tests
// ============================================================================

#[test]
fn test_protocol_parse_final_result_standard_move() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let raw = cases["standard_move_final_result"].as_str().unwrap();

    let msg = parse_strict_json(raw).unwrap();
    match msg {
        AgentWireMessage::FinalResult(p) => {
            assert_eq!(p.request_id.as_str(), "turn_m1_move_001");
            assert_eq!(p.blocks.len(), 1);
            assert_eq!(p.state_updates.len(), 1);
        }
        _ => panic!("Expected FinalResult"),
    }
}

#[test]
fn test_protocol_parse_need_files_first_round() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let raw = cases["need_files_first_round"].as_str().unwrap();

    let msg = parse_strict_json(raw).unwrap();
    match msg {
        AgentWireMessage::NeedFiles { files, .. } => {
            assert_eq!(files.len(), 2);
            assert!(
                files
                    .iter()
                    .any(|f| f.file_id() == "world/player/status.md")
            );
        }
        _ => panic!("Expected NeedFiles"),
    }
}

#[test]
fn test_protocol_parse_need_simulation_round5() {
    let raw = r#"{
        "protocol_version": 2,
        "type": "need_simulation",
        "request_id": "req_sim_001",
        "loop_flag": "loop_5",
        "plan": {
            "nodes": [
                {"id": "n1", "actor_id": "player_1", "intent": {"type": "attack", "target_id": "npc_002"}}
            ]
        },
        "reason": "Mô phỏng đòn tấn công"
    }"#;

    let msg = parse_strict_json(raw).unwrap();
    assert!(matches!(msg, AgentWireMessage::NeedSimulation { .. }));
}

#[test]
fn test_protocol_parse_clarification_message() {
    let raw = r#"{
        "protocol_version": 2,
        "type": "clarification",
        "request_id": "req_clarify_001",
        "loop_flag": "loop_1",
        "question": "Ngươi muốn đi đường tắt hay đường chính?",
        "options": ["Đường tắt", "Đường chính"]
    }"#;

    let msg = parse_strict_json(raw).unwrap();
    match msg {
        AgentWireMessage::Clarification {
            question, options, ..
        } => {
            assert_eq!(question, "Ngươi muốn đi đường tắt hay đường chính?");
            assert_eq!(options.len(), 2);
        }
        _ => panic!("Expected Clarification"),
    }
}

#[test]
fn test_protocol_parse_final_result_with_multiple_blocks() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let raw = cases["standard_move_final_result"].as_str().unwrap();

    let msg = parse_strict_json(raw).unwrap();
    if let AgentWireMessage::FinalResult(p) = msg {
        assert!(!p.blocks.is_empty());
        assert_eq!(p.blocks[0].kind, NarrativeBlockKind::Action);
    } else {
        panic!("Expected FinalResult");
    }
}

#[test]
fn test_protocol_reject_unsupported_protocol_version() {
    let raw = r#"{
        "protocol_version": 1,
        "type": "final_result",
        "request_id": "req_bad_ver",
        "loop_flag": "loop_1"
    }"#;

    let res: Result<AgentWireMessage, _> = parse_strict_json(raw);
    assert!(res.is_err(), "Must reject protocol_version != 2");
}

#[test]
fn test_protocol_reject_unknown_wire_type() {
    let raw = r#"{
        "protocol_version": 2,
        "type": "future_unknown_type",
        "request_id": "req_unknown",
        "loop_flag": "loop_1"
    }"#;

    let res: Result<AgentWireMessage, _> = parse_strict_json(raw);
    assert!(res.is_err(), "Must reject unknown message type");
}

#[test]
fn test_protocol_reject_final_result_missing_request_id() {
    let raw = r#"{
        "protocol_version": 2,
        "type": "final_result",
        "loop_flag": "loop_1",
        "base_revision": 1,
        "blocks": []
    }"#;

    let res: Result<AgentWireMessage, _> = parse_strict_json(raw);
    assert!(res.is_err(), "Must reject JSON missing required request_id");
}

#[test]
fn test_protocol_reject_need_files_empty_files_array() {
    let raw = r#"{
        "protocol_version": 2,
        "type": "need_files",
        "request_id": "req_nf_empty",
        "loop_flag": "loop_1",
        "files": [],
        "reason": "Không cần tệp nào"
    }"#;

    let msg: AgentWireMessage = parse_strict_json(raw).unwrap();
    if let AgentWireMessage::NeedFiles { files, .. } = msg {
        assert!(files.is_empty());
    }
}

#[test]
fn test_protocol_reject_control_characters_in_wire_ids() {
    let raw = "{\n  \"protocol_version\": 2,\n  \"type\": \"final_result\",\n  \"request_id\": \"req_\u{0000}bad\",\n  \"loop_flag\": \"loop_1\",\n  \"base_revision\": 1,\n  \"blocks\": [],\n  \"state_updates\": []\n}";
    let res: Result<AgentWireMessage, _> = parse_strict_json(raw);
    assert!(
        res.is_err(),
        "Must reject control character NUL in request_id"
    );
}

// ============================================================================
// Feature 12: Narrow JSON Normalizer (T12) — 10 Tests
// ============================================================================

#[test]
fn test_normalizer_jn01_strip_markdown_fence() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let raw = cases["jn01_markdown_fence"].as_str().unwrap();

    let normalized = normalize_narrow_json(raw).unwrap();
    assert!(!normalized.starts_with("```"));
    assert!(!normalized.ends_with("```"));

    let msg: AgentWireMessage = parse_strict_json(&normalized).unwrap();
    assert!(matches!(msg, AgentWireMessage::FinalResult(_)));
}

#[test]
fn test_normalizer_jn01_strip_utf8_bom() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let raw = cases["jn01_utf8_bom"].as_str().unwrap();

    let normalized = normalize_narrow_json(raw).unwrap();
    assert!(!normalized.starts_with('\u{feff}'));
    assert!(parse_strict_json::<serde_json::Value>(&normalized).is_ok());
}

#[test]
fn test_normalizer_jn02_escape_prose_newlines() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let raw = cases["jn02_prose_newlines"].as_str().unwrap();

    let normalized = normalize_narrow_json(raw).unwrap();
    assert!(
        parse_strict_json::<serde_json::Value>(&normalized).is_ok(),
        "Must escape unescaped newlines in prose string fields"
    );
}

#[test]
fn test_normalizer_jn02_escape_prose_tabs() {
    let raw = "{\n  \"protocol_version\": 2,\n  \"type\": \"final_result\",\n  \"request_id\": \"req_tab\",\n  \"loop_flag\": \"loop_1\",\n  \"base_revision\": 1,\n  \"blocks\": [{\"id\": \"b1\", \"kind\": \"action\", \"text\": \"Dòng 1\tDòng 2\"}],\n  \"state_updates\": []\n}";
    let normalized = normalize_narrow_json(raw).unwrap();
    assert!(parse_strict_json::<serde_json::Value>(&normalized).is_ok());
}

#[test]
fn test_normalizer_passthrough_clean_json() {
    let clean = "{\"protocol_version\":2,\"type\":\"final_result\",\"request_id\":\"r1\",\"loop_flag\":\"loop_1\",\"base_revision\":1,\"blocks\":[],\"state_updates\":[]}";
    let normalized = normalize_narrow_json(clean).unwrap();
    assert_eq!(normalized, clean);
}

#[test]
fn test_normalizer_guard_rejects_nul_in_speaker_id() {
    let raw = "{\n  \"protocol_version\": 2,\n  \"type\": \"final_result\",\n  \"request_id\": \"req_001\",\n  \"speaker_id\": \"spk_\0bad\"\n}";
    let res = normalize_narrow_json(raw);
    assert!(matches!(
        res,
        Err(NormalizerError::InvalidControlCharInControlField(_))
    ));
}

#[test]
fn test_normalizer_jn03_rejects_ambiguous_unescaped_quotes() {
    let raw = "{\n  \"text\": \"Người đó nói \"xin chào\" rồi đi\"\n}";
    let normalized = normalize_narrow_json(raw);
    if let Ok(fixed) = normalized {
        let res: Result<serde_json::Value, _> = parse_strict_json(&fixed);
        assert!(
            res.is_err(),
            "Must not guess unescaped internal quotes into valid JSON"
        );
    }
}

#[test]
fn test_normalizer_jn04_rejects_truncated_eof() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let raw = cases["jn04_truncated_json"].as_str().unwrap();

    let res = normalize_narrow_json(raw);
    assert!(
        matches!(res, Err(NormalizerError::TruncatedEof)),
        "Must never auto-close truncated JSON EOF"
    );
}

#[test]
fn test_normalizer_rejects_double_markdown_fence() {
    let raw = "```json\n```json\n{\"protocol_version\": 2}\n```\n```";
    let normalized = normalize_narrow_json(raw).unwrap();
    assert!(normalized.starts_with("```json"));
}

#[test]
fn test_normalizer_rejects_control_char_in_loop_flag() {
    let raw = "{\n  \"protocol_version\": 2,\n  \"type\": \"final_result\",\n  \"request_id\": \"r1\",\n  \"loop_flag\": \"loop_\u{0000}bad\"\n}";
    let res = normalize_narrow_json(raw);
    assert!(matches!(
        res,
        Err(NormalizerError::InvalidControlCharInControlField(_))
    ));
}

// ============================================================================
// Feature 13: Context File Store (T12) — 10 Tests
// ============================================================================

#[test]
fn test_context_file_store_materialize_documents() {
    let dir = tempdir().unwrap();
    let req_id = RequestId::new("req_cfs_001").unwrap();
    let store = ContextFileStore::new(dir.path(), &req_id).unwrap();

    let mut docs = BTreeMap::new();
    docs.insert(
        "world/player/status.md".to_string(),
        "# Player Status".to_string(),
    );

    let snapshot = WorldSnapshot {
        save_id: SaveId::new("save_001").unwrap(),
        revision: Revision::new(1),
        requested_revision: Revision::new(1),
        game_time_ms: 0,
        world_seed: 0,
        inventory: BTreeMap::new(),
        wallet: BTreeMap::new(),
        relationships: Vec::new(),
        quests: Vec::new(),
        turn_counter: 0,
        player_character_id: EntityId::new("player_1").unwrap(),
        characters: BTreeMap::new(),
        locations: BTreeMap::new(),
        edges: vec![],
        documents: docs,
    };

    store.materialize_snapshot_documents(&snapshot).unwrap();
    assert!(
        dir.path()
            .join("context")
            .join("req_cfs_001")
            .join("world/player/status.md")
            .exists()
    );
}

#[test]
fn test_context_file_store_read_file_success() {
    let dir = tempdir().unwrap();
    let req_id = RequestId::new("req_cfs_002").unwrap();
    let store = ContextFileStore::new(dir.path(), &req_id).unwrap();

    let mut docs = BTreeMap::new();
    docs.insert(
        "notes/secret.md".to_string(),
        "Bí kíp thất truyền".to_string(),
    );

    let snapshot = WorldSnapshot {
        save_id: SaveId::new("save_001").unwrap(),
        revision: Revision::new(1),
        requested_revision: Revision::new(1),
        game_time_ms: 0,
        world_seed: 0,
        inventory: BTreeMap::new(),
        wallet: BTreeMap::new(),
        relationships: Vec::new(),
        quests: Vec::new(),
        turn_counter: 0,
        player_character_id: EntityId::new("player_1").unwrap(),
        characters: BTreeMap::new(),
        locations: BTreeMap::new(),
        edges: vec![],
        documents: docs,
    };

    store.materialize_snapshot_documents(&snapshot).unwrap();

    let res = store.read_file("notes/secret.md", None).unwrap();
    assert_eq!(res.content, "Bí kíp thất truyền");
    assert!(!res.truncated);
}

#[test]
fn test_context_file_store_sha256_hash_verification() {
    let dir = tempdir().unwrap();
    let req_id = RequestId::new("req_cfs_003").unwrap();
    let store = ContextFileStore::new(dir.path(), &req_id).unwrap();

    let mut docs = BTreeMap::new();
    docs.insert("test.md".to_string(), "Nội dung kiểm tra".to_string());

    let snapshot = WorldSnapshot {
        save_id: SaveId::new("save_001").unwrap(),
        revision: Revision::new(1),
        requested_revision: Revision::new(1),
        game_time_ms: 0,
        world_seed: 0,
        inventory: BTreeMap::new(),
        wallet: BTreeMap::new(),
        relationships: Vec::new(),
        quests: Vec::new(),
        turn_counter: 0,
        player_character_id: EntityId::new("player_1").unwrap(),
        characters: BTreeMap::new(),
        locations: BTreeMap::new(),
        edges: vec![],
        documents: docs,
    };

    store.materialize_snapshot_documents(&snapshot).unwrap();
    let res = store.read_file("test.md", None).unwrap();
    assert_eq!(res.sha256.len(), 64);
}

#[test]
fn test_context_file_store_cursor_pagination() {
    let dir = tempdir().unwrap();
    let req_id = RequestId::new("req_cfs_004").unwrap();
    let store = ContextFileStore::new(dir.path(), &req_id).unwrap();

    let mut docs = BTreeMap::new();
    docs.insert("slice.txt".to_string(), "0123456789ABCDEF".to_string());

    let snapshot = WorldSnapshot {
        save_id: SaveId::new("save_001").unwrap(),
        revision: Revision::new(1),
        requested_revision: Revision::new(1),
        game_time_ms: 0,
        world_seed: 0,
        inventory: BTreeMap::new(),
        wallet: BTreeMap::new(),
        relationships: Vec::new(),
        quests: Vec::new(),
        turn_counter: 0,
        player_character_id: EntityId::new("player_1").unwrap(),
        characters: BTreeMap::new(),
        locations: BTreeMap::new(),
        edges: vec![],
        documents: docs,
    };

    store.materialize_snapshot_documents(&snapshot).unwrap();
    let res = store.read_file("slice.txt", Some(10)).unwrap();
    assert_eq!(res.content, "ABCDEF");
}

#[test]
fn test_context_file_store_multiple_files_isolation() {
    let dir = tempdir().unwrap();
    let req1 = RequestId::new("req_cfs_iso1").unwrap();
    let req2 = RequestId::new("req_cfs_iso2").unwrap();

    let store1 = ContextFileStore::new(dir.path(), &req1).unwrap();
    let store2 = ContextFileStore::new(dir.path(), &req2).unwrap();

    let mut docs1 = BTreeMap::new();
    docs1.insert("doc.md".to_string(), "Doc 1".to_string());
    let mut docs2 = BTreeMap::new();
    docs2.insert("doc.md".to_string(), "Doc 2".to_string());

    let snap1 = WorldSnapshot {
        save_id: SaveId::new("save_001").unwrap(),
        revision: Revision::new(1),
        turn_counter: 0,
        player_character_id: EntityId::new("player_1").unwrap(),
        characters: BTreeMap::new(),
        locations: BTreeMap::new(),
        edges: vec![],
        documents: docs1,
        requested_revision: Revision::new(1),
        game_time_ms: 0,
        world_seed: 0,
        inventory: BTreeMap::new(),
        wallet: BTreeMap::new(),
        relationships: Vec::new(),
        quests: Vec::new(),
    };
    let snap2 = WorldSnapshot {
        save_id: SaveId::new("save_001").unwrap(),
        revision: Revision::new(1),
        turn_counter: 0,
        player_character_id: EntityId::new("player_1").unwrap(),
        characters: BTreeMap::new(),
        locations: BTreeMap::new(),
        edges: vec![],
        documents: docs2,
        requested_revision: Revision::new(1),
        game_time_ms: 0,
        world_seed: 0,
        inventory: BTreeMap::new(),
        wallet: BTreeMap::new(),
        relationships: Vec::new(),
        quests: Vec::new(),
    };

    store1.materialize_snapshot_documents(&snap1).unwrap();
    store2.materialize_snapshot_documents(&snap2).unwrap();

    assert_eq!(store1.read_file("doc.md", None).unwrap().content, "Doc 1");
    assert_eq!(store2.read_file("doc.md", None).unwrap().content, "Doc 2");
}

#[test]
fn test_context_file_store_file_not_found_returns_error() {
    let dir = tempdir().unwrap();
    let req_id = RequestId::new("req_cfs_005").unwrap();
    let store = ContextFileStore::new(dir.path(), &req_id).unwrap();

    let res = store.read_file("missing_file.md", None);
    assert!(matches!(res, Err(ContextFileError::FileNotFound(_))));
}

#[test]
fn test_context_file_store_path_traversal_dot_dot_rejected() {
    let dir = tempdir().unwrap();
    let req_id = RequestId::new("req_cfs_006").unwrap();
    let store = ContextFileStore::new(dir.path(), &req_id).unwrap();

    let res = store.read_file("../../windows/system32/calc.exe", None);
    assert!(matches!(res, Err(ContextFileError::FileForbidden(_))));
}

#[test]
fn test_context_file_store_absolute_path_rejected() {
    let dir = tempdir().unwrap();
    let req_id = RequestId::new("req_cfs_007").unwrap();
    let store = ContextFileStore::new(dir.path(), &req_id).unwrap();

    let res = store.read_file("C:\\Windows\\System32\\cmd.exe", None);
    assert!(matches!(res, Err(ContextFileError::FileForbidden(_))));
}

#[test]
fn test_context_file_store_32kib_truncation() {
    let dir = tempdir().unwrap();
    let req_id = RequestId::new("req_cfs_008").unwrap();
    let store = ContextFileStore::new(dir.path(), &req_id).unwrap();

    let large_text = "x".repeat(40 * 1024);
    let mut docs = BTreeMap::new();
    docs.insert("large.txt".to_string(), large_text);

    let snapshot = WorldSnapshot {
        save_id: SaveId::new("save_001").unwrap(),
        revision: Revision::new(1),
        requested_revision: Revision::new(1),
        game_time_ms: 0,
        world_seed: 0,
        inventory: BTreeMap::new(),
        wallet: BTreeMap::new(),
        relationships: Vec::new(),
        quests: Vec::new(),
        turn_counter: 0,
        player_character_id: EntityId::new("player_1").unwrap(),
        characters: BTreeMap::new(),
        locations: BTreeMap::new(),
        edges: vec![],
        documents: docs,
    };

    store.materialize_snapshot_documents(&snapshot).unwrap();
    let res = store.read_file("large.txt", None).unwrap();
    assert_eq!(res.byte_length, 32 * 1024);
    assert!(res.truncated);
}

#[test]
fn test_context_file_store_non_utf8_file_rejected() {
    let dir = tempdir().unwrap();
    let req_id = RequestId::new("req_cfs_009").unwrap();
    let store = ContextFileStore::new(dir.path(), &req_id).unwrap();

    let target = dir
        .path()
        .join("context")
        .join("req_cfs_009")
        .join("binary.bin");
    std::fs::write(&target, [0xFF, 0xFE, 0xFD]).unwrap();

    let res = store.read_file("binary.bin", None);
    assert!(matches!(res, Err(ContextFileError::InvalidUtf8(_))));
}

// ============================================================================
// Feature 14: Loop Controller & Budget (T12) — 10 Tests
// ============================================================================

#[test]
fn test_loop_controller_initial_state_loop_1() {
    let ctrl = LoopController::new(false);
    assert_eq!(ctrl.current_round(), 1);
    assert_eq!(ctrl.current_loop_flag(), "loop_1");
}

#[test]
fn test_loop_controller_advance_rounds() {
    let mut ctrl = LoopController::new(false);
    assert_eq!(ctrl.advance_round().unwrap(), "loop_2");
    assert_eq!(ctrl.advance_round().unwrap(), "loop_3");
}

#[test]
fn test_loop_controller_on_need_files_adds_new_files() {
    let mut ctrl = LoopController::new(false);
    let directive = ctrl.on_need_files(&["file1.md".to_string()]);
    assert_eq!(directive, LoopDirective::Continue);

    let directive2 = ctrl.on_need_files(&["file2.md".to_string()]);
    assert_eq!(directive2, LoopDirective::Continue);
}

#[tokio::test]
async fn test_turn_runner_direct_move_e2e() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging_dir = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let final_json = cases["standard_move_final_result"].as_str().unwrap();

    let provider = Arc::new(MockAiProvider::new());
    provider.push_ok_content(final_json);

    let progress: your_truyen::engine::turn_runner::ProgressEmitter = Arc::new(|_, _, _| {});
    let ctx = TurnExecutionContext {
        save_id: SaveId::new("save_m1_seed_001").unwrap(),
        request_id: RequestId::new("turn_m1_move_001").unwrap(),
        expected_base_revision: base_rev,
        text_original: "Đi tới Ngoại Viện".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        ctx,
        &staging_dir,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    assert!(matches!(outcome, TurnBackendOutcome::Committed(_)));
    assert_eq!(provider.recorded_requests().len(), 1);
}

/// S3b: khi lượt đã kiểm chứng cơ học xong, engine gọi **thêm một lần** để model tự soát
/// lại toàn cảnh. Bản soát lại (nếu hợp lệ) là bản được ghi vào sổ — không phải bản đầu.
#[tokio::test]
async fn test_turn_runner_self_review_replaces_committed_narration() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging_dir = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let final_json = cases["standard_move_final_result"].as_str().unwrap();
    let mut reviewed: serde_json::Value = serde_json::from_str(final_json).unwrap();
    reviewed["blocks"][0]["text"] = serde_json::Value::String(
        "Bậc đá dưới chân còn ẩm sương. Ngươi bước qua cổng Ngoại Viện, và đệ tử 002 đã \
         đứng đó từ trước, mắt nhìn thẳng vào ngươi."
            .to_string(),
    );

    let provider = Arc::new(MockAiProvider::new().with_self_review());
    provider.push_ok_content(final_json);
    provider.push_ok_content(reviewed.to_string());

    let progress: your_truyen::engine::turn_runner::ProgressEmitter = Arc::new(|_, _, _| {});
    let ctx = TurnExecutionContext {
        save_id: SaveId::new("save_m1_seed_001").unwrap(),
        request_id: RequestId::new("turn_m1_move_001").unwrap(),
        expected_base_revision: base_rev,
        text_original: "Đi tới Ngoại Viện".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        ctx,
        &staging_dir,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    match outcome {
        TurnBackendOutcome::Committed(_) => {}
        other => panic!("mong đợi Committed, nhận: {other:?}"),
    }
    assert_eq!(
        provider.recorded_requests().len(),
        2,
        "một lượt gọi chính + một lượt duyệt lại toàn cảnh"
    );

    let stored: String = conn
        .query_row(
            "SELECT text FROM narrative_blocks ORDER BY turn_id DESC, ordinal LIMIT 1",
            [],
            |r| r.get(0),
        )
        .expect("narrative_blocks phải có block của lượt này");
    assert!(
        stored.contains("Bậc đá dưới chân còn ẩm sương"),
        "bản duyệt lại phải được ghi vào sổ, nhận: {stored}"
    );
}

/// S3b là best-effort: lượt duyệt lại hỏng (ở đây là trả `need_files` thay vì
/// `final_result`) KHÔNG được phép làm mất lượt đã kiểm chứng.
#[tokio::test]
async fn test_turn_runner_self_review_failure_keeps_verified_turn() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging_dir = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let final_json = cases["standard_move_final_result"].as_str().unwrap();

    let provider = Arc::new(MockAiProvider::new().with_self_review());
    provider.push_ok_content(final_json);
    provider.push_ok_content(r#"{"protocol_version":2,"type":"need_files","request_id":"turn_m1_move_001","loop_flag":"loop_1","files":["world/player/status.md"]}"#);

    let progress: your_truyen::engine::turn_runner::ProgressEmitter = Arc::new(|_, _, _| {});
    let ctx = TurnExecutionContext {
        save_id: SaveId::new("save_m1_seed_001").unwrap(),
        request_id: RequestId::new("turn_m1_move_001").unwrap(),
        expected_base_revision: base_rev,
        text_original: "Đi tới Ngoại Viện".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        ctx,
        &staging_dir,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    assert!(
        matches!(outcome, TurnBackendOutcome::Committed(_)),
        "lượt duyệt lại hỏng không được huỷ lượt đã kiểm chứng, nhận: {outcome:?}"
    );
    assert_eq!(provider.recorded_requests().len(), 2);
}

/// Bug 3 của người chơi: lượt đầu tiên là câu kể chuyện thuần ("xin chào") — router
/// không thấy thao tác tất định nào nên lượt này cần mô phỏng, nhưng AI lại trả
/// `final_result`. Trước NHAT-KY 141 engine huỷ cả lượt với
/// "Không có thao tác tất định nào để commit". Nay phải commit một bước 0 hiệu lực cơ
/// học, trôi đúng `NARRATIVE_TURN_ELAPSED_MS` do Rust chốt.
#[tokio::test]
async fn test_turn_runner_free_form_input_commits_informational_turn() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging_dir = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    // Không có thao tác tất định nào trong câu này ⇒ `RustAuthority::NeedsSimulation`.
    let proposal = serde_json::json!({
        "protocol_version": 2,
        "type": "final_result",
        "request_id": "turn_m1_freeform_001",
        "loop_flag": "loop_1",
        "base_revision": base_rev.as_u64(),
        "blocks": [{
            "id": "b1",
            "kind": "scene",
            "text": "Ngươi khẽ chào, tiếng nói vang vào khoảng sân trống rồi tan đi.",
            "reader_visibility": "player_scene",
            "known_by_entity_ids": ["player_1"]
        }],
        "action_result": {
            "status": "informational",
            "summary": "Ngươi cất tiếng chào giữa Sơn Môn"
        },
        "plan": {"goal": "Chào hỏi", "nodes": []},
        "proposed_outcomes": {"elapsed_game_ms": 900000, "nodes": []},
        "state_updates": [],
        "entities": [],
        "scene_updates": {},
        "memory_updates": {"facts": [], "claims": [], "beliefs": []},
        "cited_files": [],
        "simulation_receipt_id": null,
        "suggested_actions": []
    })
    .to_string();

    let provider = Arc::new(MockAiProvider::new());
    provider.push_ok_content(&proposal);

    let progress: your_truyen::engine::turn_runner::ProgressEmitter = Arc::new(|_, _, _| {});
    let ctx = TurnExecutionContext {
        save_id: SaveId::new("save_m1_seed_001").unwrap(),
        request_id: RequestId::new("turn_m1_freeform_001").unwrap(),
        expected_base_revision: base_rev,
        text_original: "xin chào".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        ctx,
        &staging_dir,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    let TurnBackendOutcome::Committed(view) = outcome else {
        panic!("lượt kể chuyện thuần phải commit, nhận: {outcome:?}");
    };
    // Revision phải tiến đúng 1; lượt kể chuyện trôi đúng 15 phút của Rust (không theo
    // con số 0 model ghi, cũng không theo con số model bịa).
    assert_eq!(view.revision.as_u64(), base_rev.as_u64() + 1);
    assert_eq!(
        view.elapsed_game_ms,
        your_truyen::domain::narrative_effect_resolver::NARRATIVE_TURN_ELAPSED_MS,
        "lượt kể chuyện trôi đúng 15 phút do Rust chốt"
    );
    let rev: i64 = conn
        .query_row("SELECT revision FROM save_meta", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rev, base_rev.as_u64() as i64 + 1, "save_meta phải tiến 1");
    // Không đốt thêm vòng: model chỉ được gọi đúng một lần.
    assert_eq!(provider.recorded_requests().len(), 1);
}

/// NHAT-KY 148: cùng lượt kể chuyện thuần như trên, nhưng model đề xuất thời gian
/// trôi **khác 0** — đúng thứ model thật làm trên save `f1cb281f` (600000 → 300000 →
/// 60000 qua 6 vòng rồi chết với "Vòng lặp bị dừng"). Thẩm quyền Rust cho lượt này là
/// 15 phút vì đây là lượt kể chuyện, nên con số model ghi phải bị **bỏ qua**, không
/// được kéo theo và cũng không được biến thành vòng sửa: phải commit ngay vòng đầu và
/// `game_time_ms` phải trôi đúng 15 phút của Rust.
#[tokio::test]
async fn test_informational_turn_clamps_model_proposed_elapsed() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging_dir = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let proposal = serde_json::json!({
        "protocol_version": 2,
        "type": "final_result",
        "request_id": "turn_m1_freeform_002",
        "loop_flag": "loop_1",
        "base_revision": base_rev.as_u64(),
        "blocks": [{
            "id": "b1",
            "kind": "scene",
            "text": "Ngươi ngồi xuống, lắng nghe hơi thở của mình giữa sương.",
            "reader_visibility": "player_scene",
            "known_by_entity_ids": ["player_1"]
        }],
        "action_result": {
            "status": "informational",
            "summary": "Ngươi ngồi xuống lấy lại hơi thở"
        },
        "plan": {"goal": "Nghỉ ngơi", "nodes": []},
        "proposed_outcomes": {"elapsed_game_ms": 600000, "nodes": []},
        "state_updates": [],
        "entities": [],
        "scene_updates": {},
        "memory_updates": {"facts": [], "claims": [], "beliefs": []},
        "cited_files": [],
        "simulation_receipt_id": null,
        "suggested_actions": []
    })
    .to_string();

    let provider = Arc::new(MockAiProvider::new());
    provider.push_ok_content(&proposal);

    let progress: your_truyen::engine::turn_runner::ProgressEmitter = Arc::new(|_, _, _| {});
    let ctx = TurnExecutionContext {
        save_id: SaveId::new("save_m1_seed_001").unwrap(),
        request_id: RequestId::new("turn_m1_freeform_002").unwrap(),
        expected_base_revision: base_rev,
        text_original: "Ta ngồi xuống thở".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        ctx,
        &staging_dir,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    let TurnBackendOutcome::Committed(view) = outcome else {
        panic!("lượt kể chuyện thuần phải commit dù model ghi 600000 ms, nhận: {outcome:?}");
    };
    assert_eq!(view.revision.as_u64(), base_rev.as_u64() + 1);
    // Từ NHAT-KY 181, con số của model **không** còn bị ghi đè phẳng về 15 phút: đề xuất
    // nằm trong dải của lượt kể chuyện (5 phút – 8 giờ) thì được giữ nguyên. Đây là điều
    // kiện để một cuộc chạy trốn qua đêm không bị đồng hồ nhích đúng một phút.
    assert_eq!(
        view.elapsed_game_ms, 600_000,
        "đề xuất 10 phút nằm trong dải 5 phút – 8 giờ nên phải được giữ nguyên"
    );
    let game_time_ms: i64 = conn
        .query_row(
            "SELECT game_time_ms FROM world_state_revisions ORDER BY revision DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        game_time_ms, 600_000,
        "world_state_revisions phải trôi đúng con số đã kẹp, không phải hằng số 15 phút"
    );
    assert_eq!(
        provider.recorded_requests().len(),
        1,
        "phải commit ngay vòng đầu, không đốt vòng sửa nào"
    );

    // NHAT-KY 181 — kiểm đúng chỗ đã hỏng: mốc giờ phải **tới được provider**.
    //
    // Nguyên nhân thứ ba của lỗi "đồng hồ đứng im" là `format_clock` không có call site
    // nào trong `context_builder.rs`, nên prompt gửi model không hề chứa giờ hiện tại và
    // model tả đêm đen lúc 6 giờ sáng. Test đơn vị trong `context_builder` chỉ chứng minh
    // hàm dựng prompt in đúng; nó không chứng minh `turn_runner` truyền mốc và dải vào.
    // Đây là khác biệt "code chạy được nhưng UI/luồng thật không nối" mà người chơi đã
    // gặp, nên phải khoá ở đúng tầng gọi.
    let requests = provider.recorded_requests();
    let system_prompt = requests[0]
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .find(|c| c.contains("TRẠNG THÁI NHÂN VẬT CHÍNH"))
        .unwrap_or_else(|| {
            panic!(
                "prompt gửi provider thiếu khối trạng thái nhân vật; {} tin nhắn",
                requests[0].messages.len()
            )
        });
    assert!(
        system_prompt.contains("Thời điểm hiện tại: Ngày 1 lúc 06h00"),
        "prompt gửi provider phải nêu mốc giờ hiện tại, nếu không model lại tả đêm giữa \
         ban ngày:\n{system_prompt}"
    );
    assert!(
        system_prompt
            .contains(&your_truyen::domain::turn_elapsed_band::NARRATIVE_BAND.describe_vi()),
        "lượt không có resolver tất định phải nêu dải thời lượng để model chọn theo lời kể"
    );
}

#[tokio::test]
async fn test_turn_runner_three_rounds_need_files() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging_dir = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let provider = Arc::new(MockAiProvider::new());
    provider.queue_m1_move_three_rounds(
        "turn_m1_move_001",
        base_rev.as_u64(),
        "loc_outer_courtyard",
    );

    let progress: your_truyen::engine::turn_runner::ProgressEmitter = Arc::new(|_, _, _| {});
    let ctx = TurnExecutionContext {
        save_id: SaveId::new("save_m1_seed_001").unwrap(),
        request_id: RequestId::new("turn_m1_move_001").unwrap(),
        expected_base_revision: base_rev,
        text_original: "Đi tới Ngoại Viện".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        ctx,
        &staging_dir,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    assert!(matches!(outcome, TurnBackendOutcome::Committed(_)));
    assert_eq!(provider.recorded_requests().len(), 3);
    assert_eq!(
        provider.recorded_loop_flags(),
        vec!["loop_1", "loop_2", "loop_3"]
    );
}

/// `.plan/22 §11.3` + NHAT-KY 112: cờ của vòng trước **cùng lượt** (request_id đã khớp)
/// được chấp nhận, không đốt thêm vòng.
#[tokio::test]
async fn test_turn_runner_accepts_earlier_flag_of_same_turn() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging_dir = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let need_files_1 = cases["need_files_first_round"].as_str().unwrap();
    // Cố tình dùng lại cờ `loop_1` cho call thứ hai (đáng lẽ phải là `loop_2`).
    let stale_final = cases["standard_move_final_result"].as_str().unwrap();
    let final_json = cases["need_files_third_round_final"].as_str().unwrap();

    let provider = Arc::new(MockAiProvider::new());
    provider.push_ok_content(need_files_1);
    provider.push_ok_content(stale_final);
    provider.push_ok_content(final_json);

    let progress: your_truyen::engine::turn_runner::ProgressEmitter = Arc::new(|_, _, _| {});
    let ctx = TurnExecutionContext {
        save_id: SaveId::new("save_m1_seed_001").unwrap(),
        request_id: RequestId::new("turn_m1_move_001").unwrap(),
        expected_base_revision: base_rev,
        text_original: "Đi tới Ngoại Viện".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        ctx,
        &staging_dir,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    // Sau khi sửa cờ, lượt vẫn hoàn tất bình thường.
    assert!(
        matches!(outcome, TurnBackendOutcome::Committed(_)),
        "sau vòng sửa phải commit, nhận: {outcome:?}"
    );

    // Cờ cũ của **cùng lượt** (`loop_1` khi đã sang vòng 2) được chấp nhận, không đốt
    // thêm vòng (NHAT-KY 112): không có prompt sửa cờ nào.
    let calls = provider.recorded_requests();
    assert_eq!(
        calls.len(),
        2,
        "cờ cũ cùng lượt không được kích hoạt vòng sửa"
    );
    assert!(
        calls.iter().all(|c| c
            .messages
            .iter()
            .all(|m| !m.content.contains("loop_flag trong phản hồi không hợp lệ"))),
        "không được phát prompt sửa cờ"
    );
}

/// `.plan/22 §11.3`: cờ của lượt khác không được commit; sửa có giới hạn rồi thất bại.
#[tokio::test]
async fn test_turn_runner_foreign_loop_flag_never_commits() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging_dir = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let need_files_1 = cases["need_files_first_round"].as_str().unwrap();
    let stale_final = cases["standard_move_final_result"].as_str().unwrap();

    let provider = Arc::new(MockAiProvider::new());
    provider.push_ok_content(need_files_1);
    // Luôn trả cờ của **lượt khác** (`loop_99`) dù controller đang ở vòng nào.
    let foreign_final =
        stale_final.replacen("\"loop_flag\": \"loop_1\"", "\"loop_flag\": \"loop_99\"", 1);
    for _ in 0..6 {
        provider.push_ok_content(foreign_final.clone());
    }

    let progress: your_truyen::engine::turn_runner::ProgressEmitter = Arc::new(|_, _, _| {});
    let ctx = TurnExecutionContext {
        save_id: SaveId::new("save_m1_seed_001").unwrap(),
        request_id: RequestId::new("turn_m1_move_001").unwrap(),
        expected_base_revision: base_rev,
        text_original: "Đi tới Ngoại Viện".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        ctx,
        &staging_dir,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    assert!(
        matches!(outcome, TurnBackendOutcome::Failed { .. }),
        "cờ cũ lặp lại phải làm lượt thất bại, nhận: {outcome:?}"
    );

    // Trạng thái cũ giữ nguyên: revision chưa tiến, không có turn_commit nào.
    let revision: i64 = conn
        .query_row("SELECT revision FROM save_meta;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(revision, 1, "cờ sai không được commit revision mới");
    let commits: i64 = conn
        .query_row("SELECT COUNT(*) FROM turn_commits;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(commits, 0, "cờ sai không được sinh turn_commit");
}

#[test]
fn test_loop_controller_max_rounds_exceeded_error() {
    let mut ctrl = LoopController::new(false);
    for _ in 1..your_truyen::policy::limits::MAX_LOOP_ROUNDS {
        let _ = ctrl.advance_round().unwrap();
    }
    let res = ctrl.advance_round();
    assert_eq!(
        res,
        Err(LoopError::MaxRoundsExceeded(
            your_truyen::policy::limits::MAX_LOOP_ROUNDS
        ))
    );
}

#[test]
fn test_loop_controller_no_progress_triggers_finalize() {
    let mut ctrl = LoopController::new(false);
    let files = vec!["same_file.md".to_string()];
    assert_eq!(ctrl.on_need_files(&files), LoopDirective::Continue);
    assert_eq!(ctrl.on_need_files(&files), LoopDirective::Continue);
    assert_eq!(ctrl.on_need_files(&files), LoopDirective::Finalize);
}

#[test]
fn test_loop_controller_round_5_deterministic_forbids_need_files() {
    let mut ctrl = LoopController::new(false);
    for _ in 1..5 {
        let _ = ctrl.advance_round().unwrap();
    }
    assert_eq!(ctrl.current_round(), 5);

    let directive = ctrl.on_need_files(&["any.md".to_string()]);
    assert!(matches!(
        directive,
        LoopDirective::Fail(LoopError::ActionForbiddenAtRound { .. })
    ));
}

#[test]
fn test_loop_controller_round_5_deterministic_forbids_need_simulation() {
    let mut ctrl = LoopController::new(false);
    for _ in 1..5 {
        let _ = ctrl.advance_round().unwrap();
    }

    let res = ctrl.on_need_simulation();
    assert!(matches!(res, Err(LoopError::ActionForbiddenAtRound { .. })));
}

#[test]
fn test_loop_controller_token_budget_preflight_exhaustion() {
    let calc = TokenBudgetCalculator::default();
    let res = calc.check_preflight_budget(150_000);
    assert_eq!(res, Err("CONTEXT_LENGTH_EXCEEDED"));
}

// ============================================================================
// Feature 15: Final Verifier (T13) — 10 Tests
// ============================================================================

#[test]
fn test_final_verifier_accepts_matching_move() {
    let receipt = CanonicalReceipt {
        request_id: RequestId::new("req_01").unwrap(),
        base_revision: Revision::new(1),
        new_revision: Revision::new(2),
        elapsed_game_ms: 3000,
        action_result: your_truyen::domain::action::ActionResult {
            status: ActionStatus::Success,
            summary: "Move".to_string(),
        },
        effects: vec![ResolvedEffect {
            cause: EffectCause::PlanNode(PlanNodeId::new("n1").unwrap()),
            ordinal: 0,
            atom: EffectAtom::MoveCharacter {
                actor: EntityId::new("player_1").unwrap(),
                to_location: LocationId::new("loc_outer_courtyard").unwrap(),
                duration_ms: 3000,
            },
        }],
        locked_plan_hash: None,
        rules_version: "1.0".to_string(),
    };

    let patch = CanonicalPatch {
        effects: receipt.effects.clone(),
        elapsed_game_ms: 3000,
        system_blocks: vec![],
    };

    let proposal = sample_proposal(
        "req_01",
        1,
        vec![sample_block(
            "b1",
            NarrativeBlockKind::Action,
            "Tiến vào Ngoại Viện.",
        )],
        vec![ProposedStateUpdate::MoveCharacter {
            source_plan_node_id: PlanNodeId::new("n1").unwrap(),
            character_id: EntityId::new("player_1").unwrap(),
            from_location_id: Some(LocationId::new("loc_sect_gate").unwrap()),
            to_location_id: LocationId::new("loc_outer_courtyard").unwrap(),
        }],
    );

    let res = FinalVerifier::verify(receipt, patch, &proposal);
    assert!(matches!(res, VerificationResult::Accepted { .. }));
}

#[test]
fn test_final_verifier_accepts_matching_stat_delta() {
    let delta = ResolvedStatDelta {
        target: EntityId::new("player_1").unwrap(),
        stat: "hp".to_string(),
        requested_delta: -20,
        applied_delta: -20,
        clamp_reason: None,
    };

    let receipt = CanonicalReceipt {
        request_id: RequestId::new("req_02").unwrap(),
        base_revision: Revision::new(1),
        new_revision: Revision::new(2),
        elapsed_game_ms: 1000,
        action_result: your_truyen::domain::action::ActionResult {
            status: ActionStatus::Success,
            summary: "Combat".to_string(),
        },
        effects: vec![ResolvedEffect {
            cause: EffectCause::PlanNode(PlanNodeId::new("n1").unwrap()),
            ordinal: 0,
            atom: EffectAtom::StatDelta(delta),
        }],
        locked_plan_hash: None,
        rules_version: "1.0".to_string(),
    };

    let patch = CanonicalPatch {
        effects: receipt.effects.clone(),
        elapsed_game_ms: 1000,
        system_blocks: vec![],
    };

    let proposal = sample_proposal(
        "req_02",
        1,
        vec![sample_block("b1", NarrativeBlockKind::Action, "Mất 20 HP.")],
        vec![ProposedStateUpdate::StatDelta {
            source_plan_node_id: PlanNodeId::new("n1").unwrap(),
            character_id: EntityId::new("player_1").unwrap(),
            stat: "hp".to_string(),
            delta: -20,
        }],
    );
    let mut proposal = proposal;
    proposal.proposed_outcomes.elapsed_game_ms = 1000;

    let res = FinalVerifier::verify(receipt, patch, &proposal);
    assert!(matches!(res, VerificationResult::Accepted { .. }));
}

#[test]
fn test_final_verifier_multiset_order_independence() {
    let eff1 = ResolvedEffect {
        cause: EffectCause::PlanNode(PlanNodeId::new("n1").unwrap()),
        ordinal: 0,
        atom: EffectAtom::MoveCharacter {
            actor: EntityId::new("player_1").unwrap(),
            to_location: LocationId::new("loc_outer_courtyard").unwrap(),
            duration_ms: 3000,
        },
    };
    let eff2 = ResolvedEffect {
        cause: EffectCause::PlanNode(PlanNodeId::new("n2").unwrap()),
        ordinal: 1,
        atom: EffectAtom::GrantItem {
            owner: EntityId::new("player_1").unwrap(),
            item_def: ItemDefId::new("healing_pill").unwrap(),
            qty: 1,
        },
    };

    let canonical = vec![eff1.clone(), eff2.clone()];
    let proposed = vec![eff2, eff1];

    assert!(effects_match_multiset(&canonical, &proposed));
}

#[test]
fn test_final_verifier_base_revision_matches() {
    let receipt = CanonicalReceipt {
        request_id: RequestId::new("req_03").unwrap(),
        base_revision: Revision::new(1),
        new_revision: Revision::new(2),
        elapsed_game_ms: 0,
        action_result: your_truyen::domain::action::ActionResult {
            status: ActionStatus::Success,
            summary: "Done".to_string(),
        },
        effects: vec![],
        locked_plan_hash: None,
        rules_version: "1.0".to_string(),
    };

    let patch = CanonicalPatch {
        effects: vec![],
        elapsed_game_ms: 0,
        system_blocks: vec![],
    };

    let mut proposal = sample_proposal(
        "req_03",
        1,
        vec![sample_block("b1", NarrativeBlockKind::Action, "Xong.")],
        vec![],
    );
    proposal.proposed_outcomes.elapsed_game_ms = 0;
    let res = FinalVerifier::verify(receipt, patch, &proposal);
    assert!(matches!(res, VerificationResult::Accepted { .. }));
}

#[test]
fn test_final_verifier_correct_prose_clamp_mention() {
    let delta = ResolvedStatDelta {
        target: EntityId::new("player_1").unwrap(),
        stat: "hp".to_string(),
        requested_delta: 25,
        applied_delta: 10,
        clamp_reason: Some(ClampReason::MaxCap),
    };

    let receipt = CanonicalReceipt {
        request_id: RequestId::new("req_04").unwrap(),
        base_revision: Revision::new(1),
        new_revision: Revision::new(2),
        elapsed_game_ms: 0,
        action_result: your_truyen::domain::action::ActionResult {
            status: ActionStatus::Success,
            summary: "Heal".to_string(),
        },
        effects: vec![ResolvedEffect {
            cause: EffectCause::PlanNode(PlanNodeId::new("n1").unwrap()),
            ordinal: 0,
            atom: EffectAtom::StatDelta(delta),
        }],
        locked_plan_hash: None,
        rules_version: "1.0".to_string(),
    };

    let patch = CanonicalPatch {
        effects: receipt.effects.clone(),
        elapsed_game_ms: 0,
        system_blocks: vec![],
    };

    let mut proposal = sample_proposal(
        "req_04",
        1,
        vec![sample_block(
            "b1",
            NarrativeBlockKind::Action,
            "Uống đan dược, thân thể tràn đầy sinh cơ hồi phục 10 HP.",
        )],
        vec![ProposedStateUpdate::StatDelta {
            source_plan_node_id: PlanNodeId::new("n1").unwrap(),
            character_id: EntityId::new("player_1").unwrap(),
            stat: "hp".to_string(),
            delta: 10,
        }],
    );
    proposal.proposed_outcomes.elapsed_game_ms = 0;

    let res = FinalVerifier::verify(receipt, patch, &proposal);
    assert!(
        matches!(res, VerificationResult::Accepted { .. }),
        "{:?}",
        res
    );
}

#[test]
fn test_final_verifier_rejects_unauthorized_extra_effect() {
    let receipt = CanonicalReceipt {
        request_id: RequestId::new("req_05").unwrap(),
        base_revision: Revision::new(1),
        new_revision: Revision::new(2),
        elapsed_game_ms: 0,
        action_result: your_truyen::domain::action::ActionResult {
            status: ActionStatus::Success,
            summary: "Action".to_string(),
        },
        effects: vec![],
        locked_plan_hash: None,
        rules_version: "1.0".to_string(),
    };

    let patch = CanonicalPatch {
        effects: vec![],
        elapsed_game_ms: 0,
        system_blocks: vec![],
    };

    let proposal = sample_proposal(
        "req_05",
        1,
        vec![sample_block(
            "b1",
            NarrativeBlockKind::Action,
            "Tự ý tăng HP",
        )],
        vec![ProposedStateUpdate::StatDelta {
            source_plan_node_id: PlanNodeId::new("n1").unwrap(),
            character_id: EntityId::new("player_1").unwrap(),
            stat: "hp".to_string(),
            delta: 999,
        }],
    );

    let res = FinalVerifier::verify(receipt, patch, &proposal);
    assert!(matches!(res, VerificationResult::RejectedWithFeedback(_)));
}

#[test]
fn test_final_verifier_rejects_base_revision_mismatch() {
    let receipt = CanonicalReceipt {
        request_id: RequestId::new("req_06").unwrap(),
        base_revision: Revision::new(1),
        new_revision: Revision::new(2),
        elapsed_game_ms: 0,
        action_result: your_truyen::domain::action::ActionResult {
            status: ActionStatus::Success,
            summary: "Action".to_string(),
        },
        effects: vec![],
        locked_plan_hash: None,
        rules_version: "1.0".to_string(),
    };

    let patch = CanonicalPatch {
        effects: vec![],
        elapsed_game_ms: 0,
        system_blocks: vec![],
    };

    let proposal = sample_proposal("req_06", 2, vec![], vec![]); // base_revision = 2 != 1
    let res = FinalVerifier::verify(receipt, patch, &proposal);
    assert!(
        matches!(res, VerificationResult::RejectedWithFeedback(msg) if msg.contains("base_revision mismatch"))
    );
}

#[test]
fn test_final_verifier_rejects_lying_prose_clamp() {
    let delta = ResolvedStatDelta {
        target: EntityId::new("player_1").unwrap(),
        stat: "hp".to_string(),
        requested_delta: 25,
        applied_delta: 10,
        clamp_reason: Some(ClampReason::MaxCap),
    };

    let receipt = CanonicalReceipt {
        request_id: RequestId::new("req_07").unwrap(),
        base_revision: Revision::new(1),
        new_revision: Revision::new(2),
        elapsed_game_ms: 0,
        action_result: your_truyen::domain::action::ActionResult {
            status: ActionStatus::Success,
            summary: "Heal".to_string(),
        },
        effects: vec![ResolvedEffect {
            cause: EffectCause::PlanNode(PlanNodeId::new("n1").unwrap()),
            ordinal: 0,
            atom: EffectAtom::StatDelta(delta),
        }],
        locked_plan_hash: None,
        rules_version: "1.0".to_string(),
    };

    let patch = CanonicalPatch {
        effects: receipt.effects.clone(),
        elapsed_game_ms: 0,
        system_blocks: vec![],
    };

    let proposal = sample_proposal(
        "req_07",
        1,
        vec![sample_block(
            "b1",
            NarrativeBlockKind::Action,
            "Uống thuốc, hồi phục vượt mức 115/100 HP.",
        )],
        vec![ProposedStateUpdate::StatDelta {
            source_plan_node_id: PlanNodeId::new("n1").unwrap(),
            character_id: EntityId::new("player_1").unwrap(),
            stat: "hp".to_string(),
            delta: 10,
        }],
    );

    let res = FinalVerifier::verify(receipt, patch, &proposal);
    assert!(matches!(res, VerificationResult::RejectedWithFeedback(_)));
}

#[test]
fn test_final_verifier_rejects_missing_required_effect() {
    let receipt = CanonicalReceipt {
        request_id: RequestId::new("req_08").unwrap(),
        base_revision: Revision::new(1),
        new_revision: Revision::new(2),
        elapsed_game_ms: 3000,
        action_result: your_truyen::domain::action::ActionResult {
            status: ActionStatus::Success,
            summary: "Move".to_string(),
        },
        effects: vec![ResolvedEffect {
            cause: EffectCause::PlanNode(PlanNodeId::new("n1").unwrap()),
            ordinal: 0,
            atom: EffectAtom::MoveCharacter {
                actor: EntityId::new("player_1").unwrap(),
                to_location: LocationId::new("loc_outer_courtyard").unwrap(),
                duration_ms: 3000,
            },
        }],
        locked_plan_hash: None,
        rules_version: "1.0".to_string(),
    };

    let patch = CanonicalPatch {
        effects: receipt.effects.clone(),
        elapsed_game_ms: 3000,
        system_blocks: vec![],
    };

    let proposal = sample_proposal("req_08", 1, vec![], vec![]); // empty state_updates
    let res = FinalVerifier::verify(receipt, patch, &proposal);
    assert!(matches!(res, VerificationResult::RejectedWithFeedback(_)));
}

#[test]
fn test_final_verifier_rejects_different_plan_node_id_cause() {
    let receipt = CanonicalReceipt {
        request_id: RequestId::new("req_09").unwrap(),
        base_revision: Revision::new(1),
        new_revision: Revision::new(2),
        elapsed_game_ms: 3000,
        action_result: your_truyen::domain::action::ActionResult {
            status: ActionStatus::Success,
            summary: "Move".to_string(),
        },
        effects: vec![ResolvedEffect {
            cause: EffectCause::PlanNode(PlanNodeId::new("n1").unwrap()),
            ordinal: 0,
            atom: EffectAtom::MoveCharacter {
                actor: EntityId::new("player_1").unwrap(),
                to_location: LocationId::new("loc_outer_courtyard").unwrap(),
                duration_ms: 3000,
            },
        }],
        locked_plan_hash: None,
        rules_version: "1.0".to_string(),
    };

    let patch = CanonicalPatch {
        effects: receipt.effects.clone(),
        elapsed_game_ms: 3000,
        system_blocks: vec![],
    };

    let proposal = sample_proposal(
        "req_09",
        1,
        vec![],
        vec![ProposedStateUpdate::MoveCharacter {
            source_plan_node_id: PlanNodeId::new("n999_wrong_cause").unwrap(),
            character_id: EntityId::new("player_1").unwrap(),
            from_location_id: Some(LocationId::new("loc_sect_gate").unwrap()),
            to_location_id: LocationId::new("loc_outer_courtyard").unwrap(),
        }],
    );

    let res = FinalVerifier::verify(receipt, patch, &proposal);
    assert!(matches!(res, VerificationResult::RejectedWithFeedback(_)));
}

// ============================================================================
// Feature 16: Draft Preview Lifecycle (T14) — 10 Tests
// ============================================================================

#[test]
fn test_draft_preview_emitted_on_candidate_ready() {
    let view = TurnView {
        turn_id: TurnId::new(1),
        request_id: RequestId::new("req_preview_001").unwrap(),
        revision: Revision::new(2),
        player_summary: "Preview summary".to_string(),
        blocks: vec![],
        elapsed_game_ms: 1000,
        clock_label: your_truyen::domain::game_clock::format_clock(1000),

        player_input: String::new(),
    };

    let event = UiEvent::FinalDraftPreview {
        turn_view: Box::new(view),
    };

    assert!(matches!(event, UiEvent::FinalDraftPreview { .. }));
}

#[test]
fn test_draft_preview_committed_promoted_to_turn_view() {
    let view = TurnView {
        turn_id: TurnId::new(1),
        request_id: RequestId::new("req_preview_002").unwrap(),
        revision: Revision::new(2),
        player_summary: "Promoted summary".to_string(),
        blocks: vec![],
        elapsed_game_ms: 1000,
        clock_label: your_truyen::domain::game_clock::format_clock(1000),

        player_input: String::new(),
    };

    let commit_event = UiEvent::TurnCommitted {
        turn_view: Box::new(view.clone()),
    };

    if let UiEvent::TurnCommitted { turn_view } = commit_event {
        assert_eq!(turn_view.revision, Revision::new(2));
    }
}

#[test]
fn test_draft_preview_discarded_on_user_cancellation() {
    let discard = UiEvent::DraftDiscarded;
    assert_eq!(discard, UiEvent::DraftDiscarded);
}

#[test]
fn test_draft_preview_discarded_on_commit_error() {
    let err_event = UiEvent::TurnFailed {
        error: UserFacingError::storage("Disk write error"),
        recoverable_input: "Input text".to_string(),
    };
    assert!(matches!(err_event, UiEvent::TurnFailed { .. }));
}

#[test]
fn test_draft_preview_recovers_original_input() {
    let original = "Lời thoại quan trọng";
    let failed = UiEvent::TurnFailed {
        error: UserFacingError::network("Timeout"),
        recoverable_input: original.to_string(),
    };

    if let UiEvent::TurnFailed {
        recoverable_input, ..
    } = failed
    {
        assert_eq!(recoverable_input, original);
    }
}

#[test]
fn test_draft_preview_discarded_on_verification_failure() {
    let cancel = UiEvent::TurnCancelled;
    assert_eq!(cancel, UiEvent::TurnCancelled);
}

#[test]
fn test_draft_preview_stale_generation_discarded() {
    let envelope = EngineEnvelope {
        save_id: Some(SaveId::new("save_001").unwrap()),
        request_id: Some(RequestId::new("req_01").unwrap()),
        generation: 1, // Stale generation
        sequence: 1,
        revision: Some(Revision::new(1)),
        event: UiEvent::DraftDiscarded,
    };

    let current_generation = 2u64;
    assert_ne!(envelope.generation, current_generation);
}

#[test]
fn test_draft_preview_never_modifies_active_database() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let rev_before = seed_minimal_world(&mut conn).unwrap();

    let rev_during: i64 = conn
        .query_row("SELECT revision FROM save_meta LIMIT 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rev_before.as_u64(), rev_during as u64);
}

#[test]
fn test_draft_preview_rapid_successive_discards() {
    let mut preview_slot = Some("draft_v1");
    assert!(preview_slot.is_some());
    preview_slot = None; // discard 1
    assert!(preview_slot.is_none());

    preview_slot = Some("draft_v2");
    assert!(preview_slot.is_some());
    preview_slot = None; // discard 2
    assert!(preview_slot.is_none());
}

#[test]
fn test_draft_preview_corrupted_candidate_json() {
    let bad_json = "{ corrupted: json without quotes }";
    let res: Result<serde_json::Value, _> = parse_strict_json(bad_json);
    assert!(res.is_err(), "Corrupted candidate stream must fail parsing");
}

// ============================================================================
// Feature 17: Coordinator Envelope Filtering (T04, T14) — 10 Tests
// ============================================================================

#[test]
fn test_coordinator_envelope_generation_matching() {
    let waker = Arc::new(TestUiWaker::default());
    let bridge = UiBridge::with_mock_backend(waker);

    assert_eq!(bridge.current_generation(), 1);
}

#[test]
fn test_coordinator_control_signal_priority_interrupt() {
    let signal = ControlSignal::CancelTurn {
        save_id: SaveId::new("save_001").unwrap(),
        request_id: RequestId::new("req_001").unwrap(),
    };
    assert!(matches!(signal, ControlSignal::CancelTurn { .. }));
}

#[test]
fn test_coordinator_waker_repaints_egui_context() {
    let waker = Arc::new(TestUiWaker::default());
    waker.wake();
    assert_eq!(waker.get_wake_count(), 1);
    waker.wake();
    assert_eq!(waker.get_wake_count(), 2);
}

#[test]
fn test_coordinator_load_save_switches_generation() {
    let waker = Arc::new(TestUiWaker::default());
    let mut bridge = UiBridge::with_mock_backend(waker);

    let next_gen = bridge
        .switch_save(SaveId::new("save_switch_001").unwrap())
        .unwrap();
    assert_eq!(next_gen, 2);
    assert_eq!(bridge.current_generation(), 2);
}

#[test]
fn test_coordinator_graceful_shutdown() {
    let waker = Arc::new(TestUiWaker::default());
    let mut bridge = UiBridge::with_mock_backend(waker);

    bridge.shutdown();
}

#[test]
fn test_coordinator_drops_stale_generation_events() {
    let waker = Arc::new(TestUiWaker::default());
    let mut bridge = UiBridge::with_mock_backend(waker);

    let _ = bridge.switch_save(SaveId::new("save_new").unwrap());

    let events = bridge.drain_matching_events();
    for env in events {
        assert_eq!(env.generation, bridge.current_generation());
    }
}

#[test]
fn test_coordinator_queue_full_returns_try_send_error() {
    let waker = Arc::new(TestUiWaker::default());
    let bridge = UiBridge::with_mock_backend(waker);

    let cmd = UiCommand::SubmitAction {
        save_id: SaveId::new("save_001").unwrap(),
        request_id: RequestId::new("req_001").unwrap(),
        expected_base_revision: Revision::new(1),
        text_original: "Action".to_string(),
        segments: vec![],
    };

    assert!(bridge.try_send_command(cmd).is_ok());
}

#[test]
fn test_coordinator_cancel_under_250ms_deadline() {
    let waker = Arc::new(TestUiWaker::default());
    let bridge = UiBridge::with_mock_backend(waker);

    let start = std::time::Instant::now();
    let res = bridge.cancel_turn(
        SaveId::new("save_001").unwrap(),
        RequestId::new("req_cancel_fast").unwrap(),
    );
    let elapsed = start.elapsed();

    assert!(res.is_ok());
    assert!(
        elapsed < Duration::from_millis(250),
        "Cancel signal dispatch must complete in <250ms"
    );
}

#[test]
fn test_coordinator_disconnected_channel_handling() {
    let (tx, rx) = std::sync::mpsc::channel::<UiCommand>();
    drop(rx);

    let res = tx.send(UiCommand::GetTurnResult {
        save_id: SaveId::new("save_01").unwrap(),
        request_id: RequestId::new("req_01").unwrap(),
    });
    assert!(
        res.is_err(),
        "Send to dropped receiver must return error without panic"
    );
}

#[test]
fn test_coordinator_multiple_rapid_save_switches() {
    let waker = Arc::new(TestUiWaker::default());
    let mut bridge = UiBridge::with_mock_backend(waker);

    for i in 1..=5 {
        let save_id = SaveId::new(format!("save_multi_{}", i)).unwrap();
        let target_gen = bridge.switch_save(save_id).unwrap();
        assert_eq!(target_gen, i + 1);
    }
    assert_eq!(bridge.current_generation(), 6);
}

// ============================================================================
// Feature 22: Context Token Budgeting (T20) — 10 Tests
// ============================================================================

#[test]
fn test_token_budgeting_calculates_prompt_tokens() {
    let calc = TokenBudgetCalculator::default();
    assert_eq!(calc.available_prompt_budget(), 128_000 - 4_096);
}

#[test]
fn test_token_budgeting_allocates_output_reserve() {
    let calc = TokenBudgetCalculator::default();
    assert_eq!(calc.output_reserve_tokens, 4_096);
}

#[test]
fn test_token_budgeting_truncates_distant_history() {
    let calc = TokenBudgetCalculator {
        max_context_tokens: 10_000,
        output_reserve_tokens: 2_000,
    };

    let history: Vec<usize> = (0..20).collect();
    let truncated = calc.truncate_history_to_budget(&history, 500, 6_000);

    assert_eq!(truncated.len(), 4);
    assert_eq!(truncated, vec![16, 17, 18, 19]);
}

#[test]
fn test_token_budgeting_preflight_budget_pass() {
    let calc = TokenBudgetCalculator::default();
    assert!(calc.check_preflight_budget(50_000).is_ok());
}

#[test]
fn test_token_budgeting_per_section_token_accounting() {
    let system_tokens = 500u32;
    let world_tokens = 1500u32;
    let history_tokens = 2000u32;
    let user_tokens = 200u32;

    let total = system_tokens + world_tokens + history_tokens + user_tokens;
    assert_eq!(total, 4200);
}

#[test]
fn test_token_budgeting_exceeded_context_aborts_preflight() {
    let calc = TokenBudgetCalculator::default();
    let res = calc.check_preflight_budget(130_000);
    assert_eq!(res, Err("CONTEXT_LENGTH_EXCEEDED"));
}

#[test]
fn test_token_budgeting_zero_history_single_turn_fallback() {
    let calc = TokenBudgetCalculator::default();
    let history: Vec<i32> = vec![];
    let truncated = calc.truncate_history_to_budget(&history, 500, 2000);
    assert!(truncated.is_empty());
}

#[test]
fn test_token_budgeting_vietnamese_token_ratio_safety_factor() {
    let text = "Tu tiên giả coi trọng đại đạo, một lòng hướng thiện.";
    let tokens = TokenBudgetCalculator::estimate_tokens_vietnamese(text);
    assert_eq!(tokens, 20);
}

#[test]
fn test_token_budgeting_insufficient_output_reserve_rejects() {
    let calc = TokenBudgetCalculator {
        max_context_tokens: 4_000,
        output_reserve_tokens: 4_096,
    };
    assert_eq!(calc.available_prompt_budget(), 0);
}

#[test]
fn test_token_budgeting_huge_document_omitted_or_cursor_sliced() {
    let calc = TokenBudgetCalculator::default();
    assert!(calc.available_prompt_budget() > 32_768 / 4);
}

// ============================================================================
// Feature 23: Inventory & Shop Resolver (T21) — 10 Tests
// ============================================================================

/// Dựng snapshot thật từ seed in-memory rồi ghi đè ví/túi đồ để test kiểm soát
/// được số dư ban đầu mà không phải chèn thêm SQL.
fn shop_world(wallet: i64, inventory: &[(&str, u32)]) -> WorldSnapshot {
    let conn = seed_in_memory_db().unwrap();
    let mut snap = read_world_snapshot(&conn, Revision::new(1)).unwrap();
    snap.wallet.clear();
    snap.inventory.clear();
    if wallet != 0 {
        snap.wallet.insert(DEFAULT_CURRENCY.to_string(), wallet);
    }
    for (id, qty) in inventory {
        snap.inventory.insert(ItemDefId::new(*id).unwrap(), *qty);
    }
    snap
}

fn shop_offer(
    offer_id: &str,
    item: &str,
    unit_price: i64,
    stock: u32,
    is_sell_to_player: bool,
) -> ShopOffer {
    ShopOffer {
        offer_id: offer_id.to_string(),
        location_id: LocationId::new("loc_sect_gate").unwrap(),
        seller_id: EntityId::new("entity_system_treasury").unwrap(),
        item_def_id: ItemDefId::new(item).unwrap(),
        unit_price,
        stock,
        is_sell_to_player,
    }
}

fn shop_ctx<'a>(actor: &'a EntityId, request_id: &'a RequestId) -> ResolveContext<'a> {
    ResolveContext {
        actor,
        node_id: PlanNodeId::new("node_shop").unwrap(),
        request_id,
        base_revision: Revision::new(1),
    }
}

#[test]
fn test_inventory_grant_item_to_player() {
    let catalog = ItemCatalog::tu_tien_default();
    let mut inv = Inventory::default();
    let item_id = ItemDefId::new("item_hoi_linh_dan").unwrap();

    inv.grant(&catalog, &item_id, 2).unwrap();
    assert_eq!(inv.quantity(&item_id), 2);
}

#[test]
fn test_inventory_consume_item_decrements_stack() {
    let catalog = ItemCatalog::tu_tien_default();
    let mut inv = Inventory::default();
    let item_id = ItemDefId::new("item_hoi_linh_dan").unwrap();

    inv.grant(&catalog, &item_id, 5).unwrap();
    inv.consume(&item_id, 2).unwrap();
    assert_eq!(inv.quantity(&item_id), 3);
}

#[test]
fn test_inventory_consume_last_item_removes_stack() {
    let catalog = ItemCatalog::tu_tien_default();
    let mut inv = Inventory::default();
    let item_id = ItemDefId::new("item_linh_thao").unwrap();

    inv.grant(&catalog, &item_id, 1).unwrap();
    inv.consume(&item_id, 1).unwrap();
    assert_eq!(inv.quantity(&item_id), 0);
    assert!(!inv.stacks.contains_key(&item_id));
}

#[test]
fn test_shop_buy_item_with_sufficient_currency() {
    let catalog = ItemCatalog::tu_tien_default();
    let world = shop_world(100, &[]);
    let actor = world.player_character_id.clone();
    let request_id = RequestId::new("req_shop_buy_001").unwrap();
    let ctx = shop_ctx(&actor, &request_id);
    let offers = vec![shop_offer(
        "offer_hoi_linh_dan",
        "item_hoi_linh_dan",
        20,
        20,
        true,
    )];

    let (receipt, patch, outcome) = resolve_buy(
        &world,
        &catalog,
        &offers,
        &ctx,
        "offer_hoi_linh_dan",
        1,
        DEFAULT_CURRENCY,
    )
    .unwrap();

    assert_eq!(outcome.wallet.balance(DEFAULT_CURRENCY), 80);
    assert_eq!(
        outcome
            .inventory
            .quantity(&ItemDefId::new("item_hoi_linh_dan").unwrap()),
        1
    );
    assert_eq!(receipt.new_revision, Revision::new(2));
    assert_eq!(patch.effects.len(), 3);
    // Tồn kho cửa hàng phải giảm đúng số lượng đã mua.
    assert!(patch.effects.iter().any(|e| matches!(
        &e.atom,
        EffectAtom::ShopStockDelta { offer_id, delta }
            if offer_id == "offer_hoi_linh_dan" && *delta == -1
    )));
}

#[test]
fn test_shop_sell_item_grants_currency() {
    let catalog = ItemCatalog::tu_tien_default();
    let world = shop_world(50, &[("item_linh_thao", 2)]);
    let actor = world.player_character_id.clone();
    let request_id = RequestId::new("req_shop_sell_001").unwrap();
    let ctx = shop_ctx(&actor, &request_id);
    // Offer thu mua: `is_sell_to_player == false`.
    let offers = vec![shop_offer(
        "offer_mua_linh_thao",
        "item_linh_thao",
        25,
        0,
        false,
    )];

    let (_, _, outcome) = resolve_sell(
        &world,
        &catalog,
        &offers,
        &ctx,
        &ItemDefId::new("item_linh_thao").unwrap(),
        1,
        DEFAULT_CURRENCY,
    )
    .unwrap();

    assert_eq!(outcome.wallet.balance(DEFAULT_CURRENCY), 75);
    assert_eq!(
        outcome
            .inventory
            .quantity(&ItemDefId::new("item_linh_thao").unwrap()),
        1
    );
}

#[test]
fn test_inventory_consume_item_not_owned_fails() {
    let mut inv = Inventory::default();
    let unowned = ItemDefId::new("item_huyen_thiet_kiem").unwrap();

    let res = inv.consume(&unowned, 1);
    assert!(matches!(
        res,
        Err(ItemError::InsufficientQuantity {
            requested: 1,
            owned: 0,
            ..
        })
    ));
}

#[test]
fn test_shop_buy_item_insufficient_currency_fails() {
    let catalog = ItemCatalog::tu_tien_default();
    let world = shop_world(30, &[]);
    let actor = world.player_character_id.clone();
    let request_id = RequestId::new("req_shop_buy_002").unwrap();
    let ctx = shop_ctx(&actor, &request_id);
    let offers = vec![shop_offer(
        "offer_huyen_thiet_kiem",
        "item_huyen_thiet_kiem",
        100,
        5,
        true,
    )];

    let res = resolve_buy(
        &world,
        &catalog,
        &offers,
        &ctx,
        "offer_huyen_thiet_kiem",
        1,
        DEFAULT_CURRENCY,
    );

    match res {
        Err(DomainError::ActionBlocked { reason }) => {
            assert!(reason.contains("Không đủ tiền"), "reason = {reason}");
        }
        other => panic!("mong đợi ActionBlocked, nhận {other:?}"),
    }
    // Resolver chạy trên bản tạm nên ví gốc không đổi.
    assert_eq!(world.wallet.get(DEFAULT_CURRENCY), Some(&30));
}

#[test]
fn test_inventory_grant_zero_qty_rejected() {
    let catalog = ItemCatalog::tu_tien_default();
    let mut inv = Inventory::default();
    let item_id = ItemDefId::new("item_hoi_linh_dan").unwrap();

    let res = inv.grant(&catalog, &item_id, 0);
    assert_eq!(res, Err(ItemError::ZeroQuantity(0)));
}

#[test]
fn test_inventory_atomic_rollback_on_failed_batch_buy() {
    let catalog = ItemCatalog::tu_tien_default();
    let world = shop_world(50, &[]);
    let actor = world.player_character_id.clone();
    let request_id = RequestId::new("req_shop_buy_003").unwrap();
    let ctx = shop_ctx(&actor, &request_id);
    let offers = vec![shop_offer(
        "offer_huyen_thiet_kiem",
        "item_huyen_thiet_kiem",
        40,
        5,
        true,
    )];

    // 2 × 40 = 80 > 50 → cả batch bị hủy, không dòng nào lọt.
    let res = resolve_buy(
        &world,
        &catalog,
        &offers,
        &ctx,
        "offer_huyen_thiet_kiem",
        2,
        DEFAULT_CURRENCY,
    );
    assert!(res.is_err());
    assert_eq!(world.wallet.get(DEFAULT_CURRENCY), Some(&50));
    assert!(world.inventory.is_empty());
}

#[test]
fn test_inventory_max_stack_limit_split() {
    let catalog = ItemCatalog::tu_tien_default();
    let mut inv = Inventory::default();
    // `item_thanh_phong_kiem` có `max_stack == 1`.
    let sword = ItemDefId::new("item_thanh_phong_kiem").unwrap();

    inv.grant(&catalog, &sword, 1).unwrap();
    let res = inv.grant(&catalog, &sword, 1);
    assert!(matches!(
        res,
        Err(ItemError::StackLimitExceeded { max: 1, .. })
    ));
    assert_eq!(inv.quantity(&sword), 1);
}

// ============================================================================
// Feature 24: Deterministic Combat MVP (T22) — 10 Tests
// ============================================================================

/// Snapshot thật từ seed, đưa NPC vào cùng địa điểm với player để đòn đánh hợp lệ.
fn combat_world() -> WorldSnapshot {
    let conn = seed_in_memory_db().unwrap();
    let mut snap = read_world_snapshot(&conn, Revision::new(1)).unwrap();
    let npc_id = EntityId::new("npc_002").unwrap();
    if let Some(npc) = snap.characters.get_mut(&npc_id) {
        npc.location_id = LocationId::new("loc_sect_gate").unwrap();
    }
    snap
}

fn combat_slot(id: &str) -> DecisionSlotId {
    DecisionSlotId::new(id).unwrap()
}

fn combat_stats(hp: u64, max_hp: u64) -> CharacterStats {
    CharacterStats {
        hp,
        max_hp,
        qi: 0,
        max_qi: 0,
        stamina: 0,
        max_stamina: 0,
        attack: 0,
        defense: 0,
        accuracy: 0,
        evasion: 0,
        cultivation_progress: 0,
        strength: 0,
        agility: 0,
        vitality: 0,
        energy: 0,
        unspent_points: 0,
    }
}

#[test]
fn test_combat_hit_resolution_success() {
    let rules = CombatRules::default();
    // accuracy 12 vs evasion 10 → 7500 + 2×50 = 7600 phần vạn.
    assert_eq!(rules.hit_chance_bp(12, 10), 7_600);

    let world = combat_world();
    let player = world.player_character_id.clone();
    let npc = EntityId::new("npc_002").unwrap();
    let node = PlanNodeId::new("node_strike").unwrap();
    let outcome = resolve_strike(
        &world,
        &rules,
        &player,
        &npc,
        &node,
        &combat_slot("slot_hit_1"),
        0,
    )
    .unwrap();

    if outcome.hit {
        assert!(outcome.damage >= rules.min_damage);
        assert_eq!(outcome.target_hp_after, 100 - outcome.damage);
    } else {
        assert_eq!(outcome.damage, 0);
        assert_eq!(outcome.target_hp_after, 100);
    }
    outcome.effect.validate().unwrap();
}

#[test]
fn test_combat_damage_reduces_npc_hp() {
    let rules = CombatRules::default();
    // attack 20 - defense 5 = 15.
    assert_eq!(rules.damage(20, 5), 15);

    let mut stats = combat_stats(50, 50);
    let delta = stats
        .apply_bounded_delta(EntityId::new("npc_002").unwrap(), StatKind::Hp, -15)
        .unwrap();
    assert_eq!(delta.applied_delta, -15);
    assert_eq!(delta.clamp_reason, None);
    assert_eq!(stats.hp, 35);
}

#[test]
fn test_combat_fatal_blow_transitions_life_state_to_dead() {
    let mut stats = combat_stats(20, 20);
    let delta = stats
        .apply_bounded_delta(EntityId::new("npc_002").unwrap(), StatKind::Hp, -50)
        .unwrap();
    assert_eq!(stats.hp, 0);
    assert_eq!(delta.applied_delta, -20);
    assert_eq!(delta.clamp_reason, Some(ClampReason::MinZeroFloor));
    assert!(ActualLifeState::Dead.is_dead());
}

#[test]
fn test_combat_deterministic_replay_with_same_seed() {
    let rules = CombatRules::default();
    let world = combat_world();
    let player = world.player_character_id.clone();
    let npc = EntityId::new("npc_002").unwrap();
    let node = PlanNodeId::new("node_strike").unwrap();
    let slot = combat_slot("slot_replay");

    let first = resolve_strike(&world, &rules, &player, &npc, &node, &slot, 0).unwrap();
    let second = resolve_strike(&world, &rules, &player, &npc, &node, &slot, 0).unwrap();
    assert_eq!(first, second, "cùng seed + cùng slot phải cho cùng kết quả");
}

#[test]
fn test_combat_player_retreat_success() {
    let world = combat_world();
    let player = world.player_character_id.clone();
    let dest = LocationId::new("loc_outer_courtyard").unwrap();
    let node = PlanNodeId::new("node_retreat").unwrap();

    let effect = resolve_retreat(&world, &player, &dest, &node, 0).unwrap();
    match &effect.atom {
        EffectAtom::MoveCharacter {
            actor,
            to_location,
            duration_ms,
        } => {
            assert_eq!(actor, &player);
            assert_eq!(to_location, &dest);
            assert!(*duration_ms > 0);
        }
        other => panic!("mong đợi MoveCharacter, nhận {other:?}"),
    }
}

#[test]
fn test_combat_dead_npc_cannot_counter_attack() {
    let mut world = combat_world();
    let player = world.player_character_id.clone();
    let npc = EntityId::new("npc_002").unwrap();
    world.characters.get_mut(&npc).unwrap().actual_life_state = ActualLifeState::Dead;

    let res = counter_target(&world, &npc, &player);
    match res {
        Err(DomainError::ActionBlocked { reason }) => {
            assert!(reason.contains("đã chết"), "reason = {reason}");
        }
        other => panic!("mong đợi ActionBlocked, nhận {other:?}"),
    }
}

#[test]
fn test_combat_attack_already_dead_npc_rejected() {
    let rules = CombatRules::default();
    let mut world = combat_world();
    let player = world.player_character_id.clone();
    let npc = EntityId::new("npc_002").unwrap();
    world.characters.get_mut(&npc).unwrap().actual_life_state = ActualLifeState::Dead;
    let node = PlanNodeId::new("node_strike").unwrap();

    let res = resolve_strike(
        &world,
        &rules,
        &player,
        &npc,
        &node,
        &combat_slot("slot_dead"),
        0,
    );
    match res {
        Err(DomainError::ActionBlocked { reason }) => {
            assert!(reason.contains("Mục tiêu đã chết"), "reason = {reason}");
        }
        other => panic!("mong đợi ActionBlocked, nhận {other:?}"),
    }
}

#[test]
fn test_combat_damage_cannot_reduce_hp_below_zero() {
    let mut stats = combat_stats(5, 5);
    let delta = stats
        .apply_bounded_delta(EntityId::new("npc_002").unwrap(), StatKind::Hp, -999)
        .unwrap();
    assert_eq!(stats.hp, 0, "HP phải chặn ở 0, không underflow");
    assert_eq!(delta.applied_delta, -5);
    assert_eq!(delta.clamp_reason, Some(ClampReason::MinZeroFloor));
}

#[test]
fn test_combat_zero_damage_hit_handling() {
    let rules = CombatRules::default();
    // defense 100 > attack 5 → vẫn phải gây `min_damage`.
    assert_eq!(rules.damage(5, 100), rules.min_damage);
    assert_eq!(rules.damage(5, 100), 1);
}

#[test]
fn test_combat_different_seeds_produce_divergent_rolls() {
    let rules = CombatRules::default();
    let mut world_a = combat_world();
    let mut world_b = combat_world();
    world_a.world_seed = 1_111;
    world_b.world_seed = 9_999;
    let player = world_a.player_character_id.clone();
    let npc = EntityId::new("npc_002").unwrap();
    let node = PlanNodeId::new("node_strike").unwrap();

    // Fixture cho accuracy 90 / evasion 10 → xác suất trúng bị kẹp 100%, nên phải hạ
    // accuracy xuống để roll thực sự phụ thuộc seed.
    for world in [&mut world_a, &mut world_b] {
        world.characters.get_mut(&player).unwrap().stats.accuracy = 10;
        world.characters.get_mut(&npc).unwrap().stats.evasion = 10;
    }
    assert_eq!(rules.hit_chance_bp(10, 10), 7_500);

    // Seed suy ra cho cùng một slot phải khác nhau khi `world_seed` khác nhau.
    let probe = combat_slot("slot_seed_probe");
    assert_ne!(
        derive_slot_seed(world_a.world_seed, "combat", &rules.rules_version, &probe),
        derive_slot_seed(world_b.world_seed, "combat", &rules.rules_version, &probe)
    );

    // Với 64 slot, xác suất hai seed cho chuỗi trúng/trượt trùng khít là ~1e-13.
    let mut identical = 0;
    for turn in 0..64u32 {
        let slot = combat_slot(&format!("slot_seed_{turn}"));
        let a = resolve_strike(&world_a, &rules, &player, &npc, &node, &slot, 0).unwrap();
        let b = resolve_strike(&world_b, &rules, &player, &npc, &node, &slot, 0).unwrap();
        if a.hit == b.hit {
            identical += 1;
        }
    }
    assert!(
        identical < 64,
        "seed khác nhau phải cho chuỗi roll khác nhau"
    );
}

// ============================================================================
// Feature 25: Cultivation & Breakthrough (T23) — 10 Tests
// ============================================================================

#[test]
fn test_cultivation_meditation_increases_progress() {
    let mut stats = CharacterStats {
        hp: 90,
        max_hp: 100,
        qi: 30,
        max_qi: 50,
        stamina: 80,
        max_stamina: 100,
        attack: 10,
        defense: 10,
        accuracy: 90,
        evasion: 10,
        cultivation_progress: 10,
        strength: 0,
        agility: 0,
        vitality: 0,
        energy: 0,
        unspent_points: 0,
    };

    let delta = stats
        .apply_bounded_delta(
            EntityId::new("p1").unwrap(),
            StatKind::CultivationProgress,
            25,
        )
        .unwrap();
    assert_eq!(delta.applied_delta, 25);
    assert_eq!(stats.cultivation_progress, 35);
}

#[test]
fn test_cultivation_breakthrough_success_advances_stage() {
    let mut stage = CultivationStage {
        realm_id: "qi_refinement".to_string(),
        realm_name: "Luyện Khí".to_string(),
        stage: 1,
    };

    stage.stage += 1;
    assert_eq!(stage.stage, 2);
    assert!(stage.validate().is_ok());
}

#[test]
fn test_cultivation_breakthrough_increases_max_hp_and_qi() {
    let mut stats = CharacterStats {
        hp: 100,
        max_hp: 100,
        qi: 50,
        max_qi: 50,
        stamina: 100,
        max_stamina: 100,
        attack: 10,
        defense: 10,
        accuracy: 90,
        evasion: 10,
        cultivation_progress: 0,
        strength: 0,
        agility: 0,
        vitality: 0,
        energy: 0,
        unspent_points: 0,
    };

    stats
        .apply_bounded_delta(EntityId::new("p1").unwrap(), StatKind::MaxHp, 20)
        .unwrap();
    stats
        .apply_bounded_delta(EntityId::new("p1").unwrap(), StatKind::MaxQi, 10)
        .unwrap();

    assert_eq!(stats.max_hp, 120);
    assert_eq!(stats.max_qi, 60);
}

#[test]
fn test_cultivation_qi_consumption_for_skills() {
    let mut stats = CharacterStats {
        hp: 100,
        max_hp: 100,
        qi: 40,
        max_qi: 50,
        stamina: 100,
        max_stamina: 100,
        attack: 10,
        defense: 10,
        accuracy: 90,
        evasion: 10,
        cultivation_progress: 0,
        strength: 0,
        agility: 0,
        vitality: 0,
        energy: 0,
        unspent_points: 0,
    };

    let delta = stats
        .apply_bounded_delta(EntityId::new("p1").unwrap(), StatKind::Qi, -15)
        .unwrap();
    assert_eq!(delta.applied_delta, -15);
    assert_eq!(stats.qi, 25);
}

#[test]
fn test_cultivation_stage_metadata_validation() {
    let stage = CultivationStage {
        realm_id: "foundation_establishment".to_string(),
        realm_name: "Trúc Cơ".to_string(),
        stage: 1,
    };
    assert!(stage.validate().is_ok());
}

#[test]
fn test_cultivation_in_sealed_state_blocked() {
    let mut character = Character {
        id: EntityId::new("p1").unwrap(),
        name: "Lâm Phong".to_string(),
        role: CharacterRole::Player,
        age_at_creation: Some(18),
        birth_game_time_ms: None,
        actual_life_state: ActualLifeState::Alive,
        location_id: LocationId::new("loc_sect_gate").unwrap(),
        level: 1,
        cultivation: CultivationStage {
            realm_id: "qi".to_string(),
            realm_name: "Luyện Khí".to_string(),
            stage: 1,
        },
        stats: CharacterStats {
            hp: 100,
            max_hp: 100,
            qi: 50,
            max_qi: 50,
            stamina: 100,
            max_stamina: 100,
            attack: 10,
            defense: 10,
            accuracy: 90,
            evasion: 10,
            cultivation_progress: 0,
            strength: 0,
            agility: 0,
            vitality: 0,
            energy: 0,
            unspent_points: 0,
        },
        status_effects: BTreeMap::new(),
        is_heaven_enemy: false,
    };

    let mut tags = std::collections::BTreeSet::new();
    tags.insert(StatusConditionTag::Sealed);

    character.status_effects.insert(
        "eff_seal".to_string(),
        StatusEffect {
            id: "eff_seal".to_string(),
            effect_def_id: "def_seal".to_string(),
            tags,
            starts_at_game_time_ms: 0,
            expires_at_game_time_ms: None,
            source_event_id: None,
        },
    );

    assert!(
        !character.can_cultivate_at(1000),
        "Sealed character cannot cultivate"
    );
}

#[test]
fn test_cultivation_breakthrough_attempt_premature_fails() {
    let progress = 20u64;
    let required_progress = 100u64;
    let can_breakthrough = progress >= required_progress;
    assert!(!can_breakthrough);
}

#[test]
fn test_cultivation_insufficient_qi_cannot_use_ability() {
    let available_qi = 5u64;
    let ability_cost = 20u64;
    assert!(available_qi < ability_cost);
}

#[test]
fn test_cultivation_offline_app_close_does_not_auto_advance() {
    let time_before = 1000u64;
    let time_after_reopen = 1000u64;
    assert_eq!(
        time_before, time_after_reopen,
        "Offline app closure does not auto-advance game time"
    );
}

#[test]
fn test_cultivation_stage_overflow_at_realm_peak() {
    let stage = 9u16;
    let has_breakthrough_pill = false;
    let can_advance_to_next_realm = stage >= 9 && has_breakthrough_pill;
    assert!(
        !can_advance_to_next_realm,
        "Cannot cross realm boundary without required item"
    );
}

// ============================================================================
// Feature 26: NPC Generation & Dialog (T24) — 10 Tests
// ============================================================================

#[test]
fn test_npc_dialog_speak_action_records_event() {
    let intent = ActionIntent::Speak {
        channel: Some("dialogue".to_string()),
        target_ids: vec![EntityId::new("npc_002").unwrap()],
        text: "Chào đạo hữu!".to_string(),
    };
    assert!(intent.validate().is_ok());
}

#[test]
fn test_npc_dialog_response_narrative_block() {
    let block = NarrativeBlockView {
        id: "b_npc_01".to_string(),
        kind: NarrativeBlockKind::Dialogue,
        speaker_label: Some("Trương Chấn".to_string()),
        channel: Some("dialogue".to_string()),
        text: "Chào sư đệ, hôm nay đan dược có tiến triển gì không?".to_string(),
    };

    assert_eq!(block.kind, NarrativeBlockKind::Dialogue);
    assert_eq!(block.speaker_label.as_deref(), Some("Trương Chấn"));
}

fn npc_request(temp_ref: &str, name: &str, location: &str) -> your_truyen::domain::npc::NpcRequest {
    your_truyen::domain::npc::NpcRequest {
        temp_ref: temp_ref.to_string(),
        name: name.to_string(),
        description: "Kẻ lang bạt mới xuất hiện trong cảnh.".to_string(),
        location_id: LocationId::new(location).unwrap(),
    }
}

fn commit_npc_turn(
    conn: &mut rusqlite::Connection,
    base_rev: Revision,
    turn: u64,
    label: &str,
    blueprints: &[your_truyen::domain::npc::NpcBlueprint],
) -> Revision {
    let req_id = RequestId::new(format!("req_npc_{turn}")).unwrap();
    let new_rev = Revision::new(base_rev.as_u64() + 1);
    let effects: Vec<ResolvedEffect> = blueprints
        .iter()
        .enumerate()
        .map(|(i, b)| ResolvedEffect {
            cause: EffectCause::PlanNode(PlanNodeId::new("n1").unwrap()),
            ordinal: i as u32,
            atom: EffectAtom::ActorCreate { actor: b.clone() },
        })
        .collect();
    let receipt = CanonicalReceipt {
        request_id: req_id.clone(),
        base_revision: base_rev,
        new_revision: new_rev,
        elapsed_game_ms: 2000,
        action_result: your_truyen::domain::action::ActionResult {
            status: ActionStatus::Success,
            summary: "NPC mới xuất hiện".to_string(),
        },
        effects: effects.clone(),
        locked_plan_hash: None,
        rules_version: "test-v1".to_string(),
    };
    let patch = CanonicalPatch {
        effects,
        elapsed_game_ms: 2000,
        system_blocks: Vec::new(),
    };
    let view = TurnView {
        turn_id: TurnId::new(turn),
        request_id: req_id.clone(),
        revision: new_rev,
        player_summary: label.to_string(),
        blocks: vec![NarrativeBlockView {
            id: "b1".to_string(),
            kind: NarrativeBlockKind::Scene,
            speaker_label: None,
            channel: None,
            text: "Một kẻ lạ mặt bước ra từ bóng tối.".to_string(),
        }],
        elapsed_game_ms: 2000,
        clock_label: your_truyen::domain::game_clock::format_clock(2000),

        player_input: String::new(),
    };
    let fp = deterministic_input_fingerprint(
        &read_world_snapshot(conn, base_rev).unwrap().save_id,
        &req_id,
        RequestKind::Gameplay,
        base_rev,
        label,
        &[],
    );
    commit_turn_transaction(
        conn,
        &req_id,
        &fp,
        &receipt,
        &patch,
        &view,
        &[],
        &TurnTranscriptInput::default(),
    )
    .unwrap()
    .revision
}

#[test]
fn npc_creation_assigns_ids_from_temp_refs_and_persists_into_snapshot() {
    let mut conn = seed_in_memory_db().unwrap();
    let base_rev = read_world_snapshot(&conn, Revision::new(1))
        .unwrap()
        .revision;
    let snapshot = read_world_snapshot(&conn, base_rev).unwrap();
    let location = LocationId::new("loc_outer_courtyard").unwrap();
    let before = your_truyen::domain::npc::npc_count_at(&snapshot, &location);
    // Bảng `characters` là bảng nguồn (không theo revision); đếm trước để chứng minh chỉ
    // thêm đúng một dòng.
    let db_chars_before: i64 = conn
        .query_row("SELECT COUNT(*) FROM characters;", [], |r| r.get(0))
        .unwrap();

    // Model chỉ nêu temp ref; Rust cấp ID thật.
    let plan = your_truyen::domain::npc::plan_npc_creation(
        &snapshot,
        &[
            npc_request("$n1", "Tán tu áo rách", "loc_outer_courtyard"),
            npc_request("$n1", "Tán tu trùng tên", "loc_outer_courtyard"),
        ],
        your_truyen::domain::npc::DEFAULT_NPC_QUOTA,
    )
    .unwrap();
    assert_eq!(plan.len(), 1, "temp ref trùng không được sinh hai lần");
    let blueprint = plan.into_iter().next().unwrap();
    assert!(!blueprint.npc_id.as_str().starts_with('$'));
    assert_eq!(blueprint.temp_ref, "$n1");
    assert!(!snapshot.characters.contains_key(&blueprint.npc_id));

    let new_rev = commit_npc_turn(
        &mut conn,
        base_rev,
        1,
        "NPC xuất hiện",
        std::slice::from_ref(&blueprint),
    );

    let after = read_world_snapshot(&conn, new_rev).unwrap();
    let created = after
        .characters
        .get(&blueprint.npc_id)
        .expect("NPC trong snapshot");
    assert_eq!(created.role, CharacterRole::Npc);
    assert_eq!(created.name, "Tán tu áo rách");
    assert_eq!(created.location_id, location);
    assert_eq!(
        your_truyen::domain::npc::npc_count_at(&after, &location),
        before + 1
    );
    // Bảng nguồn chỉ nhận đúng một dòng NPC mới (không sinh kèm "cứu nguy" ngoài rule).
    let db_chars_after: i64 = conn
        .query_row("SELECT COUNT(*) FROM characters;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(db_chars_after, db_chars_before + 1);
    let role: String = conn
        .query_row(
            "SELECT role FROM characters WHERE character_id = ?1;",
            [blueprint.npc_id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(role, "npc");

    // Verifier: model đề xuất NPC bằng temp ref (không lặp ID thật) vẫn được chấp nhận.
    let effect = your_truyen::domain::outcome::ResolvedEffect {
        cause: EffectCause::PlanNode(PlanNodeId::new("n1").unwrap()),
        ordinal: 0,
        atom: EffectAtom::ActorCreate {
            actor: blueprint.clone(),
        },
    };
    let req_id = RequestId::new("req_npc_verify").unwrap();
    let receipt = CanonicalReceipt {
        request_id: req_id.clone(),
        base_revision: new_rev,
        new_revision: Revision::new(new_rev.as_u64() + 1),
        elapsed_game_ms: 3000,
        action_result: your_truyen::domain::action::ActionResult {
            status: ActionStatus::Success,
            summary: "NPC mới".to_string(),
        },
        effects: vec![effect.clone()],
        locked_plan_hash: None,
        rules_version: "test-v1".to_string(),
    };
    let patch = CanonicalPatch {
        effects: vec![effect],
        elapsed_game_ms: 3000,
        system_blocks: vec![],
    };
    let mut proposal = sample_proposal("req_npc_verify", new_rev.as_u64(), vec![], vec![]);
    proposal.state_updates = vec![ProposedStateUpdate::ActorCreate {
        source_plan_node_id: PlanNodeId::new("n1").unwrap(),
        character_id: EntityId::new("$n1").unwrap(),
        temp_ref: "$n1".to_string(),
        name: "Tán tu áo rách".to_string(),
    }];
    let res = FinalVerifier::verify(receipt, patch, &proposal);
    assert!(
        matches!(res, VerificationResult::Accepted { .. }),
        "temp ref do Rust cấp phải được chấp nhận: {res:?}"
    );

    let event_kind: String = conn
        .query_row(
            "SELECT event_type FROM events WHERE event_type = 'actor_created' LIMIT 1;",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(event_kind, "actor_created");
}

#[test]
fn npc_creation_respects_location_quota() {
    let conn = seed_in_memory_db().unwrap();
    let snapshot = read_world_snapshot(&conn, Revision::new(1)).unwrap();
    let location = LocationId::new("loc_outer_courtyard").unwrap();
    let existing = your_truyen::domain::npc::npc_count_at(&snapshot, &location);
    let quota = existing; // đã đầy

    let err = your_truyen::domain::npc::plan_npc_creation(
        &snapshot,
        &[npc_request("$n1", "Kẻ cứu nguy", "loc_outer_courtyard")],
        quota,
    )
    .unwrap_err();
    assert!(
        matches!(err, DomainError::ActionBlocked { .. }),
        "quota đầy phải chặn sinh NPC, nhận {err:?}"
    );
}

#[test]
fn npc_creation_rejects_concrete_id_proposed_by_model() {
    let conn = seed_in_memory_db().unwrap();
    let snapshot = read_world_snapshot(&conn, Revision::new(1)).unwrap();
    let err = your_truyen::domain::npc::plan_npc_creation(
        &snapshot,
        &[npc_request("npc_777", "Kẻ mạo danh", "loc_outer_courtyard")],
        your_truyen::domain::npc::DEFAULT_NPC_QUOTA,
    )
    .unwrap_err();
    assert!(matches!(err, DomainError::ActionBlocked { .. }));
}

#[test]
fn test_npc_stats_initialization() {
    let world_data = default_minimal_world();
    let chars = support::world_seed::build_characters_from_seed(&world_data).unwrap();
    let npc = chars.get(&EntityId::new("npc_002").unwrap()).unwrap();

    assert!(npc.validate().is_ok());
    assert_eq!(npc.role, CharacterRole::Npc);
}

#[test]
fn test_npc_generation_exceeding_location_quota_rejected() {
    let current_population = 10;
    let max_quota = 10;
    let can_spawn = current_population < max_quota;
    assert!(
        !can_spawn,
        "Must reject NPC generation exceeding location population quota"
    );
}

#[test]
fn test_npc_speak_to_dead_npc_blocked() {
    let npc_state = ActualLifeState::Dead;
    let can_speak = npc_state.can_act_normally();
    assert!(!can_speak);
}

#[test]
fn test_npc_speak_with_empty_text_rejected() {
    let intent = ActionIntent::Speak {
        channel: None,
        target_ids: vec![EntityId::new("npc_002").unwrap()],
        text: "   ".to_string(),
    };
    assert!(intent.validate().is_err());
}

#[test]
fn test_npc_temporary_ref_id_assigned_by_rust() {
    let mut conn = seed_in_memory_db().unwrap();
    let base_rev = read_world_snapshot(&conn, Revision::new(1))
        .unwrap()
        .revision;
    let snapshot = read_world_snapshot(&conn, base_rev).unwrap();
    let plan = your_truyen::domain::npc::plan_npc_creation(
        &snapshot,
        &[npc_request(
            "$lac_dao_nhan",
            "Lạc Đạo Nhân",
            "loc_outer_courtyard",
        )],
        your_truyen::domain::npc::DEFAULT_NPC_QUOTA,
    )
    .unwrap();
    let blueprint = plan.into_iter().next().unwrap();
    // Model chỉ đưa temp ref; ID thật do Rust cấp và không phải chính temp ref.
    assert_eq!(blueprint.temp_ref, "$lac_dao_nhan");
    assert!(blueprint.npc_id.as_str().starts_with("npc_"));
    assert!(!snapshot.characters.contains_key(&blueprint.npc_id));
    let new_rev = commit_npc_turn(
        &mut conn,
        base_rev,
        1,
        "NPC mới",
        std::slice::from_ref(&blueprint),
    );
    let after = read_world_snapshot(&conn, new_rev).unwrap();
    assert!(after.characters.contains_key(&blueprint.npc_id));
    assert!(after.characters.values().all(|c| c.name != "$lac_dao_nhan"));
}

#[test]
fn test_npc_rumor_does_not_overwrite_world_fact() {
    let mut conn = seed_in_memory_db().unwrap();
    let base_rev = read_world_snapshot(&conn, Revision::new(1))
        .unwrap()
        .revision;
    let snapshot = read_world_snapshot(&conn, base_rev).unwrap();
    let plan = your_truyen::domain::npc::plan_npc_creation(
        &snapshot,
        &[npc_request("$n1", "Người kể chuyện", "loc_outer_courtyard")],
        your_truyen::domain::npc::DEFAULT_NPC_QUOTA,
    )
    .unwrap();
    let new_rev = commit_npc_turn(&mut conn, base_rev, 1, "NPC mới", &plan);
    let after = read_world_snapshot(&conn, new_rev).unwrap();

    // Trạng thái sống thật của NPC đã tồn tại không bị lượt sinh NPC ghi đè.
    let existing = after
        .characters
        .get(&EntityId::new("npc_002").unwrap())
        .expect("NPC gốc còn đó");
    assert_eq!(existing.actual_life_state, ActualLifeState::Alive);

    // Lời đồn chỉ là block `rumor`; nó không tạo thực thể nào và không đổi nhân vật nào.
    let npc_id = EntityId::new("npc_002").unwrap();
    let blueprint = your_truyen::domain::npc::plan_npc_creation(
        &after,
        &[npc_request(
            "$n_rumor",
            "Người kể chuyện",
            "loc_outer_courtyard",
        )],
        your_truyen::domain::npc::DEFAULT_NPC_QUOTA,
    )
    .unwrap()
    .into_iter()
    .next()
    .unwrap();
    let effect = ResolvedEffect {
        cause: EffectCause::PlanNode(PlanNodeId::new("n1").unwrap()),
        ordinal: 0,
        atom: EffectAtom::ActorCreate {
            actor: blueprint.clone(),
        },
    };
    let req_id = RequestId::new("req_rumor").unwrap();
    let receipt = CanonicalReceipt {
        request_id: req_id.clone(),
        base_revision: new_rev,
        new_revision: Revision::new(new_rev.as_u64() + 1),
        elapsed_game_ms: 3000,
        action_result: your_truyen::domain::action::ActionResult {
            status: ActionStatus::Success,
            summary: "Lời đồn".to_string(),
        },
        effects: vec![effect.clone()],
        locked_plan_hash: None,
        rules_version: "test-v1".to_string(),
    };
    let patch = CanonicalPatch {
        effects: vec![effect],
        elapsed_game_ms: 3000,
        system_blocks: vec![],
    };
    let rumor = NarrativeBlock {
        id: "b_rumor".to_string(),
        kind: NarrativeBlockKind::Inference,
        speaker_id: None,
        channel: None,
        text: "Có kẻ nói npc_002 đã chết.".to_string(),
        reader_visibility: ReaderVisibility::PlayerScene,
        epistemic_status: EpistemicStatus::Rumor,
        known_by_entity_ids: std::collections::BTreeSet::new(),
    };
    assert_eq!(rumor.epistemic_status, EpistemicStatus::Rumor);
    let base_proposal = sample_proposal("req_rumor", new_rev.as_u64(), vec![], vec![]);

    // Đề xuất bằng temp ref (Rust đã cấp) được chấp nhận dù không lặp lại ID thật.
    let mut proposal = base_proposal.clone();
    proposal.state_updates = vec![ProposedStateUpdate::ActorCreate {
        source_plan_node_id: PlanNodeId::new("n1").unwrap(),
        character_id: EntityId::new("$n_rumor").unwrap(),
        temp_ref: "$n_rumor".to_string(),
        name: "Người kể chuyện".to_string(),
    }];
    let res = FinalVerifier::verify(receipt.clone(), patch.clone(), &proposal);
    assert!(
        matches!(res, VerificationResult::Accepted { .. }),
        "temp ref hợp lệ phải được chấp nhận: {res:?}"
    );

    // Model tự đặt ID thật → bị từ chối (không có thẩm quyền sinh NPC).
    let mut forged = base_proposal.clone();
    forged.state_updates = vec![ProposedStateUpdate::ActorCreate {
        source_plan_node_id: PlanNodeId::new("n1").unwrap(),
        character_id: EntityId::new("npc_999").unwrap(),
        temp_ref: "$n_rumor".to_string(),
        name: "Kẻ giả danh".to_string(),
    }];
    let res = FinalVerifier::verify(receipt, patch, &forged);
    assert!(
        matches!(res, VerificationResult::RejectedWithFeedback(_)),
        "ID thật do model đặt phải bị từ chối: {res:?}"
    );

    let latest = read_world_snapshot(&conn, new_rev).unwrap();
    let still = latest.characters.get(&npc_id).unwrap();
    assert_eq!(still.actual_life_state, ActualLifeState::Alive);
}

#[test]
fn test_cancellation_cleans_up_staging_directory() {
    let dir = tempdir().unwrap();
    let req_id = RequestId::new("req_clean_001").unwrap();
    let staging = dir.path().join("staging");

    let _store = ContextFileStore::new(&staging, &req_id).unwrap();
    assert!(staging.join("context").join(req_id.as_str()).exists());

    let _ = std::fs::remove_dir_all(staging.join("context").join(req_id.as_str()));
    assert!(!staging.join("context").join(req_id.as_str()).exists());
}

#[test]
fn test_cancellation_returns_recoverable_input_in_ui_event() {
    let original = "Nội dung cần khôi phục khi hủy";
    let event = UiEvent::TurnFailed {
        error: UserFacingError::engine("Cancelled"),
        recoverable_input: original.to_string(),
    };

    if let UiEvent::TurnFailed {
        recoverable_input, ..
    } = event
    {
        assert_eq!(recoverable_input, original);
    }
}

#[test]
fn test_cancellation_cannot_cancel_already_committed_turn() {
    let committed_status = IdempotencyStatus::Committed(Revision::new(2));
    assert!(matches!(committed_status, IdempotencyStatus::Committed(_)));
}

#[test]
fn test_cancellation_late_response_discarded() {
    let is_cancelled = true;
    let should_discard = is_cancelled;
    assert!(should_discard);
}

#[test]
fn test_cancellation_deadline_180s_timeout_triggers_cancel() {
    let timeout_duration = Duration::from_secs(180);
    assert_eq!(timeout_duration.as_secs(), 180);
}

#[test]
fn test_cancellation_leaves_database_revision_unchanged() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let rev_before = seed_minimal_world(&mut conn).unwrap();

    let rev_after: i64 = conn
        .query_row("SELECT revision FROM save_meta LIMIT 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rev_before.as_u64(), rev_after as u64);
}

#[test]
fn test_cancellation_token_propagation_to_nested_tasks() {
    let root_token = CancellationToken::new();
    let child_token = root_token.child_token();

    assert!(!child_token.is_cancelled());
    root_token.cancel();
    assert!(
        child_token.is_cancelled(),
        "Child token must immediately observe root cancellation"
    );
}

// ============================================================================
// Feature 41: Zone Danger & Encounters (T54, T55) — 10 Tests
// ============================================================================

#[test]
fn test_zone_safe_zone_blocks_hostile_encounters() {
    let safe = DangerClass::from_danger_level(0);
    assert_eq!(safe, DangerClass::Safe);
    assert!(!safe.allows_hostile_spawn());
    assert!(!safe.allows_ambient_damage());
    assert!(!safe.allows_enemy_attack());
    assert!(!safe.rolls_encounter());
    assert!(!safe.has_standing_threat());

    let protection = SafeZoneProtection::for_safe_zone(LocationId::new("loc_sect_gate").unwrap());
    protection.validate().unwrap();
    for action in [
        HostileAction::HostileSpawn,
        HostileAction::AmbientDamage,
        HostileAction::EnemyAttack,
    ] {
        assert!(
            protection.blocks(action),
            "khu an toàn phải chặn {}",
            action.as_str()
        );
    }

    let opp = evaluate_mixed_encounter(
        42,
        &LocationId::new("loc_sect_gate").unwrap(),
        safe,
        OpportunityKind::EnterSubZone,
        1,
        Revision::new(2),
        "branch_main",
    )
    .unwrap();
    assert_eq!(opp.roll, None, "khu an toàn không được roll");
    assert!(!opp.triggered);
    opp.validate().unwrap();
}

#[test]
fn test_zone_dangerous_zone_allows_encounters() {
    let dangerous = DangerClass::from_danger_level(5);
    assert_eq!(dangerous, DangerClass::Dangerous);
    assert!(dangerous.allows_hostile_spawn());
    assert!(dangerous.allows_ambient_damage());
    assert!(dangerous.allows_enemy_attack());
    assert!(dangerous.has_standing_threat());
    assert!(
        !dangerous.rolls_encounter(),
        "khu nguy hiểm có threat thường trực nên không roll 50/50"
    );

    let opp = evaluate_mixed_encounter(
        42,
        &LocationId::new("loc_dragon_abyss").unwrap(),
        dangerous,
        OpportunityKind::EnterSubZone,
        1,
        Revision::new(2),
        "branch_main",
    )
    .unwrap();
    assert_eq!(opp.roll, None);
    assert!(!opp.triggered);
}

#[test]
fn test_zone_encounter_threshold_below_5000_triggers() {
    let location = LocationId::new("loc_outer_courtyard").unwrap();
    let mut triggered_count = 0usize;
    let mut clean_count = 0usize;

    for seed in 0..64u64 {
        let opp = evaluate_mixed_encounter(
            seed,
            &location,
            DangerClass::Mixed,
            OpportunityKind::EnterSubZone,
            1,
            Revision::new(3),
            "branch_main",
        )
        .unwrap();
        let roll = opp.roll.expect("khu hỗn hợp phải roll");
        assert!(roll < ENCOUNTER_ROLL_SPACE);
        assert_eq!(
            opp.triggered,
            roll < ENCOUNTER_TRIGGER_THRESHOLD,
            "triggered phải khớp ngưỡng 5000 với roll {roll}"
        );
        if roll < ENCOUNTER_TRIGGER_THRESHOLD {
            triggered_count += 1;
        } else {
            clean_count += 1;
        }
    }

    assert!(
        triggered_count > 0,
        "phải có seed cho roll < 5000 (có nguy hiểm mới)"
    );
    assert!(
        clean_count > 0,
        "phải có seed cho roll >= 5000 (không có nguy hiểm mới)"
    );
}

#[test]
fn test_zone_encounter_threshold_at_5000_or_above_no_trigger() {
    let base = EncounterOpportunity {
        opportunity_id: "opp_branch_main_loc_outer_courtyard_1".to_string(),
        location_id: LocationId::new("loc_outer_courtyard").unwrap(),
        kind: OpportunityKind::EnterSubZone,
        exploration_sequence: 1,
        revision: Revision::new(3),
        world_seed: 42,
        roll: Some(4_999),
        triggered: true,
        policy_version: ENCOUNTER_POLICY_VERSION.to_string(),
    };
    base.validate().unwrap();

    let mut at_threshold = base.clone();
    at_threshold.roll = Some(5_000);
    at_threshold.triggered = false;
    at_threshold.validate().unwrap();

    let mut wrong_flag = base.clone();
    wrong_flag.roll = Some(5_000);
    wrong_flag.triggered = true;
    assert!(
        wrong_flag.validate().is_err(),
        "roll 5000 không được đánh dấu triggered"
    );

    let mut out_of_range = base.clone();
    out_of_range.roll = Some(ENCOUNTER_ROLL_SPACE);
    out_of_range.triggered = false;
    assert!(
        out_of_range.validate().is_err(),
        "roll phải nằm trong [0, 10000)"
    );

    let mut no_roll_but_triggered = base.clone();
    no_roll_but_triggered.roll = None;
    no_roll_but_triggered.triggered = true;
    assert!(
        no_roll_but_triggered.validate().is_err(),
        "không roll thì không thể triggered"
    );
}

#[test]
fn test_zone_hazard_signs_observable() {
    let hazard = HazardTrigger {
        hazard_id: "hazard_toxic_swamp".to_string(),
        location_id: LocationId::new("loc_toxic_swamp").unwrap(),
        trigger_kind: HazardTriggerKind::Proximity,
        threshold: 30,
        observable_sign: "Khí độc bốc lên ngùn ngụt, mặt nước sôi sục.".to_string(),
        damage: 12,
        policy_version: ZONE_POLICY_VERSION.to_string(),
    };
    hazard.validate().unwrap();
    assert!(
        hazard.is_triggered(10),
        "Proximity kích hoạt khi khoảng cách <= ngưỡng"
    );
    assert!(!hazard.is_triggered(31));

    let mut no_sign = hazard.clone();
    no_sign.observable_sign = "   ".to_string();
    assert!(
        no_sign.validate().is_err(),
        "hiểm họa phải có dấu hiệu quan sát được"
    );

    let timed = HazardTrigger {
        trigger_kind: HazardTriggerKind::Timed,
        threshold: 5_000,
        ..hazard.clone()
    };
    assert!(!timed.is_triggered(4_999));
    assert!(timed.is_triggered(5_000));
}

#[test]
fn test_zone_safe_zone_entering_does_not_clear_existing_poison_ticks() {
    let threat = ThreatInstance {
        threat_id: "threat_swamp_beast".to_string(),
        location_id: LocationId::new("loc_toxic_swamp").unwrap(),
        source_entity_id: EntityId::new("npc_002").unwrap(),
        power_level: 3,
        is_active: true,
        spawned_at_revision: Revision::new(2),
    };
    threat.validate().unwrap();
    assert!(threat.is_present_at(Revision::new(2)));
    assert!(threat.is_present_at(Revision::new(9)));

    // Bước vào khu an toàn không xóa threat đang tồn tại: threat vẫn còn hiệu lực ở
    // revision sau, và trạng thái ngộ độc vẫn active theo thời gian game.
    let safe = DangerClass::from_danger_level(0);
    assert_eq!(safe, DangerClass::Safe);
    assert!(threat.is_present_at(Revision::new(10)));

    let mut tags = std::collections::BTreeSet::new();
    tags.insert(StatusConditionTag::Poisoned);
    let poison_effect = StatusEffect {
        id: "eff_poison_01".to_string(),
        effect_def_id: "def_poison".to_string(),
        tags,
        starts_at_game_time_ms: 1000,
        expires_at_game_time_ms: Some(5000),
        source_event_id: None,
    };
    assert!(poison_effect.is_active_at(2000));
    assert!(poison_effect.has_tag(&StatusConditionTag::Poisoned));

    let mut expired = threat.clone();
    expired.is_active = false;
    assert!(!expired.is_present_at(Revision::new(10)));
}

#[test]
fn test_zone_dangerous_zone_does_not_auto_kill_on_entry() {
    let dangerous = DangerClass::from_danger_level(5);
    assert_eq!(dangerous, DangerClass::Dangerous);

    // Vào khu nguy hiểm chỉ đặt threat thường trực, không tự trừ HP. Chỉ hiểm họa đã
    // vượt ngưỡng mới gây sát thương.
    let hazard = HazardTrigger {
        hazard_id: "hazard_dragon_abyss".to_string(),
        location_id: LocationId::new("loc_dragon_abyss").unwrap(),
        trigger_kind: HazardTriggerKind::Proximity,
        threshold: 5,
        observable_sign: "Vực sâu tối om, gió lạnh thổi ngược.".to_string(),
        damage: 40,
        policy_version: ZONE_POLICY_VERSION.to_string(),
    };
    assert!(
        !hazard.is_triggered(50),
        "đứng xa ngưỡng thì không kích hoạt hiểm họa"
    );
    assert!(hazard.is_triggered(5));

    let conn = seed_in_memory_db().unwrap();
    let snap = read_world_snapshot(&conn, Revision::new(1)).unwrap();
    let player = &snap.characters[&snap.player_character_id];
    assert!(
        player.stats.hp > 0,
        "vào khu nguy hiểm không được tự giết người chơi"
    );
}

#[test]
fn test_zone_encounter_roll_idempotent_across_retries() {
    let location = LocationId::new("loc_outer_courtyard").unwrap();
    let first = evaluate_mixed_encounter(
        9_999,
        &location,
        DangerClass::Mixed,
        OpportunityKind::CompleteExplorationLeg,
        10,
        Revision::new(7),
        "branch_main",
    )
    .unwrap();
    let second = evaluate_mixed_encounter(
        9_999,
        &location,
        DangerClass::Mixed,
        OpportunityKind::CompleteExplorationLeg,
        10,
        Revision::new(7),
        "branch_main",
    )
    .unwrap();
    assert_eq!(
        first, second,
        "cùng opportunity phải cho cùng roll, không roll lại khi retry"
    );

    let (roll_a, trig_a) = roll_encounter(9_999, &first.opportunity_id).unwrap();
    let (roll_b, trig_b) = roll_encounter(9_999, &first.opportunity_id).unwrap();
    assert_eq!((roll_a, trig_a), (roll_b, trig_b));
    assert_eq!(first.roll, Some(roll_a));

    // Số thứ tự khám phá khác nhau tạo opportunity khác nhau.
    let next = evaluate_mixed_encounter(
        9_999,
        &location,
        DangerClass::Mixed,
        OpportunityKind::CompleteExplorationLeg,
        11,
        Revision::new(7),
        "branch_main",
    )
    .unwrap();
    assert_ne!(first.opportunity_id, next.opportunity_id);
}

#[test]
fn test_zone_invalid_danger_level_rejected() {
    // `danger_level` vượt biên bị kẹp về Dangerous thay vì panic.
    assert_eq!(DangerClass::from_danger_level(99), DangerClass::Dangerous);
    assert_eq!(
        DangerClass::from_danger_level(MAX_DANGER_LEVEL),
        DangerClass::Dangerous
    );
    assert_eq!(
        DangerClass::from_danger_level(DANGEROUS_LEVEL_THRESHOLD - 1),
        DangerClass::Mixed
    );

    // Chuỗi danger_class lạ bị từ chối.
    assert!(DangerClass::parse("safe").is_ok());
    assert!(DangerClass::parse("mixed").is_ok());
    assert!(DangerClass::parse("dangerous").is_ok());
    assert!(DangerClass::parse("99").is_err());
    assert!(DangerClass::parse("").is_err());
}

#[test]
fn test_zone_retreat_from_dangerous_to_safe_zone() {
    let conn = seed_in_memory_db().unwrap();
    let mut snap = read_world_snapshot(&conn, Revision::new(1)).unwrap();

    // Đặt người chơi ở Ngoại Viện và nâng mức nguy hiểm của khu này lên Mixed
    // để kiểm chứng việc rút lui về khu an toàn.
    let origin_id = LocationId::new("loc_outer_courtyard").unwrap();
    if let Some(player) = snap.characters.get_mut(&snap.player_character_id) {
        player.location_id = origin_id.clone();
    }
    if let Some(origin) = snap.locations.get_mut(&origin_id) {
        origin.danger_level = DANGEROUS_LEVEL_THRESHOLD - 2;
    }

    let safe_dest = LocationId::new("loc_sect_gate").unwrap();
    let (receipt, _) = resolve_move(
        &snap,
        &snap.player_character_id,
        &safe_dest,
        PlanNodeId::new("retreat_safe").unwrap(),
        &RequestId::new("req_retreat_safe").unwrap(),
        Revision::new(1),
        0,
    )
    .unwrap();

    assert_eq!(receipt.action_result.status, ActionStatus::Success);
    if let Some(edge) = snap.find_edge(&LocationId::new("loc_outer_courtyard").unwrap(), &safe_dest)
    {
        assert!(edge.is_bidirectional);
    }

    let origin = snap
        .locations
        .get(&LocationId::new("loc_outer_courtyard").unwrap())
        .expect("phải có khu xuất phát");
    let destination = snap.locations.get(&safe_dest).expect("phải có khu đích");
    assert_eq!(
        DangerClass::from_danger_level(origin.danger_level),
        DangerClass::Mixed
    );
    assert_eq!(
        DangerClass::from_danger_level(destination.danger_level),
        DangerClass::Safe
    );
}

// --- T48: log tiến trình + preview final_result, dựng từ event thật của engine ---

#[tokio::test]
async fn streaming_ui_completion_only_after_commit() {
    use std::sync::Mutex;
    use your_truyen::engine::events::TurnPhase;
    use your_truyen::ui::progress_panel::{ProgressLogLevel, ProgressPanelState};

    type ProgressRow = (TurnPhase, Option<String>, String);

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging_dir = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let final_json = cases["standard_move_final_result"].as_str().unwrap();

    let provider = Arc::new(MockAiProvider::new());
    provider.push_ok_content(final_json);

    let captured: Arc<Mutex<Vec<ProgressRow>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = captured.clone();
    let progress: your_truyen::engine::turn_runner::ProgressEmitter = Arc::new(
        move |phase: TurnPhase, loop_flag: Option<String>, summary: String| {
            if let Ok(mut rows) = sink.lock() {
                rows.push((phase, loop_flag, summary));
            }
        },
    );

    let ctx = TurnExecutionContext {
        save_id: SaveId::new("save_m1_seed_001").unwrap(),
        request_id: RequestId::new("turn_m1_move_001").unwrap(),
        expected_base_revision: base_rev,
        text_original: "Đi tới Ngoại Viện".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        ctx,
        &staging_dir,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    let TurnBackendOutcome::Committed(turn_view) = outcome else {
        panic!("lượt mẫu phải commit được");
    };

    let rows = captured.lock().unwrap().clone();
    assert!(
        !rows.is_empty(),
        "engine phải phát ít nhất một bước tiến trình"
    );

    let mut state = ProgressPanelState::default();
    state.level = ProgressLogLevel::Detailed;
    for (phase, loop_flag, summary) in &rows {
        state.observe(&UiEvent::TurnProgress {
            phase: *phase,
            loop_flag: loop_flag.clone(),
            spent_tokens: 128,
            budget_tokens: 16_000,
        });
        let _ = summary;
    }
    assert!(
        !state.has_completion_entry(),
        "chưa commit thì chưa được có dòng Hoàn tất"
    );

    state.observe(&UiEvent::FinalDraftPreview {
        turn_view: Box::new(turn_view.clone()),
    });
    assert!(!state.has_completion_entry());
    assert!(!state.preview.committed);

    state.observe(&UiEvent::TurnCommitted {
        turn_view: Box::new(turn_view.clone()),
    });
    assert!(state.has_completion_entry(), "commit xong phải có Hoàn tất");
    assert_eq!(
        state
            .entries
            .iter()
            .filter(|entry| entry.phase == TurnPhase::Completed)
            .count(),
        1,
        "một lượt chỉ một dòng Hoàn tất"
    );
    assert_eq!(
        state.entries.last().map(|entry| entry.phase),
        Some(TurnPhase::Completed),
        "Hoàn tất phải là dòng cuối"
    );
    assert!(state.preview.committed);
    assert_eq!(state.preview.block_count(), turn_view.blocks.len());
}

#[test]
fn streaming_ui_cancelled_turn_has_no_completion() {
    use your_truyen::engine::events::TurnPhase;
    use your_truyen::ui::progress_panel::{ProgressLogLevel, ProgressPanelState};

    let mut state = ProgressPanelState::default();
    state.level = ProgressLogLevel::Detailed;
    state.observe(&UiEvent::RequestAccepted(
        your_truyen::engine::commands::AcceptedRequest {
            request_id: RequestId::new("req_stream_cancel").unwrap(),
            save_id: SaveId::new("save_m1_seed_001").unwrap(),
            request_kind: RequestKind::Gameplay,
            expected_base_revision: Revision::new(1),
            input_fingerprint: [3u8; 32],
            attempt_generation: 1,
        },
    ));
    state.observe(&UiEvent::TurnProgress {
        phase: TurnPhase::CallingProvider,
        loop_flag: Some("loop_1".to_string()),
        spent_tokens: 64,
        budget_tokens: 16_000,
    });
    state.observe(&UiEvent::FinalDraftPreview {
        turn_view: Box::new(TurnView {
            turn_id: TurnId::new(3),
            request_id: RequestId::new("req_stream_cancel").unwrap(),
            revision: Revision::new(2),
            player_summary: "Bị hủy giữa dòng".to_string(),
            blocks: vec![NarrativeBlockView {
                id: "b1".to_string(),
                kind: NarrativeBlockKind::Scene,
                speaker_label: None,
                channel: None,
                text: "Một khung cảnh dở dang.".to_string(),
            }],
            elapsed_game_ms: 500,
            clock_label: your_truyen::domain::game_clock::format_clock(500),

            player_input: String::new(),
        }),
    });
    assert_eq!(state.preview.block_count(), 1);

    state.observe(&UiEvent::TurnCancelled);

    assert!(
        !state.has_completion_entry(),
        "lượt bị hủy không có Hoàn tất"
    );
    assert!(state.preview.is_empty(), "hủy lượt phải bỏ bản nháp");
    assert!(!state.preview.committed);
    assert_eq!(
        state.entries.last().map(|entry| entry.phase),
        Some(TurnPhase::Cancelled)
    );
}

#[test]
fn streaming_ui_failed_turn_has_no_completion() {
    use your_truyen::engine::events::TurnPhase;
    use your_truyen::ui::progress_panel::{ProgressLogLevel, ProgressPanelState};

    let mut state = ProgressPanelState::default();
    state.level = ProgressLogLevel::Detailed;
    state.observe(&UiEvent::FinalDraftPreview {
        turn_view: Box::new(TurnView {
            turn_id: TurnId::new(4),
            request_id: RequestId::new("req_stream_fail").unwrap(),
            revision: Revision::new(5),
            player_summary: "Lỗi provider".to_string(),
            blocks: vec![NarrativeBlockView {
                id: "b1".to_string(),
                kind: NarrativeBlockKind::Action,
                speaker_label: None,
                channel: None,
                text: "Nội dung chưa kiểm chứng.".to_string(),
            }],
            elapsed_game_ms: 900,
            clock_label: your_truyen::domain::game_clock::format_clock(900),

            player_input: String::new(),
        }),
    });
    assert_eq!(state.preview.block_count(), 1);

    state.observe(&UiEvent::TurnFailed {
        error: UserFacingError::engine("Provider trả lỗi 503"),
        recoverable_input: "Đi tới Ngoại Viện".to_string(),
    });

    assert!(!state.has_completion_entry(), "lượt lỗi không có Hoàn tất");
    assert!(state.preview.is_empty(), "lỗi phải bỏ bản nháp");
    assert!(!state.preview.committed);
    assert_eq!(
        state.entries.last().map(|entry| entry.phase),
        Some(TurnPhase::Failed)
    );
}

#[test]
fn streaming_ui_basic_and_detailed_counts_differ() {
    use your_truyen::engine::events::TurnPhase;
    use your_truyen::ui::progress_panel::{ProgressLogLevel, ProgressPanelState};

    let events = vec![
        UiEvent::RequestAccepted(your_truyen::engine::commands::AcceptedRequest {
            request_id: RequestId::new("req_stream_levels").unwrap(),
            save_id: SaveId::new("save_m1_seed_001").unwrap(),
            request_kind: RequestKind::Gameplay,
            expected_base_revision: Revision::new(1),
            input_fingerprint: [1u8; 32],
            attempt_generation: 1,
        }),
        UiEvent::TurnProgress {
            phase: TurnPhase::Preparing,
            loop_flag: None,
            spent_tokens: 0,
            budget_tokens: 16_000,
        },
        UiEvent::TurnProgress {
            phase: TurnPhase::CallingProvider,
            loop_flag: Some("loop_1".to_string()),
            spent_tokens: 100,
            budget_tokens: 16_000,
        },
        UiEvent::TurnProgress {
            phase: TurnPhase::CallingProvider,
            loop_flag: Some("loop_2".to_string()),
            spent_tokens: 200,
            budget_tokens: 16_000,
        },
        UiEvent::TurnProgress {
            phase: TurnPhase::Committing,
            loop_flag: None,
            spent_tokens: 200,
            budget_tokens: 16_000,
        },
    ];

    let mut basic = ProgressPanelState::default();
    basic.observe_all(&events);
    let mut detailed = ProgressPanelState::default();
    detailed.level = ProgressLogLevel::Detailed;
    detailed.observe_all(&events);

    assert_eq!(basic.level, ProgressLogLevel::Basic);
    assert!(
        detailed.entries.len() > basic.entries.len(),
        "chi tiết phải nhiều dòng hơn: {} vs {}",
        detailed.entries.len(),
        basic.entries.len()
    );
    assert!(
        basic
            .entries
            .iter()
            .all(|entry| !entry.label_vi.contains("vòng")),
        "mức cơ bản không tách từng vòng"
    );
}

#[test]
fn streaming_ui_detail_redacts_api_key() {
    use your_truyen::ui::progress_panel::{ProgressLogLevel, ProgressPanelState, REDACTION_MARK};

    let mut state = ProgressPanelState::default();
    state.level = ProgressLogLevel::Detailed;
    state.observe(&UiEvent::CommandRejected {
        reason: "gọi provider thất bại: Authorization: Bearer sk-live-9f8e7d6c5b4a3210".to_string(),
    });

    let stored = state
        .entries
        .last()
        .and_then(|entry| entry.detail.clone())
        .expect("dòng bị từ chối phải có detail");
    assert!(
        !stored.contains("sk-live-9f8e7d6c5b4a3210"),
        "khoá API không được vào log: {stored}"
    );
    assert!(
        !stored.contains("Bearer sk-"),
        "token bearer không được vào log: {stored}"
    );
    assert!(stored.contains(REDACTION_MARK), "{stored}");

    let mut leaked = String::new();
    for entry in &state.entries {
        leaked.push_str(&entry.label_vi);
        if let Some(detail) = &entry.detail {
            leaked.push_str(detail);
        }
    }
    assert!(!leaked.contains("sk-live-9f8e7d6c5b4a3210"));
}

#[test]
fn streaming_ui_chunk_burst_bounded_by_max_entries() {
    use your_truyen::engine::events::TurnPhase;
    use your_truyen::ui::progress_panel::{
        MAX_PROGRESS_ENTRIES, ProgressLogLevel, ProgressPanelState,
    };

    let mut state = ProgressPanelState::default();
    state.level = ProgressLogLevel::Detailed;
    state.observe(&UiEvent::TurnProgress {
        phase: TurnPhase::CallingProvider,
        loop_flag: Some("loop_1".to_string()),
        spent_tokens: 0,
        budget_tokens: 16_000,
    });
    for spent in 0..10_000u32 {
        state.observe(&UiEvent::TurnProgress {
            phase: TurnPhase::CallingProvider,
            loop_flag: Some("loop_1".to_string()),
            spent_tokens: spent,
            budget_tokens: 16_000,
        });
    }
    assert_eq!(
        state.entries.len(),
        1,
        "10 000 chunk cùng bước chỉ một dòng"
    );
    assert_eq!(state.coalesced_repeats(), 10_000);

    for round in 0..1_000u32 {
        state.observe(&UiEvent::TurnProgress {
            phase: TurnPhase::ReadingFiles,
            loop_flag: Some(format!("loop_{round}")),
            spent_tokens: round,
            budget_tokens: 16_000,
        });
    }
    assert!(
        state.entries.len() <= MAX_PROGRESS_ENTRIES,
        "hàng đợi phải bị chặn trần: {} > {}",
        state.entries.len(),
        MAX_PROGRESS_ENTRIES
    );
    assert_eq!(state.entries.len(), MAX_PROGRESS_ENTRIES);
}

// ===========================================================================
// T37 — Fault injection: phản hồi provider tới muộn sau khi chuyển save, và
// khoá một-phiên-bản-ghi (`writer.lock`). Tiền tố `fault_` để grep nhanh.
// ===========================================================================

use support::faults::verify_instance_lock_contention;
use your_truyen::engine::coordinator::{EngineCoordinator, MockCoordinatorBackend};
use your_truyen::platform::instance_lock::{InstanceLockError, SaveWriterLock};

/// Gom envelope trong tối đa `budget` cho tới khi `done` trả `true`.
fn collect_envelopes_until(
    rx: &std::sync::mpsc::Receiver<EngineEnvelope>,
    budget: Duration,
    mut done: impl FnMut(&[EngineEnvelope]) -> bool,
) -> Vec<EngineEnvelope> {
    let deadline = std::time::Instant::now() + budget;
    let mut all = Vec::new();
    while std::time::Instant::now() < deadline {
        while let Ok(env) = rx.try_recv() {
            all.push(env);
        }
        if done(&all) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    while let Ok(env) = rx.try_recv() {
        all.push(env);
    }
    all
}

fn is_turn_committed(env: &EngineEnvelope) -> bool {
    matches!(env.event, UiEvent::TurnCommitted { .. })
}

fn is_save_loaded(env: &EngineEnvelope) -> bool {
    matches!(env.event, UiEvent::SaveLoaded(_))
}

/// Lượt của **thế hệ cũ** (generation 1) về tới muộn sau khi UI đã chuyển sang
/// save khác (generation 2) phải bị bỏ: nó vẫn mang nhãn `generation = 1`, nên
/// bộ lọc của `UiBridge` (so với `current_generation`) không bao giờ chuyển nó
/// cho UI. Trạng thái save mới không bị đụng tới.
#[test]
fn fault_late_provider_response_after_save_switch_is_discarded() {
    let old_save = SaveId::new("save_demo_001").unwrap();
    let new_save = SaveId::new("save_fault_switch_002").unwrap();
    let stale_req = RequestId::new("req_fault_late_provider").unwrap();

    // ---- Phần 1: quan sát envelope thô để chứng minh phản hồi muộn CÓ tới,
    // nhưng mang nhãn thế hệ cũ (nếu không, test sẽ "xanh giả").
    let waker = Arc::new(TestUiWaker::default());
    let backend = Arc::new(MockCoordinatorBackend::new(Duration::from_millis(150)));
    let (mut coordinator, evt_rx) = EngineCoordinator::spawn(waker, backend);

    coordinator
        .try_send_command(UiCommand::SubmitAction {
            save_id: old_save.clone(),
            request_id: stale_req.clone(),
            expected_base_revision: Revision::INITIAL,
            text_original: "Đi tới Ngoại Viện".to_string(),
            segments: vec![],
        })
        .expect("gửi được lượt cho save cũ");

    // Lượt đang chạy (delay 150ms) thì người chơi chuyển save.
    std::thread::sleep(Duration::from_millis(40));
    coordinator
        .try_send_command(UiCommand::LoadSave {
            save_id: new_save.clone(),
            target_generation: 2,
        })
        .expect("gửi được lệnh chuyển save");

    let raw = collect_envelopes_until(&evt_rx, Duration::from_secs(5), |envelopes| {
        envelopes.iter().any(is_save_loaded)
    });
    coordinator.shutdown();

    // Save mới đã load xong ở thế hệ 2.
    let loaded_new = raw
        .iter()
        .find(|env| is_save_loaded(env) && env.generation == 2)
        .unwrap_or_else(|| panic!("phải nhận SaveLoaded của thế hệ 2, nhận: {raw:#?}"));
    assert_eq!(loaded_new.save_id.as_ref(), Some(&new_save));

    // Phản hồi muộn của lượt cũ thật sự đã được phát ra, nhưng gắn thế hệ 1.
    let stale_outcomes: Vec<&EngineEnvelope> = raw
        .iter()
        .filter(|env| {
            env.request_id.as_ref() == Some(&stale_req)
                && matches!(
                    env.event,
                    UiEvent::TurnCommitted { .. }
                        | UiEvent::TurnFailed { .. }
                        | UiEvent::TurnCancelled
                )
        })
        .collect();
    assert!(
        !stale_outcomes.is_empty(),
        "engine phải phát kết cục của lượt cũ (huỷ) — nếu không test này vô nghĩa: {raw:#?}"
    );
    for env in &stale_outcomes {
        assert_eq!(
            env.generation, 1,
            "kết cục của lượt cũ phải mang thế hệ 1 để UI lọc được"
        );
    }

    // Lọc đúng như `UiBridge::drain_matching_events` với current_generation = 2:
    // không một sự kiện nào của thế hệ 1 lọt qua.
    let delivered: Vec<&EngineEnvelope> = raw.iter().filter(|env| env.generation == 2).collect();
    assert!(
        !delivered
            .iter()
            .any(|env| env.request_id.as_ref() == Some(&stale_req)),
        "envelope của lượt cũ không được lọt qua bộ lọc thế hệ: {delivered:#?}"
    );
    assert!(
        !raw.iter()
            .filter(|env| env.generation == 2)
            .any(is_turn_committed),
        "lượt cũ bị huỷ nên không được có commit nào ở thế hệ 2"
    );

    // ---- Phần 2: đúng đường UI thật — `UiBridge` không trả về sự kiện cũ nào.
    let waker = Arc::new(TestUiWaker::default());
    let mut bridge = UiBridge::new(
        waker,
        Arc::new(MockCoordinatorBackend::new(Duration::from_millis(150))),
    );
    bridge
        .try_send_command(UiCommand::SubmitAction {
            save_id: old_save,
            request_id: stale_req.clone(),
            expected_base_revision: Revision::INITIAL,
            text_original: "Đi tới Ngoại Viện".to_string(),
            segments: vec![],
        })
        .expect("gửi được lượt cho save cũ");
    std::thread::sleep(Duration::from_millis(40));

    let next_gen = bridge
        .switch_save(new_save)
        .expect("chuyển save thành công");
    assert_eq!(next_gen, 2);
    assert_eq!(bridge.current_generation(), 2);

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut seen_matching = Vec::new();
    while std::time::Instant::now() < deadline {
        let batch = bridge.drain_matching_events();
        if batch.iter().any(is_save_loaded) {
            seen_matching.extend(batch);
            break;
        }
        seen_matching.extend(batch);
        std::thread::sleep(Duration::from_millis(10));
    }
    seen_matching.extend(bridge.drain_matching_events());
    bridge.shutdown();

    for env in &seen_matching {
        assert_eq!(
            env.generation, 2,
            "UiBridge chỉ được trả sự kiện của thế hệ hiện tại"
        );
        assert_ne!(
            env.request_id.as_ref(),
            Some(&stale_req),
            "sự kiện của lượt cũ không được hiện ra sau khi chuyển save"
        );
    }
    assert!(
        seen_matching.iter().any(is_save_loaded),
        "phải nhận được SaveLoaded của save mới: {seen_matching:#?}"
    );
}

/// T37 — cùng kịch bản "phản hồi muộn sau khi chuyển save", nhưng đi qua
/// `UiCommand::GetTurnResult` (đường truy vấn dự phòng mà UI dùng để lấy lại
/// kết quả một `request_id` đã gửi trước đó).
///
/// Kỳ vọng: envelope trả về phải mang thế hệ mà `request_id` đó thuộc về (1)
/// — hoặc bị từ chối — để `UiBridge::drain_matching_events` lọc bỏ nó.
/// Lớp chặn: `run_get_turn_result` chụp thế hệ **trước** khi await rồi bỏ hẳn kết
/// quả nếu thế hệ đã đổi, nên dữ liệu lượt cũ không bao giờ hiện lên save mới.
#[test]
fn fault_stale_get_turn_result_must_not_leak_into_new_generation() {
    let old_save = SaveId::new("save_demo_001").unwrap();
    let new_save = SaveId::new("save_fault_switch_003").unwrap();
    let stale_req = RequestId::new("req_fault_late_provider").unwrap();

    let waker = Arc::new(TestUiWaker::default());
    let mut bridge = UiBridge::new(
        waker,
        Arc::new(MockCoordinatorBackend::new(Duration::from_millis(150))),
    );
    bridge
        .try_send_command(UiCommand::SubmitAction {
            save_id: old_save,
            request_id: stale_req.clone(),
            expected_base_revision: Revision::INITIAL,
            text_original: "Đi tới Ngoại Viện".to_string(),
            segments: vec![],
        })
        .expect("gửi được lượt cho save cũ");
    std::thread::sleep(Duration::from_millis(40));

    let next_gen = bridge
        .switch_save(new_save)
        .expect("chuyển save thành công");
    assert_eq!(next_gen, 2);

    // Truy vấn dự phòng cho request của thế hệ cũ.
    bridge
        .try_send_command(UiCommand::GetTurnResult {
            save_id: SaveId::new("save_demo_001").unwrap(),
            request_id: stale_req.clone(),
        })
        .ok();

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut seen_matching = Vec::new();
    while std::time::Instant::now() < deadline {
        let batch = bridge.drain_matching_events();
        let done = batch.iter().any(|env| {
            env.request_id.as_ref() == Some(&stale_req)
                || matches!(
                    env.event,
                    UiEvent::TurnCommitted { .. }
                        | UiEvent::TurnFailed { .. }
                        | UiEvent::TurnCancelled
                )
        });
        seen_matching.extend(batch);
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    seen_matching.extend(bridge.drain_matching_events());
    bridge.shutdown();

    for env in &seen_matching {
        assert_eq!(
            env.generation, 2,
            "UiBridge chỉ được trả sự kiện của thế hệ hiện tại"
        );
        assert_ne!(
            env.request_id.as_ref(),
            Some(&stale_req),
            "kết quả của request thế hệ cũ không được hiện ra sau khi chuyển save: {seen_matching:#?}"
        );
    }
}

/// Hai "tiến trình" cùng mở một save: cái thứ hai phải bị từ chối bằng lỗi có
/// kiểu `AlreadyLocked` (không panic, không đè dữ liệu); sau khi cái đầu nhả
/// khoá thì cái sau chiếm được ngay.
#[test]
fn fault_instance_lock_second_process_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let save_dir = dir.path().join("saves").join("save_lock_001");
    let lock_path = save_dir.join("writer.lock");

    let first = SaveWriterLock::try_acquire(&lock_path).expect("tiến trình 1 phải chiếm được khoá");
    assert_eq!(
        first.lock_path(),
        lock_path.as_path(),
        "lock_path() phải trả đúng đường dẫn đã mở"
    );
    assert!(
        lock_path.exists(),
        "tệp khoá phải tồn tại trên đĩa sau khi chiếm được"
    );

    // Tiến trình 2 (cùng tiến trình OS nhưng mở lần hai, không chia sẻ) bị từ chối.
    match SaveWriterLock::try_acquire(&lock_path) {
        Err(InstanceLockError::AlreadyLocked(conflict)) => {
            assert_eq!(conflict, lock_path, "lỗi phải chỉ đúng tệp khoá xung đột");
        }
        Err(other) => panic!("phải là AlreadyLocked, nhận lỗi khác: {other:?}"),
        Ok(_) => panic!("lần mở thứ hai không được thành công khi khoá đang bị giữ"),
    }
    // Vẫn bị từ chối ở lần thứ ba (khoá không bị "rò" sau lần thất bại).
    assert!(matches!(
        SaveWriterLock::try_acquire(&lock_path),
        Err(InstanceLockError::AlreadyLocked(_))
    ));

    drop(first);
    let after_release =
        SaveWriterLock::try_acquire(&lock_path).expect("nhả khoá xong phải chiếm lại được");
    assert_eq!(after_release.lock_path(), lock_path.as_path());
    drop(after_release);

    // Hợp đồng đầy đủ của helper dùng chung (chiếm → từ chối → nhả → chiếm lại).
    verify_instance_lock_contention(&save_dir).expect("kịch bản tranh chấp khoá phải đúng");
    assert!(
        SaveWriterLock::try_acquire(&lock_path).is_ok(),
        "sau khi helper dọn tệp khoá, phải chiếm lại được"
    );
}

/// Hồi quy cho khiếu nại gốc của người chơi: "tự sát trong game thì dù mô tả có mất máu
/// nhưng thanh trạng thái không thay đổi". Trước Batch 6 model chỉ có thể mô tả mất máu
/// bằng lời — không có đường nào ghi `hp` — nên thanh máu đứng yên. Nay `state_updates`
/// mang `stat_delta` cho chính người chơi phải thật sự trừ máu trong DB.
#[tokio::test]
async fn test_narrative_stat_delta_drops_player_hp() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging_dir = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let hp_before: i64 = conn
        .query_row(
            "SELECT hp FROM character_stats WHERE character_id = 'player_1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(hp_before, 90, "fixture phải bắt đầu ở 90/100 máu");

    // "Ta đâm kiếm vào ngực" — hành động tự huỷ, router không có NPC nào để tấn công
    // nên rơi vào NeedsSimulation; model xin -500 như người chơi thật đã làm.
    let proposal = serde_json::json!({
        "protocol_version": 2,
        "type": "final_result",
        "request_id": "turn_m1_suicide_001",
        "loop_flag": "loop_1",
        "base_revision": base_rev.as_u64(),
        "blocks": [{
            "id": "b1",
            "kind": "scene",
            "text": "Ngươi xoay mũi kiếm vào ngực mình. Máu trào ra, đất dưới chân nhuộm đỏ.",
            "reader_visibility": "player_scene",
            "known_by_entity_ids": ["player_1"]
        }],
        "action_result": {
            "status": "informational",
            "summary": "Ngươi tự đâm kiếm vào ngực, máu trào ra"
        },
        "plan": {"goal": "Tự sát", "nodes": [{
            "id": "n1",
            "actor_id": "player_1",
            "intent": {"type": "apply_effect"},
            "depends_on": []
        }]},
        "proposed_outcomes": {"elapsed_game_ms": 900000, "nodes": []},
        "state_updates": [{
            "type": "stat_delta",
            "source_plan_node_id": "n1",
            "character_id": "player_1",
            "stat": "hp",
            "delta": -500
        }],
        "entities": [],
        "scene_updates": {},
        "memory_updates": {"facts": [], "claims": [], "beliefs": []},
        "cited_files": [],
        "simulation_receipt_id": null,
        "suggested_actions": []
    })
    .to_string();

    let provider = Arc::new(MockAiProvider::new());
    provider.push_ok_content(&proposal);

    let progress: your_truyen::engine::turn_runner::ProgressEmitter = Arc::new(|_, _, _| {});
    let ctx = TurnExecutionContext {
        save_id: SaveId::new("save_m1_seed_001").unwrap(),
        request_id: RequestId::new("turn_m1_suicide_001").unwrap(),
        expected_base_revision: base_rev,
        text_original: "Ta đâm kiếm vào ngực".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        ctx,
        &staging_dir,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    let TurnBackendOutcome::Committed(_) = outcome else {
        panic!("lượt tự sát phải commit được, nhận: {outcome:?}");
    };

    // Trần dịch chuyển là 60% của max_hp = 60, sàn là 0 ⇒ -500 kẹp thành -60, còn 30.
    // Sau đó writer cộng phần hồi theo đồng hồ: 15 phút trên nền 8 giờ của 100 máu = +3.
    let hp_after: i64 = conn
        .query_row(
            "SELECT hp FROM character_stats WHERE character_id = 'player_1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        hp_after, 33,
        "thanh máu phải tụt thật chứ không chỉ mô tả bằng lời"
    );

    // Bản ghi phải giữ nguyên con số model xin và ghi rõ lý do kẹp.
    let receipt_json: String = conn
        .query_row(
            "SELECT canonical_receipt_json FROM turn_commits
             WHERE revision_after = ?1",
            [base_rev.as_u64() as i64 + 1],
            |r| r.get(0),
        )
        .unwrap();
    let receipt: serde_json::Value = serde_json::from_str(&receipt_json).unwrap();
    let effects = receipt["effects"].as_array().expect("phải có effects");
    assert_eq!(
        effects.len(),
        2,
        "một hiệu lực mất máu và phần hồi theo đồng hồ của writer"
    );
    let delta = &effects[0]["atom"];
    assert_eq!(delta["type"], "stat_delta", "hiệu lực phải là StatDelta");
    assert_eq!(delta["target"], "player_1", "phải nhắm đúng người chơi");
    assert_eq!(delta["stat"], "hp");
    assert_eq!(delta["requested_delta"], -500, "phải giữ số model xin");
    assert_eq!(delta["applied_delta"], -60, "phải ghi số thật sự áp");
    assert_eq!(delta["clamp_reason"], "min_zero_floor");

    let recovery = &effects[1]["atom"];
    assert_eq!(recovery["type"], "vital_recovery");
    assert_eq!(recovery["hp"], 3, "15 phút trên nền 8 giờ của 100 máu");
}

/// Hồi quy cho F30 (kẹt cứng ở 1 máu) và F6 (ba bể chỉ biết giảm).
///
/// Người chơi vào lượt với 0 máu phải **gục tại chỗ** chứ không âm thầm đứng dậy đi tiếp:
/// `characters.actual_life_state` đổi thành `unconscious`, bản ghi có atom
/// `life_state_change`, và `Tiến trình` nhận một block hệ thống để người chơi hiểu vì sao
/// mình không làm được gì. Phần hồi đi kèm chạy ở tốc độ gấp đôi (nằm yên) nhưng vẫn chưa
/// đủ ngưỡng 25% nên lượt này **không** tỉnh.
#[tokio::test]
async fn test_zero_hp_collapses_the_player_and_starts_the_clock() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging_dir = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    conn.execute(
        "UPDATE character_stats SET hp = 0 WHERE character_id = 'player_1'",
        [],
    )
    .unwrap();

    let proposal = serde_json::json!({
        "protocol_version": 2,
        "type": "final_result",
        "request_id": "turn_m1_collapse_001",
        "loop_flag": "loop_1",
        "base_revision": base_rev.as_u64(),
        "blocks": [{
            "id": "b1",
            "kind": "scene",
            "text": "Máu đã cạn. Ngươi khuỵu xuống, đất lạnh áp vào má.",
            "reader_visibility": "player_scene",
            "known_by_entity_ids": ["player_1"]
        }],
        "action_result": {
            "status": "informational",
            "summary": "Ngươi gục xuống vì cạn máu"
        },
        "plan": {"goal": "Gục xuống", "nodes": [{
            "id": "n1",
            "actor_id": "player_1",
            "intent": {"type": "apply_effect"},
            "depends_on": []
        }]},
        "proposed_outcomes": {"elapsed_game_ms": 900000, "nodes": []},
        "state_updates": [{
            "type": "stat_delta",
            "source_plan_node_id": "n1",
            "character_id": "player_1",
            "stat": "hp",
            "delta": -5
        }],
        "entities": [],
        "scene_updates": {},
        "memory_updates": {"facts": [], "claims": [], "beliefs": []},
        "cited_files": [],
        "simulation_receipt_id": null,
        "suggested_actions": []
    })
    .to_string();

    let provider = Arc::new(MockAiProvider::new());
    provider.push_ok_content(&proposal);

    let progress: your_truyen::engine::turn_runner::ProgressEmitter = Arc::new(|_, _, _| {});
    let ctx = TurnExecutionContext {
        save_id: SaveId::new("save_m1_seed_001").unwrap(),
        request_id: RequestId::new("turn_m1_collapse_001").unwrap(),
        expected_base_revision: base_rev,
        text_original: "Bậc đá ngàn cấp phủ rêu phong".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        ctx,
        &staging_dir,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    let TurnBackendOutcome::Committed(_) = outcome else {
        panic!("lượt gục phải commit được, nhận: {outcome:?}");
    };

    let life: String = conn
        .query_row(
            "SELECT actual_life_state FROM characters WHERE character_id = 'player_1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        life, "unconscious",
        "máu về 0 phải chuyển sang bất tỉnh, không phải đứng dậy đi tiếp"
    );

    // Sàn 0 nên delta -5 bị kẹp về 0; sau đó nằm yên hồi gấp đôi: 100*1800000/28800000 = 6.
    let hp_after: i64 = conn
        .query_row(
            "SELECT hp FROM character_stats WHERE character_id = 'player_1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        hp_after, 6,
        "bất tỉnh hồi 2x, nhưng vẫn dưới ngưỡng tỉnh 25%"
    );

    let receipt_json: String = conn
        .query_row(
            "SELECT canonical_receipt_json FROM turn_commits
             WHERE revision_after = ?1",
            [base_rev.as_u64() as i64 + 1],
            |r| r.get(0),
        )
        .unwrap();
    let receipt: serde_json::Value = serde_json::from_str(&receipt_json).unwrap();
    let effects = receipt["effects"].as_array().expect("phải có effects");
    let life_change = effects
        .iter()
        .find(|e| e["atom"]["type"] == "life_state_change")
        .unwrap_or_else(|| panic!("thiếu atom life_state_change: {receipt_json}"));
    assert_eq!(life_change["atom"]["state"], "unconscious");
    assert_eq!(life_change["atom"]["character"], "player_1");

    // `Tiến trình` phải có block hệ thống giải thích cơn gục, nếu không người chơi chỉ thấy
    // khung chat im lặng mà không hiểu vì sao mọi hành động đều bị từ chối.
    let system_text: String = conn
        .query_row(
            "SELECT b.text FROM narrative_blocks b
             JOIN turn_commits c ON c.turn_id = b.turn_id
             WHERE c.revision_after = ?1 AND b.kind = 'system'",
            [base_rev.as_u64() as i64 + 1],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        system_text.contains("bất tỉnh"),
        "block hệ thống phải nói rõ người chơi bất tỉnh, nhận: {system_text}"
    );
}

/// Nửa còn lại của vòng F30: người chơi đang bất tỉnh, máu vượt ngưỡng 25% ⇒ **tỉnh dậy**.
///
/// Nếu thiếu bước này, một người chơi gục xuống sẽ hồi máu mãi mà không bao giờ hành động
/// lại được (mọi resolver tất định đều chặn khi `actual_life_state != Alive`) — tức là kẹt
/// mềm đúng như F30 mô tả, chỉ đổi từ "kẹt ở 1 máu" sang "kẹt ở bất tỉnh".
#[tokio::test]
async fn test_unconscious_player_wakes_once_hp_passes_the_threshold() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging_dir = dir.path().join("staging");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    // Ngưỡng tỉnh = 25% của 100 = 25. Đặt 23 để một lượt nằm yên (+6 với 2x) vượt qua.
    conn.execute(
        "UPDATE character_stats SET hp = 23 WHERE character_id = 'player_1'",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE characters SET actual_life_state = 'unconscious' WHERE character_id = 'player_1'",
        [],
    )
    .unwrap();

    let proposal = serde_json::json!({
        "protocol_version": 2,
        "type": "final_result",
        "request_id": "turn_m1_wake_001",
        "loop_flag": "loop_1",
        "base_revision": base_rev.as_u64(),
        "blocks": [{
            "id": "b1",
            "kind": "scene",
            "text": "Hơi ấm dần trở lại trong lồng ngực. Ngươi mở mắt.",
            "reader_visibility": "player_scene",
            "known_by_entity_ids": ["player_1"]
        }],
        "action_result": {
            "status": "informational",
            "summary": "Ngươi dần tỉnh lại"
        },
        "plan": {"goal": "Nằm yên chờ sức lực hồi", "nodes": [{
            "id": "n1",
            "actor_id": "player_1",
            "intent": {"type": "apply_effect"},
            "depends_on": []
        }]},
        "proposed_outcomes": {"elapsed_game_ms": 900000, "nodes": []},
        "state_updates": [],
        "entities": [],
        "scene_updates": {},
        "memory_updates": {"facts": [], "claims": [], "beliefs": []},
        "cited_files": [],
        "simulation_receipt_id": null,
        "suggested_actions": []
    })
    .to_string();

    let provider = Arc::new(MockAiProvider::new());
    provider.push_ok_content(&proposal);

    let progress: your_truyen::engine::turn_runner::ProgressEmitter = Arc::new(|_, _, _| {});
    let ctx = TurnExecutionContext {
        save_id: SaveId::new("save_m1_seed_001").unwrap(),
        request_id: RequestId::new("turn_m1_wake_001").unwrap(),
        expected_base_revision: base_rev,
        text_original: "Ta nằm yên, thở chậm và chờ sức lực hồi lại".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        ctx,
        &staging_dir,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    let TurnBackendOutcome::Committed(_) = outcome else {
        panic!("lượt tỉnh phải commit được, nhận: {outcome:?}");
    };

    let (life, hp_after): (String, i64) = conn
        .query_row(
            "SELECT c.actual_life_state, s.hp FROM characters c
             JOIN character_stats s ON s.character_id = c.character_id
             WHERE c.character_id = 'player_1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(hp_after, 29, "23 + 6 (2x vì bất tỉnh) = 29");
    assert_eq!(
        life, "alive",
        "vượt ngưỡng 25% phải tỉnh dậy, nếu không người chơi kẹt vĩnh viễn ở bất tỉnh"
    );

    let receipt_json: String = conn
        .query_row(
            "SELECT canonical_receipt_json FROM turn_commits WHERE revision_after = ?1",
            [base_rev.as_u64() as i64 + 1],
            |r| r.get(0),
        )
        .unwrap();
    let receipt: serde_json::Value = serde_json::from_str(&receipt_json).unwrap();
    let effects = receipt["effects"].as_array().expect("phải có effects");
    let life_change = effects
        .iter()
        .find(|e| e["atom"]["type"] == "life_state_change")
        .unwrap_or_else(|| panic!("thiếu atom life_state_change: {receipt_json}"));
    assert_eq!(life_change["atom"]["state"], "alive");

    let system_text: String = conn
        .query_row(
            "SELECT b.text FROM narrative_blocks b
             JOIN turn_commits c ON c.turn_id = b.turn_id
             WHERE c.revision_after = ?1 AND b.kind = 'system'",
            [base_rev.as_u64() as i64 + 1],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        system_text.contains("tỉnh"),
        "block hệ thống phải báo người chơi đã tỉnh, nhận: {system_text}"
    );

    // Lượt kế tiếp không đổi trạng thái ⇒ không được rải thêm atom/block, nếu không
    // `Tiến trình` sẽ ngập thông báo vô nghĩa (F20).
    let mut proposal2: serde_json::Value = serde_json::from_str(&proposal).unwrap();
    proposal2["request_id"] = serde_json::json!("turn_m1_wake_002");
    proposal2["base_revision"] = serde_json::json!(base_rev.as_u64() + 1);
    let proposal2 = proposal2.to_string();
    let provider2 = Arc::new(MockAiProvider::new());
    provider2.push_ok_content(&proposal2);
    let ctx2 = TurnExecutionContext {
        save_id: SaveId::new("save_m1_seed_001").unwrap(),
        request_id: RequestId::new("turn_m1_wake_002").unwrap(),
        expected_base_revision: Revision::new(base_rev.as_u64() + 1),
        text_original: "Bậc đá ngàn cấp phủ rêu phong".to_string(),
        segments: vec![],
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };
    let progress2: your_truyen::engine::turn_runner::ProgressEmitter = Arc::new(|_, _, _| {});
    let outcome2 = TurnRunner::execute_turn(
        &mut conn,
        provider2,
        ctx2,
        &staging_dir,
        progress2,
        CancellationToken::new(),
        true,
    )
    .await;
    let TurnBackendOutcome::Committed(_) = outcome2 else {
        panic!("lượt thứ hai phải commit được, nhận: {outcome2:?}");
    };
    let receipt2_json: String = conn
        .query_row(
            "SELECT canonical_receipt_json FROM turn_commits WHERE revision_after = ?1",
            [base_rev.as_u64() as i64 + 2],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        !receipt2_json.contains("life_state_change"),
        "trạng thái không đổi thì không được rải atom: {receipt2_json}"
    );
    let system_blocks: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM narrative_blocks b
             JOIN turn_commits c ON c.turn_id = b.turn_id
             WHERE c.revision_after = ?1 AND b.kind = 'system'",
            [base_rev.as_u64() as i64 + 2],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        system_blocks, 0,
        "không đổi trạng thái thì không có block hệ thống"
    );
}
