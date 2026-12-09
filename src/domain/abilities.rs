//! Năng lực nhân vật có kiểu (T59): slot chờ, trạng thái slot, định nghĩa năng lực và
//! capability fact.
//!
//! Ba bất biến lấy từ `.plan/19-phat-trien-nhan-vat-nang-luc-va-quan-he.md`:
//!
//! 1. Slot do luật/mẫu tiến trình tạo ra **có thể chưa có** `ability_id`. Slot đã mở
//!    nhưng chưa chọn năng lực thì **không dùng được** — không tự sinh năng lực để lấp.
//! 2. Cooldown, thiếu năng lượng, bị ngắt đều là **trạng thái sử dụng**, không phải lý do
//!    xoá năng lực đã học.
//! 3. Tổ hợp sáng tạo chỉ dựa trên `CapabilityFact` + effect template của engine; engine
//!    không tự sinh hiệu ứng ngoài những gì nó hiểu được.
//!
//! Mọi phép tính sát thương dùng số nguyên (`base_damage * 6 / 5`) nên không có sai số
//! dấu phẩy động và không thể tràn khi nhân đôi.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::domain::ids::{AbilityId, EntityId, ItemDefId, validate_control_field};

/// Số slot hành động tối đa của một nhân vật.
pub const MAX_ACTIVE_SLOTS: usize = 4;
/// Phiên bản chính sách năng lực, ghi kèm dữ liệu để nâng cấp về sau.
pub const ABILITY_POLICY_VERSION: &str = "ability_policy_v1";
/// Tử số hệ số tăng sát thương khi lên cấp (6/5 = 1.2).
pub const LEVEL_UP_DAMAGE_NUMERATOR: u64 = 6;
/// Mẫu số hệ số tăng sát thương khi lên cấp.
pub const LEVEL_UP_DAMAGE_DENOMINATOR: u64 = 5;

/// Lỗi khi thao tác với năng lực.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AbilityError {
    #[error("Chưa học năng lực '{0}'")]
    AbilityNotLearned(String),

    #[error("Slot {0} chưa gắn năng lực nào")]
    EmptyAbilitySlot(usize),

    #[error(
        "Năng lực '{ability_id}' đang hồi chiêu tới {cooldown_until_ms} ms (hiện tại {current_time_ms} ms)"
    )]
    AbilityOnCooldown {
        ability_id: String,
        cooldown_until_ms: u64,
        current_time_ms: u64,
    },

    #[error("Không đủ {resource} cho năng lực '{ability_id}': cần {required}, còn {available}")]
    InsufficientResource {
        ability_id: String,
        resource: &'static str,
        required: u64,
        available: u64,
    },

    #[error("Nhân vật đang bị phong ấn, không dùng được năng lực")]
    CharacterSealed,

    #[error("Chỉ số slot {0} không hợp lệ, phải trong 1..={MAX_ACTIVE_SLOTS}")]
    InvalidSlotIndex(usize),

    #[error("Slot {slot_index} ở trạng thái '{state}' nên không dùng được")]
    SlotNotUsable {
        slot_index: usize,
        state: AbilitySlotState,
    },

    #[error("Năng lực '{0}' đã tồn tại")]
    DuplicateAbility(String),

    #[error("Năng lực '{0}' không tồn tại")]
    UnknownAbility(String),

    /// Cảnh giới/cấp chưa đủ để dùng năng lực.
    ///
    /// Kẻ thù thiên đạo bị khoá ở Luyện Khí nên mọi năng lực yêu cầu Trúc Cơ trở lên
    /// đều rơi vào lỗi này — đó là cách luật "chỉ có Luyện Khí" được **thực thi**,
    /// không chỉ là lời kể.
    #[error("Năng lực '{ability_id}' cần {required}, nhân vật mới ở {current}")]
    RealmRequirementNotMet {
        ability_id: String,
        /// Nhãn cảnh giới tối thiểu, đã dịch sang tiếng Việt.
        required: String,
        /// Nhãn cảnh giới hiện tại của nhân vật.
        current: String,
        heaven_enemy: bool,
    },

    #[error("Trường '{field}' không hợp lệ: {reason}")]
    ValidationFailed { field: &'static str, reason: String },

    #[error("Tràn số khi tính '{context}'")]
    ArithmeticOverflow { context: &'static str },
}

/// Sáu trạng thái slot năng lực (`.plan/02-gameplay-va-luat-the-gioi.md:115`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbilitySlotState {
    /// Chưa mở, không nhìn thấy nội dung.
    Locked,
    /// Đã mở nhưng chưa chọn năng lực — **không dùng được**.
    Available,
    /// Đang thức tỉnh, chưa hoàn tất.
    Awakening,
    /// Đã học và dùng được.
    Learned,
    /// Bị phong ấn tạm thời, vẫn giữ năng lực.
    Sealed,
    /// Đã quên, phải học lại.
    Forgotten,
}

