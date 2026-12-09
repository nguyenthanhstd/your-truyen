//! Sinh NPC theo luật (T24) — thuần domain, 0 I/O.
//!
//! Bất biến:
//! - **ID do Rust cấp**: model/người chơi chỉ được đề xuất NPC bằng temp ref (`$npc_x`);
//!   `assign_npc_id` sinh `npc_<n>` duy nhất trên nền ID đã tồn tại. Model không bao giờ
//!   đặt ID thật.
//! - **Quota theo địa điểm**: mỗi địa điểm có sức chứa NPC (`DEFAULT_NPC_QUOTA`); vượt
//!   quota → `ActionBlocked`, không có NPC "cứu nguy" nào được sinh.
//! - **Rumor không thành fact**: NPC mới chỉ tồn tại dưới dạng thực thể; không có đường
//!   nào ở đây ghi vào bảng fact của thế giới.

use serde::{Deserialize, Serialize};

use crate::domain::character::CharacterRole;
use crate::domain::errors::DomainError;
use crate::domain::ids::{EntityId, LocationId, validate_control_field};
use crate::domain::world::WorldSnapshot;

/// Số NPC tối đa mỗi địa điểm có thể sinh trong lúc chơi.
pub const DEFAULT_NPC_QUOTA: usize = 4;

/// Mô tả NPC do model đề xuất. `temp_ref` là tham chiếu tạm (vd `$npc_1`); không có `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NpcRequest {
    /// Tham chiếu tạm, bắt buộc bắt đầu bằng `$` để đảm bảo ID thật do Rust cấp.
    pub temp_ref: String,
    pub name: String,
    pub description: String,
    pub location_id: LocationId,
}

impl NpcRequest {
    pub fn validate(&self) -> Result<(), DomainError> {
        validate_control_field("npc.temp_ref", &self.temp_ref)?;
        if !self.temp_ref.starts_with('$') || self.temp_ref.trim().len() < 2 {
            return Err(DomainError::ActionBlocked {
                reason: format!(
                    "NPC phải được đề xuất bằng temp ref bắt đầu bằng '$' (nhận '{}')",
                    self.temp_ref
                ),
            });
        }
        for (field, value) in [
            ("npc.name", self.name.as_str()),
            ("npc.description", self.description.as_str()),
        ] {
            validate_control_field(field, value)?;
            if value.trim().is_empty() {
                return Err(DomainError::ValidationFailed {
                    field,
                    reason: "không được rỗng".to_string(),
                });
            }
        }
        Ok(())
    }
}

/// NPC đã được Rust cấp ID và kiểm quota — đủ để writer ghi vào bảng nguồn.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct NpcBlueprint {
    pub npc_id: EntityId,
    pub temp_ref: String,
    pub name: String,
    pub description: String,
    pub location_id: LocationId,
}

impl NpcBlueprint {
    pub fn role(&self) -> CharacterRole {
        CharacterRole::Npc
    }
}

/// Sinh ID duy nhất dạng `npc_<n>`, n là số nhỏ nhất chưa dùng trong snapshot (kể cả các
/// thực thể không phải nhân vật, để không va chạm khóa ngoại của bảng `entities`).
pub fn assign_npc_id(world: &WorldSnapshot, reserved: &[String]) -> EntityId {
    let taken = |candidate: &str| {
        world
            .characters
            .contains_key(&EntityId::new(candidate).expect("npc_<n> hợp lệ"))
            || reserved.iter().any(|r| r == candidate)
    };
    let mut n = 1usize;
    loop {
        let candidate = format!("npc_{n}");
        if !taken(&candidate) {
            return EntityId::new(candidate).expect("npc_<n> hợp lệ");
        }
        n += 1;
    }
}

/// Số NPC hiện có tại một địa điểm (không tính người chơi).
pub fn npc_count_at(world: &WorldSnapshot, location: &LocationId) -> usize {
    world
        .characters
        .values()
        .filter(|c| c.role == CharacterRole::Npc && &c.location_id == location)
        .count()
}

