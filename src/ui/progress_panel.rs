//! Log tiến trình và preview truyện của một lượt (T48).
//!
//! Module này là **thuần trạng thái**: không giữ connection, không đọc/ghi tệp, không gọi
//! mạng. Nó chỉ tiêu thụ [`UiEvent`] do engine phát ra rồi dựng hai vùng hiển thị:
//!
//! * **Log tiến trình** — mỗi dòng sinh ra từ một event thật, không có dòng nào do UI tự
//!   bịa. Mức [`ProgressLogLevel`] `Basic` giữ một dòng cho mỗi lần chuyển pha; `Detailed`
//!   tách thêm từng vòng `loop_*`, thêm dòng cho bản nháp và số token đã dùng.
//! * **Preview `final_result`** — các khối truyện của lượt đang bay, **tách riêng** khỏi
//!   transcript. Preview chỉ được đánh dấu đã lưu khi có [`UiEvent::TurnCommitted`].
//!
//! Ba bất biến được cưỡng chế ngay trong module:
//!
//! 1. **Chỉ "Hoàn tất" sau commit.** `TurnProgress { phase: Completed }` bị bỏ qua vì pha
//!    đó không chứng minh transaction đã ghi; [`UiEvent::TurnCommitted`] mới là bằng chứng.
//!    Lượt bị hủy hoặc lỗi không bao giờ sinh dòng "Hoàn tất".
//! 2. **Hủy/lỗi thì bỏ bản nháp.** `TurnCancelled`, `TurnFailed` và cả
//!    `TurnProgress { phase: Cancelled | Failed }` đều gọi [`StoryPreviewState::clear`].
//! 3. **Không log bí mật, không log chain-of-thought.** Mọi `detail` đi qua [`redact`]
//!    trước khi lưu, nên API key (`sk-…`), header `Bearer …` và chuỗi hex/base64 dài
//!    không bao giờ vào log.
//!
//! Hàng đợi log là **có trần**: các bước lặp cùng `(pha, loop_flag)` được gộp tại chỗ
//! (chỉ tăng bộ đếm) thay vì đẩy thêm dòng, và `max_entries` cắt bớt dòng cũ nhất, nên
//! một luồng stream dài không làm nghẽn queue.

use egui::{Color32, FontFamily, FontId, RichText, ScrollArea, Ui};

use crate::domain::action::RequestKind;
use crate::engine::events::{TurnPhase, UiEvent};
use crate::engine::view_models::{AppViewModel, NarrativeBlockView, ProgressLogEntryView};
use crate::platform::appearance::FontSlotsConfig;
use crate::platform::theme_palette::ThemePalette;
use crate::ui::editor_history::FocusedEditorKind;
use crate::ui::narrative_renderer::render_narrative_block;

pub use crate::domain::redaction::{REDACTION_MARK, redact};

/// Trần số dòng log giữ trong panel. Dòng cũ nhất bị bỏ trước.
pub const MAX_PROGRESS_ENTRIES: usize = 200;

/// Mức chi tiết của log tiến trình.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProgressLogLevel {
    /// Một dòng cho mỗi lần chuyển pha.
    #[default]
    Basic,
    /// Tách từng vòng `loop_*` và ghi kèm số token đã dùng.
    Detailed,
}

impl ProgressLogLevel {
    /// Nhãn tiếng Việt hiển thị trên nút đổi mức.
    pub const fn label_vi(self) -> &'static str {
        match self {
            Self::Basic => "Cơ bản",
            Self::Detailed => "Chi tiết",
        }
    }

    /// Mức kế tiếp khi người chơi bấm nút đổi mức.
    pub const fn next(self) -> Self {
        match self {
            Self::Basic => Self::Detailed,
            Self::Detailed => Self::Basic,
        }
    }

    /// `true` khi đang ở mức chi tiết.
    pub const fn is_detailed(self) -> bool {
        matches!(self, Self::Detailed)
    }
}

