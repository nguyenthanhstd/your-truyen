//! Cổng duyệt kế hoạch phối hợp (T75, `.plan/26 §6`, `LP06`).
//!
//! Cổng nằm **giữa** bước `need_simulation` và `TimelineScheduler` + RNG. Trước khi cổng
//! mở, không có sự kiện timeline nào được ghi và không có seed nào bị tiêu; sau khi người
//! chơi duyệt đúng hash, `locked_plan_hash` mới được khóa và scheduler mới được chạy.
//!
//! Module thuần **domain**: không I/O, không GUI, không đồng hồ hệ thống. Caller truyền
//! `now_ms` từ đồng hồ đơn điệu của mình, nhờ vậy toàn bộ hành vi thời gian kiểm thử được
//! mà không cần `sleep`.
//!
//! Bốn bất biến được mã hóa ở đây:
//!
//! 1. `TimelineScheduler` chỉ được chạy khi `state == Approved`.
//! 2. Đồng hồ `active_execution_elapsed_ms` (deadline 180 giây) **đứng yên** suốt thời gian
//!    `AwaitingApproval`, nên người chơi đọc hộp thoại bao lâu cũng không làm hỏng lượt.
//! 3. `locked_plan_hash` chỉ được gán khi **cả năm** danh tính khớp và hash gửi lên bằng
//!    hash ứng viên.
//! 4. Hủy/sửa đưa cổng về `Withdrawn`, không khóa hash, không chạm timeline.

use crate::domain::ids::{RequestId, Revision, SaveId};

/// Deadline stream 180 giây dùng chung với `ai::streaming::DEFAULT_STREAM_DEADLINE_MS`.
pub const APPROVAL_DEADLINE_MS: u64 = 180_000;

/// Trạng thái của cổng duyệt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalGateState {
    /// Chưa có kế hoạch nào được đề xuất — scheduler không được chạy.
    Idle,
    /// Đang chờ người chơi duyệt — scheduler không được chạy, đồng hồ đóng băng.
    AwaitingApproval,
    /// Đã duyệt đúng hash — scheduler được chạy đúng một lần.
    Approved,
    /// Người chơi hủy hoặc sửa — lượt kết thúc sạch, scheduler không bao giờ chạy.
    Withdrawn,
}

impl ApprovalGateState {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Approved | Self::Withdrawn)
    }
}

/// Năm danh tính mà `UiCommand::ApprovePlan` phải khớp để được chấp nhận.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalIdentity {
    pub save_id: SaveId,
    pub request_id: RequestId,
    pub expected_base_revision: Revision,
    pub generation: u64,
}

/// Lệnh duyệt/hủy đã được kiểm danh tính, dùng chung cho cả `ApprovePlan` và
/// `RejectOrEditPlan`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalCommand {
    Approve {
        identity: ApprovalIdentity,
        approved_plan_hash: String,
    },
    RejectOrEdit {
        identity: ApprovalIdentity,
        edited_plan_json: Option<String>,
    },
}

impl ApprovalCommand {
    pub fn identity(&self) -> &ApprovalIdentity {
        match self {
            Self::Approve { identity, .. } | Self::RejectOrEdit { identity, .. } => identity,
        }
    }
}

/// Lý do cổng từ chối một lệnh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalGateError {
    /// Cổng chưa mở hoặc đã ở trạng thái cuối.
    NotAwaiting { state: ApprovalGateState },
    /// Một trong năm danh tính không khớp lượt đang chạy.
    IdentityMismatch { field: &'static str },
    /// Hash gửi lên khác hash ứng viên — người chơi đang duyệt một bản đã cũ.
    PlanHashMismatch { expected: String, found: String },
}

impl std::fmt::Display for ApprovalGateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAwaiting { state } => {
                write!(f, "cổng duyệt không ở trạng thái chờ (đang là {state:?})")
            }
            Self::IdentityMismatch { field } => {
                write!(f, "danh tính lượt không khớp ở trường '{field}'")
            }
            Self::PlanHashMismatch { expected, found } => {
                write!(f, "hash kế hoạch không khớp: cần {expected}, nhận {found}")
            }
        }
    }
}

