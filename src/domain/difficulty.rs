//! Preset mức độ chơi theo từng save (`.plan/17`, T53).
//!
//! Độ khó chỉ đổi **gợi ý/chiến thuật/ngân sách tài nguyên** mà Rust truyền cho AI và
//! các hệ số áp lên kết quả đã được validator chấp nhận. Nó **không** đổi model, không
//! đổi validator, không đổi seed RNG và không áp hồi tố: mỗi revision giữ đúng preset
//! đã ghi trong `world_settings`.

use serde::{Deserialize, Serialize};

/// Phiên bản chính sách độ khó. Tăng khi ý nghĩa hệ số thay đổi để save cũ đọc được
/// đúng ngữ nghĩa đã ghi.
pub const DIFFICULTY_POLICY_VERSION: &str = "difficulty_policy_v1";

/// Khóa `world_settings` ghi preset hiện hành của save.
pub const DIFFICULTY_PRESET_SETTING_KEY: &str = "difficulty_preset";

/// Khóa `world_settings` ghi ảnh chụp JSON của profile đang áp.
pub const DIFFICULTY_PROFILE_SETTING_KEY: &str = "difficulty_profile_json";

/// Khóa `world_settings` ghi phiên bản chính sách độ khó đang áp.
pub const DIFFICULTY_POLICY_VERSION_SETTING_KEY: &str = "difficulty_policy_version";

/// Năm preset người chơi chọn được khi tạo thế giới hoặc đổi giữa các lượt.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum DifficultyPreset {
    VeryEasy,
    Easy,
    #[default]
    Normal,
    Hard,
    Hardcore,
}

impl DifficultyPreset {
    /// Toàn bộ preset theo thứ tự tăng dần — dùng cho UI lẫn test.
    pub const ALL: [Self; 5] = [
        Self::VeryEasy,
        Self::Easy,
        Self::Normal,
        Self::Hard,
        Self::Hardcore,
    ];

    /// Nhận cả khóa lưu trữ (`sieu_de`), tên hiển thị tiếng Việt (`Siêu dễ`) và tên
    /// tiếng Anh (`very_easy`) để save/import cũ không vỡ.
    pub fn from_str_name(name: &str) -> Option<Self> {
        match name.trim() {
            "sieu_de" | "Siêu dễ" | "very_easy" => Some(Self::VeryEasy),
            "de" | "Dễ" | "easy" => Some(Self::Easy),
            "trung_binh" | "Trung bình" | "normal" => Some(Self::Normal),
            "kho" | "Khó" | "hard" => Some(Self::Hard),
            "than_thanh" | "Thần thánh" | "hardcore" => Some(Self::Hardcore),
            _ => None,
        }
    }

    pub const fn as_setting_key(self) -> &'static str {
        match self {
            Self::VeryEasy => "sieu_de",
            Self::Easy => "de",
            Self::Normal => "trung_binh",
            Self::Hard => "kho",
            Self::Hardcore => "than_thanh",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::VeryEasy => "Siêu dễ",
            Self::Easy => "Dễ",
            Self::Normal => "Trung bình",
            Self::Hard => "Khó",
            Self::Hardcore => "Thần thánh",
        }
    }

    pub fn damage_received_multiplier(&self) -> f32 {
        match self {
            Self::VeryEasy => 0.5,
            Self::Easy => 0.75,
            Self::Normal => 1.0,
            Self::Hard => 1.5,
            Self::Hardcore => 2.0,
        }
    }

    pub fn cultivation_speed_multiplier(&self) -> f32 {
        match self {
            Self::VeryEasy => 1.5,
            Self::Easy => 1.25,
            Self::Normal => 1.0,
            Self::Hard => 0.85,
            Self::Hardcore => 0.7,
        }
    }

    pub fn retreat_penalty(&self) -> u64 {
        match self {
            Self::VeryEasy => 0,
            Self::Easy => 5,
            Self::Normal => 10,
            Self::Hard => 20,
            Self::Hardcore => 50,
        }
    }

    /// Ngân sách tài nguyên gợi ý cho AI — khác nhau theo preset nhưng luôn là gợi ý,
    /// không phải quyền sửa state.
    pub fn resource_budget_multiplier(&self) -> f32 {
        match self {
            Self::VeryEasy => 1.5,
            Self::Easy => 1.25,
            Self::Normal => 1.0,
            Self::Hard => 0.8,
            Self::Hardcore => 0.6,
        }
    }

    /// Hướng dẫn chiến thuật đưa vào system prompt. Chỉ là gợi ý bằng lời.
    pub fn tactics_hint(&self) -> &'static str {
        match self {
            Self::VeryEasy => "Ưu tiên an toàn: cảnh báo nguy hiểm trước, cho thêm cơ hội rút lui.",
            Self::Easy => "Nghiêng về hướng dễ chịu: ít địch mạnh, gợi ý đường an toàn.",
            Self::Normal => "Cân bằng: nguy hiểm và phần thưởng tương xứng.",
            Self::Hard => "Địch chủ động, tài nguyên khan hiếm; chỉ gợi ý khi thật cần.",
            Self::Hardcore => {
                "Khắc nghiệt: địch tối ưu, tài nguyên rất khan, hậu quả nặng nhưng vẫn công bằng."
            }
        }
    }
}

