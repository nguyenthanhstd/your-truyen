use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidId,
    InvalidControlCharInControlField,
    ArithmeticOverflow,
    StatInvariantViolation,
    InvalidTimeRange,
    UnsupportedInCurrentMilestone,
    ActionBlocked,
    EntityNotFound,
    LocationNotFound,
    EdgeNotFound,
    IdempotencyConflict,
    RevisionConflict,
    PlanLocked,
    PlanCycleDetected,
    DuplicateEffectSource,
    EffectMismatch,
    ValidationFailed,
}

impl ErrorCode {
    pub const fn as_code(self) -> &'static str {
        match self {
            Self::InvalidId => "INVALID_ID",
            Self::InvalidControlCharInControlField => "INVALID_CONTROL_CHAR_IN_CONTROL_FIELD",
            Self::ArithmeticOverflow => "ARITHMETIC_OVERFLOW",
            Self::StatInvariantViolation => "STAT_INVARIANT_VIOLATION",
            Self::InvalidTimeRange => "INVALID_TIME_RANGE",
            Self::UnsupportedInCurrentMilestone => "UNSUPPORTED_IN_CURRENT_MILESTONE",
            Self::ActionBlocked => "ACTION_BLOCKED",
            Self::EntityNotFound => "ENTITY_NOT_FOUND",
            Self::LocationNotFound => "LOCATION_NOT_FOUND",
            Self::EdgeNotFound => "EDGE_NOT_FOUND",
            Self::IdempotencyConflict => "IDEMPOTENCY_CONFLICT",
            Self::RevisionConflict => "REVISION_CONFLICT",
            Self::PlanLocked => "PLAN_LOCKED",
            Self::PlanCycleDetected => "PLAN_CYCLE_DETECTED",
            Self::DuplicateEffectSource => "DUPLICATE_EFFECT_SOURCE",
            Self::EffectMismatch => "EFFECT_MISMATCH",
            Self::ValidationFailed => "VALIDATION_FAILED",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_code())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DomainError {
    #[error("[{code}] ID không hợp lệ ({kind}): {reason}", code = ErrorCode::InvalidId)]
    InvalidId { kind: &'static str, reason: String },

    #[error(
        "[{code}] Trường điều khiển '{field}' chứa ký tự điều khiển không hợp lệ",
        code = ErrorCode::InvalidControlCharInControlField
    )]
    InvalidControlCharInControlField { field: &'static str },

    #[error("[{code}] Tràn số học tại '{context}'", code = ErrorCode::ArithmeticOverflow)]
    ArithmeticOverflow { context: &'static str },

    #[error("[{code}] Vi phạm bất biến chỉ số '{stat}': {reason}", code = ErrorCode::StatInvariantViolation)]
    StatInvariantViolation { stat: &'static str, reason: String },

    #[error(
        "[{code}] Khoảng thời gian không hợp lệ: start={starts_at_ms}, end={ends_at_ms}",
        code = ErrorCode::InvalidTimeRange
    )]
    InvalidTimeRange { starts_at_ms: u64, ends_at_ms: u64 },

    #[error(
        "[{code}] Tính năng chưa mở ở milestone hiện tại: {feature}",
        code = ErrorCode::UnsupportedInCurrentMilestone
    )]
    UnsupportedInCurrentMilestone { feature: &'static str },

    #[error("[{code}] Hành động bị chặn: {reason}", code = ErrorCode::ActionBlocked)]
    ActionBlocked { reason: String },

    #[error("[{code}] Trùng nguồn hiệu lực (cause, ordinal): {detail}", code = ErrorCode::DuplicateEffectSource)]
    DuplicateEffectSource { detail: String },

    #[error("[{code}] Lỗi xác thực dữ liệu domain ({field}): {reason}", code = ErrorCode::ValidationFailed)]
    ValidationFailed { field: &'static str, reason: String },
}

impl DomainError {
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::InvalidId { .. } => ErrorCode::InvalidId,
            Self::InvalidControlCharInControlField { .. } => {
                ErrorCode::InvalidControlCharInControlField
            }
            Self::ArithmeticOverflow { .. } => ErrorCode::ArithmeticOverflow,
            Self::StatInvariantViolation { .. } => ErrorCode::StatInvariantViolation,
            Self::InvalidTimeRange { .. } => ErrorCode::InvalidTimeRange,
            Self::UnsupportedInCurrentMilestone { .. } => ErrorCode::UnsupportedInCurrentMilestone,
            Self::ActionBlocked { .. } => ErrorCode::ActionBlocked,
            Self::DuplicateEffectSource { .. } => ErrorCode::DuplicateEffectSource,
            Self::ValidationFailed { .. } => ErrorCode::ValidationFailed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_error_codes_and_display_are_stable() {
        let cases = [
            (
                DomainError::InvalidId {
                    kind: "EntityId",
                    reason: "rỗng".to_string(),
                },
                ErrorCode::InvalidId,
                "INVALID_ID",
            ),
            (
                DomainError::InvalidControlCharInControlField {
                    field: "request_id",
                },
                ErrorCode::InvalidControlCharInControlField,
                "INVALID_CONTROL_CHAR_IN_CONTROL_FIELD",
            ),
            (
                DomainError::ArithmeticOverflow {
                    context: "Revision::checked_next",
                },
                ErrorCode::ArithmeticOverflow,
                "ARITHMETIC_OVERFLOW",
            ),
            (
                DomainError::StatInvariantViolation {
                    stat: "hp",
                    reason: "vượt max_hp".to_string(),
                },
                ErrorCode::StatInvariantViolation,
                "STAT_INVARIANT_VIOLATION",
            ),
            (
                DomainError::InvalidTimeRange {
                    starts_at_ms: 200,
                    ends_at_ms: 100,
                },
                ErrorCode::InvalidTimeRange,
                "INVALID_TIME_RANGE",
            ),
            (
                DomainError::UnsupportedInCurrentMilestone { feature: "Attack" },
                ErrorCode::UnsupportedInCurrentMilestone,
                "UNSUPPORTED_IN_CURRENT_MILESTONE",
            ),
            (
                DomainError::ActionBlocked {
                    reason: "bị phong ấn".to_string(),
                },
                ErrorCode::ActionBlocked,
                "ACTION_BLOCKED",
            ),
            (
                DomainError::DuplicateEffectSource {
                    detail: "n1#0".to_string(),
                },
                ErrorCode::DuplicateEffectSource,
                "DUPLICATE_EFFECT_SOURCE",
            ),
            (
                DomainError::ValidationFailed {
                    field: "text",
                    reason: "rỗng".to_string(),
                },
                ErrorCode::ValidationFailed,
                "VALIDATION_FAILED",
            ),
        ];

        for (err, expected_code, expected_str) in cases {
            assert_eq!(err.code(), expected_code);
            assert_eq!(err.code().as_code(), expected_str);
            assert_eq!(err.code().to_string(), expected_str);
            let rendered = err.to_string();
            assert!(!rendered.is_empty());
            assert!(rendered.contains(expected_str));
        }
    }
}
