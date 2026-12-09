//! Hộp nhập tên cho lệnh "Nhân bản…" (menu **Tệp**).
//!
//! Tách khỏi `app.rs` vì đây là **một** việc: vẽ hộp, trả về ý định. Không gửi lệnh,
//! không đọc `bridge`, không ghi đĩa — tầng gọi tự thi hành, nên kiểm thử headless được
//! bằng `egui::Context::default()` như `tests/editor_commands.rs`.
//!
//! ## Vì sao ô nhập phải có `Id` cố định (NHAT-KY 125)
//!
//! `egui::TextEdit` **không** có `.id()`/`.id_salt()` sẽ lấy `ui.next_auto_id()`, mà id
//! này trôi theo **thứ tự widget** trong khung hình. Khi id đổi, `Response::has_focus()`
//! và `lost_focus()` cùng trả `false` ở đúng khung hình người chơi bấm Enter — cú Enter
//! rơi vào hư không và hộp nhân bản treo im lặng, đúng hiện tượng "hỏng từng lúc" đã ghi
//! trong báo cáo test 1.
//!
//! `TextEdit::singleline` **tự `surrender_focus()` khi Enter**
//! (`egui-0.37.0/src/widgets/text_edit/builder.rs`), nên `lost_focus()` mới là tín hiệu
//! ĐÚNG để gửi, còn `has_focus()` là tín hiệu của khung hình **trước** khi egui kịp xử
//! lý phím. Vì vậy `submit` = Enter **và** (ô đang giữ focus **hoặc** vừa mất focus).

/// Id cố định của ô nhập tên bản sao. Không đổi giữa các khung hình và các lần mở hộp.
pub const CLONE_TITLE_EDIT_ID: &str = "clone_save_title";

/// Trạng thái hộp nhập tên bản sao.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClonePromptState {
    /// Tên người chơi đang gõ; khởi tạo bằng "<tên cũ> (bản sao)".
    pub title: String,
    /// Đã xin focus lần đầu chưa. Chỉ xin **một lần**: xin mỗi khung hình thì ô nhập
    /// không bao giờ mất focus và Enter bị nuốt.
    focus_requested: bool,
}

impl ClonePromptState {
    /// Mở hộp với tên gợi ý dựa trên tên bản lưu hiện tại.
    pub fn new(base_title: &str) -> Self {
        let base = base_title.trim();
        let title = if base.is_empty() {
            "Bản lưu (bản sao)".to_string()
        } else {
            format!("{base} (bản sao)")
        };
        Self {
            title,
            focus_requested: false,
        }
    }
}

/// Ý định người chơi trả về từ hộp nhân bản.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClonePromptAction {
    /// Chưa có gì.
    None,
    /// Người chơi xác nhận tên (đã `trim`, chắc chắn không rỗng).
    Submit { new_title: String },
    /// Đóng hộp mà không nhân bản.
    Cancel,
}

/// Vẽ hộp nhân bản nếu `state` là `Some`.
///
/// Trả `(còn_mở, ý_định)`. Tầng gọi phải gán `còn_mở` ngược vào `state` của mình; khi
/// `còn_mở == false` thì hộp đã đóng ở khung hình này và `state` nên được đặt `None`.
///
/// Enter và nút "Nhân bản" đi cùng **một** đường: chỉ khi tên sau `trim` không rỗng.
pub fn render_clone_prompt_window(
    ctx: &egui::Context,
    state: &mut Option<ClonePromptState>,
) -> (bool, ClonePromptAction) {
    let Some(prompt) = state.as_mut() else {
        return (false, ClonePromptAction::None);
    };
    let mut open = true;
    let mut action = ClonePromptAction::None;

    egui::Window::new("Nhân bản bản lưu")
        .id(egui::Id::unique("clone_save_prompt"))
        .collapsible(false)
        .resizable(false)
        .open(&mut open)
        .show(ctx, |ui| {
            ui.label("Tên cho bản lưu mới:");
            let resp = ui.add(
                egui::TextEdit::singleline(&mut prompt.title)
                    .id(egui::Id::unique(CLONE_TITLE_EDIT_ID))
                    .desired_width(360.0)
                    .hint_text("Tên bản lưu"),
            );
            // Xin focus đúng một lần cho mỗi lần mở hộp.
            if !prompt.focus_requested {
                resp.request_focus();
                prompt.focus_requested = true;
            }
            // Enter **do chính ô nhập** sinh ra, không phải Enter của bất kỳ widget nào khác
            // trong cửa sổ. `TextEdit::singleline` tự `surrender_focus()` khi gặp Enter, nên
            // tới đây `has_focus()` thường đã `false` và `lost_focus()` mới là tín hiệu đúng.
            //
            // **Thứ tự bắt buộc:** đọc `has_focus()`/`lost_focus()` TRƯỚC `ui.input(...)`.
            // Cả ba đều khoá ghi `Context`; gọi `has_focus()` *bên trong* closure của
            // `ui.input` sẽ tự deadlock (epaint báo "Failed to acquire RwLock write after
            // 10s") — đúng lỗi đã gặp và sửa ở đây.
            let field_has_focus = resp.has_focus() || resp.lost_focus();
            let enter_by_field = field_has_focus
                && ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.is_none());
            let trimmed = prompt.title.trim();
            let can_submit = !trimmed.is_empty();

            ui.horizontal(|ui| {
                let clicked = ui
                    .add_enabled(can_submit, egui::Button::new("Nhân bản"))
                    .clicked();
                if (clicked || enter_by_field) && can_submit {
                    action = ClonePromptAction::Submit {
                        new_title: trimmed.to_string(),
                    };
                }
                if ui.button("Huỷ").clicked() {
                    action = ClonePromptAction::Cancel;
                }
            });
            ui.weak("Bản sao giữ nguyên toàn bộ lịch sử và trạng thái hiện tại.");
        });

    if !open {
        action = ClonePromptAction::Cancel;
    }
    settle(action)
}

