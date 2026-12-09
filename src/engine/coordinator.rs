use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use tokio::sync::{mpsc as tokio_mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::domain::action::{InputSegment, RequestKind};
use crate::domain::ids::{RequestId, Revision, SaveId, TurnId};
use crate::domain::outcome::NarrativeBlockKind;
use crate::domain::plan_approval_gate::ApprovalCommand;
use crate::engine::bootstrap::{WorldDraft, WorldDraftPreview};
use crate::engine::commands::{
    AcceptedRequest, ControlSignal, UI_COMMAND_CHANNEL_CAPACITY, UiCommand,
    classify_m0_request_kind, deterministic_input_fingerprint,
};
use crate::engine::events::{EngineEnvelope, TurnPhase, UiEvent, UserFacingError};
use crate::engine::view_models::{
    NarrativeBlockView, SaveViewModel, TranscriptSearchView, TurnView, WorldDraftRequest,
};
use crate::engine::waker::UiWaker;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoordinatorSendError {
    QueueFull,
    Disconnected,
}

#[derive(Debug)]
pub struct TurnExecutionContext {
    pub save_id: SaveId,
    pub request_id: RequestId,
    pub expected_base_revision: Revision,
    pub text_original: String,
    pub segments: Vec<InputSegment>,
    /// Loại yêu cầu do Rust phân loại từ `segments` (T65). Truyền xuống `policy/input`
    /// thay vì hard-code `Gameplay`, để `requests.request_kind` và cả nhánh
    /// `query_runner` (giả định / ngoài truyện) nhận đúng ngữ cảnh.
    pub request_kind: RequestKind,
    /// Kênh nhận quyết định duyệt kế hoạch từ engine (T75). `None` ở các backend không
    /// bao giờ mở cổng duyệt (test tất định, mock).
    pub plan_approval: Option<PlanApprovalReceiver>,
}

/// Đầu nhận quyết định duyệt kế hoạch, do `run_engine_loop` tạo và giao cho lượt đang chạy.
#[derive(Clone)]
pub struct PlanApprovalReceiver {
    rx: std::sync::Arc<tokio::sync::Mutex<tokio_mpsc::Receiver<ApprovalCommand>>>,
    /// Bộ phát sự kiện của chính lượt này — để `turn_runner` báo UI mở hộp thoại duyệt.
    progress: ProgressEmitter,
}

impl PlanApprovalReceiver {
    pub fn new(rx: tokio_mpsc::Receiver<ApprovalCommand>, progress: ProgressEmitter) -> Self {
        Self {
            rx: std::sync::Arc::new(tokio::sync::Mutex::new(rx)),
            progress,
        }
    }

    /// Chờ người chơi quyết định. Trả `None` nếu kênh bị đóng (engine tắt).
    pub async fn recv(&mut self) -> Option<ApprovalCommand> {
        self.rx.lock().await.recv().await
    }

    /// Phát một `UiEvent` thuộc lượt này (T75 dùng cho `PlanApprovalRequested`).
    pub fn emit(&self, event: UiEvent) {
        self.progress.emit_event(event);
    }

    /// `generation` của lượt đang chạy — ghi vào `ApprovalIdentity` để chống lệnh cũ.
    pub fn generation(&self) -> u64 {
        self.progress.generation()
    }
}

impl std::fmt::Debug for PlanApprovalReceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlanApprovalReceiver")
            .field("generation", &self.progress.generation())
            .finish_non_exhaustive()
    }
}

impl TurnExecutionContext {
    /// Bản sao không mang kênh duyệt — dùng cho backend không hỗ trợ cổng duyệt.
    pub fn without_approval(&self) -> Self {
        Self {
            save_id: self.save_id.clone(),
            request_id: self.request_id.clone(),
            expected_base_revision: self.expected_base_revision,
            text_original: self.text_original.clone(),
            segments: self.segments.clone(),
            request_kind: self.request_kind,
            plan_approval: None,
        }
    }
}