impl std::error::Error for ApprovalGateError {}

impl ApprovalGateError {
    /// Mã lỗi hiển thị cho người chơi.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotAwaiting { .. } => "PLAN_GATE_NOT_AWAITING",
            Self::IdentityMismatch { .. } => "PLAN_APPROVAL_STALE",
            Self::PlanHashMismatch { .. } => "PLAN_LOCKED",
        }
    }
}

/// Cổng duyệt thuần: mọi chuyển trạng thái đều tường minh và kiểm thử được.
#[derive(Debug, Clone)]
pub struct PlanApprovalGate {
    identity: ApprovalIdentity,
    candidate_plan_hash: String,
    locked_plan_hash: Option<String>,
    state: ApprovalGateState,
    /// Đồng hồ thực thi đã trôi tới đúng lúc cổng mở.
    elapsed_before_wait_ms: u64,
    /// Mốc `now_ms` lúc cổng mở — dùng để chứng minh đồng hồ đứng yên.
    opened_at_ms: u64,
    /// Mốc `now_ms` lúc cổng rời `AwaitingApproval`; `None` khi còn đang chờ.
    resumed_at_ms: Option<u64>,
    /// Tổng thời gian đã đóng băng, cộng dồn nếu cổng mở lại.
    frozen_total_ms: u64,
    /// Scheduler chỉ được chạy khi state là `Approved`; đếm để phát hiện chạy hai lần.
    scheduler_runs: u32,
}

impl PlanApprovalGate {
    /// Cổng chưa mở — scheduler bị chặn tuyệt đối.
    pub fn idle(identity: ApprovalIdentity) -> Self {
        Self {
            identity,
            candidate_plan_hash: String::new(),
            locked_plan_hash: None,
            state: ApprovalGateState::Idle,
            elapsed_before_wait_ms: 0,
            opened_at_ms: 0,
            resumed_at_ms: None,
            frozen_total_ms: 0,
            scheduler_runs: 0,
        }
    }

    /// Mở cổng tại bước `need_simulation`, ngay **trước** `TimelineScheduler`.
    pub fn open(
        identity: ApprovalIdentity,
        candidate_plan_hash: impl Into<String>,
        elapsed_before_wait_ms: u64,
        now_ms: u64,
    ) -> Self {
        Self {
            identity,
            candidate_plan_hash: candidate_plan_hash.into(),
            locked_plan_hash: None,
            state: ApprovalGateState::AwaitingApproval,
            elapsed_before_wait_ms,
            opened_at_ms: now_ms,
            resumed_at_ms: None,
            frozen_total_ms: 0,
            scheduler_runs: 0,
        }
    }

    pub fn identity(&self) -> &ApprovalIdentity {
        &self.identity
    }

    pub fn state(&self) -> ApprovalGateState {
        self.state
    }

    pub fn candidate_plan_hash(&self) -> &str {
        &self.candidate_plan_hash
    }

    pub fn locked_plan_hash(&self) -> Option<&str> {
        self.locked_plan_hash.as_deref()
    }

    /// Chỉ `true` khi đã duyệt đúng hash. Đây là điều kiện duy nhất để chạy
    /// `TimelineScheduler`.
    pub fn timeline_may_run(&self) -> bool {
        self.state == ApprovalGateState::Approved
    }

    pub fn scheduler_runs(&self) -> u32 {
        self.scheduler_runs
    }

    /// Đánh dấu scheduler vừa chạy; gọi hai lần là lỗi lập trình, trả `false`.
    pub fn record_scheduler_run(&mut self) -> bool {
        if !self.timeline_may_run() || self.scheduler_runs > 0 {
            return false;
        }
        self.scheduler_runs = 1;
        true
    }

    /// Đồng hồ thực thi (deadline 180 giây) **đứng yên** khi đang chờ duyệt.
    pub fn active_execution_elapsed_ms(&self, now_ms: u64) -> u64 {
        match self.resumed_at_ms {
            None => self.elapsed_before_wait_ms,
            Some(resumed_at) => self
                .elapsed_before_wait_ms
                .saturating_add(now_ms.saturating_sub(resumed_at)),
        }
    }

