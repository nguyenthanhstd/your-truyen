use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::ai::protocol::WorldDraftProposal;
use crate::domain::ids::{EntityId, LocationId, SaveId, validate_control_field};
use crate::domain::quest::SYSTEM_TREASURY_ENTITY;
use crate::domain::world::NarrationPerspective;
use crate::platform::instance_lock::{InstanceLockError, SaveWriterLock};
use crate::storage::connection::{ConnectionError, open_save_connection};
use crate::storage::migrations::{MigrationError, run_migrations};

pub const SUPPORTED_RULE_PACKS: &[&str] = &["tu_tien_co_ban_v1"];
pub const SUPPORTED_MECHANISMS: &[&str] = &[
    "move",
    "speak",
    "rest",
    "cultivate",
    "basic_combat",
    "inventory",
];

const DEFAULT_WORLD_SEED: u64 = 1_234_567_890_123_456_789;
const MAX_SQLITE_I64: u64 = i64::MAX as u64;

/// Ví khởi đầu của người chơi (linh thạch). Plan không quy định con số cụ thể; 100 đủ
/// để mua vài đan dược rẻ nhất mà không làm mất cân bằng giai đoạn đầu.
const STARTING_CURRENCY: i64 = 100;
const DEFAULT_CURRENCY: &str = crate::domain::item::DEFAULT_CURRENCY;

/// Túi đồ khởi đầu: vài viên đan cơ bản đã seed trong migration 0004.
const STARTING_INVENTORY: &[(&str, i64)] = &[("item_hoi_linh_dan", 2)];

/// Cảnh giới khởi đầu khớp `realm_table` (Luyện Khí tầng 1) và `level_curve::need(1) = 100`.
const DEFAULT_REALM_ID: &str = "qi_refinement";
const DEFAULT_REALM_NAME: &str = "Luyện Khí";

/// Chỉ số khởi đầu của **mọi** nhân vật mới: suy ra từ 4 thuộc tính gốc bằng
/// [`crate::domain::attributes::derive`] ở cấp 1. Không có hằng số rời nào ở đây — nếu
/// có, bản lưu sẽ mang chỉ số không khớp bảng dẫn xuất và lần "làm mới" đầu tiên sẽ làm
/// chỉ số nhảy (NHAT-KY 135).
fn starting_derived() -> crate::domain::attributes::DerivedStats {
    crate::domain::attributes::derive(
        crate::domain::attributes::Attributes::new(
            crate::domain::attributes::BASE_ATTRIBUTE,
            crate::domain::attributes::BASE_ATTRIBUTE,
            crate::domain::attributes::BASE_ATTRIBUTE,
            crate::domain::attributes::BASE_ATTRIBUTE,
        ),
        1,
    )
}

/// Tỉ lệ phần vạn của trần chỉ số mà nhân vật chính được hưởng lúc mở màn.
///
/// Người chơi mở mắt trong trạng thái trọng thương và mất trí nhớ, nên **không** thể có
/// sinh lực / linh khí / thể lực đầy đủ (yêu cầu S1). 50% là mức đủ để chơi tiếp ngay mà
/// vẫn buộc người chơi phải tìm cách hồi phục trước khi lao vào giao chiến.
const OPENING_VITAL_FRACTION_BP: u64 = 5_000;

/// Kẹp giá trị khởi đầu do bản nháp đề xuất theo ngưỡng mở màn ở trên.
fn clamp_opening_vital(draft_value: u64, ceiling: u64) -> u64 {
    let opening_cap = ceiling.saturating_mul(OPENING_VITAL_FRACTION_BP) / 10_000;
    draft_value.min(opening_cap)
}

fn starting_breakthrough_threshold() -> i64 {
    crate::domain::level_curve::need(1) as i64
}

/// Tuổi mặc định khi bản nháp không nêu (bản nháp tối giản của AI hay bỏ trống tuổi).
pub use crate::storage::starter_kit::DEFAULT_PLAYER_AGE;

/// Kỹ năng nhập môn cấp sẵn ở revision 1 (xem [`crate::storage::starter_kit`]).
use crate::storage::starter_kit::grant_starter_abilities;

/// Cửa hàng khởi đầu tại địa điểm xuất phát:
/// (offer_id, item_def_id, đơn giá, tồn kho, cửa hàng bán cho người chơi?).
///
/// Trước đây chỉ có 2 đan dược, nên người chơi không có cách nào mua vũ khí/giáp trong
/// suốt thời gian đầu — prompt cũng không có gì để gợi ý ngoài "uống đan". Danh mục đầy
/// đủ nằm ở `migrations/0022_seed_item_catalog.sql`; bảng này là bản song song cho
/// đường bootstrap (bản lưu mới), nên hai nguồn phải cùng ID và cùng giá.
const STARTING_SHOP_OFFERS: &[(&str, &str, i64, i64, bool)] = &[
    ("offer_hoi_linh_dan", "item_hoi_linh_dan", 20, 20, true),
    ("offer_tu_khi_dan", "item_tu_khi_dan", 25, 20, true),
    (
        "offer_market_huyet_bich_dan",
        "item_huyet_bich_dan",
        45,
        10,
        true,
    ),
    (
        "offer_market_ngung_than_dan",
        "item_ngung_than_dan",
        60,
        10,
        true,
    ),
    (
        "offer_market_thanh_phong_kiem",
        "item_thanh_phong_kiem",
        130,
        3,
        true,
    ),
    (
        "offer_market_thanh_van_dao_bao",
        "item_thanh_van_dao_bao",
        210,
        3,
        true,
    ),
    // Cửa hàng thu mua: cho người chơi một đường kiếm tiền ngay từ lượt đầu thay vì
    // phải chờ nhiệm vụ. `is_buy_offer = 0` nghĩa là cửa hàng mua lại của người chơi.
    (
        "offer_market_thu_mua_linh_thao",
        "item_linh_thao",
        4,
        999,
        false,
    ),
    (
        "offer_market_thu_mua_yeu_dan",
        "item_yeu_dan",
        10,
        999,
        false,
    ),
];

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DraftInvariantError {
    #[error("Dangling location referenced: {0}")]
    DanglingLocation(String),

    #[error("Location graph has disconnected island: {0}")]
    DisconnectedIsland(String),

    #[error("Duplicate location ID in draft: {0}")]
    DuplicateLocationId(String),

    #[error("Invalid player count in draft: expected 1, found {0}")]
    InvalidPlayerCount(usize),

    #[error("Control character in draft field '{0}': {1}")]
    InvalidControlChar(String, String),

    #[error("Unsupported rule_pack: {0}")]
    UnsupportedRulePack(String),

    #[error("Duplicate or colliding entity ID in draft: {0}")]
    DuplicateEntityId(String),

    #[error("Unsafe or invalid document path in draft: {0}")]
    UnsafeDocumentPath(String),

    #[error("Validation error: {0}")]
    ValidationError(String),
}

