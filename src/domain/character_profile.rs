//! Hồ sơ nhân vật có kiểu (T44): chiều cao, cân nặng, thể chất, tính cách, xuất thân.
//!
//! Mọi số đo dùng newtype **số nguyên** (`MeasurementMm`, `WeightGram`) nên không thể
//! biểu diễn `NaN`/`Infinity` hay tràn số thực. `Option<T>` phân biệt rõ "chưa nhập"
//! (`null`) với giá trị `0` — đúng yêu cầu nghiệm thu T44 "null khác 0, decimal không
//! tràn/NaN".

use serde::{Deserialize, Serialize};

use crate::domain::errors::DomainError;
use crate::domain::ids::{EntityId, validate_control_field};

/// Chiều cao tối đa biểu diễn được: 500 cm.
pub const MAX_HEIGHT_MM: u32 = 5_000;
/// Cân nặng tối đa biểu diễn được: 1000 kg.
pub const MAX_WEIGHT_G: u32 = 1_000_000;
/// Số chữ số thập phân của chiều cao khi nhập theo cm (1 chữ số = mm).
pub const HEIGHT_DECIMALS: u32 = 1;
/// Số chữ số thập phân của cân nặng khi nhập theo kg (3 chữ số = gam).
pub const WEIGHT_DECIMALS: u32 = 3;

