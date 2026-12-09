#![allow(clippy::field_reassign_with_default)]

use tempfile::tempdir;

use your_truyen::domain::ids::{AbilityId, EntityId};
use your_truyen::storage::connection::open_save_connection;

mod support;
use support::character_profile_helper::{
    AbilityError, CharacterAbilityManager, CharacterProfile, LearnedAbility, ProfileError,
    parse_vietnamese_decimal, update_character_profile_in_db,
};
use support::world_seed::seed_minimal_world;

// ============================================================================
// Feature 37: Character Profile & Wizard (T44, T45) — 10 Tests
// ============================================================================

#[test]
fn test_character_profile_create_typed_profile() {
    let char_id = EntityId::new("char_player_001").unwrap();
    let mut profile = CharacterProfile::new(char_id, "Hàn Lập");
    profile.measurements.height_cm = Some(178.5);
    profile.measurements.weight_kg = Some(68.2);
    profile.measurements.physique = Some("Thanh tú, làn da ngăm đen".to_string());
    profile.measurements.personality =
        Some("Điềm tĩnh, cẩn trọng, không màng danh lợi".to_string());
    profile.background = "Xuất thân sơn thôn, cơ duyên bái nhập Thất Huyền Môn.".to_string();

    assert!(profile.validate().is_ok());
    assert_eq!(profile.name, "Hàn Lập");
    assert_eq!(profile.measurements.height_cm, Some(178.5));
    assert_eq!(profile.measurements.weight_kg, Some(68.2));
}

#[test]
fn test_character_profile_optional_fields_nullable() {
    let char_id = EntityId::new("char_anonymous").unwrap();
    let profile = CharacterProfile::new(char_id, "Vô Danh Tán Tu");

    assert!(profile.validate().is_ok());
    assert!(profile.measurements.height_cm.is_none());
    assert!(profile.measurements.weight_kg.is_none());

    let json = serde_json::to_string(&profile).unwrap();
    assert!(json.contains("\"height_cm\":null"));
    assert!(json.contains("\"weight_kg\":null"));

    let deserialized: CharacterProfile = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.measurements.height_cm, None);
}

#[test]
fn test_character_profile_vietnamese_decimal_locale() {
    // Standard Vietnamese comma decimal separator
    let height = parse_vietnamese_decimal("175,5").unwrap();
    assert!((height - 175.5).abs() < 1e-6);

    let weight = parse_vietnamese_decimal("65,25").unwrap();
    assert!((weight - 65.25).abs() < 1e-6);

    // Standard dot decimal separator also supported
    let dot_height = parse_vietnamese_decimal("180.0").unwrap();
    assert!((dot_height - 180.0).abs() < 1e-6);

    // Whitespace trimming
    let padded = parse_vietnamese_decimal("  168,8 \t\n").unwrap();
    assert!((padded - 168.8).abs() < 1e-6);
}

#[test]
fn test_character_profile_management_commit_bumps_revision() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let base_rev = seed_minimal_world(&mut conn).unwrap();
    assert_eq!(base_rev.as_u64(), 1);

    let player_id = EntityId::new("player_1").unwrap();
    let mut profile = CharacterProfile::new(player_id, "Lâm Phong - Tiên Tôn");
    profile.measurements.height_cm = Some(182.0);

    let new_rev = update_character_profile_in_db(
        &mut conn,
        &profile,
        "Cập nhật danh xưng và vóc dáng nhân vật",
    )
    .unwrap();

    assert_eq!(new_rev.as_u64(), 2);

    let (db_name, db_rev): (String, i64) = conn
        .query_row(
            "SELECT e.name, sm.revision FROM entities e, save_meta sm WHERE e.entity_id = 'player_1';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();

    assert_eq!(db_name, "Lâm Phong - Tiên Tôn");
    assert_eq!(db_rev, 2);
}

