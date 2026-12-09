//! Tuyến nhiệm vụ mẫu (`T25`, `.plan/10`): định nghĩa quest nhiều bước, trạng thái tiến
//! trình theo revision, và resolver thuần cho hành động nhận/tiến bước/nộp nhiệm vụ.
//!
//! Bất biến:
//! - Quest chỉ tiến một bước mỗi lần gọi; không nhảy cóc bước.
//! - Thưởng chỉ trao **một lần** khi chuyển sang `Completed`; mọi lần gọi lại là lỗi
//!   `ActionBlocked` (không sinh hiệu ứng trùng).
//! - Thất bại (`Failed`) không chặn đường tiếp tục: quest có `retryable` cho phép nhận lại.
//! - Mọi ID được tham chiếu (địa điểm, NPC, vật phẩm thưởng) được kiểm tra tồn tại trước
//!   khi commit để lore không trỏ vào thứ không có.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::domain::action::{ActionResult, ActionStatus};
use crate::domain::errors::DomainError;
use crate::domain::ids::{EntityId, ItemDefId, LocationId, PlanNodeId, RequestId, Revision};
use crate::domain::outcome::{
    CanonicalPatch, CanonicalReceipt, EffectAtom, EffectCause, ResolvedEffect,
};
use crate::domain::world::WorldSnapshot;

/// Trạng thái của một quest trong thế giới.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestState {
    NotStarted,
    Active,
    /// Bước cuối đã làm xong nhưng chưa nộp.
    ReadyToTurnIn,
    Completed,
    Failed,
}

impl QuestState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotStarted => "not_started",
            Self::Active => "active",
            Self::ReadyToTurnIn => "ready_to_turn_in",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "not_started" => Self::NotStarted,
            "active" => Self::Active,
            "ready_to_turn_in" => Self::ReadyToTurnIn,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            _ => return None,
        })
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::NotStarted => "Chưa nhận",
            Self::Active => "Đang làm",
            Self::ReadyToTurnIn => "Sẵn sàng nộp",
            Self::Completed => "Hoàn thành",
            Self::Failed => "Thất bại",
        }
    }
}

/// Phần thưởng trao một lần khi hoàn thành.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestReward {
    pub item_def: Option<ItemDefId>,
    pub quantity: u32,
    pub currency: Option<String>,
    pub amount: i64,
}

impl QuestReward {
    pub const fn none() -> Self {
        Self {
            item_def: None,
            quantity: 0,
            currency: None,
            amount: 0,
        }
    }

    pub fn validate(&self) -> Result<(), DomainError> {
        if self.item_def.is_some() && self.quantity == 0 {
            return Err(DomainError::ValidationFailed {
                field: "quest.reward.quantity",
                reason: "vật phẩm thưởng phải có số lượng > 0".to_string(),
            });
        }
        if let Some(currency) = &self.currency
            && (self.amount <= 0 || currency.trim().is_empty())
        {
            return Err(DomainError::ValidationFailed {
                field: "quest.reward.amount",
                reason: "tiền thưởng phải > 0 và có đơn vị".to_string(),
            });
        }
        Ok(())
    }
}

/// Định nghĩa quest (dữ liệu template / DB), bất biến sau khi tạo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestDefinition {
    pub quest_id: String,
    pub title: String,
    /// Các bước mô tả (theo thứ tự); bước cuối xong thì sang `ReadyToTurnIn`.
    pub steps: Vec<String>,
    /// NPC giao nhiệm vụ (phải tồn tại trong thế giới).
    pub giver_id: Option<EntityId>,
    /// Nơi nộp (phải tồn tại trong thế giới lẫn snapshot).
    pub turn_in_location: Option<LocationId>,
    pub reward: QuestReward,
    /// Thất bại có thể nhận lại hay không.
    pub retryable: bool,
}

impl QuestDefinition {
    pub fn step_count(&self) -> u16 {
        self.steps.len().max(1) as u16
    }

    pub fn validate(&self) -> Result<(), DomainError> {
        crate::domain::ids::validate_control_field("quest.quest_id", &self.quest_id)?;
        if self.quest_id.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "quest.quest_id",
                reason: "quest_id không được rỗng".to_string(),
            });
        }
        if self.steps.is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "quest.steps",
                reason: "quest phải có ít nhất một bước".to_string(),
            });
        }
        self.reward.validate()
    }
}

/// Tiến trình một quest lưu theo thời gian (`quests` table).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestProgress {
    pub quest_id: String,
    pub state: QuestState,
    /// Bước đang làm: 1..=step_count.
    pub step: u16,
}

