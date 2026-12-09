//! Hộp thoại thông báo **có bản mới** (T69, US19).
//!
//! Nguyên tắc notify-only của `.plan/05` mục 10 được cưỡng chế ngay trong kiểu dữ
//! liệu: hộp thoại này **không** có nhánh nào tải tệp, giải nén, ghi đè binary hay
//! sửa `Cargo.lock`. Nó chỉ hiển thị phiên bản đang chạy, phiên bản công bố, ghi chú
//! phát hành và ba lựa chọn: mở trang tải, bỏ qua phiên bản này, để sau.
//!
//! Việc lưu `skipped_update_version` **không** xảy ra ở đây — hộp thoại chỉ trả về
//! `UpdateDialogAction::SkipVersion` để `app.rs` gọi `preferences` (do agent khác
//! sở hữu). Nhờ vậy module này không phụ thuộc vào tầng lưu trữ.

use eframe::egui;
use semver::Version;

use crate::domain::app_meta::{APP_VERSION, ReleaseInfo};
use crate::platform::external_links::is_openable_url;
use crate::platform::updater::UpdateCheckOutcome;

/// Tiêu đề cửa sổ thông báo cập nhật.
pub const UPDATE_WINDOW_TITLE: &str = "Có bản cập nhật mới";

/// Định danh ổn định cho `egui` memory và cho test.
pub const UPDATE_WINDOW_ID: &str = "update_dialog";

/// Câu khẳng định notify-only, hiển thị cố định trong hộp thoại.
pub const NOTIFY_ONLY_NOTICE_VI: &str =
    "Ứng dụng chỉ thông báo và không tự tải, không tự cài đặt, không ghi đè tệp nào.";

/// Nhãn nút mở trang tải.
pub const OPEN_DOWNLOAD_LABEL: &str = "Mở trang tải";

/// Nhãn nút bỏ qua đúng phiên bản đang công bố.
pub const SKIP_VERSION_LABEL: &str = "Bỏ qua phiên bản này";

/// Nhãn nút nhắc lại sau.
pub const REMIND_LATER_LABEL: &str = "Để sau";

/// Hành động do hộp thông báo cập nhật phát ra.
///
/// Không biến thể nào tự ghi preferences hay tải tệp; `app.rs` là nơi duy nhất
/// thực thi hiệu ứng phụ.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateDialogAction {
    /// Không có gì xảy ra trong khung hình này.
    #[default]
    None,
    /// Đóng hộp thoại và chơi tiếp — không đánh dấu bỏ qua.
    Close,
    /// Mở trang tải bằng trình duyệt ngoài (đã qua allow-list `http`/`https`).
    OpenDownloadPage(String),
    /// Người chơi bỏ qua đúng phiên bản này; `app.rs` lưu vào preferences.
    SkipVersion(Version),
    /// Nhắc lại ở lần khởi động sau (giữ nguyên `skipped_update_version`).
    RemindLater,
}

impl UpdateDialogAction {
    /// `true` khi hành động này cần `app.rs` xử lý tiếp.
    pub fn is_some(&self) -> bool {
        !matches!(self, Self::None)
    }

    /// `true` khi hộp thoại phải đóng lại sau hành động này.
    pub fn closes_dialog(&self) -> bool {
        matches!(self, Self::Close | Self::SkipVersion(_) | Self::RemindLater)
    }

    /// URL cần mở, nếu đây là hành động `OpenDownloadPage`.
    pub fn download_url(&self) -> Option<&str> {
        match self {
            Self::OpenDownloadPage(url) => Some(url.as_str()),
            _ => None,
        }
    }

    /// Phiên bản bị bỏ qua, nếu đây là hành động `SkipVersion`.
    pub fn skipped_version(&self) -> Option<&Version> {
        match self {
            Self::SkipVersion(version) => Some(version),
            _ => None,
        }
    }
}

/// Trạng thái hộp thoại thông báo cập nhật.
#[derive(Debug, Clone)]
pub struct UpdateDialogState {
    open: bool,
    current_version: Version,
    release: Option<ReleaseInfo>,
    /// Câu trạng thái tiếng Việt (kể cả khi lỗi mạng — khi đó hộp không mở).
    status_vi: String,
    /// `true` khi lần kiểm tra gần nhất do người chơi chủ động bấm.
    manual: bool,
    shown_before: bool,
}

impl Default for UpdateDialogState {
    fn default() -> Self {
        Self {
            open: false,
            current_version: Version::parse(APP_VERSION).unwrap_or_else(|_| Version::new(0, 0, 0)),
            release: None,
            status_vi: String::new(),
            manual: false,
            shown_before: false,
        }
    }
}

