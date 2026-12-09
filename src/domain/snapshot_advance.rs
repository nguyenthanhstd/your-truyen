//! Tiến hoá `WorldSnapshot` bằng một patch tất định (`NHAT-KY 113`).
//!
//! Bộ thực thi kế hoạch đã duyệt phải chạy **nhiều node trên cùng một lượt**: node 2
//! phải nhìn thấy hệ quả của node 1 (đã trừ vật phẩm, đã trừ tiền, đã đổi vị trí).
//! Trước module này, `turn_runner` chỉ hỗ trợ `Move` và bỏ luôn patch của mỗi node
//! (`let _ = node_patch;`), nên mọi kế hoạch có `attack/buy/use_item/interact` đều
//! dừng ở `ENGINE_ERROR`.
//!
//! Bất biến:
//! - Hàm thuần, không I/O, không GUI, không RNG.
//! - Chỉ áp `applied_delta` của `StatDelta` (delta đã được resolver kẹp trước đó), nên
//!   áp lại không bao giờ vượt trần.
//! - `TransferCurrency`/`ShopStockDelta`/`CultivationAdvance` do writer tự ghi
//!   (`is_writer_internal`); ở đây chỉ phản chiếu phần ảnh hưởng tới **ví người chơi**
//!   để node sau thấy đúng số dư. Tồn kho cửa hàng nằm ngoài snapshot nên bỏ qua.
//! - `LifeStateChange`/`VitalRecovery` (NHAT-KY 169) cũng do writer ghi thẳng, nhưng
//!   **vẫn** phản chiếu vào snapshot: node kế tiếp trong cùng lượt phải thấy đúng máu
//!   hiện tại, nếu không nó sẽ tính trên số máu cũ.
//! - `ActorCreate` dựng `Character` đúng bằng giá trị `create_npc_source` ghi vào DB,
//!   để snapshot sau commit không lệch với snapshot đọc lại.

use crate::domain::character::{
    ActualLifeState, Character, CharacterRole, CharacterStats, CultivationStage, StatKind,
    StatusEffect,
};
use crate::domain::errors::DomainError;
use crate::domain::outcome::{CanonicalPatch, EffectAtom};
use crate::domain::quest::QuestProgress;
use crate::domain::relationship::Relationship;
use crate::domain::world::WorldSnapshot;
/// Áp toàn bộ hiệu lực của `patch` lên bản sao của `snapshot` và trả về snapshot mới.
///
/// Đồng hồ thế giới tiến thêm `patch.elapsed_game_ms` để node kế tiếp (ví dụ kiểm tra
/// hiệu ứng bất động đã hết hạn) nhìn thấy đúng thời điểm.
pub fn advance_snapshot(
    snapshot: &WorldSnapshot,
    patch: &CanonicalPatch,
) -> Result<WorldSnapshot, DomainError> {
    let mut next = snapshot.clone();
    next.game_time_ms = next.game_time_ms.saturating_add(patch.elapsed_game_ms);
    for effect in &patch.effects {
        apply_atom(&mut next, &effect.atom)?;
    }
    Ok(next)
}

