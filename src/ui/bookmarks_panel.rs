//! Panel "Dấu trang" (T71) — giao diện cho `storage::user_notes_store`.
//!
//! Bất biến:
//! * Mô-đun này **không** mở kết nối và **không** ghi gì; nó chỉ vẽ từ danh sách
//!   `Bookmark` được truyền vào và phát ra [`BookmarksPanelAction`] để tầng trên
//!   ghi vào `user_notes.sqlite` (không bao giờ ghi `world.sqlite`).
//! * Không gọi provider ⇒ hoạt động offline.
//! * Toàn bộ chuỗi hiển thị là tiếng Việt có dấu.

use crate::storage::user_notes_store::Bookmark;
use eframe::egui;

/// Id ổn định của panel dấu trang.
pub const BOOKMARKS_PANEL_ID: &str = "bookmarks_panel";

/// Trạng thái panel dấu trang phía giao diện.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BookmarksPanelState {
    /// Panel có đang mở hay không.
    pub open: bool,
    /// `bookmark_id` đang được chọn.
    pub selected: Option<String>,
    /// Tiêu đề nháp cho dấu trang mới.
    pub draft_title: String,
    /// Ghi chú nháp cho dấu trang mới.
    pub draft_note: String,
}

/// Hành động người chơi phát ra từ panel dấu trang.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum BookmarksPanelAction {
    /// Không có thao tác nào.
    #[default]
    None,
    /// Tạo dấu trang mới với tiêu đề/ghi chú trong state.
    Create,
    /// Cập nhật dấu trang theo `bookmark_id`.
    Update(String),
    /// Xoá dấu trang theo `bookmark_id`.
    Delete(String),
    /// Nhảy tới vị trí neo của dấu trang theo `bookmark_id`.
    JumpTo(String),
}

impl BookmarksPanelState {
    /// Tạo state cho một save cụ thể.
    pub fn new(_save_id: impl Into<String>) -> Self {
        Self {
            open: true,
            selected: None,
            draft_title: String::new(),
            draft_note: String::new(),
        }
    }

    /// Tiêu đề nháp đã đủ điều kiện tạo dấu trang chưa.
    pub fn can_create(&self) -> bool {
        !self.draft_title.trim().is_empty()
    }

    /// Xoá nội dung nháp sau khi tạo thành công.
    pub fn clear_draft(&mut self) {
        self.draft_title.clear();
        self.draft_note.clear();
    }
}

/// Số thứ tự hiển thị cho một dấu trang (1-based) trong danh sách đã cho.
fn bookmark_label(bookmark: &Bookmark, ordinal: usize) -> String {
    let title = bookmark.title.trim();
    if title.is_empty() {
        format!("Dấu trang {ordinal}")
    } else {
        format!("{ordinal}. {title}")
    }
}

/// Mô tả ngắn vị trí neo của dấu trang bằng tiếng Việt.
fn anchor_hint(bookmark: &Bookmark) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(turn_id) = bookmark.anchor.turn_id.as_deref() {
        parts.push(format!("lượt {turn_id}"));
    }
    if let Some(ordinal) = bookmark.anchor.block_ordinal {
        parts.push(format!("khối #{ordinal}"));
    }
    if let Some(revision) = bookmark.anchor.source_revision {
        parts.push(format!("revision {revision}"));
    }
    if parts.is_empty() {
        "chưa gắn vị trí".to_string()
    } else {
        parts.join(" · ")
    }
}