#[derive(Debug, Error)]
pub enum BootstrapError {
    #[error("Invalid world draft: {0}")]
    InvalidDraft(#[from] DraftInvariantError),

    #[error("Save writer lock error: {0}")]
    Lock(#[from] InstanceLockError),

    #[error("Database connection error: {0}")]
    Connection(#[from] ConnectionError),

    #[error("Migration error: {0}")]
    Migration(#[from] MigrationError),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Save collision for '{save_id}': {reason}")]
    SaveCollision { save_id: String, reason: String },

    #[error("SQLite integrity check failed: {0}")]
    IntegrityCheckFailed(String),

    #[error("SQLite foreign key check failed: {0}")]
    ForeignKeyCheckFailed(String),

    #[error("SQLite WAL checkpoint busy")]
    WalCheckpointBusy,

    #[error("Lỗi đánh chỉ mục tri thức: {0}")]
    Knowledge(#[from] crate::engine::knowledge::KnowledgeError),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocationDraft {
    pub location_id: LocationId,
    pub name: String,
    pub description: String,
    pub danger_level: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EdgeDraft {
    pub from: LocationId,
    pub to: LocationId,
    pub travel_time_ms: u64,
    pub is_bidirectional: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlayerDraft {
    pub name: String,
    pub start_location_id: LocationId,
    pub initial_hp: u64,
    pub initial_max_hp: u64,
    pub initial_qi: u64,
    pub initial_max_qi: u64,
    /// Tuổi khởi đầu của nhân vật chính. `None` = bản nháp không nêu, dùng
    /// [`DEFAULT_PLAYER_AGE`].
    #[serde(default)]
    pub age: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NpcDraft {
    pub npc_id: EntityId,
    pub name: String,
    pub description: String,
    pub start_location_id: LocationId,
    pub initial_hp: u64,
    pub initial_max_hp: u64,
    pub initial_qi: u64,
    pub initial_max_qi: u64,
    #[serde(default)]
    pub age: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorldDraft {
    pub world_name: String,
    pub lore_summary: String,
    pub tone: String,
    pub narration_perspective: NarrationPerspective,
    pub difficulty_preset: DifficultyPreset,
    pub rule_pack: String,
    pub world_seed: u64,
    pub player: Option<PlayerDraft>,
    pub locations: Vec<LocationDraft>,
    pub edges: Vec<EdgeDraft>,
    #[serde(default)]
    pub npcs: Vec<NpcDraft>,
    pub documents: BTreeMap<String, String>,
    #[serde(default)]
    pub requested_mechanisms: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorldDraftPreview {
    pub world_name: String,
    pub lore_summary: String,
    pub start_location_name: String,
    pub player_name: String,
    pub location_count: usize,
    pub unsupported_mechanisms: Vec<String>,
    pub warnings: Vec<String>,
}

impl TryFrom<WorldDraftProposal> for WorldDraft {
    type Error = DraftInvariantError;

    fn try_from(proposal: WorldDraftProposal) -> Result<Self, Self::Error> {
        if proposal.protocol_version != 2 {
            return Err(DraftInvariantError::ValidationError(format!(
                "Unsupported WorldDraftProposal protocol_version: expected 2, found {}",
                proposal.protocol_version
            )));
        }

        let difficulty_preset = match proposal.difficulty_preset {
            Some(raw) => DifficultyPreset::from_str_name(&raw).ok_or_else(|| {
                DraftInvariantError::ValidationError(format!(
                    "Unsupported difficulty_preset in proposal: {raw}"
                ))
            })?,
            None => DifficultyPreset::Normal,
        };

        Ok(Self {
            world_name: proposal.world_name,
            lore_summary: proposal.lore_summary,
            tone: proposal.tone,
            narration_perspective: proposal.narration_perspective,
            difficulty_preset,
            rule_pack: proposal.rule_pack,
            world_seed: proposal.world_seed.unwrap_or(DEFAULT_WORLD_SEED),
            player: Some(PlayerDraft {
                name: proposal.player.name,
                start_location_id: proposal.player.start_location_id,
                initial_hp: proposal.player.initial_hp,
                initial_max_hp: proposal.player.initial_max_hp,
                initial_qi: proposal.player.initial_qi,
                initial_max_qi: proposal.player.initial_max_qi,
                age: proposal.player.age,
            }),
            locations: proposal
                .locations
                .into_iter()
                .map(|l| LocationDraft {
                    location_id: l.location_id,
                    name: l.name,
                    description: l.description,
                    danger_level: l.danger_level,
                })
                .collect(),
            edges: proposal
                .edges
                .into_iter()
                .map(|e| EdgeDraft {
                    from: e.from,
                    to: e.to,
                    travel_time_ms: e.travel_time_ms,
                    is_bidirectional: e.is_bidirectional,
                })
                .collect(),
            npcs: proposal
                .npcs
                .into_iter()
                .map(|n| NpcDraft {
                    npc_id: n.npc_id,
                    name: n.name,
                    description: n.description,
                    start_location_id: n.start_location_id,
                    initial_hp: n.initial_hp,
                    initial_max_hp: n.initial_max_hp,
                    initial_qi: n.initial_qi,
                    initial_max_qi: n.initial_max_qi,
                    age: n.age,
                })
                .collect(),
            documents: proposal.documents,
            requested_mechanisms: proposal.requested_mechanisms,
        })
    }
}

fn check_single_line_field(field: &'static str, value: &str) -> Result<(), DraftInvariantError> {
    if let Err(e) = validate_control_field(field, value) {
        return Err(DraftInvariantError::InvalidControlChar(
            field.to_string(),
            e.to_string(),
        ));
    }
    if value.trim().is_empty() {
        return Err(DraftInvariantError::ValidationError(format!(
            "{field} cannot be empty"
        )));
    }
    Ok(())
}

fn check_multiline_field(field: &'static str, value: &str) -> Result<(), DraftInvariantError> {
    if value.contains('\0') {
        return Err(DraftInvariantError::InvalidControlChar(
            field.to_string(),
            "NUL byte is not allowed".to_string(),
        ));
    }
    Ok(())
}

fn check_character_stats(
    owner: &str,
    hp: u64,
    max_hp: u64,
    qi: u64,
    max_qi: u64,
) -> Result<(), DraftInvariantError> {
    if max_hp == 0 {
        return Err(DraftInvariantError::ValidationError(format!(
            "{owner} initial_max_hp must be > 0"
        )));
    }
    if hp == 0 || hp > max_hp {
        return Err(DraftInvariantError::ValidationError(format!(
            "{owner} initial_hp must be > 0 and <= initial_max_hp"
        )));
    }
    if qi > max_qi {
        return Err(DraftInvariantError::ValidationError(format!(
            "{owner} initial_qi must be <= initial_max_qi"
        )));
    }
    if hp > MAX_SQLITE_I64
        || max_hp > MAX_SQLITE_I64
        || qi > MAX_SQLITE_I64
        || max_qi > MAX_SQLITE_I64
    {
        return Err(DraftInvariantError::ValidationError(format!(
            "{owner} stats exceed SQLite i64::MAX"
        )));
    }
    Ok(())
}

fn validate_document_path(path: &str) -> Result<(), DraftInvariantError> {
    if path.is_empty()
        || path != path.trim()
        || path.chars().any(char::is_control)
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.contains('\\')
        || path.contains(':')
        || path.contains("//")
        || path.contains("..")
        || path.ends_with('/')
        || path.ends_with('.')
    {
        return Err(DraftInvariantError::UnsafeDocumentPath(path.to_string()));
    }

    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(DraftInvariantError::UnsafeDocumentPath(path.to_string()));
        }
    }

    Ok(())
}

fn compute_doc_id(path: &str) -> String {
    format!("doc_{}", path.replace(['/', '.'], "_"))
}

impl WorldDraft {
    pub fn new_minimal() -> Self {
        let loc1 = LocationDraft {
            location_id: LocationId::new("loc_sect_gate").expect("valid static location id"),
            name: "Sơn Môn".to_string(),
            description: "Cửa vào môn phái".to_string(),
            danger_level: 0,
        };
        let loc2 = LocationDraft {
            location_id: LocationId::new("loc_outer_courtyard").expect("valid static location id"),
            name: "Ngoại Viện".to_string(),
            description: "Khu vực sân ngoài".to_string(),
            danger_level: 0,
        };
        // Thời gian đi bộ giữa hai địa điểm kề nhau phải là **chục phút**, không phải 3
        // giây: `resolve_move` chép thẳng `travel_time_ms` vào `elapsed_game_ms` của biên
        // nhận, nên 3 000 ms khiến một lượt "chạy trốn khỏi trấn" chỉ nhích đồng hồ từ
        // 06h00 sang 06h00 (làm tròn) — khiếm khuyết người chơi báo, NHAT-KY 181.
        let edge = EdgeDraft {
            from: loc1.location_id.clone(),
            to: loc2.location_id.clone(),
            travel_time_ms: 600_000,
            is_bidirectional: true,
        };
        let derived = starting_derived();
        let player = PlayerDraft {
            name: "Lâm Phong".to_string(),
            start_location_id: loc1.location_id.clone(),
            initial_hp: derived.max_hp,
            initial_max_hp: derived.max_hp,
            initial_qi: derived.max_qi,
            initial_max_qi: derived.max_qi,
            age: Some(DEFAULT_PLAYER_AGE),
        };

        // `world/player/status.md` KHÔNG nằm trong bản nháp: nó được sinh trong
        // `build_default_guide_documents` để luôn khớp tên/cảnh giới thật của người chơi
        // (tránh literal cứng "Lâm Phong" làm hỏng tính năng đổi tên).
        let docs: BTreeMap<String, String> = BTreeMap::new();

        Self {
            world_name: "Thế Giới Tu Tiên Mặc Định".to_string(),
            lore_summary: "Khởi đầu con đường trường sinh tại Thanh Vân Tông.".to_string(),
            tone: "xianxia".to_string(),
            narration_perspective: NarrationPerspective::SecondPersonLimited,
            difficulty_preset: DifficultyPreset::Normal,
            rule_pack: "tu_tien_co_ban_v1".to_string(),
            world_seed: DEFAULT_WORLD_SEED,
            player: Some(player),
            locations: vec![loc1, loc2],
            edges: vec![edge],
            npcs: Vec::new(),
            documents: docs,
            requested_mechanisms: Vec::new(),
        }
    }

    pub fn resolve_temp_refs(
        &mut self,
        ref_map: &BTreeMap<String, String>,
    ) -> Result<(), DraftInvariantError> {
        let mut used_loc_ids: BTreeSet<String> = BTreeSet::new();
        let mut used_entity_ids: BTreeSet<String> = BTreeSet::new();
        used_entity_ids.insert("player_1".to_string());
        used_entity_ids.insert("world".to_string());

        for loc in &self.locations {
            let raw = loc.location_id.as_str();
            if !raw.starts_with('$') {
                if !used_loc_ids.insert(raw.to_string()) {
                    return Err(DraftInvariantError::DuplicateLocationId(raw.to_string()));
                }
                if !used_entity_ids.insert(raw.to_string()) {
                    return Err(DraftInvariantError::DuplicateEntityId(raw.to_string()));
                }
            }
        }

        for npc in &self.npcs {
            let raw = npc.npc_id.as_str();
            if !raw.starts_with('$') && !used_entity_ids.insert(raw.to_string()) {
                return Err(DraftInvariantError::DuplicateEntityId(raw.to_string()));
            }
        }

        let mut loc_temp_map: BTreeMap<String, LocationId> = BTreeMap::new();
        let mut loc_counter: usize = 1;

        for loc in &mut self.locations {
            let raw = loc.location_id.as_str().to_string();
            if raw.starts_with('$') {
                if loc_temp_map.contains_key(&raw) {
                    return Err(DraftInvariantError::DuplicateLocationId(raw));
                }

                let candidate_str = if let Some(mapped) = ref_map.get(&raw) {
                    if mapped.starts_with('$') {
                        return Err(DraftInvariantError::ValidationError(format!(
                            "ref_map target for '{raw}' cannot be another temp ref '{mapped}'"
                        )));
                    }
                    let validated = LocationId::new(mapped)
                        .map_err(|e| DraftInvariantError::ValidationError(e.to_string()))?;
                    if used_loc_ids.contains(validated.as_str()) {
                        return Err(DraftInvariantError::DuplicateLocationId(
                            validated.as_str().to_string(),
                        ));
                    }
                    if used_entity_ids.contains(validated.as_str()) {
                        return Err(DraftInvariantError::DuplicateEntityId(
                            validated.as_str().to_string(),
                        ));
                    }
                    validated.into_inner()
                } else {
                    loop {
                        let candidate = format!("loc_resolved_{loc_counter}");
                        loc_counter += 1;
                        if !used_loc_ids.contains(&candidate)
                            && !used_entity_ids.contains(&candidate)
                        {
                            break candidate;
                        }
                    }
                };

                let resolved_id = LocationId::new(&candidate_str)
                    .map_err(|e| DraftInvariantError::ValidationError(e.to_string()))?;
                used_loc_ids.insert(candidate_str.clone());
                used_entity_ids.insert(candidate_str);
                loc_temp_map.insert(raw, resolved_id.clone());
                loc.location_id = resolved_id;
            }
        }

        let resolve_loc_ref = |raw: &LocationId| -> Result<LocationId, DraftInvariantError> {
            let s = raw.as_str();
            if !s.starts_with('$') {
                return Ok(raw.clone());
            }
            if let Some(resolved) = loc_temp_map.get(s) {
                return Ok(resolved.clone());
            }
            if let Some(mapped) = ref_map.get(s) {
                if mapped.starts_with('$') {
                    return Err(DraftInvariantError::DanglingLocation(s.to_string()));
                }
                let candidate = LocationId::new(mapped)
                    .map_err(|e| DraftInvariantError::ValidationError(e.to_string()))?;
                if used_loc_ids.contains(candidate.as_str()) {
                    return Ok(candidate);
                }
            }
            Err(DraftInvariantError::DanglingLocation(s.to_string()))
        };

        if let Some(player) = self.player.as_mut() {
            player.start_location_id = resolve_loc_ref(&player.start_location_id)?;
        }

        for edge in &mut self.edges {
            edge.from = resolve_loc_ref(&edge.from)?;
            edge.to = resolve_loc_ref(&edge.to)?;
        }

        let mut npc_temp_map: BTreeMap<String, EntityId> = BTreeMap::new();
        let mut npc_counter: usize = 1;

        for npc in &mut self.npcs {
            let raw = npc.npc_id.as_str().to_string();
            if raw.starts_with('$') {
                if npc_temp_map.contains_key(&raw) {
                    return Err(DraftInvariantError::DuplicateEntityId(raw));
                }

                let candidate_str = if let Some(mapped) = ref_map.get(&raw) {
                    if mapped.starts_with('$') {
                        return Err(DraftInvariantError::ValidationError(format!(
                            "ref_map target for '{raw}' cannot be another temp ref '{mapped}'"
                        )));
                    }
                    let validated = EntityId::new(mapped)
                        .map_err(|e| DraftInvariantError::ValidationError(e.to_string()))?;
                    if used_entity_ids.contains(validated.as_str()) {
                        return Err(DraftInvariantError::DuplicateEntityId(
                            validated.as_str().to_string(),
                        ));
                    }
                    validated.into_inner()
                } else {
                    loop {
                        let candidate = format!("npc_resolved_{npc_counter}");
                        npc_counter += 1;
                        if !used_entity_ids.contains(&candidate) {
                            break candidate;
                        }
                    }
                };

                let resolved_id = EntityId::new(&candidate_str)
                    .map_err(|e| DraftInvariantError::ValidationError(e.to_string()))?;
                used_entity_ids.insert(candidate_str);
                npc_temp_map.insert(raw, resolved_id.clone());
                npc.npc_id = resolved_id;
            }

            npc.start_location_id = resolve_loc_ref(&npc.start_location_id)?;
        }

        Ok(())
    }

    pub fn validate(&self) -> Result<(), DraftInvariantError> {
        // 1. World metadata & rule pack checks
        check_single_line_field("world_name", &self.world_name)?;
        check_single_line_field("tone", &self.tone)?;
        check_single_line_field("rule_pack", &self.rule_pack)?;
        check_multiline_field("lore_summary", &self.lore_summary)?;

        if !SUPPORTED_RULE_PACKS.contains(&self.rule_pack.as_str()) {
            return Err(DraftInvariantError::UnsupportedRulePack(
                self.rule_pack.clone(),
            ));
        }

        // 2. Player check
        let player = self
            .player
            .as_ref()
            .ok_or(DraftInvariantError::InvalidPlayerCount(0))?;

        check_single_line_field("player.name", &player.name)?;
        check_character_stats(
            "player",
            player.initial_hp,
            player.initial_max_hp,
            player.initial_qi,
            player.initial_max_qi,
        )?;

        // 3. Location uniqueness, bounds & control chars
        if self.locations.is_empty() {
            return Err(DraftInvariantError::ValidationError(
                "locations cannot be empty".to_string(),
            ));
        }

        let mut loc_ids = BTreeSet::new();
        for loc in &self.locations {
            if loc.location_id.as_str().starts_with('$') {
                return Err(DraftInvariantError::DanglingLocation(
                    loc.location_id.as_str().to_string(),
                ));
            }
            if loc.location_id.as_str() == "player_1" || loc.location_id.as_str() == "world" {
                return Err(DraftInvariantError::DuplicateEntityId(
                    loc.location_id.as_str().to_string(),
                ));
            }
            if !loc_ids.insert(loc.location_id.clone()) {
                return Err(DraftInvariantError::DuplicateLocationId(
                    loc.location_id.as_str().to_string(),
                ));
            }
            check_single_line_field("location.name", &loc.name)?;
            check_multiline_field("location.description", &loc.description)?;
            if loc.danger_level > 10 {
                return Err(DraftInvariantError::ValidationError(format!(
                    "location '{}' danger_level {} exceeds max 10",
                    loc.location_id, loc.danger_level
                )));
            }
        }

        // 4. Player start location exists
        if player.start_location_id.as_str().starts_with('$')
            || !loc_ids.contains(&player.start_location_id)
        {
            return Err(DraftInvariantError::DanglingLocation(
                player.start_location_id.as_str().to_string(),
            ));
        }

        // 5. Edges validation
        let mut directed_edges: BTreeSet<(LocationId, LocationId)> = BTreeSet::new();
        let mut bidi_reverse_edges: BTreeSet<(LocationId, LocationId)> = BTreeSet::new();

        for edge in &self.edges {
            if edge.from.as_str().starts_with('$') || !loc_ids.contains(&edge.from) {
                return Err(DraftInvariantError::DanglingLocation(
                    edge.from.as_str().to_string(),
                ));
            }
            if edge.to.as_str().starts_with('$') || !loc_ids.contains(&edge.to) {
                return Err(DraftInvariantError::DanglingLocation(
                    edge.to.as_str().to_string(),
                ));
            }
            if edge.from == edge.to {
                return Err(DraftInvariantError::ValidationError(format!(
                    "self-loop edge on '{}' is not allowed",
                    edge.from
                )));
            }
            if edge.travel_time_ms == 0 || edge.travel_time_ms > MAX_SQLITE_I64 {
                return Err(DraftInvariantError::ValidationError(format!(
                    "edge {} -> {} has invalid travel_time_ms: {}",
                    edge.from, edge.to, edge.travel_time_ms
                )));
            }
            if !directed_edges.insert((edge.from.clone(), edge.to.clone())) {
                return Err(DraftInvariantError::ValidationError(format!(
                    "duplicate edge {} -> {}",
                    edge.from, edge.to
                )));
            }
            if bidi_reverse_edges.contains(&(edge.from.clone(), edge.to.clone()))
                || (edge.is_bidirectional
                    && directed_edges.contains(&(edge.to.clone(), edge.from.clone())))
            {
                return Err(DraftInvariantError::ValidationError(format!(
                    "conflicting bidirectional edge between '{}' and '{}'",
                    edge.from, edge.to
                )));
            }
            if edge.is_bidirectional {
                bidi_reverse_edges.insert((edge.to.clone(), edge.from.clone()));
            }
        }

        // 6. Full BFS reachability from player.start_location_id
        let mut adjacency: BTreeMap<&LocationId, Vec<&LocationId>> = BTreeMap::new();
        for edge in &self.edges {
            adjacency.entry(&edge.from).or_default().push(&edge.to);
            if edge.is_bidirectional {
                adjacency.entry(&edge.to).or_default().push(&edge.from);
            }
        }

        let mut visited: BTreeSet<&LocationId> = BTreeSet::new();
        let mut queue: VecDeque<&LocationId> = VecDeque::new();
        visited.insert(&player.start_location_id);
        queue.push_back(&player.start_location_id);

        while let Some(current) = queue.pop_front() {
            if let Some(neighbors) = adjacency.get(current) {
                for &next in neighbors {
                    if visited.insert(next) {
                        queue.push_back(next);
                    }
                }
            }
        }

        for loc in &self.locations {
            if !visited.contains(&loc.location_id) {
                return Err(DraftInvariantError::DisconnectedIsland(
                    loc.location_id.as_str().to_string(),
                ));
            }
        }

        // 7. NPCs validation
        let mut npc_ids: BTreeSet<EntityId> = BTreeSet::new();
        for npc in &self.npcs {
            let raw_id = npc.npc_id.as_str();
            if raw_id.starts_with('$') {
                return Err(DraftInvariantError::ValidationError(format!(
                    "unresolved temp ref in npc_id: {raw_id}"
                )));
            }
            if raw_id == "player_1"
                || raw_id == "world"
                || loc_ids.iter().any(|l| l.as_str() == raw_id)
                || !npc_ids.insert(npc.npc_id.clone())
            {
                return Err(DraftInvariantError::DuplicateEntityId(raw_id.to_string()));
            }
            check_single_line_field("npc.name", &npc.name)?;
            check_multiline_field("npc.description", &npc.description)?;
            if npc.start_location_id.as_str().starts_with('$')
                || !loc_ids.contains(&npc.start_location_id)
            {
                return Err(DraftInvariantError::DanglingLocation(
                    npc.start_location_id.as_str().to_string(),
                ));
            }
            check_character_stats(
                raw_id,
                npc.initial_hp,
                npc.initial_max_hp,
                npc.initial_qi,
                npc.initial_max_qi,
            )?;
        }

        // 8. Documents path safety & doc_id collision check
        let mut seen_doc_ids: BTreeSet<String> = BTreeSet::new();
        for (path, content) in &self.documents {
            validate_document_path(path)?;
            check_multiline_field("document.content", content)?;

            let doc_id = compute_doc_id(path);
            if doc_id == "player_1"
                || doc_id == "world"
                || loc_ids.iter().any(|l| l.as_str() == doc_id)
                || npc_ids.iter().any(|n| n.as_str() == doc_id)
                || !seen_doc_ids.insert(doc_id.clone())
            {
                return Err(DraftInvariantError::DuplicateEntityId(doc_id));
            }
        }

        Ok(())
    }

    pub fn generate_preview(&self) -> Result<WorldDraftPreview, DraftInvariantError> {
        self.validate()?;
        let player = self.player.as_ref().expect("validated player");
        let start_loc = self
            .locations
            .iter()
            .find(|l| l.location_id == player.start_location_id);
        let start_location_name = start_loc
            .map(|l| l.name.clone())
            .unwrap_or_else(|| "Không rõ".to_string());

        let mut unsupported_set = BTreeSet::new();
        for mech in &self.requested_mechanisms {
            let trimmed = mech.trim();
            if !trimmed.is_empty() && !SUPPORTED_MECHANISMS.contains(&trimmed) {
                unsupported_set.insert(trimmed.to_string());
            }
        }
        let unsupported_mechanisms: Vec<String> = unsupported_set.into_iter().collect();

        let mut warnings = Vec::new();
        if !unsupported_mechanisms.is_empty() {
            warnings.push(format!(
                "Cơ chế chưa hỗ trợ ở phiên bản hiện tại (sẽ bỏ qua khi tạo thế giới): {}",
                unsupported_mechanisms.join(", ")
            ));
        }
        if self.npcs.is_empty() {
            warnings.push(
                "Chưa có NPC khởi đầu nào trong bản nháp (thế giới bắt đầu chỉ với nhân vật chính)."
                    .to_string(),
            );
        }
        if let Some(loc) = start_loc
            && loc.danger_level >= 5
        {
            warnings.push(format!(
                "Điểm xuất phát '{}' có mức độ nguy hiểm cao ({}/10).",
                loc.name, loc.danger_level
            ));
        }

        Ok(WorldDraftPreview {
            world_name: self.world_name.clone(),
            lore_summary: self.lore_summary.clone(),
            start_location_name,
            player_name: player.name.clone(),
            location_count: self.locations.len(),
            unsupported_mechanisms,
            warnings,
        })
    }
}

pub use crate::domain::difficulty::{
    DIFFICULTY_POLICY_VERSION, DIFFICULTY_PRESET_SETTING_KEY, DIFFICULTY_PROFILE_SETTING_KEY,
    DifficultyChangeError, DifficultyPreset, DifficultyProfile, validate_preset_change,
};

struct StagingGuard<'a> {
    path: &'a Path,
    wal: &'a Path,
    shm: &'a Path,
    committed: bool,
}

impl Drop for StagingGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(self.path);
            let _ = std::fs::remove_file(self.wal);
            let _ = std::fs::remove_file(self.shm);
        }
    }
}

fn format_unix_secs_rfc3339(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant civil_from_days algorithm (exact proleptic Gregorian calendar)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if month <= 2 { 1 } else { 0 };

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn utc_now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format_unix_secs_rfc3339(secs)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn compute_bootstrap_fingerprint(save_id: &SaveId, draft: &WorldDraft) -> String {
    #[derive(Serialize)]
    struct FingerprintPayload<'a> {
        save_id: &'a str,
        draft: &'a WorldDraft,
    }

    let payload = FingerprintPayload {
        save_id: save_id.as_str(),
        draft,
    };
    let canonical = serde_json::to_vec(&payload).unwrap_or_default();
    sha256_hex(&canonical)
}

fn read_world_setting(conn: &Connection, key: &str) -> Result<Option<String>, rusqlite::Error> {
    match conn.query_row(
        "SELECT setting_value FROM world_settings WHERE setting_key = ?1 LIMIT 1;",
        [key],
        |r| r.get::<_, String>(0),
    ) {
        Ok(val) => Ok(Some(val)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(err) => Err(err),
    }
}

fn build_default_guide_documents(draft: &WorldDraft) -> Vec<(&'static str, String)> {
    let player_name = draft
        .player
        .as_ref()
        .map(|p| p.name.as_str())
        .unwrap_or("Nhân vật chính");
    let start_loc = draft
        .player
        .as_ref()
        .and_then(|p| {
            draft
                .locations
                .iter()
                .find(|l| l.location_id == p.start_location_id)
        })
        .map(|l| (l.name.as_str(), l.description.as_str()))
        .unwrap_or(("Không rõ", ""));

    let mut loc_lines = String::new();
    for loc in &draft.locations {
        loc_lines.push_str(&format!(
            "- `{}` — **{}** (Nguy hiểm: {}/10): {}\n",
            loc.location_id, loc.name, loc.danger_level, loc.description
        ));
    }

    let mut npc_lines = String::new();
    if draft.npcs.is_empty() {
        npc_lines.push_str("- (Chưa có NPC khởi đầu)\n");
    } else {
        for npc in &draft.npcs {
            npc_lines.push_str(&format!(
                "- `{}` — **{}** (tại `{}`): {}\n",
                npc.npc_id, npc.name, npc.start_location_id, npc.description
            ));
        }
    }

    let readme = format!(
        "# Hướng dẫn Tài liệu Ngữ cảnh (RAG)\n\nThế giới: **{}**\nNhân vật chính: **{}**\n\n## Cấu trúc thư mục\n- `world/player/status.md`: Hồ sơ nhân vật chính.\n- `world/scenes/current.md`: Bối cảnh địa điểm hiện tại.\n- `world/knowledge.md`: Tri thức nền tảng & lịch sử thế giới.\n- `world/rag/AGENT.md`: Quy ước điều phối AI Game Master.\n",
        draft.world_name, player_name
    );

    // Sinh từ tên người chơi thật thay vì literal cứng để đổi tên nhân vật hoạt động
    // ở mọi bản lưu (kể cả bản lưu do AI tạo với `documents: {}`).
    let player_status = format!(
        "# Hồ sơ người chơi\nTên: {}\nCảnh giới: {} tầng 1",
        player_name, DEFAULT_REALM_NAME
    );

    let agent_guide = format!(
        "# Chỉ dẫn AI Game Master\n\n- Bộ luật (`rule_pack`): `{}`\n- Giọng điệu (`tone`): `{}`\n- Ngôi kể (`narration_perspective`): `{}`\n- Độ khó (`difficulty_preset`): `{}`\n- Chỉ trả về JSON hợp lệ theo hợp đồng protocol v2.\n",
        draft.rule_pack,
        draft.tone,
        draft.narration_perspective.as_setting_str(),
        draft.difficulty_preset.as_setting_key()
    );

    let current_scene = format!(
        "# Cảnh hiện tại: {}\n\n{}\n\nNhân vật chính **{}** đang có mặt tại đây.\n",
        start_loc.0, start_loc.1, player_name
    );

    let knowledge = format!(
        "# Tri thức Thế giới: {}\n\n## Bối cảnh\n{}\n\n## Địa điểm đã biết\n{}\n## Nhân vật đã biết\n{}\n",
        draft.world_name, draft.lore_summary, loc_lines, npc_lines
    );

    vec![
        ("world/player/status.md", player_status),
        ("world/rag/README.md", readme),
        ("world/rag/AGENT.md", agent_guide),
        ("world/scenes/current.md", current_scene),
        ("world/knowledge.md", knowledge),
    ]
}

fn resolve_document_entity_target(
    path: &str,
    loc_ids: &BTreeSet<String>,
    npc_ids: &BTreeSet<String>,
) -> String {
    if path == "world/player/status.md" {
        return "player_1".to_string();
    }
    if let Some(rest) = path.strip_prefix("world/locations/")
        && let Some(loc_id) = rest.strip_suffix(".md")
        && loc_ids.contains(loc_id)
    {
        return loc_id.to_string();
    }
    if let Some(rest) = path.strip_prefix("world/npcs/")
        && let Some(npc_id) = rest.strip_suffix(".md")
        && npc_ids.contains(npc_id)
    {
        return npc_id.to_string();
    }
    "world".to_string()
}

/// Creates a new SQLite world save file atomically from a WorldDraft.
pub fn bootstrap_world_save(
    db_path: &Path,
    save_id: &SaveId,
    draft: &WorldDraft,
) -> Result<Connection, BootstrapError> {
    bootstrap_world_save_with_operation(db_path, save_id, draft, None)
}

/// Creates a new SQLite world save file atomically from a WorldDraft with explicit `operation_id`
/// for strict idempotency & collision detection.
pub fn bootstrap_world_save_with_operation(
    db_path: &Path,
    save_id: &SaveId,
    draft: &WorldDraft,
    operation_id: Option<uuid::Uuid>,
) -> Result<Connection, BootstrapError> {
    draft.validate()?;

    let parent = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;

    let _writer_lock = SaveWriterLock::try_acquire(parent.join("writer.lock"))?;
    let current_fingerprint = compute_bootstrap_fingerprint(save_id, draft);

    // Check idempotency vs collision when target DB already exists (strictly non-destructive)
    if db_path.exists() {
        let meta = std::fs::metadata(db_path)?;
        if meta.len() == 0 {
            return Err(BootstrapError::SaveCollision {
                save_id: save_id.as_str().to_string(),
                reason: "Tệp bản lưu đích đã tồn tại nhưng rỗng (0 byte)".to_string(),
            });
        }

        let ro_conn = rusqlite::Connection::open_with_flags(
            db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| BootstrapError::SaveCollision {
            save_id: save_id.as_str().to_string(),
            reason: format!("Tệp bản lưu đã tồn tại nhưng không thể mở chỉ đọc: {e}"),
        })?;

        let existing_save_id: String = ro_conn
            .query_row("SELECT save_id FROM save_meta LIMIT 1;", [], |r| r.get(0))
            .map_err(|e| BootstrapError::SaveCollision {
                save_id: save_id.as_str().to_string(),
                reason: format!("Không đọc được save_meta của bản lưu hiện có: {e}"),
            })?;

        if existing_save_id != save_id.as_str() {
            return Err(BootstrapError::SaveCollision {
                save_id: save_id.as_str().to_string(),
                reason: format!(
                    "Đường dẫn đích đã thuộc về bản lưu '{existing_save_id}', không khớp '{}'",
                    save_id.as_str()
                ),
            });
        }

        let map_setting_err = |e: rusqlite::Error| BootstrapError::SaveCollision {
            save_id: save_id.as_str().to_string(),
            reason: format!("Không đọc được world_settings của bản lưu hiện có: {e}"),
        };
        let status = read_world_setting(&ro_conn, "bootstrap_status").map_err(map_setting_err)?;
        let fingerprint =
            read_world_setting(&ro_conn, "bootstrap_fingerprint").map_err(map_setting_err)?;
        let recorded_op =
            read_world_setting(&ro_conn, "bootstrap_operation_id").map_err(map_setting_err)?;

        let op_matches = match operation_id {
            Some(op) => recorded_op.as_deref() == Some(op.to_string().as_str()),
            None => recorded_op.is_none(),
        };

        if status.as_deref() == Some("complete")
            && fingerprint.as_deref() == Some(current_fingerprint.as_str())
            && op_matches
        {
            drop(ro_conn);
            return open_save_connection(db_path).map_err(BootstrapError::from);
        }

        return Err(BootstrapError::SaveCollision {
            save_id: save_id.as_str().to_string(),
            reason: "Bản lưu đã tồn tại với thông số draft hoặc operation_id khác".to_string(),
        });
    }

    let file_stem = db_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("world.sqlite");
    let staging_id = uuid::Uuid::new_v4();
    let staging_path = parent.join(format!("{file_stem}.staging.{staging_id}"));
    let staging_wal = parent.join(format!("{file_stem}.staging.{staging_id}-wal"));
    let staging_shm = parent.join(format!("{file_stem}.staging.{staging_id}-shm"));

    // Declared BEFORE `conn` so Rust drops `conn` before `guard` on error paths.
    let mut guard = StagingGuard {
        path: &staging_path,
        wal: &staging_wal,
        shm: &staging_shm,
        committed: false,
    };

    let mut conn = open_save_connection(&staging_path)?;
    run_migrations(&mut conn)?;

    let player = draft.player.as_ref().expect("validated player");
    let now_utc = utc_now_rfc3339();
    let rule_pack_json = serde_json::json!({
        "rule_pack": draft.rule_pack,
        "rules_version": "rules_m1_v1",
        "supported_mechanisms": SUPPORTED_MECHANISMS,
    })
    .to_string();
    let difficulty_profile_json = serde_json::json!({
        "preset": draft.difficulty_preset.as_setting_key(),
        "display_name": draft.difficulty_preset.display_name(),
        "damage_received_multiplier": draft.difficulty_preset.damage_received_multiplier(),
        "cultivation_speed_multiplier": draft.difficulty_preset.cultivation_speed_multiplier(),
        "retreat_penalty": draft.difficulty_preset.retreat_penalty(),
    })
    .to_string();

    let tx = conn.transaction()?;

    // 1. save_meta
    tx.execute(
        "INSERT INTO save_meta (
            save_id, schema_version, revision, turn_counter,
            created_at, updated_at, lineage_root_id, branch_kind
                ) VALUES (?1, ?3, 1, 0, ?2, ?2, ?1, 'root')",
        params![
            save_id.as_str(),
            now_utc,
            crate::storage::migrations::CURRENT_SCHEMA_VERSION
        ],
    )?;

    // 2. world_settings
    let mut settings: Vec<(&str, String)> = vec![
        ("world_name", draft.world_name.clone()),
        ("tone", draft.tone.clone()),
        ("content_profile", "standard".to_string()),
        ("game_time_ms", "0".to_string()),
        ("world_seed", draft.world_seed.to_string()),
        ("rng_algorithm_version", "1".to_string()),
        ("rule_pack", draft.rule_pack.clone()),
        ("rule_pack_json", rule_pack_json),
        (
            "difficulty_preset",
            draft.difficulty_preset.as_setting_key().to_string(),
        ),
        ("difficulty_profile_json", difficulty_profile_json),
        (
            "narration_perspective",
            draft.narration_perspective.as_setting_str().to_string(),
        ),
        ("lore_summary", draft.lore_summary.clone()),
        ("bootstrap_status", "complete".to_string()),
        ("bootstrap_fingerprint", current_fingerprint),
    ];
    if let Some(op_id) = operation_id {
        settings.push(("bootstrap_operation_id", op_id.to_string()));
    }
    for (k, v) in settings {
        // Migration 0011 đã seed `difficulty_preset`/`difficulty_policy_version` để bảng
        // khớp lịch sử; bootstrap phải **ghi đè** bằng giá trị người chơi chọn, không
        // được để ràng buộc UNIQUE làm hỏng lần tạo save đầu tiên.
        tx.execute(
            "INSERT INTO world_settings (setting_key, setting_value) VALUES (?1, ?2)
             ON CONFLICT (setting_key) DO UPDATE SET setting_value = excluded.setting_value",
            params![k, v],
        )?;
    }

    // 2b. Tuổi từng nhân vật: `turn_commit::snapshot_per_revision` đọc tuổi từ
    // `world_settings['character.<id>.age']` cho mọi revision sau revision 1, nên nếu chỉ
    // ghi vào `characters_by_revision` thì tuổi sẽ biến mất ngay lượt kế tiếp.
    let player_age = draft
        .player
        .as_ref()
        .and_then(|p| p.age)
        .unwrap_or(DEFAULT_PLAYER_AGE);
    tx.execute(
        "INSERT INTO world_settings (setting_key, setting_value) VALUES (?1, ?2)
         ON CONFLICT (setting_key) DO UPDATE SET setting_value = excluded.setting_value",
        params!["character.player_1.age", player_age.to_string()],
    )?;
    for npc in &draft.npcs {
        if let Some(age) = npc.age {
            tx.execute(
                "INSERT INTO world_settings (setting_key, setting_value) VALUES (?1, ?2)
                 ON CONFLICT (setting_key) DO UPDATE SET setting_value = excluded.setting_value",
                params![
                    format!("character.{}.age", npc.npc_id.as_str()),
                    age.to_string()
                ],
            )?;
        }
    }

    // 3. save_revisions
    let op_str = operation_id.map(|u| u.to_string());
    tx.execute(
        "INSERT INTO save_revisions (revision, committed_at, request_id, turn_id, summary)
         VALUES (1, ?1, ?2, NULL, 'Khởi tạo thế giới thành công.')",
        params![now_utc, op_str],
    )?;

    // 4. Root "world" entity
    tx.execute(
        "INSERT INTO entities (entity_id, kind, name, description, is_active)
         VALUES ('world', 'world', ?1, ?2, 1)",
        params![draft.world_name, draft.lore_summary],
    )?;

    // 5. entities & locations
    let mut used_entity_ids: BTreeSet<String> = BTreeSet::new();
    used_entity_ids.insert("world".to_string());
    used_entity_ids.insert("player_1".to_string());
    let mut loc_ids: BTreeSet<String> = BTreeSet::new();

    for loc in &draft.locations {
        let loc_id_str = loc.location_id.as_str().to_string();
        used_entity_ids.insert(loc_id_str.clone());
        loc_ids.insert(loc_id_str);
        tx.execute(
            "INSERT INTO entities (entity_id, kind, name, description, is_active)
             VALUES (?1, 'location', ?2, ?3, 1)",
            params![loc.location_id.as_str(), loc.name, loc.description],
        )?;
        tx.execute(
            "INSERT INTO locations (location_id, name, description, danger_level)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                loc.location_id.as_str(),
                loc.name,
                loc.description,
                loc.danger_level
            ],
        )?;
    }

    // 6. location_edges
    for edge in &draft.edges {
        tx.execute(
            "INSERT INTO location_edges (from_location_id, to_location_id, travel_time_ms, is_bidirectional)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                edge.from.as_str(),
                edge.to.as_str(),
                edge.travel_time_ms as i64,
                if edge.is_bidirectional { 1 } else { 0 },
            ],
        )?;
    }

    // 7. player entity, character & character_stats
    let player_id = "player_1";
    let derived = starting_derived();
    // Roll "kẻ thù thiên đạo" phải tất định theo `world_seed`: cùng bản nháp luôn ra cùng
    // số phận, kể cả khi khôi phục hoặc nhập lại.
    let is_heaven_enemy = crate::domain::heaven_enemy::roll(draft.world_seed);
    tx.execute(
        "INSERT INTO entities (entity_id, kind, name, description, is_active)
         VALUES (?1, 'character', ?2, 'Người chơi chính', 1)",
        params![player_id, player.name],
    )?;

    tx.execute(
        "INSERT INTO characters (character_id, role, location_id, actual_life_state, known_life_status, is_heaven_enemy)
         VALUES (?1, 'player', ?2, 'alive', 'alive', ?3)",
        params![
            player_id,
            player.start_location_id.as_str(),
            if is_heaven_enemy { 1 } else { 0 }
        ],
    )?;

    // Trần chỉ số lấy từ `attributes::derive` ở cấp 1, không phải hằng số: người chơi
    // vừa tỉnh dậy mang `hp` thấp (bản nháp quyết định), nhưng trần phải khớp bảng dẫn
    // xuất, nếu không lần cộng điểm hay đột phá đầu tiên sẽ làm chỉ số nhảy.
    // Bản nháp do AI sinh có thể đề xuất `hp` vượt trần dẫn xuất — kẹp lại thay vì lỗi,
    // vì đây chỉ là con số làm màu, không phải bất biến của người chơi. Ngoài ra nhân vật
    // vừa tỉnh dậy trong trọng thương nên chỉ được hưởng một nửa trần.
    let player_hp = clamp_opening_vital(player.initial_hp, derived.max_hp);
    let player_qi = clamp_opening_vital(player.initial_qi, derived.max_qi);
    let opening_stamina = clamp_opening_vital(derived.max_stamina, derived.max_stamina);
    tx.execute(
        "INSERT INTO character_stats (
            character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
            physical_atk, spiritual_atk, physical_def, spiritual_def, speed,
            attack, defense, accuracy, evasion, cultivation_progress,
            strength, agility, vitality, energy, unspent_points
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                  ?13, ?14, ?15, ?16, 0, ?17, ?18, ?19, ?20, ?21)",
        params![
            player_id,
            player_hp as i64,
            derived.max_hp as i64,
            player_qi as i64,
            derived.max_qi as i64,
            opening_stamina as i64,
            derived.max_stamina as i64,
            derived.attack as i64,
            derived.attack as i64,
            derived.defense as i64,
            derived.defense as i64,
            derived.evasion as i64,
            derived.attack as i64,
            derived.defense as i64,
            derived.accuracy as i64,
            derived.evasion as i64,
            crate::domain::attributes::BASE_ATTRIBUTE as i64,
            crate::domain::attributes::BASE_ATTRIBUTE as i64,
            crate::domain::attributes::BASE_ATTRIBUTE as i64,
            crate::domain::attributes::BASE_ATTRIBUTE as i64,
            crate::domain::attributes::STARTING_POINTS as i64,
        ],
    )?;

    // 8. NPCs
    let mut npc_ids: BTreeSet<String> = BTreeSet::new();
    for npc in &draft.npcs {
        let npc_id_str = npc.npc_id.as_str().to_string();
        used_entity_ids.insert(npc_id_str.clone());
        npc_ids.insert(npc_id_str.clone());
        tx.execute(
            "INSERT INTO entities (entity_id, kind, name, description, is_active)
             VALUES (?1, 'character', ?2, ?3, 1)",
            params![npc_id_str, npc.name, npc.description],
        )?;
        tx.execute(
            "INSERT INTO characters (character_id, role, location_id, actual_life_state, known_life_status)
             VALUES (?1, 'npc', ?2, 'alive', 'alive')",
            params![npc_id_str, npc.start_location_id.as_str()],
        )?;
        // NPC giữ nguyên trần do bản nháp khai (họ không đi theo thang cấp của người chơi);
        // chỉ số dẫn xuất chiến đấu vẫn suy từ bảng gốc để không lệch khi so tài.
        tx.execute(
            "INSERT INTO character_stats (
                character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
                physical_atk, spiritual_atk, physical_def, spiritual_def, speed,
                attack, defense, accuracy, evasion, cultivation_progress,
                strength, agility, vitality, energy, unspent_points
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                      ?13, ?14, ?15, ?16, 0, ?17, ?18, ?19, ?20, 0)",
            params![
                npc_id_str,
                npc.initial_hp as i64,
                npc.initial_max_hp as i64,
                npc.initial_qi as i64,
                npc.initial_max_qi as i64,
                derived.max_stamina as i64,
                derived.max_stamina as i64,
                derived.attack as i64,
                derived.attack as i64,
                derived.defense as i64,
                derived.defense as i64,
                derived.evasion as i64,
                derived.attack as i64,
                derived.defense as i64,
                derived.accuracy as i64,
                derived.evasion as i64,
                crate::domain::attributes::BASE_ATTRIBUTE as i64,
                crate::domain::attributes::BASE_ATTRIBUTE as i64,
                crate::domain::attributes::BASE_ATTRIBUTE as i64,
                crate::domain::attributes::BASE_ATTRIBUTE as i64,
            ],
        )?;
    }