/// Một dòng trong log tiến trình.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressLogEntry {
    /// Số thứ tự tăng dần trong phiên panel; dùng để chứng minh dòng cũ bị cắt.
    pub seq: u64,
    /// Pha engine đã phát ra dòng này.
    pub phase: TurnPhase,
    /// Cờ vòng lặp của engine (`loop_1`, `loop_2`, …); `None` ở mức `Basic`.
    pub loop_flag: Option<String>,
    /// Nhãn tiếng Việt của dòng.
    pub label_vi: String,
    /// Chi tiết kèm theo, **đã qua [`redact`]**; `None` khi không có gì để nói.
    pub detail: Option<String>,
    /// Token đã tiêu ở thời điểm ghi dòng.
    pub spent_tokens: u32,
    /// Ngân sách token của lượt.
    pub budget_tokens: u32,
    /// Số lần cùng `(pha, loop_flag)` bị gộp vào dòng này.
    pub repeat_count: u32,
}

/// Bản nháp `final_result` của lượt đang bay, tách khỏi transcript đã commit.
#[derive(Debug, Clone, Default)]
pub struct StoryPreviewState {
    blocks: Vec<NarrativeBlockView>,
    turn_id: Option<crate::domain::ids::TurnId>,
    /// `true` chỉ sau [`UiEvent::TurnCommitted`] cho đúng lượt này.
    pub committed: bool,
}

impl StoryPreviewState {
    /// Thay bản nháp bằng nội dung mới của một lượt.
    pub fn open(&mut self, turn_id: crate::domain::ids::TurnId, blocks: Vec<NarrativeBlockView>) {
        self.blocks = blocks;
        self.turn_id = Some(turn_id);
        self.committed = false;
    }

    /// Bỏ bản nháp (hủy, lỗi hoặc lượt bị loại).
    pub fn clear(&mut self) {
        self.blocks.clear();
        self.turn_id = None;
        self.committed = false;
    }

    /// Đánh dấu bản nháp đã được ghi thật xuống DB.
    pub fn mark_committed(&mut self) -> bool {
        if self.turn_id.is_some() {
            self.committed = true;
            true
        } else {
            false
        }
    }

    /// Số khối truyện trong bản nháp.
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    /// `true` khi không còn bản nháp nào.
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Lượt đang giữ bản nháp.
    pub fn turn_id(&self) -> Option<crate::domain::ids::TurnId> {
        self.turn_id
    }

    /// Duyệt các khối để vẽ.
    pub fn blocks(&self) -> &[NarrativeBlockView] {
        &self.blocks
    }
}

/// Hành động người chơi phát ra từ panel tiến trình.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProgressPanelAction {
    #[default]
    None,
    /// Đổi giữa [`ProgressLogLevel::Basic`] và [`ProgressLogLevel::Detailed`].
    ToggleLevel,
    /// Xoá toàn bộ dòng log (giữ nguyên mức chi tiết).
    Clear,
}

/// Trạng thái panel tiến trình + preview của một lượt.
#[derive(Debug, Clone)]
pub struct ProgressPanelState {
    /// Các dòng log, cũ nhất ở đầu, tối đa `max_entries` dòng.
    pub entries: Vec<ProgressLogEntry>,
    /// Mức chi tiết đang dùng.
    pub level: ProgressLogLevel,
    /// Trần số dòng; mặc định [`MAX_PROGRESS_ENTRIES`].
    pub max_entries: usize,
    /// Bản nháp `final_result` đang hiển thị.
    pub preview: StoryPreviewState,
    /// Người chơi có đang bám đáy log hay không.
    pub stuck_to_bottom: bool,
    next_seq: u64,
    coalesced: u64,
    completed_turn: Option<crate::domain::ids::TurnId>,
}

impl Default for ProgressPanelState {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            level: ProgressLogLevel::default(),
            max_entries: MAX_PROGRESS_ENTRIES,
            preview: StoryPreviewState::default(),
            stuck_to_bottom: true,
            next_seq: 0,
            coalesced: 0,
            completed_turn: None,
        }
    }
}

