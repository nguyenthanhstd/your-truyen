use std::borrow::Borrow;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::domain::errors::DomainError;

pub const DEFAULT_MAX_ID_BYTES: usize = 128;

pub fn validate_control_field(field: &'static str, raw: &str) -> Result<(), DomainError> {
    if raw.chars().any(char::is_control) {
        return Err(DomainError::InvalidControlCharInControlField { field });
    }
    Ok(())
}

fn is_invisible_or_bidi_format(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'
            | '\u{200C}'
            | '\u{200D}'
            | '\u{FEFF}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

fn is_windows_reserved_device_stem(stem: &str) -> bool {
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    RESERVED.iter().any(|res| stem.eq_ignore_ascii_case(res))
}

pub fn validate_id_str(
    kind: &'static str,
    raw: &str,
    max_bytes: usize,
    path_safe: bool,
) -> Result<(), DomainError> {
    validate_control_field(kind, raw)?;
    if raw.trim().is_empty() {
        return Err(DomainError::InvalidId {
            kind,
            reason: "không được rỗng hoặc chỉ chứa khoảng trắng".to_string(),
        });
    }
    if raw != raw.trim() {
        return Err(DomainError::InvalidId {
            kind,
            reason: "không được có khoảng trắng đầu hoặc cuối".to_string(),
        });
    }
    if raw.len() > max_bytes {
        return Err(DomainError::InvalidId {
            kind,
            reason: format!("độ dài {} byte vượt quá giới hạn {}", raw.len(), max_bytes),
        });
    }
    if path_safe {
        if raw.contains('/') || raw.contains('\\') || raw.contains(':') || raw.contains("..") {
            return Err(DomainError::InvalidId {
                kind,
                reason: "chứa ký tự đường dẫn không an toàn ('/', '\\', ':', '..')".to_string(),
            });
        }
        if raw == "." || raw.ends_with('.') {
            return Err(DomainError::InvalidId {
                kind,
                reason: "không được là '.' hoặc kết thúc bằng '.'".to_string(),
            });
        }
        let stem = raw.split('.').next().unwrap_or(raw);
        if is_windows_reserved_device_stem(stem) {
            return Err(DomainError::InvalidId {
                kind,
                reason: "không được dùng tên thiết bị dành riêng của Windows".to_string(),
            });
        }
        if raw.chars().any(is_invisible_or_bidi_format) {
            return Err(DomainError::InvalidId {
                kind,
                reason: "chứa ký tự định dạng ẩn hoặc đổi chiều Bidi không hợp lệ".to_string(),
            });
        }
    }
    Ok(())
}

macro_rules! validated_id {
    ($name:ident, $kind_name:literal, $path_safe:expr) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            pub fn new(raw: impl Into<String>) -> Result<Self, DomainError> {
                let s = raw.into();
                validate_id_str($kind_name, &s, DEFAULT_MAX_ID_BYTES, $path_safe)?;
                Ok(Self(s))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = DomainError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl FromStr for $name {
            type Err = DomainError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::new(s)
            }
        }

        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let raw = String::deserialize(deserializer)?;
                Self::new(raw).map_err(serde::de::Error::custom)
            }
        }
    };
}

validated_id!(SaveId, "SaveId", true);
validated_id!(RequestId, "RequestId", false);
validated_id!(EntityId, "EntityId", false);
validated_id!(LocationId, "LocationId", false);
validated_id!(ItemDefId, "ItemDefId", false);
validated_id!(ItemInstanceId, "ItemInstanceId", false);
validated_id!(AbilityId, "AbilityId", false);
validated_id!(PlanNodeId, "PlanNodeId", false);
validated_id!(DecisionSlotId, "DecisionSlotId", false);
validated_id!(EventId, "EventId", false);
validated_id!(DocumentId, "DocumentId", false);

impl SaveId {
    pub fn from_uuid(id: uuid::Uuid) -> Self {
        Self(id.hyphenated().to_string())
    }

    pub fn generate() -> Self {
        Self::from_uuid(uuid::Uuid::new_v4())
    }
}

impl LocationId {
    pub fn as_entity_id(&self) -> Result<EntityId, DomainError> {
        EntityId::new(self.as_str())
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Revision(u64);

impl Revision {
    pub const INITIAL: Self = Self(0);

    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }

    pub fn checked_next(self) -> Result<Self, DomainError> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or(DomainError::ArithmeticOverflow {
                context: "Revision::checked_next",
            })
    }

    pub fn try_to_i64(self) -> Result<i64, DomainError> {
        i64::try_from(self.0).map_err(|_| DomainError::ArithmeticOverflow {
            context: "Revision::try_to_i64",
        })
    }
}

impl TryFrom<i64> for Revision {
    type Error = DomainError;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        u64::try_from(value)
            .map(Self)
            .map_err(|_| DomainError::StatInvariantViolation {
                stat: "revision",
                reason: format!("giá trị revision âm không hợp lệ: {value}"),
            })
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TurnId(u64);

impl TurnId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }

    pub fn checked_next(self) -> Result<Self, DomainError> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or(DomainError::ArithmeticOverflow {
                context: "TurnId::checked_next",
            })
    }

    pub fn try_to_i64(self) -> Result<i64, DomainError> {
        i64::try_from(self.0).map_err(|_| DomainError::ArithmeticOverflow {
            context: "TurnId::try_to_i64",
        })
    }
}

impl TryFrom<i64> for TurnId {
    type Error = DomainError;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        u64::try_from(value)
            .map(Self)
            .map_err(|_| DomainError::StatInvariantViolation {
                stat: "turn_id",
                reason: format!("giá trị turn_id âm không hợp lệ: {value}"),
            })
    }
}

