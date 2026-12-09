use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::domain::action::ActionResult;
use crate::domain::errors::DomainError;
use crate::domain::ids::{
    EntityId, ItemDefId, LocationId, PlanNodeId, RequestId, Revision, validate_control_field,
};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum EffectCause {
    PlanNode(PlanNodeId),
    ScheduledEvent(u64),
    RuleTrigger(String),
}

impl EffectCause {
    pub fn validate(&self) -> Result<(), DomainError> {
        if let Self::RuleTrigger(rule_name) = self {
            validate_control_field("effect_cause.rule_trigger", rule_name)?;
            if rule_name.trim().is_empty() {
                return Err(DomainError::ValidationFailed {
                    field: "effect_cause.rule_trigger",
                    reason: "không được rỗng".to_string(),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClampReason {
    MaxCap,
    MinZeroFloor,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ResolvedStatDelta {
    pub target: EntityId,
    pub stat: String,
    pub requested_delta: i64,
    pub applied_delta: i64,
    pub clamp_reason: Option<ClampReason>,
}

impl ResolvedStatDelta {
    pub fn validate(&self) -> Result<(), DomainError> {
        validate_control_field("resolved_stat_delta.stat", &self.stat)?;
        if self.stat.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "resolved_stat_delta.stat",
                reason: "tên chỉ số không được rỗng".to_string(),
            });
        }
        match self.clamp_reason {
            None => {
                if self.applied_delta != self.requested_delta {
                    return Err(DomainError::StatInvariantViolation {
                        stat: "resolved_stat_delta",
                        reason: format!(
                            "applied_delta ({}) khác requested_delta ({}) dù clamp_reason = None",
                            self.applied_delta, self.requested_delta
                        ),
                    });
                }
            }
            Some(ClampReason::MaxCap) => {
                if self.requested_delta <= 0
                    || self.applied_delta < 0
                    || self.applied_delta > self.requested_delta
                {
                    return Err(DomainError::StatInvariantViolation {
                        stat: "resolved_stat_delta",
                        reason: format!(
                            "MaxCap không hợp lệ: requested={}, applied={}",
                            self.requested_delta, self.applied_delta
                        ),
                    });
                }
            }
            Some(ClampReason::MinZeroFloor) => {
                if self.requested_delta >= 0
                    || self.applied_delta > 0
                    || self.applied_delta < self.requested_delta
                {
                    return Err(DomainError::StatInvariantViolation {
                        stat: "resolved_stat_delta",
                        reason: format!(
                            "MinZeroFloor không hợp lệ: requested={}, applied={}",
                            self.requested_delta, self.applied_delta
                        ),
                    });
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EffectAtom {
    MoveCharacter {
        actor: EntityId,
        to_location: LocationId,
        duration_ms: u64,
    },
    ConsumeItem {
        owner: EntityId,
        item_def: ItemDefId,
        qty: u32,
    },
    GrantItem {
        owner: EntityId,
        item_def: ItemDefId,
        qty: u32,
    },
    TransferCurrency {
        from: EntityId,
        to: EntityId,
        currency: String,
        amount: i64,
    },
    StatDelta(ResolvedStatDelta),
    /// Trạng thái/bước quest (T25). Chỉ resolver quest phát ra.
    QuestProgress {
        quest_id: String,
        state: crate::domain::quest::QuestState,
        step: u16,
    },
    /// Thay đổi quan hệ xã hội (T26). Giá trị đã kẹp tại resolver; `category` do luật suy ra.
    RelationshipChange {
        owner: EntityId,
        target: EntityId,
        affinity_applied: i32,
        trust_applied: i32,
        category: crate::domain::relationship::RelationshipCategory,
    },
    ApplyEffect {
        target: EntityId,
        effect_def_id: String,
        /// Tag trạng thái do model khai báo (`injured`, `poisoned`, `cổ độc`, …).
        /// Rỗng nghĩa là hiệu ứng chỉ có mã, panel Trạng thái không hiện thêm gì.
        #[serde(default)]
        tags: std::collections::BTreeSet<crate::domain::character::StatusConditionTag>,
        expires_at_ms: u64,
    },
    /// Biến động tồn kho của một `ShopOffer` (T21). Chỉ resolver mua/bán phát ra;
    /// writer tự áp vì model không có quyền quyết định tồn kho cửa hàng.
    ShopStockDelta {
        offer_id: String,
        delta: i64,
    },
    /// Đột phá cảnh giới (T22). Chỉ resolver tu luyện phát ra khi vượt ngưỡng tiến độ.
    ///
    /// Cảnh giới/tầng **suy ra** từ `stage` qua `realm_table`, nên resolver có thể nhảy
    /// nhiều tầng một lúc (kỳ duyên: nuốt linh thảo, nhặt bảo vật thiên địa…) mà không
    /// cần atom riêng.
    CultivationAdvance {
        character: EntityId,
        realm_id: String,
        realm_name: String,
        /// Cấp tu luyện mới (1-based).
        stage: u32,
        progress_after: u64,
    },
    /// Sinh NPC theo luật (T24). `npc_id` do **Rust** cấp từ temp ref của model; model chỉ
    /// được nêu nhân vật, không tự đặt ID.
    ActorCreate {
        actor: crate::domain::npc::NpcBlueprint,
    },
    /// Đổi trạng thái sinh mệnh (NHAT-KY 169). Chỉ **writer** phát ra: máu về 0 thì gục
    /// (bất tỉnh), hồi đủ thì tỉnh lại. Model không có quyền khai atom này — nếu để model
    /// khai, nó sẽ "cho nhân vật chết" hoặc "hồi sinh" tuỳ hứng.
    LifeStateChange {
        character: EntityId,
        state: crate::domain::character::ActualLifeState,
    },
    /// Hồi phục sinh lực/linh khí/thể lực theo thời gian truyện (NHAT-KY 169).
    ///
    /// Ba trường là **lượng hồi đã tính** bởi [`crate::domain::vital_recovery::recover`],
    /// luôn dương; 0 nghĩa là bể đó không đổi. Chỉ writer phát ra vì đó là chuyện của
    /// đồng hồ, không phải của lời kể.
    VitalRecovery {
        character: EntityId,
        hp: u64,
        qi: u64,
        stamina: u64,
    },
}

impl EffectAtom {
    pub fn validate(&self) -> Result<(), DomainError> {
        match self {
            Self::MoveCharacter { .. } => Ok(()),
            Self::ActorCreate { actor } => {
                validate_control_field("effect_atom.npc.temp_ref", &actor.temp_ref)?;
                validate_control_field("effect_atom.npc.name", &actor.name)?;
                validate_control_field("effect_atom.npc.description", &actor.description)?;
                if actor.npc_id.as_str().trim().is_empty() || actor.name.trim().is_empty() {
                    return Err(DomainError::ValidationFailed {
                        field: "effect_atom.npc",
                        reason: "NPC mới phải có ID do Rust cấp và tên không rỗng".to_string(),
                    });
                }
                Ok(())
            }
            Self::ConsumeItem { qty, .. } | Self::GrantItem { qty, .. } => {
                if *qty == 0 {
                    return Err(DomainError::ValidationFailed {
                        field: "effect_atom.qty",
                        reason: "số lượng vật phẩm phải lớn hơn 0".to_string(),
                    });
                }
                Ok(())
            }
            Self::TransferCurrency {
                from,
                to,
                currency,
                amount,
            } => {
                validate_control_field("effect_atom.currency", currency)?;
                if currency.trim().is_empty() {
                    return Err(DomainError::ValidationFailed {
                        field: "effect_atom.currency",
                        reason: "đơn vị tiền tệ không được rỗng".to_string(),
                    });
                }
                if *amount <= 0 {
                    return Err(DomainError::ValidationFailed {
                        field: "effect_atom.amount",
                        reason: "số tiền chuyển phải lớn hơn 0".to_string(),
                    });
                }
                if from == to {
                    return Err(DomainError::ValidationFailed {
                        field: "effect_atom.transfer_currency",
                        reason: "người gửi và người nhận không được trùng nhau".to_string(),
                    });
                }
                Ok(())
            }
            Self::StatDelta(delta) => delta.validate(),
            Self::QuestProgress { quest_id, step, .. } => {
                validate_control_field("effect_atom.quest_id", quest_id)?;
                if quest_id.trim().is_empty() || *step == 0 {
                    return Err(DomainError::ValidationFailed {
                        field: "effect_atom.quest_progress",
                        reason: "quest_id không rỗng và step phải từ 1".to_string(),
                    });
                }
                Ok(())
            }
            Self::RelationshipChange {
                owner,
                target,
                affinity_applied,
                trust_applied,
                ..
            } => {
                if owner == target {
                    return Err(DomainError::ValidationFailed {
                        field: "effect_atom.relationship_change",
                        reason: "chủ thể và đối tượng không được trùng nhau".to_string(),
                    });
                }
                if *affinity_applied == 0 && *trust_applied == 0 {
                    return Err(DomainError::ValidationFailed {
                        field: "effect_atom.relationship_change",
                        reason: "thay đổi quan hệ không được rỗng".to_string(),
                    });
                }
                Ok(())
            }
            Self::ApplyEffect {
                effect_def_id,
                tags,
                ..
            } => {
                validate_control_field("effect_atom.effect_def_id", effect_def_id)?;
                if effect_def_id.trim().is_empty() {
                    return Err(DomainError::ValidationFailed {
                        field: "effect_atom.effect_def_id",
                        reason: "mã hiệu ứng không được rỗng".to_string(),
                    });
                }
                if tags.iter().any(|tag| !tag.is_wire_safe()) {
                    return Err(DomainError::ValidationFailed {
                        field: "effect_atom.tags",
                        reason: "tag trạng thái không được rỗng hoặc chứa ký tự điều khiển"
                            .to_string(),
                    });
                }
                Ok(())
            }
            Self::ShopStockDelta { offer_id, delta } => {
                validate_control_field("effect_atom.offer_id", offer_id)?;
                if offer_id.trim().is_empty() {
                    return Err(DomainError::ValidationFailed {
                        field: "effect_atom.offer_id",
                        reason: "mã offer không được rỗng".to_string(),
                    });
                }
                if *delta == 0 {
                    return Err(DomainError::ValidationFailed {
                        field: "effect_atom.shop_stock_delta",
                        reason: "biến động tồn kho phải khác 0".to_string(),
                    });
                }
                Ok(())
            }
            Self::CultivationAdvance {
                realm_id,
                realm_name,
                stage,
                ..
            } => {
                validate_control_field("effect_atom.realm_id", realm_id)?;
                validate_control_field("effect_atom.realm_name", realm_name)?;
                if *stage == 0 {
                    return Err(DomainError::ValidationFailed {
                        field: "effect_atom.cultivation_advance",
                        reason: "cảnh giới đột phá phải từ 1".to_string(),
                    });
                }
                Ok(())
            }
            // Hai atom dưới đây chỉ writer phát ra, nên phần kiểm tra ở đây chỉ cần chặn
            // giá trị vô nghĩa — không cần đối chiếu với đề xuất của model.
            Self::LifeStateChange { .. } => Ok(()),
            Self::VitalRecovery {
                hp, qi, stamina, ..
            } => {
                if *hp == 0 && *qi == 0 && *stamina == 0 {
                    return Err(DomainError::ValidationFailed {
                        field: "effect_atom.vital_recovery",
                        reason: "hồi phục phải hồi được ít nhất một chỉ số".to_string(),
                    });
                }
                Ok(())
            }
        }
    }
}

/// Bao gói mọi hiệu lực kèm nguồn gốc và thứ tự phase để đối chiếu multiset 1-1.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ResolvedEffect {
    pub cause: EffectCause,
    pub ordinal: u32,
    pub atom: EffectAtom,
}

impl ResolvedEffect {
    pub fn validate(&self) -> Result<(), DomainError> {
        self.cause.validate()?;
        self.atom.validate()
    }
}

/// Hiệu lực do writer tự áp từ receipt mà **không** đòi model đề xuất (hạch toán nội bộ):
/// chuyển tiền ra/vào quỹ hệ thống, biến động tồn kho cửa hàng, đột phá cảnh giới.
/// Verifier bỏ qua các mục này khi đối chiếu 1-1.
pub fn is_writer_internal(atom: &EffectAtom) -> bool {
    match atom {
        EffectAtom::TransferCurrency { from, to, .. } => {
            from.as_str() == crate::domain::quest::SYSTEM_TREASURY_ENTITY
                || to.as_str() == crate::domain::quest::SYSTEM_TREASURY_ENTITY
        }
        // Model không có quyền quyết định tồn kho cửa hàng hay cảnh giới tu luyện:
        // hai loại này do resolver Rust tính từ luật rồi writer ghi thẳng.
        EffectAtom::ShopStockDelta { .. } | EffectAtom::CultivationAdvance { .. } => true,
        // Trạng thái sinh mệnh và hồi phục theo thời gian là chuyện của Rust: máu về 0 thì
        // gục, đủ giờ thì hồi. Model không được khai (NHAT-KY 169).
        EffectAtom::LifeStateChange { .. } | EffectAtom::VitalRecovery { .. } => true,
        _ => false,
    }
}

pub fn effects_match_multiset(canonical: &[ResolvedEffect], proposed: &[ResolvedEffect]) -> bool {
    if canonical.len() != proposed.len() {
        return false;
    }
    let mut canonical_counts: BTreeMap<&ResolvedEffect, usize> = BTreeMap::new();
    for effect in canonical {
        *canonical_counts.entry(effect).or_insert(0) += 1;
    }
    let mut proposed_counts: BTreeMap<&ResolvedEffect, usize> = BTreeMap::new();
    for effect in proposed {
        *proposed_counts.entry(effect).or_insert(0) += 1;
    }
    canonical_counts == proposed_counts
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NarrativeBlockKind {
    Scene,
    Action,
    Dialogue,
    Thought,
    Inference,
    Hypothetical,
    System,
}

impl NarrativeBlockKind {
    /// Nhãn tiếng Việt dùng ở UI, export transcript và test.
    pub const fn label_vi(self) -> &'static str {
        match self {
            Self::Scene => "Cảnh",
            Self::Action => "Hành động",
            Self::Dialogue => "Thoại",
            Self::Thought => "Suy nghĩ",
            Self::Inference => "Suy luận",
            Self::Hypothetical => "Giả định",
            Self::System => "Hệ thống",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReaderVisibility {
    PlayerScene,
    Omniscient,
    Restricted,
}

impl ReaderVisibility {
    /// Nhãn tiếng Việt dùng trong bản export toàn tri.
    pub const fn label_vi(self) -> &'static str {
        match self {
            Self::PlayerScene => "cảnh người chơi",
            Self::Omniscient => "toàn tri",
            Self::Restricted => "giới hạn",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EpistemicStatus {
    Fact,
    CharacterBelief,
    Rumor,
    Hypothetical,
    Unknown,
}

impl EpistemicStatus {
    /// Nhãn tiếng Việt dùng trong bản export toàn tri.
    pub const fn label_vi(self) -> &'static str {
        match self {
            Self::Fact => "sự thật",
            Self::CharacterBelief => "niềm tin nhân vật",
            Self::Rumor => "lời đồn",
            Self::Hypothetical => "giả định",
            Self::Unknown => "chưa rõ",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NarrativeBlock {
    pub id: String,
    pub kind: NarrativeBlockKind,
    pub speaker_id: Option<EntityId>,
    pub channel: Option<String>,
    pub text: String,
    pub reader_visibility: ReaderVisibility,
    pub epistemic_status: EpistemicStatus,
    pub known_by_entity_ids: BTreeSet<EntityId>,
}

impl NarrativeBlock {
    pub fn validate(&self) -> Result<(), DomainError> {
        validate_control_field("narrative_block.id", &self.id)?;
        if self.id.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "narrative_block.id",
                reason: "id block không được rỗng".to_string(),
            });
        }
        if let Some(channel) = &self.channel {
            validate_control_field("narrative_block.channel", channel)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalPatch {
    pub effects: Vec<ResolvedEffect>,
    pub elapsed_game_ms: u64,
    pub system_blocks: Vec<NarrativeBlock>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalReceipt {
    pub request_id: RequestId,
    pub base_revision: Revision,
    pub new_revision: Revision,
    pub elapsed_game_ms: u64,
    pub action_result: ActionResult,
    pub effects: Vec<ResolvedEffect>,
    pub locked_plan_hash: Option<[u8; 32]>,
    pub rules_version: String,
}

impl CanonicalReceipt {
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.new_revision < self.base_revision {
            return Err(DomainError::ValidationFailed {
                field: "canonical_receipt.new_revision",
                reason: format!(
                    "new_revision ({}) nhỏ hơn base_revision ({})",
                    self.new_revision, self.base_revision
                ),
            });
        }
        validate_control_field("canonical_receipt.rules_version", &self.rules_version)?;
        if self.rules_version.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "canonical_receipt.rules_version",
                reason: "rules_version không được rỗng".to_string(),
            });
        }
        let mut seen_sources: BTreeSet<(&EffectCause, u32)> = BTreeSet::new();
        for effect in &self.effects {
            effect.validate()?;
            if !seen_sources.insert((&effect.cause, effect.ordinal)) {
                return Err(DomainError::DuplicateEffectSource {
                    detail: format!("{:?}#{}", effect.cause, effect.ordinal),
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::errors::ErrorCode;

    #[test]
    fn resolved_stat_delta_validation_checks_clamp_consistency() {
        let target = EntityId::new("player_1").unwrap();

        let bad_unclamped = ResolvedStatDelta {
            target: target.clone(),
            stat: "hp".to_string(),
            requested_delta: 25,
            applied_delta: 10,
            clamp_reason: None,
        };
        assert_eq!(
            bad_unclamped.validate().unwrap_err().code(),
            ErrorCode::StatInvariantViolation
        );

        let bad_max_cap = ResolvedStatDelta {
            target: target.clone(),
            stat: "hp".to_string(),
            requested_delta: -5,
            applied_delta: 0,
            clamp_reason: Some(ClampReason::MaxCap),
        };
        assert_eq!(
            bad_max_cap.validate().unwrap_err().code(),
            ErrorCode::StatInvariantViolation
        );

        let good_max_cap = ResolvedStatDelta {
            target: target.clone(),
            stat: "hp".to_string(),
            requested_delta: 25,
            applied_delta: 10,
            clamp_reason: Some(ClampReason::MaxCap),
        };
        assert!(good_max_cap.validate().is_ok());

        let good_floor = ResolvedStatDelta {
            target,
            stat: "hp".to_string(),
            requested_delta: -25,
            applied_delta: -10,
            clamp_reason: Some(ClampReason::MinZeroFloor),
        };
        assert!(good_floor.validate().is_ok());
    }

    #[test]
    fn effect_atom_validation_rejects_zero_qty_and_self_currency_transfer() {
        let owner = EntityId::new("player_1").unwrap();
        let other = EntityId::new("npc_1").unwrap();
        let item = ItemDefId::new("item_med_x").unwrap();

        assert_eq!(
            EffectAtom::ConsumeItem {
                owner: owner.clone(),
                item_def: item.clone(),
                qty: 0,
            }
            .validate()
            .unwrap_err()
            .code(),
            ErrorCode::ValidationFailed
        );

        assert_eq!(
            EffectAtom::GrantItem {
                owner: owner.clone(),
                item_def: item,
                qty: 0,
            }
            .validate()
            .unwrap_err()
            .code(),
            ErrorCode::ValidationFailed
        );

        assert_eq!(
            EffectAtom::TransferCurrency {
                from: owner.clone(),
                to: other.clone(),
                currency: "linh_thach".to_string(),
                amount: 0,
            }
            .validate()
            .unwrap_err()
            .code(),
            ErrorCode::ValidationFailed
        );

        assert_eq!(
            EffectAtom::TransferCurrency {
                from: owner.clone(),
                to: owner,
                currency: "linh_thach".to_string(),
                amount: 10,
            }
            .validate()
            .unwrap_err()
            .code(),
            ErrorCode::ValidationFailed
        );
    }

    #[test]
    fn effects_match_multiset_distinguishes_cause_ordinal_and_non_cancelling_deltas() {
        let player = EntityId::new("player_1").unwrap();
        let n1 = PlanNodeId::new("n1").unwrap();
        let n2 = PlanNodeId::new("n2").unwrap();

        let e1 = ResolvedEffect {
            cause: EffectCause::PlanNode(n1.clone()),
            ordinal: 0,
            atom: EffectAtom::StatDelta(ResolvedStatDelta {
                target: player.clone(),
                stat: "hp".to_string(),
                requested_delta: 10,
                applied_delta: 10,
                clamp_reason: None,
            }),
        };
        let e2 = ResolvedEffect {
            cause: EffectCause::PlanNode(n1.clone()),
            ordinal: 1,
            atom: EffectAtom::StatDelta(ResolvedStatDelta {
                target: player.clone(),
                stat: "hp".to_string(),
                requested_delta: -10,
                applied_delta: -10,
                clamp_reason: None,
            }),
        };

        assert!(effects_match_multiset(
            &[e1.clone(), e2.clone()],
            &[e2.clone(), e1.clone()]
        ));

        let different_cause = ResolvedEffect {
            cause: EffectCause::PlanNode(n2),
            ..e1.clone()
        };
        assert!(!effects_match_multiset(
            &[e1.clone(), e2.clone()],
            &[different_cause, e2.clone()]
        ));

        let different_ordinal = ResolvedEffect {
            ordinal: 9,
            ..e1.clone()
        };
        assert!(!effects_match_multiset(
            std::slice::from_ref(&e1),
            &[different_ordinal]
        ));

        // Cancelling deltas (+10 and -10) MUST NOT match an empty slice (RV09).
        assert!(!effects_match_multiset(&[e1, e2], &[]));
    }

    #[test]
    fn narrative_block_deterministic_known_by_order_and_validation() {
        let mut known_a = BTreeSet::new();
        known_a.insert(EntityId::new("npc_b").unwrap());
        known_a.insert(EntityId::new("npc_a").unwrap());

        let mut known_b = BTreeSet::new();
        known_b.insert(EntityId::new("npc_a").unwrap());
        known_b.insert(EntityId::new("npc_b").unwrap());

        let block_a = NarrativeBlock {
            id: "blk_1".to_string(),
            kind: NarrativeBlockKind::Scene,
            speaker_id: None,
            channel: Some("scene".to_string()),
            text: "Trúc Lâm yên tĩnh.".to_string(),
            reader_visibility: ReaderVisibility::PlayerScene,
            epistemic_status: EpistemicStatus::Fact,
            known_by_entity_ids: known_a,
        };
        let block_b = NarrativeBlock {
            known_by_entity_ids: known_b,
            ..block_a.clone()
        };

        assert!(block_a.validate().is_ok());
        assert_eq!(
            serde_json::to_string(&block_a).unwrap(),
            serde_json::to_string(&block_b).unwrap()
        );

        let empty_id_block = NarrativeBlock {
            id: "  ".to_string(),
            ..block_a.clone()
        };
        assert_eq!(
            empty_id_block.validate().unwrap_err().code(),
            ErrorCode::ValidationFailed
        );

        let ctrl_channel_block = NarrativeBlock {
            channel: Some("bad\nchan".to_string()),
            ..block_a
        };
        assert_eq!(
            ctrl_channel_block.validate().unwrap_err().code(),
            ErrorCode::InvalidControlCharInControlField
        );
    }
}