/// Lỗi khi đọc/kiểm tra hồ sơ nhân vật.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProfileError {
    #[error("Trường '{field}' không hợp lệ: {reason}")]
    ValidationFailed { field: &'static str, reason: String },

    #[error("Không đọc được số từ trường '{field}': '{input}'")]
    ParseError { field: &'static str, input: String },

    #[error("Trường '{field}' chứa ký tự điều khiển không được phép")]
    ControlCharacter { field: &'static str },

    #[error("Trường '{field}' vượt giới hạn: {value} > {max}")]
    MeasurementOutOfBounds {
        field: &'static str,
        value: u64,
        max: u64,
    },

    #[error("Hồ sơ không khớp nhân vật: mong đợi '{expected}', nhận '{actual}'")]
    CharacterMismatch { expected: String, actual: String },
}

/// Chiều cao tính bằng milimét. Bất biến: `0..=MAX_HEIGHT_MM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MeasurementMm(u32);

impl MeasurementMm {
    /// Tạo chiều cao từ milimét, từ chối giá trị vượt `MAX_HEIGHT_MM`.
    pub fn new(mm: u32) -> Result<Self, ProfileError> {
        if mm > MAX_HEIGHT_MM {
            return Err(ProfileError::MeasurementOutOfBounds {
                field: "height",
                value: u64::from(mm),
                max: u64::from(MAX_HEIGHT_MM),
            });
        }
        Ok(Self(mm))
    }

    /// Giá trị milimét.
    pub fn as_mm(self) -> u32 {
        self.0
    }

    /// Giá trị centimét dạng số thực — chỉ dùng để hiển thị.
    pub fn as_cm(self) -> f64 {
        f64::from(self.0) / 10.0
    }

    /// Đọc chiều cao từ chuỗi người dùng nhập theo cm (chấp nhận `,` hoặc `.`).
    pub fn parse_cm(input: &str) -> Result<Self, ProfileError> {
        let mm = parse_scaled_decimal(input, "height", HEIGHT_DECIMALS)?;
        let mm = u32::try_from(mm).map_err(|_| ProfileError::MeasurementOutOfBounds {
            field: "height",
            value: mm,
            max: u64::from(MAX_HEIGHT_MM),
        })?;
        Self::new(mm)
    }
}

/// Cân nặng tính bằng gam. Bất biến: `0..=MAX_WEIGHT_G`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WeightGram(u32);

impl WeightGram {
    /// Tạo cân nặng từ gam, từ chối giá trị vượt `MAX_WEIGHT_G`.
    pub fn new(g: u32) -> Result<Self, ProfileError> {
        if g > MAX_WEIGHT_G {
            return Err(ProfileError::MeasurementOutOfBounds {
                field: "weight",
                value: u64::from(g),
                max: u64::from(MAX_WEIGHT_G),
            });
        }
        Ok(Self(g))
    }

    /// Giá trị gam.
    pub fn as_g(self) -> u32 {
        self.0
    }

    /// Giá trị kilôgam dạng số thực — chỉ dùng để hiển thị.
    pub fn as_kg(self) -> f64 {
        f64::from(self.0) / 1000.0
    }

    /// Đọc cân nặng từ chuỗi người dùng nhập theo kg (chấp nhận `,` hoặc `.`).
    pub fn parse_kg(input: &str) -> Result<Self, ProfileError> {
        let g = parse_scaled_decimal(input, "weight", WEIGHT_DECIMALS)?;
        let g = u32::try_from(g).map_err(|_| ProfileError::MeasurementOutOfBounds {
            field: "weight",
            value: g,
            max: u64::from(MAX_WEIGHT_G),
        })?;
        Self::new(g)
    }
}

/// Đọc số thập phân theo locale Việt Nam (`"175,5"` hoặc `"175.5"`) rồi nhân thành
/// số nguyên theo `decimals` chữ số thập phân. Làm tròn nửa lên khi nhập dư chữ số.
fn parse_scaled_decimal(
    input: &str,
    field: &'static str,
    decimals: u32,
) -> Result<u64, ProfileError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(ProfileError::ParseError {
            field,
            input: input.to_string(),
        });
    }

    let normalized = trimmed.replace(',', ".");
    if normalized.starts_with('-') || normalized.starts_with('+') {
        return Err(ProfileError::ParseError {
            field,
            input: input.to_string(),
        });
    }

    let mut parts = normalized.split('.');
    let int_part = parts.next().unwrap_or("");
    let frac_part = parts.next().unwrap_or("");
    if parts.next().is_some() {
        return Err(ProfileError::ParseError {
            field,
            input: input.to_string(),
        });
    }
    if int_part.is_empty() && frac_part.is_empty() {
        return Err(ProfileError::ParseError {
            field,
            input: input.to_string(),
        });
    }
    if !int_part.chars().all(|c| c.is_ascii_digit())
        || !frac_part.chars().all(|c| c.is_ascii_digit())
    {
        return Err(ProfileError::ParseError {
            field,
            input: input.to_string(),
        });
    }

    let int_value: u64 = if int_part.is_empty() {
        0
    } else {
        int_part.parse().map_err(|_| ProfileError::ParseError {
            field,
            input: input.to_string(),
        })?
    };

    let keep = decimals as usize;
    let (kept, rest) = if frac_part.len() > keep {
        frac_part.split_at(keep)
    } else {
        (frac_part, "")
    };
    let mut frac_value: u64 = if kept.is_empty() {
        0
    } else {
        kept.parse().map_err(|_| ProfileError::ParseError {
            field,
            input: input.to_string(),
        })?
    };
    for _ in kept.len()..keep {
        frac_value *= 10;
    }

    let factor = 10u64.pow(decimals);
    let overflow = || ProfileError::MeasurementOutOfBounds {
        field,
        value: u64::MAX,
        max: u64::from(if field == "height" {
            MAX_HEIGHT_MM
        } else {
            MAX_WEIGHT_G
        }),
    };
    let mut total = int_value
        .checked_mul(factor)
        .and_then(|v| v.checked_add(frac_value))
        .ok_or_else(overflow)?;
    if rest.chars().next().is_some_and(|c| c >= '5') {
        total = total.checked_add(1).ok_or_else(overflow)?;
    }
    Ok(total)
}

/// Hồ sơ nhân vật có kiểu. Trường `Option` = `None` nghĩa là "chưa nhập", khác hẳn `0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterProfile {
    pub character_id: EntityId,
    pub name: String,
    pub height: Option<MeasurementMm>,
    pub weight: Option<WeightGram>,
    pub physique: Option<String>,
    pub personality: Option<String>,
    pub origin: Option<String>,
    pub background: String,
}

impl CharacterProfile {
    /// Tạo hồ sơ tối thiểu: chỉ có mã nhân vật và tên, mọi trường khác để trống.
    pub fn new(character_id: EntityId, name: impl Into<String>) -> Self {
        Self {
            character_id,
            name: name.into(),
            height: None,
            weight: None,
            physique: None,
            personality: None,
            origin: None,
            background: String::new(),
        }
    }

