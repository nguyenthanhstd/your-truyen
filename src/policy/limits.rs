use serde::{Deserialize, Serialize};

// ============================================================================
// Core Policy Limits & Defaults (Preserved for backwards compatibility)
// ============================================================================

pub const MAX_INPUT_TEXT_CHARS: usize = 8_000;
pub const MAX_INPUT_TEXT_BYTES: usize = 32 * 1024;
pub const MAX_CONTEXT_FILE_BYTES: usize = 32 * 1024;
pub const MAX_HTTP_RESPONSE_BYTES: usize = 1024 * 1024;
pub const DEFAULT_TURN_TIMEOUT_SECS: u64 = 180;
pub const MAX_HTTP_ATTEMPTS: u32 = 8;
pub const MAX_LOOP_ROUNDS: usize = 10;
/// Số vòng **cuối** mà model được nhắc cứng phải chốt (`final_result` hoặc
/// `need_simulation`), không được xin thêm tệp.
///
/// Lỗi F27 (QA vòng 7, NHAT-KY 170): lượt thật chết với
/// `Maximum loop rounds (6) exceeded without final result` sau **6 vòng / 97 314
/// token / 43 giây**. Trần 6 quá sát cho một lượt cần đủ chuỗi *đọc ngữ cảnh →
/// dựng kế hoạch → duyệt → chốt chương*: chỉ cần một lần sửa JSON và một lần sửa
/// tham chiếu là hết. Nâng lên 10 và nhắc cứng ở 2 vòng cuối để model chốt thay vì
/// chết im lặng — ngân sách token (`DEFAULT_TURN_LIMIT_TOKENS`) vẫn là trần thật.
pub const FINAL_NOTICE_ROUNDS: usize = 2;
/// Số vòng **duyệt lại toàn cảnh** sau khi `final_result` đã hợp lệ. Đây là
/// ngân sách riêng, không cộng vào `MAX_LOOP_ROUNDS`, để tổng số lời gọi model
/// của một lượt thường vẫn dưới ngưỡng `json_defect_bound`.
///
/// Lượt duyệt là **best-effort**: nó không nằm trong vòng lặp agent, không tiêu vòng
/// sửa lỗi và không bao giờ được làm hỏng một lượt đã qua `FinalVerifier`.
pub const MAX_REVIEW_ROUNDS: usize = 1;
pub const MAX_NO_PROGRESS_ROUNDS: usize = 2;
pub const MAX_SUBMITTED_SEGMENTS: usize = 64;

pub const MAX_STORY_CHARS_PER_TURN: usize = 20_000;
pub const MAX_STORY_SUMMARY_CHARS: usize = 500;
pub const MAX_SUGGESTIONS_PER_TURN: usize = 10;
pub const MAX_STORY_BLOCKS_PER_TURN: usize = 64;
pub const MAX_BATCH_READ_FILES: usize = 8;
pub const MAX_CONTEXT_PAYLOAD_BYTES: usize = 32 * 1024;

pub const DEFAULT_MAX_CONTEXT_TOKENS: u32 = 128_000;
pub const DEFAULT_OUTPUT_RESERVE_TOKENS: u32 = 4_096;
pub const DEFAULT_SIMULATION_RESERVE_TOKENS: u32 = 2_048;
pub const DEFAULT_TOOL_OVERHEAD_TOKENS: u32 = 512;
pub const DEFAULT_SAFETY_MARGIN_TOKENS: u32 = 1_024;