    // 9. Merge draft.documents with default RAG/guide documents when absent.
    // `world/player/status.md` luôn bị ghi đè bằng bản sinh từ tên người chơi thật, nếu
    // không một bản nháp AI có sẵn hồ sơ sẽ giữ tên cũ và phá tính năng đổi tên.
    let mut merged_docs = draft.documents.clone();
    for (default_path, default_content) in build_default_guide_documents(draft) {
        if default_path == "world/player/status.md" {
            merged_docs.insert(default_path.to_string(), default_content);
        } else {
            merged_docs
                .entry(default_path.to_string())
                .or_insert(default_content);
        }
    }

    for (path, content) in &merged_docs {
        validate_document_path(path)?;
        check_multiline_field("document.content", content)?;

        let mut doc_id = compute_doc_id(path);
        if !used_entity_ids.insert(doc_id.clone()) {
            let mut suffix = 2usize;
            loop {
                let candidate = format!("{doc_id}_{suffix}");
                if used_entity_ids.insert(candidate.clone()) {
                    doc_id = candidate;
                    break;
                }
                suffix += 1;
            }
        }

        let sha256 = sha256_hex(content.as_bytes());

        tx.execute(
            "INSERT INTO entities (entity_id, kind, name, description, is_active)
             VALUES (?1, 'document', ?2, ?2, 1)",
            params![doc_id, path],
        )?;

        tx.execute(
            "INSERT INTO documents (document_id, path, title, content, sha256)
             VALUES (?1, ?2, ?2, ?3, ?4)",
            params![doc_id, path, content, sha256],
        )?;

        // RAG (S3): nạp tài liệu thế giới vào chỉ mục FTS5 ngay trong cùng transaction.
        // Nếu đánh chỉ mục ngoài transaction, save tạo xong mà FTS rỗng vẫn "thành công"
        // và model không bao giờ truy hồi được tri thức nền (`knowledge_policy_v1`).
        crate::engine::knowledge::index_document(&tx, &doc_id, 1, path, content)?;

        let target_entity = resolve_document_entity_target(path, &loc_ids, &npc_ids);
        tx.execute(
            "INSERT INTO entity_documents (entity_id, document_id)
             VALUES (?1, ?2)",
            params![target_entity, doc_id],
        )?;
    }

