//! Nghiệm thu `T60` — "Quan hệ, nghĩa vụ và trạng thái đã biết" (`.plan/10`).
//!
//! Cổng này gộp cả hai nửa của T60:
//!
//! 1. `domain::contracts` — khế ước/nghĩa vụ nhiều vai trò và `known_life_status`.
//! 2. `domain::relationship` — thiện cảm/tin tưởng/phân loại đã có từ `T26`.
//!
//! Bốn bất biến được chấm điểm, mỗi bất biến có test riêng:
//! nhiều vai trò cùng tồn tại · authority ≠ trust · trạng thái bí mật không rò rỉ ·
//! tuổi bằng chứng tính theo giờ truyện.

use std::collections::BTreeMap;

use your_truyen::domain::character::{
    ActualLifeState, Character, CharacterRole, CharacterStats, CultivationStage,
};
use your_truyen::domain::contracts::{
    CONTRACT_POLICY_VERSION, ContractError, ContractKind, ContractRelation, ContractTerms,
    KnownLifeStatus, KnownLifeStatusInput, LifeObservation, ObservationConfidence,
    ObservedLifeState, newest_observation, obligation_view, resolve_known_life_status,
    roles_for_pair, validate_contract,
};
use your_truyen::domain::errors::ErrorCode;
use your_truyen::domain::ids::{EntityId, LocationId, PlanNodeId, RequestId, Revision, SaveId};
use your_truyen::domain::relationship::{
    Relationship, RelationshipCategory, RelationshipChange, RelationshipContext, RelationshipRules,
    resolve_relationship_changes, validate_category_label,
};
use your_truyen::domain::world::{Location, WorldSnapshot};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn entity(raw: &str) -> EntityId {
    EntityId::new(raw).expect("EntityId hợp lệ")
}

fn contract(
    contract_id: &str,
    owner: &str,
    counterparty: &str,
    kind: ContractKind,
) -> ContractRelation {
    ContractRelation {
        contract_id: contract_id.to_string(),
        owner_id: entity(owner),
        counterparty_id: entity(counterparty),
        kind,
        authority_level: 0,
        obligation: "Chu cấp linh thạch hằng tháng".to_string(),
        terms: ContractTerms {
            duration_game_time_ms: Some(2_592_000_000),
            penalty_text: "Bồi thường gấp ba".to_string(),
            notes: String::new(),
        },
        started_at_game_time_ms: 0,
        expires_at_game_time_ms: None,
        is_active: true,
        policy_version: CONTRACT_POLICY_VERSION.to_string(),
    }
}

fn observation(
    observer: &str,
    target: &str,
    state: ObservedLifeState,
    at_ms: i64,
    confidence: ObservationConfidence,
) -> LifeObservation {
    LifeObservation {
        observer_id: entity(observer),
        target_id: entity(target),
        observed_state: state,
        observed_at_game_time_ms: at_ms,
        source_event_id: Some(format!("evt_{at_ms}")),
        confidence,
    }
}

fn known_status(
    observations: &[LifeObservation],
    secret: &ActualLifeState,
    now_ms: i64,
    stale_after_ms: i64,
) -> KnownLifeStatus {
    let observer = entity("player_1");
    let target = entity("npc_1");
    resolve_known_life_status(&KnownLifeStatusInput {
        observations,
        secret_actual_state: secret,
        now_game_time_ms: now_ms,
        stale_after_game_time_ms: stale_after_ms,
        observer_id: &observer,
        target_id: &target,
    })
}

fn character(id: &str, loc: &str, role: CharacterRole) -> Character {
    Character {
        id: entity(id),
        name: id.to_string(),
        role,
        age_at_creation: Some(16),
        birth_game_time_ms: Some(0),
        actual_life_state: ActualLifeState::Alive,
        location_id: LocationId::new(loc).expect("LocationId hợp lệ"),
        level: 1,
        cultivation: CultivationStage {
            realm_id: "qi_refinement".into(),
            realm_name: "Luyện Khí".into(),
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
            defense: 5,
            accuracy: 10,
            evasion: 5,
            cultivation_progress: 0,
            strength: 0,
            agility: 0,
            vitality: 0,
            energy: 0,
            unspent_points: 0,
        },
        status_effects: BTreeMap::new(),
        is_heaven_enemy: false,
    }
}

