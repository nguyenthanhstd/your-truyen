use egui::{Event, FontFamily, FontId, ImeEvent, Key, Modifiers, RichText};

use crate::domain::action::SegmentKind;
use crate::domain::ids::EntityId;
use crate::platform::shortcuts::{ShortcutAction, resolve_composer_shortcut};
use crate::policy::input::inline_tag_label;
use crate::ui::editor_history::{ComposerSnapshot, ComposerUndoStack, FocusedEditorKind};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImeTracker {
    pub composing: bool,
    pub preedit_text: String,
    pub last_committed_this_frame: Option<String>,
}

impl ImeTracker {
    /// Đọc mọi `Event::Ime` từ slice sự kiện của frame hiện tại (gọi bên trong `ctx().input`).
    /// Trả về `true` nếu có `ImeEvent::Commit` trong frame này.
    pub fn process_ime_events(&mut self, events: &[Event]) -> bool {
        self.last_committed_this_frame = None;
        let mut saw_commit = false;

        for ev in events {
            if let Event::Ime(ime_ev) = ev {
                match ime_ev {
                    ImeEvent::Preedit { text, .. } => {
                        self.composing = !text.is_empty();
                        self.preedit_text = text.clone();
                    }
                    ImeEvent::Commit(committed) => {
                        self.composing = false;
                        self.preedit_text.clear();
                        if !committed.is_empty() {
                            self.last_committed_this_frame = Some(committed.clone());
                        }
                        saw_commit = true;
                    }
                    ImeEvent::DeleteSurrounding { .. } => {}
                    #[allow(deprecated)]
                    ImeEvent::Disabled => {
                        self.reset();
                    }
                    _ => {}
                }
            }
        }

        saw_commit
    }

    pub fn reset(&mut self) {
        self.composing = false;
        self.preedit_text.clear();
        self.last_committed_this_frame = None;
    }
}

#[derive(Debug, Clone)]
pub struct ComposerState {
    pub draft: ComposerSnapshot,
    pub undo_stack: ComposerUndoStack,
    pub ime: ImeTracker,
    pub busy: bool,
    /// Mốc bắt đầu lượt đang chờ. Đặt tự động ở `render_composer` khi thấy `busy` bật, để
    /// người chơi biết app vẫn đang chạy chứ không phải đã treo (NHAT-KY 181).
    pub busy_since: Option<std::time::Instant>,
    pub last_submitted_backup: Option<ComposerSnapshot>,
    pub status_notice: Option<String>,
}

impl Default for ComposerState {
    fn default() -> Self {
        let initial = ComposerSnapshot::default();
        Self {
            draft: initial.clone(),
            undo_stack: ComposerUndoStack::new(initial, 128),
            ime: ImeTracker::default(),
            busy: false,
            busy_since: None,
            last_submitted_backup: None,
            status_notice: None,
        }
    }
}

impl ComposerState {
    pub fn apply_undo(&mut self) -> bool {
        if let Some(prev) = self.undo_stack.undo().cloned() {
            self.draft = prev;
            true
        } else {
            false
        }
    }

    pub fn apply_redo(&mut self) -> bool {
        if let Some(next) = self.undo_stack.redo().cloned() {
            self.draft = next;
            true
        } else {
            false
        }
    }

    pub fn set_segment_kind(&mut self, kind: SegmentKind) {
        if self.draft.selected_kind != kind {
            self.draft.selected_kind = kind;
            self.undo_stack.record(self.draft.clone());
        }
    }

    pub fn set_speaker(&mut self, speaker_id: Option<EntityId>) {
        if self.draft.speaker_id != speaker_id {
            self.draft.speaker_id = speaker_id;
            self.undo_stack.record(self.draft.clone());
        }
    }

    /// Chèn thẻ `Nhãn:` của `kind` vào cuối khung nhập (trên một dòng mới, có sẵn
    /// dấu cách để gõ tiếp), rồi ghi một mốc undo. Loại không có thẻ (`AutoDetect`)
    /// chỉ đổi `selected_kind` như hành vi cũ.
    pub fn insert_segment_tag(&mut self, kind: SegmentKind) {
        let Some(label) = inline_tag_label(kind) else {
            self.set_segment_kind(kind);
            return;
        };
        if !self.draft.text.is_empty() && !self.draft.text.ends_with('\n') {
            self.draft.text.push('\n');
        }
        self.draft.text.push_str(label);
        self.draft.text.push_str(": ");
        self.draft.selected_kind = kind;
        self.draft.cursor_char_idx = Some(self.draft.text.chars().count());
        self.undo_stack.record(self.draft.clone());
    }

