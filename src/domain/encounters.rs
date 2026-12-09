//! Cơ hội khám phá và roll 50/50 của khu hỗn hợp (`.plan/17`, T55).
//!
//! Quy tắc cốt lõi:
//!
//! - Roll **chỉ** xảy ra ở *cơ hội khám phá*: bước vào khu con mới hoặc hoàn thành một
//!   chặng khám phá. Không roll theo mỗi tin nhắn.
//! - Roll là số nguyên `[0, 9999]`; `< 5000` nghĩa là có nguy hiểm mới.
//! - Kết quả được **lưu lại** kèm opportunity ID + seed + địa điểm + revision. Retry,
//!   tải lại, đổi API không được roll lại.
//! - Không có nguy hiểm mới **không** xóa threat đang tồn tại.
//! - Độ khó không đổi tỉ lệ 50/50.
//! - Seed lấy từ `world_seed` + opportunity ID, **không** lấy từ request ID của UI.
//! - Bộ đếm `exploration_sequence` chỉ tăng khi có hành động hợp lệ tạo cơ hội mới.

use serde::{Deserialize, Serialize};

use crate::domain::errors::DomainError;
use crate::domain::ids::{DecisionSlotId, LocationId, Revision, validate_control_field};
use crate::domain::rng::DeterministicRng;
use crate::domain::zones::DangerClass;

/// Ngưỡng roll: `< 5000` là có nguy hiểm mới, `>= 5000` là không.
pub const ENCOUNTER_TRIGGER_THRESHOLD: u32 = 5_000;

/// Không gian roll `[0, 10000)`.
pub const ENCOUNTER_ROLL_SPACE: u32 = 10_000;

/// Namespace RNG cho roll cơ hội khám phá.
pub const ENCOUNTER_RNG_NAMESPACE: &str = "encounter";

/// Phiên bản chính sách roll. Đổi ngưỡng phải tăng version.
pub const ENCOUNTER_POLICY_VERSION: &str = "encounter_policy_v1";

/// Loại sự kiện tạo ra một cơ hội khám phá.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpportunityKind {
    /// Bước vào một khu con mới.
    EnterSubZone,
    /// Hoàn thành một chặng khám phá.
    CompleteExplorationLeg,
}

impl OpportunityKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EnterSubZone => "enter_sub_zone",
            Self::CompleteExplorationLeg => "complete_exploration_leg",
        }
    }
}

/// Một cơ hội khám phá đã được đánh giá và **lưu lại**. Đọc lại từ DB phải trả về
/// đúng `roll`/`triggered` cũ, không roll lại.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncounterOpportunity {
    /// ID tất định suy ra từ nhánh + chặng + số thứ tự khám phá.
    pub opportunity_id: String,
    pub location_id: LocationId,
    pub kind: OpportunityKind,
    /// Số thứ tự khám phá trong nhánh; chỉ tăng khi có hành động hợp lệ tạo cơ hội mới.
    pub exploration_sequence: u64,
    /// Revision mà cơ hội được đánh giá.
    pub revision: Revision,
    /// `world_seed` dùng để suy ra seed roll.
    pub world_seed: u64,
    /// Kết quả roll `[0, 9999]`; `None` nghĩa là khu vực này không roll (an toàn hoặc
    /// nguy hiểm thường trực).
    pub roll: Option<u32>,
    /// `roll < 5000`; luôn `false` khi `roll` là `None`.
    pub triggered: bool,
    pub policy_version: String,
}

impl EncounterOpportunity {
    pub fn validate(&self) -> Result<(), DomainError> {
        validate_control_field("encounter_opportunity.opportunity_id", &self.opportunity_id)?;
        validate_control_field("encounter_opportunity.policy_version", &self.policy_version)?;
        if self.opportunity_id.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "encounter_opportunity.opportunity_id",
                reason: "không được rỗng".to_string(),
            });
        }
        if self.policy_version.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "encounter_opportunity.policy_version",
                reason: "không được rỗng".to_string(),
            });
        }
        if let Some(roll) = self.roll {
            if roll >= ENCOUNTER_ROLL_SPACE {
                return Err(DomainError::ValidationFailed {
                    field: "encounter_opportunity.roll",
                    reason: format!(
                        "roll {} nằm ngoài khoảng [0, {})",
                        roll, ENCOUNTER_ROLL_SPACE
                    ),
                });
            }
            if self.triggered != (roll < ENCOUNTER_TRIGGER_THRESHOLD) {
                return Err(DomainError::ValidationFailed {
                    field: "encounter_opportunity.triggered",
                    reason: format!(
                        "triggered={} không khớp roll={} (ngưỡng {})",
                        self.triggered, roll, ENCOUNTER_TRIGGER_THRESHOLD
                    ),
                });
            }
        } else if self.triggered {
            return Err(DomainError::ValidationFailed {
                field: "encounter_opportunity.triggered",
                reason: "không roll thì không thể kích hoạt".to_string(),
            });
        }
        Ok(())
    }
}

