//! Quan hệ xã hội cơ bản (`T26`, `.plan/10`): thiện cảm / tin tưởng / phân loại, và
//! resolver thuần cho thay đổi quan hệ trong một lượt.
//!
//! Bất biến:
//! - `owner != target` — không ai có quan hệ với chính mình.
//! - Mọi giá trị được kẹp vào dải khai báo trong [`RelationshipRules`]; resolver ghi lại
//!   phần **áp dụng thực tế** (sau kẹp) chứ không ghi phần model đề xuất.
//! - Mỗi lượt chỉ được đổi tối đa `max_changes_per_turn` cặp (owner, target) để tránh
//!   model "tát nước theo mưa" hàng loạt.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::domain::action::{ActionResult, ActionStatus};
use crate::domain::errors::DomainError;
use crate::domain::ids::{EntityId, PlanNodeId, RequestId, Revision, validate_control_field};
use crate::domain::outcome::{
    CanonicalPatch, CanonicalReceipt, EffectAtom, EffectCause, ResolvedEffect,
};
use crate::domain::world::WorldSnapshot;

/// Phân loại quan hệ do **luật Rust** suy ra từ (affinity, trust), không lấy từ model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationshipCategory {
    Enemy,
    Rival,
    Acquaintance,
    Friend,
    Ally,
}

impl RelationshipCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Enemy => "enemy",
            Self::Rival => "rival",
            Self::Acquaintance => "acquaintance",
            Self::Friend => "friend",
            Self::Ally => "ally",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "enemy" => Self::Enemy,
            "rival" => Self::Rival,
            "acquaintance" => Self::Acquaintance,
            "friend" => Self::Friend,
            "ally" => Self::Ally,
            _ => return None,
        })
    }

    /// Nhãn hiển thị tiếng Việt cho panel trạng thái.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Enemy => "Thù địch",
            Self::Rival => "Đối thủ",
            Self::Acquaintance => "Quen biết",
            Self::Friend => "Bằng hữu",
            Self::Ally => "Đồng minh",
        }
    }
}

/// Một quan hệ có hướng: `owner` cảm nhận về `target`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Relationship {
    pub owner_id: EntityId,
    pub target_id: EntityId,
    pub affinity: i32,
    pub trust: i32,
    pub category: RelationshipCategory,
}

impl Relationship {
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.owner_id == self.target_id {
            return Err(DomainError::ValidationFailed {
                field: "relationship.owner_id",
                reason: "chủ thể và đối tượng không được trùng nhau".to_string(),
            });
        }
        Ok(())
    }
}

/// Quy tắc quan hệ có version: dải giá trị + ngưỡng phân loại.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipRules {
    pub rules_version: String,
    pub affinity_min: i32,
    pub affinity_max: i32,
    pub trust_min: i32,
    pub trust_max: i32,
    /// Thiện cảm tối thiểu để thành Bằng hữu; thấp hơn `-enemy_threshold` là Thù địch.
    pub friend_threshold: i32,
    pub enemy_threshold: i32,
    pub max_changes_per_turn: usize,
}

impl Default for RelationshipRules {
    fn default() -> Self {
        Self {
            rules_version: "relationship_v1".to_string(),
            affinity_min: -100,
            affinity_max: 100,
            trust_min: 0,
            trust_max: 100,
            friend_threshold: 50,
            enemy_threshold: 40,
            max_changes_per_turn: 3,
        }
    }
}

