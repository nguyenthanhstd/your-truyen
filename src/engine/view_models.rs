use std::path::PathBuf;

use crate::domain::ids::{RequestId, Revision, SaveId, TurnId};
use crate::domain::outcome::NarrativeBlockKind;
use crate::domain::world::NarrationPerspective;
use crate::engine::bootstrap::{
    DifficultyPreset, WorldBootstrapService, WorldDraft, WorldDraftPreview,
};
use crate::engine::events::{TurnPhase, UserFacingError};
use crate::engine::prologue::OpeningScene;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NarrativeBlockView {
    pub id: String,
    pub kind: NarrativeBlockKind,
    pub speaker_label: Option<String>,
    pub channel: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnView {
    pub turn_id: TurnId,
    pub request_id: RequestId,
    pub revision: Revision,
    pub player_summary: String,
    pub blocks: Vec<NarrativeBlockView>,
    pub elapsed_game_ms: u64,
    /// Mốc thời gian truyện 24 giờ của lượt này, vd `Ngày 2 lúc 14h05`.
    ///
    /// Suy ra từ `game_time_ms` tích luỹ sau khi commit, không phải từ `elapsed_game_ms`
    /// của riêng lượt: hai lượt liên tiếp phải nối tiếp nhau trên cùng một đồng hồ.
    pub clock_label: String,
    /// Câu người chơi đã gõ cho lượt này, lấy từ `messages(role='player')`.
    ///
    /// Rỗng khi lượt do hệ thống sinh (mở đầu, tự động tiến trình) — bảng `messages` chỉ
    /// có dòng `player` khi `text_original` không rỗng.
    pub player_input: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressLogEntryView {
    pub sequence: u64,
    pub phase: TurnPhase,
    pub loop_flag: Option<String>,
    pub summary: String,
}

/// Kết quả một truy vấn phụ (giả định / ngoài truyện) đang hiển thị tạm trong khung chat
/// (T65). **Không** phải lượt đã commit: không có `turn_id`/revision mới, và biến mất khi
/// lượt kế tiếp được ghi hoặc người chơi đóng khối.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuxiliaryResultView {
    pub request_id: RequestId,
    /// Nhãn tiếng Việt của phạm vi: "Mô phỏng thử" hoặc "Ngoài truyện".
    pub scope_label: String,
    pub blocks: Vec<NarrativeBlockView>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveViewModel {
    pub save_id: SaveId,
    pub title: String,
    pub revision: Revision,
    pub player_name: String,
    pub realm_label: String,
    pub location_name: String,
    pub hp: u64,
    pub max_hp: u64,
    pub qi: u64,
    pub max_qi: u64,
    pub stamina: u64,
    pub max_stamina: u64,
    pub recent_turns: Vec<TurnView>,
    /// Cảnh mở đầu dẫn truyện, dựng tất định từ dữ liệu bản lưu (không phải một lượt đã
    /// commit nên không đụng `turn_counter`). `None` khi backend không có dữ liệu thế giới.
    pub opening_scene: Option<OpeningScene>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppViewModel {
    pub active_save: Option<SaveViewModel>,
    pub turns: Vec<TurnView>,
    pub draft_preview: Option<TurnView>,
    pub progress_logs: Vec<ProgressLogEntryView>,
    pub active_phase: TurnPhase,
    pub last_error: Option<UserFacingError>,
    pub status_message: String,
    /// Panel trạng thái/túi đồ tại đúng revision của transcript (T27); None khi chưa có bản lưu.
    pub status_panel: Option<StatusPanelView>,
    /// Bản xem trước nhập lore đang chờ người chơi xác nhận (T33).
    pub lore_import_preview: Option<LoreImportPreviewView>,
    /// Danh sách bản lưu trên đĩa (T35).
    pub saves: Vec<SaveSummaryView>,
    /// Kết quả truy vấn phụ (giả định/ngoài truyện) đang hiển thị tạm (T65). Không commit.
    pub auxiliary_result: Option<AuxiliaryResultView>,
    /// Cảnh mở đầu dẫn truyện vẽ ở đầu transcript, dựng tất định từ dữ liệu bản lưu.
    pub opening_scene: Option<OpeningScene>,
}

impl Default for AppViewModel {
    fn default() -> Self {
        Self {
            active_save: None,
            turns: Vec::new(),
            draft_preview: None,
            progress_logs: Vec::new(),
            active_phase: TurnPhase::Idle,
            last_error: None,
            status_message: "Chưa mở màn chơi — nhấn Gửi hoặc tải bản lưu mẫu.".to_string(),
            status_panel: None,
            lore_import_preview: None,
            saves: Vec::new(),
            auxiliary_result: None,
            opening_scene: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldDraftRequest {
    pub selected_template: String,
    pub world_name: String,
    pub player_name: String,
    pub lore_description: String,
    pub tone: String,
    pub selected_preset: DifficultyPreset,
    pub narration_perspective: NarrationPerspective,
    pub world_seed: Option<u64>,
    pub use_ai_generator: bool,
    pub requested_mechanisms: Vec<String>,
}

impl WorldDraftRequest {
    pub fn build_template_draft(&self) -> Result<WorldDraft, String> {
        if self.player_name.trim().is_empty() {
            return Err("Tên nhân vật không được để trống".to_string());
        }
        if self.world_name.trim().is_empty() {
            return Err("Tên thế giới không được để trống".to_string());
        }

        let mut draft = WorldBootstrapService::create_template_draft(&self.selected_template);
        draft.world_name = self.world_name.clone();
        draft.lore_summary = self.lore_description.clone();
        if !self.tone.trim().is_empty() {
            draft.tone = self.tone.clone();
        }
        draft.difficulty_preset = self.selected_preset;
        draft.narration_perspective = self.narration_perspective;
        if let Some(seed) = self.world_seed {
            draft.world_seed = seed;
        }
        if let Some(ref mut player) = draft.player {
            player.name = self.player_name.clone();
        }
        draft.requested_mechanisms = self.requested_mechanisms.clone();
        draft.validate().map_err(|e| e.to_string())?;
        Ok(draft)
    }
}

#[derive(Debug, Clone)]
pub struct WorldCreationViewModel {
    pub selected_template: String,
    pub world_name: String,
    pub player_name: String,
    pub lore_description: String,
    pub tone: String,
    pub selected_preset: DifficultyPreset,
    pub narration_perspective: NarrationPerspective,
    pub world_seed: Option<u64>,
    pub use_ai_generator: bool,
    pub requested_mechanisms: Vec<String>,
    pub active_draft_request_id: Option<RequestId>,
    pub active_operation_id: Option<uuid::Uuid>,
    pub candidate_save_id: Option<SaveId>,
    pub draft: Option<Box<WorldDraft>>,
    pub preview: Option<Box<WorldDraftPreview>>,
    pub is_generating: bool,
    pub is_confirming: bool,
    pub inline_error: Option<String>,
}

impl Default for WorldCreationViewModel {
    fn default() -> Self {
        Self {
            selected_template: "Mặc định".to_string(),
            world_name: "Thế Giới Tu Tiên Mới".to_string(),
            player_name: "Lâm Phong".to_string(),
            lore_description: "Khởi đầu từ một tán tu vô danh.".to_string(),
            tone: "xianxia".to_string(),
            selected_preset: DifficultyPreset::Normal,
            narration_perspective: NarrationPerspective::SecondPersonLimited,
            world_seed: None,
            use_ai_generator: false,
            requested_mechanisms: Vec::new(),
            active_draft_request_id: None,
            active_operation_id: None,
            candidate_save_id: None,
            draft: None,
            preview: None,
            is_generating: false,
            is_confirming: false,
            inline_error: None,
        }
    }
}

impl WorldCreationViewModel {
    pub fn select_template(&mut self, template_name: &str) {
        self.selected_template = template_name.to_string();
        match template_name {
            "Tu Tiên Cổ Điển" => {
                self.world_name = "Thế Giới Tu Tiên Cổ Điển".to_string();
                self.lore_description =
                    "Đại lục Cửu Châu, linh khí tràn trề, tông môn san sát.".to_string();
                self.tone = "xianxia".to_string();
            }
            "Hắc Ám Tu Chân" => {
                self.world_name = "Hắc Ám Tu Chân Giới".to_string();
                self.lore_description =
                    "Ma đạo hoành hành, tài nguyên khan hiếm, nhân tâm hiểm ác.".to_string();
                self.tone = "dark_xianxia".to_string();
            }
            _ => {
                self.world_name = "Thế Giới Tu Tiên Mặc Định".to_string();
                self.lore_description =
                    "Khởi đầu con đường trường sinh tại Thanh Vân Tông.".to_string();
                self.tone = "xianxia".to_string();
            }
        }
        self.preview = None;
        self.draft = None;
        self.inline_error = None;
        self.active_operation_id = None;
        self.candidate_save_id = None;
    }

    pub fn to_request(&self) -> WorldDraftRequest {
        WorldDraftRequest {
            selected_template: self.selected_template.clone(),
            world_name: self.world_name.clone(),
            player_name: self.player_name.clone(),
            lore_description: self.lore_description.clone(),
            tone: self.tone.clone(),
            selected_preset: self.selected_preset,
            narration_perspective: self.narration_perspective,
            world_seed: self.world_seed,
            use_ai_generator: self.use_ai_generator,
            requested_mechanisms: self.requested_mechanisms.clone(),
        }
    }

    pub fn build_template_draft(&self) -> Result<WorldDraft, String> {
        self.to_request().build_template_draft()
    }

    pub fn submit_draft(&mut self) -> Result<WorldDraft, String> {
        let draft = match self.build_template_draft() {
            Ok(d) => d,
            Err(err) => {
                self.inline_error = Some(err.clone());
                return Err(err);
            }
        };

        match draft.generate_preview() {
            Ok(prev) => {
                self.draft = Some(Box::new(draft.clone()));
                self.preview = Some(Box::new(prev));
                self.inline_error = None;
                self.active_operation_id = None;
                self.candidate_save_id = None;
                Ok(draft)
            }
            Err(e) => {
                let err = e.to_string();
                self.inline_error = Some(err.clone());
                Err(err)
            }
        }
    }

    pub fn begin_generate(&mut self, request_id: RequestId) -> Result<WorldDraftRequest, String> {
        if self.player_name.trim().is_empty() {
            let err = "Tên nhân vật không được để trống".to_string();
            self.inline_error = Some(err.clone());
            return Err(err);
        }
        if self.world_name.trim().is_empty() {
            let err = "Tên thế giới không được để trống".to_string();
            self.inline_error = Some(err.clone());
            return Err(err);
        }

        self.is_generating = true;
        self.inline_error = None;
        self.active_draft_request_id = Some(request_id);
        self.preview = None;
        self.draft = None;
        self.active_operation_id = None;
        self.candidate_save_id = None;
        Ok(self.to_request())
    }

    pub fn apply_preview(&mut self, draft: WorldDraft, preview: WorldDraftPreview) {
        self.is_generating = false;
        self.active_draft_request_id = None;
        self.draft = Some(Box::new(draft));
        self.preview = Some(Box::new(preview));
        self.inline_error = None;
    }

    pub fn begin_confirm(&mut self) -> Option<(SaveId, uuid::Uuid, WorldDraft)> {
        if self.is_confirming || self.is_generating {
            return None;
        }
        let draft = self.draft.as_ref()?.as_ref().clone();

        self.is_confirming = true;
        self.inline_error = None;
        let save_id = self
            .candidate_save_id
            .get_or_insert_with(SaveId::generate)
            .clone();
        let operation_id = *self
            .active_operation_id
            .get_or_insert_with(uuid::Uuid::new_v4);
        Some((save_id, operation_id, draft))
    }

    pub fn apply_failure(&mut self, error_msg: String) {
        self.is_generating = false;
        self.is_confirming = false;
        self.active_draft_request_id = None;
        self.inline_error = Some(error_msg);
    }

    pub fn cancel(&mut self) {
        self.is_generating = false;
        self.is_confirming = false;
        self.active_draft_request_id = None;
        self.active_operation_id = None;
        self.candidate_save_id = None;
        self.preview = None;
        self.draft = None;
        self.inline_error = None;
    }
}

/// Panel trạng thái/túi đồ (T27): chỉ dữ liệu đã lọc cho người chơi từ snapshot thật.
/// Không chứa JSON nội bộ; mọi giá trị đều có nhãn hiển thị tiếng Việt.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StatusPanelView {
    /// Revision mà panel đọc — phải khớp revision của transcript đang hiển thị.
    pub revision: Revision,
    pub player_name: String,
    pub realm_label: String,
    pub location_name: String,
    pub hp: u64,
    pub max_hp: u64,
    pub qi: u64,
    pub max_qi: u64,
    pub stamina: u64,
    pub max_stamina: u64,
    /// Tuổi nhân vật chính; `None` khi bản lưu cũ chưa từng ghi tuổi.
    pub age: Option<u32>,
    /// Kỹ năng đã học tại `revision`. Nạp từ bảng năng lực, không suy ra từ snapshot,
    /// nên caller phải truyền vào bằng [`Self::with_skills`].
    pub skills: Vec<SkillView>,
    /// Bốn thuộc tính gốc kiểu MU Online — người chơi cộng điểm vào đây.
    pub strength: u64,
    pub agility: u64,
    pub vitality: u64,
    pub energy: u64,
    /// Điểm thuộc tính chưa tiêu (5 điểm mỗi cấp).
    pub unspent_points: u64,
    /// Nhân vật bị thiên đạo đánh dấu: khoá cảnh giới ở Luyện Khí nhưng cấp không trần.
    pub is_heaven_enemy: bool,
    /// Dòng trạng thái hiện tại, vd "Bình thường" / "Trúng độc (còn 11 giờ)".
    pub status_line: String,
    /// Mốc thời gian truyện 24 giờ hiện tại, vd `Ngày 1 lúc 13h20`.
    pub clock_label: String,
    /// Tiến độ cảnh giới (điểm) và ngưỡng đột phá kế tiếp (0 = tối đa cảnh giới).
    pub cultivation_progress: u64,
    pub cultivation_next_threshold: u64,
    pub currency_label: String,
    pub currency_balance: i64,
    pub items: Vec<InventoryItemView>,
    pub npcs_here: Vec<NpcPresenceView>,
    /// Quan hệ của người chơi (T27/T26), sắp theo độ thân thiết giảm dần.
    pub relationships: Vec<RelationshipView>,
    /// Nhiệm vụ đang theo (T27/T25), bỏ nhiệm vụ đã hoàn tất/thất bại.
    pub quests: Vec<QuestTrackerView>,
}

/// Một kỹ năng đã học của người chơi, kèm trạng thái hiện tại.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillView {
    pub name: String,
    /// Nhãn tiếng Việt của `character_abilities.state`.
    pub state_label: String,
}

/// Một quan hệ có hướng của người chơi với một NPC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipView {
    pub target_id: String,
    pub target_name: String,
    pub category_label: String,
    pub affinity: i32,
    pub trust: i32,
}

/// Một nhiệm vụ đang theo dõi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestTrackerView {
    pub quest_id: String,
    pub title: String,
    pub state_label: String,
    pub step: u16,
    pub step_count: u16,
    pub current_step: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventoryItemView {
    pub item_def_id: String,
    pub name: String,
    pub description: String,
    pub quantity: u32,
    pub category_label: String,
    pub usable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpcPresenceView {
    pub character_id: String,
    pub name: String,
    pub life_label: String,
}

const CATEGORY_LABELS: &[(&str, &str)] = &[
    ("consumable", "Đan dược"),
    ("weapon", "Vũ khí"),
    ("armor", "Giáp"),
    ("artifact", "Pháp bảo"),
    ("material", "Nguyên liệu"),
    ("quest", "Nhiệm vụ"),
];

impl StatusPanelView {
    /// Dựng panel từ snapshot tại `revision` của người chơi. Catalog là dữ liệu tĩnh
    /// đọc từ DB; vật phẩm không có định nghĩa vẫn hiển thị bằng mã để không "biến mất".
    pub fn from_world(
        world: &crate::domain::world::WorldSnapshot,
        catalog: &crate::domain::item::ItemCatalog,
        cultivation: &crate::domain::cultivation_resolver::CultivationRules,
    ) -> Result<Self, String> {
        Self::from_world_with_quests(
            world,
            catalog,
            cultivation,
            &crate::domain::quest::QuestCatalog::default(),
        )
    }

    /// Như [`Self::from_world`] nhưng có danh mục nhiệm vụ để hiện tiêu đề/bước dạng chữ.
    pub fn from_world_with_quests(
        world: &crate::domain::world::WorldSnapshot,
        catalog: &crate::domain::item::ItemCatalog,
        _cultivation: &crate::domain::cultivation_resolver::CultivationRules,
        quests: &crate::domain::quest::QuestCatalog,
    ) -> Result<Self, String> {
        let player = world
            .characters
            .get(&world.player_character_id)
            .ok_or_else(|| "Không tìm thấy nhân vật chính trong snapshot".to_string())?;
        let location_name = world
            .locations
            .get(&player.location_id)
            .map(|l| l.name.clone())
            .unwrap_or_else(|| "Không rõ địa điểm".to_string());
        let items = world
            .inventory
            .iter()
            .filter(|(_, qty)| **qty > 0)
            .map(|(id, qty)| match catalog.definitions.get(id) {
                Some(def) => InventoryItemView {
                    item_def_id: id.as_str().to_string(),
                    name: def.name.clone(),
                    description: def.description.clone(),
                    quantity: *qty,
                    category_label: category_label(def.category),
                    usable: def.is_consumable(),
                },
                None => InventoryItemView {
                    item_def_id: id.as_str().to_string(),
                    name: id.as_str().to_string(),
                    description: String::new(),
                    quantity: *qty,
                    category_label: "Không rõ".to_string(),
                    usable: false,
                },
            })
            .collect();
        let npcs_here = world
            .characters
            .values()
            .filter(|c| {
                c.role == crate::domain::character::CharacterRole::Npc
                    && c.location_id == player.location_id
                    && c.actual_life_state != crate::domain::character::ActualLifeState::Dead
            })
            .map(|c| NpcPresenceView {
                character_id: c.id.as_str().to_string(),
                name: c.name.clone(),
                life_label: life_label(c.actual_life_state).to_string(),
            })
            .collect();
        let mut relationships: Vec<RelationshipView> = world
            .relationships
            .iter()
            .filter(|r| r.owner_id == world.player_character_id)
            .map(|r| RelationshipView {
                target_id: r.target_id.as_str().to_string(),
                target_name: world
                    .characters
                    .get(&r.target_id)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| r.target_id.as_str().to_string()),
                category_label: r.category.label().to_string(),
                affinity: r.affinity,
                trust: r.trust,
            })
            .collect();
        relationships.sort_by(|a, b| {
            b.affinity
                .cmp(&a.affinity)
                .then_with(|| b.trust.cmp(&a.trust))
                .then_with(|| a.target_id.cmp(&b.target_id))
        });
        let mut tracked: Vec<QuestTrackerView> = world
            .quests
            .iter()
            .filter(|q| {
                !matches!(
                    q.state,
                    crate::domain::quest::QuestState::Completed
                        | crate::domain::quest::QuestState::Failed
                )
            })
            .map(|q| {
                let definition = quests.get(&q.quest_id);
                let step_count = definition.map_or(0, |d| d.steps.len() as u16);
                let current_step = definition
                    .and_then(|d| d.steps.get(q.step.saturating_sub(1) as usize))
                    .cloned()
                    .unwrap_or_default();
                QuestTrackerView {
                    quest_id: q.quest_id.clone(),
                    title: definition
                        .map(|d| d.title.clone())
                        .unwrap_or_else(|| q.quest_id.clone()),
                    state_label: quest_state_label(q.state).to_string(),
                    step: q.step,
                    step_count,
                    current_step,
                }
            })
            .collect();
        tracked.sort_by(|a, b| a.quest_id.cmp(&b.quest_id));
        let currency = crate::domain::item_resolver::default_currency();
        Ok(Self {
            revision: world.revision,
            player_name: player.name.clone(),
            realm_label: crate::domain::realm_table::label(
                player.cultivation.stage,
                player.is_heaven_enemy,
            ),
            location_name,
            hp: player.stats.hp,
            max_hp: player.stats.max_hp,
            qi: player.stats.qi,
            max_qi: player.stats.max_qi,
            stamina: player.stats.stamina,
            max_stamina: player.stats.max_stamina,
            age: player.age_at_creation,
            skills: Vec::new(),
            strength: player.stats.strength,
            agility: player.stats.agility,
            vitality: player.stats.vitality,
            energy: player.stats.energy,
            unspent_points: player.stats.unspent_points,
            is_heaven_enemy: player.is_heaven_enemy,
            status_line: {
                let base =
                    crate::domain::status_effects_line::describe_player(player, world.game_time_ms);
                // Trạng thái sinh mệnh (`alive`/`unconscious`/`dead`) sống trong cột riêng
                // của `characters`, không phải trong `status_effects` — nên nếu chỉ đọc
                // hiệu ứng trạng thái thì người chơi gục tại chỗ vẫn thấy "Bình thường"
                // (NHAT-KY 169). Ghép vào cùng một dòng để UI chỉ có một chỗ phải đọc.
                if player.actual_life_state == crate::domain::character::ActualLifeState::Alive {
                    base
                } else {
                    format!("{} — {}", life_label(player.actual_life_state), base)
                }
            },
            clock_label: crate::domain::game_clock::format_clock(world.game_time_ms),
            cultivation_progress: player.stats.cultivation_progress,
            cultivation_next_threshold: crate::domain::level_curve::need(player.cultivation.stage),
            currency_label: currency_name(currency),
            currency_balance: world.wallet.get(currency).copied().unwrap_or(0),
            items,
            npcs_here,
            relationships,
            quests: tracked,
        })
    }

    /// Gắn danh sách kỹ năng đã học — dữ liệu nằm ở bảng năng lực, không có trong
    /// [`crate::domain::world::WorldSnapshot`], nên caller (đang giữ `Connection`) đọc rồi truyền vào.
    #[must_use]
    pub fn with_skills(mut self, skills: Vec<SkillView>) -> Self {
        self.skills = skills;
        self
    }
}

fn life_label(state: crate::domain::character::ActualLifeState) -> &'static str {
    use crate::domain::character::ActualLifeState;
    match state {
        ActualLifeState::Alive => "Còn sống",
        ActualLifeState::Unconscious => "Bất tỉnh",
        ActualLifeState::Dead => "Đã chết",
    }
}

fn quest_state_label(state: crate::domain::quest::QuestState) -> &'static str {
    match state {
        crate::domain::quest::QuestState::NotStarted => "Chưa nhận",
        crate::domain::quest::QuestState::Active => "Đang làm",
        crate::domain::quest::QuestState::ReadyToTurnIn => "Đủ điều kiện nộp",
        crate::domain::quest::QuestState::Completed => "Hoàn thành",
        crate::domain::quest::QuestState::Failed => "Thất bại",
    }
}

fn category_label(category: crate::domain::item::ItemCategory) -> String {
    let raw = serde_json::to_value(category)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    CATEGORY_LABELS
        .iter()
        .find(|(k, _)| *k == raw)
        .map(|(_, v)| (*v).to_string())
        .unwrap_or(raw)
}

fn currency_name(code: &str) -> String {
    if code == crate::domain::item::DEFAULT_CURRENCY {
        "Linh thạch".to_string()
    } else {
        code.to_string()
    }
}

/// Kết quả một lần export Markdown (T33) để UI hiển thị.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportResultView {
    pub save_id: SaveId,
    pub dest_dir: PathBuf,
    pub source_revision: Revision,
    pub file_count: usize,
    pub total_bytes: u64,
}