    /// Tổng thời gian người chơi đã giữ hộp thoại mở (đóng băng), tính tới `now_ms`.
    pub fn frozen_ms(&self, now_ms: u64) -> u64 {
        match self.resumed_at_ms {
            None => self
                .frozen_total_ms
                .saturating_add(now_ms.saturating_sub(self.opened_at_ms)),
            Some(_) => self.frozen_total_ms,
        }
    }

    /// Deadline có bị vượt **theo đồng hồ thực thi** không. Trong lúc chờ duyệt, giá trị
    /// luôn là `false` vì đồng hồ đứng yên tại `elapsed_before_wait_ms`.
    pub fn deadline_expired(&self, now_ms: u64, deadline_ms: u64) -> bool {
        self.active_execution_elapsed_ms(now_ms) >= deadline_ms
    }

    fn check_identity(&self, identity: &ApprovalIdentity) -> Result<(), ApprovalGateError> {
        if identity.save_id != self.identity.save_id {
            return Err(ApprovalGateError::IdentityMismatch { field: "save_id" });
        }
        if identity.request_id != self.identity.request_id {
            return Err(ApprovalGateError::IdentityMismatch {
                field: "request_id",
            });
        }
        if identity.expected_base_revision != self.identity.expected_base_revision {
            return Err(ApprovalGateError::IdentityMismatch {
                field: "expected_base_revision",
            });
        }
        if identity.generation != self.identity.generation {
            return Err(ApprovalGateError::IdentityMismatch {
                field: "generation",
            });
        }
        Ok(())
    }

    fn release_clock(&mut self, now_ms: u64) {
        self.frozen_total_ms = self
            .frozen_total_ms
            .saturating_add(now_ms.saturating_sub(self.opened_at_ms));
        self.resumed_at_ms = Some(now_ms);
    }

    /// Áp một lệnh duyệt/hủy. Trả `Ok(ApprovalGateState)` với trạng thái mới.
    pub fn apply(
        &mut self,
        command: &ApprovalCommand,
        now_ms: u64,
    ) -> Result<ApprovalGateState, ApprovalGateError> {
        if self.state != ApprovalGateState::AwaitingApproval {
            return Err(ApprovalGateError::NotAwaiting { state: self.state });
        }
        self.check_identity(command.identity())?;
        match command {
            ApprovalCommand::Approve {
                approved_plan_hash, ..
            } => {
                if approved_plan_hash != &self.candidate_plan_hash {
                    return Err(ApprovalGateError::PlanHashMismatch {
                        expected: self.candidate_plan_hash.clone(),
                        found: approved_plan_hash.clone(),
                    });
                }
                self.locked_plan_hash = Some(self.candidate_plan_hash.clone());
                self.state = ApprovalGateState::Approved;
            }
            ApprovalCommand::RejectOrEdit { .. } => {
                self.state = ApprovalGateState::Withdrawn;
            }
        }
        self.release_clock(now_ms);
        Ok(self.state)
    }

    /// Rút lui không cần chuyển trạng thái (dùng khi lượt bị hủy từ bên ngoài).
    pub fn withdraw(&mut self, now_ms: u64) {
        if self.state == ApprovalGateState::AwaitingApproval {
            self.state = ApprovalGateState::Withdrawn;
            self.release_clock(now_ms);
        }
    }
}

/// Kết quả người chơi có thể chọn ở hộp thoại duyệt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalOutcome {
    /// Chạy tiếp timeline với `locked_plan_hash` đã khóa.
    Approved { locked_plan_hash: String },
    /// Kết thúc lượt sạch; `edited_plan_json = Some(..)` nghĩa là người chơi muốn gửi lại.
    Withdrawn { edited_plan_json: Option<String> },
}