/// Trần token cho toàn bộ một lượt chơi (mọi vòng loop cộng lại).
///
/// Nâng từ 40 000 lên 120 000 cùng lúc với độ dài chương: một `final_result` chương đầy
/// (8 000–16 000 ký tự tiếng Việt ≈ 6 000–12 000 token) cộng một call `need_simulation`
/// và các vòng sửa vượt xa trần cũ, khiến cổng ngân sách chặn đúng lúc model sắp kể đủ.
pub const DEFAULT_TURN_LIMIT_TOKENS: u32 = 120_000;
/// Trần token output cho một lần gọi model.
///
/// 8 192 đủ cho một chương 16 000 ký tự cộng phần JSON (blocks/plan/state). Trần này
/// **không** phải hạn mức truyện — truyện vẫn bị chặn ở `MAX_STORY_CHARS_PER_TURN`.
pub const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 8_192;
/// Chừa sẵn cho một call `final_result` đầy đủ (bằng trần output một call).
///
/// Reserve phải ≥ `DEFAULT_MAX_OUTPUT_TOKENS`, nếu không `can_dispatch_final()` luôn
/// báo thiếu ngay cả khi lượt còn trống.
pub const DEFAULT_FINAL_RESERVE_TOKENS: u32 = 12_288;
/// Trần output người chơi được phép khai trong hồ sơ provider.
///
/// Không đặt vô hạn: một chương 20 000 ký tự + JSON vẫn nằm dưới mức này, còn cao hơn
/// nữa chỉ đốt tiền cho phần JSON không ai đọc.
pub const MAX_CONFIGURABLE_OUTPUT_TOKENS: u32 = 16_384;
/// Sàn output tối thiểu — dưới mức này một chương không thể vừa vào.
pub const MIN_CONFIGURABLE_OUTPUT_TOKENS: u32 = 2_048;

// ============================================================================
// Structured Limit Configurations
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputLimits {
    pub max_chars: usize,
    pub max_bytes: usize,
    pub max_segments: usize,
}

impl Default for InputLimits {
    fn default() -> Self {
        Self {
            max_chars: MAX_INPUT_TEXT_CHARS,
            max_bytes: MAX_INPUT_TEXT_BYTES,
            max_segments: MAX_SUBMITTED_SEGMENTS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputLimits {
    pub max_story_chars: usize,
    pub max_summary_chars: usize,
    pub max_suggestions: usize,
    pub max_blocks: usize,
    pub allow_control_chars: bool,
}

impl Default for OutputLimits {
    fn default() -> Self {
        Self {
            max_story_chars: MAX_STORY_CHARS_PER_TURN,
            max_summary_chars: MAX_STORY_SUMMARY_CHARS,
            max_suggestions: MAX_SUGGESTIONS_PER_TURN,
            max_blocks: MAX_STORY_BLOCKS_PER_TURN,
            allow_control_chars: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileReadLimits {
    pub max_file_bytes: usize,
    pub max_batch_files: usize,
}

impl Default for FileReadLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: MAX_CONTEXT_FILE_BYTES,
            max_batch_files: MAX_BATCH_READ_FILES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBudgetLimits {
    pub max_context_tokens: u32,
    pub output_reserve_tokens: u32,
    pub simulation_reserve_tokens: u32,
    pub tool_overhead_tokens: u32,
    pub safety_margin_tokens: u32,
}

impl Default for ContextBudgetLimits {
    fn default() -> Self {
        Self {
            max_context_tokens: DEFAULT_MAX_CONTEXT_TOKENS,
            output_reserve_tokens: DEFAULT_OUTPUT_RESERVE_TOKENS,
            simulation_reserve_tokens: DEFAULT_SIMULATION_RESERVE_TOKENS,
            tool_overhead_tokens: DEFAULT_TOOL_OVERHEAD_TOKENS,
            safety_margin_tokens: DEFAULT_SAFETY_MARGIN_TOKENS,
        }
    }
}

impl ContextBudgetLimits {
    /// Tính toán ngân sách token thực tế khả dụng cho prompt ngữ cảnh đầu vào:
    /// effective_input_budget = max_context - output_reserve - simulation_reserve - tool_overhead - safety_margin
    pub fn effective_input_budget(&self) -> u32 {
        self.max_context_tokens
            .saturating_sub(self.output_reserve_tokens)
            .saturating_sub(self.simulation_reserve_tokens)
            .saturating_sub(self.tool_overhead_tokens)
            .saturating_sub(self.safety_margin_tokens)
    }
}