impl QuestProgress {
    pub fn validate(&self, definition: &QuestDefinition) -> Result<(), DomainError> {
        if self.step == 0 || self.step > definition.step_count() {
            return Err(DomainError::ValidationFailed {
                field: "quest.step",
                reason: format!(
                    "bước {} ngoài phạm vi 1..={}",
                    self.step,
                    definition.step_count()
                ),
            });
        }
        Ok(())
    }
}

/// Danh mục quest mẫu: định nghĩa + tiến trình hiện tại tại revision của snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuestCatalog {
    pub definitions: BTreeMap<String, QuestDefinition>,
}

impl QuestCatalog {
    pub fn get(&self, quest_id: &str) -> Option<&QuestDefinition> {
        self.definitions.get(quest_id)
    }

    /// Gắn tuyến quest mẫu vào **thế giới thật** đang chơi (`NHAT-KY 115`).
    ///
    /// `tu_tien_default()` trỏ cứng vào ID của seed mẫu (`npc_002`, `loc_sect_gate`). Bản
    /// lưu do người chơi tạo có thể dùng ID khác (`npc_1`, `loc_1`), khiến
    /// `resolve_quest_action` từ chối bằng `NPC giao nhiệm vụ 'npc_002' không tồn tại`.
    /// Hàm này giữ nguyên ID khi chúng tồn tại, còn không thì gán NPC/địa điểm thật:
    /// - người giao = NPC đầu tiên trong thế giới;
    /// - nơi nộp = địa điểm của người giao (fallback: địa điểm đầu tiên).
    pub fn bind_to_world(&self, world: &WorldSnapshot) -> Self {
        let first_npc = world
            .characters
            .values()
            .find(|c| c.role == crate::domain::character::CharacterRole::Npc)
            .map(|c| (c.id.clone(), c.location_id.clone()));
        let first_location = world.locations.keys().next().cloned();
        let mut definitions = self.definitions.clone();
        for def in definitions.values_mut() {
            if let Some(giver) = &def.giver_id
                && world.get_character(giver).is_some()
            {
                continue;
            }
            let Some((npc_id, npc_loc)) = first_npc.clone() else {
                // Thế giới chưa có NPC: giữ nguyên để resolver báo lỗi rõ ràng.
                continue;
            };
            def.giver_id = Some(npc_id);
            let location_ok = def
                .turn_in_location
                .as_ref()
                .is_some_and(|loc| world.get_location(loc).is_some());
            if !location_ok {
                def.turn_in_location = world
                    .get_location(&npc_loc)
                    .map(|_| npc_loc)
                    .or(first_location.clone());
            }
        }
        Self { definitions }
    }

    /// Tuyến quest mẫu của rule pack "tu tiên cơ bản" (T25): 4 bước xuyên địa điểm, NPC
    /// động cơ là đệ tử trực cổng ở Ngoại Viện, nộp tại Sơn Môn. Lore chỉ trỏ ID thật của
    /// seed thế giới mẫu (`npc_002`, `loc_sect_gate`).
    pub fn tu_tien_default() -> Self {
        let mut definitions = BTreeMap::new();
        let quest = QuestDefinition {
            quest_id: "quest_son_mon_thu_thach".to_string(),
            title: "Thử thách Sơn Môn".to_string(),
            steps: vec![
                "Lắng nghe lời dặn của đệ tử trực cổng".to_string(),
                "Đi tới Ngoại Viện quan sát".to_string(),
                "Trở về Sơn Môn báo cáo".to_string(),
                "Nhận phần thưởng từ trưởng môn".to_string(),
            ],
            giver_id: Some(EntityId::new("npc_002").unwrap()),
            turn_in_location: Some(LocationId::new("loc_sect_gate").unwrap()),
            reward: QuestReward {
                item_def: Some(ItemDefId::new("item_hoi_linh_dan").unwrap()),
                quantity: 2,
                currency: Some(crate::domain::item::DEFAULT_CURRENCY.to_string()),
                amount: 20,
            },
            retryable: true,
        };
        definitions.insert(quest.quest_id.clone(), quest);
        Self { definitions }
    }
}

/// Hành động quest xác định (routed từ văn bản người chơi).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestAction {
    Accept { quest_id: String },
    Advance { quest_id: String },
    TurnIn { quest_id: String },
}

pub struct QuestContext<'a> {
    pub node_id: &'a PlanNodeId,
    pub request_id: &'a RequestId,
    pub base_revision: Revision,
}

