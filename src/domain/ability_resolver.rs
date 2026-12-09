//! Resolver tất định cho `ActionIntent::UseAbility` — thi triển một pháp môn đã học.
//!
//! Trước module này, `use_ability` chỉ có mã dây và câu lệnh trong prompt: model khai báo
//! thì node rơi vào nhánh `_ => NodeExecution::empty`, **không trừ linh khí, không chặn
//! cảnh giới**. Người chơi "dùng phi kiếm" ở Luyện Khí tầng 1 vẫn thấy lượt thành công.
//!
//! Module này là **nguồn sinh** duy nhất cho chi phí thi triển, và là nơi áp luật cảnh
//! giới đã chốt với người dùng: kẻ thù thiên đạo bị khoá ở **Luyện Khí** nên không dùng
//! được pháp môn từ **Trúc Cơ** trở lên, dù cấp (và thể lực/linh khí) cao tới đâu.
//!
//! Bất biến:
//! - Resolver **thuần logic**, không I/O: nó nhận một [`AbilityUseInput`] đã đọc sẵn từ
//!   bản lưu (tầng `storage` chuyển `AbilityRow` sang), nên `domain` không phụ thuộc `storage`.
//! - Chi phí linh khí đi qua [`attributes::effective_qi_cost`] (Năng lượng càng cao càng
//!   giữ phi kiếm lâu), chi phí thể lực dùng nguyên con số gốc.
//! - Mọi thay đổi chỉ số đi qua `CharacterStats::apply_bounded_delta`, không tự trừ tay.
//! - Chi phí được phát ra **thành `StatDelta` trong cả receipt lẫn patch**, giống mọi
//!   resolver khác: model thấy đúng con số trong `state_updates` mẫu nên phản ánh được
//!   vào lời kể, và writer ghi thẳng từ patch.

use crate::domain::abilities::{AbilityDefinition, required_label};
use crate::domain::action::{ActionResult, ActionStatus};
use crate::domain::attributes;
use crate::domain::character::{ActualLifeState, StatKind, StatusConditionTag};
use crate::domain::errors::DomainError;
use crate::domain::ids::{
    AbilityId, EntityId, PlanNodeId, RequestId, Revision, validate_control_field,
};
use crate::domain::outcome::{
    CanonicalPatch, CanonicalReceipt, EffectAtom, EffectCause, ResolvedEffect,
};
use crate::domain::realm_table;
use crate::domain::world::WorldSnapshot;

/// Phiên bản luật thi triển pháp môn, ghi vào `CanonicalReceipt`.
pub const ABILITY_RULES_VERSION: &str = "rules_ability_v1";

/// Độ dài tối đa của mã pháp môn (bảo vệ khỏi chuỗi rác).
pub const MAX_ABILITY_ID_LEN: usize = 64;

/// Mã trạng thái năng lực "đã học, dùng được" (`AbilitySlotState::Learned`).
pub const STATE_LEARNED: &str = "learned";
/// Mã trạng thái năng lực "bị phong ấn".
pub const STATE_SEALED: &str = "sealed";

/// Dữ liệu tối thiểu của một pháp môn để resolver quyết định được.
///
/// Đây là **ranh giới tầng**: `domain` không biết `AbilityRow` của `storage`, nên nơi gọi
/// chuyển sang cấu trúc này. Không chứa dữ liệu do model đặt — mọi trường đọc từ bản lưu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbilityUseInput<'a> {
    pub ability_id: &'a str,
    pub name: &'a str,
    /// Mã trạng thái ổn định (`learned`, `sealed`, `available`, …).
    pub state: &'a str,
    /// Mã cảnh giới tối thiểu (`None` = mọi cảnh giới).
    pub requires_realm: Option<&'a str>,
    /// Cấp tối thiểu để dùng.
    pub requires_level: u32,
    /// Chi phí linh khí gốc (trước khi trừ theo Năng lượng).
    pub cost_qi: u64,
    /// Chi phí thể lực gốc.
    pub cost_stamina: u64,
    /// Thời điểm hết hồi chiêu đã ghi trong bản lưu (0 = chưa hồi chiêu lần nào).
    pub cooldown_until_ms: u64,
}

