use crate::domain::action::{ActionResult, ActionStatus};
use crate::domain::character::{ActualLifeState, StatusConditionTag};
use crate::domain::errors::DomainError;
use crate::domain::ids::{EntityId, LocationId, PlanNodeId, RequestId, Revision};
use crate::domain::outcome::{
    CanonicalPatch, CanonicalReceipt, EffectAtom, EffectCause, ResolvedEffect,
};
use crate::domain::world::WorldSnapshot;

/// Resolves a movement action on pure domain rules.
/// Verifies actor existence, life state, status conditions, destination validity, and edge availability.
/// Returns the canonical receipt and patch on success, or DomainError::ActionBlocked if blocked.
pub fn resolve_move(
    world: &WorldSnapshot,
    actor_id: &EntityId,
    to_location: &LocationId,
    node_id: PlanNodeId,
    request_id: &RequestId,
    base_revision: Revision,
    current_game_time_ms: u64,
) -> Result<(CanonicalReceipt, CanonicalPatch), DomainError> {
    // 1. Check actor exists
    let actor = world
        .get_character(actor_id)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Nhân vật '{}' không tồn tại trong thế giới", actor_id),
        })?;

    // 2. Check life state (Dead or Unconscious characters cannot move)
    if actor.actual_life_state != ActualLifeState::Alive {
        return Err(DomainError::ActionBlocked {
            reason: format!(
                "Nhân vật đang ở trạng thái {:?}, không thể di chuyển",
                actor.actual_life_state
            ),
        });
    }

    // 3. Check immobilized status condition
    let is_immobilized = actor.status_effects.values().any(|eff| {
        eff.is_active_at(current_game_time_ms) && eff.has_tag(&StatusConditionTag::Immobilized)
    });
    if is_immobilized {
        return Err(DomainError::ActionBlocked {
            reason: "Nhân vật đang bị bất động, không thể di chuyển".to_string(),
        });
    }

    // 4. Đã ở sẵn vị trí đích: no-op hợp lệ, **không** phải lỗi.
    //
    // Model hay ra lệnh `Move` tới đúng chỗ nhân vật đang đứng (người chơi viết "đi tới
    // Hắc Lâm" khi đã ở Hắc Lâm). Trước bản này nhánh đó trả `ActionBlocked` và
    // `turn_runner` biến nó thành hỏng **cả lượt** — 2 trong 3 lượt hỏng của test 2
    // (NHAT-KY 134). Ý định "tới nơi đó" đã thoả; lượt vẫn commit, chỉ không có hiệu lực
    // di chuyển và không tốn thời gian trong thế giới.
    if &actor.location_id == to_location {
        let new_revision = base_revision.checked_next()?;
        let receipt = CanonicalReceipt {
            request_id: request_id.clone(),
            base_revision,
            new_revision,
            elapsed_game_ms: 0,
            action_result: ActionResult {
                status: ActionStatus::Informational,
                summary: format!("Đã ở sẵn {}", to_location),
            },
            effects: Vec::new(),
            locked_plan_hash: None,
            rules_version: "rules_m1_v1".to_string(),
        };
        let patch = CanonicalPatch {
            effects: Vec::new(),
            elapsed_game_ms: 0,
            system_blocks: Vec::new(),
        };
        return Ok((receipt, patch));
    }

    // 5. Check destination location exists
    if world.get_location(to_location).is_none() {
        return Err(DomainError::ActionBlocked {
            reason: format!("Địa điểm đích '{}' không tồn tại", to_location),
        });
    }

    // 6. Check edge exists from current location to destination
    let edge = world
        .find_edge(&actor.location_id, to_location)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!(
                "Không có lối đi kết nối từ '{}' sang '{}'",
                actor.location_id, to_location
            ),
        })?;

    // 7. Produce canonical ResolvedEffect
    let effect = ResolvedEffect {
        cause: EffectCause::PlanNode(node_id),
        ordinal: 0,
        atom: EffectAtom::MoveCharacter {
            actor: actor_id.clone(),
            to_location: to_location.clone(),
            duration_ms: edge.travel_time_ms,
        },
    };

    let new_revision = base_revision.checked_next()?;

    let receipt = CanonicalReceipt {
        request_id: request_id.clone(),
        base_revision,
        new_revision,
        elapsed_game_ms: edge.travel_time_ms,
        action_result: ActionResult {
            status: ActionStatus::Success,
            summary: format!("Di chuyển từ {} sang {}", actor.location_id, to_location),
        },
        effects: vec![effect.clone()],
        locked_plan_hash: None,
        rules_version: "rules_m1_v1".to_string(),
    };

    let patch = CanonicalPatch {
        effects: vec![effect],
        elapsed_game_ms: edge.travel_time_ms,
        system_blocks: Vec::new(),
    };

    Ok((receipt, patch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::character::{
        Character, CharacterRole, CharacterStats, CultivationStage, StatusEffect,
    };
    use crate::domain::ids::SaveId;
    use crate::domain::world::{Location, LocationEdge};
    use std::collections::{BTreeMap, BTreeSet};

    fn make_test_world() -> (WorldSnapshot, EntityId, LocationId, LocationId) {
        let player_id = EntityId::new("player_1").unwrap();
        let loc1 = LocationId::new("loc_sect_gate").unwrap();
        let loc2 = LocationId::new("loc_outer_courtyard").unwrap();

        let mut characters = BTreeMap::new();
        characters.insert(
            player_id.clone(),
            Character {
                id: player_id.clone(),
                name: "Hàn Lập".to_string(),
                role: CharacterRole::Player,
                age_at_creation: Some(16),
                birth_game_time_ms: Some(0),
                actual_life_state: ActualLifeState::Alive,
                location_id: loc1.clone(),
                level: 1,
                cultivation: CultivationStage {
                    realm_id: "qi_refinement".to_string(),
                    realm_name: "Luyện Khí".to_string(),
                    stage: 1,
                },
                stats: CharacterStats {
                    hp: 100,
                    max_hp: 100,
                    qi: 50,
                    max_qi: 50,
                    stamina: 80,
                    max_stamina: 80,
                    attack: 10,
                    defense: 5,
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
            },
        );

        let mut locations = BTreeMap::new();
        locations.insert(
            loc1.clone(),
            Location {
                id: loc1.clone(),
                name: "Sơn Môn".to_string(),
                description: "Cổng vào tông môn".to_string(),
                danger_level: 0,
            },
        );
        locations.insert(
            loc2.clone(),
            Location {
                id: loc2.clone(),
                name: "Ngoại Viện".to_string(),
                description: "Khu vực ngoại môn đệ tử".to_string(),
                danger_level: 1,
            },
        );

        let edges = vec![LocationEdge {
            from: loc1.clone(),
            to: loc2.clone(),
            travel_time_ms: 3000,
            is_bidirectional: true,
            description: Some("Bậc đá quanh co".to_string()),
        }];

        let snapshot = WorldSnapshot {
            save_id: SaveId::new("save_test").unwrap(),
            revision: Revision::new(1),
            requested_revision: Revision::new(1),
            game_time_ms: 0,
            world_seed: 0,
            turn_counter: 0,
            player_character_id: player_id.clone(),
            characters,
            locations,
            edges,
            documents: BTreeMap::new(),
            inventory: BTreeMap::new(),
            wallet: BTreeMap::new(),
            relationships: Vec::new(),
            quests: Vec::new(),
        };

        (snapshot, player_id, loc1, loc2)
    }

    #[test]
    fn test_resolve_move_success() {
        let (world, player_id, _loc1, loc2) = make_test_world();
        let node_id = PlanNodeId::new("n1").unwrap();
        let req_id = RequestId::new("req_1").unwrap();

        let (receipt, patch) = resolve_move(
            &world,
            &player_id,
            &loc2,
            node_id,
            &req_id,
            Revision::new(1),
            1000,
        )
        .unwrap();

        assert_eq!(receipt.new_revision, Revision::new(2));
        assert_eq!(receipt.elapsed_game_ms, 3000);
        assert_eq!(patch.effects.len(), 1);
        if let EffectAtom::MoveCharacter {
            actor,
            to_location,
            duration_ms,
        } = &patch.effects[0].atom
        {
            assert_eq!(actor, &player_id);
            assert_eq!(to_location, &loc2);
            assert_eq!(*duration_ms, 3000);
        } else {
            panic!("Expected MoveCharacter effect atom");
        }
    }

    #[test]
    fn test_resolve_move_to_current_location_is_noop_success() {
        let (world, player_id, loc1, _loc2) = make_test_world();
        let node_id = PlanNodeId::new("n1").unwrap();
        let req_id = RequestId::new("req_1").unwrap();

        let (receipt, patch) = resolve_move(
            &world,
            &player_id,
            &loc1,
            node_id,
            &req_id,
            Revision::new(1),
            1000,
        )
        .expect("đi tới chỗ đang đứng phải là no-op, không phải lỗi");

        assert_eq!(receipt.action_result.status, ActionStatus::Informational);
        assert!(receipt.effects.is_empty(), "no-op không được sinh hiệu lực");
        assert_eq!(receipt.elapsed_game_ms, 0, "no-op không tốn thời gian");
        assert!(patch.effects.is_empty());
        assert_eq!(patch.elapsed_game_ms, 0);
        assert_eq!(receipt.new_revision, Revision::new(2));
    }

    #[test]
    fn test_resolve_move_blocked_no_path() {
        let (world, player_id, _loc1, _loc2) = make_test_world();
        let loc_nowhere = LocationId::new("loc_secret_cave").unwrap();
        let node_id = PlanNodeId::new("n1").unwrap();
        let req_id = RequestId::new("req_1").unwrap();

        let res = resolve_move(
            &world,
            &player_id,
            &loc_nowhere,
            node_id,
            &req_id,
            Revision::new(1),
            1000,
        );

        assert!(matches!(res, Err(DomainError::ActionBlocked { .. })));
    }

    #[test]
    fn test_resolve_move_blocked_when_immobilized() {
        let (mut world, player_id, _loc1, loc2) = make_test_world();
        let node_id = PlanNodeId::new("n1").unwrap();
        let req_id = RequestId::new("req_1").unwrap();

        let mut tags = BTreeSet::new();
        tags.insert(StatusConditionTag::Immobilized);
        world
            .characters
            .get_mut(&player_id)
            .unwrap()
            .status_effects
            .insert(
                "entangle".to_string(),
                StatusEffect {
                    id: "entangle_1".to_string(),
                    effect_def_id: "spell_entangle".to_string(),
                    tags,
                    starts_at_game_time_ms: 0,
                    expires_at_game_time_ms: Some(5000),
                    source_event_id: None,
                },
            );

        let res = resolve_move(
            &world,
            &player_id,
            &loc2,
            node_id,
            &req_id,
            Revision::new(1),
            1000,
        );

        assert!(matches!(res, Err(DomainError::ActionBlocked { .. })));
    }
}