/// Sinh ID tất định cho một cơ hội khám phá từ nhánh + chặng + số thứ tự.
///
/// Dùng chính `opportunity_id` này làm `DecisionSlotId` cho RNG, nên cùng
/// `(world_seed, opportunity_id)` luôn cho cùng roll — kể cả sau khi khôi phục/import
/// với save ID mới.
pub fn opportunity_id_for(
    branch_id: &str,
    location_id: &LocationId,
    exploration_sequence: u64,
) -> Result<String, DomainError> {
    validate_control_field("encounter_opportunity.branch_id", branch_id)?;
    if branch_id.trim().is_empty() {
        return Err(DomainError::ValidationFailed {
            field: "encounter_opportunity.branch_id",
            reason: "không được rỗng".to_string(),
        });
    }
    Ok(format!(
        "opp_{}_{}_{}",
        branch_id,
        location_id.as_str(),
        exploration_sequence
    ))
}

/// Ngưỡng quyết định: roll `< 5000` nghĩa là có nguy hiểm mới.
///
/// Tách riêng để biên 4999/5000 kiểm thử được mà không phụ thuộc RNG.
pub fn is_trigger_roll(roll: u32) -> bool {
    roll < ENCOUNTER_TRIGGER_THRESHOLD
}

/// Tung roll cho một cơ hội khám phá. Trả `(roll, triggered)`.
///
/// Seed suy ra từ `world_seed` + `opportunity_id` (namespace `encounter`), **không**
/// dùng request ID của UI, nên retry/hủy-rồi-gửi-lại cho cùng kết quả.
pub fn roll_encounter(world_seed: u64, opportunity_id: &str) -> Result<(u32, bool), DomainError> {
    let slot = DecisionSlotId::new(opportunity_id)?;
    let mut rng = DeterministicRng::for_slot(
        world_seed,
        ENCOUNTER_RNG_NAMESPACE,
        ENCOUNTER_POLICY_VERSION,
        &slot,
    );
    let roll = rng.roll_basis_points();
    Ok((roll, is_trigger_roll(roll)))
}

