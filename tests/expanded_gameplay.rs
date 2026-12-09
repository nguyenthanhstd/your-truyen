//! Nghiệm thu T68 — vòng chơi mở rộng (`.plan/10:555–562`, `.plan/17`, `.plan/20`,
//! `.plan/21`, `.plan/22 §11.3`, `.plan/24`).
//!
//! Mỗi test ở đây bám **một** nghiệm thu cụ thể và không lặp lại các ca đã có trong
//! `scene_memory.rs`, `timeline_resolution.rs`, `memory_retrieval.rs`,
//! `coordinated_plan.rs` hay `turn_pipeline.rs` — chỉ kiểm phần "nối các mảnh lại":
//!
//! 1. Golden path độ khó/khu vực: đổi preset ghi đúng profile theo revision, không
//!    đụng stats/thời gian, và bị từ chối khi lượt đang chạy.
//! 2. Khu an toàn chặn đủ ba loại hành động thù địch; hiểm họa phải có dấu hiệu quan
//!    sát được; threat cũ không bị xóa khi vào revision mới.
//! 3. Cảnh ghi/đọc round-trip trên DB có seed; `summary` chỉ là cache.
//! 4. Quan hệ + tu luyện theo đúng công thức đã khóa.
//! 5. Fixture A/B/C/D của timeline tất định với mọi hoán vị.
//! 6. Chat có kiểu trộn vẫn phân loại `Gameplay`; khối `restricted`/`rumor` không lọt
//!    vào preview người chơi.
//! 7. Không có trần 3 hành động: kế hoạch 5 node vẫn validate và canonicalize được.
//! 8. Cùng seed + cùng graph ⇒ cùng seed slot và cùng `locked_plan_hash`; sửa intent
//!    sau khi khóa ⇒ `PLAN_LOCKED`.
//! 9. `pending_plan` sống qua một lần ghi/đọc cảnh và resume được nguyên bản.
//! 10. ZIP → import → mở lại bằng provider khác, và idempotency sống qua lần đổi
//!     provider.
//! 11. US16: số call model đúng (1 và 3), đọc tệp thật ở đúng revision.
//! 12. R28: cờ vòng "từ tương lai" bị từ chối kèm hướng dẫn sửa.

#![allow(clippy::field_reassign_with_default)]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Instant;

use serde_json::{Value, json};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use your_truyen::ai::block_stream::{BlockStreamGate, omniscient_perspective, player_perspective};
use your_truyen::ai::streaming::{FinishReason, StreamAssembler, StreamEvent};
use your_truyen::domain::action::{
    ActionIntent, InputSegment, RequestKind, SegmentKind, SegmentOrigin,
};
use your_truyen::domain::difficulty::{
    DifficultyChangeError, DifficultyPreset, validate_preset_change,
};
use your_truyen::domain::errors::DomainError;
use your_truyen::domain::expanded_gameplay::{
    BreakthroughOutcome, CultivationProgress, MAX_CULTIVATE_DURATION_MS, RealmStage, RelationDelta,
    apply_relation_deltas, relation_tier, summarize_progress,
};
use your_truyen::domain::ids::{
    DecisionSlotId, EntityId, LocationId, PlanNodeId, RequestId, Revision, SaveId,
};
use your_truyen::domain::plan::{PlanGraph, PlanNode, PlanNodeState};
use your_truyen::domain::plan_canonicalizer::{PlanLockError, canonicalize_plan, verify_plan_lock};
use your_truyen::domain::rng::derive_slot_seed;
use your_truyen::domain::timeline_scheduler::{
    PendingPlan, PlanPauseReason, ReservationResource, ResourceReservation,
    TIMELINE_POLICY_VERSION, TimelineEvent, TimelinePhase, canonicalize_pending_plan, is_expired,
    pause_plan, resolve_timeline, resume_plan,
};
use your_truyen::domain::zones::{
    DangerClass, HazardTrigger, HazardTriggerKind, HostileAction, SafeZoneProtection,
    ThreatInstance, ZONE_POLICY_VERSION,
};
use your_truyen::engine::commands::classify_m0_request_kind;
use your_truyen::engine::coordinator::{
    CoordinatorBackend, ProgressEmitter as UiProgressEmitter, TurnBackendOutcome,
    TurnExecutionContext,
};
use your_truyen::engine::database_backend::DatabaseCoordinatorBackend;
use your_truyen::engine::scene_memory::{
    ParticipantRole, SCENE_POLICY_VERSION, SceneGoals, SceneState, ScopedParticipant,
    fingerprint_scene, read_scene, write_scene,
};
use your_truyen::engine::turn_runner::{ProgressEmitter as TurnProgressEmitter, TurnRunner};
use your_truyen::platform::paths::AppPaths;
use your_truyen::storage::connection::open_save_connection;
use your_truyen::storage::management_commit::{
    ManagementChange, ManagementCommitError, commit_management_change,
};

use support::TestUiWaker;
use support::mock_provider::MockAiProvider;
use support::world_seed::{seed_in_memory_db, seed_minimal_world};

const REQUEST: &str = "turn_t68_001";

// ---------------------------------------------------------------------------
// 1. Golden path độ khó
// ---------------------------------------------------------------------------