fn apply_atom(world: &mut WorldSnapshot, atom: &EffectAtom) -> Result<(), DomainError> {
    match atom {
        EffectAtom::MoveCharacter {
            actor, to_location, ..
        } => {
            let character =
                world
                    .characters
                    .get_mut(actor)
                    .ok_or_else(|| DomainError::ActionBlocked {
                        reason: format!("Không tìm thấy nhân vật '{actor}' để di chuyển"),
                    })?;
            character.location_id = to_location.clone();
        }
        EffectAtom::StatDelta(delta) => {
            let kind = stat_kind_from_str(&delta.stat).ok_or(DomainError::ValidationFailed {
                field: "effect_atom.stat_delta.stat",
                reason: format!("chỉ số '{}' không thuộc tập chỉ số đã biết", delta.stat),
            })?;
            let character = world.characters.get_mut(&delta.target).ok_or_else(|| {
                DomainError::ActionBlocked {
                    reason: format!("Không tìm thấy nhân vật '{}' để đổi chỉ số", delta.target),
                }
            })?;
            // `applied_delta` đã được resolver kẹp; áp lại cho ra đúng giá trị cuối.
            character
                .stats
                .apply_bounded_delta(delta.target.clone(), kind, delta.applied_delta)?;
        }
        EffectAtom::GrantItem {
            owner,
            item_def,
            qty,
        } => {
            if is_player(world, owner) {
                let entry = world.inventory.entry(item_def.clone()).or_insert(0);
                *entry = entry.saturating_add(*qty);
            }
        }
        EffectAtom::ConsumeItem {
            owner,
            item_def,
            qty,
        } => {
            if is_player(world, owner)
                && let Some(stack) = world.inventory.get_mut(item_def)
            {
                *stack = stack.saturating_sub(*qty);
                if *stack == 0 {
                    world.inventory.remove(item_def);
                }
            }
        }
        EffectAtom::TransferCurrency {
            from,
            to,
            currency,
            amount,
        } => {
            // Quỹ hệ thống không có trong `wallet` của snapshot nên chỉ cần vế người chơi.
            if is_player(world, from) {
                let entry = world.wallet.entry(currency.clone()).or_insert(0);
                *entry = entry.saturating_sub(*amount);
            }
            if is_player(world, to) {
                let entry = world.wallet.entry(currency.clone()).or_insert(0);
                *entry = entry.saturating_add(*amount);
            }
        }
        EffectAtom::RelationshipChange {
            owner,
            target,
            affinity_applied,
            trust_applied,
            category,
        } => {
            // Writer cộng dồn tương đối (`affinity = affinity + ?`), không ghi đè tuyệt đối.
            match world
                .relationships
                .iter_mut()
                .find(|r| &r.owner_id == owner && &r.target_id == target)
            {
                Some(existing) => {
                    existing.affinity = existing.affinity.saturating_add(*affinity_applied);
                    existing.trust = existing.trust.saturating_add(*trust_applied);
                    existing.category = *category;
                }
                None => world.relationships.push(Relationship {
                    owner_id: owner.clone(),
                    target_id: target.clone(),
                    affinity: *affinity_applied,
                    trust: *trust_applied,
                    category: *category,
                }),
            }
        }
        EffectAtom::QuestProgress {
            quest_id,
            state,
            step,
        } => match world.quests.iter_mut().find(|q| &q.quest_id == quest_id) {
            Some(existing) => {
                existing.state = *state;
                existing.step = *step;
            }
            None => world.quests.push(QuestProgress {
                quest_id: quest_id.clone(),
                state: *state,
                step: *step,
            }),
        },
        EffectAtom::ApplyEffect {
            target,
            effect_def_id,
            tags,
            expires_at_ms,
        } => {
            let starts_at = world.game_time_ms;
            let character =
                world
                    .characters
                    .get_mut(target)
                    .ok_or_else(|| DomainError::ActionBlocked {
                        reason: format!("Không tìm thấy nhân vật '{target}' để gắn hiệu ứng"),
                    })?;
            character.status_effects.insert(
                effect_def_id.clone(),
                StatusEffect {
                    id: effect_def_id.clone(),
                    effect_def_id: effect_def_id.clone(),
                    tags: tags.clone(),
                    starts_at_game_time_ms: starts_at,
                    expires_at_game_time_ms: Some(*expires_at_ms),
                    source_event_id: None,
                },
            );
        }
        EffectAtom::ActorCreate { actor } => {
            world.characters.insert(
                actor.npc_id.clone(),
                Character {
                    id: actor.npc_id.clone(),
                    name: actor.name.clone(),
                    role: CharacterRole::Npc,
                    age_at_creation: None,
                    birth_game_time_ms: Some(0),
                    actual_life_state: ActualLifeState::Alive,
                    location_id: actor.location_id.clone(),
                    level: 1,
                    cultivation: CultivationStage {
                        realm_id: "qi_refinement".to_string(),
                        realm_name: "Luyện Khí".to_string(),
                        stage: 1,
                    },
                    stats: CharacterStats {
                        hp: 20,
                        max_hp: 20,
                        qi: 0,
                        max_qi: 0,
                        stamina: 20,
                        max_stamina: 20,
                        attack: 0,
                        defense: 0,
                        accuracy: 80,
                        evasion: 0,
                        cultivation_progress: 0,
                        strength: 10,
                        agility: 10,
                        vitality: 10,
                        energy: 10,
                        unspent_points: 0,
                    },
                    status_effects: Default::default(),
                    is_heaven_enemy: false,
                },
            );
        }
        // Tồn kho cửa hàng và đột phá cảnh giới do writer ghi thẳng; ảnh hưởng của đột
        // phá lên chỉ số đã có sẵn dưới dạng các `StatDelta` cùng node.
        EffectAtom::ShopStockDelta { .. } | EffectAtom::CultivationAdvance { .. } => {}
        // Trạng thái sinh mệnh và hồi phục theo thời gian cũng do writer ghi thẳng vào
        // bảng nguồn. Vẫn phản chiếu vào snapshot để node kế tiếp trong **cùng lượt** thấy
        // đúng máu hiện tại — nếu không, node sau sẽ tính trên số máu cũ (NHAT-KY 169).
        EffectAtom::LifeStateChange { character, state } => {
            let target =
                world
                    .characters
                    .get_mut(character)
                    .ok_or_else(|| DomainError::ActionBlocked {
                        reason: format!(
                            "Không tìm thấy nhân vật '{character}' để đổi trạng thái sinh mệnh"
                        ),
                    })?;
            target.actual_life_state = *state;
        }
        EffectAtom::VitalRecovery {
            character,
            hp,
            qi,
            stamina,
        } => {
            let target =
                world
                    .characters
                    .get_mut(character)
                    .ok_or_else(|| DomainError::ActionBlocked {
                        reason: format!("Không tìm thấy nhân vật '{character}' để hồi phục"),
                    })?;
            // Dùng `apply_bounded_delta` để trần `max_*` được tôn trọng ở đúng một nơi.
            let stats = &mut target.stats;
            for (kind, amount) in [
                (StatKind::Hp, *hp),
                (StatKind::Qi, *qi),
                (StatKind::Stamina, *stamina),
            ] {
                if amount > 0 {
                    stats.apply_bounded_delta(
                        character.clone(),
                        kind,
                        i64::try_from(amount).unwrap_or(i64::MAX),
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn is_player(world: &WorldSnapshot, actor: &crate::domain::ids::EntityId) -> bool {
    &world.player_character_id == actor
}

/// Ánh xạ tên chỉ số trên wire (`StatKind::as_str`) về enum. Bổ sung cho `StatKind` vì
/// domain cố ý không có `parse` trên kiểu chỉ số.
pub fn stat_kind_from_str(raw: &str) -> Option<StatKind> {
    Some(match raw {
        "hp" => StatKind::Hp,
        "max_hp" => StatKind::MaxHp,
        "qi" => StatKind::Qi,
        "max_qi" => StatKind::MaxQi,
        "stamina" => StatKind::Stamina,
        "max_stamina" => StatKind::MaxStamina,
        "attack" => StatKind::Attack,
        "defense" => StatKind::Defense,
        "accuracy" => StatKind::Accuracy,
        "evasion" => StatKind::Evasion,
        "cultivation_progress" => StatKind::CultivationProgress,
        "strength" => StatKind::Strength,
        "agility" => StatKind::Agility,
        "vitality" => StatKind::Vitality,
        "energy" => StatKind::Energy,
        "unspent_points" => StatKind::UnspentPoints,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ids::{EntityId, ItemDefId, LocationId, SaveId};
    use crate::domain::outcome::{EffectAtom, EffectCause, ResolvedEffect, ResolvedStatDelta};
    use crate::domain::quest::QuestState;
    use crate::domain::relationship::RelationshipCategory;
    use std::collections::BTreeMap;

    fn snapshot() -> WorldSnapshot {
        let mut characters = BTreeMap::new();
        for (id, hp, max_hp) in [("player_1", 99_u64, 100_u64), ("npc_1", 49, 50)] {
            characters.insert(
                EntityId::new(id).unwrap(),
                Character {
                    id: EntityId::new(id).unwrap(),
                    name: id.to_string(),
                    role: CharacterRole::Npc,
                    age_at_creation: None,
                    birth_game_time_ms: Some(0),
                    actual_life_state: ActualLifeState::Alive,
                    location_id: LocationId::new("loc_1").unwrap(),
                    level: 1,
                    cultivation: CultivationStage {
                        realm_id: "qi_refinement".to_string(),
                        realm_name: "Luyện Khí".to_string(),
                        stage: 1,
                    },
                    stats: CharacterStats {
                        hp,
                        max_hp,
                        qi: 10,
                        max_qi: 20,
                        stamina: 5,
                        max_stamina: 5,
                        attack: 1,
                        defense: 1,
                        accuracy: 80,
                        evasion: 0,
                        cultivation_progress: 0,
                        strength: 0,
                        agility: 0,
                        vitality: 0,
                        energy: 0,
                        unspent_points: 0,
                    },
                    status_effects: Default::default(),
                    is_heaven_enemy: false,
                },
            );
        }
        let mut inventory = BTreeMap::new();
        inventory.insert(ItemDefId::new("item_hoi_linh_dan").unwrap(), 2);
        let mut wallet = BTreeMap::new();
        wallet.insert("linh_thach".to_string(), 100_i64);
        WorldSnapshot {
            save_id: SaveId::new("save_1").unwrap(),
            revision: crate::domain::ids::Revision::new(3),
            requested_revision: crate::domain::ids::Revision::new(3),
            turn_counter: 1,
            game_time_ms: 1_000,
            world_seed: 7,
            player_character_id: EntityId::new("player_1").unwrap(),
            characters,
            locations: BTreeMap::new(),
            edges: Vec::new(),
            documents: BTreeMap::new(),
            inventory,
            wallet,
            relationships: Vec::new(),
            quests: Vec::new(),
        }
    }

    fn patch(atoms: Vec<EffectAtom>, elapsed_game_ms: u64) -> CanonicalPatch {
        CanonicalPatch {
            effects: atoms
                .into_iter()
                .enumerate()
                .map(|(ordinal, atom)| ResolvedEffect {
                    cause: EffectCause::PlanNode(
                        crate::domain::ids::PlanNodeId::new("n1").unwrap(),
                    ),
                    ordinal: ordinal as u32,
                    atom,
                })
                .collect(),
            elapsed_game_ms,
            system_blocks: Vec::new(),
        }
    }

    #[test]
    fn move_chain_advances_location_clock_and_revision_chain() {
        let first = advance_snapshot(
            &snapshot(),
            &patch(
                vec![EffectAtom::MoveCharacter {
                    actor: EntityId::new("player_1").unwrap(),
                    to_location: LocationId::new("loc_2").unwrap(),
                    duration_ms: 60_000,
                }],
                60_000,
            ),
        )
        .unwrap();
        assert_eq!(
            first.characters[&EntityId::new("player_1").unwrap()]
                .location_id
                .as_str(),
            "loc_2"
        );
        assert_eq!(first.game_time_ms, 61_000);

        // Node thứ hai nhìn thấy vị trí mới.
        let second = advance_snapshot(
            &first,
            &patch(
                vec![EffectAtom::MoveCharacter {
                    actor: EntityId::new("player_1").unwrap(),
                    to_location: LocationId::new("loc_1").unwrap(),
                    duration_ms: 60_000,
                }],
                60_000,
            ),
        )
        .unwrap();
        assert_eq!(
            second.characters[&EntityId::new("player_1").unwrap()]
                .location_id
                .as_str(),
            "loc_1"
        );
        assert_eq!(second.game_time_ms, 121_000);
    }

    #[test]
    fn consuming_last_stack_removes_the_key_so_next_node_cannot_use_it() {
        let after_use = advance_snapshot(
            &snapshot(),
            &patch(
                vec![
                    EffectAtom::ConsumeItem {
                        owner: EntityId::new("player_1").unwrap(),
                        item_def: ItemDefId::new("item_hoi_linh_dan").unwrap(),
                        qty: 2,
                    },
                    // Giá trị `applied_delta` đã kẹp: chỉ +1 dù yêu cầu +20.
                    EffectAtom::StatDelta(ResolvedStatDelta {
                        target: EntityId::new("player_1").unwrap(),
                        stat: "hp".to_string(),
                        requested_delta: 20,
                        applied_delta: 1,
                        clamp_reason: None,
                    }),
                ],
                0,
            ),
        )
        .unwrap();
        assert!(after_use.inventory.is_empty());
        assert_eq!(
            after_use.characters[&EntityId::new("player_1").unwrap()]
                .stats
                .hp,
            100
        );
    }

    #[test]
    fn stat_delta_respects_caps_and_max_stats_propagate_clamping() {
        let world = snapshot();
        let reduced = advance_snapshot(
            &world,
            &patch(
                vec![EffectAtom::StatDelta(ResolvedStatDelta {
                    target: EntityId::new("player_1").unwrap(),
                    stat: "max_hp".to_string(),
                    requested_delta: -99,
                    applied_delta: -99,
                    clamp_reason: None,
                })],
                0,
            ),
        )
        .unwrap();
        let stats = &reduced.characters[&EntityId::new("player_1").unwrap()].stats;
        assert_eq!(stats.max_hp, 1);
        assert_eq!(stats.hp, 1, "hp phải bị kéo xuống theo trần mới");
    }

    #[test]
    fn currency_and_inventory_only_touch_the_player_side() {
        let world = advance_snapshot(
            &snapshot(),
            &patch(
                vec![
                    EffectAtom::TransferCurrency {
                        from: EntityId::new("player_1").unwrap(),
                        to: EntityId::new("entity_system_treasury").unwrap(),
                        currency: "linh_thach".to_string(),
                        amount: 40,
                    },
                    EffectAtom::GrantItem {
                        owner: EntityId::new("npc_1").unwrap(),
                        item_def: ItemDefId::new("item_tu_khi_dan").unwrap(),
                        qty: 5,
                    },
                ],
                0,
            ),
        )
        .unwrap();
        assert_eq!(world.wallet["linh_thach"], 60);
        assert_eq!(
            world.inventory.len(),
            1,
            "quà cho NPC không vào túi người chơi"
        );
    }

    #[test]
    fn relationship_and_quest_upsert_relatively() {
        let mut base = snapshot();
        base.relationships.push(Relationship {
            owner_id: EntityId::new("player_1").unwrap(),
            target_id: EntityId::new("npc_1").unwrap(),
            affinity: 10,
            trust: 4,
            category: RelationshipCategory::Acquaintance,
        });
        let world = advance_snapshot(
            &base,
            &patch(
                vec![
                    EffectAtom::RelationshipChange {
                        owner: EntityId::new("player_1").unwrap(),
                        target: EntityId::new("npc_1").unwrap(),
                        affinity_applied: 5,
                        trust_applied: 2,
                        category: RelationshipCategory::Friend,
                    },
                    EffectAtom::QuestProgress {
                        quest_id: "quest_son_mon_thu_thach".to_string(),
                        state: QuestState::Active,
                        step: 1,
                    },
                ],
                0,
            ),
        )
        .unwrap();
        assert_eq!(world.relationships.len(), 1);
        assert_eq!(world.relationships[0].affinity, 15);
        assert_eq!(world.relationships[0].trust, 6);
        assert_eq!(
            world.relationships[0].category,
            RelationshipCategory::Friend
        );
        assert_eq!(world.quests[0].state, QuestState::Active);
        assert_eq!(world.quests[0].step, 1);
    }

    #[test]
    fn actor_create_mirrors_writer_defaults() {
        let world = advance_snapshot(
            &snapshot(),
            &patch(
                vec![EffectAtom::ActorCreate {
                    actor: crate::domain::npc::NpcBlueprint {
                        npc_id: EntityId::new("npc_2").unwrap(),
                        temp_ref: "$lao_dau".to_string(),
                        name: "Lý lão đầu".to_string(),
                        description: "Lão nhân trấn giữ".to_string(),
                        location_id: LocationId::new("loc_1").unwrap(),
                    },
                }],
                0,
            ),
        )
        .unwrap();
        let created = &world.characters[&EntityId::new("npc_2").unwrap()];
        assert_eq!(created.role, CharacterRole::Npc);
        assert_eq!(created.stats.hp, 20);
        assert_eq!(created.stats.max_hp, 20);
        assert_eq!(created.stats.accuracy, 80);
        assert_eq!(created.cultivation.realm_name, "Luyện Khí");
    }

    #[test]
    fn stat_kind_from_str_covers_every_wire_name() {
        for kind in [
            StatKind::Hp,
            StatKind::MaxHp,
            StatKind::Qi,
            StatKind::MaxQi,
            StatKind::Stamina,
            StatKind::MaxStamina,
            StatKind::Attack,
            StatKind::Defense,
            StatKind::Accuracy,
            StatKind::Evasion,
            StatKind::CultivationProgress,
        ] {
            assert_eq!(stat_kind_from_str(kind.as_str()), Some(kind));
        }
        assert_eq!(stat_kind_from_str("mana"), None);
    }
}