    /// Kiểm tra tên bắt buộc và ký tự điều khiển trên mọi trường văn bản.
    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.name.trim().is_empty() {
            return Err(ProfileError::ValidationFailed {
                field: "name",
                reason: "tên nhân vật không được để trống".to_string(),
            });
        }
        check_control("name", &self.name)?;
        check_optional_control("physique", self.physique.as_deref())?;
        check_optional_control("personality", self.personality.as_deref())?;
        check_optional_control("origin", self.origin.as_deref())?;
        // `background` cho phép xuống dòng nhưng không cho ký tự điều khiển khác.
        for ch in self.background.chars() {
            if ch.is_control() && ch != '\n' {
                return Err(ProfileError::ControlCharacter {
                    field: "background",
                });
            }
        }
        Ok(())
    }

    /// So sánh với hồ sơ khác và liệt kê các trường đã đổi.
    pub fn diff(&self, other: &Self) -> Result<CharacterProfileDiff, ProfileError> {
        if self.character_id != other.character_id {
            return Err(ProfileError::CharacterMismatch {
                expected: self.character_id.as_str().to_string(),
                actual: other.character_id.as_str().to_string(),
            });
        }
        let mut changed_fields = Vec::new();
        if self.name != other.name {
            changed_fields.push(ProfileField::Name);
        }
        if self.height != other.height {
            changed_fields.push(ProfileField::Height);
        }
        if self.weight != other.weight {
            changed_fields.push(ProfileField::Weight);
        }
        if self.physique != other.physique {
            changed_fields.push(ProfileField::Physique);
        }
        if self.personality != other.personality {
            changed_fields.push(ProfileField::Personality);
        }
        if self.origin != other.origin {
            changed_fields.push(ProfileField::Origin);
        }
        if self.background != other.background {
            changed_fields.push(ProfileField::Background);
        }
        Ok(CharacterProfileDiff {
            character_id: self.character_id.clone(),
            changed_fields,
        })
    }
}

fn check_control(field: &'static str, raw: &str) -> Result<(), ProfileError> {
    validate_control_field(field, raw).map_err(|err| match err {
        DomainError::InvalidControlCharInControlField { .. } => {
            ProfileError::ControlCharacter { field }
        }
        _ => ProfileError::ValidationFailed {
            field,
            reason: err.to_string(),
        },
    })
}

fn check_optional_control(field: &'static str, raw: Option<&str>) -> Result<(), ProfileError> {
    match raw {
        Some(text) => check_control(field, text),
        None => Ok(()),
    }
}

/// Trường có thể thay đổi trong hồ sơ nhân vật.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ProfileField {
    Name,
    Height,
    Weight,
    Physique,
    Personality,
    Origin,
    Background,
}

impl ProfileField {
    /// Mã ổn định dùng cho log/UI.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Height => "height",
            Self::Weight => "weight",
            Self::Physique => "physique",
            Self::Personality => "personality",
            Self::Origin => "origin",
            Self::Background => "background",
        }
    }
}

/// Tập trường đã thay đổi giữa hai phiên bản hồ sơ.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterProfileDiff {
    pub character_id: EntityId,
    pub changed_fields: Vec<ProfileField>,
}

