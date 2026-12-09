//! Hộp thoại "Báo đọc sai" (T72) — thu thập báo cáo AI đọc sai ý người chơi.
//!
//! Bất biến:
//! * Mô-đun này **không** mở kết nối và **không** ghi gì; nó chỉ dựng nội dung
//!   báo cáo và phát ra [`MisreadReportAction`] để tầng trên ghi vào
//!   `user_notes.sqlite` (bảng `ai_misread_reports`), không bao giờ ghi `world.sqlite`.
//! * Không gọi provider ⇒ hoạt động offline.
//! * `issue_kind` chỉ nhận đúng 5 giá trị trong [`MISREAD_ISSUE_KINDS`].
//! * Toàn bộ chuỗi hiển thị là tiếng Việt có dấu.

use crate::platform::theme_palette::ThemePalette;
use eframe::egui;

/// Năm loại lỗi đọc sai được hỗ trợ — tái xuất từ `user_notes_store`.
pub const MISREAD_ISSUE_KINDS: [&str; 5] = crate::storage::user_notes_store::MISREAD_ISSUE_KINDS;

/// Id ổn định của hộp thoại báo đọc sai.
pub const MISREAD_DIALOG_ID: &str = "misread_report_dialog";

/// Nhãn tiếng Việt cho từng loại lỗi đọc sai (cùng thứ tự với [`MISREAD_ISSUE_KINDS`]).
pub const MISREAD_KIND_LABELS: [&str; 5] = [
    "Hiểu sai ý định",
    "Nhầm nhân vật hoặc vật phẩm",
    "Quên dữ kiện",
    "Nhân vật biết điều chưa được biết",
    "Lời kể lệch kết quả",
];

/// Trạng thái hộp thoại báo đọc sai.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MisreadReportState {
    /// Hộp thoại có đang mở hay không.
    pub open: bool,
    /// Loại lỗi đang chọn (một trong [`MISREAD_ISSUE_KINDS`]).
    pub issue_kind: String,
    /// Ghi chú của người chơi.
    pub note: String,
}

impl Default for MisreadReportState {
    fn default() -> Self {
        Self {
            open: false,
            issue_kind: MISREAD_ISSUE_KINDS[0].to_string(),
            note: String::new(),
        }
    }
}

impl MisreadReportState {
    /// Mở hộp thoại với loại lỗi mặc định và ghi chú rỗng.
    pub fn open_with_defaults(&mut self) {
        self.open = true;
        self.issue_kind = MISREAD_ISSUE_KINDS[0].to_string();
        self.note.clear();
    }

    /// `issue_kind` hiện tại có hợp lệ không.
    pub fn kind_is_valid(&self) -> bool {
        MISREAD_ISSUE_KINDS.contains(&self.issue_kind.as_str())
    }

    /// Ghi chú đã có nội dung chưa (bắt buộc để gửi báo cáo).
    pub fn note_is_present(&self) -> bool {
        !self.note.trim().is_empty()
    }

    /// Có được phép gửi báo cáo hay không.
    pub fn can_submit(&self) -> bool {
        self.kind_is_valid() && self.note_is_present()
    }
}

/// Hành động phát ra từ hộp thoại báo đọc sai.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MisreadReportAction {
    /// Không có thao tác nào.
    #[default]
    None,
    /// Gửi báo cáo (ghi vào `user_notes.sqlite` ở tầng trên).
    Submit,
    /// Huỷ và đóng hộp thoại.
    Cancel,
}

