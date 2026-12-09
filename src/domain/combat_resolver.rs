//! Primitive chiến đấu thuần logic (`T22`, `.plan/10`): hit/damage/retreat.
//!
//! Mọi roll đi qua [`DeterministicRng`] với slot do Rust cấp — không lấy ID model,
//! thời gian hệ thống hay thread RNG. Resolver chỉ tạo [`ResolvedEffect`] và patch;
//! việc ghi DB thuộc `turn_commit`. NPC đã chết không bao giờ phản công mới.

use crate::domain::action::{ActionResult, ActionStatus};
use crate::domain::character::{ActualLifeState, StatKind, StatusConditionTag};
use crate::domain::errors::DomainError;
use crate::domain::ids::{DecisionSlotId, EntityId, PlanNodeId, RequestId, Revision};
use crate::domain::outcome::{
    CanonicalPatch, CanonicalReceipt, EffectAtom, EffectCause, ResolvedEffect,
};
use crate::domain::rng::DeterministicRng;
use crate::domain::world::WorldSnapshot;

/// Quy tắc chiến đấu có version — đổi số ở đây làm đổi seed suy ra, nên phải tăng version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CombatRules {
    pub rules_version: String,
    /// Xác suất trúng cơ bản (phần vạn) khi accuracy/evasion bằng nhau.
    pub base_hit_bp: u32,
    /// Mỗi điểm chênh lệch (accuracy - evasion) cộng/trừ ngần này phần vạn.
    pub hit_per_point_bp: u32,
    /// Sát thương tối thiểu khi trúng (dù defense cao).
    pub min_damage: u64,
}

impl Default for CombatRules {
    fn default() -> Self {
        Self {
            rules_version: "combat_v1".to_string(),
            base_hit_bp: 7_500,
            hit_per_point_bp: 50,
            min_damage: 1,
        }
    }
}

impl CombatRules {
    /// Xác suất trúng dạng phần vạn, kẹp `[0, 10000]`.
    pub fn hit_chance_bp(&self, accuracy: u64, evasion: u64) -> u32 {
        let base = i128::from(self.base_hit_bp);
        let diff =
            i128::from(accuracy.min(i64::MAX as u64)) - i128::from(evasion.min(i64::MAX as u64));
        let per = i128::from(self.hit_per_point_bp);
        let raw = base
            .saturating_add(diff.saturating_mul(per))
            .clamp(0, 10_000);
        raw as u32
    }

    /// Sát thương khi trúng: `attack - defense`, không thấp hơn `min_damage`.
    pub fn damage(&self, attack: u64, defense: u64) -> u64 {
        attack.saturating_sub(defense).max(self.min_damage)
    }
}

/// Chọn mục tiêu phù hợp để NPC phản công: còn sống, còn HP, đang ở cùng địa điểm.
pub fn counter_target(
    world: &WorldSnapshot,
    attacker: &EntityId,
    defender: &EntityId,
) -> Result<(), DomainError> {
    let target = world
        .get_character(defender)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Không tìm thấy mục tiêu '{defender}' để phản công"),
        })?;
    let foe = world
        .get_character(attacker)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Không tìm thấy kẻ tấn công '{attacker}'"),
        })?;
    if foe.actual_life_state != ActualLifeState::Alive {
        return Err(DomainError::ActionBlocked {
            reason: "Kẻ phản công đã chết, không thể phản công".to_string(),
        });
    }
    if foe.stats.hp == 0 {
        return Err(DomainError::ActionBlocked {
            reason: "Kẻ phản công đã hết HP, không thể phản công".to_string(),
        });
    }
    if target.actual_life_state != ActualLifeState::Alive {
        return Err(DomainError::ActionBlocked {
            reason: "Mục tiêu đã chết, không phản công".to_string(),
        });
    }
    if target.stats.hp == 0 {
        return Err(DomainError::ActionBlocked {
            reason: "Mục tiêu đã hết HP, không phản công".to_string(),
        });
    }
    if target.location_id != foe.location_id {
        return Err(DomainError::ActionBlocked {
            reason: "Mục tiêu không cùng địa điểm".to_string(),
        });
    }
    Ok(())
}

/// Kết quả một đòn đánh (primitive, chưa ghép timeline).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrikeOutcome {
    pub hit: bool,
    pub damage: u64,
    pub target_hp_after: u64,
    pub effect: ResolvedEffect,
}

