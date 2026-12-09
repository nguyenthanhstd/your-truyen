use std::fmt;

use crate::domain::ids::{RequestId, Revision, SaveId};
use crate::engine::bootstrap::{WorldDraft, WorldDraftPreview};
use crate::engine::commands::AcceptedRequest;
use crate::engine::view_models::{
    ArchiveExportResultView, ArchiveImportResultView, ExportResultView, LoreImportPreviewView,
    LoreImportResultView, NarrativeBlockView, SaveSummaryView, SaveViewModel, TranscriptSearchView,
    TurnRewoundView, TurnView,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnPhase {
    Idle,
    Accepted,
    Preparing,
    CallingProvider,
    ReadingFiles,
    ValidatingFinal,
    AwaitingPlanApproval,
    Committing,
    Completed,
    Cancelled,
    Failed,
}

impl TurnPhase {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "Sẵn sàng",
            Self::Accepted => "Đã tiếp nhận",
            Self::Preparing => "Chuẩn bị ngữ cảnh",
            Self::CallingProvider => "Đang gọi AI",
            Self::ReadingFiles => "Đọc tệp ngữ cảnh",
            Self::ValidatingFinal => "Kiểm tra kết quả",
            Self::AwaitingPlanApproval => "Chờ duyệt kế hoạch",
            Self::Committing => "Đang lưu lượt",
            Self::Completed => "Hoàn tất",
            Self::Cancelled => "Đã hủy",
            Self::Failed => "Thất bại",
        }
    }
}

impl fmt::Display for TurnPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserFacingError {
    pub code: String,
    pub message: String,
    pub recoverable: bool,
}

