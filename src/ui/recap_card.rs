//! Thẻ "Nhắc lại chuyện cũ" (T70) — **panel chỉ đọc**.
//!
//! Bất biến:
//! * Mô-đun này không mở kết nối nào, không đọc/ghi `world.sqlite` lẫn
//!   `user_notes.sqlite`; mọi dữ liệu đến từ [`RecapDraft`] đã dựng sẵn.
//! * Vẽ thẻ không làm đổi `game_time_ms` hay `save_meta.revision` — không có
//!   đường nào ghi xuống đĩa từ đây.
//! * Không gọi provider ⇒ hoạt động offline.
//! * Toàn bộ chuỗi hiển thị là tiếng Việt có dấu.

use crate::engine::recap_builder::RecapDraft;
use crate::platform::appearance::FontSlotsConfig;
use crate::platform::theme_palette::ThemePalette;
use eframe::egui;

/// Id ổn định của thẻ recap (dùng cho `id_salt` / `Id::new`).
pub const RECAP_CARD_ID: &str = "recap_card";

/// Bề rộng tối thiểu để thẻ recap còn đọc được.
pub const RECAP_CARD_MIN_WIDTH: f32 = 320.0;

/// Trạng thái thẻ recap phía giao diện.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecapCardState {
    /// Thẻ có đang mở hay không.
    pub open: bool,
    /// Revision đã bị người chơi ẩn thẻ; `None` là chưa ẩn lần nào.
    pub dismissed_revision: Option<u64>,
    /// Bản nháp recap đã dựng; `None` khi chưa có gì để nhắc.
    pub recap: Option<RecapDraft>,
}

/// Hành động người chơi phát ra từ thẻ recap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecapCardAction {
    /// Không có thao tác nào.
    #[default]
    None,
    /// Ẩn thẻ cho revision hiện tại.
    Dismiss,
    /// Mở bản nhắc đầy đủ.
    OpenFullRecap,
}

impl RecapCardState {
    /// Mở thẻ với bản nháp recap cho trước.
    pub fn open_with(&mut self, recap: RecapDraft) {
        self.recap = Some(recap);
        self.open = true;
    }

    /// Đóng thẻ mà không ghi nhận ẩn theo revision.
    pub fn close(&mut self) {
        self.open = false;
    }

    /// Ẩn thẻ cho một revision cụ thể (chỉ đổi trạng thái trong bộ nhớ).
    pub fn dismiss_for(&mut self, revision: u64) {
        self.dismissed_revision = Some(revision);
        self.open = false;
    }

    /// Thẻ có nên hiện với revision đang xét hay không.
    pub fn visible_for(&self, revision: u64) -> bool {
        self.open && self.recap.is_some() && self.dismissed_revision != Some(revision)
    }
}

/// Vẽ thẻ recap; trả về hành động người chơi vừa chọn.
pub fn render_recap_card(
    ui: &mut egui::Ui,
    state: &mut RecapCardState,
    font_config: &FontSlotsConfig,
) -> RecapCardAction {
    let headline_size = font_config.story_size_pt;
    let mut action = RecapCardAction::None;

    egui::Frame::group(ui.style())
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            ui.set_min_width(RECAP_CARD_MIN_WIDTH);
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("Nhắc lại chuyện cũ").strong());
                ui.weak("bản nhắc gần nhất");
            });
            ui.separator();

            let Some(recap) = state.recap.as_ref() else {
                ui.weak("Chưa có bản nhắc nào để hiển thị.");
                return;
            };

            egui::ScrollArea::vertical()
                .id_salt(RECAP_CARD_ID)
                .max_height(220.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(&recap.summary)
                            .size(headline_size)
                            .color(ThemePalette::from_visuals(ui.visuals()).neutral),
                    );
                    ui.add_space(6.0);
                    if recap.sources.is_empty() {
                        ui.weak("Không có lượt nào đóng góp nội dung.");
                    } else {
                        ui.weak(format!("Dựa trên {} lượt gần nhất", recap.sources.len()));
                        for source in &recap.sources {
                            ui.small(format!(
                                "Lượt {} · revision {} · {}",
                                source.turn_id, source.revision, source.reason
                            ));
                        }
                    }
                });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add(egui::Button::new("Mở bản nhắc đầy đủ"))
                    .on_hover_text("Xem toàn bộ nội dung nhắc lại")
                    .clicked()
                {
                    action = RecapCardAction::OpenFullRecap;
                }
                if ui
                    .add(egui::Button::new("Ẩn thẻ này"))
                    .on_hover_text("Không hiện lại thẻ cho tới khi có lượt mới")
                    .clicked()
                {
                    action = RecapCardAction::Dismiss;
                }
            });
        });

    match action {
        RecapCardAction::Dismiss => state.close(),
        RecapCardAction::OpenFullRecap | RecapCardAction::None => {}
    }

    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::recap_builder::{RECAP_POLICY_VERSION, RecapSource};

    fn sample_draft() -> RecapDraft {
        RecapDraft {
            summary: "Lâm Phong rời sơn môn, đi về ngoại viện.".to_string(),
            sources: vec![RecapSource {
                turn_id: 12,
                revision: 12,
                reason: "lượt gần nhất".to_string(),
            }],
            policy_version: RECAP_POLICY_VERSION.to_string(),
            turn_fingerprint: 42,
        }
    }

    fn render_once(state: &mut RecapCardState) -> RecapCardAction {
        let ctx = egui::Context::default();
        let font_config = FontSlotsConfig::default();
        // Nạp font trước khi vẽ để không phụ thuộc thứ tự khởi tạo texture.
        ctx.run_ui(Default::default(), |_ui| {})
            .textures_delta
            .clear();

        let mut action = RecapCardAction::None;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            action = render_recap_card(ui, state, &font_config);
        });
        output.textures_delta.clear();
        action
    }

    #[test]
    fn render_recap_card_without_draft_does_not_panic() {
        let mut state = RecapCardState {
            open: true,
            dismissed_revision: None,
            recap: None,
        };

        let action = render_once(&mut state);
        assert_eq!(action, RecapCardAction::None);
        assert!(state.recap.is_none());
    }

    #[test]
    fn render_recap_card_with_draft_keeps_content_and_no_action() {
        let mut state = RecapCardState {
            open: true,
            dismissed_revision: None,
            recap: Some(sample_draft()),
        };

        let action = render_once(&mut state);
        assert_eq!(action, RecapCardAction::None);
        assert_eq!(
            state.recap.as_ref().map(|recap| recap.summary.as_str()),
            Some("Lâm Phong rời sơn môn, đi về ngoại viện.")
        );
    }

    #[test]
    fn recap_card_state_dismiss_and_visibility() {
        let mut state = RecapCardState::default();
        state.open_with(sample_draft());

        assert!(state.visible_for(12));
        state.dismiss_for(12);
        assert_eq!(state.dismissed_revision, Some(12));
        assert!(!state.visible_for(12));
        // Revision mới thì thẻ được phép hiện lại.
        assert!(!state.visible_for(12));
        state.open = true;
        assert!(state.visible_for(13));
    }
}