/// Bản xem trước nhập lore (T33). Không phải state — chỉ là dữ liệu để người chơi quyết định.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoreImportPreviewView {
    pub save_id: SaveId,
    pub source_dir: PathBuf,
    pub source_revision: Revision,
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub removed: Vec<String>,
}

impl LoreImportPreviewView {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.modified.is_empty() && self.removed.is_empty()
    }

    pub fn changed_count(&self) -> usize {
        self.added.len() + self.modified.len() + self.removed.len()
    }
}

/// Kết quả một lần nhập lore đã commit (T33).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoreImportResultView {
    pub save_id: SaveId,
    pub revision: Revision,
    pub added: usize,
    pub modified: usize,
    pub removed: usize,
}

/// Một dòng trong danh sách bản lưu (T35). Đọc từ `save_meta` + `world_settings.world_name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveSummaryView {
    pub save_id: SaveId,
    pub title: String,
    pub revision: Revision,
    pub turn_counter: u64,
    /// `root` | `before_turn_choice` | `committed_snapshot` | `imported_zip` (`.plan/26` §5).
    pub branch_kind: String,
    pub parent_save_id: Option<SaveId>,
    pub updated_at: String,
}

/// Một dòng khớp khi tìm trong transcript (T43).
///
/// Chỉ chứa dữ liệu hiển thị được: `turn_id` để nhảy tới lượt, `ordinal` để cuộn đúng
/// dòng, `snippet` đã cắt sẵn quanh từ khóa. UI **không** nhận payload SQL thô.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptSearchHitView {
    pub turn_id: u64,
    pub ordinal: u32,
    pub record_id: String,
    /// Nhãn tiếng Việt của nguồn: "Đoạn truyện" hoặc "Lời người chơi".
    pub source_label: String,
    pub snippet: String,
    pub match_char_offset: Option<u32>,
}

