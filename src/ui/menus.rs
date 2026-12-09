//! Thanh menu chính của cửa sổ game (T42 + T69).
//!
//! Module này **thuần khiết giao diện**: mọi mục menu chỉ trả về một
//! [`MenuAction`] cho `app.rs` thi hành. Không nhánh nào tự ghi đĩa, tự gọi AI hay
//! tự tạo lượt chơi — đặc biệt mục "Đã tự commit mỗi lượt" chỉ nhắc lại rằng mỗi lượt
//! đã commit trong transaction riêng nên không còn gì để ghi thêm; nó **không** snapshot
//! lượt đang chạy và **không** sinh lượt mới (`.plan/14` mục 2).
//!
//! Nhãn tiếng Việt được xuất thành hằng số để test khoá đúng chuỗi hiển thị, tránh
//! lệch dấu giữa các lần sửa.

use eframe::egui;

/// Định danh `egui` cho menu "Tệp".
pub const MENU_FILE_ID: &str = "menu_file";
/// Định danh `egui` cho menu "Chỉnh sửa".
pub const MENU_EDIT_ID: &str = "menu_edit";
/// Định danh `egui` cho menu "Hiển thị".
pub const MENU_VIEW_ID: &str = "menu_view";
/// Định danh `egui` cho menu "Trợ giúp".
pub const MENU_HELP_ID: &str = "menu_help";

/// Nhãn thanh menu cấp 1.
pub const LABEL_FILE_MENU: &str = "Tệp";
pub const LABEL_EDIT_MENU: &str = "Chỉnh sửa";
pub const LABEL_VIEW_MENU: &str = "Hiển thị";
pub const LABEL_HELP_MENU: &str = "Trợ giúp";

/// Nhãn các mục trong menu "Tệp".
pub const LABEL_NEW_SAVE: &str = "Tệp mới";
pub const LABEL_OPEN_SAVE: &str = "Mở…";
pub const LABEL_IMPORT_ZIP: &str = "Nhập ZIP…";
pub const LABEL_EXPORT_ZIP: &str = "Xuất ZIP…";
pub const LABEL_SAVE_AS: &str = "Lưu thành…";
/// Mỗi lượt commit trong transaction SQLite riêng, nên không có gì để "lưu ngay";
/// mục này chỉ trấn an người chơi về sự thật đó và báo trạng thái lượt đang chạy.
pub const LABEL_SAVE_NOW: &str = "Đã tự commit mỗi lượt";
pub const LABEL_RENAME_SAVE: &str = "Đổi tên…";
pub const LABEL_CLONE_SAVE: &str = "Nhân bản…";
pub const LABEL_EXPORT_STORY: &str = "Xuất truyện…";
pub const LABEL_RECENT_SAVES: &str = "Mở gần đây";
pub const LABEL_NO_RECENT_SAVES: &str = "Chưa có bản lưu nào";
pub const LABEL_QUIT: &str = "Thoát";

/// Nhãn các mục trong menu "Chỉnh sửa".
pub const LABEL_UNDO: &str = "Hoàn tác";
pub const LABEL_REDO: &str = "Làm lại";
pub const LABEL_CUT: &str = "Cắt";
pub const LABEL_COPY: &str = "Sao chép";
pub const LABEL_PASTE: &str = "Dán";
pub const LABEL_SELECT_ALL: &str = "Chọn tất cả";
pub const LABEL_FIND_TRANSCRIPT: &str = "Tìm trong truyện…";

/// Nhãn các mục trong menu "Hiển thị".
pub const LABEL_OPEN_SETTINGS: &str = "Cài đặt…";

/// Nhãn các mục trong menu "Trợ giúp".
pub const LABEL_OPEN_ABOUT: &str = "Giới thiệu tác giả";
pub const LABEL_CHECK_UPDATES: &str = "Kiểm tra cập nhật…";

/// Hành động do thanh menu phát ra trong một khung hình.
///
/// `None` là giá trị trung tính: không có mục nào được bấm.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MenuAction {
    /// Mở màn chơi mới.
    NewSave,
    /// Mở hộp chọn bản lưu.
    OpenSave,
    /// Nhập một gói ZIP.
    ImportZip,
    /// Xuất gói ZIP.
    ExportZip,
    /// Lưu thành tệp khác.
    SaveAs,
    /// Nhắc lại rằng mọi thay đổi đã commit trong transaction của từng lượt nên không
    /// còn gì để ghi thêm — không có phím tắt, không tạo lượt; `app.rs` chỉ cập nhật
    /// `status_message` (kèm trạng thái bận của ô soạn thảo).
    SaveNow,
    /// Đổi tên bản lưu.
    RenameSave,
    /// Nhân bản bản lưu.
    CloneSave,
    /// Xuất truyện thành tệp văn bản.
    ExportStory,
    /// Mở một bản lưu trong danh sách gần đây.
    RecentSave { save_id: String },
    /// Hoàn tác trong ô soạn thảo.
    Undo,
    /// Làm lại trong ô soạn thảo.
    Redo,
    /// Cắt đoạn đang chọn.
    Cut,
    /// Sao chép đoạn đang chọn.
    Copy,
    /// Dán từ clipboard.
    Paste,
    /// Chọn toàn bộ nội dung ô soạn thảo.
    SelectAll,
    /// Mở panel tìm kiếm trong truyện (T43).
    FindTranscript,
    /// Mở cửa sổ cài đặt.
    OpenSettings,
    /// Mở hộp thoại Giới thiệu (T69).
    OpenAbout,
    /// Mở hộp kiểm tra cập nhật (T69, chỉ thông báo).
    CheckForUpdates,
    /// Đóng ứng dụng. Không phải nhánh tự thoát: `app.rs` quyết định thứ tự tắt.
    Quit,
    /// Không có mục nào được bấm.
    #[default]
    None,
}

