use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::domain::errors::DomainError;
use crate::domain::ids::{EntityId, EventId, LocationId, validate_control_field};
use crate::domain::outcome::{ClampReason, ResolvedStatDelta};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActualLifeState {
    Alive,
    Unconscious,
    Dead,
}

impl ActualLifeState {
    pub const fn can_act_normally(self) -> bool {
        matches!(self, Self::Alive)
    }

    pub const fn is_dead(self) -> bool {
        matches!(self, Self::Dead)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnownLifeStatus {
    /// Xanh: có bằng chứng còn sống hợp lệ theo góc nhìn hiện tại
    Alive,
    /// Vàng: mất liên lạc / chưa xác minh / tin đồn / bằng chứng hết hạn
    Unknown,
    /// Đỏ: cái chết đã được xác nhận theo nguồn được phép biết
    ConfirmedDead,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifeConditionBadge {
    Unconscious,
    Injured,
    Sealed,
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CharacterRole {
    Player,
    Npc,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CultivationStage {
    pub realm_id: String,
    pub realm_name: String,
    /// Cấp tu luyện (1-based). Ánh xạ sang `(cảnh giới, tầng)` qua `realm_table`.
    pub stage: u32,
}

impl CultivationStage {
    pub fn validate(&self) -> Result<(), DomainError> {
        validate_control_field("cultivation.realm_id", &self.realm_id)?;
        validate_control_field("cultivation.realm_name", &self.realm_name)?;
        if self.realm_id.trim().is_empty() || self.realm_name.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "cultivation",
                reason: "realm_id và realm_name không được rỗng".to_string(),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusConditionTag {
    Sealed,
    Immobilized,
    Injured,
    Missing,
    Shielded,
    Poisoned,
    Custom(String),
}

impl StatusConditionTag {
    /// Ánh xạ chuỗi trong `tags_json` sang tag. Tag lạ trở thành [`Self::Custom`].
    ///
    /// Đây là **nguồn duy nhất** của ánh xạ này: cả `snapshot_reader` (đọc) và
    /// `turn_commit` (ghi) đều đi qua đây để chuỗi ghi ra luôn đọc lại được y nguyên.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "sealed" => Some(Self::Sealed),
            "immobilized" => Some(Self::Immobilized),
            "injured" => Some(Self::Injured),
            "missing" => Some(Self::Missing),
            "shielded" => Some(Self::Shielded),
            "poisoned" => Some(Self::Poisoned),
            other if !other.trim().is_empty() => Some(Self::Custom(other.to_string())),
            _ => None,
        }
    }

    /// Dạng chuỗi lưu trong `tags_json`. Nghịch đảo của [`Self::parse`].
    pub fn as_wire(&self) -> String {
        match self {
            Self::Sealed => "sealed".to_string(),
            Self::Immobilized => "immobilized".to_string(),
            Self::Injured => "injured".to_string(),
            Self::Missing => "missing".to_string(),
            Self::Shielded => "shielded".to_string(),
            Self::Poisoned => "poisoned".to_string(),
            Self::Custom(text) => text.clone(),
        }
    }

    /// Tag hợp lệ để ghi DB: tag chuẩn luôn hợp lệ, `Custom` phải không rỗng và
    /// không chứa ký tự điều khiển.
    pub fn is_wire_safe(&self) -> bool {
        match self {
            Self::Custom(text) => !text.trim().is_empty() && !text.chars().any(char::is_control),
            _ => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusEffect {
    pub id: String,
    pub effect_def_id: String,
    pub tags: BTreeSet<StatusConditionTag>,
    pub starts_at_game_time_ms: u64,
    pub expires_at_game_time_ms: Option<u64>,
    pub source_event_id: Option<EventId>,
}

impl StatusEffect {
    pub fn validate(&self) -> Result<(), DomainError> {
        validate_control_field("status_effect.id", &self.id)?;
        validate_control_field("status_effect.effect_def_id", &self.effect_def_id)?;
        if self.id.trim().is_empty() || self.effect_def_id.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "status_effect",
                reason: "id và effect_def_id không được rỗng".to_string(),
            });
        }
        if let Some(exp) = self.expires_at_game_time_ms
            && exp < self.starts_at_game_time_ms
        {
            return Err(DomainError::InvalidTimeRange {
                starts_at_ms: self.starts_at_game_time_ms,
                ends_at_ms: exp,
            });
        }
        Ok(())
    }

    /// Hiệu lực trên khoảng nửa mở [starts_at_game_time_ms, expires_at_game_time_ms).
    pub fn is_active_at(&self, game_time_ms: u64) -> bool {
        game_time_ms >= self.starts_at_game_time_ms
            && self
                .expires_at_game_time_ms
                .is_none_or(|end| game_time_ms < end)
    }

    pub fn has_tag(&self, tag: &StatusConditionTag) -> bool {
        self.tags.contains(tag)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatKind {
    Hp,
    MaxHp,
    Qi,
    MaxQi,
    Stamina,
    MaxStamina,
    Attack,
    Defense,
    Accuracy,
    Evasion,
    CultivationProgress,
    Strength,
    Agility,
    Vitality,
    Energy,
    UnspentPoints,
}

impl StatKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hp => "hp",
            Self::MaxHp => "max_hp",
            Self::Qi => "qi",
            Self::MaxQi => "max_qi",
            Self::Stamina => "stamina",
            Self::MaxStamina => "max_stamina",
            Self::Attack => "attack",
            Self::Defense => "defense",
            Self::Accuracy => "accuracy",
            Self::Evasion => "evasion",
            Self::CultivationProgress => "cultivation_progress",
            Self::Strength => "strength",
            Self::Agility => "agility",
            Self::Vitality => "vitality",
            Self::Energy => "energy",
            Self::UnspentPoints => "unspent_points",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterStats {
    pub hp: u64,
    pub max_hp: u64,
    pub qi: u64,
    pub max_qi: u64,
    pub stamina: u64,
    pub max_stamina: u64,
    pub attack: u64,
    pub defense: u64,
    pub accuracy: u64,
    pub evasion: u64,
    pub cultivation_progress: u64,
    /// Bốn thuộc tính gốc kiểu MU Online; mọi chỉ số dẫn xuất tính lại từ đây.
    pub strength: u64,
    pub agility: u64,
    pub vitality: u64,
    pub energy: u64,
    /// Điểm thuộc tính chưa tiêu (5 điểm mỗi cấp + điểm kỳ duyên).
    pub unspent_points: u64,
}

impl CharacterStats {
    const MAX_SQLITE_INT: u64 = i64::MAX as u64;

    pub fn validate(&self) -> Result<(), DomainError> {
        let fields = [
            ("hp", self.hp),
            ("max_hp", self.max_hp),
            ("qi", self.qi),
            ("max_qi", self.max_qi),
            ("stamina", self.stamina),
            ("max_stamina", self.max_stamina),
            ("attack", self.attack),
            ("defense", self.defense),
            ("accuracy", self.accuracy),
            ("evasion", self.evasion),
            ("cultivation_progress", self.cultivation_progress),
            ("strength", self.strength),
            ("agility", self.agility),
            ("vitality", self.vitality),
            ("energy", self.energy),
            ("unspent_points", self.unspent_points),
        ];
        for (stat, val) in fields {
            if val > Self::MAX_SQLITE_INT {
                return Err(DomainError::StatInvariantViolation {
                    stat,
                    reason: format!("giá trị {val} vượt quá i64::MAX"),
                });
            }
        }
        if self.hp > self.max_hp {
            return Err(DomainError::StatInvariantViolation {
                stat: "hp",
                reason: format!("hp ({}) vượt quá max_hp ({})", self.hp, self.max_hp),
            });
        }
        if self.qi > self.max_qi {
            return Err(DomainError::StatInvariantViolation {
                stat: "qi",
                reason: format!("qi ({}) vượt quá max_qi ({})", self.qi, self.max_qi),
            });
        }
        if self.stamina > self.max_stamina {
            return Err(DomainError::StatInvariantViolation {
                stat: "stamina",
                reason: format!(
                    "stamina ({}) vượt quá max_stamina ({})",
                    self.stamina, self.max_stamina
                ),
            });
        }
        Ok(())
    }

    pub fn apply_bounded_delta(
        &mut self,
        target: EntityId,
        kind: StatKind,
        requested_delta: i64,
    ) -> Result<ResolvedStatDelta, DomainError> {
        let (current, upper_cap) = match kind {
            StatKind::Hp => (self.hp, Some(self.max_hp)),
            StatKind::Qi => (self.qi, Some(self.max_qi)),
            StatKind::Stamina => (self.stamina, Some(self.max_stamina)),
            StatKind::MaxHp => (self.max_hp, None),
            StatKind::MaxQi => (self.max_qi, None),
            StatKind::MaxStamina => (self.max_stamina, None),
            StatKind::Attack => (self.attack, None),
            StatKind::Defense => (self.defense, None),
            StatKind::Accuracy => (self.accuracy, None),
            StatKind::Evasion => (self.evasion, None),
            StatKind::CultivationProgress => (self.cultivation_progress, None),
            StatKind::Strength => (self.strength, None),
            StatKind::Agility => (self.agility, None),
            StatKind::Vitality => (self.vitality, None),
            StatKind::Energy => (self.energy, None),
            StatKind::UnspentPoints => (self.unspent_points, None),
        };

        let raw_next = (current as i128) + (requested_delta as i128);
        let (clamped_u64, clamp_reason) = match upper_cap {
            Some(cap) => {
                let cap_i128 = cap as i128;
                if raw_next < 0 {
                    (0, Some(ClampReason::MinZeroFloor))
                } else if raw_next > cap_i128 {
                    (cap, Some(ClampReason::MaxCap))
                } else {
                    (raw_next as u64, None)
                }
            }
            None => {
                if raw_next < 0 {
                    (0, Some(ClampReason::MinZeroFloor))
                } else if raw_next > Self::MAX_SQLITE_INT as i128 {
                    return Err(DomainError::ArithmeticOverflow {
                        context: kind.as_str(),
                    });
                } else {
                    (raw_next as u64, None)
                }
            }
        };

        let applied_i128 = (clamped_u64 as i128) - (current as i128);
        let applied_delta =
            i64::try_from(applied_i128).map_err(|_| DomainError::ArithmeticOverflow {
                context: kind.as_str(),
            })?;

        match kind {
            StatKind::Hp => self.hp = clamped_u64,
            StatKind::Qi => self.qi = clamped_u64,
            StatKind::Stamina => self.stamina = clamped_u64,
            StatKind::MaxHp => {
                self.max_hp = clamped_u64;
                if self.hp > self.max_hp {
                    self.hp = self.max_hp;
                }
            }
            StatKind::MaxQi => {
                self.max_qi = clamped_u64;
                if self.qi > self.max_qi {
                    self.qi = self.max_qi;
                }
            }
            StatKind::MaxStamina => {
                self.max_stamina = clamped_u64;
                if self.stamina > self.max_stamina {
                    self.stamina = self.max_stamina;
                }
            }
            StatKind::Attack => self.attack = clamped_u64,
            StatKind::Defense => self.defense = clamped_u64,
            StatKind::Accuracy => self.accuracy = clamped_u64,
            StatKind::Evasion => self.evasion = clamped_u64,
            StatKind::CultivationProgress => self.cultivation_progress = clamped_u64,
            StatKind::Strength => self.strength = clamped_u64,
            StatKind::Agility => self.agility = clamped_u64,
            StatKind::Vitality => self.vitality = clamped_u64,
            StatKind::Energy => self.energy = clamped_u64,
            StatKind::UnspentPoints => self.unspent_points = clamped_u64,
        }

        Ok(ResolvedStatDelta {
            target,
            stat: kind.as_str().to_string(),
            requested_delta,
            applied_delta,
            clamp_reason,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Character {
    pub id: EntityId,
    pub name: String,
    pub role: CharacterRole,
    pub age_at_creation: Option<u32>,
    pub birth_game_time_ms: Option<u64>,
    pub actual_life_state: ActualLifeState,
    pub location_id: LocationId,
    /// **Bản sao dẫn xuất của `cultivation.stage`**, không phải một trục tiến hoá riêng.
    ///
    /// Trò chơi chỉ có **một** trục "lên cấp": tầng cảnh giới (`CultivationStage::stage`,
    /// nguồn sự thật nằm ở `cultivation_state`/`character_stats`). Trường này tồn tại để
    /// các nơi cũ đọc `level` không phải sửa, và `snapshot_reader` luôn gán nó bằng
    /// `stage` khi dựng `Character` từ DB. Đừng ghi giá trị khác vào đây và đừng dùng nó
    /// để quyết định luật — dùng `cultivation.stage` (bất biến #6: một nguồn có thẩm quyền).
    pub level: u32,
    pub cultivation: CultivationStage,
    pub stats: CharacterStats,
    pub status_effects: BTreeMap<String, StatusEffect>,
    /// Bị thiên đạo đánh dấu là **kẻ thù thiên đạo**.
    ///
    /// Khi bật: cảnh giới bị khoá vĩnh viễn ở `Luyện Khí`, `tầng == cấp` (1:1), không
    /// bao giờ lên Trúc Cơ, không dùng được kỹ năng yêu cầu Trúc Cơ trở lên — nhưng cấp
    /// và chỉ số thì **không có trần** (Luyện Khí tầng 10 000 vẫn hợp lệ).
    #[serde(default)]
    pub is_heaven_enemy: bool,
}

impl Character {
    pub fn validate(&self) -> Result<(), DomainError> {
        validate_control_field("character.name", &self.name)?;
        if self.name.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "character.name",
                reason: "tên nhân vật không được rỗng".to_string(),
            });
        }
        self.cultivation.validate()?;
        // `level` là bản sao của `cultivation.stage` (xem tài liệu trường). Lệch nhau là
        // dấu hiệu có nơi đã tự đặt `level` — chặn ngay thay vì để UI hiển thị hai con số
        // "cấp" khác nhau cho cùng một nhân vật.
        if self.level != self.cultivation.stage {
            return Err(DomainError::StatInvariantViolation {
                stat: "level",
                reason: format!(
                    "level ({}) phải bằng cultivation.stage ({})",
                    self.level, self.cultivation.stage
                ),
            });
        }
        self.stats.validate()?;
        if self.actual_life_state == ActualLifeState::Dead && self.stats.hp > 0 {
            return Err(DomainError::StatInvariantViolation {
                stat: "hp",
                reason: "nhân vật đã chết (Dead) không thể có hp > 0".to_string(),
            });
        }
        for effect in self.status_effects.values() {
            effect.validate()?;
        }
        Ok(())
    }

    pub fn has_active_tag_at(&self, tag: &StatusConditionTag, game_time_ms: u64) -> bool {
        self.status_effects
            .values()
            .any(|effect| effect.is_active_at(game_time_ms) && effect.has_tag(tag))
    }

    pub fn is_immobilized_at(&self, game_time_ms: u64) -> bool {
        self.has_active_tag_at(&StatusConditionTag::Immobilized, game_time_ms)
    }

    pub fn is_sealed_at(&self, game_time_ms: u64) -> bool {
        self.has_active_tag_at(&StatusConditionTag::Sealed, game_time_ms)
    }

    pub fn can_move_at(&self, game_time_ms: u64) -> bool {
        self.actual_life_state.can_act_normally() && !self.is_immobilized_at(game_time_ms)
    }

    pub fn can_cultivate_at(&self, game_time_ms: u64) -> bool {
        self.actual_life_state.can_act_normally() && !self.is_sealed_at(game_time_ms)
    }
}

#[cfg(test)]
mod status_condition_tag_tests {
    use super::StatusConditionTag;

    #[test]
    fn parse_and_as_wire_round_trip() {
        for tag in [
            StatusConditionTag::Sealed,
            StatusConditionTag::Immobilized,
            StatusConditionTag::Injured,
            StatusConditionTag::Missing,
            StatusConditionTag::Shielded,
            StatusConditionTag::Poisoned,
            StatusConditionTag::Custom("mất trí nhớ".to_string()),
        ] {
            let wire = tag.as_wire();
            assert_eq!(StatusConditionTag::parse(&wire).as_ref(), Some(&tag));
        }
    }

    #[test]
    fn parse_rejects_blank_and_falls_back_to_custom() {
        assert_eq!(StatusConditionTag::parse("   "), None);
        assert_eq!(StatusConditionTag::parse(""), None);
        assert_eq!(
            StatusConditionTag::parse("cổ độc"),
            Some(StatusConditionTag::Custom("cổ độc".to_string()))
        );
    }

    #[test]
    fn wire_safe_rejects_blank_custom_and_controls() {
        assert!(StatusConditionTag::Injured.is_wire_safe());
        assert!(StatusConditionTag::Custom("mất trí nhớ".to_string()).is_wire_safe());
        assert!(!StatusConditionTag::Custom("  ".to_string()).is_wire_safe());
        assert!(!StatusConditionTag::Custom("a\nb".to_string()).is_wire_safe());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::action::ActionStatus;
    use crate::domain::errors::ErrorCode;

    fn sample_stats() -> CharacterStats {
        CharacterStats {
            hp: 90,
            max_hp: 100,
            qi: 40,
            max_qi: 50,
            stamina: 80,
            max_stamina: 100,
            attack: 12,
            defense: 8,
            accuracy: 90,
            evasion: 10,
            cultivation_progress: 0,
            strength: 10,
            agility: 10,
            vitality: 10,
            energy: 10,
            unspent_points: 0,
        }
    }

    fn sample_character() -> Character {
        Character {
            id: EntityId::new("player_1").unwrap(),
            name: "Lâm Phong".to_string(),
            role: CharacterRole::Player,
            age_at_creation: Some(18),
            birth_game_time_ms: None,
            actual_life_state: ActualLifeState::Alive,
            location_id: LocationId::new("loc_sect_gate").unwrap(),
            level: 1,
            cultivation: CultivationStage {
                realm_id: "qi_refinement".to_string(),
                realm_name: "Luyện Khí".to_string(),
                stage: 1,
            },
            stats: sample_stats(),
            status_effects: BTreeMap::new(),
            is_heaven_enemy: false,
        }
    }

    #[test]
    fn character_stats_validate_rejects_exceeding_max_or_i64_cap() {
        let mut stats = sample_stats();
        stats.hp = 101;
        assert_eq!(
            stats.validate().unwrap_err().code(),
            ErrorCode::StatInvariantViolation
        );

        let mut stats = sample_stats();
        stats.qi = 51;
        assert_eq!(
            stats.validate().unwrap_err().code(),
            ErrorCode::StatInvariantViolation
        );

        let mut stats = sample_stats();
        stats.stamina = 101;
        assert_eq!(
            stats.validate().unwrap_err().code(),
            ErrorCode::StatInvariantViolation
        );

        let mut stats = sample_stats();
        stats.attack = (i64::MAX as u64) + 1;
        assert_eq!(
            stats.validate().unwrap_err().code(),
            ErrorCode::StatInvariantViolation
        );
    }

    #[test]
    fn character_validate_rejects_level_out_of_sync_with_cultivation_stage() {
        let mut ch = sample_character();
        assert!(ch.validate().is_ok(), "level 1 = stage 1");

        // Cùng một nhân vật nhưng `level` tự đặt khác `cultivation.stage`: đây chính là
        // kiểu lệch đã gây ra hai con số "cấp" khác nhau trong UI.
        ch.cultivation.stage = 3;
        assert_eq!(
            ch.validate().unwrap_err().code(),
            ErrorCode::StatInvariantViolation
        );

        ch.level = 3;
        assert!(ch.validate().is_ok(), "đồng bộ lại thì hợp lệ");
    }

    #[test]
    fn character_validate_rejects_dead_with_positive_hp() {
        let mut ch = sample_character();
        ch.actual_life_state = ActualLifeState::Dead;
        ch.stats.hp = 1;
        assert_eq!(
            ch.validate().unwrap_err().code(),
            ErrorCode::StatInvariantViolation
        );

        ch.actual_life_state = ActualLifeState::Unconscious;
        ch.stats.hp = 0;
        assert!(ch.validate().is_ok());

        ch.stats.hp = 5;
        assert!(ch.validate().is_ok());

        ch.actual_life_state = ActualLifeState::Dead;
        ch.stats.hp = 0;
        assert!(ch.validate().is_ok());
    }

    #[test]
    fn status_effect_half_open_interval_and_action_gating() {
        let mut ch = sample_character();
        let immobilized = StatusEffect {
            id: "eff_1".to_string(),
            effect_def_id: "root_snare".to_string(),
            tags: BTreeSet::from([StatusConditionTag::Immobilized]),
            starts_at_game_time_ms: 100,
            expires_at_game_time_ms: Some(500),
            source_event_id: None,
        };
        assert!(!immobilized.is_active_at(99));
        assert!(immobilized.is_active_at(100));
        assert!(immobilized.is_active_at(499));
        assert!(!immobilized.is_active_at(500));

        ch.status_effects.insert("eff_1".to_string(), immobilized);
        assert!(!ch.can_move_at(200));
        assert!(ch.can_cultivate_at(200));
        assert!(ch.can_move_at(500));

        let sealed = StatusEffect {
            id: "eff_2".to_string(),
            effect_def_id: "qi_seal".to_string(),
            tags: BTreeSet::from([StatusConditionTag::Sealed]),
            starts_at_game_time_ms: 100,
            expires_at_game_time_ms: Some(500),
            source_event_id: None,
        };
        ch.status_effects.insert("eff_2".to_string(), sealed);
        assert!(!ch.can_cultivate_at(200));

        ch.actual_life_state = ActualLifeState::Dead;
        ch.stats.hp = 0;
        assert!(!ch.can_move_at(600));
        assert!(!ch.can_cultivate_at(600));
    }

    #[test]
    fn apply_bounded_delta_clamps_max_and_floor_without_overflow() {
        let target = EntityId::new("player_1").unwrap();
        let mut stats = sample_stats();

        let heal = stats
            .apply_bounded_delta(target.clone(), StatKind::Hp, 25)
            .unwrap();
        assert_eq!(stats.hp, 100);
        assert_eq!(heal.requested_delta, 25);
        assert_eq!(heal.applied_delta, 10);
        assert_eq!(heal.clamp_reason, Some(ClampReason::MaxCap));
        assert!(heal.validate().is_ok());

        stats.hp = 10;
        let hit = stats
            .apply_bounded_delta(target.clone(), StatKind::Hp, -25)
            .unwrap();
        assert_eq!(stats.hp, 0);
        assert_eq!(hit.requested_delta, -25);
        assert_eq!(hit.applied_delta, -10);
        assert_eq!(hit.clamp_reason, Some(ClampReason::MinZeroFloor));
        assert!(hit.validate().is_ok());

        stats.hp = 50;
        let huge_heal = stats
            .apply_bounded_delta(target.clone(), StatKind::Hp, i64::MAX)
            .unwrap();
        assert_eq!(stats.hp, 100);
        assert_eq!(huge_heal.applied_delta, 50);
        assert_eq!(huge_heal.clamp_reason, Some(ClampReason::MaxCap));

        stats.attack = i64::MAX as u64 - 5;
        let overflow = stats.apply_bounded_delta(target, StatKind::Attack, 10);
        assert_eq!(overflow.unwrap_err().code(), ErrorCode::ArithmeticOverflow);
    }

    #[test]
    fn life_state_known_status_and_action_status_serialize_distinctly() {
        let actual_alive = serde_json::to_string(&ActualLifeState::Alive).unwrap();
        let known_alive = serde_json::to_string(&KnownLifeStatus::Alive).unwrap();
        let action_success = serde_json::to_string(&ActionStatus::Success).unwrap();
        let action_info = serde_json::to_string(&ActionStatus::Informational).unwrap();

        assert_eq!(actual_alive, "\"alive\"");
        assert_eq!(known_alive, "\"alive\"");
        assert_eq!(action_success, "\"success\"");
        assert_eq!(action_info, "\"informational\"");
        assert_ne!(actual_alive, action_success);
    }
}