/// Duyệt các yêu cầu sinh NPC, kiểm quota **tính dồn trong cùng lượt**, rồi gán ID.
/// Trả blueprint theo đúng thứ tự yêu cầu.
pub fn plan_npc_creation(
    world: &WorldSnapshot,
    requests: &[NpcRequest],
    quota_per_location: usize,
) -> Result<Vec<NpcBlueprint>, DomainError> {
    // Temp ref trùng trong cùng lượt nghĩa là NPC đã được nêu trước đó → không sinh lại.
    let mut seen_refs: Vec<String> = Vec::new();
    let mut planned_per_location: std::collections::BTreeMap<LocationId, usize> =
        std::collections::BTreeMap::new();
    let mut out = Vec::new();
    for request in requests {
        request.validate()?;
        if seen_refs.contains(&request.temp_ref) {
            continue;
        }
        seen_refs.push(request.temp_ref.clone());
        if world.get_location(&request.location_id).is_none() {
            return Err(DomainError::ActionBlocked {
                reason: format!("Địa điểm '{}' không tồn tại", request.location_id),
            });
        }
        let existing = npc_count_at(world, &request.location_id);
        let planned = *planned_per_location.get(&request.location_id).unwrap_or(&0);
        if existing + planned >= quota_per_location {
            return Err(DomainError::ActionBlocked {
                reason: format!(
                    "Địa điểm '{}' đã đủ {} NPC, không thể sinh thêm",
                    request.location_id, quota_per_location
                ),
            });
        }
        *planned_per_location
            .entry(request.location_id.clone())
            .or_insert(0) += 1;
        let temp_ref = request.temp_ref.clone();
        let npc_id = assign_npc_id(world, &seen_refs);
        seen_refs.push(npc_id.as_str().to_string());
        out.push(NpcBlueprint {
            npc_id,
            temp_ref,
            name: request.name.trim().to_string(),
            description: request.description.trim().to_string(),
            location_id: request.location_id.clone(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use crate::domain::character::{
        ActualLifeState, Character, CharacterRole, CharacterStats, CultivationStage,
    };
    use crate::domain::ids::{Revision, SaveId};
    use crate::domain::world::Location;

    fn npc(n: usize, location: &LocationId) -> Character {
        Character {
            id: EntityId::new(format!("npc_{n}")).unwrap(),
            name: format!("NPC {n}"),
            role: CharacterRole::Npc,
            age_at_creation: None,
            birth_game_time_ms: None,
            actual_life_state: ActualLifeState::Alive,
            location_id: location.clone(),
            level: 1,
            cultivation: CultivationStage {
                realm_id: "qi_refinement".into(),
                realm_name: "Luyện Khí".into(),
                stage: 1,
            },
            stats: CharacterStats {
                hp: 20,
                max_hp: 20,
                qi: 0,
                max_qi: 0,
                stamina: 20,
                max_stamina: 20,
                attack: 2,
                defense: 1,
                accuracy: 1,
                evasion: 1,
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

    fn world_with_npcs(location: &str, count: usize) -> WorldSnapshot {
        let loc = LocationId::new(location).unwrap();
        let mut locations = BTreeMap::new();
        locations.insert(
            loc.clone(),
            Location {
                id: loc.clone(),
                name: location.to_string(),
                description: String::new(),
                danger_level: 0,
            },
        );
        let mut characters = BTreeMap::new();
        for n in 1..=count {
            let c = npc(n, &loc);
            characters.insert(c.id.clone(), c);
        }
        WorldSnapshot {
            save_id: SaveId::new("save_test").unwrap(),
            revision: Revision::new(1),
            requested_revision: Revision::new(1),
            turn_counter: 1,
            game_time_ms: 0,
            world_seed: 0,
            player_character_id: EntityId::new("player_1").unwrap(),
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

    fn req(temp_ref: &str, location: &str) -> NpcRequest {
        NpcRequest {
            temp_ref: temp_ref.to_string(),
            name: "Tán tu".to_string(),
            description: "Kẻ lang bạt".to_string(),
            location_id: LocationId::new(location).unwrap(),
        }
    }

    #[test]
    fn assign_npc_id_skips_existing_entities() {
        let world = world_with_npcs("loc_a", 2);
        let id = assign_npc_id(&world, &[]);
        assert_eq!(id.as_str(), "npc_3");
    }

    #[test]
    fn plan_requires_temp_ref_not_concrete_id() {
        let world = world_with_npcs("loc_a", 0);
        let mut r = req("npc_9", "loc_a");
        r.temp_ref = "npc_9".to_string();
        let err = plan_npc_creation(&world, &[r], 4).unwrap_err();
        assert!(matches!(err, DomainError::ActionBlocked { .. }));
    }

    #[test]
    fn plan_assigns_ids_inside_quota() {
        let world = world_with_npcs("loc_a", 1);
        let out =
            plan_npc_creation(&world, &[req("$n1", "loc_a"), req("$n2", "loc_a")], 4).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].npc_id.as_str(), "npc_2");
        assert_eq!(out[1].npc_id.as_str(), "npc_3");
        assert_eq!(out[1].temp_ref, "$n2");
    }

    #[test]
    fn plan_rejects_when_location_quota_full() {
        let world = world_with_npcs("loc_a", 3);
        let err =
            plan_npc_creation(&world, &[req("$n1", "loc_a"), req("$n2", "loc_a")], 4).unwrap_err();
        match err {
            DomainError::ActionBlocked { reason } => assert!(reason.contains("đủ 4 NPC")),
            other => panic!("nhận {other:?}"),
        }
    }

    #[test]
    fn plan_dedupes_same_temp_ref() {
        let world = world_with_npcs("loc_a", 0);
        let out =
            plan_npc_creation(&world, &[req("$n1", "loc_a"), req("$n1", "loc_a")], 4).unwrap();
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn plan_rejects_unknown_location() {
        let world = world_with_npcs("loc_a", 0);
        let err = plan_npc_creation(&world, &[req("$n1", "loc_ghost")], 4).unwrap_err();
        assert!(matches!(err, DomainError::ActionBlocked { .. }));
    }
}