/// Một đòn đánh từ `attacker` lên `defender`.
pub fn resolve_strike(
    world: &WorldSnapshot,
    rules: &CombatRules,
    attacker: &EntityId,
    defender: &EntityId,
    node_id: &PlanNodeId,
    slot: &DecisionSlotId,
    ordinal: u32,
) -> Result<StrikeOutcome, DomainError> {
    if attacker == defender {
        return Err(DomainError::ActionBlocked {
            reason: "Không thể tự tấn công chính mình".to_string(),
        });
    }
    let atk = world
        .get_character(attacker)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Không tìm thấy người tấn công '{attacker}'"),
        })?;
    let def = world
        .get_character(defender)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Không tìm thấy mục tiêu '{defender}'"),
        })?;
    if atk.actual_life_state != ActualLifeState::Alive {
        return Err(DomainError::ActionBlocked {
            reason: "Người tấn công không còn sống".to_string(),
        });
    }
    if def.actual_life_state != ActualLifeState::Alive {
        return Err(DomainError::ActionBlocked {
            reason: "Mục tiêu đã chết, không thể bắt đầu đòn mới".to_string(),
        });
    }
    if atk.has_active_tag_at(&StatusConditionTag::Immobilized, world.game_time_ms) {
        return Err(DomainError::ActionBlocked {
            reason: "Người tấn công đang bị bất động".to_string(),
        });
    }
    if atk.location_id != def.location_id {
        return Err(DomainError::ActionBlocked {
            reason: "Hai bên không cùng địa điểm".to_string(),
        });
    }

    let mut rng =
        DeterministicRng::for_slot(world_seed(world), "combat", &rules.rules_version, slot);
    let chance = rules.hit_chance_bp(atk.stats.accuracy, def.stats.evasion);
    let hit = rng.roll_chance_bp(chance);
    let damage = if hit {
        rules.damage(atk.stats.attack, def.stats.defense)
    } else {
        0
    };
    let requested = i64::try_from(damage).map_err(|_| DomainError::ArithmeticOverflow {
        context: "combat_resolver::resolve_strike damage",
    })?;
    let requested = -requested;
    // Đi qua `apply_bounded_delta` để mọi clamp/overflow đều do domain quyết định,
    // không tự suy ra `applied` bằng phép trừ thủ công.
    let mut def_stats = def.stats.clone();
    let delta = def_stats.apply_bounded_delta(defender.clone(), StatKind::Hp, requested)?;
    let hp_after = def_stats.hp;
    let effect = ResolvedEffect {
        cause: EffectCause::PlanNode(node_id.clone()),
        ordinal,
        atom: EffectAtom::StatDelta(delta),
    };
    effect.validate()?;
    Ok(StrikeOutcome {
        hit,
        damage,
        target_hp_after: hp_after,
        effect,
    })
}

/// Lùi một bước: chỉ khi có cạnh đi, actor còn sống và chưa bị bất động.
pub fn resolve_retreat(
    world: &WorldSnapshot,
    actor: &EntityId,
    to_location: &crate::domain::ids::LocationId,
    node_id: &PlanNodeId,
    ordinal: u32,
) -> Result<ResolvedEffect, DomainError> {
    let who = world
        .get_character(actor)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: "Không tìm thấy nhân vật để lùi".to_string(),
        })?;
    if who.actual_life_state != ActualLifeState::Alive {
        return Err(DomainError::ActionBlocked {
            reason: "Nhân vật không còn sống, không thể lùi".to_string(),
        });
    }
    if who.has_active_tag_at(&StatusConditionTag::Immobilized, world.game_time_ms) {
        return Err(DomainError::ActionBlocked {
            reason: "Nhân vật đang bị bất động, không thể lùi".to_string(),
        });
    }
    let edge = world
        .find_edge(&who.location_id, to_location)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: "Không có lối lùi từ vị trí hiện tại".to_string(),
        })?;
    let effect = ResolvedEffect {
        cause: EffectCause::PlanNode(node_id.clone()),
        ordinal,
        atom: EffectAtom::MoveCharacter {
            actor: actor.clone(),
            to_location: to_location.clone(),
            duration_ms: edge.travel_time_ms,
        },
    };
    effect.validate()?;
    Ok(effect)
}

/// Ghép một lượt chiến đấu: đòn của player (nếu mục tiêu còn sống thì nó phản công).
///
/// NPC chết trong đòn của player **không** phản công; khi đó patch có thêm
/// `StatDelta` HP về 0 chỉ khi đòn tấn công gây sát thương (tránh loot trùng).
pub struct ExchangeContext<'a> {
    pub node_id: &'a PlanNodeId,
    pub request_id: &'a RequestId,
    pub base_revision: Revision,
    pub hit_slot: &'a DecisionSlotId,
    pub counter_slot: &'a DecisionSlotId,
}