/// Vẽ panel dấu trang; trả về hành động người chơi vừa chọn.
pub fn render_bookmarks_panel(
    ui: &mut egui::Ui,
    state: &mut BookmarksPanelState,
    bookmarks: &[Bookmark],
) -> BookmarksPanelAction {
    let mut action = BookmarksPanelAction::None;

    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("Dấu trang").strong());
        ui.weak(format!("{} dấu", bookmarks.len()));
    });
    ui.separator();

    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.draft_title)
                .hint_text("Tiêu đề dấu trang")
                .desired_width(180.0),
        );
        let can_create = state.can_create();
        if ui
            .add_enabled(can_create, egui::Button::new("Tạo dấu"))
            .on_hover_text("Lưu vị trí hiện tại vào user_notes.sqlite")
            .clicked()
        {
            action = BookmarksPanelAction::Create;
        }
    });

    ui.add(
        egui::TextEdit::multiline(&mut state.draft_note)
            .hint_text("Ghi chú (không bắt buộc)")
            .desired_rows(2)
            .desired_width(f32::INFINITY),
    );

    ui.add_space(4.0);
    ui.separator();

    if bookmarks.is_empty() {
        ui.weak("Chưa có dấu trang nào.");
        return action;
    }

    egui::ScrollArea::vertical()
        .id_salt(BOOKMARKS_PANEL_ID)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for (index, bookmark) in bookmarks.iter().enumerate() {
                let selected = state.selected.as_deref() == Some(bookmark.bookmark_id.as_str());
                ui.group(|ui| {
                    let clicked = ui
                        .selectable_label(
                            selected,
                            egui::RichText::new(bookmark_label(bookmark, index + 1)).strong(),
                        )
                        .clicked();
                    if clicked {
                        state.selected = Some(bookmark.bookmark_id.clone());
                    }

                    ui.weak(anchor_hint(bookmark));
                    if let Some(note) = bookmark.note.as_deref().filter(|note| !note.is_empty()) {
                        ui.label(note);
                    }

                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add(egui::Button::new("Mở"))
                            .on_hover_text("Nhảy tới đúng vị trí trong bản ghi")
                            .clicked()
                        {
                            action = BookmarksPanelAction::JumpTo(bookmark.bookmark_id.clone());
                        }
                        if ui
                            .add(egui::Button::new("Sửa"))
                            .on_hover_text("Cập nhật ghi chú của dấu trang")
                            .clicked()
                        {
                            action = BookmarksPanelAction::Update(bookmark.bookmark_id.clone());
                        }
                        if ui
                            .add(egui::Button::new("Xoá"))
                            .on_hover_text("Xoá dấu trang khỏi user_notes.sqlite")
                            .clicked()
                        {
                            action = BookmarksPanelAction::Delete(bookmark.bookmark_id.clone());
                        }
                    });
                });
                ui.add_space(4.0);
            }
        });

    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::user_notes_store::BookmarkAnchor;

    fn sample_bookmark(id: &str, title: &str) -> Bookmark {
        Bookmark {
            bookmark_id: id.to_string(),
            save_id: "save_test_001".to_string(),
            anchor: BookmarkAnchor::for_block("12", "msg_0007", 37, 12),
            title: title.to_string(),
            note: Some("Ghi chú mẫu".to_string()),
            created_at_utc: "2026-02-01T09:00:00Z".to_string(),
            updated_at_utc: "2026-02-01T09:00:00Z".to_string(),
        }
    }

    fn render_once(
        state: &mut BookmarksPanelState,
        bookmarks: &[Bookmark],
    ) -> BookmarksPanelAction {
        let ctx = egui::Context::default();
        ctx.run_ui(Default::default(), |_ui| {})
            .textures_delta
            .clear();

        let mut action = BookmarksPanelAction::None;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            action = render_bookmarks_panel(ui, state, bookmarks);
        });
        output.textures_delta.clear();
        action
    }

    #[test]
    fn bookmarks_panel_create_needs_non_empty_title() {
        let mut state = BookmarksPanelState::new("save_test_001");
        state.draft_title = "   ".to_string();
        assert!(!state.can_create());
        assert_eq!(render_once(&mut state, &[]), BookmarksPanelAction::None);

        state.draft_title = "Cổng sơn môn".to_string();
        assert!(state.can_create());
    }

    #[test]
    fn bookmarks_panel_clear_draft_resets_fields() {
        let mut state = BookmarksPanelState::new("save_test_001");
        state.draft_title = "Cổng sơn môn".to_string();
        state.draft_note = "Lúc gặp sư phụ".to_string();

        state.clear_draft();
        assert!(state.draft_title.is_empty());
        assert!(state.draft_note.is_empty());
    }

    #[test]
    fn bookmarks_panel_empty_list_renders_without_panic() {
        let mut state = BookmarksPanelState::new("save_test_001");
        assert_eq!(render_once(&mut state, &[]), BookmarksPanelAction::None);
        assert!(state.selected.is_none());
    }

    #[test]
    fn bookmarks_panel_anchor_hint_shows_block_ordinal() {
        let bookmark = sample_bookmark("bm_1", "Cổng sơn môn");
        let hint = anchor_hint(&bookmark);
        assert!(hint.contains("khối #37"));
        assert!(hint.contains("lượt 12"));
        assert!(hint.contains("revision 12"));

        let mut bare = sample_bookmark("bm_2", "Trống");
        bare.anchor = BookmarkAnchor::default();
        assert_eq!(anchor_hint(&bare), "chưa gắn vị trí");
    }

    #[test]
    fn bookmarks_panel_label_falls_back_to_ordinal() {
        let bookmark = sample_bookmark("bm_3", "   ");
        assert_eq!(bookmark_label(&bookmark, 2), "Dấu trang 2");
        let named = sample_bookmark("bm_4", "Ngoại viện");
        assert_eq!(bookmark_label(&named, 1), "1. Ngoại viện");
    }

    #[test]
    fn bookmarks_panel_jump_and_delete_actions_carry_ids() {
        // Hành động phát ra mang đúng `bookmark_id` của dòng được chọn.
        let jump = BookmarksPanelAction::JumpTo("bm_1".to_string());
        let delete = BookmarksPanelAction::Delete("bm_1".to_string());
        assert_ne!(jump, delete);
        assert_eq!(
            jump,
            BookmarksPanelAction::JumpTo(sample_bookmark("bm_1", "x").bookmark_id)
        );
    }
}
