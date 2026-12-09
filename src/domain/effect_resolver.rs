//! Resolver tất định cho việc **gán hiệu ứng trạng thái** (`ActionIntent::ApplyEffect`).
//!
//! Trước module này, `EffectAtom::ApplyEffect` là atom **không có nguồn sinh**: không
//! resolver nào tạo ra nó, `turn_commit::apply_patch` bỏ qua nó, nên model khai báo trạng
//! thái (`trúng độc`, `trọng thương`, `cổ độc 12 giờ`…) sẽ bị verifier loại vì multiset
//! canonical (0) khác proposed (1). Module này là **nguồn sinh** đó.
//!
//! Bất biến:
//! - `effect_id` do Rust cấp (`{node}__{effect_def_id}`), model không tự đặt ID.
//! - Tag do model khai báo được chuẩn hoá qua [`StatusConditionTag::parse`]: tag chuẩn
//!   (`injured`, `poisoned`, …) nhận nhãn tiếng Việt cố định, tag lạ thành `Custom`.
//! - Thời gian bắt đầu do resolver ấn định từ `world.game_time_ms`, không lấy từ model.
//! - Đích phải tồn tại trong snapshot; người chơi đã chết thì không bị gán thêm hiệu ứng.

use crate::domain::action::{ActionResult, ActionStatus};
use crate::domain::character::StatusConditionTag;
use crate::domain::errors::DomainError;
use crate::domain::ids::{EntityId, PlanNodeId, RequestId, Revision, validate_control_field};
use crate::domain::outcome::{
    CanonicalPatch, CanonicalReceipt, EffectAtom, EffectCause, ResolvedEffect,
};
use crate::domain::world::WorldSnapshot;

/// Phiên bản luật của resolver này, ghi vào `CanonicalReceipt`.
pub const EFFECT_RULES_VERSION: &str = "rules_effect_v1";

/// Thời gian tồn tại mặc định khi model không nêu `expires_in_ms`: 1 giờ trong thế giới.
pub const DEFAULT_EFFECT_DURATION_MS: u64 = 3_600_000;

/// Mã hiệu ứng tối đa (bảo vệ `effect_id` khỏi chuỗi rác).
pub const MAX_EFFECT_DEF_ID_LEN: usize = 64;

/// Mã hiệu ứng tối đa (bảo vệ `effect_id` khỏi chuỗi rác).
pub const MAX_EFFECT_TAGS: usize = 8;