impl RelationshipRules {
    /// Kiểm tra dải giá trị hợp lệ. `i32::clamp` **panic** khi `min > max`, nên mọi bộ
    /// luật phải được validate trước khi dùng (rule pack do người dùng nạp từ TOML).
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.affinity_min > self.affinity_max {
            return Err(DomainError::ValidationFailed {
                field: "relationship_rules.affinity",
                reason: format!(
                    "affinity_min ({}) lớn hơn affinity_max ({})",
                    self.affinity_min, self.affinity_max
                ),
            });
        }
        if self.trust_min > self.trust_max {
            return Err(DomainError::ValidationFailed {
                field: "relationship_rules.trust",
                reason: format!(
                    "trust_min ({}) lớn hơn trust_max ({})",
                    self.trust_min, self.trust_max
                ),
            });
        }
        if self.max_changes_per_turn == 0 {
            return Err(DomainError::ValidationFailed {
                field: "relationship_rules.max_changes_per_turn",
                reason: "phải lớn hơn 0".to_string(),
            });
        }
        Ok(())
    }

    /// Kẹp một delta trong `[min - current, max - current]` rồi cộng vào giá trị hiện tại.
    ///
    /// Không bao giờ panic: nếu bộ luật bị đảo dải (`min > max`) thì tự chuẩn hoá lại
    /// thay vì để `i32::clamp` panic giữa lượt chơi.
    pub fn apply(&self, current: i32, delta: i32, min: i32, max: i32) -> (i32, i32) {
        let raw = current.saturating_add(delta);
        let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
        let clamped = raw.clamp(lo, hi);
        (clamped, clamped - current)
    }

    /// Phân loại thuần theo (affinity, trust) — một hàm, một nguồn sự thật.
    pub fn classify(&self, affinity: i32, trust: i32) -> RelationshipCategory {
        if affinity <= -self.enemy_threshold || (affinity < 0 && trust == self.trust_min) {
            RelationshipCategory::Enemy
        } else if affinity < 0 {
            RelationshipCategory::Rival
        } else if affinity >= self.friend_threshold && trust >= self.friend_threshold {
            RelationshipCategory::Ally
        } else if affinity >= self.friend_threshold {
            RelationshipCategory::Friend
        } else {
            RelationshipCategory::Acquaintance
        }
    }
}

/// Yêu cầu thay đổi quan hệ (từ resolver hoặc đề xuất model đã được lọc).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RelationshipChange {
    pub owner: EntityId,
    pub target: EntityId,
    pub affinity_delta: i32,
    pub trust_delta: i32,
}

/// Ngữ cảnh resolve một lượt quan hệ.
pub struct RelationshipContext<'a> {
    pub node_id: &'a PlanNodeId,
    pub request_id: &'a RequestId,
    pub base_revision: Revision,
}

/// Kết quả đã áp dụng cho một quan hệ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedRelationship {
    pub owner_id: EntityId,
    pub target_id: EntityId,
    pub affinity_after: i32,
    pub trust_after: i32,
    pub category_after: RelationshipCategory,
}

/// Áp các thay đổi quan hệ trên snapshot, trả patch + kết quả từng cặp.
pub fn resolve_relationship_changes(
    world: &WorldSnapshot,
    rules: &RelationshipRules,
    changes: &[RelationshipChange],
    ctx: &RelationshipContext<'_>,
) -> Result<(CanonicalPatch, Vec<AppliedRelationship>), DomainError> {
    if changes.is_empty() {
        return Err(DomainError::ActionBlocked {
            reason: "Không có thay đổi quan hệ nào để áp".to_string(),
        });
    }
    rules.validate()?;
    let mut seen: BTreeSet<(EntityId, EntityId)> = BTreeSet::new();
    let mut effects = Vec::new();
    let mut applied = Vec::new();
    for (ordinal, change) in changes.iter().enumerate() {
        if !seen.insert((change.owner.clone(), change.target.clone())) {
            return Err(DomainError::ValidationFailed {
                field: "relationship.change",
                reason: format!("trùng cặp quan hệ {}→{}", change.owner, change.target),
            });
        }
        if seen.len() > rules.max_changes_per_turn {
            return Err(DomainError::ValidationFailed {
                field: "relationship.change",
                reason: format!(
                    "tối đa {} thay đổi quan hệ mỗi lượt",
                    rules.max_changes_per_turn
                ),
            });
        }
        if change.owner == change.target {
            return Err(DomainError::ValidationFailed {
                field: "relationship.owner_id",
                reason: "chủ thể và đối tượng không được trùng nhau".to_string(),
            });
        }
        if world.get_character(&change.target).is_none() {
            return Err(DomainError::ActionBlocked {
                reason: format!("Không tìm thấy nhân vật '{}'", change.target),
            });
        }
        let current = world
            .relationship(&change.owner, &change.target)
            .cloned()
            .unwrap_or_else(|| Relationship {
                owner_id: change.owner.clone(),
                target_id: change.target.clone(),
                affinity: 0,
                trust: 0,
                category: rules.classify(0, 0),
            });
        let (affinity_after, affinity_applied) = rules.apply(
            current.affinity,
            change.affinity_delta,
            rules.affinity_min,
            rules.affinity_max,
        );
        let (trust_after, trust_applied) = rules.apply(
            current.trust,
            change.trust_delta,
            rules.trust_min,
            rules.trust_max,
        );
        if affinity_applied == 0 && trust_applied == 0 {
            // Không đổi gì (đã ở biên) → không sinh effect để multiset khớp đề xuất.
            continue;
        }
        let category_after = rules.classify(affinity_after, trust_after);
        effects.push(ResolvedEffect {
            cause: EffectCause::PlanNode(ctx.node_id.clone()),
            ordinal: ordinal as u32,
            atom: EffectAtom::RelationshipChange {
                owner: change.owner.clone(),
                target: change.target.clone(),
                affinity_applied,
                trust_applied,
                category: category_after,
            },
        });
        applied.push(AppliedRelationship {
            owner_id: change.owner.clone(),
            target_id: change.target.clone(),
            affinity_after,
            trust_after,
            category_after,
        });
    }
    if effects.is_empty() {
        return Err(DomainError::ActionBlocked {
            reason: "Mọi thay đổi quan hệ đều đã ở mức tối đa/tối thiểu".to_string(),
        });
    }
    effects.sort();
    for effect in &effects {
        effect.validate()?;
    }
    let patch = CanonicalPatch {
        effects,
        elapsed_game_ms: 0,
        system_blocks: Vec::new(),
    };
    Ok((patch, applied))
}