/// `Clone` cố ý **không** nhân bản kênh duyệt: `tokio_mpsc::Receiver` không clone được và
/// hai bản sao cùng tranh một kênh duyệt sẽ làm hỏng giao thức. Bản clone vì thế chạy
/// không có cổng duyệt, đúng như `without_approval()`.
impl Clone for TurnExecutionContext {
    fn clone(&self) -> Self {
        self.without_approval()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnBackendOutcome {
    Committed(TurnView),
    /// Truy vấn phụ (giả định / ngoài truyện) đã trả xong (T65). Không commit gì:
    /// không có `TurnView` vì `turn_counter` và world revision không đổi.
    ///
    /// `blocks` đã là `NarrativeBlockView` với nhãn người nói được dịch sẵn từ
    /// `entities` — xem `engine::speaker_labels` (bug 6).
    Auxiliary {
        request_id: RequestId,
        blocks: Vec<NarrativeBlockView>,
    },
    Cancelled,
    Failed {
        error: UserFacingError,
        recoverable_input: String,
    },
}

#[derive(Clone)]
pub struct ProgressEmitter {
    evt_tx: mpsc::Sender<EngineEnvelope>,
    waker: Arc<dyn UiWaker>,
    sequence: Arc<AtomicU64>,
    save_id: SaveId,
    request_id: RequestId,
    generation: u64,
}

impl ProgressEmitter {
    pub fn new(
        evt_tx: mpsc::Sender<EngineEnvelope>,
        waker: Arc<dyn UiWaker>,
        sequence: Arc<AtomicU64>,
        save_id: SaveId,
        request_id: RequestId,
        generation: u64,
    ) -> Self {
        Self {
            evt_tx,
            waker,
            sequence,
            save_id,
            request_id,
            generation,
        }
    }

    pub fn emit(
        &self,
        phase: TurnPhase,
        loop_flag: Option<String>,
        spent_tokens: u32,
        budget_tokens: u32,
    ) {
        let seq = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.evt_tx.send(EngineEnvelope {
            save_id: Some(self.save_id.clone()),
            request_id: Some(self.request_id.clone()),
            generation: self.generation,
            sequence: seq,
            revision: None,
            event: UiEvent::TurnProgress {
                phase,
                loop_flag,
                spent_tokens,
                budget_tokens,
            },
        });
        self.waker.wake();
    }

    /// Phát một `UiEvent` tuỳ ý trong ngữ cảnh lượt hiện tại (T75 cần
    /// `PlanApprovalRequested` / `PlanApproved` / `PlanApprovalWithdrawn`).
    pub fn emit_event(&self, event: UiEvent) {
        let seq = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.evt_tx.send(EngineEnvelope {
            save_id: Some(self.save_id.clone()),
            request_id: Some(self.request_id.clone()),
            generation: self.generation,
            sequence: seq,
            revision: None,
            event,
        });
        self.waker.wake();
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }
}

pub trait CoordinatorBackend: Send + Sync + 'static {
    /// Cho phép UI truy cập backend cụ thể (ví dụ đổi provider nóng) mà không
    /// phải thêm phương thức vào trait này.
    fn as_any(&self) -> &dyn std::any::Any {
        &()
    }

    fn load_save(&self, save_id: SaveId) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>>;

    fn execute_turn(
        &self,
        ctx: TurnExecutionContext,
        progress: ProgressEmitter,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, TurnBackendOutcome>;

    fn get_turn_result(
        &self,
        save_id: SaveId,
        request_id: RequestId,
    ) -> BoxFuture<'_, Result<Option<TurnView>, UserFacingError>>;

    fn generate_world_draft(
        &self,
        request: WorldDraftRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<(WorldDraft, WorldDraftPreview), UserFacingError>>;

    fn confirm_world_draft(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        draft: WorldDraft,
    ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>>;

    /// Xuất toàn bộ tài liệu Markdown của save ra `dest_dir` (T33). Chỉ đọc.
    fn export_world_markdown(
        &self,
        save_id: SaveId,
        dest_dir: std::path::PathBuf,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::ExportResultView, UserFacingError>>;

    /// Dựng bản xem trước nhập lore, không ghi DB (T33).
    fn preview_lore_import(
        &self,
        save_id: SaveId,
        source_dir: std::path::PathBuf,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::LoreImportPreviewView, UserFacingError>>;

    /// Nhập lore đã được xem trước và commit thành revision mới (T33).
    fn confirm_lore_import(
        &self,
        save_id: SaveId,
        source_dir: std::path::PathBuf,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::LoreImportResultView, UserFacingError>>;

    /// Liệt kê mọi bản lưu trên đĩa (T35).
    fn list_saves(
        &self,
    ) -> BoxFuture<'_, Result<Vec<crate::engine::view_models::SaveSummaryView>, UserFacingError>>;

    /// Đổi tên bản lưu (T35).
    fn rename_save(
        &self,
        save_id: SaveId,
        new_title: String,
    ) -> BoxFuture<'_, Result<(), UserFacingError>>;

    /// Cộng `amount` điểm thuộc tính chưa tiêu vào một thuộc tính gốc, trả revision mới.
    ///
    /// Mặc định từ chối để backend giả lập trong test không phải cài đặt; backend thật
    /// ghi đè và đi qua [`crate::storage::management_commit`] (bất biến: chỉ số dẫn xuất
    /// luôn tính lại, không bao giờ `+=`).
    fn spend_attribute_point(
        &self,
        _save_id: SaveId,
        _kind: crate::domain::attributes::AttributeKind,
        _amount: u64,
    ) -> BoxFuture<'_, Result<Revision, UserFacingError>> {
        Box::pin(async move {
            Err(UserFacingError::engine(
                "Backend này không hỗ trợ cộng điểm thuộc tính.",
            ))
        })
    }

    /// Tua lại lượt cuối và mở bản lưu nhánh mới (T35, RW01).
    fn rewind_last_turn(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        new_rng_branch: bool,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::TurnRewoundView, UserFacingError>>;

    /// Tạo bản lưu nhánh từ một lượt lịch sử (T35, RW02).
    fn branch_from_turn(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        target_revision: Revision,
        new_title: String,
    ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>>;

    /// Nhân bản một bản lưu tại đầu hiện tại (menu Tệp → "Nhân bản…").
    ///
    /// Trả `(save_view, created)`; `created == false` khi bản lưu đích đã được tạo
    /// trước đó bởi đúng `operation_id` này.
    fn clone_save(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        new_title: String,
    ) -> BoxFuture<'_, Result<(SaveViewModel, bool), UserFacingError>>;

    /// Nạp một trang transcript cũ hơn `before_turn_id` (T35).
    fn fetch_transcript_page(
        &self,
        save_id: SaveId,
        before_turn_id: Option<i64>,
        limit: usize,
    ) -> BoxFuture<'_, Result<(Vec<TurnView>, bool), UserFacingError>>;

    /// Tìm chuỗi trong transcript, phân trang (T43). Chỉ đọc.
    fn search_transcript(
        &self,
        save_id: SaveId,
        query: String,
        offset: u32,
        page_size: u32,
    ) -> BoxFuture<'_, Result<TranscriptSearchView, UserFacingError>>;

    /// Xuất cả màn chơi thành gói ZIP mang đi được (T52 / US06). Chỉ đọc.
    fn export_archive(
        &self,
        save_id: SaveId,
        dest_zip: std::path::PathBuf,
        include_user_notes: bool,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::ArchiveExportResultView, UserFacingError>>;

    /// Nhập gói ZIP thành **bản lưu mới** trong môi trường sạch (T52 / US06).
    ///
    /// `dest_save_id` phải chưa tồn tại — hiện thực **không** được ghi đè bản lưu khác.
    fn import_archive(
        &self,
        source_zip: std::path::PathBuf,
        dest_save_id: SaveId,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::ArchiveImportResultView, UserFacingError>>;

    /// Thử kết nối một hồ sơ provider bằng đúng một lần `GET /v1/models`.
    ///
    /// Hiện thực mặc định trả "chưa hỗ trợ" để backend giả trong test không phải đụng mạng.
    fn probe_ai_provider(
        &self,
        _profile: crate::ai::provider::ProviderProfileConfig,
        _api_key: String,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::AiProbeResultView, UserFacingError>> {
        Box::pin(async {
            Err(UserFacingError::engine(
                "Backend này không hỗ trợ kiểm tra kết nối AI.",
            ))
        })
    }
}

#[derive(Debug, Clone)]
struct MockSaveState {
    title: String,
    player_name: String,
    location_name: String,
    hp: u64,
    max_hp: u64,
    qi: u64,
    max_qi: u64,
    revision: Revision,
    next_turn_id: u64,
    turns: Vec<TurnView>,
    last_bootstrap_op: Option<uuid::Uuid>,
}

pub struct MockCoordinatorBackend {
    turn_delay: Duration,
    saves: Mutex<BTreeMap<SaveId, MockSaveState>>,
}

impl Default for MockCoordinatorBackend {
    fn default() -> Self {
        Self::new(Duration::from_millis(30))
    }
}

impl MockCoordinatorBackend {
    pub fn new(turn_delay: Duration) -> Self {
        let mut saves = BTreeMap::new();
        if let Ok(default_id) = SaveId::new("save_demo_001") {
            saves.insert(
                default_id,
                MockSaveState {
                    title: "Bản lưu mẫu M0 — Thanh Vân Ngoại Môn".to_string(),
                    player_name: "Lâm Phong".to_string(),
                    location_name: "Thanh Vân Tông — Ngoại Môn".to_string(),
                    hp: 100,
                    max_hp: 100,
                    qi: 50,
                    max_qi: 50,
                    revision: Revision::INITIAL,
                    next_turn_id: 1,
                    turns: Vec::new(),
                    last_bootstrap_op: None,
                },
            );
        }
        Self {
            turn_delay,
            saves: Mutex::new(saves),
        }
    }

    fn build_save_view(save_id: SaveId, state: &MockSaveState) -> SaveViewModel {
        SaveViewModel {
            save_id,
            title: state.title.clone(),
            revision: state.revision,
            player_name: state.player_name.clone(),
            realm_label: "Luyện Khí tầng 1".to_string(),
            location_name: state.location_name.clone(),
            hp: state.hp,
            max_hp: state.max_hp,
            qi: state.qi,
            max_qi: state.max_qi,
            stamina: 100,
            max_stamina: 100,
            recent_turns: state.turns.clone(),
            opening_scene: None,
        }
    }
}

impl CoordinatorBackend for MockCoordinatorBackend {
    fn load_save(&self, save_id: SaveId) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
        Box::pin(async move {
            let mut guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;
            let state = guard
                .entry(save_id.clone())
                .or_insert_with(|| MockSaveState {
                    title: format!("Bản lưu {}", save_id.as_str()),
                    player_name: "Lâm Phong".to_string(),
                    location_name: "Thanh Vân Tông — Ngoại Môn".to_string(),
                    hp: 100,
                    max_hp: 100,
                    qi: 50,
                    max_qi: 50,
                    revision: Revision::INITIAL,
                    next_turn_id: 1,
                    turns: Vec::new(),
                    last_bootstrap_op: None,
                });
            Ok(Self::build_save_view(save_id, state))
        })
    }

    fn execute_turn(
        &self,
        ctx: TurnExecutionContext,
        progress: ProgressEmitter,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, TurnBackendOutcome> {
        let delay = self.turn_delay;
        Box::pin(async move {
            if cancel.is_cancelled() {
                return TurnBackendOutcome::Cancelled;
            }

            progress.emit(TurnPhase::Preparing, None, 0, 40_000);
            progress.emit(
                TurnPhase::CallingProvider,
                Some("loop_1".to_string()),
                120,
                40_000,
            );

            if !delay.is_zero() {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return TurnBackendOutcome::Cancelled,
                    () = tokio::time::sleep(delay) => {}
                }
            }

            if cancel.is_cancelled() {
                return TurnBackendOutcome::Cancelled;
            }

            progress.emit(TurnPhase::Committing, None, 280, 40_000);

            let mut guard = match self.saves.lock() {
                Ok(g) => g,
                Err(_) => {
                    return TurnBackendOutcome::Failed {
                        error: UserFacingError {
                            code: "INTERNAL_LOCK_ERROR".to_string(),
                            message: "Khóa dữ liệu mock bị lỗi.".to_string(),
                            recoverable: true,
                        },
                        recoverable_input: ctx.text_original,
                    };
                }
            };

            let state = guard
                .entry(ctx.save_id.clone())
                .or_insert_with(|| MockSaveState {
                    title: format!("Bản lưu {}", ctx.save_id.as_str()),
                    player_name: "Lâm Phong".to_string(),
                    location_name: "Thanh Vân Tông — Ngoại Môn".to_string(),
                    hp: 100,
                    max_hp: 100,
                    qi: 50,
                    max_qi: 50,
                    revision: Revision::INITIAL,
                    next_turn_id: 1,
                    turns: Vec::new(),
                    last_bootstrap_op: None,
                });

            if state.revision != ctx.expected_base_revision {
                return TurnBackendOutcome::Failed {
                    error: UserFacingError {
                        code: "REVISION_CONFLICT".to_string(),
                        message: format!(
                            "Revision hiện tại là {}, không khớp kỳ vọng {}.",
                            state.revision, ctx.expected_base_revision
                        ),
                        recoverable: true,
                    },
                    recoverable_input: ctx.text_original,
                };
            }

            let new_revision = match state.revision.checked_next() {
                Ok(rev) => rev,
                Err(err) => {
                    return TurnBackendOutcome::Failed {
                        error: UserFacingError {
                            code: err.code().to_string(),
                            message: err.to_string(),
                            recoverable: true,
                        },
                        recoverable_input: ctx.text_original,
                    };
                }
            };

            let turn_id = TurnId::new(state.next_turn_id);
            state.next_turn_id += 1;
            state.revision = new_revision;

            let mut blocks = Vec::new();
            if ctx.segments.is_empty() {
                blocks.push(NarrativeBlockView {
                    id: format!("blk_{}_action", turn_id.as_u64()),
                    kind: NarrativeBlockKind::Action,
                    speaker_label: Some("Lâm Phong".to_string()),
                    channel: None,
                    text: ctx.text_original.clone(),
                });
            } else {
                for (idx, seg) in ctx.segments.iter().enumerate() {
                    let kind = match seg.kind {
                        crate::domain::action::SegmentKind::Dialogue => {
                            NarrativeBlockKind::Dialogue
                        }
                        crate::domain::action::SegmentKind::Thought => NarrativeBlockKind::Thought,
                        crate::domain::action::SegmentKind::Inference => {
                            NarrativeBlockKind::Inference
                        }
                        crate::domain::action::SegmentKind::Hypothetical => {
                            NarrativeBlockKind::Hypothetical
                        }
                        _ => NarrativeBlockKind::Action,
                    };
                    blocks.push(NarrativeBlockView {
                        id: format!("blk_{}_{}", turn_id.as_u64(), idx),
                        kind,
                        speaker_label: seg.actor_id.as_ref().map(|id| id.as_str().to_string()),
                        channel: seg.channel.clone(),
                        text: seg.text.clone(),
                    });
                }
            }

            blocks.push(NarrativeBlockView {
                id: format!("blk_{}_scene", turn_id.as_u64()),
                kind: NarrativeBlockKind::Scene,
                speaker_label: None,
                channel: None,
                text: format!(
                    "[Mô phỏng M0] Gió nhẹ thổi qua sân ngoại môn Thanh Vân. Hành động \"{}\" đã được ghi nhận ở revision {}.",
                    ctx.text_original.trim(),
                    new_revision
                ),
            });

            let turn_view = TurnView {
                turn_id,
                request_id: ctx.request_id,
                revision: new_revision,
                player_summary: ctx.text_original.clone(),
                blocks,
                elapsed_game_ms: 15_000,
                clock_label: crate::domain::game_clock::format_clock(15_000),
                player_input: ctx.text_original,
            };
            state.turns.push(turn_view.clone());
            TurnBackendOutcome::Committed(turn_view)
        })
    }

    fn get_turn_result(
        &self,
        save_id: SaveId,
        request_id: RequestId,
    ) -> BoxFuture<'_, Result<Option<TurnView>, UserFacingError>> {
        Box::pin(async move {
            let guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;
            Ok(guard
                .get(&save_id)
                .and_then(|s| s.turns.iter().find(|t| t.request_id == request_id).cloned()))
        })
    }

    fn generate_world_draft(
        &self,
        request: WorldDraftRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<(WorldDraft, WorldDraftPreview), UserFacingError>> {
        let delay = self.turn_delay;
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(UserFacingError::engine(
                    "Đã hủy tạo bản nháp thế giới.".to_string(),
                ));
            }

            if !delay.is_zero() {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        return Err(UserFacingError::engine(
                            "Đã hủy tạo bản nháp thế giới.".to_string(),
                        ));
                    }
                    () = tokio::time::sleep(delay) => {}
                }
            }

            if cancel.is_cancelled() {
                return Err(UserFacingError::engine(
                    "Đã hủy tạo bản nháp thế giới.".to_string(),
                ));
            }

            let mut draft = request
                .build_template_draft()
                .map_err(UserFacingError::engine)?;
            draft
                .resolve_temp_refs(&BTreeMap::new())
                .map_err(|e| UserFacingError::engine(e.to_string()))?;
            let preview = draft
                .generate_preview()
                .map_err(|e| UserFacingError::engine(e.to_string()))?;
            Ok((draft, preview))
        })
    }

    fn confirm_world_draft(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        draft: WorldDraft,
    ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
        Box::pin(async move {
            draft
                .validate()
                .map_err(|e| UserFacingError::engine(e.to_string()))?;

            let mut guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;

            if let Some(existing) = guard.get(&save_id) {
                if existing.last_bootstrap_op == Some(operation_id) {
                    return Ok(Self::build_save_view(save_id, existing));
                }
                return Err(UserFacingError::storage(format!(
                    "SaveId '{}' đã tồn tại.",
                    save_id.as_str()
                )));
            }

            let player = draft.player.as_ref().expect("validated player");
            let location_name = draft
                .locations
                .iter()
                .find(|l| l.location_id == player.start_location_id)
                .map(|l| l.name.clone())
                .unwrap_or_else(|| "Không rõ địa điểm".to_string());

            let state = MockSaveState {
                title: draft.world_name.clone(),
                player_name: player.name.clone(),
                location_name,
                hp: player.initial_hp,
                max_hp: player.initial_max_hp,
                qi: player.initial_qi,
                max_qi: player.initial_max_qi,
                revision: Revision::new(1),
                next_turn_id: 1,
                turns: Vec::new(),
                last_bootstrap_op: Some(operation_id),
            };
            let vm = Self::build_save_view(save_id.clone(), &state);
            guard.insert(save_id, state);
            Ok(vm)
        })
    }

    fn export_world_markdown(
        &self,
        save_id: SaveId,
        dest_dir: std::path::PathBuf,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::ExportResultView, UserFacingError>> {
        Box::pin(async move {
            let guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;
            let state = guard.get(&save_id).ok_or_else(|| {
                UserFacingError::storage(format!("Không tìm thấy save '{}'.", save_id.as_str()))
            })?;
            Ok(crate::engine::view_models::ExportResultView {
                save_id,
                dest_dir,
                source_revision: state.revision,
                file_count: 0,
                total_bytes: 0,
            })
        })
    }

    fn preview_lore_import(
        &self,
        save_id: SaveId,
        source_dir: std::path::PathBuf,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::LoreImportPreviewView, UserFacingError>>
    {
        Box::pin(async move {
            let guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;
            let state = guard.get(&save_id).ok_or_else(|| {
                UserFacingError::storage(format!("Không tìm thấy save '{}'.", save_id.as_str()))
            })?;
            Ok(crate::engine::view_models::LoreImportPreviewView {
                save_id,
                source_dir,
                source_revision: state.revision,
                added: Vec::new(),
                modified: Vec::new(),
                removed: Vec::new(),
            })
        })
    }

    fn confirm_lore_import(
        &self,
        save_id: SaveId,
        _source_dir: std::path::PathBuf,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::LoreImportResultView, UserFacingError>>
    {
        Box::pin(async move {
            let mut guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;
            let state = guard.get_mut(&save_id).ok_or_else(|| {
                UserFacingError::storage(format!("Không tìm thấy save '{}'.", save_id.as_str()))
            })?;
            state.revision = state
                .revision
                .checked_next()
                .map_err(|e| UserFacingError::engine(e.to_string()))?;
            Ok(crate::engine::view_models::LoreImportResultView {
                save_id,
                revision: state.revision,
                added: 0,
                modified: 0,
                removed: 0,
            })
        })
    }

    fn list_saves(
        &self,
    ) -> BoxFuture<'_, Result<Vec<crate::engine::view_models::SaveSummaryView>, UserFacingError>>
    {
        Box::pin(async move {
            let guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;
            Ok(guard
                .iter()
                .map(|(id, state)| crate::engine::view_models::SaveSummaryView {
                    save_id: id.clone(),
                    title: state.title.clone(),
                    revision: state.revision,
                    turn_counter: state.next_turn_id.saturating_sub(1),
                    branch_kind: "root".to_string(),
                    parent_save_id: None,
                    updated_at: String::new(),
                })
                .collect())
        })
    }

    fn rename_save(
        &self,
        save_id: SaveId,
        new_title: String,
    ) -> BoxFuture<'_, Result<(), UserFacingError>> {
        Box::pin(async move {
            let mut guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;
            let state = guard.get_mut(&save_id).ok_or_else(|| {
                UserFacingError::storage(format!("Không tìm thấy save '{}'.", save_id.as_str()))
            })?;
            state.title = new_title;
            Ok(())
        })
    }

    fn rewind_last_turn(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        _new_rng_branch: bool,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::TurnRewoundView, UserFacingError>> {
        Box::pin(async move {
            let mut guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;
            let source = guard.get(&save_id).cloned().ok_or_else(|| {
                UserFacingError::storage(format!("Không tìm thấy save '{}'.", save_id.as_str()))
            })?;
            let new_save_id = SaveId::new(format!(
                "{}_{}",
                save_id.as_str(),
                &operation_id.simple().to_string()[..8]
            ))
            .map_err(|e| UserFacingError::engine(e.to_string()))?;
            let mut branch = source.clone();
            branch.title = format!("{} (nhánh)", source.title);
            branch.revision = Revision::new(source.revision.as_u64().saturating_sub(1));
            branch.next_turn_id = source.next_turn_id.saturating_sub(1);
            branch.turns.pop();
            guard.insert(new_save_id.clone(), branch.clone());
            Ok(crate::engine::view_models::TurnRewoundView {
                new_save_view: Box::new(Self::build_save_view(new_save_id, &branch)),
                restored_input: String::new(),
                restored_segments: Vec::new(),
                created: true,
            })
        })
    }

    fn branch_from_turn(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        target_revision: Revision,
        new_title: String,
    ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
        Box::pin(async move {
            let mut guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;
            let source = guard.get(&save_id).cloned().ok_or_else(|| {
                UserFacingError::storage(format!("Không tìm thấy save '{}'.", save_id.as_str()))
            })?;
            let new_save_id = SaveId::new(format!(
                "{}_{}",
                save_id.as_str(),
                &operation_id.simple().to_string()[..8]
            ))
            .map_err(|e| UserFacingError::engine(e.to_string()))?;
            let mut branch = source.clone();
            branch.title = new_title;
            branch.revision = target_revision;
            branch.turns.retain(|t| t.revision <= target_revision);
            branch.next_turn_id = branch.turns.len() as u64 + 1;
            guard.insert(new_save_id.clone(), branch.clone());
            Ok(Self::build_save_view(new_save_id, &branch))
        })
    }

    fn clone_save(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        new_title: String,
    ) -> BoxFuture<'_, Result<(SaveViewModel, bool), UserFacingError>> {
        Box::pin(async move {
            let mut guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;
            let source = guard.get(&save_id).cloned().ok_or_else(|| {
                UserFacingError::storage(format!("Không tìm thấy save '{}'.", save_id.as_str()))
            })?;
            let new_save_id = SaveId::new(format!(
                "{}_{}",
                save_id.as_str(),
                &operation_id.simple().to_string()[..8]
            ))
            .map_err(|e| UserFacingError::engine(e.to_string()))?;
            let mut copy = source.clone();
            let title = new_title.trim();
            if !title.is_empty() {
                copy.title = title.to_string();
            }
            guard.insert(new_save_id.clone(), copy.clone());
            Ok((Self::build_save_view(new_save_id, &copy), true))
        })
    }

    fn fetch_transcript_page(
        &self,
        save_id: SaveId,
        before_turn_id: Option<i64>,
        limit: usize,
    ) -> BoxFuture<'_, Result<(Vec<TurnView>, bool), UserFacingError>> {
        Box::pin(async move {
            let guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;
            let state = guard.get(&save_id).ok_or_else(|| {
                UserFacingError::storage(format!("Không tìm thấy save '{}'.", save_id.as_str()))
            })?;
            let cutoff = before_turn_id.unwrap_or(i64::MAX);
            let mut older: Vec<TurnView> = state
                .turns
                .iter()
                .filter(|t| (t.turn_id.as_u64() as i64) < cutoff)
                .cloned()
                .collect();
            let has_more = older.len() > limit;
            if has_more {
                older = older.split_off(older.len() - limit);
            }
            Ok((older, has_more))
        })
    }

    fn search_transcript(
        &self,
        save_id: SaveId,
        query: String,
        offset: u32,
        page_size: u32,
    ) -> BoxFuture<'_, Result<TranscriptSearchView, UserFacingError>> {
        Box::pin(async move {
            let guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;
            let state = guard.get(&save_id).ok_or_else(|| {
                UserFacingError::storage(format!("Không tìm thấy save '{}'.", save_id.as_str()))
            })?;
            let needle = crate::storage::unicode_lower(query.trim());
            let mut matched = Vec::new();
            if !needle.is_empty() {
                for turn in &state.turns {
                    for (ordinal, block) in turn.blocks.iter().enumerate() {
                        if crate::storage::unicode_lower(&block.text).contains(&needle) {
                            matched.push(crate::engine::view_models::TranscriptSearchHitView {
                                turn_id: turn.turn_id.as_u64(),
                                ordinal: ordinal as u32,
                                record_id: block.id.clone(),
                                source_label: "Đoạn truyện".to_string(),
                                snippet: block.text.clone(),
                                match_char_offset: None,
                            });
                        }
                    }
                }
            }
            let total: u64 = matched.len() as u64;
            let start = usize::try_from(offset).unwrap_or(0).min(matched.len());
            let size = usize::try_from(page_size.max(1)).unwrap_or(1);
            let hits = matched
                .into_iter()
                .skip(start)
                .take(size)
                .collect::<Vec<_>>();
            Ok(TranscriptSearchView {
                query,
                hits,
                total_hits: total,
                offset,
                page_size: page_size.max(1),
            })
        })
    }

    fn export_archive(
        &self,
        save_id: SaveId,
        dest_zip: std::path::PathBuf,
        include_user_notes: bool,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::ArchiveExportResultView, UserFacingError>>
    {
        Box::pin(async move {
            let guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;
            let state = guard.get(&save_id).ok_or_else(|| {
                UserFacingError::storage(format!("Không tìm thấy save '{}'.", save_id.as_str()))
            })?;
            Ok(crate::engine::view_models::ArchiveExportResultView {
                save_id,
                zip_path: dest_zip,
                schema_version: crate::storage::migrations::CURRENT_SCHEMA_VERSION,
                revision: state.revision,
                turn_counter: state.next_turn_id.saturating_sub(1),
                entry_count: 0,
                total_bytes: 0,
                includes_user_notes: include_user_notes,
            })
        })
    }

    fn import_archive(
        &self,
        source_zip: std::path::PathBuf,
        dest_save_id: SaveId,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::ArchiveImportResultView, UserFacingError>>
    {
        Box::pin(async move {
            let mut guard = self.saves.lock().map_err(|_| UserFacingError {
                code: "INTERNAL_LOCK_ERROR".to_string(),
                message: "Không thể khóa trạng thái mock save.".to_string(),
                recoverable: true,
            })?;
            if guard.contains_key(&dest_save_id) {
                return Err(UserFacingError::storage(format!(
                    "Bản lưu '{}' đã tồn tại — không ghi đè.",
                    dest_save_id.as_str()
                )));
            }
            let template = guard
                .values()
                .next()
                .cloned()
                .unwrap_or_else(|| MockSaveState {
                    title: "Bản lưu nhập".to_string(),
                    player_name: "Người chơi".to_string(),
                    location_name: "Vô danh".to_string(),
                    hp: 100,
                    max_hp: 100,
                    qi: 0,
                    max_qi: 100,
                    revision: Revision::INITIAL,
                    next_turn_id: 1,
                    turns: Vec::new(),
                    last_bootstrap_op: None,
                });
            let revision = template.revision;
            let turn_counter = template.next_turn_id.saturating_sub(1);
            guard.insert(dest_save_id.clone(), template);
            Ok(crate::engine::view_models::ArchiveImportResultView {
                save_id: dest_save_id,
                imported_from: "mock-save".to_string(),
                source_zip,
                schema_version: crate::storage::migrations::CURRENT_SCHEMA_VERSION,
                revision,
                turn_counter,
                entry_count: 0,
            })
        })
    }
}

struct ActiveTurnState {
    save_id: SaveId,
    request_id: RequestId,
    expected_base_revision: Revision,
    generation: u64,
    cancel: CancellationToken,
    done_rx: oneshot::Receiver<TurnBackendOutcome>,
    /// Kênh gửi quyết định duyệt kế hoạch vào lượt đang chạy (T75). Bị `take()` khi
    /// lượt kết thúc để không giữ kênh sống vô ích.
    approval_tx: Option<tokio_mpsc::Sender<crate::domain::plan_approval_gate::ApprovalCommand>>,
}

struct ActiveDraftGenState {
    request_id: RequestId,
    generation: u64,
    cancel: CancellationToken,
    done_rx: oneshot::Receiver<Result<(WorldDraft, WorldDraftPreview), UserFacingError>>,
}

struct ActiveDraftConfirmState {
    generation: u64,
    done_rx: oneshot::Receiver<Result<SaveViewModel, UserFacingError>>,
}

pub struct EngineCoordinator {
    cmd_tx: tokio_mpsc::Sender<UiCommand>,
    ctrl_tx: tokio_mpsc::UnboundedSender<ControlSignal>,
    shutdown_sent: bool,
    join_handle: Option<JoinHandle<()>>,
    backend: Arc<dyn CoordinatorBackend>,
}

impl EngineCoordinator {
    pub fn spawn(
        waker: Arc<dyn UiWaker>,
        backend: Arc<dyn CoordinatorBackend>,
    ) -> (Self, mpsc::Receiver<EngineEnvelope>) {
        Self::spawn_internal(waker, backend, None)
    }

    #[cfg(test)]
    pub(crate) fn spawn_with_command_gate(
        waker: Arc<dyn UiWaker>,
        backend: Arc<dyn CoordinatorBackend>,
        cmd_gate: tokio::sync::watch::Receiver<bool>,
    ) -> (Self, mpsc::Receiver<EngineEnvelope>) {
        Self::spawn_internal(waker, backend, Some(cmd_gate))
    }

    fn spawn_internal(
        waker: Arc<dyn UiWaker>,
        backend: Arc<dyn CoordinatorBackend>,
        cmd_gate: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> (Self, mpsc::Receiver<EngineEnvelope>) {
        let backend_for_engine = Arc::clone(&backend);
        let (cmd_tx, cmd_rx) = tokio_mpsc::channel(UI_COMMAND_CHANNEL_CAPACITY);
        let (ctrl_tx, ctrl_rx) = tokio_mpsc::unbounded_channel();
        let (evt_tx, evt_rx) = mpsc::channel();

        let join_handle = std::thread::Builder::new()
            .name("your-truyen-engine".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        tracing::error!(error = %err, "Không thể khởi tạo Tokio current_thread runtime");
                        return;
                    }
                };
                runtime.block_on(run_engine_loop(
                    cmd_rx,
                    ctrl_rx,
                    evt_tx,
                    waker,
                    backend_for_engine,
                    cmd_gate,
                ));
            })
            .expect("không thể spawn OS thread your-truyen-engine");

        (
            Self {
                cmd_tx,
                ctrl_tx,
                shutdown_sent: false,
                join_handle: Some(join_handle),
                backend,
            },
            evt_rx,
        )
    }

    pub fn try_send_command(&self, cmd: UiCommand) -> Result<(), CoordinatorSendError> {
        self.cmd_tx.try_send(cmd).map_err(|err| match err {
            tokio_mpsc::error::TrySendError::Full(_) => CoordinatorSendError::QueueFull,
            tokio_mpsc::error::TrySendError::Closed(_) => CoordinatorSendError::Disconnected,
        })
    }

    /// Backend đang được engine dùng (cùng `Arc` với vòng lặp engine).
    pub fn backend(&self) -> &dyn CoordinatorBackend {
        self.backend.as_ref()
    }

    pub fn send_control(&self, signal: ControlSignal) -> Result<(), CoordinatorSendError> {
        self.ctrl_tx
            .send(signal)
            .map_err(|_| CoordinatorSendError::Disconnected)
    }

    pub fn shutdown(&mut self) {
        if !self.shutdown_sent {
            self.shutdown_sent = true;
            let _ = self.ctrl_tx.send(ControlSignal::Shutdown);
        }
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for EngineCoordinator {
    fn drop(&mut self) {
        self.shutdown();
    }
}

const MAX_PENDING_CANCELS: usize = 128;

/// Số `request_id` gần nhất được ghi nhận thế hệ khởi sinh.
const MAX_REQUEST_ORIGINS: usize = 256;

/// Ghi nhận `request_id` thuộc thế hệ nào **tại thời điểm UI gửi lệnh**.
///
/// Cần riêng danh sách này vì `LoadSave` nâng `current_generation` trước khi chạy,
/// nên lúc một `GetTurnResult` (hoặc `SubmitAction`) cho save cũ được xử lý thì
/// `current_generation` đã là thế hệ mới — đọc nó tại chỗ sẽ đóng dấu sai.
fn record_request_origin(
    origins: &mut VecDeque<(RequestId, u64)>,
    request_id: &RequestId,
    generation: u64,
) {
    if origins.iter().any(|(r, _)| r == request_id) {
        return;
    }
    if origins.len() >= MAX_REQUEST_ORIGINS {
        origins.pop_front();
    }
    origins.push_back((request_id.clone(), generation));
}

fn request_origin(origins: &VecDeque<(RequestId, u64)>, request_id: &RequestId) -> Option<u64> {
    origins
        .iter()
        .find(|(r, _)| r == request_id)
        .map(|(_, generation)| *generation)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoopFlow {
    Continue,
    Shutdown,
}

fn record_pending_cancel(
    pending_cancels: &mut VecDeque<(SaveId, RequestId)>,
    save_id: SaveId,
    request_id: RequestId,
) {
    if pending_cancels
        .iter()
        .any(|(s, r)| s == &save_id && r == &request_id)
    {
        return;
    }
    if pending_cancels.len() >= MAX_PENDING_CANCELS {
        pending_cancels.pop_front();
    }
    pending_cancels.push_back((save_id, request_id));
}

fn take_pending_cancel(
    pending_cancels: &mut VecDeque<(SaveId, RequestId)>,
    save_id: &SaveId,
    request_id: &RequestId,
) -> bool {
    if let Some(pos) = pending_cancels
        .iter()
        .position(|(s, r)| s == save_id && r == request_id)
    {
        pending_cancels.remove(pos);
        true
    } else {
        false
    }
}

struct LoopCtx<'a> {
    ctrl_rx: &'a mut tokio_mpsc::UnboundedReceiver<ControlSignal>,
    evt_tx: &'a mpsc::Sender<EngineEnvelope>,
    waker: &'a Arc<dyn UiWaker>,
    backend: &'a Arc<dyn CoordinatorBackend>,
    sequence: &'a Arc<AtomicU64>,
    current_generation: &'a mut u64,
    active_turn: &'a mut Option<ActiveTurnState>,
    active_draft_gen: &'a mut Option<ActiveDraftGenState>,
    active_draft_confirm: &'a mut Option<ActiveDraftConfirmState>,
    pending_cancels: &'a mut VecDeque<(SaveId, RequestId)>,
    request_origins: &'a mut VecDeque<(RequestId, u64)>,
}

impl<'a> LoopCtx<'a> {
    fn emit_envelope(
        &self,
        save_id: Option<SaveId>,
        request_id: Option<RequestId>,
        generation: u64,
        revision: Option<Revision>,
        event: UiEvent,
    ) {
        let seq = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.evt_tx.send(EngineEnvelope {
            save_id,
            request_id,
            generation,
            sequence: seq,
            revision,
            event,
        });
        self.waker.wake();
    }

    fn emit_turn_outcome(
        &self,
        active: ActiveTurnState,
        done_res: Result<TurnBackendOutcome, oneshot::error::RecvError>,
    ) {
        match done_res {
            Ok(TurnBackendOutcome::Committed(turn_view)) => {
                let rev = turn_view.revision;
                self.emit_envelope(
                    Some(active.save_id),
                    Some(active.request_id),
                    active.generation,
                    Some(rev),
                    UiEvent::TurnCommitted {
                        turn_view: Box::new(turn_view),
                    },
                );
            }
            Ok(TurnBackendOutcome::Auxiliary { request_id, blocks }) => {
                // Truy vấn phụ không commit gì: không có revision mới, không có `TurnView`.
                // Vẫn phát `TurnProgress{Completed}` để UI rời trạng thái đang bận.
                self.emit_envelope(
                    Some(active.save_id.clone()),
                    Some(active.request_id.clone()),
                    active.generation,
                    None,
                    UiEvent::AuxiliaryCompleted { request_id, blocks },
                );
                self.emit_envelope(
                    Some(active.save_id.clone()),
                    Some(active.request_id.clone()),
                    active.generation,
                    None,
                    UiEvent::TurnProgress {
                        phase: TurnPhase::Completed,
                        loop_flag: None,
                        spent_tokens: 0,
                        budget_tokens: 0,
                    },
                );
            }
            Ok(TurnBackendOutcome::Cancelled) | Err(_) => {
                self.emit_envelope(
                    Some(active.save_id),
                    Some(active.request_id),
                    active.generation,
                    None,
                    UiEvent::TurnCancelled,
                );
            }
            Ok(TurnBackendOutcome::Failed {
                error,
                recoverable_input,
            }) => {
                self.emit_envelope(
                    Some(active.save_id),
                    Some(active.request_id),
                    active.generation,
                    None,
                    UiEvent::TurnFailed {
                        error,
                        recoverable_input,
                    },
                );
            }
        }
    }

    /// Chuyển quyết định duyệt kế hoạch vào lượt đang chạy (T75).
    ///
    /// Chỉ chấp nhận khi đúng save/request/generation của lượt đang chạy **và** lượt đó
    /// thực sự đang chờ duyệt. Mọi trường hợp khác trả `CommandRejected` với lý do rõ
    /// ràng để UI bỏ hộp thoại cũ thay vì treo.
    async fn route_plan_approval(
        &mut self,
        save_id: SaveId,
        request_id: RequestId,
        generation: u64,
        command: crate::domain::plan_approval_gate::ApprovalCommand,
    ) {
        // Mọi envelope từ chối được gắn `generation` do UI gửi lên, không phải
        // `current_generation` đang sống: quyết định duyệt thuộc về thế hệ đã mở hộp
        // thoại. Nếu người chơi đã chuyển save trong lúc hộp thoại còn mở thì
        // `UiBridge::drain_matching_events` sẽ lọc bỏ đúng envelope này thay vì hiển
        // thị lỗi của save cũ trong save mới.
        let Some(active) = self.active_turn.as_mut() else {
            self.emit_envelope(
                Some(save_id),
                Some(request_id),
                generation,
                None,
                UiEvent::CommandRejected {
                    reason: "Không có lượt nào đang chạy để duyệt kế hoạch.".to_string(),
                },
            );
            return;
        };
        if active.save_id != save_id
            || active.request_id != request_id
            || active.generation != generation
        {
            self.emit_envelope(
                Some(save_id),
                Some(request_id),
                generation,
                None,
                UiEvent::CommandRejected {
                    reason: "Quyết định duyệt thuộc về một lượt đã cũ.".to_string(),
                },
            );
            return;
        }
        let Some(tx) = active.approval_tx.as_mut() else {
            self.emit_envelope(
                Some(save_id),
                Some(request_id),
                generation,
                None,
                UiEvent::CommandRejected {
                    reason: "Lượt này không mở cổng duyệt kế hoạch.".to_string(),
                },
            );
            return;
        };
        if tx.send(command).await.is_err() {
            self.emit_envelope(
                Some(save_id),
                Some(request_id),
                generation,
                None,
                UiEvent::CommandRejected {
                    reason: "Lượt đã kết thúc trước khi quyết định duyệt tới nơi.".to_string(),
                },
            );
        }
    }

    fn handle_cancel_signal(&mut self, save_id: SaveId, request_id: RequestId) {
        if let Some(active) = self.active_turn.as_ref()
            && active.save_id == save_id
            && active.request_id == request_id
        {
            active.cancel.cancel();
        } else {
            record_pending_cancel(self.pending_cancels, save_id, request_id);
        }
    }

    async fn shutdown_active_turn(&mut self) {
        if let Some(active_gen) = self.active_draft_gen.take() {
            active_gen.cancel.cancel();
        }
        self.active_draft_confirm.take();
        if let Some(mut active) = self.active_turn.take() {
            active.cancel.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(2), &mut active.done_rx).await;
        }
    }

    async fn wait_active_turn_unwind(&mut self) -> LoopFlow {
        while let Some(active) = self.active_turn.as_mut() {
            active.cancel.cancel();
            tokio::select! {
                biased;

                maybe_ctrl = self.ctrl_rx.recv() => {
                    match maybe_ctrl {
                        Some(ControlSignal::Shutdown) | None => {
                            self.shutdown_active_turn().await;
                            return LoopFlow::Shutdown;
                        }
                        Some(ControlSignal::CancelTurn { save_id, request_id }) => {
                            if !(active.save_id == save_id && active.request_id == request_id) {
                                record_pending_cancel(self.pending_cancels, save_id, request_id);
                            }
                        }
                    }
                }

                done_res = &mut active.done_rx => {
                    let finished = self.active_turn.take().expect("guarded by while let Some");
                    self.emit_turn_outcome(finished, done_res);
                    break;
                }
            }
        }
        LoopFlow::Continue
    }

    async fn run_load_save(&mut self, save_id: SaveId, target_generation: u64) -> LoopFlow {
        if self.wait_active_turn_unwind().await == LoopFlow::Shutdown {
            return LoopFlow::Shutdown;
        }

        *self.current_generation = target_generation.max(*self.current_generation);
        let gen_for_load = *self.current_generation;

        let (load_tx, mut load_rx) = oneshot::channel();
        let backend_clone = Arc::clone(self.backend);
        let save_id_clone = save_id.clone();
        let load_handle = tokio::spawn(async move {
            let res = backend_clone.load_save(save_id_clone).await;
            let _ = load_tx.send(res);
        });

        loop {
            tokio::select! {
                biased;

                maybe_ctrl = self.ctrl_rx.recv() => {
                    match maybe_ctrl {
                        Some(ControlSignal::Shutdown) | None => {
                            load_handle.abort();
                            return LoopFlow::Shutdown;
                        }
                        Some(ControlSignal::CancelTurn { save_id, request_id }) => {
                            self.handle_cancel_signal(save_id, request_id);
                        }
                    }
                }

                load_res = &mut load_rx => {
                    match load_res {
                        Ok(Ok(view)) => {
                            let rev = view.revision;
                            self.emit_envelope(
                                Some(save_id),
                                None,
                                gen_for_load,
                                Some(rev),
                                UiEvent::SaveLoaded(Box::new(view)),
                            );
                        }
                        Ok(Err(err)) => {
                            self.emit_envelope(
                                Some(save_id),
                                None,
                                gen_for_load,
                                None,
                                UiEvent::CommandRejected {
                                    reason: err.message,
                                },
                            );
                        }
                        Err(_) => {
                            self.emit_envelope(
                                Some(save_id),
                                None,
                                gen_for_load,
                                None,
                                UiEvent::CommandRejected {
                                    reason: "Tác vụ tải bản lưu bị gián đoạn.".to_string(),
                                },
                            );
                        }
                    }
                    return LoopFlow::Continue;
                }
            }
        }
    }

    async fn run_get_turn_result(&mut self, save_id: SaveId, request_id: RequestId) -> LoopFlow {
        // Thế hệ mà `request_id` này thuộc về. Lấy từ sổ ghi lúc UI gửi lệnh; nếu
        // không có (request lạ) thì coi như thuộc thế hệ hiện tại.
        let gen_for_query =
            request_origin(self.request_origins, &request_id).unwrap_or(*self.current_generation);
        // Thế hệ còn hiệu lực lúc bắt đầu truy vấn: nếu đổi giữa chừng, kết quả trả
        // về là của save cũ và không được lọt sang save mới.
        let gen_at_entry = *self.current_generation;
        let (query_tx, mut query_rx) = oneshot::channel();
        let backend_clone = Arc::clone(self.backend);
        let save_id_clone = save_id.clone();
        let req_id_clone = request_id.clone();
        let query_handle = tokio::spawn(async move {
            let res = backend_clone
                .get_turn_result(save_id_clone, req_id_clone)
                .await;
            let _ = query_tx.send(res);
        });

        loop {
            tokio::select! {
                biased;

                maybe_ctrl = self.ctrl_rx.recv() => {
                    match maybe_ctrl {
                        Some(ControlSignal::Shutdown) | None => {
                            query_handle.abort();
                            self.shutdown_active_turn().await;
                            return LoopFlow::Shutdown;
                        }
                        Some(ControlSignal::CancelTurn { save_id, request_id }) => {
                            self.handle_cancel_signal(save_id, request_id);
                        }
                    }
                }

                done_res = async {
                    match self.active_turn.as_mut() {
                        Some(active) => (&mut active.done_rx).await,
                        None => std::future::pending().await,
                    }
                }, if self.active_turn.is_some() => {
                    let finished = self.active_turn.take().expect("guarded by active_turn.is_some()");
                    self.emit_turn_outcome(finished, done_res);
                    // Kết quả đã được phát qua `done_rx`; huỷ truy vấn dự phòng để không
                    // phát `TurnCommitted`/`CommandRejected` lần thứ hai.
                    query_handle.abort();
                    return LoopFlow::Continue;
                }

                query_res = &mut query_rx => {
                    // Bỏ hẳn kết quả nếu: request thuộc thế hệ đã bị thay thế, hoặc
                    // người chơi đổi save trong lúc truy vấn đang bay. Không phát
                    // envelope nào để dữ liệu save cũ không hiện lên save mới.
                    if gen_for_query != *self.current_generation
                        || gen_at_entry != *self.current_generation
                    {
                        return LoopFlow::Continue;
                    }
                    match query_res {
                        Ok(Ok(Some(turn_view))) => {
                            let rev = turn_view.revision;
                            self.emit_envelope(
                                Some(save_id),
                                Some(request_id),
                                gen_for_query,
                                Some(rev),
                                UiEvent::TurnCommitted {
                                    turn_view: Box::new(turn_view),
                                },
                            );
                        }
                        Ok(Ok(None)) => {
                            self.emit_envelope(
                                Some(save_id),
                                Some(request_id),
                                gen_for_query,
                                None,
                                UiEvent::CommandRejected {
                                    reason: "Không tìm thấy kết quả lượt yêu cầu.".to_string(),
                                },
                            );
                        }
                        Ok(Err(err)) => {
                            self.emit_envelope(
                                Some(save_id),
                                Some(request_id),
                                gen_for_query,
                                None,
                                UiEvent::CommandRejected {
                                    reason: err.message,
                                },
                            );
                        }
                        Err(_) => {
                            self.emit_envelope(
                                Some(save_id),
                                Some(request_id),
                                gen_for_query,
                                None,
                                UiEvent::CommandRejected {
                                    reason: "Tác vụ truy vấn kết quả lượt bị gián đoạn.".to_string(),
                                },
                            );
                        }
                    }
                    return LoopFlow::Continue;
                }
            }
        }
    }
}

async fn run_engine_loop(
    mut cmd_rx: tokio_mpsc::Receiver<UiCommand>,
    mut ctrl_rx: tokio_mpsc::UnboundedReceiver<ControlSignal>,
    evt_tx: mpsc::Sender<EngineEnvelope>,
    waker: Arc<dyn UiWaker>,
    backend: Arc<dyn CoordinatorBackend>,
    mut cmd_gate: Option<tokio::sync::watch::Receiver<bool>>,
) {
    let sequence = Arc::new(AtomicU64::new(0));
    let mut current_generation: u64 = 1;
    let mut active_turn: Option<ActiveTurnState> = None;
    let mut active_draft_gen: Option<ActiveDraftGenState> = None;
    let mut active_draft_confirm: Option<ActiveDraftConfirmState> = None;
    let mut pending_cancels: VecDeque<(SaveId, RequestId)> = VecDeque::new();
    let mut request_origins: VecDeque<(RequestId, u64)> = VecDeque::new();

    let mut ctx = LoopCtx {
        ctrl_rx: &mut ctrl_rx,
        evt_tx: &evt_tx,
        waker: &waker,
        backend: &backend,
        sequence: &sequence,
        current_generation: &mut current_generation,
        active_turn: &mut active_turn,
        active_draft_gen: &mut active_draft_gen,
        active_draft_confirm: &mut active_draft_confirm,
        pending_cancels: &mut pending_cancels,
        request_origins: &mut request_origins,
    };

    loop {
        let commands_enabled = cmd_gate.as_ref().is_none_or(|gate| *gate.borrow());

        tokio::select! {
            biased;

            maybe_ctrl = ctx.ctrl_rx.recv() => {
                match maybe_ctrl {
                    Some(ControlSignal::Shutdown) | None => {
                        ctx.shutdown_active_turn().await;
                        break;
                    }
                    Some(ControlSignal::CancelTurn { save_id, request_id }) => {
                        ctx.handle_cancel_signal(save_id, request_id);
                    }
                }
            }

            done_res = async {
                match ctx.active_turn.as_mut() {
                    Some(active) => (&mut active.done_rx).await,
                    None => std::future::pending().await,
                }
            }, if ctx.active_turn.is_some() => {
                let active = ctx.active_turn.take().expect("guarded by active_turn.is_some()");
                ctx.emit_turn_outcome(active, done_res);
            }

            draft_res = async {
                match ctx.active_draft_gen.as_mut() {
                    Some(active) => (&mut active.done_rx).await,
                    None => std::future::pending().await,
                }
            }, if ctx.active_draft_gen.is_some() => {
                let active = ctx.active_draft_gen.take().expect("guarded by active_draft_gen.is_some()");
                if !active.cancel.is_cancelled() {
                    match draft_res {
                        Ok(Ok((draft, preview))) => {
                            ctx.emit_envelope(
                                None,
                                Some(active.request_id),
                                active.generation,
                                None,
                                UiEvent::WorldDraftPreviewReady {
                                    draft: Box::new(draft),
                                    preview: Box::new(preview),
                                },
                            );
                        }
                        Ok(Err(error)) => {
                            ctx.emit_envelope(
                                None,
                                Some(active.request_id),
                                active.generation,
                                None,
                                UiEvent::WorldDraftFailed { error },
                            );
                        }
                        Err(_) => {
                            ctx.emit_envelope(
                                None,
                                Some(active.request_id),
                                active.generation,
                                None,
                                UiEvent::WorldDraftFailed {
                                    error: UserFacingError::engine(
                                        "Tác vụ tạo bản nháp thế giới bị gián đoạn.",
                                    ),
                                },
                            );
                        }
                    }
                }
            }

            confirm_res = async {
                match ctx.active_draft_confirm.as_mut() {
                    Some(active) => (&mut active.done_rx).await,
                    None => std::future::pending().await,
                }
            }, if ctx.active_draft_confirm.is_some() => {
                let active = ctx.active_draft_confirm.take().expect("guarded by active_draft_confirm.is_some()");
                match confirm_res {
                    Ok(Ok(save_vm)) => {
                        let save_id = save_vm.save_id.clone();
                        let rev = save_vm.revision;
                        ctx.emit_envelope(
                            Some(save_id),
                            None,
                            active.generation,
                            Some(rev),
                            UiEvent::WorldSaveCreated(Box::new(save_vm)),
                        );
                    }
                    Ok(Err(error)) => {
                        ctx.emit_envelope(
                            None,
                            None,
                            active.generation,
                            None,
                            UiEvent::WorldDraftFailed { error },
                        );
                    }
                    Err(_) => {
                        ctx.emit_envelope(
                            None,
                            None,
                            active.generation,
                            None,
                            UiEvent::WorldDraftFailed {
                                error: UserFacingError::storage(
                                    "Tác vụ khởi tạo bản lưu thế giới bị gián đoạn.",
                                ),
                            },
                        );
                    }
                }
            }

            gate_res = async {
                match &mut cmd_gate {
                    Some(gate) => gate.changed().await,
                    None => std::future::pending().await,
                }
            }, if cmd_gate.is_some() => {
                if gate_res.is_err() {
                    cmd_gate = None;
                }
            }

            maybe_cmd = cmd_rx.recv(), if commands_enabled => {
                match maybe_cmd {
                    None => break,
                    Some(UiCommand::LoadSave { save_id, target_generation }) => {
                        if ctx.run_load_save(save_id, target_generation).await == LoopFlow::Shutdown {
                            break;
                        }
                    }
                    Some(UiCommand::GetTurnResult { save_id, request_id }) => {
                        if ctx.run_get_turn_result(save_id, request_id).await == LoopFlow::Shutdown {
                            break;
                        }
                    }
                    Some(UiCommand::SubmitAction {
                        save_id,
                        request_id,
                        expected_base_revision,
                        text_original,
                        segments,
                    }) => {
                        if take_pending_cancel(ctx.pending_cancels, &save_id, &request_id) {
                            ctx.emit_envelope(
                                Some(save_id),
                                Some(request_id),
                                *ctx.current_generation,
                                None,
                                UiEvent::TurnCancelled,
                            );
                            continue;
                        }

                        // Ghi thế hệ khởi sinh trước khi bất kỳ `LoadSave` nào chen vào.
                        record_request_origin(
                            ctx.request_origins,
                            &request_id,
                            *ctx.current_generation,
                        );

                        if ctx.active_turn.is_some() {
                            ctx.emit_envelope(
                                Some(save_id),
                                Some(request_id),
                                *ctx.current_generation,
                                None,
                                UiEvent::CommandRejected {
                                    reason: "Đang có lượt khác đang xử lý.".to_string(),
                                },
                            );
                            continue;
                        }

                        if text_original.trim().is_empty() {
                            ctx.emit_envelope(
                                Some(save_id),
                                Some(request_id),
                                *ctx.current_generation,
                                None,
                                UiEvent::TurnFailed {
                                    error: UserFacingError {
                                        code: "EMPTY_INPUT".to_string(),
                                        message: "Nội dung hành động không được để trống.".to_string(),
                                        recoverable: true,
                                    },
                                    recoverable_input: text_original,
                                },
                            );
                            continue;
                        }

                        let gen_now = *ctx.current_generation;
                        let request_kind = classify_m0_request_kind(&segments);
                        let input_fingerprint = deterministic_input_fingerprint(
                            &save_id,
                            &request_id,
                            request_kind,
                            expected_base_revision,
                            &text_original,
                            &segments,
                        );
                        let accepted = AcceptedRequest {
                            request_id: request_id.clone(),
                            save_id: save_id.clone(),
                            request_kind,
                            expected_base_revision,
                            input_fingerprint,
                            attempt_generation: gen_now,
                        };
                        ctx.emit_envelope(
                            Some(save_id.clone()),
                            Some(request_id.clone()),
                            gen_now,
                            Some(expected_base_revision),
                            UiEvent::RequestAccepted(accepted),
                        );

                        let cancel = CancellationToken::new();
                        let (done_tx, done_rx) = oneshot::channel();
                        let (approval_tx, approval_rx) = tokio_mpsc::channel(1);
                        let progress = ProgressEmitter {
                            evt_tx: ctx.evt_tx.clone(),
                            waker: Arc::clone(ctx.waker),
                            sequence: Arc::clone(ctx.sequence),
                            save_id: save_id.clone(),
                            request_id: request_id.clone(),
                            generation: gen_now,
                        };
                        let turn_ctx = TurnExecutionContext {
                            save_id: save_id.clone(),
                            request_id: request_id.clone(),
                            expected_base_revision,
                            text_original,
                            segments,
                            request_kind,
                            plan_approval: Some(PlanApprovalReceiver::new(
                                approval_rx,
                                progress.clone(),
                            )),
                        };
                        let backend_clone = Arc::clone(ctx.backend);
                        let cancel_child = cancel.clone();
                        tokio::spawn(async move {
                            let outcome = backend_clone
                                .execute_turn(turn_ctx, progress, cancel_child)
                                .await;
                            let _ = done_tx.send(outcome);
                        });

                        *ctx.active_turn = Some(ActiveTurnState {
                            save_id,
                            request_id,
                            expected_base_revision,
                            generation: gen_now,
                            cancel,
                            done_rx,
                            approval_tx: Some(approval_tx),
                        });
                    }
                    Some(UiCommand::ApprovePlan {
                        save_id,
                        request_id,
                        expected_base_revision,
                        generation,
                        approved_plan_hash,
                    }) => {
                        let identity = crate::domain::plan_approval_gate::ApprovalIdentity {
                            save_id: save_id.clone(),
                            request_id: request_id.clone(),
                            expected_base_revision,
                            generation,
                        };
                        let command = crate::domain::plan_approval_gate::ApprovalCommand::Approve {
                            identity,
                            approved_plan_hash,
                        };
                        ctx.route_plan_approval(save_id, request_id, generation, command)
                            .await;
                    }
                    Some(UiCommand::RejectOrEditPlan {
                        save_id,
                        request_id,
                        generation,
                        edited_plan_json,
                    }) => {
                        let base_revision = ctx
                            .active_turn
                            .as_ref()
                            .filter(|a| a.save_id == save_id && a.request_id == request_id)
                            .map(|a| a.expected_base_revision)
                            .unwrap_or(Revision::new(0));
                        let identity = crate::domain::plan_approval_gate::ApprovalIdentity {
                            save_id: save_id.clone(),
                            request_id: request_id.clone(),
                            expected_base_revision: base_revision,
                            generation,
                        };
                        let command =
                            crate::domain::plan_approval_gate::ApprovalCommand::RejectOrEdit {
                                identity,
                                edited_plan_json,
                            };
                        ctx.route_plan_approval(save_id, request_id, generation, command)
                            .await;
                    }
                    Some(UiCommand::GenerateWorldDraft {
                        request_id,
                        request,
                    }) => {
                        if let Some(prev) = ctx.active_draft_gen.take() {
                            prev.cancel.cancel();
                        }
                        let gen_now = *ctx.current_generation;
                        let cancel = CancellationToken::new();
                        let (done_tx, done_rx) = oneshot::channel();
                        let backend_clone = Arc::clone(ctx.backend);
                        let cancel_child = cancel.clone();
                        tokio::spawn(async move {
                            let res = backend_clone
                                .generate_world_draft(*request, cancel_child)
                                .await;
                            let _ = done_tx.send(res);
                        });
                        *ctx.active_draft_gen = Some(ActiveDraftGenState {
                            request_id,
                            generation: gen_now,
                            cancel,
                            done_rx,
                        });
                    }
                    Some(UiCommand::CancelWorldDraft { request_id }) => {
                        if let Some(active) = ctx.active_draft_gen.as_ref()
                            && (request_id.is_none()
                                || Some(&active.request_id) == request_id.as_ref())
                            && let Some(cancelled) = ctx.active_draft_gen.take()
                        {
                            cancelled.cancel.cancel();
                        }
                    }
                    Some(UiCommand::ConfirmWorldDraft {
                        save_id,
                        operation_id,
                        draft,
                    }) => {
                        let gen_now = *ctx.current_generation;
                        if ctx.active_draft_confirm.is_some() {
                            ctx.emit_envelope(
                                Some(save_id),
                                None,
                                gen_now,
                                None,
                                UiEvent::WorldDraftFailed {
                                    error: UserFacingError::engine(
                                        "Đang xử lý khởi tạo thế giới trước đó.",
                                    ),
                                },
                            );
                            continue;
                        }
                        let (done_tx, done_rx) = oneshot::channel();
                        let backend_clone = Arc::clone(ctx.backend);
                        tokio::spawn(async move {
                            let res = backend_clone
                                .confirm_world_draft(save_id, operation_id, *draft)
                                .await;
                            let _ = done_tx.send(res);
                        });
                        *ctx.active_draft_confirm = Some(ActiveDraftConfirmState {
                            generation: gen_now,
                            done_rx,
                        });
                    }
                    Some(UiCommand::ExportWorldMarkdown { save_id, dest_dir }) => {
                        let gen_now = *ctx.current_generation;
                        let backend_clone = Arc::clone(ctx.backend);
                        let evt_tx = ctx.evt_tx.clone();
                        let waker = Arc::clone(ctx.waker);
                        let sequence = Arc::clone(ctx.sequence);
                        let save_for_task = save_id.clone();
                        tokio::spawn(async move {
                            let res = backend_clone
                                .export_world_markdown(save_for_task, dest_dir)
                                .await;
                            let event = match res {
                                Ok(view) => UiEvent::WorldMarkdownExported(Box::new(view)),
                                Err(error) => UiEvent::LoreTransferFailed { error },
                            };
                            let seq = sequence.fetch_add(1, Ordering::Relaxed) + 1;
                            let _ = evt_tx.send(EngineEnvelope {
                                save_id: Some(save_id),
                                request_id: None,
                                generation: gen_now,
                                sequence: seq,
                                revision: None,
                                event,
                            });
                            waker.wake();
                        });
                    }
                    Some(UiCommand::PreviewLoreImport { save_id, source_dir }) => {
                        let gen_now = *ctx.current_generation;
                        let backend_clone = Arc::clone(ctx.backend);
                        let evt_tx = ctx.evt_tx.clone();
                        let waker = Arc::clone(ctx.waker);
                        let sequence = Arc::clone(ctx.sequence);
                        let save_for_task = save_id.clone();
                        tokio::spawn(async move {
                            let res = backend_clone
                                .preview_lore_import(save_for_task, source_dir)
                                .await;
                            let event = match res {
                                Ok(view) => UiEvent::LoreImportPreviewReady(Box::new(view)),
                                Err(error) => UiEvent::LoreTransferFailed { error },
                            };
                            let seq = sequence.fetch_add(1, Ordering::Relaxed) + 1;
                            let _ = evt_tx.send(EngineEnvelope {
                                save_id: Some(save_id),
                                request_id: None,
                                generation: gen_now,
                                sequence: seq,
                                revision: None,
                                event,
                            });
                            waker.wake();
                        });
                    }
                    Some(UiCommand::ConfirmLoreImport { save_id, source_dir }) => {
                        let gen_now = *ctx.current_generation;
                        let backend_clone = Arc::clone(ctx.backend);
                        let evt_tx = ctx.evt_tx.clone();
                        let waker = Arc::clone(ctx.waker);
                        let sequence = Arc::clone(ctx.sequence);
                        let save_for_task = save_id.clone();
                        tokio::spawn(async move {
                            let res = backend_clone
                                .confirm_lore_import(save_for_task, source_dir)
                                .await;
                            let event = match res {
                                Ok(view) => UiEvent::LoreImported(Box::new(view)),
                                Err(error) => UiEvent::LoreTransferFailed { error },
                            };
                            let seq = sequence.fetch_add(1, Ordering::Relaxed) + 1;
                            let _ = evt_tx.send(EngineEnvelope {
                                save_id: Some(save_id),
                                request_id: None,
                                generation: gen_now,
                                sequence: seq,
                                revision: None,
                                event,
                            });
                            waker.wake();
                        });
                    }
                    Some(UiCommand::ExportArchive {
                        save_id,
                        dest_zip,
                        include_user_notes,
                    }) => {
                        let gen_now = *ctx.current_generation;
                        let backend_clone = Arc::clone(ctx.backend);
                        let evt_tx = ctx.evt_tx.clone();
                        let waker = Arc::clone(ctx.waker);
                        let sequence = Arc::clone(ctx.sequence);
                        let save_for_event = save_id.clone();
                        tokio::spawn(async move {
                            let event = match backend_clone
                                .export_archive(save_id, dest_zip, include_user_notes)
                                .await
                            {
                                Ok(view) => UiEvent::ArchiveExported(Box::new(view)),
                                Err(error) => UiEvent::ArchiveTransferFailed { error },
                            };
                            let seq = sequence.fetch_add(1, Ordering::Relaxed) + 1;
                            let _ = evt_tx.send(EngineEnvelope {
                                save_id: Some(save_for_event),
                                request_id: None,
                                generation: gen_now,
                                sequence: seq,
                                revision: None,
                                event,
                            });
                            waker.wake();
                        });
                    }
                    Some(UiCommand::ImportArchive {
                        source_zip,
                        dest_save_id,
                    }) => {
                        let gen_now = *ctx.current_generation;
                        let backend_clone = Arc::clone(ctx.backend);
                        let evt_tx = ctx.evt_tx.clone();
                        let waker = Arc::clone(ctx.waker);
                        let sequence = Arc::clone(ctx.sequence);
                        tokio::spawn(async move {
                            let event = match backend_clone
                                .import_archive(source_zip, dest_save_id)
                                .await
                            {
                                Ok(view) => UiEvent::ArchiveImported(Box::new(view)),
                                Err(error) => UiEvent::ArchiveTransferFailed { error },
                            };
                            let seq = sequence.fetch_add(1, Ordering::Relaxed) + 1;
                            let _ = evt_tx.send(EngineEnvelope {
                                save_id: None,
                                request_id: None,
                                generation: gen_now,
                                sequence: seq,
                                revision: None,
                                event,
                            });
                            waker.wake();
                        });
                    }
                    Some(UiCommand::ProbeAiProvider { profile, api_key }) => {
                        let gen_now = *ctx.current_generation;
                        let backend_clone = Arc::clone(ctx.backend);
                        let evt_tx = ctx.evt_tx.clone();
                        let waker = Arc::clone(ctx.waker);
                        let sequence = Arc::clone(ctx.sequence);
                        tokio::spawn(async move {
                            let event = match backend_clone
                                .probe_ai_provider(*profile, api_key)
                                .await
                            {
                                Ok(view) => UiEvent::AiProviderProbeFinished(view),
                                Err(error) => UiEvent::AiProviderProbeFinished(
                                    crate::engine::view_models::AiProbeResultView {
                                        provider_id: String::new(),
                                        reachable: false,
                                        model_count: 0,
                                        default_model_found: false,
                                        message: error.message,
                                    },
                                ),
                            };
                            let seq = sequence.fetch_add(1, Ordering::Relaxed) + 1;
                            let _ = evt_tx.send(EngineEnvelope {
                                save_id: None,
                                request_id: None,
                                generation: gen_now,
                                sequence: seq,
                                revision: None,
                                event,
                            });
                            waker.wake();
                        });
                    }
                    Some(UiCommand::ListSaves) => {
                        let gen_now = *ctx.current_generation;
                        let backend_clone = Arc::clone(ctx.backend);
                        let evt_tx = ctx.evt_tx.clone();
                        let waker = Arc::clone(ctx.waker);
                        let sequence = Arc::clone(ctx.sequence);
                        tokio::spawn(async move {
                            let event = match backend_clone.list_saves().await {
                                Ok(list) => UiEvent::SaveListLoaded(list),
                                Err(error) => UiEvent::SaveManagementFailed { error },
                            };
                            let seq = sequence.fetch_add(1, Ordering::Relaxed) + 1;
                            let _ = evt_tx.send(EngineEnvelope {
                                save_id: None,
                                request_id: None,
                                generation: gen_now,
                                sequence: seq,
                                revision: None,
                                event,
                            });
                            waker.wake();
                        });
                    }
                    Some(UiCommand::RenameSave { save_id, new_title }) => {
                        let gen_now = *ctx.current_generation;
                        let backend_clone = Arc::clone(ctx.backend);
                        let evt_tx = ctx.evt_tx.clone();
                        let waker = Arc::clone(ctx.waker);
                        let sequence = Arc::clone(ctx.sequence);
                        let save_for_task = save_id.clone();
                        let title_for_event = new_title.clone();
                        tokio::spawn(async move {
                            let event = match backend_clone
                                .rename_save(save_for_task, new_title)
                                .await
                            {
                                Ok(()) => UiEvent::SaveRenamed {
                                    save_id,
                                    title: title_for_event,
                                },
                                Err(error) => UiEvent::SaveManagementFailed { error },
                            };
                            let seq = sequence.fetch_add(1, Ordering::Relaxed) + 1;
                            let _ = evt_tx.send(EngineEnvelope {
                                save_id: None,
                                request_id: None,
                                generation: gen_now,
                                sequence: seq,
                                revision: None,
                                event,
                            });
                            waker.wake();
                        });
                    }
                    Some(UiCommand::SpendAttributePoint {
                        save_id,
                        kind,
                        amount,
                    }) => {
                        let gen_now = *ctx.current_generation;
                        let backend_clone = Arc::clone(ctx.backend);
                        let evt_tx = ctx.evt_tx.clone();
                        let waker = Arc::clone(ctx.waker);
                        let sequence = Arc::clone(ctx.sequence);
                        let save_for_task = save_id.clone();
                        tokio::spawn(async move {
                            let event = match backend_clone
                                .spend_attribute_point(save_for_task, kind, amount)
                                .await
                            {
                                Ok(revision) => UiEvent::AttributePointSpent {
                                    revision,
                                    kind,
                                    amount,
                                },
                                Err(error) => UiEvent::SaveManagementFailed { error },
                            };
                            let seq = sequence.fetch_add(1, Ordering::Relaxed) + 1;
                            let _ = evt_tx.send(EngineEnvelope {
                                save_id: None,
                                request_id: None,
                                generation: gen_now,
                                sequence: seq,
                                revision: None,
                                event,
                            });
                            waker.wake();
                        });
                    }
                    Some(UiCommand::RewindLastTurn {
                        save_id,
                        operation_id,
                        new_rng_branch,
                    }) => {
                        let gen_now = *ctx.current_generation;
                        let backend_clone = Arc::clone(ctx.backend);
                        let evt_tx = ctx.evt_tx.clone();
                        let waker = Arc::clone(ctx.waker);
                        let sequence = Arc::clone(ctx.sequence);
                        let save_for_task = save_id.clone();
                        tokio::spawn(async move {
                            let event = match backend_clone
                                .rewind_last_turn(save_for_task, operation_id, new_rng_branch)
                                .await
                            {
                                Ok(view) => UiEvent::TurnRewound(Box::new(view)),
                                Err(error) => UiEvent::SaveManagementFailed { error },
                            };
                            let seq = sequence.fetch_add(1, Ordering::Relaxed) + 1;
                            let _ = evt_tx.send(EngineEnvelope {
                                save_id: Some(save_id),
                                request_id: None,
                                generation: gen_now,
                                sequence: seq,
                                revision: None,
                                event,
                            });
                            waker.wake();
                        });
                    }
                    Some(UiCommand::BranchFromTurn {
                        save_id,
                        operation_id,
                        target_revision,
                        new_title,
                    }) => {
                        let gen_now = *ctx.current_generation;
                        let backend_clone = Arc::clone(ctx.backend);
                        let evt_tx = ctx.evt_tx.clone();
                        let waker = Arc::clone(ctx.waker);
                        let sequence = Arc::clone(ctx.sequence);
                        let save_for_task = save_id.clone();
                        tokio::spawn(async move {
                            let event = match backend_clone
                                .branch_from_turn(
                                    save_for_task,
                                    operation_id,
                                    target_revision,
                                    new_title,
                                )
                                .await
                            {
                                Ok(view) => UiEvent::BranchCreated(Box::new(view)),
                                Err(error) => UiEvent::SaveManagementFailed { error },
                            };
                            let seq = sequence.fetch_add(1, Ordering::Relaxed) + 1;
                            let _ = evt_tx.send(EngineEnvelope {
                                save_id: Some(save_id),
                                request_id: None,
                                generation: gen_now,
                                sequence: seq,
                                revision: None,
                                event,
                            });
                            waker.wake();
                        });
                    }
                    Some(UiCommand::CloneSave {
                        save_id,
                        operation_id,
                        new_title,
                    }) => {
                        let gen_now = *ctx.current_generation;
                        let backend_clone = Arc::clone(ctx.backend);
                        let evt_tx = ctx.evt_tx.clone();
                        let waker = Arc::clone(ctx.waker);
                        let sequence = Arc::clone(ctx.sequence);
                        let save_for_task = save_id.clone();
                        tokio::spawn(async move {
                            let event = match backend_clone
                                .clone_save(save_for_task, operation_id, new_title)
                                .await
                            {
                                Ok((save, created)) => UiEvent::SaveCloned {
                                    save: Box::new(save),
                                    created,
                                },
                                Err(error) => UiEvent::SaveManagementFailed { error },
                            };
                            let seq = sequence.fetch_add(1, Ordering::Relaxed) + 1;
                            let _ = evt_tx.send(EngineEnvelope {
                                save_id: Some(save_id),
                                request_id: None,
                                generation: gen_now,
                                sequence: seq,
                                revision: None,
                                event,
                            });
                            waker.wake();
                        });
                    }
                    Some(UiCommand::FetchTranscriptPage {
                        save_id,
                        before_turn_id,
                        limit,
                    }) => {
                        let gen_now = *ctx.current_generation;
                        let backend_clone = Arc::clone(ctx.backend);
                        let evt_tx = ctx.evt_tx.clone();
                        let waker = Arc::clone(ctx.waker);
                        let sequence = Arc::clone(ctx.sequence);
                        let save_for_task = save_id.clone();
                        tokio::spawn(async move {
                            let event = match backend_clone
                                .fetch_transcript_page(save_for_task, before_turn_id, limit)
                                .await
                            {
                                Ok((turns, has_more)) => {
                                    UiEvent::TranscriptPageLoaded { turns, has_more }
                                }
                                Err(error) => UiEvent::SaveManagementFailed { error },
                            };
                            let seq = sequence.fetch_add(1, Ordering::Relaxed) + 1;
                            let _ = evt_tx.send(EngineEnvelope {
                                save_id: Some(save_id),
                                request_id: None,
                                generation: gen_now,
                                sequence: seq,
                                revision: None,
                                event,
                            });
                            waker.wake();
                        });
                    }
                    Some(UiCommand::SearchTranscript {
                        save_id,
                        query,
                        offset,
                        page_size,
                    }) => {
                        let gen_now = *ctx.current_generation;
                        let backend_clone = Arc::clone(ctx.backend);
                        let evt_tx = ctx.evt_tx.clone();
                        let waker = Arc::clone(ctx.waker);
                        let sequence = Arc::clone(ctx.sequence);
                        let save_for_task = save_id.clone();
                        tokio::spawn(async move {
                            let event = match backend_clone
                                .search_transcript(save_for_task, query, offset, page_size)
                                .await
                            {
                                Ok(view) => UiEvent::TranscriptSearchLoaded(Box::new(view)),
                                Err(error) => UiEvent::SaveManagementFailed { error },
                            };
                            let seq = sequence.fetch_add(1, Ordering::Relaxed) + 1;
                            let _ = evt_tx.send(EngineEnvelope {
                                save_id: Some(save_id),
                                request_id: None,
                                generation: gen_now,
                                sequence: seq,
                                revision: None,
                                event,
                            });
                            waker.wake();
                        });
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use super::*;
    use crate::engine::waker::NoopUiWaker;

    struct CountingWaker {
        count: AtomicUsize,
    }

    impl CountingWaker {
        fn new() -> Self {
            Self {
                count: AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.count.load(Ordering::SeqCst)
        }
    }

    impl UiWaker for CountingWaker {
        fn wake(&self) {
            self.count.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct BlockingLoadBackend {
        gate: Arc<tokio::sync::Notify>,
        entered_tx: Mutex<Option<mpsc::Sender<()>>>,
    }

    impl CoordinatorBackend for BlockingLoadBackend {
        fn load_save(
            &self,
            save_id: SaveId,
        ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
            Box::pin(async move {
                if let Ok(mut guard) = self.entered_tx.lock()
                    && let Some(tx) = guard.take()
                {
                    let _ = tx.send(());
                }
                self.gate.notified().await;
                Ok(SaveViewModel {
                    save_id,
                    title: "blocked".to_string(),
                    revision: Revision::INITIAL,
                    player_name: "Lâm Phong".to_string(),
                    realm_label: "Luyện Khí".to_string(),
                    location_name: "Ngoại Môn".to_string(),
                    hp: 100,
                    max_hp: 100,
                    qi: 50,
                    max_qi: 50,
                    stamina: 100,
                    max_stamina: 100,
                    recent_turns: Vec::new(),
                    opening_scene: None,
                })
            })
        }

        fn execute_turn(
            &self,
            _ctx: TurnExecutionContext,
            _progress: ProgressEmitter,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, TurnBackendOutcome> {
            Box::pin(async { TurnBackendOutcome::Cancelled })
        }

        fn get_turn_result(
            &self,
            _save_id: SaveId,
            _request_id: RequestId,
        ) -> BoxFuture<'_, Result<Option<TurnView>, UserFacingError>> {
            Box::pin(async { Ok(None) })
        }

        fn generate_world_draft(
            &self,
            _request: WorldDraftRequest,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<(WorldDraft, WorldDraftPreview), UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn confirm_world_draft(
            &self,
            _save_id: SaveId,
            _operation_id: uuid::Uuid,
            _draft: WorldDraft,
        ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn export_world_markdown(
            &self,
            _save_id: SaveId,
            _dest_dir: std::path::PathBuf,
        ) -> BoxFuture<'_, Result<crate::engine::view_models::ExportResultView, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn preview_lore_import(
            &self,
            _save_id: SaveId,
            _source_dir: std::path::PathBuf,
        ) -> BoxFuture<'_, Result<crate::engine::view_models::LoreImportPreviewView, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn confirm_lore_import(
            &self,
            _save_id: SaveId,
            _source_dir: std::path::PathBuf,
        ) -> BoxFuture<'_, Result<crate::engine::view_models::LoreImportResultView, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn list_saves(
            &self,
        ) -> BoxFuture<'_, Result<Vec<crate::engine::view_models::SaveSummaryView>, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn rename_save(
            &self,
            _save_id: SaveId,
            _new_title: String,
        ) -> BoxFuture<'_, Result<(), UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn rewind_last_turn(
            &self,
            _save_id: SaveId,
            _operation_id: uuid::Uuid,
            _new_rng_branch: bool,
        ) -> BoxFuture<'_, Result<crate::engine::view_models::TurnRewoundView, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn branch_from_turn(
            &self,
            _save_id: SaveId,
            _operation_id: uuid::Uuid,
            _target_revision: Revision,
            _new_title: String,
        ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn clone_save(
            &self,
            _save_id: SaveId,
            _operation_id: uuid::Uuid,
            _new_title: String,
        ) -> BoxFuture<'_, Result<(SaveViewModel, bool), UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn fetch_transcript_page(
            &self,
            _save_id: SaveId,
            _before_turn_id: Option<i64>,
            _limit: usize,
        ) -> BoxFuture<'_, Result<(Vec<TurnView>, bool), UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn search_transcript(
            &self,
            _save_id: SaveId,
            _query: String,
            _offset: u32,
            _page_size: u32,
        ) -> BoxFuture<'_, Result<TranscriptSearchView, UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn export_archive(
            &self,
            _save_id: SaveId,
            _dest_zip: std::path::PathBuf,
            _include_user_notes: bool,
        ) -> BoxFuture<
            '_,
            Result<crate::engine::view_models::ArchiveExportResultView, UserFacingError>,
        > {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn import_archive(
            &self,
            _source_zip: std::path::PathBuf,
            _dest_save_id: SaveId,
        ) -> BoxFuture<
            '_,
            Result<crate::engine::view_models::ArchiveImportResultView, UserFacingError>,
        > {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }
    }

    #[test]
    fn bounded_channel_returns_queue_full_at_cap_32() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let (entered_tx, entered_rx) = mpsc::channel();
        let backend = Arc::new(BlockingLoadBackend {
            gate: Arc::clone(&gate),
            entered_tx: Mutex::new(Some(entered_tx)),
        });
        let waker = Arc::new(CountingWaker::new());
        let (mut coord, _evt_rx) = EngineCoordinator::spawn(waker, backend);

        let save_id = SaveId::new("save_demo_001").unwrap();
        // Command #0 pauses the coordinator inside BlockingLoadBackend::load_save
        coord
            .try_send_command(UiCommand::LoadSave {
                save_id: save_id.clone(),
                target_generation: 1,
            })
            .unwrap();
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("coordinator must enter load_save");

        // Now fill the 32-slot bounded queue completely.
        for i in 0..UI_COMMAND_CHANNEL_CAPACITY {
            let req_id = RequestId::new(format!("req_fill_{i}")).unwrap();
            coord
                .try_send_command(UiCommand::GetTurnResult {
                    save_id: save_id.clone(),
                    request_id: req_id,
                })
                .expect("slots 1..=32 must succeed");
        }

        // The 33rd command must fail immediately with QueueFull without blocking.
        let overflow_err = coord
            .try_send_command(UiCommand::GetTurnResult {
                save_id,
                request_id: RequestId::new("req_overflow").unwrap(),
            })
            .unwrap_err();
        assert_eq!(overflow_err, CoordinatorSendError::QueueFull);

        gate.notify_waiters();
        coord.shutdown();
    }

    #[test]
    fn control_signal_preempts_full_command_queue_via_biased_select() {
        let (gate_tx, gate_rx) = tokio::sync::watch::channel(true);
        let backend = Arc::new(MockCoordinatorBackend::new(Duration::from_secs(10)));
        let waker = Arc::new(CountingWaker::new());
        let (mut coord, evt_rx) = EngineCoordinator::spawn_with_command_gate(
            Arc::clone(&waker) as Arc<dyn UiWaker>,
            backend,
            gate_rx,
        );

        let save_id = SaveId::new("save_demo_001").unwrap();
        let req_id = RequestId::new("req_slow_preempt").unwrap();
        coord
            .try_send_command(UiCommand::SubmitAction {
                save_id: save_id.clone(),
                request_id: req_id.clone(),
                expected_base_revision: Revision::INITIAL,
                text_original: "Bước ra ngoài sân".to_string(),
                segments: vec![],
            })
            .unwrap();

        // Wait until the slow turn is accepted and running.
        loop {
            let env = evt_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("must receive RequestAccepted");
            if matches!(env.event, UiEvent::RequestAccepted(_)) {
                break;
            }
        }

        // Pause command reception so all 32 slots remain pending in cmd_rx.
        gate_tx.send(false).unwrap();
        for i in 0..UI_COMMAND_CHANNEL_CAPACITY {
            coord
                .try_send_command(UiCommand::GetTurnResult {
                    save_id: save_id.clone(),
                    request_id: RequestId::new(format!("queued_{i}")).unwrap(),
                })
                .expect("queue capacity 32 must accept");
        }
        assert_eq!(
            coord
                .try_send_command(UiCommand::GetTurnResult {
                    save_id: save_id.clone(),
                    request_id: RequestId::new("queued_overflow").unwrap(),
                })
                .unwrap_err(),
            CoordinatorSendError::QueueFull
        );

        let cancel_started = Instant::now();
        coord
            .send_control(ControlSignal::CancelTurn {
                save_id,
                request_id: req_id,
            })
            .unwrap();

        let mut saw_cancelled = false;
        while cancel_started.elapsed() < Duration::from_secs(2) {
            match evt_rx.recv_timeout(Duration::from_millis(250)) {
                Ok(env) => match env.event {
                    UiEvent::TurnCancelled => {
                        saw_cancelled = true;
                        break;
                    }
                    UiEvent::TurnCommitted { .. } => {
                        panic!("slow cancelled turn must never commit");
                    }
                    _ => {}
                },
                Err(_) => break,
            }
        }
        assert!(
            saw_cancelled,
            "ControlSignal must preempt full command queue"
        );
        assert!(
            cancel_started.elapsed() < Duration::from_millis(250),
            "cancellation took too long: {:?}",
            cancel_started.elapsed()
        );

        coord.shutdown();
    }

    #[test]
    fn slow_task_cancel_emits_turn_cancelled_and_wakes_ui() {
        let backend = Arc::new(MockCoordinatorBackend::new(Duration::from_secs(10)));
        let waker = Arc::new(CountingWaker::new());
        let (mut coord, evt_rx) =
            EngineCoordinator::spawn(Arc::clone(&waker) as Arc<dyn UiWaker>, backend);

        let save_id = SaveId::new("save_demo_001").unwrap();
        let req_id = RequestId::new("req_cancel_1").unwrap();
        coord
            .try_send_command(UiCommand::SubmitAction {
                save_id: save_id.clone(),
                request_id: req_id.clone(),
                expected_base_revision: Revision::INITIAL,
                text_original: "Quan sát sân ngoại môn".to_string(),
                segments: vec![],
            })
            .unwrap();

        loop {
            let env = evt_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            if matches!(env.event, UiEvent::RequestAccepted(_)) {
                break;
            }
        }

        let started = Instant::now();
        coord
            .send_control(ControlSignal::CancelTurn {
                save_id,
                request_id: req_id,
            })
            .unwrap();

        let mut cancelled = false;
        while started.elapsed() < Duration::from_secs(2) {
            let env = evt_rx.recv_timeout(Duration::from_millis(250)).unwrap();
            match env.event {
                UiEvent::TurnCancelled => {
                    cancelled = true;
                    break;
                }
                UiEvent::TurnCommitted { .. } => panic!("cancelled turn cannot commit"),
                _ => {}
            }
        }

        assert!(cancelled);
        assert!(started.elapsed() < Duration::from_millis(250));
        coord.shutdown();
        assert!(waker.calls() >= 2);
    }

    #[test]
    fn generation_filter_discards_stale_envelopes_on_save_switch() {
        let backend = Arc::new(MockCoordinatorBackend::new(Duration::from_millis(200)));
        let waker = Arc::new(CountingWaker::new());
        let (mut coord, evt_rx) = EngineCoordinator::spawn(waker, backend);

        let save_a = SaveId::new("save_a").unwrap();
        let save_b = SaveId::new("save_b").unwrap();
        let req_a = RequestId::new("req_a_1").unwrap();

        coord
            .try_send_command(UiCommand::SubmitAction {
                save_id: save_a,
                request_id: req_a,
                expected_base_revision: Revision::INITIAL,
                text_original: "Đi tới cổng".to_string(),
                segments: vec![],
            })
            .unwrap();

        // Wait for generation 1 RequestAccepted before switching to save_b (generation 2).
        loop {
            let env = evt_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            if matches!(env.event, UiEvent::RequestAccepted(_)) {
                assert_eq!(env.generation, 1);
                break;
            }
        }

        coord
            .try_send_command(UiCommand::LoadSave {
                save_id: save_b.clone(),
                target_generation: 2,
            })
            .unwrap();

        let mut gen2_loaded = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(env) = evt_rx.recv_timeout(Duration::from_millis(100)) {
                if env.generation != 2 {
                    // Simulates UiBridge discarding stale generation 1 envelopes.
                    continue;
                }
                if let UiEvent::SaveLoaded(vm) = env.event {
                    assert_eq!(vm.save_id, save_b);
                    gen2_loaded = true;
                    break;
                }
            }
        }
        assert!(gen2_loaded);

        coord.shutdown();
    }

    /// Quyết định duyệt kế hoạch tới muộn (sau khi đã chuyển save) phải bị từ chối
    /// bằng envelope mang **thế hệ của hộp thoại** (1), không phải thế hệ đang sống
    /// (2).
    ///
    /// Lý do: `UiBridge::drain_matching_events` chỉ lọc theo `generation`. Nếu
    /// envelope từ chối bị gắn `current_generation` thì lý do "lượt đã cũ" của save
    /// cũ sẽ hiện lên trong save mới. Test khẳng định envelope **có** được phát
    /// (chứng minh `route_plan_approval` thực sự chạy) nhưng với `generation == 1`.
    #[test]
    fn stale_plan_approval_rejection_carries_its_own_generation() {
        let backend = Arc::new(MockCoordinatorBackend::new(Duration::from_millis(20)));
        let waker = Arc::new(NoopUiWaker);
        let (mut coord, evt_rx) = EngineCoordinator::spawn(waker, backend);

        let save_a = SaveId::new("save_demo_001").unwrap();
        let save_b = SaveId::new("save_b").unwrap();
        let req_a = RequestId::new("req_stale_approval").unwrap();

        coord
            .try_send_command(UiCommand::SubmitAction {
                save_id: save_a.clone(),
                request_id: req_a.clone(),
                expected_base_revision: Revision::INITIAL,
                text_original: "Lập kế hoạch".to_string(),
                segments: vec![],
            })
            .unwrap();

        loop {
            let env = evt_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            if matches!(env.event, UiEvent::RequestAccepted(_)) {
                assert_eq!(env.generation, 1, "lượt đầu thuộc thế hệ 1");
                break;
            }
        }

        coord
            .try_send_command(UiCommand::LoadSave {
                save_id: save_b.clone(),
                target_generation: 2,
            })
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut switched = false;
        while Instant::now() < deadline {
            if let Ok(env) = evt_rx.recv_timeout(Duration::from_millis(100))
                && env.generation == 2
                && matches!(env.event, UiEvent::SaveLoaded(_))
            {
                switched = true;
                break;
            }
        }
        assert!(switched, "phải tải xong save_b ở thế hệ 2");

        // Hộp thoại duyệt của thế hệ 1 trả lời muộn.
        coord
            .try_send_command(UiCommand::ApprovePlan {
                save_id: save_a,
                request_id: req_a.clone(),
                expected_base_revision: Revision::INITIAL,
                generation: 1,
                approved_plan_hash: "hash_that_never_matches".to_string(),
            })
            .unwrap();

        let mut rejection_gen = None;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && rejection_gen.is_none() {
            if let Ok(env) = evt_rx.recv_timeout(Duration::from_millis(100))
                && env.request_id.as_ref() == Some(&req_a)
                && matches!(env.event, UiEvent::CommandRejected { .. })
            {
                rejection_gen = Some(env.generation);
            }
        }
        coord.shutdown();

        let observed = rejection_gen.expect("phải có envelope từ chối cho quyết định duyệt cũ");
        assert_eq!(
            observed, 1,
            "envelope từ chối phải thuộc thế hệ 1 để UiBridge lọc bỏ; \
             gắn thế hệ 2 sẽ làm lỗi của save cũ hiện lên save mới"
        );
    }

    #[test]
    fn repeated_spawn_and_shutdown_20_cycles_clean() {
        for cycle in 0..20 {
            let backend = Arc::new(MockCoordinatorBackend::new(Duration::from_millis(5)));
            let waker = Arc::new(NoopUiWaker);
            let (mut coord, evt_rx) = EngineCoordinator::spawn(waker, backend);

            let save_id = SaveId::new("save_demo_001").unwrap();
            let req_id = RequestId::new(format!("req_cycle_{cycle}")).unwrap();
            coord
                .try_send_command(UiCommand::SubmitAction {
                    save_id,
                    request_id: req_id,
                    expected_base_revision: Revision::INITIAL,
                    text_original: "Kiểm tra vòng đời".to_string(),
                    segments: vec![],
                })
                .unwrap();

            let mut committed = false;
            for _ in 0..20 {
                if let Ok(env) = evt_rx.recv_timeout(Duration::from_millis(100))
                    && matches!(env.event, UiEvent::TurnCommitted { .. })
                {
                    committed = true;
                    break;
                }
            }
            assert!(committed, "cycle {cycle} failed to commit");
            coord.shutdown();
        }
    }

    #[test]
    fn submit_followed_immediately_by_cancel_cancels_instead_of_committing() {
        let mut cancelled_count = 0usize;
        let mut committed_count = 0usize;

        for run in 0..10 {
            let backend = Arc::new(MockCoordinatorBackend::new(Duration::from_millis(10)));
            let waker = Arc::new(CountingWaker::new());
            let (mut coord, evt_rx) =
                EngineCoordinator::spawn(Arc::clone(&waker) as Arc<dyn UiWaker>, backend);

            let save_id = SaveId::new("save_demo_001").unwrap();
            let req_id = RequestId::new(format!("req_immediate_cancel_{run}")).unwrap();

            coord
                .try_send_command(UiCommand::SubmitAction {
                    save_id: save_id.clone(),
                    request_id: req_id.clone(),
                    expected_base_revision: Revision::INITIAL,
                    text_original: "Hành động bị hủy ngay".to_string(),
                    segments: vec![],
                })
                .unwrap();
            coord
                .send_control(ControlSignal::CancelTurn {
                    save_id,
                    request_id: req_id,
                })
                .unwrap();

            let deadline = Instant::now() + Duration::from_secs(2);
            let mut saw_cancelled = false;
            while Instant::now() < deadline {
                if let Ok(env) = evt_rx.recv_timeout(Duration::from_millis(100)) {
                    match env.event {
                        UiEvent::TurnCancelled => {
                            saw_cancelled = true;
                            break;
                        }
                        UiEvent::TurnCommitted { .. } => {
                            committed_count += 1;
                            break;
                        }
                        _ => {}
                    }
                }
            }
            assert!(saw_cancelled, "run {run} did not cancel");
            cancelled_count += 1;
            coord.shutdown();
            assert!(waker.calls() >= 1);
        }

        assert_eq!(cancelled_count, 10);
        assert_eq!(committed_count, 0);
    }

    struct UnwindingTurnBackend {
        unwind_delay: Duration,
    }

    impl CoordinatorBackend for UnwindingTurnBackend {
        fn load_save(
            &self,
            save_id: SaveId,
        ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
            Box::pin(async move {
                Ok(SaveViewModel {
                    save_id,
                    title: "Unwind test save".to_string(),
                    revision: Revision::INITIAL,
                    player_name: "Lâm Phong".to_string(),
                    realm_label: "Luyện Khí".to_string(),
                    location_name: "Ngoại Môn".to_string(),
                    hp: 100,
                    max_hp: 100,
                    qi: 50,
                    max_qi: 50,
                    stamina: 100,
                    max_stamina: 100,
                    recent_turns: Vec::new(),
                    opening_scene: None,
                })
            })
        }

        fn execute_turn(
            &self,
            ctx: TurnExecutionContext,
            _progress: ProgressEmitter,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, TurnBackendOutcome> {
            let unwind_delay = self.unwind_delay;
            Box::pin(async move {
                if ctx.save_id.as_str() == "save_a" {
                    cancel.cancelled().await;
                    tokio::time::sleep(unwind_delay).await;
                    return TurnBackendOutcome::Cancelled;
                }
                let next_rev = ctx.expected_base_revision.checked_next().unwrap();
                TurnBackendOutcome::Committed(TurnView {
                    turn_id: TurnId::new(1),
                    request_id: ctx.request_id,
                    revision: next_rev,
                    player_summary: ctx.text_original.clone(),
                    blocks: Vec::new(),
                    elapsed_game_ms: 1_000,
                    clock_label: crate::domain::game_clock::format_clock(1_000),
                    player_input: ctx.text_original,
                })
            })
        }

        fn get_turn_result(
            &self,
            _save_id: SaveId,
            _request_id: RequestId,
        ) -> BoxFuture<'_, Result<Option<TurnView>, UserFacingError>> {
            Box::pin(async { Ok(None) })
        }

        fn generate_world_draft(
            &self,
            _request: WorldDraftRequest,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<(WorldDraft, WorldDraftPreview), UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn confirm_world_draft(
            &self,
            _save_id: SaveId,
            _operation_id: uuid::Uuid,
            _draft: WorldDraft,
        ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn export_world_markdown(
            &self,
            _save_id: SaveId,
            _dest_dir: std::path::PathBuf,
        ) -> BoxFuture<'_, Result<crate::engine::view_models::ExportResultView, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn preview_lore_import(
            &self,
            _save_id: SaveId,
            _source_dir: std::path::PathBuf,
        ) -> BoxFuture<'_, Result<crate::engine::view_models::LoreImportPreviewView, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn confirm_lore_import(
            &self,
            _save_id: SaveId,
            _source_dir: std::path::PathBuf,
        ) -> BoxFuture<'_, Result<crate::engine::view_models::LoreImportResultView, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn list_saves(
            &self,
        ) -> BoxFuture<'_, Result<Vec<crate::engine::view_models::SaveSummaryView>, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn rename_save(
            &self,
            _save_id: SaveId,
            _new_title: String,
        ) -> BoxFuture<'_, Result<(), UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn rewind_last_turn(
            &self,
            _save_id: SaveId,
            _operation_id: uuid::Uuid,
            _new_rng_branch: bool,
        ) -> BoxFuture<'_, Result<crate::engine::view_models::TurnRewoundView, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn branch_from_turn(
            &self,
            _save_id: SaveId,
            _operation_id: uuid::Uuid,
            _target_revision: Revision,
            _new_title: String,
        ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn clone_save(
            &self,
            _save_id: SaveId,
            _operation_id: uuid::Uuid,
            _new_title: String,
        ) -> BoxFuture<'_, Result<(SaveViewModel, bool), UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn fetch_transcript_page(
            &self,
            _save_id: SaveId,
            _before_turn_id: Option<i64>,
            _limit: usize,
        ) -> BoxFuture<'_, Result<(Vec<TurnView>, bool), UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn search_transcript(
            &self,
            _save_id: SaveId,
            _query: String,
            _offset: u32,
            _page_size: u32,
        ) -> BoxFuture<'_, Result<TranscriptSearchView, UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn export_archive(
            &self,
            _save_id: SaveId,
            _dest_zip: std::path::PathBuf,
            _include_user_notes: bool,
        ) -> BoxFuture<
            '_,
            Result<crate::engine::view_models::ArchiveExportResultView, UserFacingError>,
        > {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn import_archive(
            &self,
            _source_zip: std::path::PathBuf,
            _dest_save_id: SaveId,
        ) -> BoxFuture<
            '_,
            Result<crate::engine::view_models::ArchiveImportResultView, UserFacingError>,
        > {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }
    }

    #[test]
    fn switch_save_during_unwinding_turn_allows_immediate_submit_after_save_loaded() {
        let backend = Arc::new(UnwindingTurnBackend {
            unwind_delay: Duration::from_millis(120),
        });
        let waker = Arc::new(NoopUiWaker);
        let (mut coord, evt_rx) = EngineCoordinator::spawn(waker, backend);

        let save_a = SaveId::new("save_a").unwrap();
        let save_b = SaveId::new("save_b").unwrap();
        let req_a = RequestId::new("req_a").unwrap();
        let req_b = RequestId::new("req_b").unwrap();

        coord
            .try_send_command(UiCommand::SubmitAction {
                save_id: save_a,
                request_id: req_a,
                expected_base_revision: Revision::INITIAL,
                text_original: "Khởi động lượt save A".to_string(),
                segments: vec![],
            })
            .unwrap();

        loop {
            let env = evt_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            if matches!(env.event, UiEvent::RequestAccepted(_)) {
                break;
            }
        }

        coord
            .try_send_command(UiCommand::LoadSave {
                save_id: save_b.clone(),
                target_generation: 2,
            })
            .unwrap();

        let mut saw_gen1_cancelled = false;
        let mut saw_gen2_loaded = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(env) = evt_rx.recv_timeout(Duration::from_millis(100)) {
                match env.event {
                    UiEvent::TurnCancelled if env.generation == 1 => {
                        assert!(
                            !saw_gen2_loaded,
                            "TurnCancelled must arrive before SaveLoaded"
                        );
                        saw_gen1_cancelled = true;
                    }
                    UiEvent::SaveLoaded(vm) if env.generation == 2 => {
                        assert_eq!(vm.save_id, save_b);
                        saw_gen2_loaded = true;
                        break;
                    }
                    _ => {}
                }
            }
        }
        assert!(
            saw_gen1_cancelled,
            "expected gen-1 TurnCancelled before SaveLoaded"
        );
        assert!(saw_gen2_loaded, "expected gen-2 SaveLoaded");

        // Immediate SubmitAction after SaveLoaded must be accepted and committed, never CommandRejected.
        coord
            .try_send_command(UiCommand::SubmitAction {
                save_id: save_b,
                request_id: req_b,
                expected_base_revision: Revision::INITIAL,
                text_original: "Hành động ngay trên save B".to_string(),
                segments: vec![],
            })
            .unwrap();

        let mut committed_b = false;
        let deadline_b = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline_b {
            if let Ok(env) = evt_rx.recv_timeout(Duration::from_millis(100)) {
                match env.event {
                    UiEvent::CommandRejected { reason } => {
                        panic!("immediate submit after SaveLoaded must not be rejected: {reason}");
                    }
                    UiEvent::TurnCommitted { turn_view } if env.generation == 2 => {
                        assert_eq!(turn_view.revision, Revision::new(1));
                        committed_b = true;
                        break;
                    }
                    _ => {}
                }
            }
        }
        assert!(committed_b);

        coord.shutdown();
    }

    struct SlowLoadBackend {
        delay: Duration,
        entered_tx: Mutex<Option<mpsc::Sender<()>>>,
    }

    impl CoordinatorBackend for SlowLoadBackend {
        fn load_save(
            &self,
            save_id: SaveId,
        ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
            let delay = self.delay;
            Box::pin(async move {
                if let Ok(mut guard) = self.entered_tx.lock()
                    && let Some(tx) = guard.take()
                {
                    let _ = tx.send(());
                }
                tokio::time::sleep(delay).await;
                Ok(SaveViewModel {
                    save_id,
                    title: "slow".to_string(),
                    revision: Revision::INITIAL,
                    player_name: "Lâm Phong".to_string(),
                    realm_label: "Luyện Khí".to_string(),
                    location_name: "Ngoại Môn".to_string(),
                    hp: 100,
                    max_hp: 100,
                    qi: 50,
                    max_qi: 50,
                    stamina: 100,
                    max_stamina: 100,
                    recent_turns: Vec::new(),
                    opening_scene: None,
                })
            })
        }

        fn execute_turn(
            &self,
            _ctx: TurnExecutionContext,
            _progress: ProgressEmitter,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, TurnBackendOutcome> {
            Box::pin(async { TurnBackendOutcome::Cancelled })
        }

        fn get_turn_result(
            &self,
            _save_id: SaveId,
            _request_id: RequestId,
        ) -> BoxFuture<'_, Result<Option<TurnView>, UserFacingError>> {
            Box::pin(async { Ok(None) })
        }

        fn generate_world_draft(
            &self,
            _request: WorldDraftRequest,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<(WorldDraft, WorldDraftPreview), UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn confirm_world_draft(
            &self,
            _save_id: SaveId,
            _operation_id: uuid::Uuid,
            _draft: WorldDraft,
        ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn export_world_markdown(
            &self,
            _save_id: SaveId,
            _dest_dir: std::path::PathBuf,
        ) -> BoxFuture<'_, Result<crate::engine::view_models::ExportResultView, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn preview_lore_import(
            &self,
            _save_id: SaveId,
            _source_dir: std::path::PathBuf,
        ) -> BoxFuture<'_, Result<crate::engine::view_models::LoreImportPreviewView, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn confirm_lore_import(
            &self,
            _save_id: SaveId,
            _source_dir: std::path::PathBuf,
        ) -> BoxFuture<'_, Result<crate::engine::view_models::LoreImportResultView, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn list_saves(
            &self,
        ) -> BoxFuture<'_, Result<Vec<crate::engine::view_models::SaveSummaryView>, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn rename_save(
            &self,
            _save_id: SaveId,
            _new_title: String,
        ) -> BoxFuture<'_, Result<(), UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn rewind_last_turn(
            &self,
            _save_id: SaveId,
            _operation_id: uuid::Uuid,
            _new_rng_branch: bool,
        ) -> BoxFuture<'_, Result<crate::engine::view_models::TurnRewoundView, UserFacingError>>
        {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn branch_from_turn(
            &self,
            _save_id: SaveId,
            _operation_id: uuid::Uuid,
            _target_revision: Revision,
            _new_title: String,
        ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn clone_save(
            &self,
            _save_id: SaveId,
            _operation_id: uuid::Uuid,
            _new_title: String,
        ) -> BoxFuture<'_, Result<(SaveViewModel, bool), UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn fetch_transcript_page(
            &self,
            _save_id: SaveId,
            _before_turn_id: Option<i64>,
            _limit: usize,
        ) -> BoxFuture<'_, Result<(Vec<TurnView>, bool), UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn search_transcript(
            &self,
            _save_id: SaveId,
            _query: String,
            _offset: u32,
            _page_size: u32,
        ) -> BoxFuture<'_, Result<TranscriptSearchView, UserFacingError>> {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn export_archive(
            &self,
            _save_id: SaveId,
            _dest_zip: std::path::PathBuf,
            _include_user_notes: bool,
        ) -> BoxFuture<
            '_,
            Result<crate::engine::view_models::ArchiveExportResultView, UserFacingError>,
        > {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }

        fn import_archive(
            &self,
            _source_zip: std::path::PathBuf,
            _dest_save_id: SaveId,
        ) -> BoxFuture<
            '_,
            Result<crate::engine::view_models::ArchiveImportResultView, UserFacingError>,
        > {
            Box::pin(async { Err(UserFacingError::engine("not implemented")) })
        }
    }

    #[test]
    fn shutdown_preempts_slow_load_save_immediately() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let backend = Arc::new(SlowLoadBackend {
            delay: Duration::from_millis(600),
            entered_tx: Mutex::new(Some(entered_tx)),
        });
        let waker = Arc::new(NoopUiWaker);
        let (mut coord, _evt_rx) = EngineCoordinator::spawn(waker, backend);

        coord
            .try_send_command(UiCommand::LoadSave {
                save_id: SaveId::new("save_slow").unwrap(),
                target_generation: 1,
            })
            .unwrap();
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("coordinator must enter slow load_save");

        let started = Instant::now();
        coord.shutdown();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(200),
            "shutdown took too long during slow load_save: {elapsed:?}"
        );
    }
}