    pub fn clear_after_submit(&mut self) {
        self.last_submitted_backup = Some(self.draft.clone());
        self.draft = ComposerSnapshot {
            text: String::new(),
            selected_kind: self.draft.selected_kind,
            speaker_id: self.draft.speaker_id.clone(),
            target_id: None,
            segments: Vec::new(),
            cursor_char_idx: None,
        };
        self.undo_stack.reset(self.draft.clone());
    }

    pub fn restore_failed_input(&mut self, text: String) {
        if let Some(backup) = self.last_submitted_backup.take()
            && backup.text == text
        {
            self.draft = backup;
        } else {
            self.draft.text = text;
        }
        self.undo_stack.record(self.draft.clone());
    }

    pub fn restore_last_submitted_backup(&mut self) -> bool {
        if let Some(backup) = self.last_submitted_backup.take()
            && self.draft.text.trim().is_empty()
        {
            self.draft = backup;
            self.undo_stack.record(self.draft.clone());
            return true;
        }
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ComposerOutputAction {
    #[default]
    None,
    Submit(ComposerSnapshot),
    CancelTurn,
}

const SEGMENT_CHIP_LABELS: &[(SegmentKind, &str)] = &[
    (SegmentKind::AutoDetect, "Tự nhận diện"),
    (SegmentKind::Action, "Hành động"),
    (SegmentKind::Dialogue, "Lời thoại"),
    (SegmentKind::Thought, "Suy nghĩ"),
    (SegmentKind::Inference, "Suy luận"),
    (SegmentKind::Hypothetical, "Mô phỏng thử"),
    (SegmentKind::OutOfStory, "Ngoài truyện"),
];

pub const COMPOSER_EDITOR_ID_STR: &str = "main_composer_text_edit";

pub fn render_composer(
    ui: &mut egui::Ui,
    state: &mut ComposerState,
    focus: &mut FocusedEditorKind,
    composer_font_pt: f32,
) -> ComposerOutputAction {
    let editor_id = egui::Id::unique(COMPOSER_EDITOR_ID_STR);

    // Đang chờ AI: giữ mốc bắt đầu và xin repaint đều để đồng hồ chờ tự nhảy số. Không có
    // dòng này thì cửa sổ đứng im hoàn toàn khi chờ model và người chơi tưởng app treo
    // (NHAT-KY 181, "app dừng ngang đột ngột").
    if state.busy {
        if state.busy_since.is_none() {
            state.busy_since = Some(std::time::Instant::now());
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(250));
    } else {
        state.busy_since = None;
    }

    // 1. Quét toàn bộ Event::Ime trong closure `ctx().input` (không lồng lock Context).
    let composer_focused = ui.memory(|mem| mem.focused() == Some(editor_id));
    let saw_commit_this_frame = ui.ctx().input(|i| state.ime.process_ime_events(&i.events));

    // 2. Khi đang giữ tổ hợp IME (`state.ime.composing`), nuốt sạch phím tắt Undo/Redo/Submit
    // trước khi TextEdit::multiline chạy để bộ Undoer nội bộ của egui không hoàn tác giữa chừng.
    let mut submit_requested = false;
    if state.ime.composing && composer_focused {
        ui.ctx().input_mut(|i| {
            let _ = i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
            let _ = i.consume_key(Modifiers::COMMAND, Key::Z);
            let _ = i.consume_key(Modifiers::COMMAND, Key::Y);
            let _ = i.consume_key(Modifiers::COMMAND, Key::Enter);
        });
    } else if !state.ime.composing && !state.busy {
        let mut undo_pressed = false;
        let mut redo_pressed = false;
        let has_pending_commit = saw_commit_this_frame
            && state
                .ime
                .last_committed_this_frame
                .as_deref()
                .is_some_and(|c| !c.trim().is_empty());
        let has_submittable_text = !state.draft.text.trim().is_empty() || has_pending_commit;

        ui.ctx().input_mut(|i| {
            let shift_held = i.modifiers.shift;
            let alt_held = i.modifiers.alt;

            // Kiểm tra Redo (Ctrl+Shift+Z / Ctrl+Y) TRƯỚC Undo (Ctrl+Z) vì egui::consume_key
            // với `Modifiers::COMMAND` khớp cả khi `Modifiers::SHIFT` đang được giữ.
            if !alt_held
                && ((resolve_composer_shortcut(
                    Key::Z,
                    Modifiers::COMMAND | Modifiers::SHIFT,
                    state.ime.composing,
                ) == Some(ShortcutAction::Redo)
                    && i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z))
                    || (!shift_held
                        && resolve_composer_shortcut(
                            Key::Y,
                            Modifiers::COMMAND,
                            state.ime.composing,
                        ) == Some(ShortcutAction::Redo)
                        && i.consume_key(Modifiers::COMMAND, Key::Y)))
            {
                redo_pressed = true;
            } else if !shift_held
                && !alt_held
                && resolve_composer_shortcut(Key::Z, Modifiers::COMMAND, state.ime.composing)
                    == Some(ShortcutAction::Undo)
                && i.consume_key(Modifiers::COMMAND, Key::Z)
            {
                undo_pressed = true;
            }

            if has_submittable_text
                && !shift_held
                && !alt_held
                && resolve_composer_shortcut(Key::Enter, Modifiers::COMMAND, state.ime.composing)
                    == Some(ShortcutAction::SubmitTurn)
                && i.consume_key(Modifiers::COMMAND, Key::Enter)
            {
                submit_requested = true;
            }
        });

        if redo_pressed {
            state.apply_redo();
        } else if undo_pressed {
            state.apply_undo();
        }
    }

    // 3. Thanh chip loại đoạn: bấm chip thì **chèn thẻ** `Nhãn:` vào khung text
    // tại dòng mới, để một lượt gửi được nhiều đoạn khác loại (`.plan/03:58`:
    // tag trong khung nhập, không gõ slash). Chip chỉ đổi `selected_kind` cho
    // loại "Tự nhận diện" — loại không có thẻ.
    let chip_font = FontId::new(composer_font_pt, FontFamily::Name("composer".into()));
    ui.horizontal_wrapped(|ui| {
        ui.label("Chèn thẻ đoạn:");
        for &(kind, label) in SEGMENT_CHIP_LABELS {
            let hint = match inline_tag_label(kind) {
                Some(tag) => format!(
                    "Chèn \"{tag}:\" vào khung nhập để mở một đoạn {}.",
                    label.to_lowercase()
                ),
                None => "Không chèn thẻ — để AI tự nhận diện loại đoạn.".to_string(),
            };
            let clicked = ui
                .button(RichText::new(label).font(chip_font.clone()).color(
                    if state.draft.selected_kind == kind {
                        ui.visuals().selection.stroke.color
                    } else {
                        ui.visuals().text_color()
                    },
                ))
                .on_hover_text(hint)
                .clicked();
            if clicked {
                state.insert_segment_tag(kind);
            }
        }
    });

    // 4. TextEdit đa dòng (xử lý `ImeEvent::Commit` ngay tại đây trước khi submit!).
    let composer_font = FontId::new(composer_font_pt, FontFamily::Name("composer".into()));
    let text_output = egui::TextEdit::multiline(&mut state.draft.text)
        .id(editor_id)
        .font(composer_font)
        .desired_rows(4)
        .desired_width(f32::INFINITY)
        .hint_text("Nhập hành động, lời thoại hoặc suy nghĩ (Ctrl+Enter để gửi)...")
        .show(ui);

    if text_output.response.has_focus() {
        *focus = FocusedEditorKind::Composer;
    } else if *focus == FocusedEditorKind::Composer && text_output.response.lost_focus() {
        *focus = FocusedEditorKind::None;
        state.ime.reset();
    }

    if text_output.response.lost_focus() {
        state.ime.composing = false;
    }

    if text_output.response.changed() {
        let cursor_idx = text_output.cursor_range.map(|range| range.primary.index.0);
        state.draft.cursor_char_idx = cursor_idx;
        state.undo_stack.record(state.draft.clone());
    }

    // 5. Hàng nút điều khiển + gửi lượt SAU khi `TextEdit` đã commit xong IME.
    let mut action = ComposerOutputAction::None;
    ui.horizontal(|ui| {
        if state.ime.composing {
            ui.weak(format!("Đang gõ IME: {}", state.ime.preedit_text));
        } else if let Some(since) = state.busy_since {
            let waited = since.elapsed().as_secs();
            let hint = if waited >= 90 {
                " · máy chủ đang chậm, có thể bấm Hủy lượt để gõ lại"
            } else {
                ""
            };
            ui.label(
                RichText::new(format!("Thiên đạo đang cân nhắc… {}s{}", waited, hint)).strong(),
            );
        } else if let Some(notice) = &state.status_notice {
            ui.weak(notice);
        } else {
            ui.weak("Phím tắt: Ctrl+Enter gửi · Ctrl+Z/Y hoàn tác cả tag");
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let can_send =
                !state.busy && !state.ime.composing && !state.draft.text.trim().is_empty();
            let send_clicked = ui.add_enabled(can_send, egui::Button::new("Gửi")).clicked();

            if state.busy
                && ui
                    .add(egui::Button::new(RichText::new("Hủy lượt").strong()))
                    .on_hover_text("Dừng lượt đang chờ và trả lại nội dung vừa gõ để sửa")
                    .clicked()
            {
                action = ComposerOutputAction::CancelTurn;
            }

            if (submit_requested || send_clicked) && !state.draft.text.trim().is_empty() {
                action = ComposerOutputAction::Submit(state.draft.clone());
            }
        });
    });

    action
}