    // 10. Ảnh chụp bất biến tại revision 1 — reader đọc snapshot lịch sử từ các bảng
    //     `*_by_revision`, nên save mới tạo phải có sẵn ảnh chụp của revision khởi tạo.
    tx.execute(
        "INSERT INTO world_state_revisions (revision, game_time_ms) VALUES (1, 0)",
        [],
    )?;

    for loc in &draft.locations {
        tx.execute(
            "INSERT INTO world_locations_by_revision
                (revision, location_id, name, description, danger_level)
             VALUES (1, ?1, ?2, ?3, ?4)",
            params![
                loc.location_id.as_str(),
                loc.name,
                loc.description,
                loc.danger_level
            ],
        )?;
    }

    for edge in &draft.edges {
        tx.execute(
            "INSERT INTO world_edges_by_revision
                (revision, from_location_id, to_location_id, travel_time_ms, is_bidirectional, description)
             VALUES (1, ?1, ?2, ?3, ?4, NULL)",
            params![
                edge.from.as_str(),
                edge.to.as_str(),
                edge.travel_time_ms as i64,
                if edge.is_bidirectional { 1 } else { 0 },
            ],
        )?;
    }

    tx.execute(
        "INSERT INTO characters_by_revision
            (revision, character_id, role, location_id, actual_life_state, known_life_status, age_at_creation, is_heaven_enemy)
         VALUES (1, ?1, 'player', ?2, 'alive', 'alive', ?3, ?4)",
        params![
            player_id,
            player.start_location_id.as_str(),
            player.age.map(|a| a as i64),
            if is_heaven_enemy { 1 } else { 0 }
        ],
    )?;
    tx.execute(
        "INSERT INTO character_stats_by_revision (
            revision, character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
            attack, defense, accuracy, evasion, cultivation_progress,
            strength, agility, vitality, energy, unspent_points
        ) VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0,
                  ?12, ?13, ?14, ?15, ?16)",
        params![
            player_id,
            player_hp as i64,
            derived.max_hp as i64,
            player_qi as i64,
            derived.max_qi as i64,
            opening_stamina as i64,
            derived.max_stamina as i64,
            derived.attack as i64,
            derived.defense as i64,
            derived.accuracy as i64,
            derived.evasion as i64,
            crate::domain::attributes::BASE_ATTRIBUTE as i64,
            crate::domain::attributes::BASE_ATTRIBUTE as i64,
            crate::domain::attributes::BASE_ATTRIBUTE as i64,
            crate::domain::attributes::BASE_ATTRIBUTE as i64,
            crate::domain::attributes::STARTING_POINTS as i64,
        ],
    )?;

    for npc in &draft.npcs {
        tx.execute(
            "INSERT INTO characters_by_revision
                (revision, character_id, role, location_id, actual_life_state, known_life_status, age_at_creation)
             VALUES (1, ?1, 'npc', ?2, 'alive', 'alive', ?3)",
            params![
                npc.npc_id.as_str(),
                npc.start_location_id.as_str(),
                npc.age.map(|a| a as i64)
            ],
        )?;
        tx.execute(
            "INSERT INTO character_stats_by_revision (
                revision, character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
                attack, defense, accuracy, evasion, cultivation_progress,
                strength, agility, vitality, energy, unspent_points
            ) VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0,
                      ?12, ?13, ?14, ?15, 0)",
            params![
                npc.npc_id.as_str(),
                npc.initial_hp as i64,
                npc.initial_max_hp as i64,
                npc.initial_qi as i64,
                npc.initial_max_qi as i64,
                derived.max_stamina as i64,
                derived.max_stamina as i64,
                derived.attack as i64,
                derived.defense as i64,
                derived.accuracy as i64,
                derived.evasion as i64,
                crate::domain::attributes::BASE_ATTRIBUTE as i64,
                crate::domain::attributes::BASE_ATTRIBUTE as i64,
                crate::domain::attributes::BASE_ATTRIBUTE as i64,
                crate::domain::attributes::BASE_ATTRIBUTE as i64,
            ],
        )?;
    }

    for (path, content) in &merged_docs {
        tx.execute(
            "INSERT INTO documents_by_revision (revision, path, content) VALUES (1, ?1, ?2)",
            params![path, content],
        )?;
    }

    // 11. Trạng thái khởi đầu theo revision: túi đồ, ví tiền, cảnh giới và cửa hàng.
    //     Thiếu bước này thì save mới tạo không thể dùng đồ, mua bán hay tu luyện.
    tx.execute(
        "INSERT INTO currency_accounts (revision, owner_id, currency, balance)
         VALUES (1, ?1, ?2, ?3)",
        params![player_id, DEFAULT_CURRENCY, STARTING_CURRENCY],
    )?;

    for (item_def_id, quantity) in STARTING_INVENTORY {
        tx.execute(
            "INSERT INTO inventory_stacks (revision, owner_id, item_def_id, quantity)
             VALUES (1, ?1, ?2, ?3)",
            params![player_id, item_def_id, quantity],
        )?;
    }

    tx.execute(
        "INSERT INTO cultivation_state
            (revision, character_id, realm_id, realm_name, stage, progress, breakthrough_threshold, is_sealed)
         VALUES (1, ?1, ?2, ?3, 1, 0, ?4, 0)",
        params![
            player_id,
            DEFAULT_REALM_ID,
            DEFAULT_REALM_NAME,
            starting_breakthrough_threshold()
        ],
    )?;
    for npc in &draft.npcs {
        tx.execute(
            "INSERT INTO cultivation_state
                (revision, character_id, realm_id, realm_name, stage, progress, breakthrough_threshold, is_sealed)
             VALUES (1, ?1, ?2, ?3, 1, 0, ?4, 0)",
            params![
                npc.npc_id.as_str(),
                DEFAULT_REALM_ID,
                DEFAULT_REALM_NAME,
                starting_breakthrough_threshold()
            ],
        )?;
    }

    // 12. Kỹ năng nhập môn: definition + gán ở revision 1 để panel Trạng thái có dữ liệu
    //     ngay từ lượt đầu. `character_abilities` phải được `snapshot_per_revision` chép
    //     sang revision sau (xem NHAT-KY 146).
    grant_starter_abilities(&tx, player_id, 1)?;

    // 12b. Trạng trái khởi đầu: nhân vật tỉnh dậy trong trạng thái trọng thương và mất
    //      trí nhớ. Đây là nguồn của dòng "Trạng thái" ở panel và của ngữ cảnh AI; không
    //      có nó thì lượt 1 luôn hiển thị "Bình thường" trong khi cốt truyện nói ngược lại.
    crate::storage::starter_kit::grant_opening_effects(&tx, player_id, 1)?;

    // Cửa hàng khởi đầu đặt tại địa điểm xuất phát của người chơi, bán các món đã seed
    // trong migration 0022 và thu mua nguyên liệu. Người bán là quỹ hệ thống nên luôn
    // tồn tại.
    for (offer_id, item_def_id, unit_price, stock, is_buy_offer) in STARTING_SHOP_OFFERS {
        tx.execute(
            "INSERT INTO shop_offers
                (offer_id, location_id, seller_id, item_def_id, unit_price, stock, is_buy_offer)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                offer_id,
                player.start_location_id.as_str(),
                SYSTEM_TREASURY_ENTITY,
                item_def_id,
                unit_price,
                stock,
                if *is_buy_offer { 1 } else { 0 }
            ],
        )?;
        tx.execute(
            "INSERT INTO shop_stock_by_revision (revision, offer_id, stock) VALUES (1, ?1, ?2)",
            params![offer_id, stock],
        )?;
    }

    tx.commit()?;

    // Strict foreign_key_check (never swallow SQLite errors)
    {
        let mut fk_stmt = conn.prepare("PRAGMA foreign_key_check;")?;
        let mut fk_rows = fk_stmt.query([])?;
        if let Some(row) = fk_rows.next()? {
            let table: String = row.get(0).unwrap_or_default();
            let rowid: i64 = row.get(1).unwrap_or_default();
            let parent_table: String = row.get(2).unwrap_or_default();
            return Err(BootstrapError::ForeignKeyCheckFailed(format!(
                "table={table}, rowid={rowid}, parent={parent_table}"
            )));
        }
    }

    let integrity_check: String = conn.query_row("PRAGMA integrity_check;", [], |r| r.get(0))?;
    if !integrity_check.eq_ignore_ascii_case("ok") {
        return Err(BootstrapError::IntegrityCheckFailed(integrity_check));
    }

    // Checkpoint WAL cleanly before closing and atomic rename
    let (busy, _, _): (i64, i64, i64) =
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    if busy != 0 {
        return Err(BootstrapError::WalCheckpointBusy);
    }

    drop(conn);

    if db_path.exists() {
        return Err(BootstrapError::SaveCollision {
            save_id: save_id.as_str().to_string(),
            reason: "Tệp bản lưu đích vừa xuất hiện trước khi phát hành".to_string(),
        });
    }

    std::fs::rename(&staging_path, db_path)?;
    guard.committed = true;

    let _ = std::fs::remove_file(&staging_wal);
    let _ = std::fs::remove_file(&staging_shm);

    let final_conn = open_save_connection(db_path)?;
    Ok(final_conn)
}