impl AbilitySlotState {
    /// Mã ổn định dùng cho DB/log/UI.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Locked => "locked",
            Self::Available => "available",
            Self::Awakening => "awakening",
            Self::Learned => "learned",
            Self::Sealed => "sealed",
            Self::Forgotten => "forgotten",
        }
    }

    /// Đọc lại từ mã ổn định.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "locked" => Some(Self::Locked),
            "available" => Some(Self::Available),
            "awakening" => Some(Self::Awakening),
            "learned" => Some(Self::Learned),
            "sealed" => Some(Self::Sealed),
            "forgotten" => Some(Self::Forgotten),
            _ => None,
        }
    }

    /// Chỉ `Learned` mới dùng được. `Sealed` giữ năng lực nhưng chặn sử dụng.
    pub fn is_usable(self) -> bool {
        matches!(self, Self::Learned)
    }

    /// Slot còn giữ năng lực đã học (kể cả khi đang bị phong ấn).
    pub fn holds_ability(self) -> bool {
        matches!(self, Self::Learned | Self::Sealed)
    }
}

impl std::fmt::Display for AbilitySlotState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Định nghĩa một năng lực đã học của nhân vật.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbilityDefinition {
    pub ability_id: AbilityId,
    pub name: String,
    pub level: u16,
    pub proficiency: u32,
    pub qi_cost: u64,
    pub stamina_cost: u64,
    pub cooldown_ms: u64,
    pub base_damage: u64,
    /// Mã cảnh giới tối thiểu (`realm_table` id, ví dụ `"foundation_establishment"`).
    /// `None` = không yêu cầu cảnh giới (mọi pháp môn Luyện Khí).
    #[serde(default)]
    pub requires_realm: Option<String>,
    /// Cấp tối thiểu để dùng năng lực.
    #[serde(default = "default_requires_level")]
    pub requires_level: u32,
}

/// Cấp tối thiểu mặc định của một năng lực: 1 (không chặn ai).
pub const fn default_requires_level() -> u32 {
    1
}

impl AbilityDefinition {
    /// Tạo định nghĩa năng lực ở cấp 1, độ thuần thục 0.
    pub fn new(ability_id: AbilityId, name: impl Into<String>) -> Self {
        Self {
            ability_id,
            name: name.into(),
            level: 1,
            proficiency: 0,
            qi_cost: 0,
            stamina_cost: 0,
            cooldown_ms: 0,
            base_damage: 0,
            requires_realm: None,
            requires_level: default_requires_level(),
        }
    }

    /// Năng lực này có mở cho nhân vật ở `(level, realm_index)` không.
    ///
    /// Kẻ thù thiên đạo bị khoá ở Luyện Khí ([`crate::domain::realm_table::HEAVEN_ENEMY_REALM_INDEX`]):
    /// dù cấp bao nhiêu, `realm_index` luôn là 0 nên mọi năng lực yêu cầu cảnh giới cao
    /// hơn đều bị chặn ở đây — cùng một phép so sánh, không có nhánh đặc biệt.
    pub fn meets_requirement(&self, level: u32, realm_index: usize) -> bool {
        if level < self.requires_level {
            return false;
        }
        match self.requires_realm.as_deref() {
            None => true,
            // Cảnh giới lạ trong dữ liệu: coi như không yêu cầu gì thay vì chặn oan toàn bộ
            // năng lực (bản lưu cũ có thể ghi mã tự do).
            Some(realm_id) => match crate::domain::realm_table::realm_index_of_id(realm_id) {
                Some(required) => realm_index >= required,
                None => true,
            },
        }
    }

    /// Kiểm tra tên và ký tự điều khiển.
    pub fn validate(&self) -> Result<(), AbilityError> {
        if self.name.trim().is_empty() {
            return Err(AbilityError::ValidationFailed {
                field: "name",
                reason: "tên năng lực không được để trống".to_string(),
            });
        }
        validate_control_field("name", &self.name).map_err(|_| AbilityError::ValidationFailed {
            field: "name",
            reason: "tên năng lực chứa ký tự điều khiển".to_string(),
        })?;
        if self.level == 0 {
            return Err(AbilityError::ValidationFailed {
                field: "level",
                reason: "cấp năng lực phải từ 1 trở lên".to_string(),
            });
        }
        Ok(())
    }