impl UserFacingError {
    pub fn new(code: impl Into<String>, message: impl Into<String>, recoverable: bool) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            recoverable,
        }
    }

    pub fn engine(message: impl Into<String>) -> Self {
        Self::new("ENGINE_ERROR", message, true)
    }

    pub fn storage(message: impl Into<String>) -> Self {
        Self::new("STORAGE_ERROR", message, false)
    }

    pub fn network(message: impl Into<String>) -> Self {
        Self::new("NETWORK_ERROR", message, true)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineEnvelope {
    pub save_id: Option<SaveId>,
    pub request_id: Option<RequestId>,
    pub generation: u64,
    pub sequence: u64,
    pub revision: Option<Revision>,
    pub event: UiEvent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiEvent {
    RequestAccepted(AcceptedRequest),
    SaveLoaded(Box<SaveViewModel>),
    TurnProgress {
        phase: TurnPhase,
        loop_flag: Option<String>,
        spent_tokens: u32,
        budget_tokens: u32,
    },
    FinalDraftPreview {
        turn_view: Box<TurnView>,
    },
    DraftDiscarded,
    TurnCommitted {
        turn_view: Box<TurnView>,
    },
    TurnFailed {
        error: UserFacingError,
        recoverable_input: String,
    },
    TurnCancelled,
    CommandRejected {
        reason: String,
    },
    WorldDraftPreviewReady {
        draft: Box<WorldDraft>,
        preview: Box<WorldDraftPreview>,
    },
    WorldDraftFailed {
        error: UserFacingError,
    },
    WorldSaveCreated(Box<SaveViewModel>),
    /// Export Markdown đã ghi xong manifest (T33).
    WorldMarkdownExported(Box<ExportResultView>),
    /// Bản xem trước nhập lore, chưa ghi gì vào DB (T33).
    LoreImportPreviewReady(Box<LoreImportPreviewView>),
    /// Nhập lore đã commit thành revision mới (T33).
    LoreImported(Box<LoreImportResultView>),
    /// Export hoặc nhập lore thất bại (T33).
    LoreTransferFailed {
        error: UserFacingError,
    },
    /// Danh sách bản lưu trên đĩa (T35).
    SaveListLoaded(Vec<SaveSummaryView>),
    /// Đã tua lại một lượt và mở bản lưu nhánh mới (T35, RW01).
    TurnRewound(Box<TurnRewoundView>),
    /// Đã tạo bản lưu nhánh từ một lượt lịch sử (T35, RW02).
    BranchCreated(Box<SaveViewModel>),
    /// Đã nhân bản một bản lưu thành bản lưu mới độc lập (menu Tệp → "Nhân bản…").
    SaveCloned {
        save: Box<SaveViewModel>,
        /// `false` khi bản lưu đích đã tồn tại với đúng `operation_id` (bấm đúp).
        created: bool,
    },
    /// Đổi tên bản lưu thành công (T35).
    SaveRenamed {
        save_id: SaveId,
        title: String,
    },
    /// Thao tác quản lý bản lưu thất bại (T35).
    SaveManagementFailed {
        error: UserFacingError,
    },
    /// Cộng điểm thuộc tính thành công: revision mới đã commit, panel cần đọc lại.
    AttributePointSpent {
        revision: Revision,
        kind: crate::domain::attributes::AttributeKind,
        amount: u64,
    },
    /// Một trang transcript cũ hơn đã sẵn sàng (T35).
    TranscriptPageLoaded {
        turns: Vec<TurnView>,
        has_more: bool,
    },
    /// Kết quả một trang tìm kiếm transcript (T43).
    TranscriptSearchLoaded(Box<TranscriptSearchView>),
    /// Gói ZIP màn chơi đã ghi xong (T52 / US06).
    ArchiveExported(Box<ArchiveExportResultView>),
    /// Gói ZIP đã nhập thành một bản lưu mới (T52 / US06).
    ArchiveImported(Box<ArchiveImportResultView>),
    /// Xuất hoặc nhập gói ZIP thất bại (T52 / US06).
    ArchiveTransferFailed {
        error: UserFacingError,
    },
    /// AI trả `need_simulation`: engine dừng trước `TimelineScheduler` và xin người chơi
    /// duyệt bản `PlanGraph` đã chuẩn hóa (T75).
    PlanApprovalRequested(Box<PlanApprovalRequestView>),
    /// Người chơi đã duyệt đúng hash — `locked_plan_hash` đã khóa, engine chạy tiếp (T75).
    PlanApproved {
        plan_id: String,
        locked_plan_hash: String,
    },
    /// Người chơi hủy hoặc sửa kế hoạch — lượt kết thúc sạch, không commit gì (T75).
    PlanApprovalWithdrawn {
        plan_id: String,
        edited_plan_json: Option<String>,
    },
    /// Truy vấn phụ (giả định / ngoài truyện) đã trả xong và ghi `auxiliary_outputs`
    /// (T65). **Không** phải lượt đã commit: `turn_counter` và world revision không đổi,
    /// nên UI hiển thị như một khối trả lời tạm thời chứ không thêm vào transcript.
    ///
    /// `blocks` đã là view với nhãn người nói được dịch sẵn: tầng engine giữ kết nối DB
    /// nên dịch `entity_id` → tên ở đó, UI không phải truy vấn thêm (bug 6).
    AuxiliaryCompleted {
        request_id: RequestId,
        blocks: Vec<NarrativeBlockView>,
    },
    /// Kết quả nút "Kiểm tra kết nối" trong Cài đặt → AI: adapter vừa dựng từ hồ sơ
    /// người chơi nhập đã gọi được `GET /v1/models` hay chưa.
    AiProviderProbeFinished(crate::engine::view_models::AiProbeResultView),
}

/// Ảnh chụp bản kế hoạch đang chờ duyệt, đủ để dựng `PendingPlanPrompt` ở UI (T75).
///
/// `candidate_plan_hash` là hash SHA-256 hex mà UI phải gửi lại nguyên văn trong
/// `UiCommand::ApprovePlan`; engine so lại và từ chối nếu lệch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanApprovalRequestView {
    pub plan_id: String,
    pub scene_id: String,
    pub paused_at_node_id: String,
    pub pause_reason: String,
    pub candidate_plan_hash: String,
    pub plan_json: String,
    pub summary_rows: Vec<String>,
    pub goal: String,
}