impl CharacterProfileDiff {
    /// Không có trường nào thay đổi.
    pub fn is_empty(&self) -> bool {
        self.changed_fields.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entity(id: &str) -> EntityId {
        EntityId::new(id).expect("valid entity id")
    }

    #[test]
    fn measurement_rejects_out_of_bounds() {
        assert!(MeasurementMm::new(MAX_HEIGHT_MM).is_ok());
        assert!(matches!(
            MeasurementMm::new(MAX_HEIGHT_MM + 1),
            Err(ProfileError::MeasurementOutOfBounds {
                field: "height",
                ..
            })
        ));
        assert!(WeightGram::new(MAX_WEIGHT_G).is_ok());
        assert!(matches!(
            WeightGram::new(MAX_WEIGHT_G + 1),
            Err(ProfileError::MeasurementOutOfBounds {
                field: "weight",
                ..
            })
        ));
    }

    #[test]
    fn parse_cm_accepts_vietnamese_decimal_locale() {
        assert_eq!(MeasurementMm::parse_cm("175,5").unwrap().as_mm(), 1_755);
        assert_eq!(MeasurementMm::parse_cm("180.0").unwrap().as_mm(), 1_800);
        assert_eq!(
            MeasurementMm::parse_cm("  168,8 \t\n").unwrap().as_mm(),
            1_688
        );
        assert_eq!(MeasurementMm::parse_cm("170").unwrap().as_mm(), 1_700);
    }

    #[test]
    fn parse_kg_accepts_vietnamese_decimal_locale() {
        assert_eq!(WeightGram::parse_kg("65,25").unwrap().as_g(), 65_250);
        assert_eq!(WeightGram::parse_kg("68.2").unwrap().as_g(), 68_200);
        assert_eq!(WeightGram::parse_kg("70").unwrap().as_g(), 70_000);
    }

    #[test]
    fn parse_rejects_negative_and_garbage() {
        for bad in ["-10", "-5,5", "abc", "", "   ", "1.2.3", "1,2,3", "1e5"] {
            assert!(
                MeasurementMm::parse_cm(bad).is_err(),
                "expected parse error for {bad:?}"
            );
        }
    }

    #[test]
    fn parse_rounds_extra_fraction_digits() {
        // 175,55 cm -> 1755,5 mm -> làm tròn nửa lên 1756 mm
        assert_eq!(MeasurementMm::parse_cm("175,55").unwrap().as_mm(), 1_756);
        // 65,2504 kg -> 65250,4 g -> 65250 g
        assert_eq!(WeightGram::parse_kg("65,2504").unwrap().as_g(), 65_250);
    }

    #[test]
    fn parse_rejects_overflow_instead_of_wrapping() {
        assert!(MeasurementMm::parse_cm("999999999999999999999").is_err());
        assert!(WeightGram::parse_kg("999999999999999999999").is_err());
    }

    #[test]
    fn optional_measurements_distinguish_null_from_zero() {
        let mut profile = CharacterProfile::new(entity("player_1"), "Lâm Thanh");
        assert_eq!(profile.height, None);
        assert_eq!(profile.weight, None);

        profile.height = Some(MeasurementMm::new(0).unwrap());
        profile.weight = Some(WeightGram::new(0).unwrap());
        let json = serde_json::to_string(&profile).expect("serialize");
        assert!(json.contains("\"height\":0"), "json = {json}");
        assert!(json.contains("\"weight\":0"), "json = {json}");

        profile.height = None;
        profile.weight = None;
        let json = serde_json::to_string(&profile).expect("serialize");
        assert!(json.contains("\"height\":null"), "json = {json}");
        assert!(json.contains("\"weight\":null"), "json = {json}");
    }

    #[test]
    fn validate_rejects_empty_name_and_control_characters() {
        let mut profile = CharacterProfile::new(entity("player_1"), "   ");
        assert!(matches!(
            profile.validate(),
            Err(ProfileError::ValidationFailed { field: "name", .. })
        ));

        profile.name = "Lâm Thanh".to_string();
        profile.validate().expect("valid profile");

        profile.personality = Some("trầm tính\u{0007}".to_string());
        assert_eq!(
            profile.validate(),
            Err(ProfileError::ControlCharacter {
                field: "personality"
            })
        );

        profile.personality = None;
        profile.background = "dòng một\ndòng hai".to_string();
        profile.validate().expect("newline allowed in background");

        profile.background = "dòng một\u{0000}".to_string();
        assert_eq!(
            profile.validate(),
            Err(ProfileError::ControlCharacter {
                field: "background"
            })
        );
    }

    #[test]
    fn diff_lists_changed_fields_only() {
        let before = CharacterProfile::new(entity("player_1"), "Lâm Thanh");
        let mut after = before.clone();
        assert!(before.diff(&after).unwrap().is_empty());

        after.name = "Lâm Thanh Tử".to_string();
        after.height = Some(MeasurementMm::new(1_755).unwrap());
        let diff = before.diff(&after).unwrap();
        assert_eq!(
            diff.changed_fields,
            vec![ProfileField::Name, ProfileField::Height]
        );
        assert!(!diff.is_empty());
    }

    #[test]
    fn diff_rejects_mismatched_character() {
        let a = CharacterProfile::new(entity("player_1"), "A");
        let b = CharacterProfile::new(entity("npc_002"), "B");
        assert!(matches!(
            a.diff(&b),
            Err(ProfileError::CharacterMismatch { .. })
        ));
    }
}