    /// Lên một cấp: sát thương nền nhân 6/5 bằng số nguyên, cấp tăng 1.
    pub fn level_up(&mut self) -> Result<u16, AbilityError> {
        let scaled = self
            .base_damage
            .checked_mul(LEVEL_UP_DAMAGE_NUMERATOR)
            .ok_or(AbilityError::ArithmeticOverflow {
                context: "ability_damage_scale",
            })?
            / LEVEL_UP_DAMAGE_DENOMINATOR;
        let next_level = self
            .level
            .checked_add(1)
            .ok_or(AbilityError::ArithmeticOverflow {
                context: "ability_level",
            })?;
        self.base_damage = scaled;
        self.level = next_level;
        Ok(next_level)
    }
}

/// Một slot hành động của nhân vật.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbilitySlot {
    /// Chỉ số 1-based, trong `1..=MAX_ACTIVE_SLOTS`.
    pub slot_index: usize,
    pub state: AbilitySlotState,
    pub ability_id: Option<AbilityId>,
}

impl AbilitySlot {
    /// Tạo slot mới ở trạng thái `Available`, chưa gắn năng lực.
    pub fn new(slot_index: usize) -> Result<Self, AbilityError> {
        if slot_index == 0 || slot_index > MAX_ACTIVE_SLOTS {
            return Err(AbilityError::InvalidSlotIndex(slot_index));
        }
        Ok(Self {
            slot_index,
            state: AbilitySlotState::Available,
            ability_id: None,
        })
    }

    /// Tạo slot với trạng thái cho trước (dùng khi nạp từ DB).
    pub fn with_state(
        slot_index: usize,
        state: AbilitySlotState,
        ability_id: Option<AbilityId>,
    ) -> Result<Self, AbilityError> {
        let mut slot = Self::new(slot_index)?;
        slot.state = state;
        slot.ability_id = ability_id;
        Ok(slot)
    }

    /// Slot này có dùng được ngay không.
    pub fn is_usable(&self) -> bool {
        self.state.is_usable() && self.ability_id.is_some()
    }

    /// Gắn năng lực vào slot và chuyển sang `Learned`.
    pub fn equip(&mut self, ability_id: AbilityId) -> Result<(), AbilityError> {
        if !matches!(
            self.state,
            AbilitySlotState::Available | AbilitySlotState::Learned | AbilitySlotState::Sealed
        ) {
            return Err(AbilityError::SlotNotUsable {
                slot_index: self.slot_index,
                state: self.state,
            });
        }
        self.ability_id = Some(ability_id);
        self.state = AbilitySlotState::Learned;
        Ok(())
    }

    /// Bỏ năng lực khỏi slot, đưa slot về `Available`.
    pub fn unequip(&mut self) -> Result<(), AbilityError> {
        if self.ability_id.is_none() {
            return Err(AbilityError::EmptyAbilitySlot(self.slot_index));
        }
        self.ability_id = None;
        self.state = AbilitySlotState::Available;
        Ok(())
    }
}

/// Mức tin cậy của một capability fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityConfidence {
    Low,
    Medium,
    High,
}

impl CapabilityConfidence {
    /// Mã ổn định dùng cho DB/log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// Đọc lại từ mã ổn định.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// Sự thật về khả năng của một năng lực/vật phẩm: làm được gì, **không** làm được gì,
/// điều kiện, effect template engine hiểu được, nguồn kiểm chứng và độ tin cậy.
///
/// Ví dụ trong `.plan/19`: năng lực biến hình không tự cho vô hạn năng lượng; tạo sương
/// mù không tự tạo hiệu ứng thiếu oxy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityFact {
    pub fact_id: String,
    pub ability_id: Option<AbilityId>,
    pub item_def_id: Option<ItemDefId>,
    pub can_do: String,
    pub cannot_do: String,
    pub conditions: String,
    pub effect_template: Option<String>,
    pub test_source: String,
    pub confidence: CapabilityConfidence,
}