/// Quyết định trạng thái hộp sau khi đọc xong cử chỉ của người chơi.
///
/// Tách thành hàm thuần để kiểm thử được đường "bấm nút đóng trên tiêu đề" mà không phải
/// giả lập một cú bấm chuột vào toạ độ pixel (không ổn định giữa các theme).
fn settle(action: ClonePromptAction) -> (bool, ClonePromptAction) {
    match action {
        ClonePromptAction::None => (true, ClonePromptAction::None),
        other => (false, other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Key, Modifiers, Pos2, RawInput, Rect, Vec2};

    fn ctx_and_input() -> (egui::Context, RawInput) {
        (
            egui::Context::default(),
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 600.0))),
                ..Default::default()
            },
        )
    }

    fn frame(
        ctx: &egui::Context,
        state: &mut Option<ClonePromptState>,
        events: Vec<Event>,
    ) -> (bool, ClonePromptAction) {
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 600.0))),
            events,
            ..Default::default()
        };
        let mut out = (true, ClonePromptAction::None);
        // `run_pass` trao thẳng `&Context` của lượt vẽ. Không dùng `run_ui` + `ui.ctx()`:
        // `run_ui` đã giữ khoá ghi trên `Context` và `root_ui` lồng thêm một lần nữa sẽ
        // tự deadlock (đúng lỗi gặp khi viết test này).
        let mut output = ctx.run_pass(raw, |pass_ctx| {
            out = render_clone_prompt_window(pass_ctx, state);
        });
        // egui panic nếu bỏ `TexturesDelta` mà chưa áp; test headless không cần texture.
        output.textures_delta.clear();
        out
    }

    #[test]
    fn suggested_title_is_based_on_current_save() {
        assert_eq!(
            ClonePromptState::new("Truyện Cũ").title,
            "Truyện Cũ (bản sao)"
        );
        assert_eq!(ClonePromptState::new("   ").title, "Bản lưu (bản sao)");
    }

    #[test]
    fn enter_in_title_field_submits_with_trimmed_name() {
        let (ctx, _) = ctx_and_input();
        let mut state = Some(ClonePromptState::new("Truyện Cũ"));
        // Khung hình 1: hộp mở, xin focus.
        let (open, action) = frame(&ctx, &mut state, Vec::new());
        assert!(open);
        assert_eq!(action, ClonePromptAction::None);

        // Khung hình 2: người chơi gõ tên rồi bấm Enter.
        state.as_mut().expect("open").title = "  Truyện Mới  ".to_string();
        let (open, action) = frame(
            &ctx,
            &mut state,
            vec![Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        assert!(!open, "hộp phải đóng sau khi gửi");
        assert_eq!(
            action,
            ClonePromptAction::Submit {
                new_title: "Truyện Mới".to_string()
            }
        );
    }

    #[test]
    fn enter_does_not_submit_when_title_is_blank() {
        let (ctx, _) = ctx_and_input();
        let mut state = Some(ClonePromptState::new("Truyện Cũ"));
        let _ = frame(&ctx, &mut state, Vec::new());
        state.as_mut().expect("open").title = "   ".to_string();
        let (open, action) = frame(
            &ctx,
            &mut state,
            vec![Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        assert!(open, "tên rỗng thì hộp phải còn mở");
        assert_eq!(action, ClonePromptAction::None);
    }

    #[test]
    fn closing_the_window_reports_cancel() {
        // `egui::Window::open(&mut true)` bị hạ xuống `false` khi người chơi bấm nút đóng
        // trên tiêu đề. Hàm `settle` là nơi duy nhất quyết định đóng hộp, nên kiểm thẳng
        // quyết định đó thay vì giả lập một cú bấm chuột vào toạ độ pixel.
        assert!(!settle(ClonePromptAction::Cancel).0);
        assert!(settle(ClonePromptAction::None).0);
        assert!(
            !settle(ClonePromptAction::Submit {
                new_title: "A".to_string()
            })
            .0
        );
    }

    #[test]
    fn closed_prompt_renders_nothing() {
        let (ctx, _) = ctx_and_input();
        let mut state: Option<ClonePromptState> = None;
        let (open, action) = render_clone_prompt_window(&ctx, &mut state);
        assert!(!open);
        assert_eq!(action, ClonePromptAction::None);
    }
}