/// Resolver một lượt "trò chuyện/ứng xử" xác định: chỉ đổi quan hệ giữa người chơi và
/// một NPC cùng địa điểm; trả receipt đầy đủ để engine commit như mọi hành động khác.
pub fn resolve_interaction(
    world: &WorldSnapshot,
    rules: &RelationshipRules,
    actor: &EntityId,
    target: &EntityId,
    affinity_delta: i32,
    trust_delta: i32,
    ctx: &RelationshipContext<'_>,
) -> Result<(CanonicalReceipt, CanonicalPatch, Vec<AppliedRelationship>), DomainError> {
    let who = world
        .get_character(actor)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: "Không tìm thấy nhân vật người chơi".to_string(),
        })?;
    let other = world
        .get_character(target)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Không tìm thấy nhân vật '{}'", target),
        })?;
    if !who.actual_life_state.can_act_normally() {
        return Err(DomainError::ActionBlocked {
            reason: "Nhân vật không còn tỉnh táo để tương tác".to_string(),
        });
    }
    if !other.actual_life_state.can_act_normally() {
        return Err(DomainError::ActionBlocked {
            reason: "Đối tượng không còn tỉnh táo".to_string(),
        });
    }
    if who.location_id != other.location_id {
        return Err(DomainError::ActionBlocked {
            reason: "Đối tượng không ở cùng địa điểm".to_string(),
        });
    }
    let change = RelationshipChange {
        owner: actor.clone(),
        target: target.clone(),
        affinity_delta,
        trust_delta,
    };
    let (patch, applied) = resolve_relationship_changes(world, rules, &[change], ctx)?;
    let summary = applied.first().map_or_else(
        || "Không có thay đổi quan hệ".to_string(),
        |a| {
            format!(
                "Quan hệ với {}: thiện cảm {}, tin tưởng {} ({})",
                a.target_id.as_str(),
                a.affinity_after,
                a.trust_after,
                a.category_after.label()
            )
        },
    );
    let new_revision = ctx.base_revision.checked_next()?;
    let receipt = CanonicalReceipt {
        request_id: ctx.request_id.clone(),
        base_revision: ctx.base_revision,
        new_revision,
        elapsed_game_ms: 0,
        action_result: ActionResult {
            status: ActionStatus::Success,
            summary,
        },
        effects: patch.effects.clone(),
        locked_plan_hash: None,
        rules_version: rules.rules_version.clone(),
    };
    receipt.validate()?;
    Ok((receipt, patch, applied))
}

impl WorldSnapshot {
    /// Tra quan hệ có hướng trong snapshot (đọc từ bảng `relationships` tai revision).
    pub fn relationship(&self, owner: &EntityId, target: &EntityId) -> Option<&Relationship> {
        self.relationships
            .iter()
            .find(|r| &r.owner_id == owner && &r.target_id == target)
    }
}