impl CapabilityFact {
    /// Tạo capability fact gắn với một năng lực.
    pub fn for_ability(
        fact_id: impl Into<String>,
        ability_id: AbilityId,
        can_do: impl Into<String>,
    ) -> Self {
        Self {
            fact_id: fact_id.into(),
            ability_id: Some(ability_id),
            item_def_id: None,
            can_do: can_do.into(),
            cannot_do: String::new(),
            conditions: String::new(),
            effect_template: None,
            test_source: String::new(),
            confidence: CapabilityConfidence::Medium,
        }
    }

    /// Kiểm tra fact phải gắn với ít nhất một năng lực hoặc vật phẩm và có mô tả.
    pub fn validate(&self) -> Result<(), AbilityError> {
        if self.fact_id.trim().is_empty() {
            return Err(AbilityError::ValidationFailed {
                field: "fact_id",
                reason: "mã fact không được để trống".to_string(),
            });
        }
        if self.ability_id.is_none() && self.item_def_id.is_none() {
            return Err(AbilityError::ValidationFailed {
                field: "ability_id",
                reason: "fact phải gắn với một năng lực hoặc vật phẩm".to_string(),
            });
        }
        if self.can_do.trim().is_empty() {
            return Err(AbilityError::ValidationFailed {
                field: "can_do",
                reason: "phải mô tả điều năng lực làm được".to_string(),
            });
        }
        Ok(())
    }
}

/// Nhãn "cần gì" của một năng lực, để in thông điệp chặn cho người chơi.
pub fn required_label(definition: &AbilityDefinition) -> String {
    let realm = definition
        .requires_realm
        .as_deref()
        .and_then(crate::domain::realm_table::realm_by_id)
        .map_or("Luyện Khí".to_string(), |r| r.name.to_string());
    if definition.requires_level > 1 {
        format!("{realm} (cấp {})", definition.requires_level)
    } else {
        realm
    }
}

/// Bộ năng lực của một nhân vật: đã học gì, gắn slot nào, đang hồi chiêu gì.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbilityLoadout {
    pub character_id: EntityId,
    pub learned: BTreeMap<AbilityId, AbilityDefinition>,
    pub slots: Vec<AbilitySlot>,
    /// Thời điểm (ms game time) năng lực hết hồi chiêu.
    pub cooldowns: BTreeMap<AbilityId, u64>,
    pub is_sealed: bool,
}

impl AbilityLoadout {
    /// Tạo bộ năng lực rỗng với `MAX_ACTIVE_SLOTS` slot đang `Available`.
    pub fn new(character_id: EntityId) -> Self {
        let slots = (1..=MAX_ACTIVE_SLOTS)
            .filter_map(|index| AbilitySlot::new(index).ok())
            .collect();
        Self {
            character_id,
            learned: BTreeMap::new(),
            slots,
            cooldowns: BTreeMap::new(),
            is_sealed: false,
        }
    }

    /// Học một năng lực mới. Học lại năng lực đã có là lỗi.
    pub fn learn(&mut self, definition: AbilityDefinition) -> Result<(), AbilityError> {
        definition.validate()?;
        if self.learned.contains_key(&definition.ability_id) {
            return Err(AbilityError::DuplicateAbility(
                definition.ability_id.as_str().to_string(),
            ));
        }
        self.learned
            .insert(definition.ability_id.clone(), definition);
        Ok(())
    }

    /// Gắn năng lực đã học vào slot `slot_index` (1-based).
    pub fn equip(&mut self, slot_index: usize, ability_id: &AbilityId) -> Result<(), AbilityError> {
        if !self.learned.contains_key(ability_id) {
            return Err(AbilityError::AbilityNotLearned(
                ability_id.as_str().to_string(),
            ));
        }
        let slot = self.slot_mut(slot_index)?;
        slot.equip(ability_id.clone())
    }

    /// Bỏ năng lực khỏi slot.
    pub fn unequip(&mut self, slot_index: usize) -> Result<(), AbilityError> {
        let slot = self.slot_mut(slot_index)?;
        slot.unequip()
    }

    /// Lên cấp một năng lực đã học, trả về cấp mới.
    pub fn level_up(&mut self, ability_id: &AbilityId) -> Result<u16, AbilityError> {
        let definition = self
            .learned
            .get_mut(ability_id)
            .ok_or_else(|| AbilityError::AbilityNotLearned(ability_id.as_str().to_string()))?;
        definition.level_up()
    }

    /// Thời điểm hết hồi chiêu của năng lực, nếu đang hồi.
    pub fn cooldown_until(&self, ability_id: &AbilityId) -> Option<u64> {
        self.cooldowns.get(ability_id).copied()
    }