impl MenuAction {
    /// `true` khi không có mục nào được bấm trong khung hình này.
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}

/// Vẽ thanh menu chính.
///
/// `recent_saves` là danh sách `(save_id, display_name)` đã sắp xếp sẵn theo độ mới;
/// module này không tự sắp xếp lại và không lưu trạng thái gì.
pub fn render_menu_bar(ui: &mut egui::Ui, recent_saves: &[(String, String)]) -> MenuAction {
    let mut action = MenuAction::None;
    egui::MenuBar::new().ui(ui, |ui| {
        ui.menu_button(LABEL_FILE_MENU, |ui| {
            render_file_menu(ui, recent_saves, &mut action);
        });
        ui.menu_button(LABEL_EDIT_MENU, |ui| {
            render_edit_menu(ui, &mut action);
        });
        ui.menu_button(LABEL_VIEW_MENU, |ui| {
            render_view_menu(ui, &mut action);
        });
        ui.menu_button(LABEL_HELP_MENU, |ui| {
            render_help_menu(ui, &mut action);
        });
    });
    action
}

fn render_file_menu(ui: &mut egui::Ui, recent_saves: &[(String, String)], out: &mut MenuAction) {
    menu_item(ui, LABEL_NEW_SAVE, MenuAction::NewSave, out);
    menu_item(ui, LABEL_OPEN_SAVE, MenuAction::OpenSave, out);
    menu_item(ui, LABEL_IMPORT_ZIP, MenuAction::ImportZip, out);
    menu_item(ui, LABEL_EXPORT_ZIP, MenuAction::ExportZip, out);
    menu_item(ui, LABEL_SAVE_AS, MenuAction::SaveAs, out);
    menu_item(ui, LABEL_SAVE_NOW, MenuAction::SaveNow, out);
    ui.separator();
    menu_item(ui, LABEL_RENAME_SAVE, MenuAction::RenameSave, out);
    menu_item(ui, LABEL_CLONE_SAVE, MenuAction::CloneSave, out);
    menu_item(ui, LABEL_EXPORT_STORY, MenuAction::ExportStory, out);
    ui.separator();
    ui.menu_button(LABEL_RECENT_SAVES, |ui| {
        if recent_saves.is_empty() {
            ui.add_enabled(false, egui::Button::new(LABEL_NO_RECENT_SAVES));
        } else {
            for (save_id, display_name) in recent_saves {
                let label = format!("{display_name}  ({save_id})");
                if ui.button(label).clicked() {
                    emit(
                        out,
                        MenuAction::RecentSave {
                            save_id: save_id.clone(),
                        },
                    );
                    ui.close();
                }
            }
        }
    });
    ui.separator();
    menu_item(ui, LABEL_QUIT, MenuAction::Quit, out);
}

fn render_edit_menu(ui: &mut egui::Ui, out: &mut MenuAction) {
    menu_item(ui, LABEL_UNDO, MenuAction::Undo, out);
    menu_item(ui, LABEL_REDO, MenuAction::Redo, out);
    ui.separator();
    menu_item(ui, LABEL_CUT, MenuAction::Cut, out);
    menu_item(ui, LABEL_COPY, MenuAction::Copy, out);
    menu_item(ui, LABEL_PASTE, MenuAction::Paste, out);
    menu_item(ui, LABEL_SELECT_ALL, MenuAction::SelectAll, out);
    ui.separator();
    menu_item(ui, LABEL_FIND_TRANSCRIPT, MenuAction::FindTranscript, out);
}

/// Menu "Hiển thị" chỉ mở cửa sổ cài đặt: preset bố cục đã có nút riêng trong
/// `app.rs` nên không lặp lại ở đây để tránh hai nguồn sự thật.
fn render_view_menu(ui: &mut egui::Ui, out: &mut MenuAction) {
    menu_item(ui, LABEL_OPEN_SETTINGS, MenuAction::OpenSettings, out);
}

fn render_help_menu(ui: &mut egui::Ui, out: &mut MenuAction) {
    menu_item(ui, LABEL_OPEN_ABOUT, MenuAction::OpenAbout, out);
    menu_item(ui, LABEL_CHECK_UPDATES, MenuAction::CheckForUpdates, out);
}

