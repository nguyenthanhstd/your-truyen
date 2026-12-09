//! Hộp thoại **Giới thiệu** (T69, US19).
//!
//! Hộp thoại này chỉ **đọc** metadata tĩnh từ `crate::domain::app_meta`: không mở
//! kết nối, không ghi preferences, không chạm filesystem. Mọi hiệu ứng phụ (mở
//! trình duyệt, sao chép clipboard, mở hộp kiểm tra cập nhật) đều được **trả về**
//! dưới dạng `AboutDialogAction` để `app.rs` quyết định — nhờ vậy phần vẽ giữ được
//! tính thuần khiết và test được mà không cần `egui::Context` thật.
//!
//! Chuỗi thương hiệu lấy từ `AppMeta::CURRENT`, tức là từ `crate::APP_ID` /
//! `crate::APP_NAME` / `crate::WINDOW_TITLE`, nên không có chỗ nào chép tay tên ứng
//! dụng (bất biến T69 về nhất quán thương hiệu).

use eframe::egui;

use crate::domain::app_meta::{AppMeta, LICENSE_NAME, STUDIO_NAME};
use crate::platform::external_links::is_openable_url;

/// Tiêu đề cửa sổ Giới thiệu.
pub const ABOUT_WINDOW_TITLE: &str = "Giới thiệu";

/// Định danh ổn định cho test UI và cho `egui` memory.
pub const ABOUT_WINDOW_ID: &str = "about_dialog";

/// Nhãn nút mở liên kết tới trang chủ / kho mã nguồn.
pub const OPEN_PROJECT_LINK_LABEL: &str = "Mở trang dự án";

/// Nhãn nút sao chép thông tin phiên bản (dán vào báo lỗi).
pub const COPY_VERSION_INFO_LABEL: &str = "Sao chép thông tin phiên bản";

/// Nhãn nút mở hộp kiểm tra cập nhật.
pub const CHECK_UPDATES_LABEL: &str = "Kiểm tra cập nhật…";

/// Hành động do hộp Giới thiệu phát ra. Không có nhánh nào tự ghi đĩa.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AboutDialogAction {
    /// Không có gì xảy ra trong khung hình này.
    #[default]
    None,
    /// Người chơi đóng hộp thoại (nút Đóng hoặc nút X trên thanh tiêu đề).
    Close,
    /// Mở một liên kết bằng trình duyệt ngoài. Đã qua allow-list `http`/`https`.
    OpenLink(String),
    /// Sao chép khối thông tin phiên bản vào clipboard.
    CopyVersionInfo(String),
    /// Mở hộp kiểm tra cập nhật ở chế độ thủ công.
    CheckUpdates,
}

impl AboutDialogAction {
    /// `true` khi hành động này cần `app.rs` xử lý tiếp.
    pub fn is_some(&self) -> bool {
        !matches!(self, Self::None)
    }

    /// URL cần mở, nếu đây là hành động `OpenLink`.
    pub fn link_target(&self) -> Option<&str> {
        match self {
            Self::OpenLink(url) => Some(url.as_str()),
            _ => None,
        }
    }
}

/// Trạng thái hộp thoại Giới thiệu.
///
/// Toàn bộ metadata là `Copy` nên trạng thái này rất nhẹ; nó chỉ giữ thêm phần
/// trình bày (cờ mở, thông báo phụ) để `render` không phải cấp phát lại mỗi khung.
#[derive(Debug, Clone)]
pub struct AboutDialogState {
    open: bool,
    meta: AppMeta,
    /// Dòng thông báo phụ (ví dụ "Đã sao chép…"), tự xoá khi đóng hộp.
    notice_vi: Option<String>,
    /// Đã từng vẽ ít nhất một lần — dùng để `egui` đặt cửa sổ vào giữa màn hình.
    shown_before: bool,
}

impl Default for AboutDialogState {
    fn default() -> Self {
        Self {
            open: false,
            meta: AppMeta::CURRENT,
            notice_vi: None,
            shown_before: false,
        }
    }
}

impl AboutDialogState {
    /// Trạng thái mới với metadata của bản đang chạy.
    pub fn new() -> Self {
        Self::default()
    }

    /// Mở hộp thoại và xoá thông báo phụ còn sót từ lần trước.
    pub fn open(&mut self) {
        self.open = true;
        self.notice_vi = None;
    }