/// Gán hiệu ứng trạng thái `effect_def_id` (kèm `tags`) lên `target`.
#[allow(clippy::too_many_arguments)]
pub fn resolve_apply_effect(
    world: &WorldSnapshot,
    target: &EntityId,
    effect_def_id: &str,
    tags: &[String],
    expires_in_ms: Option<u64>,
    node_id: PlanNodeId,
    request_id: &RequestId,
    base_revision: Revision,
) -> Result<(CanonicalReceipt, CanonicalPatch), DomainError> {
    validate_control_field("effect_def_id", effect_def_id)?;
    let effect_def_id = effect_def_id.trim();
    if effect_def_id.is_empty() {
        return Err(DomainError::ActionBlocked {
            reason: "Hiệu ứng không có mã định danh".to_string(),
        });
    }
    if effect_def_id.chars().count() > MAX_EFFECT_DEF_ID_LEN {
        return Err(DomainError::ActionBlocked {
            reason: format!("Mã hiệu ứng dài quá {MAX_EFFECT_DEF_ID_LEN} ký tự"),
        });
    }
    if tags.len() > MAX_EFFECT_TAGS {
        return Err(DomainError::ActionBlocked {
            reason: format!("Một hiệu ứng chỉ được có tối đa {MAX_EFFECT_TAGS} tag"),
        });
    }

    let character = world
        .get_character(target)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Không tìm thấy nhân vật '{}' để gán hiệu ứng", target),
        })?;
    if character.actual_life_state == crate::domain::character::ActualLifeState::Dead {
        return Err(DomainError::ActionBlocked {
            reason: format!("Nhân vật '{}' đã chết, không gán thêm hiệu ứng", target),
        });
    }

    let mut parsed: std::collections::BTreeSet<StatusConditionTag> =
        std::collections::BTreeSet::new();
    for raw in tags {
        validate_control_field("effect_tag", raw)?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(DomainError::ActionBlocked {
                reason: "Tag trạng thái không được rỗng".to_string(),
            });
        }
        match StatusConditionTag::parse(trimmed) {
            Some(tag) if tag.is_wire_safe() => {
                parsed.insert(tag);
            }
            _ => {
                return Err(DomainError::ActionBlocked {
                    reason: format!("Tag trạng thái '{trimmed}' không hợp lệ"),
                });
            }
        }
    }

    let duration = expires_in_ms.unwrap_or(DEFAULT_EFFECT_DURATION_MS);
    if duration == 0 {
        return Err(DomainError::ActionBlocked {
            reason: "Hiệu ứng tạm thời phải tồn tại ít nhất 1ms".to_string(),
        });
    }
    let expires_at_ms =
        world
            .game_time_ms
            .checked_add(duration)
            .ok_or_else(|| DomainError::ActionBlocked {
                reason: "Thời điểm hết hạn hiệu ứng vượt giới hạn".to_string(),
            })?;

    let atom = EffectAtom::ApplyEffect {
        target: target.clone(),
        effect_def_id: effect_def_id.to_string(),
        tags: parsed,
        expires_at_ms,
    };
    let effect = ResolvedEffect {
        cause: EffectCause::PlanNode(node_id),
        ordinal: 0,
        atom,
    };

    let new_revision = base_revision.checked_next()?;
    let receipt = CanonicalReceipt {
        request_id: request_id.clone(),
        base_revision,
        new_revision,
        elapsed_game_ms: 0,
        action_result: ActionResult {
            status: ActionStatus::Success,
            summary: format!("Áp hiệu ứng '{effect_def_id}' lên {}", target),
        },
        effects: vec![effect.clone()],
        locked_plan_hash: None,
        rules_version: EFFECT_RULES_VERSION.to_string(),
    };
    receipt.validate()?;
    let patch = CanonicalPatch {
        effects: vec![effect],
        elapsed_game_ms: 0,
        system_blocks: Vec::new(),
    };
    Ok((receipt, patch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::character::{
        ActualLifeState, Character, CharacterRole, CharacterStats, CultivationStage,
    };
    use crate::domain::ids::LocationId;
    use crate::domain::world::WorldSnapshot;
    use std::collections::BTreeMap;

    fn character(id: &str) -> Character {
        Character {
            id: EntityId::new(id).unwrap(),
            name: id.to_string(),
            role: CharacterRole::Player,
            age_at_creation: Some(18),
            birth_game_time_ms: None,
            actual_life_state: ActualLifeState::Alive,
            location_id: LocationId::new("loc_1").unwrap(),
            level: 1,
            cultivation: CultivationStage {
                realm_id: "luyen_khi".to_string(),
                realm_name: "Luyện Khí".to_string(),
                stage: 1,
            },
            stats: CharacterStats {
                hp: 37,
                max_hp: 37,
                qi: 14,
                max_qi: 14,
                stamina: 21,
                max_stamina: 21,
                attack: 6,
                defense: 3,
                accuracy: 20,
                evasion: 6,
                cultivation_progress: 0,
                strength: 10,
                agility: 10,
                vitality: 10,
                energy: 10,
                unspent_points: 0,
            },
            status_effects: BTreeMap::new(),
            is_heaven_enemy: false,
        }
    }

    fn world() -> WorldSnapshot {
        let mut characters = BTreeMap::new();
        let player = character("player");
        characters.insert(player.id.clone(), player);
        WorldSnapshot {
            save_id: crate::domain::ids::SaveId::new("save_test").unwrap(),
            revision: Revision::new(1),
            requested_revision: Revision::new(1),
            turn_counter: 0,
            game_time_ms: 1_000,
            world_seed: 7,
            player_character_id: EntityId::new("player").unwrap(),
            characters,
            locations: BTreeMap::new(),
            edges: Vec::new(),
            documents: BTreeMap::new(),
            inventory: BTreeMap::new(),
            wallet: BTreeMap::new(),
            relationships: Vec::new(),
            quests: Vec::new(),
        }
    }

    fn ctx() -> (PlanNodeId, RequestId, Revision) {
        (
            PlanNodeId::new("n1").unwrap(),
            RequestId::new("req1").unwrap(),
            Revision::new(1),
        )
    }

    #[test]
    fn applies_effect_with_tags_and_default_duration() {
        let world = world();
        let target = EntityId::new("player").unwrap();
        let (node, req, rev) = ctx();
        let (receipt, patch) = resolve_apply_effect(
            &world,
            &target,
            "poison_venom",
            &["poisoned".to_string(), "cổ độc".to_string()],
            None,
            node,
            &req,
            rev,
        )
        .expect("phải áp được hiệu ứng");

        assert_eq!(receipt.effects.len(), 1);
        assert_eq!(patch.effects.len(), 1);
        let EffectAtom::ApplyEffect {
            tags,
            expires_at_ms,
            effect_def_id,
            ..
        } = &patch.effects[0].atom
        else {
            panic!("phải là ApplyEffect");
        };
        assert_eq!(effect_def_id, "poison_venom");
        assert_eq!(*expires_at_ms, 1_000 + DEFAULT_EFFECT_DURATION_MS);
        assert!(tags.contains(&StatusConditionTag::Poisoned));
        assert!(tags.contains(&StatusConditionTag::Custom("cổ độc".to_string())));
    }

    #[test]
    fn custom_duration_is_used_verbatim() {
        let world = world();
        let target = EntityId::new("player").unwrap();
        let (node, req, rev) = ctx();
        let (_, patch) = resolve_apply_effect(
            &world,
            &target,
            "curse",
            &[],
            Some(43_200_000),
            node,
            &req,
            rev,
        )
        .expect("phải áp được hiệu ứng");
        let EffectAtom::ApplyEffect { expires_at_ms, .. } = &patch.effects[0].atom else {
            panic!("phải là ApplyEffect");
        };
        assert_eq!(*expires_at_ms, 1_000 + 43_200_000);
    }

    #[test]
    fn unknown_target_is_blocked() {
        let world = world();
        let (node, req, rev) = ctx();
        let err = resolve_apply_effect(
            &world,
            &EntityId::new("ghost").unwrap(),
            "poison",
            &[],
            None,
            node,
            &req,
            rev,
        )
        .expect_err("đích không tồn tại phải bị chặn");
        assert_eq!(err.code(), crate::domain::errors::ErrorCode::ActionBlocked);
    }

    #[test]
    fn blank_effect_def_and_blank_tag_are_blocked() {
        let world = world();
        let target = EntityId::new("player").unwrap();
        let (node, req, rev) = ctx();
        for (def, tags) in [
            ("   ", Vec::<String>::new()),
            ("poison", vec!["   ".to_string()]),
        ] {
            let err =
                resolve_apply_effect(&world, &target, def, &tags, None, node.clone(), &req, rev)
                    .expect_err("mã/tag rỗng phải bị chặn");
            assert_eq!(err.code(), crate::domain::errors::ErrorCode::ActionBlocked);
        }
    }

    #[test]
    fn dead_target_is_blocked() {
        let mut world = world();
        if let Some(player) = world.characters.get_mut(&EntityId::new("player").unwrap()) {
            player.actual_life_state = ActualLifeState::Dead;
        }
        let target = EntityId::new("player").unwrap();
        let (node, req, rev) = ctx();
        let err = resolve_apply_effect(&world, &target, "poison", &[], None, node, &req, rev)
            .expect_err("nhân vật đã chết phải bị chặn");
        assert_eq!(err.code(), crate::domain::errors::ErrorCode::ActionBlocked);
    }
}