/// Vẽ hộp thoại báo đọc sai; trả về hành động người chơi vừa chọn.
pub fn render_misread_report_dialog(
    ui: &mut egui::Ui,
    state: &mut MisreadReportState,
) -> MisreadReportAction {
    let mut action = MisreadReportAction::None;

    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("Báo AI đọc sai").strong());
    });
    ui.weak("Báo cáo được lưu vào sổ tay riêng của bạn, không sửa dữ liệu truyện.");
    ui.separator();

    ui.horizontal_wrapped(|ui| {
        ui.label("Loại lỗi:");
        let mut chosen_index = MISREAD_ISSUE_KINDS
            .iter()
            .position(|kind| *kind == state.issue_kind)
            .unwrap_or(0);
        egui::ComboBox::from_id_salt(MISREAD_DIALOG_ID)
            .selected_text(
                MISREAD_KIND_LABELS
                    .get(chosen_index)
                    .copied()
                    .unwrap_or("Chọn loại lỗi"),
            )
            .show_ui(ui, |ui| {
                for (index, label) in MISREAD_KIND_LABELS.iter().enumerate() {
                    ui.selectable_value(&mut chosen_index, index, *label);
                }
            });
        if let Some(kind) = MISREAD_ISSUE_KINDS.get(chosen_index) {
            state.issue_kind = (*kind).to_string();
        }
    });

    ui.add_space(4.0);
    ui.label("Bạn muốn AI hiểu đúng điều gì?");
    ui.add(
        egui::TextEdit::multiline(&mut state.note)
            .hint_text("Mô tả ngắn điều bạn vừa nhập và điều AI đã hiểu sai")
            .desired_rows(4)
            .desired_width(f32::INFINITY),
    );

    if !state.note_is_present() {
        ui.colored_label(
            ThemePalette::from_visuals(ui.visuals()).warning,
            "Cần ghi chú trước khi gửi báo cáo.",
        );
    }

    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        let can_submit = state.can_submit();
        if ui
            .add_enabled(can_submit, egui::Button::new("Gửi báo cáo"))
            .on_hover_text("Lưu báo cáo vào user_notes.sqlite")
            .clicked()
        {
            action = MisreadReportAction::Submit;
        }
        if ui
            .add(egui::Button::new("Huỷ"))
            .on_hover_text("Đóng mà không gửi")
            .clicked()
        {
            action = MisreadReportAction::Cancel;
        }
    });

    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_once(state: &mut MisreadReportState) -> MisreadReportAction {
        let ctx = egui::Context::default();
        ctx.run_ui(Default::default(), |_ui| {})
            .textures_delta
            .clear();

        let mut action = MisreadReportAction::None;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            action = render_misread_report_dialog(ui, state);
        });
        output.textures_delta.clear();
        action
    }

    #[test]
    fn misread_report_defaults_and_open_reset() {
        let mut state = MisreadReportState::default();
        assert!(!state.open);
        assert_eq!(state.issue_kind, MISREAD_ISSUE_KINDS[0]);
        assert!(!state.can_submit());

        state.note = "Câu trước".to_string();
        state.issue_kind = MISREAD_ISSUE_KINDS[3].to_string();
        state.open_with_defaults();
        assert!(state.open);
        assert_eq!(state.issue_kind, MISREAD_ISSUE_KINDS[0]);
        assert!(state.note.is_empty());
    }

    #[test]
    fn misread_report_blocks_submit_when_note_empty() {
        let mut state = MisreadReportState {
            open: true,
            ..MisreadReportState::default()
        };
        assert!(state.kind_is_valid());
        assert!(!state.note_is_present());
        assert!(!state.can_submit());

        // Ghi chú chỉ toàn khoảng trắng vẫn bị coi là rỗng.
        state.note = "   \n\t".to_string();
        assert!(!state.note_is_present());
        assert_eq!(render_once(&mut state), MisreadReportAction::None);
    }

    #[test]
    fn misread_report_can_submit_with_valid_kind_and_note() {
        for kind in MISREAD_ISSUE_KINDS {
            let mut state = MisreadReportState {
                open: true,
                issue_kind: kind.to_string(),
                note: "AI hiểu sai ý tôi".to_string(),
            };
            assert!(state.can_submit(), "loại {kind} phải hợp lệ");
            assert_eq!(render_once(&mut state), MisreadReportAction::None);
            assert_eq!(state.issue_kind, kind);
        }
    }

    #[test]
    fn misread_report_rejects_unknown_kind() {
        let state = MisreadReportState {
            open: true,
            issue_kind: "khong_ton_tai".to_string(),
            note: "Có ghi chú".to_string(),
        };
        assert!(!state.kind_is_valid());
        assert!(!state.can_submit());
    }

    #[test]
    fn misread_report_kind_labels_align_with_kinds() {
        assert_eq!(MISREAD_KIND_LABELS.len(), MISREAD_ISSUE_KINDS.len());
        assert_eq!(MISREAD_DIALOG_ID, "misread_report_dialog");
        assert_eq!(
            MISREAD_ISSUE_KINDS,
            crate::storage::user_notes_store::MISREAD_ISSUE_KINDS
        );
    }
}