/// Thi triển pháp môn `ability` của `actor`, trừ linh khí + thể lực.
///
/// Trả `Err(DomainError::ActionBlocked)` cho mọi tình huống **bất khả trong trạng thái
/// hiện tại** (chưa học, đang phong ấn, đang hồi chiêu, thiếu cảnh giới, thiếu tài
/// nguyên) — lớp gọi biến lỗi này thành `NodeFailure::Skippable` nên lượt vẫn kể tiếp
/// được thay vì huỷ cả lượt truyện.
pub fn resolve_use_ability(
    world: &WorldSnapshot,
    actor: &EntityId,
    ability: &AbilityUseInput<'_>,
    target_ids: &[EntityId],
    node_id: PlanNodeId,
    request_id: &RequestId,
    base_revision: Revision,
) -> Result<(CanonicalReceipt, CanonicalPatch), DomainError> {
    validate_control_field("ability_id", ability.ability_id)?;
    let ability_id = ability.ability_id.trim();
    if ability_id.is_empty() {
        return Err(DomainError::ActionBlocked {
            reason: "Pháp môn không có mã định danh".to_string(),
        });
    }
    if ability_id.chars().count() > MAX_ABILITY_ID_LEN {
        return Err(DomainError::ActionBlocked {
            reason: format!("Mã pháp môn dài quá {MAX_ABILITY_ID_LEN} ký tự"),
        });
    }
    let display_name = if ability.name.trim().is_empty() {
        ability_id
    } else {
        ability.name.trim()
    };

    let who = world
        .get_character(actor)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Không tìm thấy nhân vật '{actor}' để thi triển pháp môn"),
        })?;
    if who.actual_life_state != ActualLifeState::Alive {
        return Err(DomainError::ActionBlocked {
            reason: format!("'{display_name}' không dùng được: nhân vật đã chết"),
        });
    }
    if who.has_active_tag_at(&StatusConditionTag::Sealed, world.game_time_ms) {
        return Err(DomainError::ActionBlocked {
            reason: format!("Tu vi bị phong ấn, không thi triển được {display_name}"),
        });
    }

    match ability.state {
        STATE_LEARNED => {}
        STATE_SEALED => {
            return Err(DomainError::ActionBlocked {
                reason: format!("Pháp môn '{display_name}' đang bị phong ấn, không thi triển được"),
            });
        }
        other => {
            return Err(DomainError::ActionBlocked {
                reason: format!(
                    "Chưa học pháp môn '{display_name}' (trạng thái hiện tại: {other})"
                ),
            });
        }
    }

    if ability.cooldown_until_ms > world.game_time_ms {
        return Err(DomainError::ActionBlocked {
            reason: format!("Pháp môn '{display_name}' còn đang hồi chiêu"),
        });
    }

    // Luật cảnh giới: dựng lại `AbilityDefinition` từ dữ liệu bản lưu để dùng đúng một
    // phép so sánh với mọi nơi khác (không viết lại công thức ở đây).
    let definition = AbilityDefinition {
        ability_id: AbilityId::new(ability_id)?,
        name: display_name.to_string(),
        level: 1,
        proficiency: 0,
        qi_cost: ability.cost_qi,
        stamina_cost: ability.cost_stamina,
        cooldown_ms: 0,
        base_damage: 0,
        requires_realm: ability.requires_realm.map(str::to_string),
        requires_level: ability.requires_level.max(1),
    };
    let stage = who.cultivation.stage.max(1);
    let realm_at = realm_table::realm_at(stage, who.is_heaven_enemy);
    if !definition.meets_requirement(stage, realm_at.index) {
        let mut reason = format!(
            "Chưa đủ cảnh giới để dùng '{display_name}': cần {}, hiện tại {}",
            required_label(&definition),
            realm_table::label(stage, who.is_heaven_enemy)
        );
        if who.is_heaven_enemy {
            reason.push_str(
                " — kẻ thù thiên đạo bị khoá ở Luyện Khí nên không thi triển được pháp môn \
                 từ Trúc Cơ trở lên",
            );
        }
        return Err(DomainError::ActionBlocked { reason });
    }

    // Đích (nếu có) phải tồn tại trong snapshot; chưa có sát thương pháp môn ở milestone
    // này nên chỉ kiểm tra sự tồn tại, không đụng tới sinh lực.
    for target in target_ids {
        if world.get_character(target).is_none() {
            return Err(DomainError::ActionBlocked {
                reason: format!("Không tìm thấy mục tiêu '{target}' cho pháp môn {display_name}"),
            });
        }
    }

    let qi_cost = if ability.cost_qi == 0 {
        0
    } else {
        attributes::effective_qi_cost(ability.cost_qi, who.stats.energy)
    };
    let stamina_cost = ability.cost_stamina;
    if who.stats.qi < qi_cost {
        return Err(DomainError::ActionBlocked {
            reason: format!(
                "Không đủ linh khí để dùng '{display_name}': cần {qi_cost}, đang có {}",
                who.stats.qi
            ),
        });
    }
    if who.stats.stamina < stamina_cost {
        return Err(DomainError::ActionBlocked {
            reason: format!(
                "Không đủ thể lực để dùng '{display_name}': cần {stamina_cost}, đang có {}",
                who.stats.stamina
            ),
        });
    }

    // Trừ tài nguyên qua `apply_bounded_delta`: đủ tài nguyên nên `applied == requested`
    // và `clamp_reason == None` (hợp lệ theo `ResolvedStatDelta::validate`).
    let mut stats = who.stats.clone();
    let mut effects: Vec<ResolvedEffect> = Vec::new();
    for (kind, amount) in [(StatKind::Qi, qi_cost), (StatKind::Stamina, stamina_cost)] {
        if amount == 0 {
            continue;
        }
        let requested = -i64::try_from(amount).map_err(|_| DomainError::ArithmeticOverflow {
            context: "ability_cost",
        })?;
        let delta = stats.apply_bounded_delta(actor.clone(), kind, requested)?;
        let ordinal = u32::try_from(effects.len()).unwrap_or(u32::MAX);
        effects.push(ResolvedEffect {
            cause: EffectCause::PlanNode(node_id.clone()),
            ordinal,
            atom: EffectAtom::StatDelta(delta),
        });
    }

    let summary = if effects.is_empty() {
        format!("Thi triển '{display_name}'")
    } else {
        format!("Thi triển '{display_name}' — tiêu hao {qi_cost} linh khí, {stamina_cost} thể lực")
    };

    let new_revision = base_revision.checked_next()?;
    let receipt = CanonicalReceipt {
        request_id: request_id.clone(),
        base_revision,
        new_revision,
        elapsed_game_ms: 0,
        action_result: ActionResult {
            status: ActionStatus::Success,
            summary,
        },
        effects: effects.clone(),
        locked_plan_hash: None,
        rules_version: ABILITY_RULES_VERSION.to_string(),
    };
    receipt.validate()?;
    let patch = CanonicalPatch {
        effects,
        elapsed_game_ms: 0,
        system_blocks: Vec::new(),
    };
    Ok((receipt, patch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::character::{Character, CharacterRole, CharacterStats};
    use crate::domain::ids::{LocationId, SaveId};
    use crate::domain::world::Location;
    use std::collections::BTreeMap;

    /// Pháp môn nhập môn: không yêu cầu cảnh giới, tốn 5 linh khí + 10 thể lực.
    fn starter<'a>() -> AbilityUseInput<'a> {
        AbilityUseInput {
            ability_id: "ability_dan_khi_quyet",
            name: "Dẫn Khí Quyết",
            state: STATE_LEARNED,
            requires_realm: None,
            requires_level: 1,
            cost_qi: 5,
            cost_stamina: 10,
            cooldown_until_ms: 0,
        }
    }

    /// Pháp môn Trúc Cơ (cấp 41) — kẻ thù thiên đạo không được dùng.
    fn truc_co<'a>() -> AbilityUseInput<'a> {
        AbilityUseInput {
            requires_realm: Some("foundation_establishment"),
            requires_level: 41,
            ..starter()
        }
    }

    fn character(stage: u32, heaven_enemy: bool) -> Character {
        // Bất biến `level == cultivation.stage` (xem `Character::validate`).
        let realm = realm_table::realm_at(stage, heaven_enemy);
        Character {
            id: EntityId::new("player_1").unwrap(),
            name: "Hàn Lập".to_string(),
            role: CharacterRole::Player,
            age_at_creation: Some(16),
            birth_game_time_ms: Some(0),
            actual_life_state: ActualLifeState::Alive,
            location_id: LocationId::new("loc_a").unwrap(),
            level: stage,
            cultivation: crate::domain::character::CultivationStage {
                realm_id: realm.id().to_string(),
                realm_name: realm.name().to_string(),
                stage,
            },
            stats: stats(),
            status_effects: BTreeMap::new(),
            is_heaven_enemy: heaven_enemy,
        }
    }

    fn stats() -> CharacterStats {
        let d = attributes::derive(attributes::Attributes::new(10, 10, 10, 10), 1);
        CharacterStats {
            hp: d.max_hp,
            max_hp: d.max_hp,
            qi: d.max_qi,
            max_qi: d.max_qi,
            stamina: d.max_stamina,
            max_stamina: d.max_stamina,
            attack: d.attack,
            defense: d.defense,
            accuracy: d.accuracy,
            evasion: d.evasion,
            cultivation_progress: 0,
            strength: 10,
            agility: 10,
            vitality: 10,
            energy: 10,
            unspent_points: 0,
        }
    }

    fn world(stage: u32, heaven_enemy: bool) -> WorldSnapshot {
        let player = character(stage, heaven_enemy);
        let loc = player.location_id.clone();
        let mut characters = BTreeMap::new();
        characters.insert(player.id.clone(), player.clone());
        let mut locations = BTreeMap::new();
        locations.insert(
            loc.clone(),
            Location {
                id: loc,
                name: "Thanh Phong Trấn".to_string(),
                description: String::new(),
                danger_level: 0,
            },
        );
        WorldSnapshot {
            save_id: SaveId::new("save_ability").unwrap(),
            revision: Revision::new(1),
            requested_revision: Revision::new(1),
            turn_counter: 0,
            game_time_ms: 1_000,
            world_seed: 0,
            player_character_id: player.id,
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

    fn cast(
        w: &WorldSnapshot,
        ability: &AbilityUseInput<'_>,
    ) -> Result<(CanonicalReceipt, CanonicalPatch), DomainError> {
        resolve_use_ability(
            w,
            &EntityId::new("player_1").unwrap(),
            ability,
            &[],
            PlanNodeId::new("node_1").unwrap(),
            &RequestId::new("req_1").unwrap(),
            Revision::new(1),
        )
    }

    fn blocked(err: DomainError) -> String {
        match err {
            DomainError::ActionBlocked { reason } => reason,
            other => panic!("phải là ActionBlocked, nhận {other:?}"),
        }
    }

    /// Chi phí linh khí đi qua `effective_qi_cost` (Năng lượng 10 → `5×200/210 = 4`).
    #[test]
    fn costs_are_emitted_as_stat_deltas_in_both_receipt_and_patch() {
        let w = world(1, false);
        let (receipt, patch) = cast(&w, &starter()).expect("phải thi triển được");
        assert_eq!(receipt.effects.len(), 2);
        assert_eq!(patch.effects, receipt.effects);
        assert_eq!(receipt.action_result.status, ActionStatus::Success);
        assert_eq!(receipt.effects[0].ordinal, 0);
        assert_eq!(receipt.effects[1].ordinal, 1);
        let EffectAtom::StatDelta(qi) = &receipt.effects[0].atom else {
            panic!("hiệu lực 0 phải là StatDelta");
        };
        let EffectAtom::StatDelta(stamina) = &receipt.effects[1].atom else {
            panic!("hiệu lực 1 phải là StatDelta");
        };
        assert_eq!(qi.stat, StatKind::Qi.as_str());
        assert_eq!(qi.requested_delta, -4);
        assert_eq!(qi.clamp_reason, None);
        assert_eq!(stamina.stat, StatKind::Stamina.as_str());
        assert_eq!(stamina.requested_delta, -10);
        assert_eq!(stamina.clamp_reason, None);
        // Hồi quy: chi phí phải hợp lệ theo `ResolvedStatDelta::validate`.
        for effect in &receipt.effects {
            let EffectAtom::StatDelta(d) = &effect.atom else {
                continue;
            };
            d.validate().expect("delta chi phí phải hợp lệ");
        }
    }

    #[test]
    fn free_ability_emits_no_effect_and_still_succeeds() {
        let w = world(1, false);
        let free = AbilityUseInput {
            cost_qi: 0,
            cost_stamina: 0,
            ..starter()
        };
        let (receipt, _) = cast(&w, &free).expect("pháp môn miễn phí phải chạy");
        assert!(receipt.effects.is_empty());
        assert_eq!(receipt.action_result.summary, "Thi triển 'Dẫn Khí Quyết'");
    }

    #[test]
    fn insufficient_qi_is_blocked_with_the_missing_number() {
        let mut w = world(1, false);
        w.characters
            .get_mut(&EntityId::new("player_1").unwrap())
            .unwrap()
            .stats
            .qi = 3;
        let reason = blocked(cast(&w, &starter()).unwrap_err());
        assert!(reason.contains("Không đủ linh khí"), "nhận: {reason}");
        assert!(reason.contains("cần 4"), "nhận: {reason}");
    }

    #[test]
    fn insufficient_stamina_is_blocked() {
        let mut w = world(1, false);
        w.characters
            .get_mut(&EntityId::new("player_1").unwrap())
            .unwrap()
            .stats
            .stamina = 9;
        let reason = blocked(cast(&w, &starter()).unwrap_err());
        assert!(reason.contains("Không đủ thể lực"), "nhận: {reason}");
    }

    /// Lõi của yêu cầu S4: kẻ thù thiên đạo khoá ở Luyện Khí, cấp 10 000 vẫn bị chặn.
    #[test]
    fn heaven_enemy_at_huge_level_cannot_cast_a_truc_co_ability() {
        let w = world(10_000, true);
        let reason = blocked(cast(&w, &truc_co()).unwrap_err());
        assert!(reason.contains("Chưa đủ cảnh giới"), "nhận: {reason}");
        assert!(reason.contains("Trúc Cơ"), "nhận: {reason}");
        assert!(reason.contains("kẻ thù thiên đạo"), "nhận: {reason}");
        // Nhưng pháp môn Luyện Khí vẫn dùng được bình thường.
        cast(&w, &starter()).expect("Luyện Khí tầng 10000 vẫn dùng được pháp môn nhập môn");
    }

    #[test]
    fn mortal_at_the_same_level_does_cast_it() {
        // Cùng cấp 41 nhưng không phải kẻ thù thiên đạo → Trúc Cơ tầng 1, đủ điều kiện.
        cast(&world(41, false), &truc_co()).expect("Trúc Cơ phải dùng được pháp môn Trúc Cơ");
    }

    /// Cấp 40 vẫn là Luyện Khí tầng 10 → chưa đủ cấp 41 dù không phải kẻ thù thiên đạo.
    #[test]
    fn mortal_at_level_40_is_blocked_by_the_level_requirement() {
        let reason = blocked(cast(&world(40, false), &truc_co()).unwrap_err());
        assert!(reason.contains("Chưa đủ cảnh giới"), "nhận: {reason}");
        // Không phải kẻ thù thiên đạo thì không được nhắc tới luật khoá Luyện Khí.
        assert!(!reason.contains("kẻ thù thiên đạo"), "nhận: {reason}");
    }

    #[test]
    fn sealed_or_unlearned_ability_is_blocked() {
        let w = world(1, false);
        let sealed = AbilityUseInput {
            state: STATE_SEALED,
            ..starter()
        };
        assert!(blocked(cast(&w, &sealed).unwrap_err()).contains("bị phong ấn"));
        let pending = AbilityUseInput {
            state: "pending",
            ..starter()
        };
        assert!(blocked(cast(&w, &pending).unwrap_err()).contains("Chưa học"));
    }

    #[test]
    fn cooldown_in_the_future_blocks_the_cast() {
        let w = world(1, false);
        let cooling = AbilityUseInput {
            cooldown_until_ms: 1_001,
            ..starter()
        };
        assert!(blocked(cast(&w, &cooling).unwrap_err()).contains("hồi chiêu"));
    }

    #[test]
    fn unknown_target_is_blocked() {
        let w = world(1, false);
        let err = resolve_use_ability(
            &w,
            &EntityId::new("player_1").unwrap(),
            &starter(),
            &[EntityId::new("npc_khong_ton_tai").unwrap()],
            PlanNodeId::new("node_1").unwrap(),
            &RequestId::new("req_1").unwrap(),
            Revision::new(1),
        )
        .unwrap_err();
        assert!(blocked(err).contains("Không tìm thấy mục tiêu"));
    }
}
