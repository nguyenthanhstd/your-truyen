use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::domain::character::Character;
use crate::domain::errors::DomainError;
use crate::domain::ids::{EntityId, LocationId, Revision, SaveId, validate_control_field};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum NarrationPerspective {
    #[default]
    #[serde(alias = "second_person")]
    SecondPersonLimited,
    #[serde(alias = "third_person")]
    ThirdPersonLimited,
    ThirdPersonOmniscient,
}

impl NarrationPerspective {
    pub const fn as_setting_str(self) -> &'static str {
        match self {
            Self::SecondPersonLimited => "second_person_limited",
            Self::ThirdPersonLimited => "third_person_limited",
            Self::ThirdPersonOmniscient => "third_person_omniscient",
        }
    }

    pub fn from_setting_str(raw: &str) -> Option<Self> {
        match raw.trim() {
            "second_person" | "second_person_limited" => Some(Self::SecondPersonLimited),
            "third_person" | "third_person_limited" => Some(Self::ThirdPersonLimited),
            "third_person_omniscient" => Some(Self::ThirdPersonOmniscient),
            _ => None,
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::SecondPersonLimited => "Ngôi thứ hai (Bạn)",
            Self::ThirdPersonLimited => "Ngôi thứ ba hạn tri",
            Self::ThirdPersonOmniscient => "Ngôi thứ ba toàn tri",
        }
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub struct WorldCalendar {
    pub game_time_ms: u64,
}

impl WorldCalendar {
    pub const fn new(game_time_ms: u64) -> Self {
        Self { game_time_ms }
    }

    pub fn advance_ms(self, delta_ms: u64) -> Result<Self, DomainError> {
        self.game_time_ms
            .checked_add(delta_ms)
            .map(|game_time_ms| Self { game_time_ms })
            .ok_or(DomainError::ArithmeticOverflow {
                context: "WorldCalendar::advance_ms",
            })
    }

    pub fn try_to_i64(self) -> Result<i64, DomainError> {
        i64::try_from(self.game_time_ms).map_err(|_| DomainError::ArithmeticOverflow {
            context: "WorldCalendar::try_to_i64",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldSettings {
    pub world_name: String,
    pub tone: String,
    pub content_profile: String,
    pub narration_perspective: NarrationPerspective,
    pub rule_pack: String,
    pub world_seed: u64,
    pub rules_version: String,
    pub rng_algorithm_version: u32,
}

impl Default for WorldSettings {
    fn default() -> Self {
        Self {
            world_name: "Thế Giới Tu Tiên Mặc Định".to_string(),
            tone: "xianxia".to_string(),
            content_profile: "standard".to_string(),
            narration_perspective: NarrationPerspective::SecondPersonLimited,
            rule_pack: "tu_tien_co_ban_v1".to_string(),
            world_seed: 1_234_567_890_123_456_789,
            rules_version: "rules_m1_v1".to_string(),
            rng_algorithm_version: 1,
        }
    }
}

impl WorldSettings {
    pub fn validate(&self) -> Result<(), DomainError> {
        validate_control_field("world_name", &self.world_name)?;
        if self.world_name.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "world_name",
                reason: "không được để trống".to_string(),
            });
        }

        validate_control_field("tone", &self.tone)?;
        if self.tone.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "tone",
                reason: "không được để trống".to_string(),
            });
        }

        validate_control_field("content_profile", &self.content_profile)?;
        if self.content_profile.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "content_profile",
                reason: "không được để trống".to_string(),
            });
        }

        validate_control_field("rule_pack", &self.rule_pack)?;
        if self.rule_pack.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "rule_pack",
                reason: "không được để trống".to_string(),
            });
        }

        validate_control_field("rules_version", &self.rules_version)?;
        if self.rules_version.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "rules_version",
                reason: "không được để trống".to_string(),
            });
        }

        if self.rng_algorithm_version == 0 {
            return Err(DomainError::ValidationFailed {
                field: "rng_algorithm_version",
                reason: "phải lớn hơn 0".to_string(),
            });
        }

        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    pub id: LocationId,
    pub name: String,
    pub description: String,
    pub danger_level: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocationEdge {
    pub from: LocationId,
    pub to: LocationId,
    pub travel_time_ms: u64,
    pub is_bidirectional: bool,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldSnapshot {
    pub save_id: SaveId,
    /// Revision mà snapshot này phản ánh. Đọc trạng thái hiện tại thì bằng revision đã
    /// commit mới nhất; đọc lịch sử thì bằng đúng revision được yêu cầu.
    pub revision: Revision,
    /// Revision mà lượt chơi yêu cầu đọc (giữ lại để đối chiếu; luôn bằng `revision`).
    #[serde(default)]
    pub requested_revision: Revision,
    pub turn_counter: u64,
    /// Đồng hồ thế giới tính bằng mili-giây (cột `world_settings.game_time_ms`).
    #[serde(default)]
    pub game_time_ms: u64,
    /// Seed thế giới của bản lưu (cột `world_settings.world_seed`). Mọi quyết định
    /// ngẫu nhiên đều bắt nguồn từ seed này nên nó phải đi cùng snapshot.
    #[serde(default)]
    pub world_seed: u64,
    pub player_character_id: EntityId,
    pub characters: BTreeMap<EntityId, Character>,
    pub locations: BTreeMap<LocationId, Location>,
    pub edges: Vec<LocationEdge>,
    pub documents: BTreeMap<String, String>,
    /// Tồn kho người chơi: mã định nghĩa vật phẩm → số lượng.
    #[serde(default)]
    pub inventory: BTreeMap<crate::domain::ids::ItemDefId, u32>,
    /// Số dư tiền tệ người chơi: mã tiền tệ (vd `linh_thach`) → số dư.
    #[serde(default)]
    pub wallet: BTreeMap<String, i64>,
    /// Quan hệ có hướng tại revision của snapshot (T26).
    #[serde(default)]
    pub relationships: Vec<crate::domain::relationship::Relationship>,
    /// Tiến trình nhiệm vụ tại revision của snapshot (T25).
    #[serde(default)]
    pub quests: Vec<crate::domain::quest::QuestProgress>,
}

impl WorldSnapshot {
    pub fn find_edge(&self, from: &LocationId, to: &LocationId) -> Option<&LocationEdge> {
        self.edges.iter().find(|e| {
            (&e.from == from && &e.to == to)
                || (e.is_bidirectional && &e.from == to && &e.to == from)
        })
    }

    pub fn get_character(&self, id: &EntityId) -> Option<&Character> {
        self.characters.get(id)
    }

    pub fn get_location(&self, id: &LocationId) -> Option<&Location> {
        self.locations.get(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::errors::ErrorCode;

    #[test]
    fn narration_perspective_serde_aliases_and_setting_strings() {
        let p1: NarrationPerspective = serde_json::from_str("\"second_person\"").unwrap();
        assert_eq!(p1, NarrationPerspective::SecondPersonLimited);
        assert_eq!(p1.as_setting_str(), "second_person_limited");

        let p2: NarrationPerspective = serde_json::from_str("\"third_person\"").unwrap();
        assert_eq!(p2, NarrationPerspective::ThirdPersonLimited);
        assert_eq!(p2.as_setting_str(), "third_person_limited");

        let p3: NarrationPerspective = serde_json::from_str("\"third_person_omniscient\"").unwrap();
        assert_eq!(p3, NarrationPerspective::ThirdPersonOmniscient);

        assert_eq!(
            NarrationPerspective::from_setting_str("second_person"),
            Some(NarrationPerspective::SecondPersonLimited)
        );
        assert_eq!(
            NarrationPerspective::from_setting_str("third_person_limited"),
            Some(NarrationPerspective::ThirdPersonLimited)
        );
        assert_eq!(NarrationPerspective::from_setting_str("unknown"), None);
    }

    #[test]
    fn world_calendar_advance_and_overflow() {
        let cal = WorldCalendar::new(10_000);
        let advanced = cal.advance_ms(5_000).unwrap();
        assert_eq!(advanced.game_time_ms, 15_000);
        assert_eq!(advanced.try_to_i64().unwrap(), 15_000);

        let err = WorldCalendar::new(u64::MAX).advance_ms(1).unwrap_err();
        assert_eq!(err.code(), ErrorCode::ArithmeticOverflow);

        let err_i64 = WorldCalendar::new(u64::MAX).try_to_i64().unwrap_err();
        assert_eq!(err_i64.code(), ErrorCode::ArithmeticOverflow);
    }

    #[test]
    fn world_settings_default_and_validation() {
        let mut settings = WorldSettings::default();
        assert!(settings.validate().is_ok());

        settings.world_name = "   ".to_string();
        assert_eq!(
            settings.validate().unwrap_err().code(),
            ErrorCode::ValidationFailed
        );

        settings = WorldSettings::default();
        settings.tone = "xianxia\n".to_string();
        assert_eq!(
            settings.validate().unwrap_err().code(),
            ErrorCode::InvalidControlCharInControlField
        );

        settings = WorldSettings::default();
        settings.rng_algorithm_version = 0;
        assert_eq!(
            settings.validate().unwrap_err().code(),
            ErrorCode::ValidationFailed
        );
    }
}