impl fmt::Display for TurnId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::errors::ErrorCode;

    #[test]
    fn id_newtypes_reject_empty_whitespace_and_control_chars() {
        for bad_ws in ["", "   ", " player_1", "player_1 "] {
            let err = EntityId::new(bad_ws).expect_err("must reject empty/whitespace");
            assert_eq!(err.code(), ErrorCode::InvalidId);
            assert_eq!(
                RequestId::new(bad_ws).unwrap_err().code(),
                ErrorCode::InvalidId
            );
            assert_eq!(
                LocationId::new(bad_ws).unwrap_err().code(),
                ErrorCode::InvalidId
            );
            assert_eq!(
                PlanNodeId::new(bad_ws).unwrap_err().code(),
                ErrorCode::InvalidId
            );
        }

        for bad_ctrl in ["id\0", "id\n", "id\t", "id\r", "id\x7F", "\x01"] {
            let err = EntityId::new(bad_ctrl).expect_err("must reject control char");
            assert_eq!(err.code(), ErrorCode::InvalidControlCharInControlField);
            assert_eq!(
                RequestId::new(bad_ctrl).unwrap_err().code(),
                ErrorCode::InvalidControlCharInControlField
            );
            assert_eq!(
                DecisionSlotId::new(bad_ctrl).unwrap_err().code(),
                ErrorCode::InvalidControlCharInControlField
            );
        }

        let too_long = "a".repeat(DEFAULT_MAX_ID_BYTES + 1);
        assert_eq!(
            EntityId::new(too_long).unwrap_err().code(),
            ErrorCode::InvalidId
        );

        let loc = LocationId::new("loc_sect_gate").unwrap();
        assert_eq!(loc.as_entity_id().unwrap().as_str(), "loc_sect_gate");
    }

    #[test]
    fn id_serde_deserialization_enforces_validation() {
        assert!(serde_json::from_str::<EntityId>("\"bad\\u0000id\"").is_err());
        assert!(serde_json::from_str::<EntityId>("\"\"").is_err());
        assert!(serde_json::from_str::<RequestId>("\"  padded \"").is_err());

        let valid = EntityId::new("player_1").unwrap();
        let json = serde_json::to_string(&valid).unwrap();
        assert_eq!(json, "\"player_1\"");
        let parsed: EntityId = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, valid);
    }

    #[test]
    fn save_id_rejects_path_traversal_and_separators() {
        for bad in ["../evil", "a/b", "a\\b", "C:foo", ".."] {
            let err = SaveId::new(bad).expect_err("must reject unsafe save id");
            assert_eq!(err.code(), ErrorCode::InvalidId);
            let json = serde_json::to_string(bad).unwrap();
            assert!(serde_json::from_str::<SaveId>(&json).is_err());
        }

        let uuid_id = uuid::Uuid::new_v4();
        let save_id = SaveId::from_uuid(uuid_id);
        assert_eq!(save_id.as_str(), uuid_id.hyphenated().to_string());
        let generated = SaveId::generate();
        assert!(!generated.as_str().is_empty());
    }

    #[test]
    fn save_id_rejects_dot_trailing_dot_windows_reserved_and_invisible_bidi() {
        let invalid_cases = [
            ".",
            "save.",
            "CON",
            "con",
            "con.txt",
            "PRN",
            "AUX",
            "NUL",
            "nul.db",
            "COM1",
            "com9.sqlite",
            "LPT1",
            "lpt9.zip",
            "save\u{200B}1",
            "save\u{200C}1",
            "save\u{200D}1",
            "\u{FEFF}save_1",
            "save\u{202E}1",
            "save\u{2066}1",
            "save\u{2069}1",
        ];

        for bad in invalid_cases {
            let err = SaveId::new(bad).expect_err(&format!("SaveId::new({bad:?}) must fail"));
            assert_eq!(err.code(), ErrorCode::InvalidId);
            let json = serde_json::to_string(bad).unwrap();
            assert!(
                serde_json::from_str::<SaveId>(&json).is_err(),
                "serde_json must reject {bad:?}"
            );
        }

        assert!(SaveId::new("save.001").is_ok());
        assert!(SaveId::new("con_save").is_ok());
    }

    #[test]
    fn revision_and_turn_id_checked_arithmetic_and_i64_bounds() {
        assert_eq!(Revision::INITIAL.as_u64(), 0);
        assert_eq!(Revision::INITIAL.checked_next().unwrap(), Revision::new(1));
        assert_eq!(
            Revision::new(u64::MAX).checked_next().unwrap_err().code(),
            ErrorCode::ArithmeticOverflow
        );
        assert_eq!(
            Revision::new(u64::MAX).try_to_i64().unwrap_err().code(),
            ErrorCode::ArithmeticOverflow
        );
        assert_eq!(
            Revision::try_from(-1i64).unwrap_err().code(),
            ErrorCode::StatInvariantViolation
        );
        assert_eq!(Revision::try_from(12i64).unwrap().as_u64(), 12);

        let turn = TurnId::new(1);
        assert_eq!(turn.checked_next().unwrap(), TurnId::new(2));
        assert_eq!(turn.try_to_i64().unwrap(), 1);
        assert_eq!(
            TurnId::new(u64::MAX).checked_next().unwrap_err().code(),
            ErrorCode::ArithmeticOverflow
        );
        assert_eq!(
            TurnId::try_from(-5i64).unwrap_err().code(),
            ErrorCode::StatInvariantViolation
        );
    }
}