impl ProgressPanelState {
    /// Trạng thái rỗng ở mức `Basic`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Đổi mức chi tiết và trả về mức mới.
    pub fn toggle_level(&mut self) -> ProgressLogLevel {
        self.level = self.level.next();
        self.level
    }

    /// Xoá log nhưng **giữ nguyên** mức chi tiết và bản nháp chưa commit.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.next_seq = 0;
        self.coalesced = 0;
    }

    /// Đã có dòng "Hoàn tất" hay chưa.
    pub fn has_completion_entry(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.phase == TurnPhase::Completed)
    }

    /// Tổng số lần một bước lặp bị gộp vào dòng đã có.
    pub fn coalesced_repeats(&self) -> u64 {
        self.coalesced
    }

    /// Nạp lần lượt nhiều event.
    pub fn observe_all(&mut self, events: &[UiEvent]) {
        for event in events {
            self.observe(event);
        }
    }

    /// Tiêu thụ một [`UiEvent`] do engine phát ra.
    pub fn observe(&mut self, event: &UiEvent) {
        match event {
            UiEvent::RequestAccepted(accepted) => {
                self.completed_turn = None;
                let label = format!(
                    "Tiếp nhận lượt {}",
                    request_kind_label(accepted.request_kind)
                );
                self.push(TurnPhase::Accepted, None, label, None, 0, 0);
            }
            UiEvent::TurnProgress {
                phase,
                loop_flag,
                spent_tokens,
                budget_tokens,
            } => self.observe_progress(*phase, loop_flag.as_deref(), *spent_tokens, *budget_tokens),
            UiEvent::FinalDraftPreview { turn_view } => {
                self.preview
                    .open(turn_view.turn_id, turn_view.blocks.clone());
                self.push(
                    TurnPhase::ValidatingFinal,
                    None,
                    "Bản nháp đã dựng".to_string(),
                    None,
                    0,
                    0,
                );
            }
            UiEvent::DraftDiscarded => self.preview.clear(),
            UiEvent::TurnCommitted { turn_view } => {
                if self.completed_turn == Some(turn_view.turn_id) {
                    return;
                }
                self.completed_turn = Some(turn_view.turn_id);
                if self.preview.turn_id() == Some(turn_view.turn_id) {
                    self.preview.mark_committed();
                }
                self.push(
                    TurnPhase::Completed,
                    None,
                    TurnPhase::Completed.label().to_string(),
                    None,
                    0,
                    0,
                );
            }
            UiEvent::TurnFailed { error, .. } => {
                self.preview.clear();
                self.push(
                    TurnPhase::Failed,
                    None,
                    TurnPhase::Failed.label().to_string(),
                    Some(redact(&error.message)),
                    0,
                    0,
                );
            }
            UiEvent::TurnCancelled => {
                self.preview.clear();
                self.push(
                    TurnPhase::Cancelled,
                    None,
                    TurnPhase::Cancelled.label().to_string(),
                    None,
                    0,
                    0,
                );
            }
            UiEvent::CommandRejected { reason } => {
                self.push(
                    TurnPhase::Failed,
                    None,
                    "Lệnh bị từ chối".to_string(),
                    Some(redact(reason)),
                    0,
                    0,
                );
            }
            _ => {}
        }
    }

    fn observe_progress(
        &mut self,
        phase: TurnPhase,
        loop_flag: Option<&str>,
        spent_tokens: u32,
        budget_tokens: u32,
    ) {
        match phase {
            TurnPhase::Completed => return,
            TurnPhase::Cancelled | TurnPhase::Failed => self.preview.clear(),
            _ => {}
        }

        let vs_flag = if self.level.is_detailed() {
            loop_flag.map(str::to_string)
        } else {
            None
        };
        let label = detailed_label(phase, loop_flag, self.level.is_detailed());
        let detail = build_progress_detail(
            self.level.is_detailed(),
            loop_flag,
            spent_tokens,
            budget_tokens,
        );
        self.push(phase, vs_flag, label, detail, spent_tokens, budget_tokens);
    }

    fn push(
        &mut self,
        phase: TurnPhase,
        loop_flag: Option<String>,
        label_vi: String,
        detail: Option<String>,
        spent_tokens: u32,
        budget_tokens: u32,
    ) {
        if self
            .entries
            .last()
            .is_some_and(|last| last.phase == phase && last.loop_flag == loop_flag)
        {
            if let Some(last) = self.entries.last_mut() {
                last.repeat_count = last.repeat_count.saturating_add(1);
                if detail.is_some() {
                    last.detail = detail;
                }
                last.spent_tokens = spent_tokens;
                last.budget_tokens = budget_tokens;
            }
            self.coalesced = self.coalesced.saturating_add(1);
            return;
        }

        self.next_seq = self.next_seq.saturating_add(1);
        self.entries.push(ProgressLogEntry {
            seq: self.next_seq,
            phase,
            loop_flag,
            label_vi,
            detail,
            spent_tokens,
            budget_tokens,
            repeat_count: 1,
        });

        let cap = self.max_entries.max(1);
        if self.entries.len() > cap {
            let overflow = self.entries.len() - cap;
            self.entries.drain(0..overflow);
        }
    }
}