fn menu_item(ui: &mut egui::Ui, label: &str, next: MenuAction, out: &mut MenuAction) {
    if ui.button(label).clicked() {
        emit(out, next);
        ui.close();
    }
}

/// Chỉ ghi nhận mục đầu tiên được bấm trong khung hình: hai menu mở đồng thời (do
/// chuyển chuột) không thể tạo hai hành động gây mâu thuẫn.
fn emit(out: &mut MenuAction, next: MenuAction) {
    if out.is_none() {
        *out = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_into_ctx(recent_saves: &[(String, String)]) -> MenuAction {
        let ctx = egui::Context::default();
        let mut action = MenuAction::None;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            action = render_menu_bar(ui, recent_saves);
        });
        output.textures_delta.clear();
        action
    }

    #[test]
    fn menus_menu_ids_are_distinct_and_non_empty() {
        let ids = [MENU_FILE_ID, MENU_EDIT_ID, MENU_VIEW_ID, MENU_HELP_ID];
        for id in ids {
            assert!(!id.trim().is_empty(), "menu id không được rỗng");
        }
        for (index, id) in ids.iter().enumerate() {
            for other in ids.iter().skip(index + 1) {
                assert_ne!(id, other, "menu id phải khác nhau: {id} vs {other}");
            }
        }
        assert_eq!(MENU_FILE_ID, "menu_file");
        assert_eq!(MENU_HELP_ID, "menu_help");
    }

    #[test]
    fn menus_labels_are_vietnamese_with_diacritics() {
        for label in [
            LABEL_FILE_MENU,
            LABEL_EDIT_MENU,
            LABEL_VIEW_MENU,
            LABEL_HELP_MENU,
            LABEL_SAVE_NOW,
            LABEL_OPEN_ABOUT,
            LABEL_CHECK_UPDATES,
            LABEL_FIND_TRANSCRIPT,
        ] {
            assert!(!label.trim().is_empty());
            assert!(!label.is_ascii(), "nhãn phải có dấu tiếng Việt: {label}");
        }
        assert_eq!(LABEL_SAVE_NOW, "Đã tự commit mỗi lượt");
        assert_eq!(LABEL_RECENT_SAVES, "Mở gần đây");
        assert_eq!(LABEL_QUIT, "Thoát");
    }

    #[test]
    fn menus_every_action_variant_is_constructible() {
        let actions = [
            MenuAction::NewSave,
            MenuAction::OpenSave,
            MenuAction::ImportZip,
            MenuAction::ExportZip,
            MenuAction::SaveAs,
            MenuAction::SaveNow,
            MenuAction::RenameSave,
            MenuAction::CloneSave,
            MenuAction::ExportStory,
            MenuAction::RecentSave {
                save_id: "save_01".to_string(),
            },
            MenuAction::Undo,
            MenuAction::Redo,
            MenuAction::Cut,
            MenuAction::Copy,
            MenuAction::Paste,
            MenuAction::SelectAll,
            MenuAction::FindTranscript,
            MenuAction::OpenSettings,
            MenuAction::OpenAbout,
            MenuAction::CheckForUpdates,
            MenuAction::Quit,
            MenuAction::None,
        ];
        assert_eq!(actions.len(), 22);
        for (index, action) in actions.iter().enumerate() {
            for other in actions.iter().skip(index + 1) {
                assert_ne!(
                    action, other,
                    "hai hành động khác nhau không được bằng nhau"
                );
            }
        }
    }

    #[test]
    fn menus_default_action_is_none() {
        assert_eq!(MenuAction::default(), MenuAction::None);
        assert!(MenuAction::default().is_none());
        assert!(!MenuAction::SaveNow.is_none());
    }

    #[test]
    fn menus_recent_save_carries_save_id() {
        let action = MenuAction::RecentSave {
            save_id: "save_abc".to_string(),
        };
        match action {
            MenuAction::RecentSave { save_id } => assert_eq!(save_id, "save_abc"),
            other => panic!("mong đợi RecentSave, nhận {other:?}"),
        }
    }

    #[test]
    fn menus_render_without_recent_saves_returns_none() {
        assert_eq!(render_into_ctx(&[]), MenuAction::None);
    }

    #[test]
    fn menus_render_with_recent_saves_returns_none_until_clicked() {
        let recent = vec![
            ("save_01".to_string(), "Bản lưu 01".to_string()),
            ("save_02".to_string(), "Bản lưu 02".to_string()),
        ];
        assert_eq!(render_into_ctx(&recent), MenuAction::None);
    }

    #[test]
    fn menus_emit_keeps_first_action_only() {
        let mut out = MenuAction::None;
        emit(&mut out, MenuAction::SaveNow);
        emit(&mut out, MenuAction::Quit);
        assert_eq!(out, MenuAction::SaveNow);
    }
}