    /// Kiểm tra cảnh giới/cấp của người dùng có mở năng lực ở slot `slot_index` không.
    ///
    /// Tách khỏi [`Self::execute_slot`] để resolver dùng lại được cùng một luật mà không
    /// phải trừ tài nguyên thử rồi hoàn lại.
    pub fn check_realm_gate(
        &self,
        slot_index: usize,
        level: u32,
        realm_index: usize,
        heaven_enemy: bool,
    ) -> Result<(), AbilityError> {
        let slot = self
            .slots
            .get(slot_index.saturating_sub(1))
            .filter(|_| (1..=MAX_ACTIVE_SLOTS).contains(&slot_index))
            .ok_or(AbilityError::InvalidSlotIndex(slot_index))?;
        let ability_id = slot
            .ability_id
            .clone()
            .ok_or(AbilityError::EmptyAbilitySlot(slot_index))?;
        let definition = self
            .learned
            .get(&ability_id)
            .ok_or_else(|| AbilityError::AbilityNotLearned(ability_id.as_str().to_string()))?;
        if definition.meets_requirement(level, realm_index) {
            return Ok(());
        }
        Err(AbilityError::RealmRequirementNotMet {
            ability_id: ability_id.as_str().to_string(),
            required: required_label(definition),
            current: crate::domain::realm_table::label(level, heaven_enemy),
            heaven_enemy,
        })
    }

    /// Dùng năng lực ở slot `slot_index`, trừ tài nguyên và đặt hồi chiêu.
    ///
    /// Thứ tự kiểm tra: phong ấn → chỉ số slot → slot trống → đã học → hồi chiêu →
    /// khí → thể lực. Mọi lỗi xảy ra **trước** khi trừ tài nguyên nên tài nguyên
    /// không bị mất khi năng lực không dùng được.
    pub fn execute_slot(
        &mut self,
        slot_index: usize,
        qi: &mut u64,
        stamina: &mut u64,
        current_game_time_ms: u64,
    ) -> Result<u64, AbilityError> {
        if self.is_sealed {
            return Err(AbilityError::CharacterSealed);
        }
        if slot_index == 0 || slot_index > MAX_ACTIVE_SLOTS {
            return Err(AbilityError::InvalidSlotIndex(slot_index));
        }
        let slot = self
            .slots
            .get(slot_index - 1)
            .ok_or(AbilityError::InvalidSlotIndex(slot_index))?;
        let ability_id = slot
            .ability_id
            .clone()
            .ok_or(AbilityError::EmptyAbilitySlot(slot_index))?;
        if !slot.state.is_usable() {
            return Err(AbilityError::SlotNotUsable {
                slot_index,
                state: slot.state,
            });
        }
        let definition = self
            .learned
            .get(&ability_id)
            .ok_or_else(|| AbilityError::AbilityNotLearned(ability_id.as_str().to_string()))?;

        if let Some(until) = self.cooldowns.get(&ability_id).copied()
            && until > current_game_time_ms
        {
            return Err(AbilityError::AbilityOnCooldown {
                ability_id: ability_id.as_str().to_string(),
                cooldown_until_ms: until,
                current_time_ms: current_game_time_ms,
            });
        }

        if *qi < definition.qi_cost {
            return Err(AbilityError::InsufficientResource {
                ability_id: ability_id.as_str().to_string(),
                resource: "Qi",
                required: definition.qi_cost,
                available: *qi,
            });
        }
        if *stamina < definition.stamina_cost {
            return Err(AbilityError::InsufficientResource {
                ability_id: ability_id.as_str().to_string(),
                resource: "Stamina",
                required: definition.stamina_cost,
                available: *stamina,
            });
        }

        let damage = definition.base_damage;
        let qi_cost = definition.qi_cost;
        let stamina_cost = definition.stamina_cost;
        let cooldown_ms = definition.cooldown_ms;

        *qi -= qi_cost;
        *stamina -= stamina_cost;

        if cooldown_ms > 0 {
            let until = current_game_time_ms.checked_add(cooldown_ms).ok_or(
                AbilityError::ArithmeticOverflow {
                    context: "ability_cooldown",
                },
            )?;
            self.cooldowns.insert(ability_id, until);
        }

        Ok(damage)
    }