const fn request_kind_label(kind: RequestKind) -> &'static str {
    match kind {
        RequestKind::Gameplay => "diễn tiến",
        RequestKind::Hypothetical => "giả định",
        RequestKind::OutOfStory => "ngoài truyện",
    }
}

fn detailed_label(phase: TurnPhase, loop_flag: Option<&str>, detailed: bool) -> String {
    if !detailed {
        return phase.label().to_string();
    }
    match loop_flag.and_then(loop_round) {
        Some(round) => format!("{} vòng {round}", phase.label()),
        None => phase.label().to_string(),
    }
}

fn build_progress_detail(
    detailed: bool,
    loop_flag: Option<&str>,
    spent_tokens: u32,
    budget_tokens: u32,
) -> Option<String> {
    if !detailed {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(flag) = loop_flag {
        parts.push(flag.to_string());
    }
    if budget_tokens > 0 {
        parts.push(format!("{spent_tokens}/{budget_tokens} token"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(redact(&parts.join(" · ")))
    }
}

fn loop_round(loop_flag: &str) -> Option<u32> {
    loop_flag.strip_prefix("loop_")?.parse().ok()
}

/// Màu theo pha lượt, lấy từ bảng ngữ nghĩa rẽ nhánh theme (test 2: hằng `from_rgb`
/// cũ vẫn sáng trên nền sáng, trượt WCAG AA).
fn phase_color(palette: &ThemePalette, phase: TurnPhase) -> Color32 {
    match phase {
        TurnPhase::Completed => palette.success,
        TurnPhase::Failed => palette.danger,
        TurnPhase::Cancelled => palette.warning,
        TurnPhase::AwaitingPlanApproval => palette.info,
        _ => palette.neutral,
    }
}

fn render_log_row(
    ui: &mut Ui,
    entry: &ProgressLogEntry,
    log_font: &FontId,
    palette: &ThemePalette,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!("#{}", entry.seq))
                .monospace()
                .weak()
                .font(log_font.clone()),
        );
        ui.label(
            RichText::new(&entry.label_vi)
                .color(phase_color(palette, entry.phase))
                .font(log_font.clone()),
        );
        if entry.repeat_count > 1 {
            ui.weak(RichText::new(format!("×{}", entry.repeat_count)).font(log_font.clone()));
        }
        if let Some(detail) = &entry.detail {
            ui.weak(RichText::new(detail).font(log_font.clone()));
        }
    });
}