pub struct WorldBootstrapService;

impl WorldBootstrapService {
    pub fn create_minimal_draft() -> WorldDraft {
        WorldDraft::new_minimal()
    }

    pub fn create_template_draft(template_name: &str) -> WorldDraft {
        let mut draft = WorldDraft::new_minimal();
        match template_name {
            "Tu Tiên Cổ Điển" => {
                draft.world_name = "Thế Giới Tu Tiên Cổ Điển".to_string();
                draft.lore_summary =
                    "Đại lục Cửu Châu, linh khí tràn trề, tông môn san sát.".to_string();
                draft.tone = "xianxia".to_string();
            }
            "Hắc Ám Tu Chân" => {
                draft.world_name = "Hắc Ám Tu Chân Giới".to_string();
                draft.lore_summary =
                    "Ma đạo hoành hành, tài nguyên khan hiếm, nhân tâm hiểm ác.".to_string();
                draft.tone = "dark_xianxia".to_string();
            }
            _ => {}
        }
        draft
    }

    pub fn bootstrap_save(
        db_path: &Path,
        save_id: &SaveId,
        draft: &WorldDraft,
    ) -> Result<Connection, BootstrapError> {
        bootstrap_world_save(db_path, save_id, draft)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_rfc3339_formatting_matches_known_epochs() {
        assert_eq!(format_unix_secs_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_unix_secs_rfc3339(1_767_225_600),
            "2026-01-01T00:00:00Z"
        );
        assert_eq!(
            format_unix_secs_rfc3339(1_709_164_800),
            "2024-02-29T00:00:00Z"
        );
    }

    /// Bản nháp thế giới mặc định phải seed cạnh đi lại bằng **phút**, không phải giây.
    ///
    /// `movement_resolver` chép thẳng `travel_time_ms` vào `elapsed_game_ms`, và
    /// `MS_PER_GAME_HOUR = 3 600 000`. Seed cũ 3 000 ms nghĩa là "đi bộ 3 giây xuyên
    /// trấn" — người chơi báo đồng hồ chỉ nhích 06h00 → 06h01 sau một cuộc bỏ chạy.
    /// Ngưỡng dưới đây chỉ chặn tái phát, không khoá con số cụ thể.
    #[test]
    fn minimal_draft_seeds_walkable_travel_times() {
        let draft = WorldBootstrapService::create_minimal_draft();
        assert!(
            !draft.edges.is_empty(),
            "bản nháp tối thiểu phải có ít nhất một cạnh đi lại"
        );
        for edge in &draft.edges {
            assert!(
                edge.travel_time_ms >= 300_000,
                "cạnh {} -> {} chỉ {} ms ({}), phải từ 5 phút trở lên",
                edge.from,
                edge.to,
                edge.travel_time_ms,
                crate::domain::breakthrough_timing::format_span_vi(edge.travel_time_ms)
            );
        }

        // Đường template cũng đi qua `new_minimal`, nên nó phải thừa hưởng bản sửa.
        let templated = WorldBootstrapService::create_template_draft("Tu Tiên Cổ Điển");
        assert_eq!(
            templated.edges[0].travel_time_ms, draft.edges[0].travel_time_ms,
            "template không được còn giữ mốc đi lại cũ"
        );
    }
}