    /// Đóng hộp thoại mà không đụng tới dữ liệu nào khác.
    pub fn close(&mut self) {
        self.open = false;
        self.notice_vi = None;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Metadata đang hiển thị (mặc định là bản đang chạy).
    pub fn meta(&self) -> &AppMeta {
        &self.meta
    }

    /// Thay metadata — chỉ dùng trong test hoặc khi cần mô phỏng bản khác.
    pub fn set_meta(&mut self, meta: AppMeta) {
        self.meta = meta;
    }

    /// Phiên bản hiển thị trên tiêu đề phụ, dạng `v0.1.0`.
    pub fn version_label(&self) -> String {
        self.meta.version_label()
    }

    /// Dòng thương hiệu đầy đủ: tên ứng dụng + mã ứng dụng.
    pub fn brand_line(&self) -> String {
        self.meta.brand_line()
    }

    /// Dòng ghi công tác giả / studio.
    pub fn credit_line_vi(&self) -> String {
        self.meta.credit_line_vi()
    }

    /// Nhãn nền tảng build: `Windows x86_64`…
    pub fn platform_label(&self) -> String {
        self.meta.platform_label()
    }

    /// Câu giới thiệu ngắn gọn về dự án.
    pub fn description_vi(&self) -> &'static str {
        self.meta.description_vi
    }

    /// Dòng giấy phép: `MIT` kèm liên kết tới văn bản giấy phép.
    pub fn license_line_vi(&self) -> String {
        format!("Giấy phép {LICENSE_NAME} — mã nguồn mở, dùng và sửa tự do.")
    }

    /// Các dòng thông số kỹ thuật (phiên bản, schema, protocol, rule pack, nền tảng).
    pub fn technical_lines(&self) -> Vec<String> {
        self.meta.technical_info_lines()
    }

    /// Khối văn bản đầy đủ dùng cho nút sao chép.
    pub fn version_info_text(&self) -> String {
        self.meta.version_info_text()
    }