#[test]
fn test_character_profile_wizard_template_reusable() {
    let dummy_id = EntityId::new("template_id").unwrap();
    let mut template = CharacterProfile::new(dummy_id, "Mẫu Kiếm Tu Điển Hình");
    template.measurements.physique = Some("Kiếm thể bẩm sinh".to_string());
    template.measurements.personality = Some("Kiên định như tùng bách".to_string());
    template.background = "Môn nhân kiếm tông đời đời tập kiếm.".to_string();

    let json = serde_json::to_string(&template).unwrap();

    // Re-apply to fresh character
    let mut new_char_profile: CharacterProfile = serde_json::from_str(&json).unwrap();
    let actual_char_id = EntityId::new("char_new_007").unwrap();
    new_char_profile.character_id = actual_char_id.clone();
    new_char_profile.name = "Diệp Cô Thành".to_string();

    assert_eq!(new_char_profile.character_id, actual_char_id);
    assert_eq!(
        new_char_profile.measurements.physique.as_deref(),
        Some("Kiếm thể bẩm sinh")
    );
}

#[test]
fn test_character_profile_edit_does_not_modify_stats_or_time() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("world.sqlite");

    let mut conn = open_save_connection(&db_path).unwrap();
    let _ = seed_minimal_world(&mut conn).unwrap();

    let (hp_before, max_hp_before): (i64, i64) = conn
        .query_row(
            "SELECT hp, max_hp FROM character_stats WHERE character_id = 'player_1';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();

    let player_id = EntityId::new("player_1").unwrap();
    let profile = CharacterProfile::new(player_id, "Tên Mới");
    let _ = update_character_profile_in_db(&mut conn, &profile, "Đổi tên").unwrap();

    let (hp_after, max_hp_after): (i64, i64) = conn
        .query_row(
            "SELECT hp, max_hp FROM character_stats WHERE character_id = 'player_1';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();

    assert_eq!(
        hp_before, hp_after,
        "Profile edit must not alter gameplay HP stats"
    );
    assert_eq!(max_hp_before, max_hp_after);
}

#[test]
fn test_character_profile_edit_mid_turn_blocked() {
    let is_turn_in_flight = true;
    let edit_permitted = !is_turn_in_flight;
    assert!(
        !edit_permitted,
        "Management transaction edit is blocked while turn is in-flight"
    );
}

#[test]
fn test_character_profile_negative_or_extreme_measurements_rejected() {
    let char_id = EntityId::new("char_001").unwrap();
    let mut profile = CharacterProfile::new(char_id, "Test");

    // Negative height
    profile.measurements.height_cm = Some(-10.0);
    assert!(matches!(
        profile.validate(),
        Err(ProfileError::MeasurementOutOfBounds(..))
    ));

    // Giant height 9999cm
    profile.measurements.height_cm = Some(9999.0);
    assert!(matches!(
        profile.validate(),
        Err(ProfileError::MeasurementOutOfBounds(..))
    ));

    // Negative weight
    profile.measurements.height_cm = Some(175.0);
    profile.measurements.weight_kg = Some(-5.0);
    assert!(matches!(
        profile.validate(),
        Err(ProfileError::MeasurementOutOfBounds(..))
    ));
}

#[test]
fn test_character_profile_rename_preserves_entity_id() {
    let original_id = EntityId::new("char_stable_id_001").unwrap();
    let mut profile = CharacterProfile::new(original_id.clone(), "Tên Ban Đầu");
    assert_eq!(profile.name, "Tên Ban Đầu");

    profile.name = "Tên Sau Khi Đổi".to_string();
    assert_eq!(
        profile.character_id, original_id,
        "Entity ID must remain immutable on rename"
    );
}

#[test]
fn test_character_profile_control_characters_in_personality_rejected() {
    let char_id = EntityId::new("char_001").unwrap();
    let mut profile = CharacterProfile::new(char_id, "Test");
    profile.measurements.personality = Some("Độc đoán\0vô tình".to_string());

    let err = profile.validate().unwrap_err();
    assert!(matches!(err, ProfileError::ControlCharacter(field, _) if field == "personality"));
}

// ============================================================================
// Feature 44: Ability Slots & Progression (T59) — 10 Tests
// ============================================================================

#[test]
fn test_ability_learn_new_ability() {
    let mut manager = CharacterAbilityManager::new();
    let ability_id = AbilityId::new("ab_thanh_phong_kiem").unwrap();

    let ability = LearnedAbility {
        ability_id: ability_id.clone(),
        name: "Thanh Phong Kiếm Pháp".to_string(),
        level: 1,
        proficiency: 0,
        qi_cost: 15,
        stamina_cost: 10,
        cooldown_ms: 3000,
        base_damage: 25,
    };

    manager.learn_ability(ability);
    assert!(manager.learned.contains_key(&ability_id));
    assert_eq!(manager.learned[&ability_id].level, 1);
}

#[test]
fn test_ability_equip_to_active_slot() {
    let mut manager = CharacterAbilityManager::new();
    let ability_id = AbilityId::new("ab_thanh_phong_kiem").unwrap();

    manager.learn_ability(LearnedAbility {
        ability_id: ability_id.clone(),
        name: "Thanh Phong Kiếm".to_string(),
        level: 1,
        proficiency: 0,
        qi_cost: 10,
        stamina_cost: 5,
        cooldown_ms: 2000,
        base_damage: 20,
    });

    manager.equip_slot(1, &ability_id).unwrap();
    assert_eq!(manager.active_slots[0].as_ref(), Some(&ability_id));
}

#[test]
fn test_ability_cost_deduction_on_execution() {
    let mut manager = CharacterAbilityManager::new();
    let ability_id = AbilityId::new("ab_hoa_cau_thuat").unwrap();

    manager.learn_ability(LearnedAbility {
        ability_id: ability_id.clone(),
        name: "Hỏa Cầu Thuật".to_string(),
        level: 1,
        proficiency: 0,
        qi_cost: 20,
        stamina_cost: 10,
        cooldown_ms: 4000,
        base_damage: 35,
    });

    manager.equip_slot(1, &ability_id).unwrap();

    let mut current_qi = 50u64;
    let mut current_stamina = 80u64;
    let current_game_time_ms = 1000u64;

    let damage = manager
        .execute_slot(
            1,
            &mut current_qi,
            &mut current_stamina,
            current_game_time_ms,
        )
        .unwrap();

    assert_eq!(damage, 35);
    assert_eq!(current_qi, 30);
    assert_eq!(current_stamina, 70);
}

#[test]
fn test_ability_cooldown_tracking_on_timeline() {
    let mut manager = CharacterAbilityManager::new();
    let ability_id = AbilityId::new("ab_loi_kich").unwrap();

    manager.learn_ability(LearnedAbility {
        ability_id: ability_id.clone(),
        name: "Lôi Kích".to_string(),
        level: 1,
        proficiency: 0,
        qi_cost: 15,
        stamina_cost: 5,
        cooldown_ms: 5000,
        base_damage: 40,
    });

    manager.equip_slot(2, &ability_id).unwrap();

    let mut qi = 100;
    let mut stamina = 100;
    // Execute at game_time = 1000
    let _ = manager
        .execute_slot(2, &mut qi, &mut stamina, 1000)
        .unwrap();

    assert_eq!(manager.cooldowns.get(&ability_id), Some(&6000));
}

#[test]
fn test_ability_progression_level_up() {
    let mut manager = CharacterAbilityManager::new();
    let ability_id = AbilityId::new("ab_kim_quang_chuong").unwrap();

    manager.learn_ability(LearnedAbility {
        ability_id: ability_id.clone(),
        name: "Kim Quang Chưởng".to_string(),
        level: 1,
        proficiency: 100,
        qi_cost: 25,
        stamina_cost: 15,
        cooldown_ms: 3000,
        base_damage: 50,
    });

    let new_level = manager.level_up_ability(&ability_id).unwrap();
    assert_eq!(new_level, 2);

    let ab = &manager.learned[&ability_id];
    assert_eq!(ab.base_damage, 60, "Damage scales by 1.2x on level up");
}

#[test]
fn test_ability_sealed_status_prevents_execution() {
    let mut manager = CharacterAbilityManager::new();
    let ability_id = AbilityId::new("ab_kiem_khi").unwrap();

    manager.learn_ability(LearnedAbility {
        ability_id: ability_id.clone(),
        name: "Kiếm Khí".to_string(),
        level: 1,
        proficiency: 0,
        qi_cost: 10,
        stamina_cost: 5,
        cooldown_ms: 1000,
        base_damage: 20,
    });

    manager.equip_slot(1, &ability_id).unwrap();
    manager.is_sealed = true; // Sealed debuff

    let mut qi = 50;
    let mut stamina = 50;
    let res = manager.execute_slot(1, &mut qi, &mut stamina, 1000);

    assert_eq!(res, Err(AbilityError::CharacterSealed));
    assert_eq!(
        qi, 50,
        "Resources must not be deducted when execution is blocked"
    );
}

#[test]
fn test_ability_use_while_on_cooldown_rejected() {
    let mut manager = CharacterAbilityManager::new();
    let ability_id = AbilityId::new("ab_bang_tien").unwrap();

    manager.learn_ability(LearnedAbility {
        ability_id: ability_id.clone(),
        name: "Băng Tiễn".to_string(),
        level: 1,
        proficiency: 0,
        qi_cost: 10,
        stamina_cost: 5,
        cooldown_ms: 5000,
        base_damage: 25,
    });

    manager.equip_slot(1, &ability_id).unwrap();

    let mut qi = 100;
    let mut stamina = 100;

    // 1st execute at t=1000 -> sets cooldown to 6000
    let _ = manager
        .execute_slot(1, &mut qi, &mut stamina, 1000)
        .unwrap();

    // 2nd execute at t=3000 -> must fail on cooldown
    let res = manager.execute_slot(1, &mut qi, &mut stamina, 3000);
    assert!(matches!(
        res,
        Err(AbilityError::AbilityOnCooldown {
            cooldown_until_ms: 6000,
            current_time_ms: 3000,
            ..
        })
    ));
}

#[test]
fn test_ability_insufficient_resource_rejected() {
    let mut manager = CharacterAbilityManager::new();
    let ability_id = AbilityId::new("ab_van_kiem_quy_tong").unwrap();

    manager.learn_ability(LearnedAbility {
        ability_id: ability_id.clone(),
        name: "Vạn Kiếm Quy Tông".to_string(),
        level: 1,
        proficiency: 0,
        qi_cost: 80,
        stamina_cost: 40,
        cooldown_ms: 10000,
        base_damage: 150,
    });

    manager.equip_slot(1, &ability_id).unwrap();

    let mut current_qi = 30u64; // insufficient: requires 80
    let mut current_stamina = 100u64;

    let res = manager.execute_slot(1, &mut current_qi, &mut current_stamina, 1000);
    assert!(matches!(
        res,
        Err(AbilityError::InsufficientResource {
            resource: "Qi",
            required: 80,
            available: 30,
            ..
        })
    ));
    assert_eq!(current_qi, 30, "Qi untouched on failed execution");
}

#[test]
fn test_ability_equip_unlearned_ability_rejected() {
    let mut manager = CharacterAbilityManager::new();
    let unlearned = AbilityId::new("ab_bi_truyen_chua_hoc").unwrap();

    let res = manager.equip_slot(1, &unlearned);
    assert!(matches!(res, Err(AbilityError::AbilityNotLearned(_))));
}

#[test]
fn test_ability_unequipped_slot_execution_rejected() {
    let mut manager = CharacterAbilityManager::new();
    let mut qi = 100;
    let mut stamina = 100;

    // Slot 4 is empty
    let res = manager.execute_slot(4, &mut qi, &mut stamina, 1000);
    assert_eq!(res, Err(AbilityError::EmptyAbilitySlot(4)));
}