impl UpdateDialogState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Nạp kết quả một lần kiểm tra.
    ///
    /// Hộp thoại **chỉ** mở khi `outcome.should_notify()` — tức là có bản mới hơn
    /// và phiên bản đó chưa bị người chơi bỏ qua. Mọi lỗi mạng/JSON đều rơi vào
    /// nhánh im lặng, đúng hợp đồng "lỗi cập nhật không được làm phiền người chơi".
    pub fn present(&mut self, outcome: UpdateCheckOutcome) {
        self.status_vi = outcome.status_message_vi(&self.current_version);
        self.manual = false;
        if outcome.should_notify() {
            self.release = outcome.release().cloned();
            self.open = self.release.is_some();
            return;
        }
        self.release = None;
        self.open = false;
    }

    /// Nạp kết quả kèm cờ "do người chơi chủ động kiểm tra".
    ///
    /// Lần kiểm tra thủ công vẫn không mở hộp thoại khi không có bản mới, nhưng câu
    /// trạng thái được giữ lại để Status Bar hiển thị "Bạn đang dùng bản mới nhất".
    pub fn present_manual(&mut self, outcome: UpdateCheckOutcome, manual: bool) {
        self.present(outcome);
        self.manual = manual;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Chỉ vẽ cửa sổ khi hộp đang mở.
    pub fn should_render(&self) -> bool {
        self.open
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    /// Đóng hộp và xoá bản công bố đang giữ — dùng sau khi đã bỏ qua hoặc mở trang tải.
    pub fn dismiss(&mut self) {
        self.open = false;
        self.release = None;
    }

    /// Phiên bản đang chạy.
    pub fn current_version(&self) -> &Version {
        &self.current_version
    }

    /// Ghi đè phiên bản đang chạy — chỉ dùng trong test.
    pub fn set_current_version(&mut self, version: Version) {
        self.current_version = version;
    }

    /// Bản công bố đang hiển thị (chỉ có khi hộp mở).
    pub fn release(&self) -> Option<&ReleaseInfo> {
        self.release.as_ref()
    }

    /// Nhãn phiên bản mới nhất, ví dụ `v0.2.0`.
    pub fn latest_label(&self) -> Option<String> {
        self.release.as_ref().map(ReleaseInfo::version_label)
    }

    /// Nhãn phiên bản đang chạy, ví dụ `v0.1.0`.
    pub fn current_label(&self) -> String {
        format!("v{}", self.current_version)
    }

    /// Ghi chú phát hành đã rút gọn để không làm hộp thoại cao vô hạn.
    pub fn notes_vi(&self) -> Option<String> {
        let release = self.release.as_ref()?;
        let trimmed = release.notes_vi.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(truncate_chars(trimmed, MAX_NOTES_CHARS))
    }

    /// Ngày phát hành rút gọn, nếu máy chủ công bố có gửi kèm.
    pub fn published_label(&self) -> Option<String> {
        self.release.as_ref()?.published_label()
    }

    /// URL trang tải, chỉ trả về khi đã qua allow-list `http`/`https`.
    pub fn download_url(&self) -> Option<&str> {
        let url = self.release.as_ref()?.download_url.as_str();
        if is_openable_url(url) {
            Some(url)
        } else {
            None
        }
    }

    /// Câu trạng thái của lần kiểm tra gần nhất.
    pub fn status_vi(&self) -> &str {
        self.status_vi.as_str()
    }

    /// `true` khi lần kiểm tra gần nhất do người chơi chủ động bấm menu.
    pub fn is_manual(&self) -> bool {
        self.manual
    }

    /// Hành động "Mở trang tải": `None` khi URL không qua allow-list.
    pub fn open_download_action(&self) -> UpdateDialogAction {
        match self.download_url() {
            Some(url) => UpdateDialogAction::OpenDownloadPage(url.to_string()),
            None => UpdateDialogAction::None,
        }
    }

    /// Hành động "Bỏ qua phiên bản này": mang theo phiên bản đang công bố.
    pub fn skip_version_action(&self) -> UpdateDialogAction {
        match self.release.as_ref() {
            Some(release) => UpdateDialogAction::SkipVersion(release.version.clone()),
            None => UpdateDialogAction::None,
        }
    }

    /// Vẽ hộp thoại và trả về **một** hành động cho `app.rs`.
    pub fn render(&mut self, ctx: &egui::Context) -> UpdateDialogAction {
        if !self.open {
            return UpdateDialogAction::None;
        }

        let mut open = true;
        let mut action = UpdateDialogAction::None;

        let mut window = egui::Window::new(UPDATE_WINDOW_TITLE)
            .id(egui::Id::unique(UPDATE_WINDOW_ID))
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .default_width(480.0);
        if !self.shown_before {
            window = window.anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO);
        }

        window.show(ctx, |ui| {
            match self.release.as_ref() {
                Some(release) => {
                    ui.horizontal(|ui| {
                        ui.label("Bản đang dùng:");
                        ui.monospace(self.current_label());
                        ui.label("→");
                        ui.label("Bản mới:");
                        ui.strong(release.version_label());
                    });
                    if let Some(published) = self.published_label() {
                        ui.weak(format!("Phát hành ngày {published}"));
                    }
                    ui.add_space(6.0);
                    ui.separator();

                    match self.notes_vi() {
                        Some(notes) => {
                            ui.label("Ghi chú phát hành:");
                            egui::ScrollArea::vertical()
                                .id_salt("update_dialog_notes")
                                .max_height(220.0)
                                .show(ui, |ui| {
                                    ui.monospace(notes);
                                });
                        }
                        None => {
                            ui.weak("Bản phát hành này không kèm ghi chú.");
                        }
                    }
                }
                None => {
                    ui.weak("Không còn bản công bố nào để hiển thị.");
                }
            }

            ui.add_space(8.0);
            ui.separator();
            ui.weak(NOTIFY_ONLY_NOTICE_VI);

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let download = self.open_download_action();
                let can_open = download != UpdateDialogAction::None;
                if ui
                    .add_enabled(can_open, egui::Button::new(OPEN_DOWNLOAD_LABEL))
                    .on_disabled_hover_text("Trang tải chưa dùng https nên không được mở.")
                    .clicked()
                {
                    action = download;
                }
                if ui
                    .button(SKIP_VERSION_LABEL)
                    .on_hover_text("Sẽ không nhắc lại phiên bản này ở các lần khởi động sau.")
                    .clicked()
                {
                    action = self.skip_version_action();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(REMIND_LATER_LABEL).clicked() {
                        action = UpdateDialogAction::RemindLater;
                    }
                });
            });
        });

        self.shown_before = true;

        if !open {
            self.dismiss();
            return UpdateDialogAction::Close;
        }
        if action.closes_dialog() {
            self.dismiss();
        }
        action
    }
}