/// Kết quả một trang tìm transcript (T43). `total_hits` đếm **toàn bộ** lịch sử nên UI
/// vẽ được "trang x/y" mà không cần nạp hết.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptSearchView {
    pub query: String,
    pub hits: Vec<TranscriptSearchHitView>,
    pub total_hits: u64,
    pub offset: u32,
    pub page_size: u32,
}

impl TranscriptSearchView {
    pub fn has_more(&self) -> bool {
        u64::from(self.offset) + (self.hits.len() as u64) < self.total_hits
    }

    pub fn page_count(&self) -> u32 {
        if self.total_hits == 0 {
            return 1;
        }
        let size = u64::from(self.page_size.max(1));
        u32::try_from(self.total_hits.div_ceil(size)).unwrap_or(u32::MAX)
    }

    pub fn current_page(&self) -> u32 {
        let size = u64::from(self.page_size.max(1));
        u32::try_from(u64::from(self.offset) / size + 1).unwrap_or(u32::MAX)
    }

    /// Nhãn "Trang 2/5 — 87 kết quả" cho thanh trạng thái của hộp tìm kiếm.
    pub fn page_label(&self) -> String {
        format!(
            "Trang {}/{} — {} kết quả",
            self.current_page(),
            self.page_count(),
            self.total_hits
        )
    }
}