pub fn resolve_exchange(
    world: &WorldSnapshot,
    rules: &CombatRules,
    player: &EntityId,
    foe: &EntityId,
    ctx: &ExchangeContext<'_>,
) -> Result<ExchangeOutcome, DomainError> {
    let first = resolve_strike(world, rules, player, foe, ctx.node_id, ctx.hit_slot, 0)?;
    let mut effects = vec![first.effect.clone()];
    let mut summary = if first.hit {
        format!("Trúng đòn, gây {} sát thương", first.damage)
    } else {
        "Đòn đánh trượt".to_string()
    };

    let foe_defeated = first.hit && first.target_hp_after == 0;
    if !foe_defeated {
        // Phản công chỉ khi mục tiêu còn sống và còn HP.
        if counter_target(world, foe, player).is_ok() {
            let counter =
                resolve_strike(world, rules, foe, player, ctx.node_id, ctx.counter_slot, 1)?;
            effects.push(counter.effect);
            if counter.hit {
                summary.push_str(&format!("; bị phản công {} sát thương", counter.damage));
            } else {
                summary.push_str("; địch phản công trượt");
            }
        }
    }

    effects.sort();
    let receipt = CanonicalReceipt {
        request_id: ctx.request_id.clone(),
        base_revision: ctx.base_revision,
        new_revision: ctx.base_revision.checked_next()?,
        elapsed_game_ms: 0,
        action_result: ActionResult {
            status: ActionStatus::Success,
            summary,
        },
        effects: effects.clone(),
        locked_plan_hash: None,
        rules_version: rules.rules_version.clone(),
    };
    let patch = CanonicalPatch {
        effects,
        elapsed_game_ms: 0,
        system_blocks: Vec::new(),
    };
    Ok(ExchangeOutcome {
        receipt,
        patch,
        hit: first.hit,
        damage: first.damage,
        foe_defeated,
    })
}

/// Kết quả một lượt giao chiến.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExchangeOutcome {
    pub receipt: CanonicalReceipt,
    pub patch: CanonicalPatch,
    pub hit: bool,
    pub damage: u64,
    pub foe_defeated: bool,
}

/// Seed thế giới của bản lưu, lấy trực tiếp từ `WorldSnapshot::world_seed` để mọi
/// resolver dùng chung một nguồn ngẫu nhiên đã khóa trong `world_settings`.
fn world_seed(world: &WorldSnapshot) -> u64 {
    world.world_seed
}