/// Ảnh chụp có phiên bản của profile đang áp cho save. Được ghi vào
/// `world_settings.difficulty_profile_json` để trình gỡ lỗi/export đọc lại đúng
/// ngữ nghĩa tại thời điểm commit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DifficultyProfile {
    pub policy_version: String,
    pub preset: String,
    pub display_name: String,
    pub damage_received_multiplier: f32,
    pub cultivation_speed_multiplier: f32,
    pub retreat_penalty: u64,
    pub resource_budget_multiplier: f32,
}

impl DifficultyProfile {
    pub fn for_preset(preset: DifficultyPreset) -> Self {
        Self {
            policy_version: DIFFICULTY_POLICY_VERSION.to_string(),
            preset: preset.as_setting_key().to_string(),
            display_name: preset.display_name().to_string(),
            damage_received_multiplier: preset.damage_received_multiplier(),
            cultivation_speed_multiplier: preset.cultivation_speed_multiplier(),
            retreat_penalty: preset.retreat_penalty(),
            resource_budget_multiplier: preset.resource_budget_multiplier(),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::json!({
            "policy_version": self.policy_version,
            "preset": self.preset,
            "display_name": self.display_name,
            "damage_received_multiplier": self.damage_received_multiplier,
            "cultivation_speed_multiplier": self.cultivation_speed_multiplier,
            "retreat_penalty": self.retreat_penalty,
            "resource_budget_multiplier": self.resource_budget_multiplier,
        })
        .to_string()
    }

    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::json!({
            "policy_version": self.policy_version,
            "preset": self.preset,
            "display_name": self.display_name,
            "damage_received_multiplier": self.damage_received_multiplier,
            "cultivation_speed_multiplier": self.cultivation_speed_multiplier,
            "retreat_penalty": self.retreat_penalty,
            "resource_budget_multiplier": self.resource_budget_multiplier,
        })
    }
}

/// Lý do một lần đổi độ khó bị từ chối.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DifficultyChangeError {
    /// Lượt đang chạy — đổi giữa lượt sẽ làm kết quả không tái lập được.
    TurnInFlight,
    /// Preset không nhận dạng được.
    UnknownPreset(String),
}

impl std::fmt::Display for DifficultyChangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TurnInFlight => f.write_str("Cannot alter difficulty while a turn is processing"),
            Self::UnknownPreset(raw) => write!(f, "Unknown difficulty preset: {raw}"),
        }
    }
}

impl std::error::Error for DifficultyChangeError {}

/// Kiểm tra một lần đổi preset có được phép hay không. Hàm thuần, không I/O, để
/// engine/UI/storage dùng chung đúng một luật.
pub fn validate_preset_change(
    raw_preset: &str,
    turn_in_flight: bool,
) -> Result<DifficultyPreset, DifficultyChangeError> {
    if turn_in_flight {
        return Err(DifficultyChangeError::TurnInFlight);
    }
    DifficultyPreset::from_str_name(raw_preset)
        .ok_or_else(|| DifficultyChangeError::UnknownPreset(raw_preset.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_preset_is_trung_binh() {
        assert_eq!(DifficultyPreset::default(), DifficultyPreset::Normal);
    }

    #[test]
    fn preset_all_is_ordered_from_easiest_to_hardest() {
        assert_eq!(DifficultyPreset::ALL.len(), 5);
        for pair in DifficultyPreset::ALL.windows(2) {
            assert!(
                pair[0].damage_received_multiplier() <= pair[1].damage_received_multiplier(),
                "damage multiplier phải tăng dần"
            );
            assert!(
                pair[0].cultivation_speed_multiplier() >= pair[1].cultivation_speed_multiplier(),
                "tốc độ tu luyện phải giảm dần"
            );
        }
    }

    #[test]
    fn preset_setting_keys_round_trip() {
        for preset in DifficultyPreset::ALL {
            assert_eq!(
                DifficultyPreset::from_str_name(preset.as_setting_key()),
                Some(preset)
            );
            assert_eq!(
                DifficultyPreset::from_str_name(preset.display_name()),
                Some(preset)
            );
        }
    }

    #[test]
    fn preset_serde_round_trip() {
        for preset in DifficultyPreset::ALL {
            let json = serde_json::to_string(&preset).unwrap();
            let back: DifficultyPreset = serde_json::from_str(&json).unwrap();
            assert_eq!(back, preset);
        }
    }

    #[test]
    fn profile_json_contains_policy_version_and_preset() {
        let value = DifficultyProfile::for_preset(DifficultyPreset::Hardcore).to_json_value();
        assert_eq!(value["policy_version"], DIFFICULTY_POLICY_VERSION);
        assert_eq!(value["preset"], "than_thanh");
        assert_eq!(value["display_name"], "Thần thánh");
        assert_eq!(value["retreat_penalty"], 50);
    }

    #[test]
    fn changing_difficulty_mid_turn_is_rejected() {
        assert_eq!(
            validate_preset_change("kho", true),
            Err(DifficultyChangeError::TurnInFlight)
        );
        assert_eq!(
            validate_preset_change("kho", false),
            Ok(DifficultyPreset::Hard)
        );
    }

    #[test]
    fn unknown_preset_is_rejected() {
        assert_eq!(
            validate_preset_change("super_nightmare_unknown", false),
            Err(DifficultyChangeError::UnknownPreset(
                "super_nightmare_unknown".to_string()
            ))
        );
    }

    #[test]
    fn policy_never_touches_rng_or_validator() {
        // Độ khó chỉ trả hệ số; không có API nào trả seed hay ngưỡng validator.
        let profile = DifficultyProfile::for_preset(DifficultyPreset::Hardcore);
        assert!(!profile.to_json().contains("seed"));
        assert!(!profile.to_json().contains("rng"));
    }
}