impl From<crate::storage::TranscriptSearchPage> for TranscriptSearchView {
    fn from(page: crate::storage::TranscriptSearchPage) -> Self {
        let hits = page
            .hits
            .into_iter()
            .map(|hit| TranscriptSearchHitView {
                turn_id: hit.turn_id,
                ordinal: hit.ordinal,
                record_id: hit.record_id,
                source_label: match hit.source {
                    crate::storage::SearchHitSource::NarrativeBlock => "Đoạn truyện".to_string(),
                    crate::storage::SearchHitSource::Message => "Lời người chơi".to_string(),
                },
                snippet: hit.snippet,
                match_char_offset: hit.match_char_offset,
            })
            .collect();
        Self {
            query: page.query,
            hits,
            total_hits: page.total_hits,
            offset: page.offset,
            page_size: page.page_size,
        }
    }
}

/// Kết quả một lần xuất gói ZIP màn chơi (T52 / US06).
///
/// `zip_path` là tệp người chơi mang sang máy khác; `entry_count`/`total_bytes` cho
/// Status Bar biết gói có bao nhiêu tệp và nặng chừng nào.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveExportResultView {
    pub save_id: SaveId,
    pub zip_path: PathBuf,
    pub schema_version: u32,
    pub revision: Revision,
    pub turn_counter: u64,
    pub entry_count: usize,
    pub total_bytes: u64,
    pub includes_user_notes: bool,
}

