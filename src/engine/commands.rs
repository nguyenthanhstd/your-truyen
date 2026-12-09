use crate::domain::action::{InputSegment, RequestKind};
use crate::domain::ids::{RequestId, Revision, SaveId};
use crate::engine::bootstrap::WorldDraft;
use crate::engine::view_models::WorldDraftRequest;

pub const UI_COMMAND_CHANNEL_CAPACITY: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlSignal {
    CancelTurn {
        save_id: SaveId,
        request_id: RequestId,
    },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedRequest {
    pub request_id: RequestId,
    pub save_id: SaveId,
    pub request_kind: RequestKind,
    pub expected_base_revision: Revision,
    pub input_fingerprint: [u8; 32],
    pub attempt_generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiCommand {
    SubmitAction {
        save_id: SaveId,
        request_id: RequestId,
        expected_base_revision: Revision,
        text_original: String,
        segments: Vec<InputSegment>,
    },
    LoadSave {
        save_id: SaveId,
        target_generation: u64,
    },
    GetTurnResult {
        save_id: SaveId,
        request_id: RequestId,
    },
    GenerateWorldDraft {
        request_id: RequestId,
        request: Box<WorldDraftRequest>,
    },
    ConfirmWorldDraft {
        save_id: SaveId,
        operation_id: uuid::Uuid,
        draft: Box<WorldDraft>,
    },
    CancelWorldDraft {
        request_id: Option<RequestId>,
    },
    /// Xuất toàn bộ `documents` của save ra thư mục Markdown (T33).
    ExportWorldMarkdown {
        save_id: SaveId,
        dest_dir: std::path::PathBuf,
    },
    /// So sánh một thư mục export với state hiện tại, **không ghi** gì (T33).
    PreviewLoreImport {
        save_id: SaveId,
        source_dir: std::path::PathBuf,
    },
    /// Nhập lore đã xem trước và tạo revision mới (T33).
    ConfirmLoreImport {
        save_id: SaveId,
        source_dir: std::path::PathBuf,
    },
    /// Liệt kê bản lưu trên đĩa (T35).
    ListSaves,
    /// Đổi tên bản lưu — ghi `world_settings.world_name` (T35).
    RenameSave {
        save_id: SaveId,
        new_title: String,
    },
    /// Cộng điểm thuộc tính ngoài lượt chơi (kiểu MU Online).
    ///
    /// Không gọi AI, không trôi thời gian: chỉ tăng `save_meta.revision`, ghi 5 cột thuộc
    /// tính và tính lại 7 chỉ số dẫn xuất. UI chặn nút khi lượt đang chạy.
    SpendAttributePoint {
        save_id: SaveId,
        kind: crate::domain::attributes::AttributeKind,
        amount: u64,
    },
    /// Nhân bản một bản lưu thành bản lưu mới độc lập, giữ nguyên toàn bộ lịch sử.
    ///
    /// Khác [`UiCommand::BranchFromTurn`]: nhánh cắt lịch sử về trước một lượt, còn
    /// nhân bản sao chép y nguyên đầu hiện tại và chỉ đổi chủ sở hữu sang `save_id`
    /// mới. `operation_id` bảo đảm bấm đúp không sinh hai bản lưu.
    CloneSave {
        save_id: SaveId,
        operation_id: uuid::Uuid,
        new_title: String,
    },
    /// Tua lại lượt cuối: tạo bản lưu nhánh mới tại `revision_before` rồi nạp lại input (T35, RW01).
    RewindLastTurn {
        save_id: SaveId,
        operation_id: uuid::Uuid,
        /// `true` thì nhánh mới dùng seed RNG mới; `false` giữ nguyên `world_seed`.
        new_rng_branch: bool,
    },
    /// Tạo bản lưu nhánh độc lập từ một lượt lịch sử (T35, RW02).
    BranchFromTurn {
        save_id: SaveId,
        operation_id: uuid::Uuid,
        target_revision: Revision,
        new_title: String,
    },
    /// Nạp một trang transcript cũ hơn `before_turn_id` (T35).
    FetchTranscriptPage {
        save_id: SaveId,
        before_turn_id: Option<i64>,
        limit: usize,
    },
    /// Tìm chuỗi trong toàn bộ transcript của save (T43).
    ///
    /// Tìm kiếm là **thao tác đọc thuần**: không commit revision, không đụng `turn_commits`,
    /// nên gõ tìm bao nhiêu lần cũng không làm hỏng lịch sử.
    SearchTranscript {
        save_id: SaveId,
        query: String,
        offset: u32,
        page_size: u32,
    },
    /// Xuất cả màn chơi thành một gói ZIP mang đi được (T52 / US06).
    ///
    /// Thao tác **chỉ đọc**: dựng bản staging bằng `VACUUM INTO`, không sửa bản lưu gốc
    /// và không tăng revision.
    ExportArchive {
        save_id: SaveId,
        dest_zip: std::path::PathBuf,
        include_user_notes: bool,
    },
    /// Nhập gói ZIP thành **một bản lưu mới** trong môi trường sạch (T52 / US06).
    ///
    /// Không bao giờ ghi đè bản lưu đang có: `dest_save_id` phải chưa tồn tại.
    ImportArchive {
        source_zip: std::path::PathBuf,
        dest_save_id: SaveId,
    },
    /// Người chơi duyệt bản kế hoạch phối hợp đang chờ (T75).
    ///
    /// Chỉ được chấp nhận khi **cả năm** danh tính khớp lượt đang chạy:
    /// `save_id` == lượt, `request_id` == lượt, `expected_base_revision` == revision nền,
    /// `generation` == generation hiện tại của engine, và `approved_plan_hash` == hash của
    /// bản đang chờ. Lệch bất kỳ trường nào → `CommandRejected`, không khóa hash.
    ApprovePlan {
        save_id: SaveId,
        request_id: RequestId,
        expected_base_revision: Revision,
        generation: u64,
        approved_plan_hash: String,
    },
    /// Người chơi hủy hoặc gửi lại chỉ đạo đã sửa (T75).
    ///
    /// `edited_plan_json = Some(..)` nghĩa là sửa rồi chạy lại; `None` là hủy hẳn. Cả hai
    /// đều trả composer về trạng thái sạch và không commit gì.
    RejectOrEditPlan {
        save_id: SaveId,
        request_id: RequestId,
        generation: u64,
        edited_plan_json: Option<String>,
    },
    /// Thử gọi `GET /v1/models` bằng hồ sơ người chơi vừa nhập ở Cài đặt → AI (T05/T30).
    ///
    /// Chỉ probe, **không** thay provider đang chạy và không ghi gì xuống đĩa: HTTP chỉ
    /// chạy trên thread engine, UI không bao giờ gọi mạng.
    ProbeAiProvider {
        profile: Box<crate::ai::provider::ProviderProfileConfig>,
        api_key: String,
    },
}

pub fn classify_m0_request_kind(segments: &[InputSegment]) -> RequestKind {
    use crate::domain::action::SegmentKind;

    if !segments.is_empty()
        && segments
            .iter()
            .all(|seg| matches!(seg.kind, SegmentKind::Hypothetical))
    {
        RequestKind::Hypothetical
    } else if !segments.is_empty()
        && segments
            .iter()
            .all(|seg| matches!(seg.kind, SegmentKind::OutOfStory))
    {
        RequestKind::OutOfStory
    } else {
        RequestKind::Gameplay
    }
}

/// Dấu vân tay SHA-256 chuẩn của yêu cầu (T09).
///
/// Trường được đưa vào theo **thứ tự cố định, có độ dài tiền tố** để không đụng độ nối
/// chuỗi. `segment.id` là id do UI sinh (có thể đổi khi replay) nên **không** tham gia;
/// thứ tự segment, kind, actor, channel, text và origin mới là nội dung ngữ nghĩa.
pub fn deterministic_input_fingerprint(
    save_id: &SaveId,
    request_id: &RequestId,
    request_kind: RequestKind,
    expected_base_revision: Revision,
    text_original: &str,
    segments: &[InputSegment],
) -> [u8; 32] {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(b"yourtruyen-input-fp-v1");
    let mut part = |tag: &[u8], bytes: &[u8]| {
        hasher.update((tag.len() as u64).to_le_bytes());
        hasher.update(tag);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };

    let kind_tag = match request_kind {
        RequestKind::Gameplay => "gameplay",
        RequestKind::Hypothetical => "hypothetical",
        RequestKind::OutOfStory => "out_of_story",
    };

    part(b"save", save_id.as_str().as_bytes());
    part(b"request", request_id.as_str().as_bytes());
    part(b"kind", kind_tag.as_bytes());
    part(
        b"base_revision",
        &expected_base_revision.as_u64().to_le_bytes(),
    );
    part(b"text", text_original.as_bytes());
    part(b"segment_count", &(segments.len() as u64).to_le_bytes());
    for (idx, seg) in segments.iter().enumerate() {
        part(b"seg_index", &(idx as u64).to_le_bytes());
        let kind = serde_json::to_value(seg.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        part(b"seg_kind", kind.as_bytes());
        part(
            b"seg_actor",
            seg.actor_id
                .as_ref()
                .map(|a| a.as_str())
                .unwrap_or("")
                .as_bytes(),
        );
        part(
            b"seg_channel",
            seg.channel.as_deref().unwrap_or("").as_bytes(),
        );
        part(
            b"seg_targets",
            seg.target_ids
                .iter()
                .map(|t| t.as_str())
                .collect::<Vec<_>>()
                .join(",")
                .as_bytes(),
        );
        part(b"seg_text", seg.text.as_bytes());
        let origin = serde_json::to_value(seg.origin)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        part(b"seg_origin", origin.as_bytes());
    }
    hasher.finalize().into()
}