/// Resolve một hành động quest trên snapshot; trả receipt/patch chuẩn + trạng thái mới.
pub fn resolve_quest_action(
    world: &WorldSnapshot,
    catalog: &QuestCatalog,
    actor: &EntityId,
    action: &QuestAction,
    ctx: &QuestContext<'_>,
) -> Result<(CanonicalReceipt, CanonicalPatch, QuestProgress), DomainError> {
    let who = world
        .get_character(actor)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: "Không tìm thấy nhân vật người chơi".to_string(),
        })?;
    if !who.actual_life_state.can_act_normally() {
        return Err(DomainError::ActionBlocked {
            reason: "Nhân vật không còn tỉnh táo để làm nhiệm vụ".to_string(),
        });
    }
    let quest_id = match action {
        QuestAction::Accept { quest_id }
        | QuestAction::Advance { quest_id }
        | QuestAction::TurnIn { quest_id } => quest_id,
    };
    let def = catalog
        .get(quest_id)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: format!("Không có nhiệm vụ '{quest_id}'"),
        })?;
    def.validate()?;
    // ID tham chiếu phải tồn tại trong thế giới (lore không trỏ vào hư không).
    if let Some(giver) = &def.giver_id
        && world.get_character(giver).is_none()
    {
        return Err(DomainError::ActionBlocked {
            reason: format!("NPC giao nhiệm vụ '{giver}' không tồn tại"),
        });
    }
    if let Some(loc) = &def.turn_in_location
        && world.get_location(loc).is_none()
    {
        return Err(DomainError::ActionBlocked {
            reason: format!("Địa điểm nộp '{loc}' không tồn tại"),
        });
    }
    // Danh mục vật phẩm thuộc writer (`item_definitions`); resolver chỉ chặn mã rỗng.
    if let Some(reward_item) = &def.reward.item_def
        && reward_item.as_str().trim().is_empty()
    {
        return Err(DomainError::ValidationFailed {
            field: "quest.reward.item_def",
            reason: "mã vật phẩm thưởng không được rỗng".to_string(),
        });
    }

    let current = world
        .quest_progress(quest_id)
        .cloned()
        .unwrap_or(QuestProgress {
            quest_id: quest_id.clone(),
            state: QuestState::NotStarted,
            step: 1,
        });

    let mut effects: Vec<EffectAtom> = Vec::new();
    let (next_state, next_step, summary) = match action {
        QuestAction::Accept { .. } => match current.state {
            QuestState::NotStarted => (
                QuestState::Active,
                1,
                format!("Nhận nhiệm vụ '{}'", def.title),
            ),
            QuestState::Failed if def.retryable => (
                QuestState::Active,
                1,
                format!("Nhận lại nhiệm vụ '{}' sau thất bại", def.title),
            ),
            QuestState::Active | QuestState::ReadyToTurnIn => {
                return Err(DomainError::ActionBlocked {
                    reason: "Nhiệm vụ đã nhận từ trước".to_string(),
                });
            }
            QuestState::Completed => {
                return Err(DomainError::ActionBlocked {
                    reason: "Nhiệm vụ đã hoàn thành".to_string(),
                });
            }
            QuestState::Failed => {
                return Err(DomainError::ActionBlocked {
                    reason: "Nhiệm vụ đã thất bại và không thể nhận lại".to_string(),
                });
            }
        },
        QuestAction::Advance { .. } => match current.state {
            QuestState::Active if current.step >= def.step_count() => (
                QuestState::ReadyToTurnIn,
                current.step,
                format!("Đã xong bước cuối của '{}', có thể nộp", def.title),
            ),
            QuestState::Active => (
                QuestState::Active,
                current.step + 1,
                format!(
                    "Nhiệm vụ '{}': bước {}/{}",
                    def.title,
                    current.step + 1,
                    def.step_count()
                ),
            ),
            QuestState::ReadyToTurnIn => {
                return Err(DomainError::ActionBlocked {
                    reason: "Nhiệm vụ đã sẵn sàng nộp".to_string(),
                });
            }
            _ => {
                return Err(DomainError::ActionBlocked {
                    reason: "Phải nhận nhiệm vụ trước khi làm bước".to_string(),
                });
            }
        },
        QuestAction::TurnIn { .. } => {
            if current.state != QuestState::ReadyToTurnIn {
                return Err(DomainError::ActionBlocked {
                    reason: "Nhiệm vụ chưa xong các bước để nộp".to_string(),
                });
            }
            if let Some(loc) = &def.turn_in_location
                && &who.location_id != loc
            {
                return Err(DomainError::ActionBlocked {
                    reason: format!("Phải tới '{loc}' để nộp nhiệm vụ"),
                });
            }
            if let Some(item) = &def.reward.item_def
                && def.reward.quantity > 0
            {
                effects.push(EffectAtom::GrantItem {
                    owner: actor.clone(),
                    item_def: item.clone(),
                    qty: def.reward.quantity,
                });
            }
            if let (Some(currency), amount) = (&def.reward.currency, def.reward.amount)
                && amount > 0
            {
                // Thưởng tiền do "thế giới" trao: chuyển từ quỹ hệ thống tới người chơi.
                effects.push(EffectAtom::TransferCurrency {
                    from: EntityId::new(SYSTEM_TREASURY_ENTITY).expect("static entity id"),
                    to: actor.clone(),
                    currency: currency.clone(),
                    amount,
                });
            }
            (
                QuestState::Completed,
                current.step,
                format!("Hoàn thành nhiệm vụ '{}'", def.title),
            )
        }
    };

    let mut progress = QuestProgress {
        quest_id: quest_id.clone(),
        state: next_state,
        step: next_step,
    };
    progress.validate(def)?;
    // QuestProgress luôn đứng đầu patch để writer ghi trạng thái trước thưởng.
    let mut all = vec![ResolvedEffect {
        cause: EffectCause::PlanNode(ctx.node_id.clone()),
        ordinal: 0,
        atom: EffectAtom::QuestProgress {
            quest_id: quest_id.clone(),
            state: progress.state,
            step: progress.step,
        },
    }];
    for (i, atom) in effects.into_iter().enumerate() {
        all.push(ResolvedEffect {
            cause: EffectCause::PlanNode(ctx.node_id.clone()),
            ordinal: (i + 1) as u32,
            atom,
        });
    }
    all.sort();
    for effect in &all {
        effect.validate()?;
    }
    let patch = CanonicalPatch {
        effects: all,
        elapsed_game_ms: 0,
        system_blocks: Vec::new(),
    };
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
        rules_version: QUESTS_RULES_VERSION.to_string(),
    };
    receipt.validate()?;
    // Đảm bảo progress khớp effect đã ghi.
    if let EffectAtom::QuestProgress { state, step, .. } = &patch.effects[0].atom {
        progress.state = *state;
        progress.step = *step;
    }
    Ok((receipt, patch, progress))
}