/// Kết quả một lần nhập gói ZIP vào môi trường sạch (T52 / US06).
///
/// Kết quả "Kiểm tra kết nối" cho hồ sơ nhà cung cấp AI trong Cài đặt.
///
/// `message` là lý do người chơi đọc được; nó **không bao giờ** chứa khoá API vì
/// được dựng từ `AiAdapterError::user_facing_reason` chứ không từ thông điệp gốc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiProbeResultView {
    pub provider_id: String,
    pub reachable: bool,
    pub model_count: usize,
    pub default_model_found: bool,
    pub message: String,
}

/// `save_id` là bản lưu **mới** vừa dựng từ gói; `imported_from` giữ id gốc trong
/// manifest để người chơi biết gói này của bản lưu nào.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveImportResultView {
    pub save_id: SaveId,
    pub imported_from: String,
    pub source_zip: PathBuf,
    pub schema_version: u32,
    pub revision: Revision,
    pub turn_counter: u64,
    pub entry_count: usize,
}

/// Kết quả tua lại một lượt (T35, RW01).
///
/// `new_save_view` là bản lưu **nhánh mới** đã mở; `restored_input`/`restored_segments`
/// là nội dung gốc của lượt bị tua để nạp lại vào Composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnRewoundView {
    pub new_save_view: Box<SaveViewModel>,
    pub restored_input: String,
    pub restored_segments: Vec<crate::domain::action::InputSegment>,
    /// `false` khi `operation_id` trùng lần trước — bấm đúp không sinh bản lưu thứ hai.
    pub created: bool,
}

