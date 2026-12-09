use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

use crate::policy::limits::{
    DEFAULT_FINAL_RESERVE_TOKENS, DEFAULT_MAX_OUTPUT_TOKENS, DEFAULT_SIMULATION_RESERVE_TOKENS,
    DEFAULT_TURN_LIMIT_TOKENS, MAX_LOOP_ROUNDS, MAX_NO_PROGRESS_ROUNDS,
};

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum LoopError {
    #[error("Maximum loop rounds ({0}) exceeded without final result")]
    MaxRoundsExceeded(usize),

    #[error("Loop halted: no progress detected across consecutive rounds")]
    NoProgress,

    #[error("Action forbidden at round {round} for current mode: {action}")]
    ActionForbiddenAtRound { round: usize, action: &'static str },

    #[error("Token budget exhausted: cần {needed} token nhưng chỉ còn {available}")]
    BudgetExhausted { needed: u32, available: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopDirective {
    Continue,
    Finalize,
    Fail(LoopError),
}

/// Chế độ của vòng lặp agent. Rust quyết định chế độ, model chỉ được yêu cầu hành động hợp lệ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopMode {
    /// Được phép `need_files` / `need_simulation` để thu thập ngữ cảnh.
    CollectContext,
    /// Chỉ còn `final_result` hoặc `clarification`.
    Finalize,
    /// Sửa lỗi JSON/echo của chính model, không được đọc thêm tệp.
    Repair,
}

/// Ngân sách token tiên lượng cho một lượt, tính trước mỗi lần dispatch model.
///
/// Bất biến: không bao giờ dispatch một call `collect` nếu tổng
/// `spent_or_reserved + next_input + max_output + pending_mandatory_reserve`
/// vượt `turn_limit_tokens`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreflightBudget {
    pub turn_limit_tokens: u32,
    pub spent_or_reserved_tokens: u32,
    pub next_input_estimate: u32,
    pub max_output_tokens: u32,
    pub simulation_reserve_tokens: u32,
    pub final_reserve_tokens: u32,
    pub requires_simulation: bool,
    pub receipt_ready: bool,
}

impl Default for PreflightBudget {
    fn default() -> Self {
        Self {
            turn_limit_tokens: DEFAULT_TURN_LIMIT_TOKENS,
            spent_or_reserved_tokens: 0,
            next_input_estimate: 0,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            simulation_reserve_tokens: DEFAULT_SIMULATION_RESERVE_TOKENS,
            final_reserve_tokens: DEFAULT_FINAL_RESERVE_TOKENS,
            requires_simulation: false,
            receipt_ready: false,
        }
    }
}

impl PreflightBudget {
    pub fn new(requires_simulation: bool, receipt_ready: bool) -> Self {
        Self {
            requires_simulation,
            receipt_ready,
            ..Self::default()
        }
    }

    /// Phần token bắt buộc phải chừa lại cho các call không thể bỏ:
    /// một call `need_simulation` (nếu còn nợ) và một call `final_result`.
    pub fn pending_mandatory_reserve(&self) -> u32 {
        let sim_res = if self.requires_simulation && !self.receipt_ready {
            self.simulation_reserve_tokens
        } else {
            0
        };
        self.final_reserve_tokens.saturating_add(sim_res)
    }

    /// `true` nếu còn đủ ngân sách để dispatch thêm một call thu thập ngữ cảnh.
    pub fn can_dispatch_collect(&self) -> bool {
        self.spent_or_reserved_tokens
            .saturating_add(self.next_input_estimate)
            .saturating_add(self.max_output_tokens)
            .saturating_add(self.pending_mandatory_reserve())
            <= self.turn_limit_tokens
    }

    /// `true` nếu còn đủ ngân sách cho call `final_result` bắt buộc.
    pub fn can_dispatch_final(&self) -> bool {
        self.spent_or_reserved_tokens
            .saturating_add(self.next_input_estimate)
            .saturating_add(self.max_output_tokens)
            <= self.turn_limit_tokens
    }

    /// Ghi nhận token đã dùng (hoặc đã đặt trước) sau một lần gọi model.
    pub fn record_spend(&mut self, tokens: u32) {
        self.spent_or_reserved_tokens = self.spent_or_reserved_tokens.saturating_add(tokens);
    }

    /// Đặt lại ước lượng input cho lần gọi kế tiếp.
    pub fn set_next_input_estimate(&mut self, tokens: u32) {
        self.next_input_estimate = tokens;
    }

    /// Đánh dấu đã có receipt tất định, không cần chừa reserve mô phỏng nữa.
    pub fn mark_receipt_ready(&mut self) {
        self.receipt_ready = true;
    }

    /// Đồng bộ trần output với **hồ sơ provider thật** (và nâng reserve `final` theo).
    ///
    /// Trước đây cổng ngân sách luôn tính với `DEFAULT_MAX_OUTPUT_TOKENS = 2 048` trong
    /// khi lời gọi thật xin 4 096 (rồi 8 192): cổng báo "còn chỗ" cho một call mà thực
    /// tế đã vượt, hoặc chặn `final_result` chương dài. Trần output của provider là số
    /// duy nhất đúng cho cả hai phía. Reserve `final` không bao giờ nhỏ hơn trần này,
    /// nếu không `can_dispatch_final()` báo thiếu ngay từ vòng 1.
    pub fn set_output_cap(&mut self, max_output_tokens: u32) {
        if max_output_tokens == 0 {
            return;
        }
        self.max_output_tokens = max_output_tokens;
        self.final_reserve_tokens = self.final_reserve_tokens.max(max_output_tokens);
    }
}

pub struct LoopController {
    current_round: usize,
    max_rounds: usize,
    requires_simulation: bool,
    loaded_files: BTreeSet<String>,
    no_progress_count: usize,
    receipt_ready: bool,
    repairing: bool,
    /// Các cờ đích đã gặp lỗi echo `loop_flag` và số lần đã gửi lại trong mỗi vòng.
    echo_retries: BTreeMap<String, u32>,
    /// Số lần model đã lặp lại **cùng một** lỗi sửa được (JSON hoặc intent kế hoạch),
    /// đếm theo vân tay lỗi. Dùng để dừng sớm thay vì đốt hết ngân sách token.
    repair_defects: BTreeMap<String, u32>,
    budget: PreflightBudget,
}

/// Trần số lần **cùng một** lỗi sửa được được phép gửi lại cho model (NHAT-KY 136).
///
/// Khác `MAX_ECHO_RETRIES` (gửi lại **trong cùng vòng**): ở đây mỗi lần sửa tốn một vòng
/// thật và cộng dồn cả phản hồi cũ vào request, nên giá mỗi lần tăng dần. Model thật đã
/// lặp đúng lỗi `Khoá object bị lặp: 'type'` 4 vòng liền: request phình 26 149 → 77 285
/// ký tự và đốt 103 397 token mà không ra một dòng truyện nào.
///
/// `2` nghĩa là **tối đa 3 lần gặp** cùng một vân tay lỗi (lần đầu + 2 lần gửi lại).
/// Với ca đo được, dừng ở lần gặp thứ 3 ⇒ đốt 67 235 token thay vì 103 397.
pub const MAX_SAME_DEFECT_RETRIES: u32 = 2;

/// Trần số lần gửi lại cùng vòng vì `loop_flag` sai (NHAT-KY 112).
///
/// Cờ sai không phải lỗi nội dung nên được sửa trong cùng vòng, nhưng không thể
/// miễn phí: mỗi lần gửi lại vẫn gọi model và trừ ngân sách token thật.
pub const MAX_ECHO_RETRIES: u32 = 2;

impl LoopController {
    pub fn new(requires_simulation: bool) -> Self {
        Self {
            current_round: 1,
            max_rounds: MAX_LOOP_ROUNDS,
            requires_simulation,
            loaded_files: BTreeSet::new(),
            no_progress_count: 0,
            receipt_ready: false,
            repairing: false,
            echo_retries: BTreeMap::new(),
            repair_defects: BTreeMap::new(),
            budget: PreflightBudget::new(requires_simulation, false),
        }
    }

    pub fn current_round(&self) -> usize {
        self.current_round
    }

    pub fn current_loop_flag(&self) -> String {
        format!("loop_{}", self.current_round)
    }

    pub fn budget(&self) -> &PreflightBudget {
        &self.budget
    }

    pub fn budget_mut(&mut self) -> &mut PreflightBudget {
        &mut self.budget
    }

    /// Đánh dấu đã có receipt tất định — từ đây chỉ còn `final_result`.
    pub fn mark_receipt_ready(&mut self) {
        self.receipt_ready = true;
        self.budget.mark_receipt_ready();
    }

    /// Chế độ hiện tại của vòng lặp, suy ra từ trạng thái Rust nắm giữ.
    pub fn mode(&self) -> LoopMode {
        if self.repairing {
            return LoopMode::Repair;
        }
        if self.repairing {
            return LoopMode::Repair;
        }
        if self.receipt_ready {
            return LoopMode::Finalize;
        }
        // Bảng 4 trạng thái vòng 5: tất định thì không được đọc thêm gì.
        if !self.requires_simulation && self.current_round >= 5 {
            return LoopMode::Finalize;
        }
        LoopMode::CollectContext
    }

    /// Vào chế độ sửa lỗi JSON/echo của model (không đọc thêm tệp).
    pub fn enter_repair(&mut self) {
        self.repairing = true;
    }

    /// Thoát chế độ sửa lỗi sau khi model trả JSON hợp lệ.
    pub fn exit_repair(&mut self) {
        self.repairing = false;
    }

    /// Kiểm tra ngân sách trước khi dispatch một call thu thập ngữ cảnh.
    pub fn check_collect_budget(&self, next_input_estimate: u32) -> Result<(), LoopError> {
        let mut probe = self.budget;
        probe.set_next_input_estimate(next_input_estimate);
        if probe.can_dispatch_collect() {
            Ok(())
        } else {
            Err(LoopError::BudgetExhausted {
                needed: probe
                    .next_input_estimate
                    .saturating_add(probe.max_output_tokens)
                    .saturating_add(probe.pending_mandatory_reserve()),
                available: probe
                    .turn_limit_tokens
                    .saturating_sub(probe.spent_or_reserved_tokens),
            })
        }
    }

    /// Kiểm tra ngân sách trước khi dispatch call `final_result` bắt buộc.
    pub fn check_final_budget(&self, next_input_estimate: u32) -> Result<(), LoopError> {
        let mut probe = self.budget;
        probe.set_next_input_estimate(next_input_estimate);
        if probe.can_dispatch_final() {
            Ok(())
        } else {
            Err(LoopError::BudgetExhausted {
                needed: probe
                    .next_input_estimate
                    .saturating_add(probe.max_output_tokens),
                available: probe
                    .turn_limit_tokens
                    .saturating_sub(probe.spent_or_reserved_tokens),
            })
        }
    }

    /// Ghi nhận một lần gửi lại **cùng vòng** vì echo `loop_flag` sai cho cờ đích
    /// `loop_flag`. Trả `true` nếu còn được gửi lại (đã dùng ≤ `MAX_ECHO_RETRIES`).
    ///
    /// Đếm theo từng cờ đích: khi vòng tiến (cờ đích đổi), bộ đếm khởi đầu lại; lượt
    /// lớn nhất mà một *một* cờ đích bị đốt vẫn là `MAX_ECHO_RETRIES`.
    pub fn record_echo_retry(&mut self, loop_flag: &str) -> bool {
        let used = self.echo_retries.entry(loop_flag.to_string()).or_insert(0);
        *used = used.saturating_add(1);
        *used <= MAX_ECHO_RETRIES
    }

    /// Ghi nhận một lần model lặp lỗi sửa được có vân tay `signature`. Trả `true` nếu
    /// **còn** được mở vòng sửa — tức đây là lần gặp thứ 1..=`MAX_SAME_DEFECT_RETRIES`.
    ///
    /// Chỉ gọi khi sắp mở một vòng sửa; lần gặp cuối cùng đã trả `false` và lượt dừng, nên
    /// tổng số lần gặp một vân tay tối đa là `MAX_SAME_DEFECT_RETRIES + 1`.
    ///
    /// Đếm **theo vân tay**: sửa được lỗi `type` rồi vấp lỗi khác thì vẫn được sửa tiếp,
    /// còn lặp mãi một lỗi thì dừng sớm — trước đây chỉ có `MAX_ROUNDS` nên một lỗi lặp
    /// đốt cả 6 vòng và toàn bộ ngân sách token.
    pub fn record_repair_defect(&mut self, signature: &str) -> bool {
        let used = self
            .repair_defects
            .entry(signature.to_string())
            .or_insert(0);
        *used = used.saturating_add(1);
        *used <= MAX_SAME_DEFECT_RETRIES
    }

    /// Số lần đã gặp lỗi có vân tay này (chỉ đọc, dùng cho thông điệp lỗi).
    pub fn repair_defect_hits(&self, signature: &str) -> u32 {
        self.repair_defects.get(signature).copied().unwrap_or(0)
    }

    pub fn advance_round(&mut self) -> Result<String, LoopError> {
        if self.current_round >= self.max_rounds {
            return Err(LoopError::MaxRoundsExceeded(self.max_rounds));
        }
        self.current_round += 1;
        Ok(self.current_loop_flag())
    }

    pub fn on_need_files(&mut self, requested_files: &[String]) -> LoopDirective {
        // Round 5 restriction for deterministic mode:
        if !self.requires_simulation && self.current_round >= 5 {
            return LoopDirective::Fail(LoopError::ActionForbiddenAtRound {
                round: self.current_round,
                action: "need_files is forbidden at round 5 in deterministic mode",
            });
        }

        let mut has_new_file = false;
        for f in requested_files {
            if self.loaded_files.insert(f.clone()) {
                has_new_file = true;
            }
        }

        if !has_new_file {
            self.no_progress_count += 1;
            if self.no_progress_count >= MAX_NO_PROGRESS_ROUNDS {
                return LoopDirective::Finalize;
            }
        } else {
            self.no_progress_count = 0;
        }

        LoopDirective::Continue
    }

    pub fn on_need_simulation(&self) -> Result<(), LoopError> {
        if !self.requires_simulation && self.current_round >= 5 {
            return Err(LoopError::ActionForbiddenAtRound {
                round: self.current_round,
                action: "need_simulation is forbidden at round 5 in deterministic mode",
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_loop_controller_progression() {
        let mut ctrl = LoopController::new(false);
        assert_eq!(ctrl.current_loop_flag(), "loop_1");
        assert_eq!(ctrl.advance_round().unwrap(), "loop_2");
        assert_eq!(ctrl.advance_round().unwrap(), "loop_3");
    }

    #[test]
    fn test_no_progress_triggers_finalize() {
        let mut ctrl = LoopController::new(false);
        let files = vec!["world/player/status.md".to_string()];

        assert_eq!(ctrl.on_need_files(&files), LoopDirective::Continue);
        // Repeat identical files
        assert_eq!(ctrl.on_need_files(&files), LoopDirective::Continue);
        assert_eq!(ctrl.on_need_files(&files), LoopDirective::Finalize);
    }

    #[test]
    fn test_round_5_deterministic_forbids_need_files() {
        let mut ctrl = LoopController::new(false);
        ctrl.current_round = 5;

        let files = vec!["world/player/status.md".to_string()];
        let res = ctrl.on_need_files(&files);
        assert!(matches!(
            res,
            LoopDirective::Fail(LoopError::ActionForbiddenAtRound { .. })
        ));
    }

    #[test]
    fn test_round_5_deterministic_forbids_need_simulation() {
        let mut ctrl = LoopController::new(false);
        ctrl.current_round = 5;
        assert!(matches!(
            ctrl.on_need_simulation(),
            Err(LoopError::ActionForbiddenAtRound { .. })
        ));
    }

    #[test]
    fn test_round_5_simulation_mode_allows_single_need_simulation() {
        let mut ctrl = LoopController::new(true);
        ctrl.current_round = 5;
        assert!(ctrl.on_need_simulation().is_ok());
    }

    #[test]
    fn test_need_simulation_allowed_before_round_5_in_deterministic_mode() {
        let mut ctrl = LoopController::new(false);
        ctrl.current_round = 4;
        assert!(ctrl.on_need_simulation().is_ok());
    }

    // ========================================================================
    // PreflightBudget
    // ========================================================================

    #[test]
    fn test_preflight_budget_defaults_match_policy() {
        let b = PreflightBudget::default();
        assert_eq!(
            b.turn_limit_tokens,
            crate::policy::limits::DEFAULT_TURN_LIMIT_TOKENS
        );
        assert_eq!(
            b.max_output_tokens,
            crate::policy::limits::DEFAULT_MAX_OUTPUT_TOKENS
        );
        assert_eq!(
            b.final_reserve_tokens,
            crate::policy::limits::DEFAULT_FINAL_RESERVE_TOKENS
        );
        assert_eq!(b.simulation_reserve_tokens, 2_048);
        assert_eq!(b.spent_or_reserved_tokens, 0);
        assert!(!b.requires_simulation);
        assert!(!b.receipt_ready);
        assert!(
            b.final_reserve_tokens >= b.max_output_tokens,
            "reserve final phải đủ cho một call ở trần output"
        );
    }

    #[test]
    fn test_set_output_cap_never_blocks_the_first_final_call() {
        let mut b = PreflightBudget::new(false, false);
        b.set_output_cap(8_192);
        assert_eq!(b.max_output_tokens, 8_192);
        assert!(b.final_reserve_tokens >= 8_192);
        assert!(
            b.can_dispatch_final(),
            "lượt trống phải dispatch được final ở trần 8192"
        );
    }

    #[test]
    fn test_set_output_cap_lowers_ceiling_for_small_providers() {
        let mut b = PreflightBudget::new(true, false);
        b.set_output_cap(4_096);
        assert_eq!(b.max_output_tokens, 4_096);
        // Reserve final giữ mức lớn hơn (12 288 mặc định) chứ không bị thu nhỏ theo:
        // chừa dư không làm lượt hỏng, chừa thiếu thì lượt chết.
        assert!(b.final_reserve_tokens >= 4_096);
        // Cap 0 là "chưa biết", không được xoá trần đang có.
        let before = b.max_output_tokens;
        b.set_output_cap(0);
        assert_eq!(b.max_output_tokens, before);
    }

    #[test]
    fn test_preflight_budget_reserves_simulation_only_when_owed() {
        let final_reserve = crate::policy::limits::DEFAULT_FINAL_RESERVE_TOKENS;
        let mut b = PreflightBudget::new(true, false);
        assert_eq!(b.pending_mandatory_reserve(), final_reserve + 2_048);

        b.mark_receipt_ready();
        assert_eq!(
            b.pending_mandatory_reserve(),
            final_reserve,
            "khi đã có receipt thì không chừa reserve mô phỏng nữa"
        );

        let deterministic = PreflightBudget::new(false, false);
        assert_eq!(
            deterministic.pending_mandatory_reserve(),
            final_reserve,
            "chế độ tất định không bao giờ chừa reserve mô phỏng"
        );
    }

    #[test]
    fn test_preflight_budget_blocks_collect_when_mandatory_reserve_would_be_eaten() {
        let mut b = PreflightBudget::new(true, false);
        // Chừa đúng phần bắt buộc rồi lấy thêm 1 token ⇒ collect phải bị chặn.
        let mandatory = b.pending_mandatory_reserve();
        let slack = b
            .turn_limit_tokens
            .saturating_sub(mandatory)
            .saturating_sub(b.max_output_tokens);
        b.record_spend(slack);
        b.set_next_input_estimate(1);
        assert!(
            !b.can_dispatch_collect(),
            "không được dispatch collect khi ăn vào reserve bắt buộc"
        );
        // Final vẫn còn cửa: nó không cần reserve mô phỏng.
        assert!(
            b.can_dispatch_final(),
            "final phải dispatch được khi chỉ thiếu reserve mô phỏng"
        );
    }

    #[test]
    fn test_preflight_budget_allows_collect_when_within_limit() {
        let mut b = PreflightBudget::new(false, false);
        b.record_spend(10_000);
        b.set_next_input_estimate(5_000);
        assert!(b.can_dispatch_collect());
    }

    #[test]
    fn test_preflight_budget_saturates_instead_of_overflowing() {
        let mut b = PreflightBudget::new(true, false);
        let mandatory = b.pending_mandatory_reserve();
        b.record_spend(u32::MAX);
        b.set_next_input_estimate(u32::MAX);
        assert!(!b.can_dispatch_collect());
        assert!(!b.can_dispatch_final());
        assert_eq!(b.pending_mandatory_reserve(), mandatory);
    }

    #[test]
    fn test_loop_controller_budget_exhaustion_reports_error() {
        let mut ctrl = LoopController::new(true);
        let budget = *ctrl.budget();
        let mandatory = budget.pending_mandatory_reserve();
        // Đốt tới mức chỉ còn đúng reserve bắt buộc ⇒ collect bị chặn.
        let spend = budget
            .turn_limit_tokens
            .saturating_sub(mandatory)
            .saturating_sub(budget.max_output_tokens);
        ctrl.budget_mut().record_spend(spend);
        let err = ctrl.check_collect_budget(1_000).unwrap_err();
        assert!(matches!(err, LoopError::BudgetExhausted { .. }));
        // Final vẫn còn cửa vì không cần reserve mô phỏng.
        assert!(ctrl.check_final_budget(1_000).is_ok());
    }

    /// NHAT-KY 136: cùng một lỗi sửa được chỉ được gửi lại `MAX_SAME_DEFECT_RETRIES`
    /// lần; vân tay khác thì có ngân sách riêng (sửa lỗi này không chặn sửa lỗi khác).
    #[test]
    fn test_repeated_defect_is_bounded_per_signature() {
        let mut ctrl = LoopController::new(false);
        // Lần gặp 1 và 2: còn được mở vòng sửa ⇒ tổng cộng **3** lần gọi model
        // (1 lần đầu + 2 lần gửi lại), đúng con số "dừng sớm" đã tính cho dữ liệu thật.
        assert!(ctrl.record_repair_defect("duplicate_key:type"));
        assert!(ctrl.record_repair_defect("duplicate_key:type"));
        // Lần gặp thứ 3: hết lượt — lượt dừng, không gửi lại nữa.
        assert!(!ctrl.record_repair_defect("duplicate_key:type"));
        assert_eq!(ctrl.repair_defect_hits("duplicate_key:type"), 3);
        // Vân tay khác chưa bị đốt lần nào.
        assert_eq!(ctrl.repair_defect_hits("duplicate_key:loop_flag"), 0);
        assert!(ctrl.record_repair_defect("duplicate_key:loop_flag"));
    }

    #[test]
    fn test_loop_controller_mode_transitions() {
        let mut ctrl = LoopController::new(false);
        assert_eq!(ctrl.mode(), LoopMode::CollectContext);

        ctrl.enter_repair();
        assert_eq!(ctrl.mode(), LoopMode::Repair);
        ctrl.exit_repair();
        assert_eq!(ctrl.mode(), LoopMode::CollectContext);

        ctrl.mark_receipt_ready();
        assert_eq!(ctrl.mode(), LoopMode::Finalize);
        assert!(ctrl.budget().receipt_ready);
    }

    #[test]
    fn test_loop_controller_deterministic_round_5_forces_finalize_mode() {
        let mut ctrl = LoopController::new(false);
        ctrl.current_round = 5;
        assert_eq!(ctrl.mode(), LoopMode::Finalize);

        let mut sim = LoopController::new(true);
        sim.current_round = 5;
        assert_eq!(
            sim.mode(),
            LoopMode::CollectContext,
            "chế độ mô phỏng vẫn được thu thập ở vòng 5"
        );
    }
}