pub const QUESTS_RULES_VERSION: &str = "quest_v1";
/// Chủ sở hữu "quỹ hệ thống" trao thưởng tiền (entity được seed ở bootstrap).
pub const SYSTEM_TREASURY_ENTITY: &str = "entity_system_treasury";

impl WorldSnapshot {
    /// Tiến trình quest tại revision của snapshot.
    pub fn quest_progress(&self, quest_id: &str) -> Option<&QuestProgress> {
        self.quests.iter().find(|q| q.quest_id == quest_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::character::{
        ActualLifeState, Character, CharacterRole, CharacterStats, CultivationStage,
    };
    use crate::domain::ids::SaveId;
    use crate::domain::world::Location;
    use std::collections::BTreeMap;

    fn character(id: &str, loc: &str) -> Character {
        Character {
            id: EntityId::new(id).unwrap(),
            name: id.to_string(),
            role: CharacterRole::Npc,
            age_at_creation: Some(16),
            birth_game_time_ms: Some(0),
            actual_life_state: ActualLifeState::Alive,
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

    fn world(quests: Vec<QuestProgress>, player_loc: &str) -> WorldSnapshot {
        let mut characters = BTreeMap::new();
        let mut p = character("player_1", player_loc);
        p.role = CharacterRole::Player;
        characters.insert(p.id.clone(), p);
        let mut giver = character("npc_002", "loc_sect_gate");
        giver.name = "Trưởng môn".into();
        characters.insert(giver.id.clone(), giver);
        let mut locations = BTreeMap::new();
        for id in ["loc_sect_gate", "loc_outer_courtyard"] {
            locations.insert(
                LocationId::new(id).unwrap(),
                Location {
                    id: LocationId::new(id).unwrap(),
                    name: id.into(),
                    description: String::new(),
                    danger_level: 0,
                },
            );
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
            quests,
        }
    }

    fn ctx() -> (PlanNodeId, RequestId) {
        (
            PlanNodeId::new("n1").unwrap(),
            RequestId::new("req_q").unwrap(),
        )
    }

    fn progress(state: QuestState, step: u16) -> QuestProgress {
        QuestProgress {
            quest_id: "quest_son_mon_thu_thach".into(),
            state,
            step,
        }
    }

    #[test]
    fn default_quest_references_existing_seed_ids() {
        let catalog = QuestCatalog::tu_tien_default();
        let def = catalog.get("quest_son_mon_thu_thach").unwrap();
        def.validate().unwrap();
        assert!((3..=5).contains(&def.steps.len()));
        assert!(def.giver_id.is_some());
        assert!(def.turn_in_location.is_some());
    }

    /// Bản lưu do người chơi tạo dùng ID khác seed mẫu (`npc_1`/`loc_1`). Trước bản sửa,
    /// thao tác "Nhận nhiệm vụ" trả `NPC giao nhiệm vụ 'npc_002' không tồn tại`.
    #[test]
    fn bind_to_world_rebinds_missing_giver_and_turn_in_location() {
        let mut w = world(Vec::new(), "loc_1");
        w.characters.remove(&EntityId::new("npc_002").unwrap());
        let mut npc = character("npc_1", "loc_1");
        npc.name = "Lý lão đầu".into();
        w.characters.insert(npc.id.clone(), npc);
        w.locations
            .remove(&LocationId::new("loc_sect_gate").unwrap());
        w.locations
            .remove(&LocationId::new("loc_outer_courtyard").unwrap());
        w.locations.insert(
            LocationId::new("loc_1").unwrap(),
            Location {
                id: LocationId::new("loc_1").unwrap(),
                name: "Thanh Vân Trấn".into(),
                description: String::new(),
                danger_level: 1,
            },
        );

        // Chưa gắn: resolver từ chối đúng như lỗi gặp khi test thật.
        let raw = QuestCatalog::tu_tien_default();
        let (node, req) = ctx();
        let c = QuestContext {
            node_id: &node,
            request_id: &req,
            base_revision: Revision::new(1),
        };
        let err = resolve_quest_action(
            &w,
            &raw,
            &EntityId::new("player_1").unwrap(),
            &QuestAction::Accept {
                quest_id: "quest_son_mon_thu_thach".into(),
            },
            &c,
        )
        .unwrap_err();
        assert!(format!("{err}").contains("npc_002"), "got {err}");

        // Sau khi gắn vào thế giới thật: nhận được nhiệm vụ.
        let bound = raw.bind_to_world(&w);
        let def = bound.get("quest_son_mon_thu_thach").unwrap();
        assert_eq!(def.giver_id, Some(EntityId::new("npc_1").unwrap()));
        assert_eq!(
            def.turn_in_location,
            Some(LocationId::new("loc_1").unwrap())
        );
        let (_, _, p) = resolve_quest_action(
            &w,
            &bound,
            &EntityId::new("player_1").unwrap(),
            &QuestAction::Accept {
                quest_id: "quest_son_mon_thu_thach".into(),
            },
            &c,
        )
        .unwrap();
        assert_eq!(p.state, QuestState::Active);
    }

    /// Thế giới của seed mẫu đã có đúng ID: không được đổi gì.
    #[test]
    fn bind_to_world_keeps_references_when_they_exist() {
        let w = world(Vec::new(), "loc_sect_gate");
        let bound = QuestCatalog::tu_tien_default().bind_to_world(&w);
        let def = bound.get("quest_son_mon_thu_thach").unwrap();
        assert_eq!(def.giver_id, Some(EntityId::new("npc_002").unwrap()));
        assert_eq!(
            def.turn_in_location,
            Some(LocationId::new("loc_sect_gate").unwrap())
        );
    }

    #[test]
    fn happy_path_accept_advance_turn_in_grants_reward_once() {
        let catalog = QuestCatalog::tu_tien_default();
        let (node, req) = ctx();
        let c = QuestContext {
            node_id: &node,
            request_id: &req,
            base_revision: Revision::new(1),
        };
        let actor = EntityId::new("player_1").unwrap();
        let mut w = world(Vec::new(), "loc_sect_gate");
        let (_, _, p) = resolve_quest_action(
            &w,
            &catalog,
            &actor,
            &QuestAction::Accept {
                quest_id: "quest_son_mon_thu_thach".into(),
            },
            &c,
        )
        .unwrap();
        assert_eq!(p.state, QuestState::Active);
        w.quests = vec![p];
        for _ in 0..4 {
            let (_, _, p) = resolve_quest_action(
                &w,
                &catalog,
                &actor,
                &QuestAction::Advance {
                    quest_id: "quest_son_mon_thu_thach".into(),
                },
                &c,
            )
            .unwrap();
            w.quests = vec![p];
        }
        assert_eq!(w.quests[0].state, QuestState::ReadyToTurnIn);
        let (receipt, patch, p) = resolve_quest_action(
            &w,
            &catalog,
            &actor,
            &QuestAction::TurnIn {
                quest_id: "quest_son_mon_thu_thach".into(),
            },
            &c,
        )
        .unwrap();
        assert_eq!(p.state, QuestState::Completed);
        let grant = patch
            .effects
            .iter()
            .filter(|e| matches!(e.atom, EffectAtom::GrantItem { .. }))
            .count();
        let money = patch
            .effects
            .iter()
            .filter(|e| matches!(e.atom, EffectAtom::TransferCurrency { .. }))
            .count();
        assert_eq!((grant, money), (1, 1));
        assert_eq!(receipt.new_revision, Revision::new(2));
        w.quests = vec![p];
        // Không thể nộp lần hai → không sinh thưởng trùng.
        assert!(
            resolve_quest_action(
                &w,
                &catalog,
                &actor,
                &QuestAction::TurnIn {
                    quest_id: "quest_son_mon_thu_thach".into(),
                },
                &c,
            )
            .is_err()
        );
    }

    #[test]
    fn cannot_advance_before_accept_or_skip_steps() {
        let catalog = QuestCatalog::tu_tien_default();
        let (node, req) = ctx();
        let c = QuestContext {
            node_id: &node,
            request_id: &req,
            base_revision: Revision::new(1),
        };
        let actor = EntityId::new("player_1").unwrap();
        let w = world(Vec::new(), "loc_sect_gate");
        assert!(
            resolve_quest_action(
                &w,
                &catalog,
                &actor,
                &QuestAction::Advance {
                    quest_id: "quest_son_mon_thu_thach".into()
                },
                &c,
            )
            .is_err()
        );
        let w = world(vec![progress(QuestState::Active, 1)], "loc_sect_gate");
        let (_, _, p) = resolve_quest_action(
            &w,
            &catalog,
            &actor,
            &QuestAction::Advance {
                quest_id: "quest_son_mon_thu_thach".into(),
            },
            &c,
        )
        .unwrap();
        assert_eq!(p.step, 2, "chỉ tiến đúng một bước");
    }

    #[test]
    fn turn_in_requires_correct_location() {
        let catalog = QuestCatalog::tu_tien_default();
        let (node, req) = ctx();
        let c = QuestContext {
            node_id: &node,
            request_id: &req,
            base_revision: Revision::new(1),
        };
        let actor = EntityId::new("player_1").unwrap();
        let w = world(
            vec![progress(QuestState::ReadyToTurnIn, 4)],
            "loc_outer_courtyard",
        );
        assert!(
            resolve_quest_action(
                &w,
                &catalog,
                &actor,
                &QuestAction::TurnIn {
                    quest_id: "quest_son_mon_thu_thach".into()
                },
                &c,
            )
            .is_err()
        );
    }

    #[test]
    fn failed_retryable_quest_can_be_reaccepted() {
        let catalog = QuestCatalog::tu_tien_default();
        let (node, req) = ctx();
        let c = QuestContext {
            node_id: &node,
            request_id: &req,
            base_revision: Revision::new(1),
        };
        let actor = EntityId::new("player_1").unwrap();
        let w = world(vec![progress(QuestState::Failed, 2)], "loc_sect_gate");
        let (_, _, p) = resolve_quest_action(
            &w,
            &catalog,
            &actor,
            &QuestAction::Accept {
                quest_id: "quest_son_mon_thu_thach".into(),
            },
            &c,
        )
        .unwrap();
        assert_eq!(p.state, QuestState::Active);
        assert_eq!(p.step, 1);
    }

    #[test]
    fn quest_progress_atom_roundtrips_and_validation() {
        let atom = EffectAtom::QuestProgress {
            quest_id: "quest_a".into(),
            state: QuestState::Active,
            step: 2,
        };
        atom.validate().unwrap();
        let json = serde_json::to_string(&atom).unwrap();
        assert!(json.contains("quest_progress"));
        let back: EffectAtom = serde_json::from_str(&json).unwrap();
        assert_eq!(back, atom);
        assert!(
            EffectAtom::QuestProgress {
                quest_id: "quest_a".into(),
                state: QuestState::Active,
                step: 0,
            }
            .validate()
            .is_err()
        );
    }
}