    /// Liên kết tới trang dự án — mặc định là kho mã nguồn.
    pub fn project_url(&self) -> &'static str {
        self.meta.source_url
    }

    /// Các liên kết mở được (đã lọc qua allow-list) kèm nhãn tiếng Việt.
    pub fn openable_links(&self) -> Vec<(&'static str, &'static str)> {
        self.meta
            .link_targets()
            .into_iter()
            .filter(|(_, url)| is_openable_url(url))
            .collect()
    }

    /// Đặt thông báo phụ sau khi `app.rs` xử lý xong hành động sao chép.
    pub fn set_notice(&mut self, notice: impl Into<String>) {
        let text = notice.into();
        self.notice_vi = if text.trim().is_empty() {
            None
        } else {
            Some(text)
        };
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice_vi.as_deref()
    }

    /// Chỉ vẽ cửa sổ khi hộp đang mở — tránh `egui` giữ cửa sổ vô hình.
    pub fn should_render(&self) -> bool {
        self.open
    }

    /// Vẽ hộp thoại Giới thiệu và trả về **một** hành động cho `app.rs`.
    ///
    /// Nút X trên thanh tiêu đề được coi như nút Đóng: trạng thái tự đóng lại và
    /// phát `AboutDialogAction::Close` để bên gọi còn dọn dẹp nếu cần.
    pub fn render(&mut self, ctx: &egui::Context) -> AboutDialogAction {
        if !self.open {
            return AboutDialogAction::None;
        }

        let mut open = true;
        let mut action = AboutDialogAction::None;
        let meta = self.meta;

        let mut window = egui::Window::new(format!("{} — {}", ABOUT_WINDOW_TITLE, meta.version))
            .id(egui::Id::unique(ABOUT_WINDOW_ID))
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .default_width(460.0);
        if !self.shown_before {
            window = window.anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO);
        }

        window.show(ctx, |ui| {
            ui.heading(meta.display_name);
            ui.weak(meta.brand_line());
            ui.add_space(6.0);

            ui.label(meta.description_vi);
            ui.add_space(8.0);

            ui.separator();
            ui.label(self.credit_line_vi());
            ui.weak(format!("Studio: {STUDIO_NAME}"));
            ui.weak(format!("Phiên bản: {}", meta.version));
            ui.weak(format!("Nền tảng build: {}", self.platform_label()));

            ui.add_space(8.0);
            ui.separator();
            ui.label(self.license_line_vi());
            ui.weak(meta.copyright);

            ui.add_space(8.0);
            ui.collapsing("Thông số kỹ thuật", |ui| {
                for line in self.technical_lines() {
                    ui.monospace(line);
                }
            });

            ui.add_space(8.0);
            ui.separator();
            ui.label("Liên kết:");
            for (label, url) in self.openable_links() {
                if ui.add(egui::Link::new(label)).on_hover_text(url).clicked() {
                    action = AboutDialogAction::OpenLink(url.to_string());
                }
            }

            if let Some(notice) = self.notice_vi.clone() {
                ui.add_space(4.0);
                ui.weak(notice);
            }

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button(OPEN_PROJECT_LINK_LABEL).clicked() {
                    action = AboutDialogAction::OpenLink(self.project_url().to_string());
                }
                if ui.button(COPY_VERSION_INFO_LABEL).clicked() {
                    action = AboutDialogAction::CopyVersionInfo(self.version_info_text());
                }
                if ui.button(CHECK_UPDATES_LABEL).clicked() {
                    action = AboutDialogAction::CheckUpdates;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Đóng").clicked() {
                        action = AboutDialogAction::Close;
                    }
                });
            });
        });

        self.shown_before = true;

        if !open {
            self.close();
            return AboutDialogAction::Close;
        }
        if action == AboutDialogAction::Close {
            self.close();
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_state_is_closed_and_action_defaults_to_none() {
        let state = AboutDialogState::default();
        assert!(!state.is_open());
        assert!(!state.should_render());
        assert_eq!(AboutDialogAction::default(), AboutDialogAction::None);
        assert!(state.notice().is_none());
    }

    #[test]
    fn open_and_close_toggle_the_visibility_flag() {
        let mut state = AboutDialogState::default();
        state.open();
        assert!(state.is_open());
        assert!(state.should_render());

        state.close();
        assert!(!state.is_open());
        assert!(!state.should_render());
    }

    #[test]
    fn rendering_a_closed_dialog_is_a_no_op() {
        let mut state = AboutDialogState::default();
        let ctx = egui::Context::default();
        assert_eq!(state.render(&ctx), AboutDialogAction::None);
        assert!(!state.is_open());
    }

    #[test]
    fn version_and_platform_labels_are_not_empty() {
        let state = AboutDialogState::default();
        assert!(!state.version_label().is_empty());
        assert!(state.version_label().starts_with('v'));
        assert_eq!(
            state.version_label(),
            format!("v{}", env!("CARGO_PKG_VERSION"))
        );
        assert!(!state.platform_label().is_empty());
        assert!(!state.version_info_text().is_empty());
    }

    #[test]
    fn brand_credits_reuse_the_crate_constants() {
        let state = AboutDialogState::default();
        assert!(state.brand_line().contains(crate::APP_NAME));
        assert!(state.brand_line().contains(crate::APP_ID));
        assert!(state.credit_line_vi().contains(STUDIO_NAME));
        assert_eq!(
            state.description_vi(),
            crate::domain::app_meta::PROJECT_DESCRIPTION_VI
        );
    }

    #[test]
    fn project_link_and_openable_links_pass_the_allow_list() {
        let state = AboutDialogState::default();
        assert!(!state.project_url().is_empty());
        assert!(is_openable_url(state.project_url()));

        let links = state.openable_links();
        assert!(!links.is_empty());
        for (label, url) in links {
            assert!(!label.is_empty());
            assert!(is_openable_url(url), "liên kết không hợp lệ: {url}");
        }
    }

    #[test]
    fn license_line_mentions_the_mit_licence() {
        let state = AboutDialogState::default();
        let line = state.license_line_vi();
        assert!(line.contains(LICENSE_NAME));
        assert!(is_openable_url(crate::domain::app_meta::LICENSE_URL));
    }

    #[test]
    fn notice_is_cleared_on_reopen_and_can_be_set() {
        let mut state = AboutDialogState::default();
        state.set_notice("Đã sao chép thông tin phiên bản.");
        assert_eq!(state.notice(), Some("Đã sao chép thông tin phiên bản."));

        state.open();
        assert!(state.notice().is_none());

        state.set_notice("   ");
        assert!(state.notice().is_none());
    }

    #[test]
    fn action_helpers_report_links_and_presence() {
        let url = "https://example.test/releases";
        let action = AboutDialogAction::OpenLink(url.to_string());
        assert!(action.is_some());
        assert_eq!(action.link_target(), Some(url));

        assert!(!AboutDialogAction::None.is_some());
        assert_eq!(AboutDialogAction::Close.link_target(), None);
        assert!(AboutDialogAction::CheckUpdates.is_some());
    }
}