/// Kiểm tra nhãn phân loại hợp lệ (dùng khi đọc DB).
pub fn validate_category_label(raw: &str) -> Result<RelationshipCategory, DomainError> {
    validate_control_field("relationship.category", raw)?;
    RelationshipCategory::parse(raw).ok_or_else(|| DomainError::ValidationFailed {
        field: "relationship.category",
        reason: format!("phân loại '{raw}' không hợp lệ"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::character::{Character, CharacterRole, CharacterStats, CultivationStage};
    use crate::domain::ids::LocationId;
    use crate::domain::world::{Location, WorldSnapshot};
    use std::collections::BTreeMap;

    fn character(id: &str, loc: &str) -> Character {
        Character {
            id: EntityId::new(id).unwrap(),
            name: id.to_string(),
            role: CharacterRole::Npc,
            age_at_creation: Some(16),
            birth_game_time_ms: Some(0),
            actual_life_state: crate::domain::character::ActualLifeState::Alive,
            location_id: LocationId::new(loc).unwrap(),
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

    fn world(rels: Vec<Relationship>, npc_loc: &str) -> (WorldSnapshot, EntityId) {
        let player = EntityId::new("player_1").unwrap();
        let npc = EntityId::new("npc_1").unwrap();
        let mut characters = BTreeMap::new();
        let mut p = character("player_1", "loc_a");
        p.role = CharacterRole::Player;
        characters.insert(p.id.clone(), p);
        let mut n = character("npc_1", npc_loc);
        n.name = "Sư phụ".into();
        characters.insert(n.id.clone(), n);
        let mut locations = BTreeMap::new();
        locations.insert(
            LocationId::new("loc_a").unwrap(),
            Location {
                id: LocationId::new("loc_a").unwrap(),
                name: "Sơn Môn".into(),
                description: String::new(),
                danger_level: 0,
            },
        );
        let snap = WorldSnapshot {
            save_id: crate::domain::ids::SaveId::new("save_test").unwrap(),
            revision: Revision::new(1),
            requested_revision: Revision::new(1),
            turn_counter: 1,
            game_time_ms: 0,
            world_seed: 0,
            player_character_id: player.clone(),
            characters,
            locations,
            edges: Vec::new(),
            documents: BTreeMap::new(),
            inventory: BTreeMap::new(),
            wallet: BTreeMap::new(),
            relationships: rels,
            quests: Vec::new(),
        };
        (snap, npc)
    }

    fn ctx() -> (PlanNodeId, RequestId) {
        (
            PlanNodeId::new("n1").unwrap(),
            RequestId::new("req_1").unwrap(),
        )
    }

    #[test]
    fn classify_is_monotonic_across_thresholds() {
        let rules = RelationshipRules::default();
        assert_eq!(rules.classify(-100, 0), RelationshipCategory::Enemy);
        assert_eq!(rules.classify(-10, 50), RelationshipCategory::Rival);
        assert_eq!(rules.classify(0, 50), RelationshipCategory::Acquaintance);
        assert_eq!(rules.classify(60, 10), RelationshipCategory::Friend);
        assert_eq!(rules.classify(60, 80), RelationshipCategory::Ally);
    }

    #[test]
    fn apply_clamps_at_both_edges_and_reports_applied_delta() {
        let rules = RelationshipRules::default();
        assert_eq!(rules.apply(95, 20, -100, 100), (100, 5));
        assert_eq!(rules.apply(0, -20, 0, 100), (0, 0));
        assert_eq!(rules.apply(-90, -30, -100, 100), (-100, -10));
        assert_eq!(rules.apply(10, -17, -100, 100), (-7, -17));
    }

    #[test]
    fn resolver_rejects_self_and_unknown_target_and_distant_npc() {
        let (snap, npc) = world(Vec::new(), "loc_a");
        let rules = RelationshipRules::default();
        let (node, req) = ctx();
        let ctx = RelationshipContext {
            node_id: &node,
            request_id: &req,
            base_revision: Revision::new(1),
        };
        let player = snap.player_character_id.clone();
        assert!(
            resolve_interaction(&snap, &rules, &player, &player, 1, 1, &ctx).is_err(),
            "tự quan hệ phải bị chặn"
        );
        let ghost = EntityId::new("npc_ghost").unwrap();
        assert!(resolve_interaction(&snap, &rules, &player, &ghost, 1, 1, &ctx).is_err());
        let (far, far_npc) = world(Vec::new(), "loc_far");
        assert!(resolve_interaction(&far, &rules, &player, &far_npc, 1, 1, &ctx).is_err());
        assert!(resolve_interaction(&snap, &rules, &player, &npc, 1, 1, &ctx).is_ok());
    }

    #[test]
    fn resolver_quota_caps_number_of_pairs_per_turn() {
        let (mut snap, _) = world(Vec::new(), "loc_a");
        let rules = RelationshipRules::default();
        let (node, req) = ctx();
        let ctx = RelationshipContext {
            node_id: &node,
            request_id: &req,
            base_revision: Revision::new(1),
        };
        let player = snap.player_character_id.clone();
        let mut changes = Vec::new();
        for i in 0..4 {
            let id = EntityId::new(format!("npc_x{i}")).unwrap();
            let mut c = character(id.as_str(), "loc_a");
            c.id = id.clone();
            snap.characters.insert(id.clone(), c);
            changes.push(RelationshipChange {
                owner: player.clone(),
                target: id,
                affinity_delta: 5,
                trust_delta: 0,
            });
        }
        let err = resolve_relationship_changes(&snap, &rules, &changes, &ctx).unwrap_err();
        assert_eq!(
            err.code(),
            crate::domain::errors::ErrorCode::ValidationFailed
        );
    }

    #[test]
    fn resolver_is_idempotent_for_same_input_and_patch_sorted() {
        let (snap, npc) = world(Vec::new(), "loc_a");
        let rules = RelationshipRules::default();
        let (node, req) = ctx();
        let ctx = RelationshipContext {
            node_id: &node,
            request_id: &req,
            base_revision: Revision::new(1),
        };
        let player = snap.player_character_id.clone();
        let (r1, p1, a1) = resolve_interaction(&snap, &rules, &player, &npc, 10, 5, &ctx).unwrap();
        let (r2, p2, a2) = resolve_interaction(&snap, &rules, &player, &npc, 10, 5, &ctx).unwrap();
        assert_eq!(r1, r2);
        assert_eq!(p1, p2);
        assert_eq!(a1, a2);
        assert_eq!(p1.effects.len(), 1);
        assert_eq!(a1[0].affinity_after, 10);
        assert_eq!(a1[0].category_after, RelationshipCategory::Acquaintance);
    }

    #[test]
    fn resolver_uses_existing_row_and_no_effect_at_boundary() {
        let existing = Relationship {
            owner_id: EntityId::new("player_1").unwrap(),
            target_id: EntityId::new("npc_1").unwrap(),
            affinity: 100,
            trust: 0,
            category: RelationshipCategory::Friend,
        };
        let (snap, npc) = world(vec![existing], "loc_a");
        let rules = RelationshipRules::default();
        let (node, req) = ctx();
        let ctx = RelationshipContext {
            node_id: &node,
            request_id: &req,
            base_revision: Revision::new(1),
        };
        let player = snap.player_character_id.clone();
        // affinity đã ở trần, trust 0 không cho giảm → không có effect nào.
        assert!(resolve_interaction(&snap, &rules, &player, &npc, 10, -5, &ctx).is_err());
        // Chỉ tăng trust vẫn hợp lệ.
        let (_, patch, applied) =
            resolve_interaction(&snap, &rules, &player, &npc, 0, 5, &ctx).unwrap();
        assert_eq!(patch.effects.len(), 1);
        assert_eq!(applied[0].affinity_after, 100);
        assert_eq!(applied[0].trust_after, 5);
    }

    #[test]
    fn relationship_atom_serializes_as_snake_case_tag() {
        let atom = EffectAtom::RelationshipChange {
            owner: EntityId::new("player_1").unwrap(),
            target: EntityId::new("npc_1").unwrap(),
            affinity_applied: 5,
            trust_applied: 0,
            category: RelationshipCategory::Acquaintance,
        };
        let json = serde_json::to_string(&atom).unwrap();
        assert!(json.contains("relationship_change"), "{json}");
        let back: EffectAtom = serde_json::from_str(&json).unwrap();
        assert_eq!(back, atom);
    }
}