    fn slot_mut(&mut self, slot_index: usize) -> Result<&mut AbilitySlot, AbilityError> {
        if slot_index == 0 || slot_index > MAX_ACTIVE_SLOTS {
            return Err(AbilityError::InvalidSlotIndex(slot_index));
        }
        self.slots
            .get_mut(slot_index - 1)
            .ok_or(AbilityError::InvalidSlotIndex(slot_index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ability(id: &str) -> AbilityId {
        AbilityId::new(id).expect("valid ability id")
    }

    fn character() -> EntityId {
        EntityId::new("player_1").expect("valid entity id")
    }

    fn definition(id: &str, damage: u64) -> AbilityDefinition {
        let mut def = AbilityDefinition::new(ability(id), "Thanh Phong Kiếm Pháp");
        def.qi_cost = 15;
        def.stamina_cost = 10;
        def.cooldown_ms = 3_000;
        def.base_damage = damage;
        def
    }

    #[test]
    fn slot_state_codes_roundtrip() {
        for state in [
            AbilitySlotState::Locked,
            AbilitySlotState::Available,
            AbilitySlotState::Awakening,
            AbilitySlotState::Learned,
            AbilitySlotState::Sealed,
            AbilitySlotState::Forgotten,
        ] {
            assert_eq!(AbilitySlotState::parse(state.as_str()), Some(state));
        }
        assert_eq!(AbilitySlotState::parse("bogus"), None);
    }

    #[test]
    fn only_learned_slot_is_usable() {
        assert!(AbilitySlotState::Learned.is_usable());
        for state in [
            AbilitySlotState::Locked,
            AbilitySlotState::Available,
            AbilitySlotState::Awakening,
            AbilitySlotState::Sealed,
            AbilitySlotState::Forgotten,
        ] {
            assert!(!state.is_usable(), "{state:?} must not be usable");
        }
        assert!(AbilitySlotState::Sealed.holds_ability());
        assert!(!AbilitySlotState::Available.holds_ability());
    }

    #[test]
    fn available_slot_without_ability_is_not_usable() {
        let slot = AbilitySlot::new(1).expect("valid slot");
        assert_eq!(slot.state, AbilitySlotState::Available);
        assert!(slot.ability_id.is_none());
        assert!(!slot.is_usable(), "slot chưa chọn năng lực không dùng được");
    }

    #[test]
    fn slot_index_out_of_range_rejected() {
        assert_eq!(
            AbilitySlot::new(0).unwrap_err(),
            AbilityError::InvalidSlotIndex(0)
        );
        assert_eq!(
            AbilitySlot::new(MAX_ACTIVE_SLOTS + 1).unwrap_err(),
            AbilityError::InvalidSlotIndex(MAX_ACTIVE_SLOTS + 1)
        );
        assert!(AbilitySlot::new(MAX_ACTIVE_SLOTS).is_ok());
    }

    #[test]
    fn level_up_scales_damage_with_integer_math() {
        let mut def = definition("ab_kim_quang_chuong", 50);
        assert_eq!(def.level_up().expect("level up"), 2);
        assert_eq!(def.base_damage, 60, "50 * 6 / 5 = 60 chính xác");
        assert_eq!(def.level, 2);
    }

    #[test]
    fn level_up_reports_overflow_instead_of_wrapping() {
        let mut def = definition("ab_overflow", u64::MAX);
        assert_eq!(
            def.level_up().unwrap_err(),
            AbilityError::ArithmeticOverflow {
                context: "ability_damage_scale"
            }
        );
        assert_eq!(def.base_damage, u64::MAX, "không đổi khi tràn");
    }

    #[test]
    fn learn_rejects_duplicate_and_invalid() {
        let mut loadout = AbilityLoadout::new(character());
        loadout.learn(definition("ab_a", 10)).expect("learn");
        assert_eq!(
            loadout.learn(definition("ab_a", 10)).unwrap_err(),
            AbilityError::DuplicateAbility("ab_a".to_string())
        );

        let mut blank = AbilityDefinition::new(ability("ab_blank"), "   ");
        blank.base_damage = 1;
        assert!(matches!(
            loadout.learn(blank).unwrap_err(),
            AbilityError::ValidationFailed { field: "name", .. }
        ));
    }

    #[test]
    fn equip_requires_learned_ability() {
        let mut loadout = AbilityLoadout::new(character());
        assert_eq!(
            loadout.equip(1, &ability("ab_missing")).unwrap_err(),
            AbilityError::AbilityNotLearned("ab_missing".to_string())
        );
    }

    #[test]
    fn equip_then_unequip_roundtrip() {
        let mut loadout = AbilityLoadout::new(character());
        loadout.learn(definition("ab_a", 10)).expect("learn");
        loadout.equip(2, &ability("ab_a")).expect("equip");
        assert_eq!(loadout.slots[1].ability_id.as_ref(), Some(&ability("ab_a")));
        assert_eq!(loadout.slots[1].state, AbilitySlotState::Learned);
        assert!(loadout.slots[1].is_usable());

        loadout.unequip(2).expect("unequip");
        assert!(loadout.slots[1].ability_id.is_none());
        assert_eq!(loadout.slots[1].state, AbilitySlotState::Available);
        assert_eq!(
            loadout.unequip(2).unwrap_err(),
            AbilityError::EmptyAbilitySlot(2)
        );
    }

    #[test]
    fn execute_deducts_resources_and_sets_cooldown() {
        let mut loadout = AbilityLoadout::new(character());
        loadout.learn(definition("ab_a", 35)).expect("learn");
        loadout.equip(1, &ability("ab_a")).expect("equip");

        let mut qi = 50u64;
        let mut stamina = 80u64;
        let damage = loadout
            .execute_slot(1, &mut qi, &mut stamina, 1_000)
            .expect("execute");

        assert_eq!(damage, 35);
        assert_eq!(qi, 35);
        assert_eq!(stamina, 70);
        assert_eq!(loadout.cooldown_until(&ability("ab_a")), Some(4_000));
    }

    #[test]
    fn sealed_character_cannot_execute_and_keeps_resources() {
        let mut loadout = AbilityLoadout::new(character());
        loadout.learn(definition("ab_a", 20)).expect("learn");
        loadout.equip(1, &ability("ab_a")).expect("equip");
        loadout.is_sealed = true;

        let mut qi = 50u64;
        let mut stamina = 50u64;
        assert_eq!(
            loadout
                .execute_slot(1, &mut qi, &mut stamina, 1_000)
                .unwrap_err(),
            AbilityError::CharacterSealed
        );
        assert_eq!(qi, 50);
        assert_eq!(stamina, 50);
        assert!(
            loadout.learned.contains_key(&ability("ab_a")),
            "không mất năng lực"
        );
    }

    #[test]
    fn insufficient_qi_keeps_resources_and_ability() {
        let mut loadout = AbilityLoadout::new(character());
        let mut def = definition("ab_a", 150);
        def.qi_cost = 80;
        def.stamina_cost = 40;
        loadout.learn(def).expect("learn");
        loadout.equip(1, &ability("ab_a")).expect("equip");

        let mut qi = 30u64;
        let mut stamina = 100u64;
        assert_eq!(
            loadout
                .execute_slot(1, &mut qi, &mut stamina, 1_000)
                .unwrap_err(),
            AbilityError::InsufficientResource {
                ability_id: "ab_a".to_string(),
                resource: "Qi",
                required: 80,
                available: 30,
            }
        );
        assert_eq!(qi, 30);
        assert_eq!(stamina, 100);
        assert!(loadout.learned.contains_key(&ability("ab_a")));
    }

    #[test]
    fn cooldown_blocks_second_execution() {
        let mut loadout = AbilityLoadout::new(character());
        let mut def = definition("ab_a", 25);
        def.cooldown_ms = 5_000;
        loadout.learn(def).expect("learn");
        loadout.equip(1, &ability("ab_a")).expect("equip");

        let mut qi = 100u64;
        let mut stamina = 100u64;
        loadout
            .execute_slot(1, &mut qi, &mut stamina, 1_000)
            .expect("first");
        assert_eq!(loadout.cooldown_until(&ability("ab_a")), Some(6_000));

        assert_eq!(
            loadout
                .execute_slot(1, &mut qi, &mut stamina, 3_000)
                .unwrap_err(),
            AbilityError::AbilityOnCooldown {
                ability_id: "ab_a".to_string(),
                cooldown_until_ms: 6_000,
                current_time_ms: 3_000,
            }
        );
        assert_eq!(qi, 85, "lần thứ hai không trừ khí");

        // Sau khi hết hồi chiêu thì dùng lại được.
        loadout
            .execute_slot(1, &mut qi, &mut stamina, 6_000)
            .expect("after cooldown");
        assert_eq!(qi, 70);
    }

    #[test]
    fn empty_slot_execution_rejected() {
        let mut loadout = AbilityLoadout::new(character());
        let mut qi = 100u64;
        let mut stamina = 100u64;
        assert_eq!(
            loadout
                .execute_slot(4, &mut qi, &mut stamina, 1_000)
                .unwrap_err(),
            AbilityError::EmptyAbilitySlot(4)
        );
        assert_eq!(
            loadout
                .execute_slot(9, &mut qi, &mut stamina, 1_000)
                .unwrap_err(),
            AbilityError::InvalidSlotIndex(9)
        );
    }

    #[test]
    fn capability_fact_requires_target_and_description() {
        let fact = CapabilityFact::for_ability("cf_1", ability("ab_a"), "tạo sương mù dày");
        assert!(fact.validate().is_ok());

        let mut orphan = fact.clone();
        orphan.ability_id = None;
        assert!(matches!(
            orphan.validate().unwrap_err(),
            AbilityError::ValidationFailed {
                field: "ability_id",
                ..
            }
        ));

        let mut blank = fact;
        blank.can_do = "  ".to_string();
        assert!(matches!(
            blank.validate().unwrap_err(),
            AbilityError::ValidationFailed {
                field: "can_do",
                ..
            }
        ));
    }

    #[test]
    fn confidence_codes_roundtrip() {
        for level in [
            CapabilityConfidence::Low,
            CapabilityConfidence::Medium,
            CapabilityConfidence::High,
        ] {
            assert_eq!(CapabilityConfidence::parse(level.as_str()), Some(level));
        }
        assert_eq!(CapabilityConfidence::parse("certain"), None);
    }

    fn gated(id: &str, realm: &str, level: u32) -> AbilityDefinition {
        let mut def = definition(id, 20);
        def.requires_realm = Some(realm.to_string());
        def.requires_level = level;
        def
    }

    fn loadout_with(def: AbilityDefinition) -> AbilityLoadout {
        let mut loadout = AbilityLoadout::new(character());
        let ability_id = def.ability_id.clone();
        loadout.learn(def).expect("learn");
        loadout.equip(1, &ability_id).expect("equip");
        loadout
    }

    #[test]
    fn qi_refinement_ability_is_open_to_everyone() {
        let loadout = loadout_with(gated("ab_dan_khi", "qi_refinement", 1));
        assert!(
            loadout.check_realm_gate(1, 1, 0, false).is_ok(),
            "Luyện Khí tầng 1 phải dùng được pháp môn Luyện Khí"
        );
        assert!(
            loadout.check_realm_gate(1, 10_000, 0, true).is_ok(),
            "kẻ thù thiên đạo vẫn dùng được pháp môn Luyện Khí"
        );
    }

    #[test]
    fn foundation_ability_is_blocked_for_heaven_enemy_at_any_level() {
        let loadout = loadout_with(gated("ab_phi_kiem", "foundation_establishment", 41));
        let err = loadout
            .check_realm_gate(1, 10_000, 0, true)
            .expect_err("kẻ thù thiên đạo không được dùng kỹ năng Trúc Cơ");
        match err {
            AbilityError::RealmRequirementNotMet {
                required, current, ..
            } => {
                assert!(
                    required.starts_with("Trúc Cơ"),
                    "cần Trúc Cơ, nhận {required}"
                );
                assert_eq!(current, "Luyện Khí tầng 10000");
            }
            other => panic!("sai loại lỗi: {other:?}"),
        }
    }

    #[test]
    fn foundation_ability_opens_at_level_forty_one() {
        let loadout = loadout_with(gated("ab_phi_kiem", "foundation_establishment", 41));
        assert!(
            loadout.check_realm_gate(1, 40, 0, false).is_err(),
            "cấp 40 vẫn là Luyện Khí"
        );
        assert!(
            loadout.check_realm_gate(1, 41, 1, false).is_ok(),
            "cấp 41 đã sang Trúc Cơ"
        );
    }

    #[test]
    fn unknown_realm_id_does_not_block() {
        let loadout = loadout_with(gated("ab_la", "realm_khong_ton_tai", 1));
        assert!(
            loadout.check_realm_gate(1, 1, 0, false).is_ok(),
            "mã cảnh giới lạ trong bản lưu cũ không được chặn oan"
        );
    }

    #[test]
    fn required_label_names_realm_and_level() {
        assert_eq!(
            required_label(&gated("ab_a", "foundation_establishment", 41)),
            "Trúc Cơ (cấp 41)"
        );
        assert_eq!(
            required_label(&definition("ab_b", 1)),
            "Luyện Khí",
            "không yêu cầu cảnh giới thì nhãn là Luyện Khí, không kèm cấp"
        );
    }
}