/// Seed suy ra cho test/engine khi cần khớp `world_seed` nội bộ.
pub fn seed_for_save(world: &WorldSnapshot) -> u64 {
    world_seed(world)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::character::{
        Character, CharacterRole, CharacterStats, CultivationStage, StatusEffect,
    };
    use crate::domain::ids::{LocationId, SaveId};
    use crate::domain::world::{Location, LocationEdge, WorldSnapshot};
    use std::collections::{BTreeMap, BTreeSet};

    fn slot(id: &str) -> DecisionSlotId {
        DecisionSlotId::new(id).unwrap()
    }

    fn character(id: &str, hp: u64, attack: u64, defense: u64) -> Character {
        Character {
            id: EntityId::new(id).unwrap(),
            name: id.to_string(),
            role: CharacterRole::Player,
            age_at_creation: Some(16),
            birth_game_time_ms: Some(0),
            actual_life_state: ActualLifeState::Alive,
            location_id: LocationId::new("loc_a").unwrap(),
            level: 1,
            cultivation: CultivationStage {
                realm_id: "qi".to_string(),
                realm_name: "Luyện Khí".to_string(),
                stage: 1,
            },
            stats: CharacterStats {
                hp,
                max_hp: hp.max(100),
                qi: 10,
                max_qi: 10,
                stamina: 10,
                max_stamina: 10,
                attack,
                defense,
                accuracy: 50,
                evasion: 50,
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

    fn world_with(player: Character, foe: Character) -> WorldSnapshot {
        let mut characters = BTreeMap::new();
        characters.insert(player.id.clone(), player);
        characters.insert(foe.id.clone(), foe);
        let loc_a = LocationId::new("loc_a").unwrap();
        let loc_b = LocationId::new("loc_b").unwrap();
        let mut locations = BTreeMap::new();
        for id in [&loc_a, &loc_b] {
            locations.insert(
                id.clone(),
                Location {
                    id: id.clone(),
                    name: id.to_string(),
                    description: String::new(),
                    danger_level: 0,
                },
            );
        }
        WorldSnapshot {
            save_id: SaveId::new("save_combat").unwrap(),
            revision: Revision::new(1),
            requested_revision: Revision::new(1),
            turn_counter: 0,
            game_time_ms: 0,
            world_seed: 0,
            player_character_id: EntityId::new("player_1").unwrap(),
            characters,
            locations,
            edges: vec![LocationEdge {
                from: loc_a,
                to: loc_b,
                travel_time_ms: 1000,
                is_bidirectional: false,
                description: None,
            }],
            documents: BTreeMap::new(),
            inventory: BTreeMap::new(),
            wallet: BTreeMap::new(),
            relationships: Vec::new(),
            quests: Vec::new(),
        }
    }

    #[test]
    fn hit_bounds_guarantee_hit_and_miss() {
        let rules = CombatRules::default();
        assert_eq!(rules.hit_chance_bp(0, u64::MAX / 2), 0);
        assert_eq!(rules.hit_chance_bp(u64::MAX / 2, 0), 10_000);
        assert!(rules.hit_chance_bp(50, 50) >= rules.hit_chance_bp(40, 60));
    }

    #[test]
    fn damage_respects_minimum() {
        let rules = CombatRules::default();
        assert_eq!(rules.damage(10, 3), 7);
        assert_eq!(rules.damage(1, 50), rules.min_damage);
    }

    #[test]
    fn dead_foe_never_counters() {
        let mut foe = character("npc_1", 5, 50, 0);
        foe.role = CharacterRole::Npc;
        let player = character("player_1", 100, 999, 0);
        let world = world_with(player, foe);
        let out = resolve_exchange(
            &world,
            &CombatRules::default(),
            &EntityId::new("player_1").unwrap(),
            &EntityId::new("npc_1").unwrap(),
            &ExchangeContext {
                node_id: &PlanNodeId::new("node_1").unwrap(),
                request_id: &RequestId::new("req_1").unwrap(),
                base_revision: Revision::new(1),
                hit_slot: &slot("slot_hit"),
                counter_slot: &slot("slot_counter"),
            },
        )
        .unwrap();
        assert!(out.hit);
        assert!(out.foe_defeated);
        assert_eq!(out.patch.effects.len(), 1, "địch chết không phản công");
    }

    #[test]
    fn same_slots_replay_identically() {
        let foe = character("npc_1", 100, 20, 2);
        let player = character("player_1", 100, 12, 4);
        let run = || {
            let world = world_with(player.clone(), foe.clone());
            resolve_exchange(
                &world,
                &CombatRules::default(),
                &EntityId::new("player_1").unwrap(),
                &EntityId::new("npc_1").unwrap(),
                &ExchangeContext {
                    node_id: &PlanNodeId::new("node_1").unwrap(),
                    request_id: &RequestId::new("req_1").unwrap(),
                    base_revision: Revision::new(1),
                    hit_slot: &slot("slot_hit"),
                    counter_slot: &slot("slot_counter"),
                },
            )
            .unwrap()
        };
        assert_eq!(run(), run());
    }

    #[test]
    fn immobilized_or_dead_attacker_blocked() {
        let mut player = character("player_1", 100, 10, 0);
        player.actual_life_state = ActualLifeState::Dead;
        player.stats.hp = 0;
        let foe = character("npc_1", 100, 10, 0);
        let world = world_with(player, foe);
        let err = resolve_strike(
            &world,
            &CombatRules::default(),
            &EntityId::new("player_1").unwrap(),
            &EntityId::new("npc_1").unwrap(),
            &PlanNodeId::new("node_1").unwrap(),
            &slot("slot_hit"),
            0,
        );
        assert!(err.is_err());
    }

    #[test]
    fn immobilized_attacker_blocked() {
        let mut player = character("player_1", 100, 10, 0);
        let effect = StatusEffect {
            id: "bind".to_string(),
            effect_def_id: "bind".to_string(),
            tags: BTreeSet::from([StatusConditionTag::Immobilized]),
            starts_at_game_time_ms: 0,
            expires_at_game_time_ms: Some(10_000),
            source_event_id: None,
        };
        player.status_effects.insert("bind".to_string(), effect);
        let world = world_with(player, character("npc_1", 100, 0, 0));
        assert!(
            resolve_strike(
                &world,
                &CombatRules::default(),
                &EntityId::new("player_1").unwrap(),
                &EntityId::new("npc_1").unwrap(),
                &PlanNodeId::new("node_1").unwrap(),
                &slot("slot_hit"),
                0,
            )
            .is_err()
        );
    }

    #[test]
    fn retreat_requires_edge() {
        let world = world_with(
            character("player_1", 100, 0, 0),
            character("npc_1", 1, 0, 0),
        );
        let actor = EntityId::new("player_1").unwrap();
        let node = PlanNodeId::new("node_1").unwrap();
        assert!(
            resolve_retreat(&world, &actor, &LocationId::new("loc_b").unwrap(), &node, 0).is_ok()
        );
        assert!(
            resolve_retreat(&world, &actor, &LocationId::new("loc_a").unwrap(), &node, 0).is_err()
        );
    }
}