/// Thế giới tối thiểu: người chơi + `npc_1` + `npc_2`, tất cả ở `loc_a`.
fn world(npc_names: &[&str]) -> WorldSnapshot {
    let mut characters = BTreeMap::new();
    let player = character("player_1", "loc_a", CharacterRole::Player);
    characters.insert(player.id.clone(), player);
    for name in npc_names {
        let npc = character(name, "loc_a", CharacterRole::Npc);
        characters.insert(npc.id.clone(), npc);
    }
    let mut locations = BTreeMap::new();
    locations.insert(
        LocationId::new("loc_a").expect("LocationId hợp lệ"),
        Location {
            id: LocationId::new("loc_a").expect("LocationId hợp lệ"),
            name: "Sơn Môn".into(),
            description: String::new(),
            danger_level: 0,
        },
    );
    WorldSnapshot {
        save_id: SaveId::new("save_t60").expect("SaveId hợp lệ"),
        revision: Revision::new(1),
        requested_revision: Revision::new(1),
        turn_counter: 1,
        game_time_ms: 0,
        world_seed: 0,
        player_character_id: entity("player_1"),
        characters,
        locations,
        edges: Vec::new(),
        documents: BTreeMap::new(),
        inventory: BTreeMap::new(),
        wallet: BTreeMap::new(),
        relationships: Vec::new(),
        quests: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Bất biến 1 — nhiều vai trò cùng tồn tại trên một cặp
// ---------------------------------------------------------------------------

#[test]
fn contracts_multiple_roles_coexist_for_same_pair() {
    let relations = vec![
        contract("c_family", "player_1", "npc_1", ContractKind::Family),
        contract("c_party", "player_1", "npc_1", ContractKind::Party),
        contract("c_ally", "player_1", "npc_1", ContractKind::Ally),
        contract("c_retainer", "player_1", "npc_1", ContractKind::Retainer),
    ];
    for rel in &relations {
        assert_eq!(
            validate_contract(rel),
            Ok(()),
            "vai trò '{}' không được bị từ chối chỉ vì cặp đã có vai trò khác",
            rel.kind.as_str()
        );
    }
    let roles = roles_for_pair(&relations, &entity("player_1"), &entity("npc_1"));
    assert_eq!(roles.len(), 4, "phải giữ đủ bốn vai trò song song");
    let kinds: Vec<ContractKind> = roles.iter().map(|rel| rel.kind).collect();
    assert_eq!(
        kinds,
        vec![
            ContractKind::Family,
            ContractKind::Party,
            ContractKind::Ally,
            ContractKind::Retainer,
        ]
    );
    // Cặp khác không bị lẫn.
    assert!(
        roles_for_pair(&relations, &entity("npc_1"), &entity("player_1")).is_empty(),
        "vai trò có hướng: chiều ngược lại phải rỗng"
    );
}

#[test]
fn contracts_validate_rejects_self_contract() {
    let rel = contract("c_self", "npc_1", "npc_1", ContractKind::Ally);
    assert_eq!(
        validate_contract(&rel),
        Err(ContractError::SelfContract {
            contract_id: "c_self".to_string(),
            party: "npc_1".to_string(),
        })
    );
}

#[test]
fn contracts_validate_rejects_authority_above_ceiling() {
    let mut rel = contract("c_auth", "player_1", "npc_1", ContractKind::Retainer);
    rel.authority_level = 100;
    assert_eq!(validate_contract(&rel), Ok(()), "100 vẫn hợp lệ");

    rel.authority_level = 101;
    assert_eq!(
        validate_contract(&rel),
        Err(ContractError::AuthorityLevelOutOfRange {
            contract_id: "c_auth".to_string(),
            level: 101,
        })
    );
}

#[test]
fn contracts_validate_requires_obligation_only_for_contract_kind() {
    let mut rel = contract("c_obl", "player_1", "npc_1", ContractKind::Contract);
    rel.obligation = "   ".to_string();
    assert_eq!(
        validate_contract(&rel),
        Err(ContractError::MissingObligation {
            contract_id: "c_obl".to_string(),
        })
    );

    // Cùng nội dung rỗng nhưng là vai trò khác → hợp lệ (gia đình không cần điều khoản).
    rel.kind = ContractKind::Family;
    assert_eq!(
        validate_contract(&rel),
        Ok(()),
        "chỉ loại 'contract' mới bắt buộc có nội dung nghĩa vụ"
    );
}

#[test]
fn contracts_validate_rejects_non_positive_window() {
    let mut rel = contract("c_win", "player_1", "npc_1", ContractKind::Party);
    rel.started_at_game_time_ms = 1_000;
    rel.expires_at_game_time_ms = Some(1_000);
    assert_eq!(
        validate_contract(&rel),
        Err(ContractError::InvalidWindow {
            contract_id: "c_win".to_string(),
            started_at_game_time_ms: 1_000,
            expires_at_game_time_ms: 1_000,
        })
    );

    rel.expires_at_game_time_ms = Some(999);
    assert!(matches!(
        validate_contract(&rel),
        Err(ContractError::InvalidWindow { .. })
    ));

    rel.expires_at_game_time_ms = Some(1_001);
    assert_eq!(
        validate_contract(&rel),
        Ok(()),
        "hết hạn sau khi bắt đầu là hợp lệ"
    );
}

#[test]
fn contracts_effective_window_is_half_open() {
    let mut rel = contract("c_eff", "player_1", "npc_1", ContractKind::Party);
    rel.started_at_game_time_ms = 1_000;
    rel.expires_at_game_time_ms = Some(2_000);
    assert!(
        !rel.is_effective_at(999),
        "trước khi bắt đầu thì chưa hiệu lực"
    );
    assert!(rel.is_effective_at(1_000), "mốc bắt đầu tính là hiệu lực");
    assert!(rel.is_effective_at(1_999));
    assert!(
        !rel.is_effective_at(2_000),
        "mốc hết hạn không còn hiệu lực"
    );

    rel.is_active = false;
    assert!(
        !rel.is_effective_at(1_500),
        "khế ước bị vô hiệu thì không còn hiệu lực dù trong khoảng"
    );
}

#[test]
fn contracts_kind_roundtrip_matches_migration_check_values() {
    let expected = [
        "family",
        "party",
        "dependent",
        "retainer",
        "slave",
        "ally",
        "contract",
    ];
    assert_eq!(ContractKind::ALL.len(), expected.len());
    for (kind, raw) in ContractKind::ALL.iter().zip(expected) {
        assert_eq!(kind.as_str(), raw);
        assert_eq!(ContractKind::parse(raw), Some(*kind));
    }
    assert_eq!(ContractKind::parse("master"), None);
    assert_eq!(
        ContractKind::parse("Family"),
        None,
        "phải phân biệt hoa thường"
    );
}

// ---------------------------------------------------------------------------
// Bất biến 2 — authority ≠ trust
// ---------------------------------------------------------------------------

#[test]
fn contracts_authority_level_never_changes_trust_relevant_output() {
    let low = contract("c_low", "player_1", "npc_1", ContractKind::Party);
    let mut high = low.clone();
    high.contract_id = "c_high".to_string();
    high.authority_level = 100;

    assert_ne!(low, high, "hai dòng khác nhau ở authority_level");
    assert_eq!(
        obligation_view(&low),
        obligation_view(&high),
        "authority_level không được lọt vào đầu ra liên quan trust"
    );
    assert_eq!(low.is_effective_at(0), high.is_effective_at(0));
    // Hợp đồng quyền hạn khác nhau vẫn không tạo khác biệt nào ngoài chính cột đó.
    let mut normalised_low = low.clone();
    let mut normalised_high = high.clone();
    normalised_low.authority_level = 0;
    normalised_high.authority_level = 0;
    normalised_high.contract_id = normalised_low.contract_id.clone();
    assert_eq!(normalised_low, normalised_high);
}

// ---------------------------------------------------------------------------
// Bất biến 3 — trạng thái sống đã biết chỉ suy từ quan sát
// ---------------------------------------------------------------------------

#[test]
fn known_life_status_ignores_secret_death() {
    let observations = [observation(
        "player_1",
        "npc_1",
        ObservedLifeState::Alive,
        100,
        ObservationConfidence::Certain,
    )];
    // now=150, stale=100 → bằng chứng còn hạn.
    assert_eq!(
        known_status(&observations, &ActualLifeState::Dead, 150, 100),
        KnownLifeStatus::Alive,
        "quan sát còn hạn phải thắng trạng thái bí mật Dead"
    );
}

#[test]
fn known_life_status_ignores_secret_survival() {
    let observations = [observation(
        "player_1",
        "npc_1",
        ObservedLifeState::Dead,
        100,
        ObservationConfidence::Certain,
    )];
    assert_eq!(
        known_status(&observations, &ActualLifeState::Alive, 150, 100),
        KnownLifeStatus::Dead,
        "quan sát chết chắc chắn phải thắng trạng thái bí mật Alive"
    );
}

#[test]
fn known_life_status_unknown_without_observation() {
    assert_eq!(
        known_status(&[], &ActualLifeState::Alive, 1_000, 100),
        KnownLifeStatus::Unknown
    );
    // Quan sát của người khác về người khác không được dùng.
    let other = [observation(
        "npc_2",
        "npc_9",
        ObservedLifeState::Alive,
        1_000,
        ObservationConfidence::Certain,
    )];
    assert_eq!(
        known_status(&other, &ActualLifeState::Alive, 1_000, 100),
        KnownLifeStatus::Unknown,
        "không được suy từ quan sát của cặp khác"
    );
}

#[test]
fn known_life_status_unconscious_is_not_death() {
    let observations = [observation(
        "player_1",
        "npc_1",
        ObservedLifeState::Unconscious,
        0,
        ObservationConfidence::Certain,
    )];
    assert_eq!(
        known_status(&observations, &ActualLifeState::Dead, 10, 100),
        KnownLifeStatus::Unconscious,
        "bất tỉnh không đồng nghĩa đã chết"
    );
}

// ---------------------------------------------------------------------------
// Bất biến 4 — tuổi bằng chứng tính theo giờ truyện
// ---------------------------------------------------------------------------

#[test]
fn known_life_status_downgrades_with_story_time_age() {
    let observations = [observation(
        "player_1",
        "npc_1",
        ObservedLifeState::Dead,
        100,
        ObservationConfidence::Certain,
    )];
    // Còn hạn: age 100 == stale 100 → vẫn Certain.
    assert_eq!(
        known_status(&observations, &ActualLifeState::Dead, 200, 100),
        KnownLifeStatus::Dead
    );
    // Quá hạn một bậc: Certain → Probable, và Probable của "dead" không đủ để khẳng định.
    assert_eq!(
        known_status(&observations, &ActualLifeState::Dead, 201, 100),
        KnownLifeStatus::Unknown,
        "quá hạn một bậc thì mất quyền khẳng định 'đã chết'"
    );
    // Quá hạn hai bậc: hết hiệu lực hoàn toàn.
    assert_eq!(
        known_status(&observations, &ActualLifeState::Dead, 500, 100),
        KnownLifeStatus::Unknown
    );
    // alive: Certain → Probable vẫn cho ra Alive (không rơi về Unknown).
    let alive = [observation(
        "player_1",
        "npc_1",
        ObservedLifeState::Alive,
        100,
        ObservationConfidence::Certain,
    )];
    assert_eq!(
        known_status(&alive, &ActualLifeState::Alive, 300, 100),
        KnownLifeStatus::Alive,
        "Probable 'alive' vẫn hiển thị Còn sống"
    );
    assert_eq!(
        known_status(&alive, &ActualLifeState::Alive, 500, 100),
        KnownLifeStatus::Unknown,
        "quá hai bậc thì thành Không rõ"
    );
}

#[test]
fn known_life_status_only_newest_observation_counts() {
    let observations = [
        observation(
            "player_1",
            "npc_1",
            ObservedLifeState::Alive,
            100,
            ObservationConfidence::Certain,
        ),
        observation(
            "player_1",
            "npc_1",
            ObservedLifeState::Dead,
            900,
            ObservationConfidence::Certain,
        ),
    ];
    // now=950: quan sát mới nhất còn hạn → Dead; quan sát cũ đã quá hạn không được cộng dồn.
    assert_eq!(
        known_status(&observations, &ActualLifeState::Dead, 950, 100),
        KnownLifeStatus::Dead
    );
    // now=1010: mới nhất quá hạn một bậc → Unknown, không "rơi về" Alive của bản ghi cũ.
    assert_eq!(
        known_status(&observations, &ActualLifeState::Dead, 1_010, 100),
        KnownLifeStatus::Unknown
    );

    // newest_observation chọn đúng bản ghi và bỏ qua quan sát của cặp khác.
    let mixed = [
        observation(
            "player_1",
            "npc_1",
            ObservedLifeState::Alive,
            100,
            ObservationConfidence::Certain,
        ),
        observation(
            "player_1",
            "npc_9",
            ObservedLifeState::Dead,
            800,
            ObservationConfidence::Certain,
        ),
        observation(
            "player_1",
            "npc_1",
            ObservedLifeState::Missing,
            300,
            ObservationConfidence::Probable,
        ),
    ];
    let newest = newest_observation(&mixed, &entity("player_1"), &entity("npc_1"))
        .expect("phải có quan sát cho cặp");
    assert_eq!(newest.observed_at_game_time_ms, 300);
    assert_eq!(newest.observed_state, ObservedLifeState::Missing);
    assert!(
        newest_observation(&mixed, &entity("npc_2"), &entity("npc_1")).is_none(),
        "người quan sát khác không được mượn quan sát"
    );
}

#[test]
fn known_life_status_rumor_of_death_never_confirms_death() {
    let rumor_dead = [observation(
        "player_1",
        "npc_1",
        ObservedLifeState::Dead,
        0,
        ObservationConfidence::Rumor,
    )];
    let status = known_status(&rumor_dead, &ActualLifeState::Dead, 10, 10_000);
    assert_ne!(
        status,
        KnownLifeStatus::Dead,
        "tin đồn 'đã chết' không bao giờ cho ra Đã chết"
    );
    assert_eq!(status, KnownLifeStatus::Unknown);

    // Tin đồn 'mất tích' chỉ cho ra Mất tích (Vàng), không nâng thành chắc chắn.
    let rumor_missing = [observation(
        "player_1",
        "npc_1",
        ObservedLifeState::Missing,
        0,
        ObservationConfidence::Rumor,
    )];
    assert_eq!(
        known_status(&rumor_missing, &ActualLifeState::Dead, 10, 10_000),
        KnownLifeStatus::Missing
    );

    // Tin đồn 'còn sống' không đủ để hiện Xanh.
    let rumor_alive = [observation(
        "player_1",
        "npc_1",
        ObservedLifeState::Alive,
        0,
        ObservationConfidence::Rumor,
    )];
    assert_eq!(
        known_status(&rumor_alive, &ActualLifeState::Alive, 10, 10_000),
        KnownLifeStatus::Unknown
    );

    // Probable 'dead' cũng không đủ chắc để thành Đã chết.
    let probable_dead = [observation(
        "player_1",
        "npc_1",
        ObservedLifeState::Dead,
        0,
        ObservationConfidence::Probable,
    )];
    assert_eq!(
        known_status(&probable_dead, &ActualLifeState::Dead, 10, 10_000),
        KnownLifeStatus::Unknown
    );
}

#[test]
fn known_life_status_state_and_confidence_roundtrip() {
    let states = [
        ("alive", ObservedLifeState::Alive),
        ("unconscious", ObservedLifeState::Unconscious),
        ("missing", ObservedLifeState::Missing),
        ("dead", ObservedLifeState::Dead),
        ("unknown", ObservedLifeState::Unknown),
    ];
    for (raw, state) in states {
        assert_eq!(state.as_str(), raw);
        assert_eq!(ObservedLifeState::parse(raw), Some(state));
    }
    assert_eq!(ObservedLifeState::parse("undead"), None);

    let confidences = [
        ("certain", ObservationConfidence::Certain),
        ("probable", ObservationConfidence::Probable),
        ("rumor", ObservationConfidence::Rumor),
    ];
    for (raw, confidence) in confidences {
        assert_eq!(confidence.as_str(), raw);
        assert_eq!(ObservationConfidence::parse(raw), Some(confidence));
    }
    assert_eq!(ObservationConfidence::parse("sure"), None);
}

// ---------------------------------------------------------------------------
// Nửa còn lại của T60 — module quan hệ đã có
// ---------------------------------------------------------------------------

fn ctx<'a>(node: &'a PlanNodeId, request: &'a RequestId) -> RelationshipContext<'a> {
    RelationshipContext {
        node_id: node,
        request_id: request,
        base_revision: Revision::new(1),
    }
}

#[test]
fn relationship_two_directions_of_same_pair_resolve_to_distinct_categories() {
    let snap = world(&["npc_1"]);
    let rules = RelationshipRules::default();
    let player = entity("player_1");
    let npc = entity("npc_1");
    let changes = vec![
        RelationshipChange {
            owner: player.clone(),
            target: npc.clone(),
            affinity_delta: 60,
            trust_delta: 60,
        },
        RelationshipChange {
            owner: npc.clone(),
            target: player.clone(),
            affinity_delta: -60,
            trust_delta: 0,
        },
    ];
    let node = PlanNodeId::new("n1").unwrap();
    let request = RequestId::new("req_1").unwrap();
    let (patch, applied) =
        resolve_relationship_changes(&snap, &rules, &changes, &ctx(&node, &request))
            .expect("hai chiều của cùng một cặp phải resolve được trong một lượt");

    assert_eq!(patch.effects.len(), 2);
    assert_eq!(applied.len(), 2);
    let to_npc = applied.iter().find(|a| a.target_id == npc).unwrap();
    let to_player = applied.iter().find(|a| a.target_id == player).unwrap();
    assert_eq!(to_npc.category_after, RelationshipCategory::Ally);
    assert_eq!(to_player.affinity_after, -60);
    assert!(
        matches!(
            to_player.category_after,
            RelationshipCategory::Rival | RelationshipCategory::Enemy
        ),
        "chiều ngược lại phải mang phân loại tiêu cực, nhận được {:?}",
        to_player.category_after
    );
    assert_ne!(to_npc.category_after, to_player.category_after);
}

#[test]
fn relationship_rules_classify_is_monotonic_across_thresholds() {
    let rules = RelationshipRules::default();
    assert_eq!(rules.classify(-100, 0), RelationshipCategory::Enemy);
    assert_eq!(rules.classify(-10, 0), RelationshipCategory::Enemy);
    assert_eq!(rules.classify(-10, 10), RelationshipCategory::Rival);
    assert_eq!(rules.classify(0, 0), RelationshipCategory::Acquaintance);
    assert_eq!(rules.classify(60, 10), RelationshipCategory::Friend);
    assert_eq!(rules.classify(60, 80), RelationshipCategory::Ally);
}

#[test]
fn relationship_apply_clamps_and_reports_applied_delta() {
    let rules = RelationshipRules::default();
    assert_eq!(rules.apply(95, 20, -100, 100), (100, 5));
    assert_eq!(rules.apply(0, -20, 0, 100), (0, 0));
    assert_eq!(rules.apply(-90, -30, -100, 100), (-100, -10));
}

#[test]
fn relationship_validate_category_label_roundtrip() {
    let labels = ["enemy", "rival", "acquaintance", "friend", "ally"];
    for raw in labels {
        let category = validate_category_label(raw).expect("nhãn hợp lệ phải parse được");
        assert_eq!(category.as_str(), raw);
    }
    let err = validate_category_label("nemesis").expect_err("nhãn lạ phải bị từ chối");
    assert_eq!(err.code(), ErrorCode::ValidationFailed);
    let err = validate_category_label("  ").expect_err("nhãn rỗng phải bị từ chối");
    assert_eq!(err.code(), ErrorCode::ValidationFailed);
}

#[test]
fn relationship_resolver_uses_existing_row_and_keeps_category_in_sync() {
    let existing = Relationship {
        owner_id: entity("player_1"),
        target_id: entity("npc_1"),
        affinity: 95,
        trust: 10,
        category: RelationshipCategory::Friend,
    };
    let mut snap = world(&["npc_1"]);
    snap.relationships.push(existing);
    let rules = RelationshipRules::default();
    let node = PlanNodeId::new("n1").unwrap();
    let request = RequestId::new("req_1").unwrap();
    let (_, applied) = resolve_relationship_changes(
        &snap,
        &rules,
        &[RelationshipChange {
            owner: entity("player_1"),
            target: entity("npc_1"),
            affinity_delta: 20,
            trust_delta: 0,
        }],
        &ctx(&node, &request),
    )
    .expect("thay đổi hợp lệ");

    assert_eq!(applied[0].affinity_after, 100, "phải kẹp ở trần 100");
    assert_eq!(applied[0].trust_after, 10);
    assert_eq!(
        applied[0].category_after,
        RelationshipCategory::Friend,
        "phân loại phải được suy lại từ (affinity, trust) sau khi kẹp"
    );
}