/// Đánh giá một cơ hội khám phá tại `location` với `danger_class` cho trước.
///
/// - `Safe` → không roll, `triggered = false`, `roll = 0`.
/// - `Dangerous` → không roll 50/50 (đã có threat thường trực), `triggered = false`.
/// - `Mixed` → roll `[0, 9999]`, `< 5000` là có nguy hiểm mới.
///
/// Kết quả trả về đã sẵn sàng để ghi vào `encounter_opportunities`.
pub fn evaluate_mixed_encounter(
    world_seed: u64,
    location_id: &LocationId,
    danger_class: DangerClass,
    kind: OpportunityKind,
    exploration_sequence: u64,
    revision: Revision,
    branch_id: &str,
) -> Result<EncounterOpportunity, DomainError> {
    let opportunity_id = opportunity_id_for(branch_id, location_id, exploration_sequence)?;
    let rolled = if danger_class.rolls_encounter() {
        Some(roll_encounter(world_seed, &opportunity_id)?)
    } else {
        None
    };
    let opportunity = EncounterOpportunity {
        opportunity_id,
        location_id: location_id.clone(),
        kind,
        exploration_sequence,
        revision,
        world_seed,
        roll: rolled.map(|(roll, _)| roll),
        triggered: rolled.is_some_and(|(_, triggered)| triggered),
        policy_version: ENCOUNTER_POLICY_VERSION.to_string(),
    };
    opportunity.validate()?;
    Ok(opportunity)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loc(id: &str) -> LocationId {
        LocationId::new(id).unwrap()
    }

    #[test]
    fn threshold_boundary_is_exact() {
        // Ngưỡng là `< 5000`; 4999 kích hoạt, 5000 thì không.
        assert!(is_trigger_roll(4_999));
        assert!(!is_trigger_roll(5_000));
        assert!(is_trigger_roll(0));
        assert!(!is_trigger_roll(9_999));
        assert_eq!(ENCOUNTER_TRIGGER_THRESHOLD, 5_000);
        assert_eq!(ENCOUNTER_ROLL_SPACE, 10_000);
    }

    #[test]
    fn safe_zone_never_rolls() {
        let opp = evaluate_mixed_encounter(
            42,
            &loc("loc_sect_gate"),
            DangerClass::Safe,
            OpportunityKind::EnterSubZone,
            1,
            Revision::new(2),
            "branch_main",
        )
        .unwrap();
        assert_eq!(opp.roll, None);
        assert!(!opp.triggered);
        opp.validate().unwrap();
    }

    #[test]
    fn dangerous_zone_does_not_roll_50_50() {
        let opp = evaluate_mixed_encounter(
            42,
            &loc("loc_dragon_abyss"),
            DangerClass::Dangerous,
            OpportunityKind::EnterSubZone,
            1,
            Revision::new(2),
            "branch_main",
        )
        .unwrap();
        assert_eq!(opp.roll, None);
        assert!(!opp.triggered);
    }

    #[test]
    fn mixed_zone_roll_is_deterministic_and_replayable() {
        let args = (
            1_234_567_890_123_456_789u64,
            loc("loc_outer_courtyard"),
            DangerClass::Mixed,
            OpportunityKind::CompleteExplorationLeg,
            7,
            Revision::new(11),
            "branch_main",
        );
        let first =
            evaluate_mixed_encounter(args.0, &args.1, args.2, args.3, args.4, args.5, args.6)
                .unwrap();
        let second =
            evaluate_mixed_encounter(args.0, &args.1, args.2, args.3, args.4, args.5, args.6)
                .unwrap();
        assert_eq!(first, second, "cùng seed + opportunity phải cho cùng roll");
        let roll = first.roll.expect("khu mixed phải roll");
        assert!(roll < ENCOUNTER_ROLL_SPACE);
        assert_eq!(first.triggered, roll < ENCOUNTER_TRIGGER_THRESHOLD);
        first.validate().unwrap();
    }

    #[test]
    fn different_sequence_or_seed_changes_roll() {
        let base = evaluate_mixed_encounter(
            42,
            &loc("loc_outer_courtyard"),
            DangerClass::Mixed,
            OpportunityKind::EnterSubZone,
            1,
            Revision::new(2),
            "branch_main",
        )
        .unwrap();
        let other_seq = evaluate_mixed_encounter(
            42,
            &loc("loc_outer_courtyard"),
            DangerClass::Mixed,
            OpportunityKind::EnterSubZone,
            2,
            Revision::new(2),
            "branch_main",
        )
        .unwrap();
        let other_seed = evaluate_mixed_encounter(
            43,
            &loc("loc_outer_courtyard"),
            DangerClass::Mixed,
            OpportunityKind::EnterSubZone,
            1,
            Revision::new(2),
            "branch_main",
        )
        .unwrap();
        assert_ne!(base.opportunity_id, other_seq.opportunity_id);
        assert_ne!(base.roll, other_seq.roll);
        assert_ne!(base.roll, other_seed.roll);
    }

    #[test]
    fn roll_does_not_depend_on_request_id() {
        // Cùng world_seed + opportunity_id luôn cho cùng roll, bất kể request nào gọi.
        let id = opportunity_id_for("branch_main", &loc("loc_outer_courtyard"), 3).unwrap();
        let a = roll_encounter(99, &id).unwrap();
        let b = roll_encounter(99, &id).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn validate_rejects_inconsistent_triggered_flag() {
        let mut opp = evaluate_mixed_encounter(
            42,
            &loc("loc_outer_courtyard"),
            DangerClass::Mixed,
            OpportunityKind::EnterSubZone,
            1,
            Revision::new(2),
            "branch_main",
        )
        .unwrap();
        opp.triggered = !opp.triggered;
        assert!(opp.validate().is_err());
    }

    #[test]
    fn validate_rejects_out_of_range_roll() {
        let mut opp = evaluate_mixed_encounter(
            42,
            &loc("loc_outer_courtyard"),
            DangerClass::Mixed,
            OpportunityKind::EnterSubZone,
            1,
            Revision::new(2),
            "branch_main",
        )
        .unwrap();
        opp.roll = Some(10_000);
        assert!(opp.validate().is_err());
    }

    #[test]
    fn opportunity_id_is_stable_across_save_ids() {
        // ID chỉ phụ thuộc nhánh + địa điểm + số thứ tự, không phụ thuộc save ID.
        let a = opportunity_id_for("branch_main", &loc("loc_outer_courtyard"), 5).unwrap();
        let b = opportunity_id_for("branch_main", &loc("loc_outer_courtyard"), 5).unwrap();
        assert_eq!(a, b);
        assert_eq!(a, "opp_branch_main_loc_outer_courtyard_5");
    }

    #[test]
    fn mixed_roll_distribution_is_roughly_half() {
        // Kiểm tra ngưỡng và RNG đúng trên mẫu lớn; không kết luận từ vài lượt.
        let mut triggered = 0u32;
        for seq in 0..2_000u64 {
            let opp = evaluate_mixed_encounter(
                7,
                &loc("loc_outer_courtyard"),
                DangerClass::Mixed,
                OpportunityKind::EnterSubZone,
                seq,
                Revision::new(1),
                "branch_main",
            )
            .unwrap();
            if opp.triggered {
                triggered += 1;
            }
        }
        assert!(
            (800..=1_200).contains(&triggered),
            "số lần kích hoạt {triggered}/2000 lệch quá xa 50/50"
        );
    }
}