#[cfg(test)]
mod status_panel_tests {
    use super::*;
    use crate::domain::cultivation_resolver::CultivationRules;
    use crate::domain::item::ItemCatalog;
    use crate::storage::migrations::run_migrations;
    use crate::storage::snapshot_reader::read_world_snapshot;

    #[test]
    fn panel_reads_real_snapshot_without_raw_json() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        run_migrations(&mut conn).unwrap();
        crate::storage::snapshot_reader::tests::insert_minimal_world(&conn, 2);
        let world = read_world_snapshot(&conn, Revision::new(2)).unwrap();
        let panel = StatusPanelView::from_world(
            &world,
            &ItemCatalog::tu_tien_default(),
            &CultivationRules::default(),
        )
        .unwrap();
        assert_eq!(panel.revision, Revision::new(2));
        eprintln!("PANEL {panel:?}");
        assert_eq!(panel.items.len(), 1);
        assert_eq!(panel.items[0].name, "Hồi Linh Đan");
        assert_eq!(panel.items[0].category_label, "Đan dược");
        assert!(panel.items[0].usable);
        assert_eq!(panel.currency_balance, 75);
        assert_eq!(panel.currency_label, "Linh thạch");
        // Bảng cultivation_state chưa seed trong fixture: tiến độ rơi về stats (0).
        assert_eq!(panel.cultivation_progress, 0);
        assert_eq!(panel.cultivation_next_threshold, 100);
        assert!(panel.npcs_here.is_empty());
        let rendered = format!("{panel:?}");
        // Mọi trường là dữ liệu có nhãn tiếng Việt; không có payload JSON thô nào lọt vào panel.
        assert!(!rendered.contains("\"type\""));
        assert!(!rendered.contains("\"schema\""));
    }

    #[test]
    fn panel_shows_player_relationships_and_tracked_quests() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        run_migrations(&mut conn).unwrap();
        crate::storage::snapshot_reader::tests::insert_minimal_world(&conn, 2);
        let mut world = read_world_snapshot(&conn, Revision::new(2)).unwrap();
        let player = world.player_character_id.clone();
        let giver = crate::domain::ids::EntityId::new("npc_002").unwrap();
        world.relationships = vec![
            crate::domain::relationship::Relationship {
                owner_id: player.clone(),
                target_id: giver.clone(),
                affinity: 5,
                trust: 1,
                category: crate::domain::relationship::RelationshipCategory::Acquaintance,
            },
            // Quan hệ của NPC khác không được lọt vào panel người chơi.
            crate::domain::relationship::Relationship {
                owner_id: giver.clone(),
                target_id: player.clone(),
                affinity: 90,
                trust: 90,
                category: crate::domain::relationship::RelationshipCategory::Ally,
            },
        ];
        world.quests = vec![
            crate::domain::quest::QuestProgress {
                quest_id: "quest_son_mon".to_string(),
                state: crate::domain::quest::QuestState::Active,
                step: 2,
            },
            crate::domain::quest::QuestProgress {
                quest_id: "quest_done".to_string(),
                state: crate::domain::quest::QuestState::Completed,
                step: 1,
            },
        ];
        let definition = crate::domain::quest::QuestDefinition {
            quest_id: "quest_son_mon".to_string(),
            title: "Niệm Thạch Sơn Môn".to_string(),
            steps: vec![
                "Nhận nhiệm vụ".to_string(),
                "Nhặt ba viên Niệm Thạch".to_string(),
            ],
            giver_id: Some(giver),
            turn_in_location: None,
            reward: crate::domain::quest::QuestReward::none(),
            retryable: false,
        };
        let mut catalog = crate::domain::quest::QuestCatalog::default();
        catalog
            .definitions
            .insert(definition.quest_id.clone(), definition);

        let panel = StatusPanelView::from_world_with_quests(
            &world,
            &ItemCatalog::tu_tien_default(),
            &CultivationRules::default(),
            &catalog,
        )
        .unwrap();

        assert_eq!(panel.relationships.len(), 1);
        // Snapshot tối thiểu không có character `npc_002`; hiển thị mã để không "biến mất".
        assert_eq!(panel.relationships[0].target_id, "npc_002");
        assert_eq!(panel.relationships[0].target_name, "npc_002");
        assert_eq!(panel.relationships[0].category_label, "Quen biết");
        assert_eq!(
            (
                panel.relationships[0].affinity,
                panel.relationships[0].trust
            ),
            (5, 1)
        );
        assert_eq!(panel.quests.len(), 1, "nhiệm vụ xong không còn hiển thị");
        let quest = &panel.quests[0];
        assert_eq!(quest.title, "Niệm Thạch Sơn Môn");
        assert_eq!(quest.state_label, "Đang làm");
        assert_eq!((quest.step, quest.step_count), (2, 2));
        assert_eq!(quest.current_step, "Nhặt ba viên Niệm Thạch");
    }
}