#[test]
fn expanded_difficulty_change_records_profile_without_touching_stats() {
    let mut conn = seed_in_memory_db().expect("seed in-memory db");

    let stats_before: (i64, i64, i64) = conn
        .query_row(
            "SELECT hp, qi, stamina FROM character_stats WHERE character_id = 'player_1';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("stats trước khi đổi độ khó");
    let turn_counter_before: i64 = conn
        .query_row("SELECT turn_counter FROM save_meta;", [], |r| r.get(0))
        .expect("turn_counter trước");
    let game_time_before: i64 = conn
        .query_row(
            "SELECT game_time_ms FROM world_state_revisions WHERE revision = 1;",
            [],
            |r| r.get(0),
        )
        .expect("game_time trước");

    let outcome = commit_management_change(
        &mut conn,
        &ManagementChange::DifficultyChange(DifficultyPreset::Hard),
        false,
    )
    .expect("đổi độ khó phải commit");

    assert_eq!(outcome.revision, Revision::new(2));
    assert!(
        outcome.changed_fields.is_empty(),
        "đổi độ khó không sinh changed_fields hồ sơ, nhận: {:?}",
        outcome.changed_fields
    );

    let preset: String = conn
        .query_row(
            "SELECT setting_value FROM world_settings WHERE setting_key = 'difficulty_preset';",
            [],
            |r| r.get(0),
        )
        .expect("difficulty_preset");
    assert_eq!(preset, "kho");

    let profile_raw: String = conn
        .query_row(
            "SELECT setting_value FROM world_settings
             WHERE setting_key = 'difficulty_profile_json';",
            [],
            |r| r.get(0),
        )
        .expect("difficulty_profile_json");
    let profile: Value = serde_json::from_str(&profile_raw).expect("profile JSON hợp lệ");
    assert_eq!(profile["preset"], json!("kho"));
    assert_eq!(profile["display_name"], json!("Khó"));
    assert_eq!(profile["policy_version"], json!("difficulty_policy_v1"));
    approx(profile["damage_received_multiplier"].as_f64().unwrap(), 1.5);
    approx(
        profile["cultivation_speed_multiplier"].as_f64().unwrap(),
        0.85,
    );
    approx(profile["resource_budget_multiplier"].as_f64().unwrap(), 0.8);
    assert_eq!(profile["retreat_penalty"], json!(20));

    let policy_version: String = conn
        .query_row(
            "SELECT setting_value FROM world_settings
             WHERE setting_key = 'difficulty_policy_version';",
            [],
            |r| r.get(0),
        )
        .expect("difficulty_policy_version");
    assert_eq!(policy_version, "difficulty_policy_v1");

    let (row_preset, row_damage, row_cultivation, row_budget, row_retreat): (
        String,
        f64,
        f64,
        f64,
        i64,
    ) = conn
        .query_row(
            "SELECT preset, damage_received_multiplier, cultivation_speed_multiplier,
                    resource_budget_multiplier, retreat_penalty
             FROM difficulty_profiles_by_revision WHERE revision = 2;",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .expect("ảnh chụp profile tại revision 2");
    assert_eq!(row_preset, "kho");
    approx(row_damage, 1.5);
    approx(row_cultivation, 0.85);
    approx(row_budget, 0.8);
    assert_eq!(row_retreat, 20);

    // Không áp hồi tố: revision 1 chưa từng đổi độ khó nên **không** được bịa ảnh chụp.
    let rev1_preset: Option<String> = conn
        .query_row(
            "SELECT preset FROM difficulty_profiles_by_revision WHERE revision = 1;",
            [],
            |r| r.get(0),
        )
        .ok();
    assert_eq!(
        rev1_preset, None,
        "revision 1 không đổi độ khó thì không có dòng snapshot nào"
    );

    let summary: String = conn
        .query_row(
            "SELECT summary FROM save_revisions WHERE revision = 2;",
            [],
            |r| r.get(0),
        )
        .expect("summary của revision 2");
    assert_eq!(summary, "Đổi mức độ chơi sang Khó");

    let stats_after: (i64, i64, i64) = conn
        .query_row(
            "SELECT hp, qi, stamina FROM character_stats WHERE character_id = 'player_1';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("stats sau khi đổi độ khó");
    assert_eq!(stats_after, stats_before, "đổi độ khó không đụng stats");
    let turn_counter_after: i64 = conn
        .query_row("SELECT turn_counter FROM save_meta;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        turn_counter_after, turn_counter_before,
        "đổi độ khó không phải một lượt chơi"
    );
    let game_time_after: i64 = conn
        .query_row(
            "SELECT game_time_ms FROM world_state_revisions WHERE revision = 1;",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        game_time_after, game_time_before,
        "đổi độ khó không đẩy giờ truyện"
    );

    // Đổi lại đúng preset đang dùng: không tạo revision mới.
    let same = commit_management_change(
        &mut conn,
        &ManagementChange::DifficultyChange(DifficultyPreset::Hard),
        false,
    )
    .expect_err("preset không đổi phải bị từ chối");
    assert!(
        matches!(same, ManagementCommitError::NoChanges),
        "nhận: {same:?}"
    );
    let revision: i64 = conn
        .query_row("SELECT revision FROM save_meta;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(revision, 2, "NoChanges không được tăng revision");

    let in_flight = commit_management_change(
        &mut conn,
        &ManagementChange::DifficultyChange(DifficultyPreset::Easy),
        true,
    )
    .expect_err("lượt đang chạy phải bị chặn");
    assert!(
        matches!(in_flight, ManagementCommitError::TurnInFlight),
        "nhận: {in_flight:?}"
    );

    assert_eq!(
        validate_preset_change("khong_hop_le", false),
        Err(DifficultyChangeError::UnknownPreset(
            "khong_hop_le".to_string()
        ))
    );
    assert_eq!(
        validate_preset_change("kho", true),
        Err(DifficultyChangeError::TurnInFlight),
        "cờ lượt đang chạy được kiểm trước khi kiểm preset"
    );
    assert_eq!(
        validate_preset_change("Khó", false),
        Ok(DifficultyPreset::Hard),
        "nhận cả tên hiển thị tiếng Việt"
    );
}

fn approx(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-4,
        "mong đợi {expected}, nhận {actual}"
    );
}

// ---------------------------------------------------------------------------
// 2. Khu vực an toàn và hiểm họa
// ---------------------------------------------------------------------------

#[test]
fn expanded_zone_safety_blocks_hostile_events_in_safe_areas() {
    assert_eq!(DangerClass::from_danger_level(0), DangerClass::Safe);
    assert_eq!(DangerClass::from_danger_level(1), DangerClass::Mixed);
    assert_eq!(DangerClass::from_danger_level(4), DangerClass::Mixed);
    assert_eq!(DangerClass::from_danger_level(5), DangerClass::Dangerous);
    assert_eq!(DangerClass::from_danger_level(10), DangerClass::Dangerous);
    assert_eq!(
        DangerClass::from_danger_level(99),
        DangerClass::Dangerous,
        "vượt trần bị kẹp về Dangerous, không panic"
    );

    let gate = LocationId::new("loc_sect_gate").unwrap();
    let protection = SafeZoneProtection::for_safe_zone(gate);
    protection.validate().expect("bảo hộ hợp lệ");
    for action in [
        HostileAction::HostileSpawn,
        HostileAction::AmbientDamage,
        HostileAction::EnemyAttack,
    ] {
        assert!(
            protection.blocks(action),
            "khu an toàn phải chặn '{}'",
            action.as_str()
        );
    }

    assert!(!DangerClass::Safe.allows_hostile_spawn());
    assert!(!DangerClass::Safe.allows_ambient_damage());
    assert!(!DangerClass::Safe.allows_enemy_attack());
    assert!(!DangerClass::Safe.rolls_encounter());
    assert!(!DangerClass::Safe.has_standing_threat());

    assert!(DangerClass::Mixed.rolls_encounter());
    assert!(!DangerClass::Mixed.has_standing_threat());

    assert!(DangerClass::Dangerous.has_standing_threat());
    assert!(
        !DangerClass::Dangerous.rolls_encounter(),
        "khu nguy hiểm có threat thường trực nên không roll 50/50"
    );

    let mut hazard = HazardTrigger {
        hazard_id: "haz_boss".to_string(),
        location_id: LocationId::new("loc_outer_courtyard").unwrap(),
        trigger_kind: HazardTriggerKind::Timed,
        threshold: 60_000,
        observable_sign: "Bụi rung trên rìa sân.".to_string(),
        damage: 12,
        policy_version: ZONE_POLICY_VERSION.to_string(),
    };
    hazard.validate().expect("hiểm họa hợp lệ");
    assert!(
        !hazard.is_triggered(59_999),
        "Timed chỉ nổ khi đã đủ ngưỡng"
    );
    assert!(hazard.is_triggered(60_000));

    hazard.trigger_kind = HazardTriggerKind::Proximity;
    assert!(hazard.is_triggered(0), "Proximity nổ khi khoảng cách nhỏ");
    assert!(hazard.is_triggered(60_000));
    assert!(!hazard.is_triggered(60_001));

    hazard.observable_sign = "   ".to_string();
    match hazard
        .validate()
        .expect_err("thiếu dấu hiệu phải bị từ chối")
    {
        DomainError::ValidationFailed { field, reason } => {
            assert_eq!(field, "hazard_trigger.observable_sign");
            assert_eq!(reason, "hiểm họa phải có dấu hiệu quan sát được");
        }
        other => panic!("loại lỗi không mong đợi: {other:?}"),
    }

    let threat = ThreatInstance {
        threat_id: "threat_001".to_string(),
        location_id: LocationId::new("loc_outer_courtyard").unwrap(),
        source_entity_id: EntityId::new("npc_002").unwrap(),
        power_level: 3,
        is_active: true,
        spawned_at_revision: Revision::new(3),
    };
    threat.validate().expect("threat hợp lệ");
    assert!(
        !threat.is_present_at(Revision::new(2)),
        "threat chưa xuất hiện ở revision 2"
    );
    assert!(threat.is_present_at(Revision::new(3)));
    assert!(
        threat.is_present_at(Revision::new(4)),
        "vào revision mới không tự xóa threat cũ"
    );

    let mut retired = threat.clone();
    retired.is_active = false;
    assert!(!retired.is_present_at(Revision::new(4)));
}

// ---------------------------------------------------------------------------
// 3. Cảnh ghi/đọc trên DB có seed
// ---------------------------------------------------------------------------

fn scene_fixture() -> SceneState {
    SceneState {
        scene_id: "scene_t68".to_string(),
        location_id: "loc_outer_courtyard".to_string(),
        activity: "đối đầu trước sân".to_string(),
        started_at_game_time_ms: 3_000,
        deadline_game_time_ms: Some(63_000),
        is_open: true,
        summary: "Sương tan trên bậc đá.".to_string(),
        pending_transfer: Some(json!({"to_location_id": "loc_sect_gate"})),
        pending_plan: None,
        goals: SceneGoals {
            short_term: vec!["giữ thế thủ".to_string()],
            long_term: vec!["rời sơn môn".to_string()],
        },
        participants: vec![
            ScopedParticipant {
                entity_id: "npc_002".to_string(),
                role: ParticipantRole::Hostile,
                activity: "áp sát".to_string(),
                position: Some((3, 1)),
                is_present: true,
            },
            ScopedParticipant {
                entity_id: "player_1".to_string(),
                role: ParticipantRole::Protagonist,
                activity: "thủ thế".to_string(),
                position: Some((0, 0)),
                is_present: true,
            },
        ],
        policy_version: SCENE_POLICY_VERSION.to_string(),
    }
}

#[test]
fn expanded_scene_round_trips_and_summary_is_only_a_cache() {
    let conn = seed_in_memory_db().expect("seed in-memory db");
    let mut scene = scene_fixture();

    write_scene(&conn, 1, &scene).expect("ghi cảnh vào revision 1");
    let read = read_scene(&conn, 1, "scene_t68").expect("đọc lại cảnh");

    assert_eq!(read.location_id, "loc_outer_courtyard");
    assert_eq!(read.goals, scene.goals);
    assert_eq!(read.pending_transfer, scene.pending_transfer);
    assert!(read.is_open);
    assert_eq!(read.policy_version, SCENE_POLICY_VERSION);

    let order: Vec<&str> = read
        .participants
        .iter()
        .map(|p| p.entity_id.as_str())
        .collect();
    assert_eq!(
        order,
        vec!["npc_002", "player_1"],
        "người tham gia đọc theo entity_id tăng dần"
    );
    assert_eq!(read.participants[0].role, ParticipantRole::Hostile);
    assert_eq!(read.participants[0].position, Some((3, 1)));

    let fingerprint_before = fingerprint_scene(&read);
    scene.summary = "Một đoạn tóm tắt văn xuôi hoàn toàn khác.".to_string();
    write_scene(&conn, 1, &scene).expect("ghi đè summary");

    let reread = read_scene(&conn, 1, "scene_t68").expect("đọc lại cảnh sau khi đổi summary");
    assert_ne!(reread.summary, read.summary);
    assert_eq!(
        fingerprint_scene(&reread),
        fingerprint_before,
        "summary chỉ là cache văn xuôi, không đổi fingerprint structured"
    );
}

// ---------------------------------------------------------------------------
// 4. Quan hệ và tu luyện
// ---------------------------------------------------------------------------

#[test]
fn expanded_relations_and_cultivation_follow_the_documented_rules() {
    let mut base: BTreeMap<String, i32> = BTreeMap::new();
    base.insert("npc_002".to_string(), 90);

    let deltas = vec![
        RelationDelta {
            npc_id: "npc_002".to_string(),
            trust: 50,
            fear: 0,
        },
        RelationDelta {
            npc_id: "npc_002".to_string(),
            trust: 0,
            fear: 120,
        },
    ];
    let after = apply_relation_deltas(&base, &deltas);
    assert_eq!(
        after["npc_002"], -20,
        "mỗi delta kẹp riêng: 90 +50 → kẹp trần 100, rồi 100 - 120 = -20"
    );
    assert_eq!(base["npc_002"], 90, "bảng nền không bị sửa tại chỗ");
    assert_eq!(apply_relation_deltas(&base, &[]), base);

    // Sàn -100: một delta vượt sàn phải bị kẹp ngay.
    let mut floor = BTreeMap::new();
    floor.insert("npc_002".to_string(), 0);
    let floored = apply_relation_deltas(
        &floor,
        &[RelationDelta {
            npc_id: "npc_002".to_string(),
            trust: 0,
            fear: 150,
        }],
    );
    assert_eq!(floored["npc_002"], -100, "kẹp sàn -100");

    // NPC chưa có trong bảng nền thì bắt đầu từ 0.
    let fresh = apply_relation_deltas(
        &base,
        &[RelationDelta {
            npc_id: "npc_003".to_string(),
            trust: 10,
            fear: 0,
        }],
    );
    assert_eq!(fresh["npc_003"], 10, "NPC mới bắt đầu từ 0");
    assert_eq!(fresh["npc_002"], 90, "NPC cũ giữ nguyên khi không có delta");

    let mut high = BTreeMap::new();
    high.insert("npc_002".to_string(), 95);
    let capped = apply_relation_deltas(
        &high,
        &[RelationDelta {
            npc_id: "npc_002".to_string(),
            trust: 100,
            fear: 0,
        }],
    );
    assert_eq!(capped["npc_002"], 100, "kẹp trần +100");

    assert_eq!(relation_tier(-60), "thù địch");
    assert_eq!(relation_tier(-59), "lạnh nhạt");
    assert_eq!(relation_tier(-20), "lạnh nhạt");
    assert_eq!(relation_tier(-19), "quen biết");
    assert_eq!(relation_tier(39), "quen biết");
    assert_eq!(relation_tier(40), "tin cậy");
    assert_eq!(relation_tier(79), "tin cậy");
    assert_eq!(relation_tier(80), "tri kỷ");

    let mut progress = CultivationProgress::new();
    assert_eq!(progress.realm, RealmStage::LuyenKhi);
    assert_eq!(progress.qi, 0);
    assert!(!progress.can_breakthrough());

    // 90 giây ⇒ 1 phút tròn; phần lẻ dưới một phút bị bỏ.
    assert_eq!(progress.cultivate(90_000, 10), 10);
    assert_eq!(progress.qi, 10);

    // Vượt trần bị kẹp về MAX_CULTIVATE_DURATION_MS (= 1 440 phút).
    let clamped_gain = progress.cultivate(MAX_CULTIVATE_DURATION_MS + 10_000_000, 1);
    assert_eq!(clamped_gain, MAX_CULTIVATE_DURATION_MS / 60_000);
    assert_eq!(progress.qi, 10 + clamped_gain);

    let mut candidate = CultivationProgress {
        realm: RealmStage::LuyenKhi,
        qi: 1_000,
        failed_breakthroughs: 0,
    };
    assert_eq!(candidate.effective_chance_bp(), 9_000);
    assert_eq!(
        candidate.breakthrough(8_999),
        BreakthroughOutcome::Success {
            from: RealmStage::LuyenKhi,
            to: RealmStage::TrucCo,
        }
    );
    assert_eq!(
        candidate.qi, 900,
        "trừ đúng khí của cảnh giới cũ, giữ khí dư"
    );
    assert_eq!(candidate.realm, RealmStage::TrucCo);
    assert_eq!(candidate.failed_breakthroughs, 0);

    let mut failing = CultivationProgress {
        realm: RealmStage::LuyenKhi,
        qi: 1_000,
        failed_breakthroughs: 0,
    };
    assert_eq!(
        failing.breakthrough(9_000),
        BreakthroughOutcome::Failed {
            stage: RealmStage::LuyenKhi,
            qi_penalty: 250,
        }
    );
    assert_eq!(failing.qi, 750, "thất bại mất 25% khí");
    assert_eq!(failing.failed_breakthroughs, 1);
    assert_eq!(
        failing.effective_chance_bp(),
        9_500,
        "mỗi lần thất bại cộng 500 bp rồi kẹp trần 95%"
    );
    failing.failed_breakthroughs = 40;
    assert_eq!(
        failing.effective_chance_bp(),
        9_500,
        "trần 95% không bị vượt dù thất bại nhiều lần"
    );

    let mut poor = CultivationProgress {
        realm: RealmStage::LuyenKhi,
        qi: 99,
        failed_breakthroughs: 0,
    };
    assert!(!poor.can_breakthrough());
    assert_eq!(poor.breakthrough(0), BreakthroughOutcome::Blocked);
    assert!(
        summarize_progress(&poor).contains("99 / 100"),
        "tóm tắt: {}",
        summarize_progress(&poor)
    );

    let mut peak = CultivationProgress {
        realm: RealmStage::DoKiep,
        qi: 3_000_000,
        failed_breakthroughs: 0,
    };
    assert!(peak.can_breakthrough());
    assert_eq!(
        peak.breakthrough(0),
        BreakthroughOutcome::Blocked,
        "cảnh giới cuối không còn đột phá dù đủ khí"
    );
    assert_eq!(peak.realm, RealmStage::DoKiep);
}

// ---------------------------------------------------------------------------
// 5. Fixture A/B/C/D của timeline
// ---------------------------------------------------------------------------

fn timeline_event(uid: &str, game_time_ms: i64, phase: TimelinePhase) -> TimelineEvent {
    TimelineEvent {
        event_uid: uid.to_string(),
        game_time_ms,
        phase,
        actor_id: "player_1".to_string(),
        kind: phase.as_str().to_string(),
        payload: json!({}),
        causality_id: None,
        policy_version: TIMELINE_POLICY_VERSION.to_string(),
    }
}

fn window(id: &str, start: i64, end: i64) -> ResourceReservation {
    ResourceReservation {
        reservation_id: id.to_string(),
        resource: ReservationResource::Qi,
        resource_key: "qi_shield".to_string(),
        amount: 20,
        start_game_time_ms: start,
        end_game_time_ms: end,
        is_released: false,
    }
}

#[test]
fn expanded_timeline_resolves_abcd_fixture_deterministically() {
    let events = vec![
        timeline_event("evt_a_start", 0, TimelinePhase::Move),
        timeline_event("evt_b_prep", 0, TimelinePhase::Cast),
        timeline_event("evt_c_cast", 0, TimelinePhase::Cast),
        timeline_event("evt_d_move", 0, TimelinePhase::Move),
        timeline_event("evt_b_done", 500, TimelinePhase::Tick),
        timeline_event("evt_shield_on", 800, TimelinePhase::Effect),
        timeline_event("evt_b_shoot", 1_000, TimelinePhase::Attack),
        timeline_event("evt_d_hit", 1_000, TimelinePhase::Attack),
        timeline_event("evt_a_cover", 2_000, TimelinePhase::Move),
    ];

    let ordered = resolve_timeline(&events);
    let order: Vec<&str> = ordered.iter().map(|e| e.event_uid.as_str()).collect();
    assert_eq!(
        order,
        vec![
            // 0 ms: Cast trước Move, trong cùng pha thì theo event_uid.
            "evt_b_prep",
            "evt_c_cast",
            "evt_a_start",
            "evt_d_move",
            "evt_b_done",
            "evt_shield_on",
            "evt_b_shoot",
            "evt_d_hit",
            "evt_a_cover",
        ]
    );

    // Idempotent: phân giải lại chính kết quả cho đúng kết quả đó.
    assert_eq!(resolve_timeline(&ordered), ordered);

    // Bất biến với mọi phép xoay vòng của mảng đầu vào.
    let expected: Vec<String> = order.iter().map(|uid| (*uid).to_string()).collect();
    for shift in 0..events.len() {
        let mut rotated = events.clone();
        rotated.rotate_left(shift);
        let again: Vec<String> = resolve_timeline(&rotated)
            .iter()
            .map(|e| e.event_uid.clone())
            .collect();
        assert_eq!(
            again, expected,
            "xoay {shift} phần tử không được đổi thứ tự"
        );
    }

    // Khiên 800–1600 ms còn hiệu lực tại phát bắn 1000 ms.
    let shield = window("res_shield", 800, 1_600);
    assert!(shield.window_valid());
    assert!(!shield.contains(799));
    assert!(shield.contains(800));
    assert!(shield.contains(999));
    assert!(shield.contains(1_000), "phát bắn 1000 ms nằm trong khiên");
    assert!(
        !shield.contains(1_600),
        "cửa sổ nửa mở: mốc end không còn trong hiệu lực"
    );

    // Khiên bị cắt ngắn tới 1000 ms thì phát bắn rơi ra ngoài và đã hết hạn.
    let cut = window("res_shield_cut", 800, 1_000);
    assert!(!cut.contains(1_000));
    assert!(is_expired(&cut, 1_000));
    assert!(!is_expired(&cut, 999));
    assert!(!is_expired(&shield, 1_000));
}

// ---------------------------------------------------------------------------
// 6. Chat có kiểu và rò rỉ lớp thông tin
// ---------------------------------------------------------------------------

fn segment(id: &str, kind: SegmentKind, text: &str) -> InputSegment {
    InputSegment {
        id: id.to_string(),
        kind,
        actor_id: None,
        target_ids: Vec::new(),
        channel: None,
        text: text.to_string(),
        origin: SegmentOrigin::UserTagged,
    }
}

#[test]
fn expanded_typed_chat_classifies_mixed_input_as_gameplay() {
    assert_eq!(classify_m0_request_kind(&[]), RequestKind::Gameplay);

    let all_hypothetical = vec![
        segment("s1", SegmentKind::Hypothetical, "Nếu ta rút lui?"),
        segment("s2", SegmentKind::Hypothetical, "Nếu hắn tấn công trước?"),
    ];
    assert_eq!(
        classify_m0_request_kind(&all_hypothetical),
        RequestKind::Hypothetical
    );

    let all_out_of_story = vec![
        segment("s1", SegmentKind::OutOfStory, "Có bao nhiêu cảnh giới?"),
        segment("s2", SegmentKind::OutOfStory, "Lưu game thế nào?"),
    ];
    assert_eq!(
        classify_m0_request_kind(&all_out_of_story),
        RequestKind::OutOfStory
    );

    let mixed = vec![
        segment("s1", SegmentKind::Hypothetical, "Nếu ta rút lui?"),
        segment("s2", SegmentKind::Action, "Ta tiến lên."),
    ];
    assert_eq!(
        classify_m0_request_kind(&mixed),
        RequestKind::Gameplay,
        "trộn giả định với hành động thật vẫn là lượt chơi thật"
    );

    let dialogue_and_thought = vec![
        segment("s1", SegmentKind::Dialogue, "\"Đi thôi.\""),
        segment("s2", SegmentKind::Thought, "Hắn đang giấu gì đó."),
    ];
    assert_eq!(
        classify_m0_request_kind(&dialogue_and_thought),
        RequestKind::Gameplay
    );

    let auto_only = vec![segment("s1", SegmentKind::AutoDetect, "Ta bước vào.")];
    assert_eq!(classify_m0_request_kind(&auto_only), RequestKind::Gameplay);
}

const FINAL_TEMPLATE: &str = r#"{"protocol_version":2,"type":"final_result","request_id":"__REQ__","loop_flag":"loop_1","base_revision":1,"blocks":[__BLOCKS__],"action_result":{"status":"success","summary":"Đi tới Ngoại Viện"},"plan":{"nodes":[{"id":"n1","actor_id":"player_1","intent":{"type":"move","to_location_id":"loc_outer_courtyard"},"depends_on":[]}],"goal":"Di chuyển"},"proposed_outcomes":{"elapsed_game_ms":3000,"nodes":[{"plan_node_id":"n1","status":"success"}]}}"#;

fn block_final_json(blocks: &str) -> String {
    FINAL_TEMPLATE
        .replace("__REQ__", REQUEST)
        .replace("__BLOCKS__", blocks)
}

fn complete_stream(text: &str) -> StreamAssembler {
    let mut assembler = StreamAssembler::new();
    assembler
        .push(
            StreamEvent::Delta {
                text: text.to_string(),
            },
            Instant::now(),
        )
        .expect("delta");
    assembler
        .push(
            StreamEvent::Finish {
                reason: FinishReason::Stop,
            },
            Instant::now(),
        )
        .expect("finish");
    assembler
}

#[test]
fn expanded_restricted_block_never_reaches_the_player_preview() {
    let blocks = concat!(
        r#"{"id":"b1","kind":"scene","text":"Sương tan trên bậc đá.","reader_visibility":"player_scene","known_by_entity_ids":["player_1"]},"#,
        r#"{"id":"b2","kind":"thought","text":"Hắn giấu lệnh bài dưới áo.","reader_visibility":"restricted","epistemic_status":"fact","known_by_entity_ids":["npc_002"]},"#,
        r#"{"id":"b3","kind":"inference","text":"Có kẻ đang theo dõi.","reader_visibility":"player_scene","epistemic_status":"rumor","known_by_entity_ids":["player_1"]}"#
    );
    let request_id = RequestId::new(REQUEST).unwrap();

    let mut player_gate = BlockStreamGate::new(&request_id, player_perspective(&["player_1"]));
    let mut assembler = complete_stream(&block_final_json(blocks));
    let preview = player_gate.preview(&mut assembler).expect("preview hợp lệ");

    assert_eq!(
        preview.visible_count(),
        1,
        "người chơi chỉ thấy khối cảnh của chính mình"
    );
    assert_eq!(
        preview.withheld, 2,
        "khối restricted và khối rumor đều bị che khỏi người chơi"
    );
    let text = preview.plain_text();
    assert!(text.contains("Sương tan"));
    assert!(
        !text.contains("lệnh bài"),
        "suy nghĩ restricted không được lọt vào preview: {text}"
    );
    assert!(
        !text.contains("theo dõi"),
        "lời đồn không được lọt khi cổng người chơi tắt allow_rumors: {text}"
    );

    // Cổng chỉ nhả preview một lần cho mỗi lượt.
    let mut again = complete_stream(&block_final_json(blocks));
    assert!(
        player_gate.preview(&mut again).is_err(),
        "preview thứ hai phải bị từ chối"
    );

    // Người đọc toàn tri thấy đủ ba lớp, không che gì.
    let mut omniscient_gate = BlockStreamGate::new(&request_id, omniscient_perspective());
    let mut assembler = complete_stream(&block_final_json(blocks));
    let full = omniscient_gate
        .preview(&mut assembler)
        .expect("preview toàn tri");
    assert_eq!(full.withheld, 0);
    assert_eq!(full.visible_count(), 3);
    assert!(full.plain_text().contains("lệnh bài"));
}

// ---------------------------------------------------------------------------
// 7. Không có trần 3 hành động
// ---------------------------------------------------------------------------

fn inspect_node(id: &str, target: &str, deps: &[&str]) -> PlanNode {
    PlanNode {
        id: PlanNodeId::new(id).unwrap(),
        actor_id: EntityId::new("player_1").unwrap(),
        intent: ActionIntent::Inspect {
            target_id: Some(EntityId::new(target).unwrap()),
        },
        depends_on: deps.iter().map(|d| PlanNodeId::new(*d).unwrap()).collect(),
        state: PlanNodeState::Pending,
    }
}

fn five_node_plan() -> PlanGraph {
    PlanGraph::new(vec![
        inspect_node("n1", "npc_001", &[]),
        inspect_node("n2", "npc_002", &["n1"]),
        inspect_node("n3", "npc_003", &["n2"]),
        inspect_node("n4", "npc_004", &["n3"]),
        inspect_node("n5", "npc_005", &["n4"]),
    ])
}

fn known_actors() -> BTreeSet<EntityId> {
    let mut actors = BTreeSet::new();
    actors.insert(EntityId::new("player_1").unwrap());
    for index in 1..=5 {
        actors.insert(EntityId::new(format!("npc_00{index}")).unwrap());
    }
    actors
}

#[test]
fn expanded_plan_has_no_three_action_cap() {
    let plan = five_node_plan();
    let actors = known_actors();

    let order = plan
        .validate(Some(&actors))
        .expect("kế hoạch 5 node phải hợp lệ — không có trần 3 hành động");
    assert_eq!(order.len(), 5);

    let canonical = canonicalize_plan(&plan, Some(&actors)).expect("canonicalize kế hoạch 5 node");
    assert_eq!(canonical.slots.len(), 5);
    assert_eq!(canonical.execution_order.len(), 5);
    let slot_ids: Vec<&str> = canonical
        .slots
        .iter()
        .map(|slot| slot.slot_id.as_str())
        .collect();
    assert_eq!(
        slot_ids,
        vec!["slot_1", "slot_2", "slot_3", "slot_4", "slot_5"]
    );
}

// ---------------------------------------------------------------------------
// 8. Tất định: seed slot và khóa plan
// ---------------------------------------------------------------------------

#[test]
fn expanded_plan_lock_is_deterministic_and_permutation_invariant() {
    let world_seed: u64 = 1_234_567_890_123_456_789;
    let slot = DecisionSlotId::new("slot_1").unwrap();
    let seed_a = derive_slot_seed(world_seed, "combat", "1", &slot);
    let seed_b = derive_slot_seed(world_seed, "combat", "1", &slot);
    assert_eq!(
        seed_a, seed_b,
        "cùng seed + namespace + version ⇒ cùng seed slot"
    );
    assert_ne!(
        derive_slot_seed(world_seed, "combat", "2", &slot),
        seed_a,
        "đổi rules_version phải đổi seed"
    );
    assert_ne!(
        derive_slot_seed(world_seed + 1, "combat", "1", &slot),
        seed_a,
        "đổi world_seed phải đổi seed"
    );

    let plan = five_node_plan();
    let actors = known_actors();
    let first = canonicalize_plan(&plan, Some(&actors)).expect("canonicalize lần 1");
    let second = canonicalize_plan(&plan, Some(&actors)).expect("canonicalize lần 2");
    assert_eq!(first.locked_plan_hash, second.locked_plan_hash);
    assert_eq!(first.canonical_json, second.canonical_json);
    assert_eq!(first.locked_plan_hash_hex().len(), 64);

    // Hoán vị mảng node không đổi hash.
    let mut reversed = plan.clone();
    reversed.nodes.reverse();
    let permuted = canonicalize_plan(&reversed, Some(&actors)).expect("canonicalize hoán vị");
    assert_eq!(
        permuted.locked_plan_hash, first.locked_plan_hash,
        "hoán vị node không được tạo roll mới"
    );

    // Đổi intent sau khi khóa ⇒ PLAN_LOCKED.
    assert!(verify_plan_lock(&plan, Some(&actors), &first.locked_plan_hash).is_ok());
    let mut tampered = plan.clone();
    tampered.nodes[2].intent = ActionIntent::Inspect {
        target_id: Some(EntityId::new("npc_002").unwrap()),
    };
    assert_eq!(
        verify_plan_lock(&tampered, Some(&actors), &first.locked_plan_hash).unwrap_err(),
        PlanLockError::PlanLocked
    );
}

// ---------------------------------------------------------------------------
// 9. Pending plan sống qua một lần ghi/đọc
// ---------------------------------------------------------------------------

#[test]
fn expanded_pending_plan_survives_a_save_reload() {
    let conn = seed_in_memory_db().expect("seed in-memory db");
    let plan = PlanGraph::new(vec![
        inspect_node("n1", "npc_001", &[]),
        inspect_node("n2", "npc_002", &["n1"]),
    ]);
    let plan_json = serde_json::to_value(&plan).expect("serialize plan");

    let pending = pause_plan(
        "plan_t68",
        "scene_t68",
        "n2",
        plan_json.clone(),
        PlanPauseReason::WaitingForPlayer,
        3_000,
    );

    let mut scene = scene_fixture();
    scene.pending_plan = Some(serde_json::to_value(&pending).expect("serialize pending plan"));
    write_scene(&conn, 1, &scene).expect("ghi cảnh kèm pending plan");

    let read = read_scene(&conn, 1, "scene_t68").expect("đọc lại cảnh");
    let restored_value = read.pending_plan.clone().expect("pending_plan phải còn");
    let restored: PendingPlan =
        serde_json::from_value(restored_value).expect("pending plan đọc lại được");

    assert_eq!(restored.plan_id, "plan_t68");
    assert_eq!(restored.scene_id, "scene_t68");
    assert_eq!(restored.paused_at_node_id, "n2");
    assert_eq!(restored.reason, PlanPauseReason::WaitingForPlayer);
    assert_eq!(restored.created_at_game_time_ms, 3_000);

    let resumed = resume_plan(&restored, 3_000).expect("plan còn hạn");
    assert_eq!(
        resumed, plan_json,
        "resume trả nguyên bản plan người chơi khai"
    );

    let from_scene = canonicalize_pending_plan(&resumed).expect("canonicalize plan đã resume");
    let reference = canonicalize_plan(&plan, None).expect("canonicalize plan gốc");
    assert_eq!(from_scene.canonical_json, reference.canonical_json);
    assert_eq!(from_scene.locked_plan_hash, reference.locked_plan_hash);

    assert!(
        resume_plan(&restored, 2_999).is_err(),
        "plan tạo ở tương lai so với mốc hiện tại phải bị từ chối"
    );
}

// ---------------------------------------------------------------------------
// 10. ZIP → import → mở lại bằng provider khác
// ---------------------------------------------------------------------------

fn backend_ctx(
    save_id: &SaveId,
    request_id: &RequestId,
    base_revision: Revision,
) -> TurnExecutionContext {
    TurnExecutionContext {
        save_id: save_id.clone(),
        request_id: request_id.clone(),
        expected_base_revision: base_revision,
        text_original: "Đi tới Ngoại Viện".to_string(),
        segments: Vec::new(),
        request_kind: RequestKind::Gameplay,
        plan_approval: None,
    }
}

fn ui_progress(save_id: &SaveId, request_id: &RequestId, generation: u64) -> UiProgressEmitter {
    let (evt_tx, _evt_rx) = std::sync::mpsc::channel();
    UiProgressEmitter::new(
        evt_tx,
        Arc::new(TestUiWaker::default()),
        Arc::new(AtomicU64::new(0)),
        save_id.clone(),
        request_id.clone(),
        generation,
    )
}

#[tokio::test]
async fn expanded_archive_round_trips_and_idempotency_survives_provider_switch() {
    let dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(dir.path());
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    drop(conn);

    let request_id = RequestId::new("turn_t68_archive_001").unwrap();
    let provider = Arc::new(MockAiProvider::new());
    provider.queue_m1_move_direct(
        request_id.as_str(),
        base_rev.as_u64(),
        "loc_outer_courtyard",
    );

    let backend = Arc::new(DatabaseCoordinatorBackend::new(
        paths.clone(),
        provider.clone(),
    ));

    let outcome = backend
        .execute_turn(
            backend_ctx(&save_id, &request_id, base_rev),
            ui_progress(&save_id, &request_id, 1),
            CancellationToken::new(),
        )
        .await;
    match &outcome {
        TurnBackendOutcome::Committed(view) => {
            assert_eq!(view.revision, Revision::new(2));
            assert_eq!(view.turn_id.as_u64(), 1);
        }
        other => panic!("mong đợi Committed, nhận: {other:?}"),
    }

    let zip_path = dir.path().join("exports").join("save_t68.zip");
    let export = backend
        .export_archive(save_id.clone(), zip_path.clone(), false)
        .await
        .expect("xuất gói ZIP");
    assert_eq!(export.save_id, save_id);
    assert_eq!(export.zip_path, zip_path);
    assert_eq!(export.revision, Revision::new(2));
    assert_eq!(export.turn_counter, 1);
    assert!(
        !export.includes_user_notes,
        "không yêu cầu ghi chú người chơi"
    );
    assert!(export.entry_count >= 1);
    assert!(export.total_bytes > 0);
    assert!(zip_path.is_file(), "gói ZIP phải tồn tại trên đĩa");

    let imported_id = SaveId::new("save_imported_t68").unwrap();
    let imported = backend
        .import_archive(zip_path.clone(), imported_id.clone())
        .await
        .expect("nhập gói ZIP");
    assert_eq!(imported.save_id, imported_id);
    assert_eq!(imported.imported_from, save_id.as_str());
    assert_eq!(imported.revision, Revision::new(2));
    assert_eq!(imported.turn_counter, 1);
    assert_eq!(imported.entry_count, export.entry_count);

    // Mở lại bằng một backend mới + provider hoàn toàn mới: trạng thái vẫn còn.
    let reopened_provider = Arc::new(MockAiProvider::new());
    let reopened = Arc::new(DatabaseCoordinatorBackend::new(
        paths.clone(),
        reopened_provider.clone(),
    ));
    let imported_vm = reopened
        .load_save(imported_id.clone())
        .await
        .expect("đọc bản lưu nhập");
    assert_eq!(imported_vm.save_id, imported_id);
    assert_eq!(imported_vm.revision, Revision::new(2));
    assert_eq!(imported_vm.location_name, "Ngoại Viện");
    assert_eq!(imported_vm.recent_turns.len(), 1);
    assert!(reopened_provider.recorded_requests().is_empty());

    // Idempotency của bản lưu gốc phải sống qua lần đổi provider.
    let switched_provider = Arc::new(MockAiProvider::new());
    let switched = Arc::new(DatabaseCoordinatorBackend::new(
        paths.clone(),
        switched_provider.clone(),
    ));
    let replay = switched
        .execute_turn(
            backend_ctx(&save_id, &request_id, base_rev),
            ui_progress(&save_id, &request_id, 2),
            CancellationToken::new(),
        )
        .await;
    match &replay {
        TurnBackendOutcome::Committed(view) => {
            assert_eq!(
                view.revision,
                Revision::new(2),
                "lượt lặp không được đẩy revision lên 3"
            );
            assert_eq!(view.request_id, request_id);
        }
        other => panic!("mong đợi Committed từ cache, nhận: {other:?}"),
    }
    assert!(
        switched_provider.recorded_requests().is_empty(),
        "lượt lặp phải đọc từ cache, không gọi model"
    );
}

// ---------------------------------------------------------------------------
// 11. US16 — đếm số call model và đọc tệp thật
// ---------------------------------------------------------------------------

#[tokio::test]
async fn expanded_turn_reads_real_context_files_once_per_round() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging = dir.path().join("staging");
    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let request_id = RequestId::new("turn_t68_us16_001").unwrap();
    let provider = Arc::new(MockAiProvider::new());
    provider.queue_m1_move_three_rounds(
        request_id.as_str(),
        base_rev.as_u64(),
        "loc_outer_courtyard",
    );

    let progress: TurnProgressEmitter = Arc::new(|_, _, _| {});
    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        backend_ctx(
            &SaveId::new("save_m1_seed_001").unwrap(),
            &request_id,
            base_rev,
        ),
        &staging,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    assert!(
        matches!(outcome, TurnBackendOutcome::Committed(_)),
        "mong đợi Committed, nhận: {outcome:?}"
    );

    assert_eq!(
        provider.recorded_call_count(),
        3,
        "hai vòng đọc tệp + một vòng final = 3 call model"
    );
    assert_eq!(
        provider.recorded_loop_flags(),
        vec![
            "loop_1".to_string(),
            "loop_2".to_string(),
            "loop_3".to_string()
        ]
    );

    let requests = provider.recorded_requests();
    assert_eq!(requests.len(), 3);

    let first_file_prompt = &requests[1].messages.last().unwrap().content;
    assert!(
        first_file_prompt.contains("--- FILE: world/player/status.md (sha256:"),
        "vòng 2 phải kèm nội dung tệp đã yêu cầu ở vòng 1: {first_file_prompt}"
    );
    assert!(
        first_file_prompt.contains("HP: 90/100"),
        "nội dung phải là bản ghi tại revision 1: {first_file_prompt}"
    );

    let second_file_prompt = &requests[2].messages.last().unwrap().content;
    assert!(
        second_file_prompt.contains("--- FILE: world/locations/loc_sect_gate.md (sha256:"),
        "vòng 3 phải kèm nội dung tệp đã yêu cầu ở vòng 2: {second_file_prompt}"
    );
}

#[tokio::test]
async fn expanded_turn_uses_a_single_model_call_on_the_direct_path() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging = dir.path().join("staging");
    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let request_id = RequestId::new("turn_t68_us16_002").unwrap();
    let provider = Arc::new(MockAiProvider::new());
    provider.queue_m1_move_direct(
        request_id.as_str(),
        base_rev.as_u64(),
        "loc_outer_courtyard",
    );

    let progress: TurnProgressEmitter = Arc::new(|_, _, _| {});
    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        backend_ctx(
            &SaveId::new("save_m1_seed_001").unwrap(),
            &request_id,
            base_rev,
        ),
        &staging,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    assert!(
        matches!(outcome, TurnBackendOutcome::Committed(_)),
        "mong đợi Committed, nhận: {outcome:?}"
    );
    assert_eq!(
        provider.recorded_call_count(),
        1,
        "lượt không cần ngữ cảnh chỉ tốn đúng một call model"
    );
    assert_eq!(provider.recorded_loop_flags(), vec!["loop_1".to_string()]);
}

// ---------------------------------------------------------------------------
// 12. R28 — cờ vòng "từ tương lai"
// ---------------------------------------------------------------------------

#[tokio::test]
async fn expanded_turn_rejects_future_loop_flag_then_repairs() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");
    let staging = dir.path().join("staging");
    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();

    let cases: Value = serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let standard = cases["standard_move_final_result"].as_str().unwrap();
    let future_flag =
        standard.replacen("\"loop_flag\": \"loop_1\"", "\"loop_flag\": \"loop_3\"", 1);
    assert_ne!(future_flag, standard, "phải thay được cờ trong fixture");

    let provider = Arc::new(MockAiProvider::new());
    provider.push_ok_content(future_flag);
    // Sửa cờ **trong cùng vòng** (NHAT-KY 112): cờ đích vẫn là `loop_1`.
    provider.push_ok_content(standard);

    let request_id = RequestId::new("turn_m1_move_001").unwrap();
    let progress: TurnProgressEmitter = Arc::new(|_, _, _| {});
    let outcome = TurnRunner::execute_turn(
        &mut conn,
        provider.clone(),
        backend_ctx(
            &SaveId::new("save_m1_seed_001").unwrap(),
            &request_id,
            base_rev,
        ),
        &staging,
        progress,
        CancellationToken::new(),
        true,
    )
    .await;

    assert!(
        matches!(outcome, TurnBackendOutcome::Committed(_)),
        "sau khi sửa cờ, lượt phải commit được, nhận: {outcome:?}"
    );

    let requests = provider.recorded_requests();
    assert_eq!(requests.len(), 2, "phải có một vòng sửa cờ");
    // Sửa cờ không tăng vòng: lần gọi thứ hai vẫn đòi `loop_1`, không phải `loop_4`.
    // Lịch sử không được chứa câu nhắc cờ nào khác `loop_1` (cờ đích của lượt).
    let current_hints: Vec<&str> = requests[1]
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .filter(|c| c.contains("\"loop_1\"") && c.contains("loop_flag của lượt này là"))
        .collect();
    assert_eq!(
        current_hints.len(),
        2,
        "câu nhắc vòng 1 (lịch sử) + câu nhắc lặp ở vòng sửa lỗi"
    );
    assert!(
        requests[1]
            .messages
            .iter()
            .all(|m| !(m.content.contains("\"loop_3\"")
                && m.content.contains("loop_flag của lượt này là"))),
        "không được còn câu nhắc cờ tương lai trong lịch sử"
    );
    let repair_prompt = &requests[1]
        .messages
        .iter()
        .rev()
        .find(|m| m.content.contains("loop_flag trong phản hồi"))
        .expect("prompt sửa cờ")
        .content;
    assert!(
        repair_prompt.contains("cờ tương lai"),
        "feedback phải giải thích đây là cờ tương lai: {repair_prompt}"
    );
    assert!(
        repair_prompt.contains("phải là 'loop_1'"),
        "feedback phải nêu cờ vòng hiện tại: {repair_prompt}"
    );

    let revision: i64 = conn
        .query_row("SELECT revision FROM save_meta;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(revision, 2, "cờ sai vòng không được làm hỏng revision");
}