impl PlanApprovalGate {
    /// Tiện ích: áp lệnh rồi trả `ApprovalOutcome` cho tầng engine.
    pub fn apply_outcome(
        &mut self,
        command: &ApprovalCommand,
        now_ms: u64,
    ) -> Result<ApprovalOutcome, ApprovalGateError> {
        let state = self.apply(command, now_ms)?;
        Ok(match state {
            ApprovalGateState::Approved => ApprovalOutcome::Approved {
                locked_plan_hash: self
                    .locked_plan_hash
                    .clone()
                    .expect("Approved luôn có locked_plan_hash"),
            },
            _ => ApprovalOutcome::Withdrawn {
                edited_plan_json: match command {
                    ApprovalCommand::RejectOrEdit {
                        edited_plan_json, ..
                    } => edited_plan_json.clone(),
                    ApprovalCommand::Approve { .. } => None,
                },
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> ApprovalIdentity {
        ApprovalIdentity {
            save_id: SaveId::new("save_01").unwrap(),
            request_id: RequestId::new("req_01").unwrap(),
            expected_base_revision: Revision::new(7),
            generation: 3,
        }
    }

    fn gate() -> PlanApprovalGate {
        PlanApprovalGate::open(identity(), "abc123", 1_000, 10_000)
    }

    fn approve(hash: &str) -> ApprovalCommand {
        ApprovalCommand::Approve {
            identity: identity(),
            approved_plan_hash: hash.to_string(),
        }
    }

    #[test]
    fn gate_blocks_scheduler_before_approval() {
        let gate = gate();
        assert_eq!(gate.state(), ApprovalGateState::AwaitingApproval);
        assert!(
            !gate.timeline_may_run(),
            "chưa duyệt thì scheduler phải bị chặn"
        );
        assert_eq!(gate.scheduler_runs(), 0);
        assert_eq!(gate.locked_plan_hash(), None);
    }

    #[test]
    fn gate_clock_frozen_while_awaiting() {
        let gate = gate();
        assert_eq!(gate.active_execution_elapsed_ms(10_000), 1_000);
        assert_eq!(gate.active_execution_elapsed_ms(190_000), 1_000);
        assert!(!gate.deadline_expired(190_000, APPROVAL_DEADLINE_MS));
        assert_eq!(gate.frozen_ms(190_000), 180_000);
    }

    #[test]
    fn gate_clock_resumes_after_decision_excluding_wait() {
        let mut gate = gate();
        gate.apply(&approve("abc123"), 190_000).unwrap();
        assert_eq!(
            gate.active_execution_elapsed_ms(190_000),
            1_000,
            "vừa duyệt xong, đồng hồ về đúng mốc trước khi chờ"
        );
        assert_eq!(gate.active_execution_elapsed_ms(195_000), 6_000);
        assert_eq!(gate.frozen_ms(195_000), 180_000);
    }

    #[test]
    fn gate_locks_hash_only_on_matching_hash() {
        let mut gate = gate();
        let err = gate.apply(&approve("deadbeef"), 11_000).unwrap_err();
        assert_eq!(
            err.code(),
            "PLAN_LOCKED",
            "hash lệch phải báo PLAN_LOCKED, nhận {err:?}"
        );
        assert_eq!(gate.locked_plan_hash(), None, "hash lệch không được khóa");
        assert!(!gate.timeline_may_run());

        let state = gate.apply(&approve("abc123"), 12_000).unwrap();
        assert_eq!(state, ApprovalGateState::Approved);
        assert_eq!(gate.locked_plan_hash(), Some("abc123"));
        assert!(gate.timeline_may_run());
    }

    #[test]
    fn gate_rejects_each_mismatched_identity_field() {
        let cases: Vec<(&'static str, ApprovalCommand)> = vec![
            (
                "save_id",
                ApprovalCommand::Approve {
                    identity: ApprovalIdentity {
                        save_id: SaveId::new("save_02").unwrap(),
                        ..identity()
                    },
                    approved_plan_hash: "abc123".to_string(),
                },
            ),
            (
                "request_id",
                ApprovalCommand::Approve {
                    identity: ApprovalIdentity {
                        request_id: RequestId::new("req_02").unwrap(),
                        ..identity()
                    },
                    approved_plan_hash: "abc123".to_string(),
                },
            ),
            (
                "expected_base_revision",
                ApprovalCommand::Approve {
                    identity: ApprovalIdentity {
                        expected_base_revision: Revision::new(8),
                        ..identity()
                    },
                    approved_plan_hash: "abc123".to_string(),
                },
            ),
            (
                "generation",
                ApprovalCommand::Approve {
                    identity: ApprovalIdentity {
                        generation: 4,
                        ..identity()
                    },
                    approved_plan_hash: "abc123".to_string(),
                },
            ),
        ];
        for (field, command) in cases {
            let mut gate = gate();
            let err = gate.apply(&command, 11_000).unwrap_err();
            assert_eq!(
                err,
                ApprovalGateError::IdentityMismatch { field },
                "trường {field} phải bị từ chối"
            );
            assert_eq!(gate.state(), ApprovalGateState::AwaitingApproval);
            assert_eq!(gate.locked_plan_hash(), None);
        }
    }

    #[test]
    fn gate_withdraw_on_edit_returns_clean_state() {
        let mut gate = gate();
        let outcome = gate
            .apply_outcome(
                &ApprovalCommand::RejectOrEdit {
                    identity: identity(),
                    edited_plan_json: Some("{\"edited\":true}".to_string()),
                },
                11_000,
            )
            .unwrap();
        assert_eq!(
            outcome,
            ApprovalOutcome::Withdrawn {
                edited_plan_json: Some("{\"edited\":true}".to_string())
            }
        );
        assert_eq!(gate.state(), ApprovalGateState::Withdrawn);
        assert!(!gate.timeline_may_run());
        assert_eq!(
            gate.locked_plan_hash(),
            None,
            "sửa lại không được khóa hash"
        );
    }

    #[test]
    fn gate_withdraw_on_cancel_has_no_edited_json() {
        let mut gate = gate();
        let outcome = gate
            .apply_outcome(
                &ApprovalCommand::RejectOrEdit {
                    identity: identity(),
                    edited_plan_json: None,
                },
                11_000,
            )
            .unwrap();
        assert_eq!(
            outcome,
            ApprovalOutcome::Withdrawn {
                edited_plan_json: None
            }
        );
    }

    #[test]
    fn gate_rejects_second_decision() {
        let mut gate = gate();
        gate.apply(&approve("abc123"), 11_000).unwrap();
        let err = gate.apply(&approve("abc123"), 12_000).unwrap_err();
        assert_eq!(
            err,
            ApprovalGateError::NotAwaiting {
                state: ApprovalGateState::Approved
            }
        );
    }

    #[test]
    fn gate_scheduler_runs_exactly_once() {
        let mut gate = gate();
        assert!(
            !gate.record_scheduler_run(),
            "chưa duyệt thì không chạy được"
        );
        gate.apply(&approve("abc123"), 11_000).unwrap();
        assert!(gate.record_scheduler_run());
        assert!(
            !gate.record_scheduler_run(),
            "scheduler không được chạy lần hai cho cùng một plan"
        );
        assert_eq!(gate.scheduler_runs(), 1);
    }

    #[test]
    fn gate_idle_never_allows_scheduler() {
        let gate = PlanApprovalGate::idle(identity());
        assert_eq!(gate.state(), ApprovalGateState::Idle);
        assert!(!gate.timeline_may_run());
        assert_eq!(gate.active_execution_elapsed_ms(999_999), 0);
    }

    #[test]
    fn gate_withdraw_is_noop_once_approved() {
        let mut gate = gate();
        gate.apply(&approve("abc123"), 11_000).unwrap();
        gate.withdraw(12_000);
        assert_eq!(gate.state(), ApprovalGateState::Approved);
        assert_eq!(gate.locked_plan_hash(), Some("abc123"));
    }

    #[test]
    fn gate_deadline_expires_after_resume_when_over_limit() {
        let mut gate = gate();
        gate.apply(&approve("abc123"), 190_000).unwrap();
        // Đồng hồ chạy tiếp từ 1_000 ms đã dùng trước khi mở hộp thoại.
        assert!(!gate.deadline_expired(368_999, APPROVAL_DEADLINE_MS));
        assert!(gate.deadline_expired(369_000, APPROVAL_DEADLINE_MS));
    }
}