fn render_engine_row(
    ui: &mut Ui,
    row: &ProgressLogEntryView,
    log_font: &FontId,
    palette: &ThemePalette,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!("#{}", row.sequence))
                .monospace()
                .weak()
                .font(log_font.clone()),
        );
        ui.label(
            RichText::new(row.phase.label())
                .color(phase_color(palette, row.phase))
                .font(log_font.clone()),
        );
        if let Some(flag) = &row.loop_flag
            && let Some(round) = loop_round(flag)
        {
            ui.weak(RichText::new(format!("vòng {round}")).font(log_font.clone()));
        }
        ui.weak(RichText::new(redact(&row.summary)).font(log_font.clone()));
    });
}

/// Câu hướng dẫn khi panel Tiến trình rỗng. Nói thẳng log là **bộ nhớ phiên**: người
/// chơi nạp lại bản lưu thấy "0 dòng" mà không có lời giải thích sẽ tưởng app mất dữ
/// liệu (F15). Nội dung truyện vẫn còn nguyên trong transcript.
pub const EMPTY_LOG_HINT: &str = "Chưa có bước nào — log chỉ ghi event thật từ engine trong phiên này. Nạp lại bản lưu \
     sẽ làm log về 0; diễn biến câu chuyện vẫn còn đủ ở khung truyện bên trái.";