/// Trần ký tự cho khối ghi chú phát hành trong hộp thoại.
pub const MAX_NOTES_CHARS: usize = 2_000;

/// Cắt chuỗi theo số **ký tự** (không phải byte) để không vỡ ký tự tiếng Việt.
fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::app_meta::UpdateDecision;
    use crate::domain::app_meta::UpdateError;
    use crate::platform::updater::UpdateSource;

    fn release(version: &str) -> ReleaseInfo {
        ReleaseInfo::new(
            Version::parse(version).expect("phiên bản hợp lệ"),
            "Sửa lỗi hiển thị và thêm ghi chú phát hành.",
            "https://example.test/releases/v0.2.0",
            Some("2026-02-01T10:00:00Z".to_string()),
        )
    }

    fn newer_outcome(version: &str) -> UpdateCheckOutcome {
        UpdateCheckOutcome::from_decision(
            UpdateSource::Manifest,
            UpdateDecision::NewerAvailable(release(version)),
        )
    }

    #[test]
    fn default_state_is_closed_idle_and_silent() {
        let state = UpdateDialogState::default();
        assert!(!state.is_open());
        assert!(!state.should_render());
        assert!(state.release().is_none());
        assert_eq!(UpdateDialogAction::default(), UpdateDialogAction::None);
        assert!(!state.is_manual());
    }

    #[test]
    fn benign_outcomes_do_not_open_the_dialog() {
        for decision in [
            UpdateDecision::UpToDate,
            UpdateDecision::OlderOrEqual,
            UpdateDecision::Skipped,
            UpdateDecision::CheckDisabled,
        ] {
            let mut state = UpdateDialogState::default();
            state.present(UpdateCheckOutcome::from_decision(
                UpdateSource::Manifest,
                decision.clone(),
            ));
            assert!(
                !state.is_open(),
                "quyết định {decision:?} không được mở hộp"
            );
            assert!(state.release().is_none());
        }
    }

    #[test]
    fn network_error_and_malformed_json_stay_silent() {
        let mut state = UpdateDialogState::default();
        state.present(UpdateCheckOutcome::from_error(
            UpdateSource::Manifest,
            UpdateError::Network("kết nối bị từ chối".to_string()),
        ));
        assert!(!state.is_open());
        assert!(!state.status_vi().is_empty());

        let mut state = UpdateDialogState::default();
        state.present(UpdateCheckOutcome::from_error(
            UpdateSource::Manifest,
            UpdateError::MalformedJson("expected value at line 1".to_string()),
        ));
        assert!(!state.is_open());
    }

    #[test]
    fn newer_version_outcome_opens_the_dialog_with_the_latest_version() {
        let mut state = UpdateDialogState::default();
        state.set_current_version(Version::parse("0.1.0").unwrap());
        state.present(newer_outcome("0.2.0"));

        assert!(state.is_open());
        assert_eq!(state.latest_label().as_deref(), Some("v0.2.0"));
        assert_eq!(state.current_label(), "v0.1.0");
        assert_eq!(
            state.release().map(|r| r.version.clone()),
            Some(Version::parse("0.2.0").unwrap())
        );
        assert_eq!(state.published_label().as_deref(), Some("2026-02-01"));
        assert!(state.notes_vi().is_some());
        assert!(!state.status_vi().is_empty());
    }

    #[test]
    fn open_download_action_carries_the_url() {
        let mut state = UpdateDialogState::default();
        state.present(newer_outcome("0.2.0"));

        let action = state.open_download_action();
        assert_eq!(
            action,
            UpdateDialogAction::OpenDownloadPage(
                "https://example.test/releases/v0.2.0".to_string()
            )
        );
        assert_eq!(
            action.download_url(),
            Some("https://example.test/releases/v0.2.0")
        );
    }

    #[test]
    fn insecure_download_url_disables_the_open_button() {
        let mut state = UpdateDialogState::default();
        state.present(UpdateCheckOutcome::from_decision(
            UpdateSource::Manifest,
            UpdateDecision::NewerAvailable(ReleaseInfo::new(
                Version::parse("0.2.0").unwrap(),
                "",
                "file:///C:/Windows/System32/calc.exe",
                None,
            )),
        ));
        assert!(state.is_open());
        assert!(state.download_url().is_none());
        assert_eq!(state.open_download_action(), UpdateDialogAction::None);
        assert!(state.notes_vi().is_none());
    }

    #[test]
    fn skip_action_carries_the_announced_version() {
        let mut state = UpdateDialogState::default();
        state.present(newer_outcome("0.2.0"));
        let action = state.skip_version_action();
        assert_eq!(
            action,
            UpdateDialogAction::SkipVersion(Version::parse("0.2.0").unwrap())
        );
        assert_eq!(
            action.skipped_version(),
            Some(&Version::parse("0.2.0").unwrap())
        );
        assert!(action.closes_dialog());
    }

    #[test]
    fn dialog_stays_closed_after_close() {
        let mut state = UpdateDialogState::default();
        state.present(newer_outcome("0.2.0"));
        assert!(state.is_open());

        let ctx = egui::Context::default();
        state.close();
        assert!(!state.is_open());
        assert_eq!(state.render(&ctx), UpdateDialogAction::None);
        assert!(!state.is_open());
    }

    #[test]
    fn rendering_a_closed_dialog_is_a_no_op() {
        let mut state = UpdateDialogState::default();
        let ctx = egui::Context::default();
        assert_eq!(state.render(&ctx), UpdateDialogAction::None);
    }

    #[test]
    fn later_outcomes_replace_the_previous_release() {
        let mut state = UpdateDialogState::default();
        state.present(newer_outcome("0.2.0"));
        assert_eq!(state.latest_label().as_deref(), Some("v0.2.0"));

        state.present(UpdateCheckOutcome::from_decision(
            UpdateSource::Manifest,
            UpdateDecision::UpToDate,
        ));
        assert!(!state.is_open());
        assert!(state.release().is_none());
    }

    #[test]
    fn long_notes_are_truncated_by_characters_not_bytes() {
        let long = "ế".repeat(MAX_NOTES_CHARS + 50);
        assert_eq!(
            truncate_chars(&long, MAX_NOTES_CHARS).chars().count(),
            MAX_NOTES_CHARS + 1
        );
        assert!(truncate_chars(&long, MAX_NOTES_CHARS).ends_with('…'));
        assert_eq!(truncate_chars("ngắn", MAX_NOTES_CHARS), "ngắn");
    }

    #[test]
    fn notify_only_notice_is_always_present() {
        assert!(NOTIFY_ONLY_NOTICE_VI.contains("không tự tải"));
        assert!(NOTIFY_ONLY_NOTICE_VI.contains("không ghi đè"));
    }
}