/// Vẽ panel tiến trình + preview bản nháp, trả về hành động người chơi vừa phát ra.
pub fn render_progress_panel(
    ui: &mut Ui,
    state: &mut ProgressPanelState,
    vm: &AppViewModel,
    font_config: &FontSlotsConfig,
) -> ProgressPanelAction {
    let log_font = FontId::new(font_config.log_size_pt, FontFamily::Name("log".into()));
    let story_font = FontId::new(font_config.story_size_pt, FontFamily::Name("story".into()));
    let palette = ThemePalette::from_visuals(ui.visuals());
    let mut action = ProgressPanelAction::None;

    ui.horizontal(|ui| {
        ui.label(RichText::new("Tiến trình").strong().font(log_font.clone()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Xoá").on_hover_text("Xoá log").clicked() {
                action = ProgressPanelAction::Clear;
            }
            if ui
                .button(RichText::new(state.level.label_vi()).font(log_font.clone()))
                .on_hover_text("Đổi mức chi tiết của log")
                .clicked()
            {
                action = ProgressPanelAction::ToggleLevel;
            }
            ui.weak(RichText::new(format!("{} dòng", state.entries.len())).font(log_font.clone()));
        });
    });
    ui.separator();

    let log_height = (ui.available_height() * 0.55).max(90.0);
    let scroll_out = ScrollArea::vertical()
        .id_salt("progress_log_scroll")
        .max_height(log_height)
        .stick_to_bottom(state.stuck_to_bottom)
        .show(ui, |ui| {
            if state.entries.is_empty() {
                if vm.progress_logs.is_empty() {
                    ui.add_space(6.0);
                    ui.weak(RichText::new(EMPTY_LOG_HINT).font(log_font.clone()));
                } else {
                    for row in &vm.progress_logs {
                        render_engine_row(ui, row, &log_font, &palette);
                    }
                }
                return;
            }
            for entry in &state.entries {
                render_log_row(ui, entry, &log_font, &palette);
            }
        });

    let max_offset = (scroll_out.content_size.y - scroll_out.inner_rect.height()).max(0.0);
    state.stuck_to_bottom = scroll_out.state.clamped_offset().y >= max_offset - 2.0;

    if state.preview.is_empty() {
        return action;
    }

    ui.separator();
    let (badge, badge_color) = if state.preview.committed {
        ("Bản nháp đã lưu", palette.success)
    } else {
        ("Bản nháp chưa lưu", palette.warning)
    };
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Xem trước lượt này")
                .strong()
                .font(log_font.clone()),
        );
        ui.label(
            RichText::new(badge)
                .small()
                .color(badge_color)
                .font(log_font.clone()),
        );
    });

    let focus_id = egui::Id::unique("progress_panel_preview_focus");
    let mut focus = ui
        .data_mut(|data| data.get_temp::<FocusedEditorKind>(focus_id))
        .unwrap_or(FocusedEditorKind::None);
    ScrollArea::vertical()
        .id_salt("story_preview_scroll")
        .show(ui, |ui| {
            for block in state.preview.blocks() {
                render_narrative_block(ui, block, &story_font, &mut focus);
            }
        });
    ui.data_mut(|data| data.insert_temp(focus_id, focus));

    action
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::domain::ids::{RequestId, Revision, SaveId, TurnId};
    use crate::domain::outcome::NarrativeBlockKind;
    use crate::engine::commands::AcceptedRequest;
    use crate::engine::events::UserFacingError;
    use crate::engine::view_models::TurnView;

    fn progress(phase: TurnPhase, flag: Option<&str>, spent: u32) -> UiEvent {
        UiEvent::TurnProgress {
            phase,
            loop_flag: flag.map(str::to_string),
            spent_tokens: spent,
            budget_tokens: 16_000,
        }
    }

    fn detailed_state() -> ProgressPanelState {
        ProgressPanelState {
            level: ProgressLogLevel::Detailed,
            ..ProgressPanelState::default()
        }
    }

    fn turn_view(blocks: usize) -> TurnView {
        TurnView {
            turn_id: TurnId::new(7),
            request_id: RequestId::new("req_t48_unit").unwrap(),
            revision: Revision::new(4),
            player_summary: "Kiểm tra log tiến trình".to_string(),
            blocks: (0..blocks)
                .map(|index| NarrativeBlockView {
                    id: format!("b{index}"),
                    kind: NarrativeBlockKind::Action,
                    speaker_label: None,
                    channel: None,
                    text: "Một bước tiến.".to_string(),
                })
                .collect(),
            elapsed_game_ms: 1200,
            clock_label: "Ngày 1 lúc 06h45".to_string(),
            player_input: "Kiểm tra log tiến trình".to_string(),
        }
    }

    fn accepted() -> UiEvent {
        UiEvent::RequestAccepted(AcceptedRequest {
            request_id: RequestId::new("req_t48_unit").unwrap(),
            save_id: SaveId::new("save_t48_unit").unwrap(),
            request_kind: RequestKind::Gameplay,
            expected_base_revision: Revision::new(3),
            input_fingerprint: [9u8; 32],
            attempt_generation: 1,
        })
    }

    fn render_once(state: &mut ProgressPanelState) -> ProgressPanelAction {
        let vm = AppViewModel::default();
        let font_config = FontSlotsConfig::default();
        let ctx = egui::Context::default();
        let mut action = ProgressPanelAction::Clear;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            action = render_progress_panel(ui, state, &vm, &font_config);
        });
        output.textures_delta.clear();
        action
    }

    #[test]
    fn level_toggles_between_basic_and_detailed() {
        let mut state = ProgressPanelState::default();
        assert_eq!(state.level, ProgressLogLevel::Basic);
        assert_eq!(state.toggle_level(), ProgressLogLevel::Detailed);
        assert_eq!(state.toggle_level(), ProgressLogLevel::Basic);
        assert_eq!(ProgressLogLevel::default().label_vi(), "Cơ bản");
        assert_eq!(ProgressLogLevel::Detailed.label_vi(), "Chi tiết");
    }

    #[test]
    fn completion_entry_appears_only_after_commit_event() {
        let mut state = ProgressPanelState::default();
        state.observe(&accepted());
        state.observe(&progress(TurnPhase::Preparing, None, 0));
        state.observe(&progress(TurnPhase::CallingProvider, Some("loop_1"), 120));
        // Pha `Completed` trong progress KHÔNG được coi là commit.
        state.observe(&progress(TurnPhase::Completed, None, 240));
        assert!(
            !state.has_completion_entry(),
            "progress Completed không được sinh dòng Hoàn tất"
        );

        state.observe(&UiEvent::TurnCommitted {
            turn_view: Box::new(turn_view(2)),
        });
        assert!(state.has_completion_entry());
        assert_eq!(
            state
                .entries
                .iter()
                .filter(|entry| entry.phase == TurnPhase::Completed)
                .count(),
            1,
            "một lượt chỉ có đúng một dòng Hoàn tất"
        );
        assert_eq!(
            state.entries.last().map(|entry| entry.phase),
            Some(TurnPhase::Completed)
        );

        state.observe(&UiEvent::TurnCommitted {
            turn_view: Box::new(turn_view(2)),
        });
        assert_eq!(
            state
                .entries
                .iter()
                .filter(|entry| entry.phase == TurnPhase::Completed)
                .count(),
            1,
            "replay commit không nhân đôi dòng Hoàn tất"
        );
    }

    #[test]
    fn cancelled_turn_clears_preview_and_never_completes() {
        let mut state = ProgressPanelState::default();
        state.observe(&UiEvent::FinalDraftPreview {
            turn_view: Box::new(turn_view(3)),
        });
        assert_eq!(state.preview.block_count(), 3);
        state.observe(&UiEvent::TurnCancelled);
        assert!(state.preview.is_empty(), "hủy lượt phải bỏ bản nháp");
        assert!(!state.preview.committed);
        assert!(!state.has_completion_entry());
    }

    #[test]
    fn failed_turn_clears_preview_and_never_completes() {
        let mut state = ProgressPanelState::default();
        state.observe(&UiEvent::FinalDraftPreview {
            turn_view: Box::new(turn_view(2)),
        });
        state.observe(&UiEvent::TurnFailed {
            error: UserFacingError::engine("Provider trả lỗi"),
            recoverable_input: "Đi tới Ngoại Viện".to_string(),
        });
        assert!(state.preview.is_empty(), "lỗi phải bỏ bản nháp");
        assert!(!state.preview.committed);
        assert!(!state.has_completion_entry());
        assert_eq!(
            state.entries.last().map(|entry| entry.phase),
            Some(TurnPhase::Failed)
        );
    }

    #[test]
    fn progress_cancelled_phase_also_clears_preview() {
        let mut state = ProgressPanelState::default();
        state.observe(&UiEvent::FinalDraftPreview {
            turn_view: Box::new(turn_view(1)),
        });
        state.observe(&progress(TurnPhase::Cancelled, None, 0));
        assert!(state.preview.is_empty());
        assert!(!state.has_completion_entry());
    }

    #[test]
    fn basic_and_detailed_differ_in_entry_count() {
        let events = vec![
            accepted(),
            progress(TurnPhase::Preparing, None, 0),
            progress(TurnPhase::CallingProvider, Some("loop_1"), 100),
            progress(TurnPhase::CallingProvider, Some("loop_2"), 220),
            UiEvent::FinalDraftPreview {
                turn_view: Box::new(turn_view(2)),
            },
            UiEvent::TurnCommitted {
                turn_view: Box::new(turn_view(2)),
            },
        ];

        let mut basic = ProgressPanelState::default();
        basic.observe_all(&events);
        let mut detailed = detailed_state();
        detailed.observe_all(&events);

        assert!(
            detailed.entries.len() > basic.entries.len(),
            "mức chi tiết phải nhiều dòng hơn: chi tiết {} vs cơ bản {}",
            detailed.entries.len(),
            basic.entries.len()
        );
        assert!(
            basic
                .entries
                .iter()
                .all(|entry| !entry.label_vi.contains("vòng")),
            "mức cơ bản không tách từng vòng"
        );
        assert!(
            detailed
                .entries
                .iter()
                .any(|entry| entry.label_vi.contains("vòng 2"))
        );
    }

    #[test]
    fn chunk_burst_is_coalesced_and_bounded() {
        let mut state = ProgressPanelState::default();
        state.observe(&progress(TurnPhase::CallingProvider, Some("loop_1"), 0));
        for spent in 0..10_000 {
            state.observe(&progress(TurnPhase::CallingProvider, Some("loop_1"), spent));
        }
        assert_eq!(
            state.entries.len(),
            1,
            "10 000 chunk cùng bước chỉ được một dòng"
        );
        assert_eq!(state.coalesced_repeats(), 10_000);
        assert!(state.entries.len() <= state.max_entries);
    }

    #[test]
    fn distinct_steps_truncate_oldest_entries() {
        let mut state = ProgressPanelState {
            level: ProgressLogLevel::Detailed,
            max_entries: 8,
            ..ProgressPanelState::default()
        };
        for round in 0..40 {
            let flag = format!("loop_{round}");
            state.observe(&progress(TurnPhase::CallingProvider, Some(&flag), round));
        }
        assert_eq!(state.entries.len(), 8);
        assert!(state.entries.first().map(|entry| entry.seq) > Some(1));
    }

    #[test]
    fn redacts_api_keys_bearer_tokens_and_long_runs() {
        let text = "key=sk-live-9f8e7d6c5b4a · header=Bearer abcd1234efgh · \
                    blob=0123456789abcdef0123456789abcdef0123456789abcdef";
        let scrubbed = redact(text);
        assert!(!scrubbed.contains("sk-live-9f8e7d6c5b4a"), "{scrubbed}");
        assert!(!scrubbed.contains("abcd1234efgh"), "{scrubbed}");
        assert!(
            !scrubbed.contains("0123456789abcdef0123456789abcdef"),
            "{scrubbed}"
        );
        assert!(scrubbed.contains(REDACTION_MARK));
        assert!(scrubbed.contains("key=") && scrubbed.contains("header="));
    }

    #[test]
    fn redaction_keeps_normal_vietnamese_text() {
        let text = "Đang đọc 3 tệp ngữ cảnh · revision nền 12";
        assert_eq!(redact(text), text);
    }

    #[test]
    fn detail_is_redacted_before_being_stored() {
        let mut state = detailed_state();
        state.observe(&UiEvent::CommandRejected {
            reason: "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9abc".to_string(),
        });
        let stored = state
            .entries
            .last()
            .and_then(|entry| entry.detail.clone())
            .expect("dòng bị từ chối phải có detail");
        assert!(!stored.contains("eyJhbGciOiJIUzI1NiJ9abc"), "{stored}");
        assert!(stored.contains(REDACTION_MARK), "{stored}");
    }

    #[test]
    fn clear_empties_entries_but_keeps_level() {
        let mut state = detailed_state();
        state.observe(&progress(TurnPhase::Preparing, None, 0));
        state.clear();
        assert!(state.entries.is_empty());
        assert_eq!(state.level, ProgressLogLevel::Detailed);
    }

    #[test]
    fn renders_empty_state_without_panic() {
        let mut state = ProgressPanelState::default();
        let action = render_once(&mut state);
        assert_eq!(action, ProgressPanelAction::None);
        assert!(state.stuck_to_bottom);
    }

    /// F15: panel rỗng phải nói rõ log là bộ nhớ **phiên**, không phải dữ liệu bị mất.
    #[test]
    fn empty_log_names_the_hint_that_the_log_is_session_scoped() {
        assert!(EMPTY_LOG_HINT.contains("phiên này"));
        assert!(
            EMPTY_LOG_HINT.contains("Nạp lại bản lưu"),
            "phải nói trước điều người chơi sẽ gặp: nạp lại thì log về 0"
        );
        assert!(
            EMPTY_LOG_HINT.contains("khung truyện"),
            "phải chỉ chỗ dữ liệu vẫn còn"
        );
        assert!(
            !EMPTY_LOG_HINT.contains("  "),
            "không được có khoảng trắng đôi"
        );
    }

    #[test]
    fn renders_entries_and_preview_without_panic() {
        let mut state = detailed_state();
        state.observe(&accepted());
        state.observe(&progress(TurnPhase::CallingProvider, Some("loop_1"), 64));
        state.observe(&UiEvent::FinalDraftPreview {
            turn_view: Box::new(turn_view(3)),
        });
        let _ = render_once(&mut state);
        assert_eq!(state.preview.block_count(), 3);
    }
}
