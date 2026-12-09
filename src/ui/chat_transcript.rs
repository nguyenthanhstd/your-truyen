use egui::{FontFamily, FontId, RichText, ScrollArea, Ui};

use crate::domain::ids::{Revision, TurnId};
use crate::engine::prologue::OpeningScene;
use crate::engine::view_models::TurnView;
use crate::platform::appearance::FontSlotsConfig;
use crate::platform::theme_palette::ThemePalette;
use crate::ui::editor_history::FocusedEditorKind;
use crate::ui::narrative_renderer::render_narrative_block;

/// Hành động người chơi phát ra từ transcript (T35).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TranscriptAction {
    #[default]
    None,
    /// `[↻ Thử lại / Sửa hành động]` trên lượt cuối — tạo nhánh mới tại `revision_before`.
    RetryLastTurn,
    /// `[⑂ Phân nhánh từ lượt này]` — tạo bản lưu độc lập tại `revision_before` của lượt.
    BranchFromTurn { turn_id: TurnId, revision: Revision },
    /// `[Tải thêm lượt cũ]` — nạp trang transcript trước đó.
    LoadOlder,
}

/// Trạng thái phân trang transcript (T35).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TranscriptPaging {
    /// Còn lượt cũ hơn chưa nạp trên đĩa.
    pub has_more: bool,
    /// Đang chờ engine trả trang cũ hơn.
    pub loading: bool,
}

/// Nội dung cần vẽ trong transcript. Gom lại một struct để chữ ký không phình ra khi
/// thêm nguồn nội dung mới (cảnh mở đầu, bong bóng người chơi…).
pub struct TranscriptContent<'a> {
    /// Cảnh mở đầu dựng từ dữ liệu bản lưu; vẽ trên cùng, trước mọi lượt.
    pub opening: Option<&'a OpeningScene>,
    pub turns: &'a [TurnView],
    pub draft_preview: Option<&'a TurnView>,
}

pub fn render_transcript(
    ui: &mut Ui,
    content: TranscriptContent<'_>,
    auto_stick: bool,
    focus: &mut FocusedEditorKind,
    font_config: &FontSlotsConfig,
    paging: TranscriptPaging,
) -> (bool, TranscriptAction) {
    let TranscriptContent {
        opening,
        turns,
        draft_preview,
    } = content;
    let story_font = FontId::new(font_config.story_size_pt, FontFamily::Name("story".into()));
    let mut action = TranscriptAction::None;
    let last_turn_id = turns.last().map(|t| t.turn_id);

    let scroll_out = ScrollArea::vertical()
        .id_salt("story_transcript_scroll")
        .stick_to_bottom(auto_stick)
        .show(ui, |ui| {
            if let Some(scene) = opening {
                render_opening_scene(ui, scene, &story_font, focus);
                ui.add_space(10.0);
            }

            if turns.is_empty() && draft_preview.is_none() {
                if opening.is_none() {
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new(
                            "Chào mừng đến với Your Truyện — NT Studio Text Game.\nHãy nhập hành động ở khung bên dưới rồi nhấn Ctrl+Enter hoặc nút Gửi.",
                        )
                        .font(story_font.clone()),
                    );
                }
                return;
            }

            if paging.has_more {
                ui.horizontal(|ui| {
                    let label = if paging.loading {
                        "Đang tải lượt cũ…"
                    } else {
                        "Tải thêm lượt cũ"
                    };
                    if ui
                        .add_enabled(!paging.loading, egui::Button::new(label))
                        .clicked()
                    {
                        action = TranscriptAction::LoadOlder;
                    }
                });
                ui.separator();
            }

            for turn in turns {
                // Bong bóng của người chơi đứng **trước** khối kể chuyện, và nằm ngoài
                // `ui.group` để nhìn ra ngay ai vừa nói gì (bug 10).
                render_player_bubble(ui, &turn.player_input, &story_font, focus);
                ui.group(|ui| {
                    ui.strong(format!(
                        "Lượt {} (rev {}) — {} · {}",
                        turn.turn_id, turn.revision, turn.clock_label, turn.player_summary
                    ));
                    ui.add_space(4.0);
                    for block in &turn.blocks {
                        render_narrative_block(ui, block, &story_font, focus);
                    }
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        if Some(turn.turn_id) == last_turn_id
                            && ui
                                .small_button("↻ Thử lại / Sửa hành động")
                                .on_hover_text(
                                    "Tạo bản lưu nhánh mới ngay trước lượt này và nạp lại nội dung đã nhập.",
                                )
                                .clicked()
                        {
                            action = TranscriptAction::RetryLastTurn;
                        }
                        if ui
                            .small_button("⑂ Phân nhánh từ lượt này")
                            .on_hover_text(
                                "Tạo bản lưu độc lập tại đúng revision trước lượt này; bản lưu hiện tại giữ nguyên.",
                            )
                            .clicked()
                        {
                            action = TranscriptAction::BranchFromTurn {
                                turn_id: turn.turn_id,
                                revision: turn.revision,
                            };
                        }
                    });
                });
                ui.add_space(6.0);
            }

            // Render FinalDraftPreview if present
            if let Some(preview) = draft_preview {
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            ThemePalette::from_visuals(ui.visuals()).highlight,
                            "★ BẢN NHÁP ĐANG XỬ LÝ",
                        );
                        ui.weak(format!(
                            "(rev {}) — {}",
                            preview.revision, preview.player_summary
                        ));
                    });
                    ui.separator();
                    for block in &preview.blocks {
                        render_narrative_block(ui, block, &story_font, focus);
                    }
                });
                ui.add_space(6.0);
            }
        });

    // Chỉ dùng để quyết định có hiện nhãn "Có kết quả mới ↓" và để bật/tắt dính.
    // Việc dính do chính egui quản qua `stick_to_bottom`; giá trị này **không** được
    // ghi ngược vào ý định cuộn của người dùng (xem `layout.rs`).
    let max_offset_y = (scroll_out.content_size.y - scroll_out.inner_rect.height()).max(0.0);
    let at_bottom = scroll_out.state.clamped_offset().y + 4.0 >= max_offset_y;
    (at_bottom, action)
}

/// Bong bóng hội thoại của người chơi (bug 10): canh phải, nền riêng, nhãn "Bạn".
///
/// Lượt do hệ thống sinh (cảnh mở đầu, tự động tiến trình) không có câu người chơi gõ
/// nên `text` rỗng — khi đó không vẽ gì để transcript không có bong bóng trống.
fn render_player_bubble(
    ui: &mut Ui,
    text: &str,
    story_font: &FontId,
    focus: &mut FocusedEditorKind,
) -> egui::Rect {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return egui::Rect::NOTHING;
    }

    let palette = ThemePalette::from_visuals(ui.visuals());
    // Giới hạn 72% bề ngang để bong bóng không kéo hết dòng như một khối kể chuyện.
    let max_width = (ui.available_width() * 0.72).max(180.0);

    let bubble = ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
        ui.set_max_width(max_width);
        egui::Frame::new()
            .fill(palette.player_bubble_fill)
            .stroke(egui::Stroke::new(1.0, palette.player_bubble_edge))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::symmetric(10, 8))
            .outer_margin(egui::Margin::symmetric(0, 2))
            .show(ui, |ui| {
                // Ép lại layout dọc: khung cha đang canh phải nên nếu để mặc định chữ
                // trong bong bóng cũng bị đẩy sang phải từng dòng.
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.label(
                        RichText::new("Bạn")
                            .small()
                            .color(palette.player_bubble_label),
                    );
                    let resp = ui.add(
                        egui::Label::new(
                            RichText::new(trimmed)
                                .font(story_font.clone())
                                .color(palette.player_bubble_ink),
                        )
                        .selectable(true)
                        .wrap(),
                    );
                    if resp.clicked() {
                        *focus = FocusedEditorKind::TranscriptReadOnly;
                    }
                });
            })
            .response
            .rect
    });
    ui.add_space(4.0);
    bubble.inner
}

/// Thẻ "Mở đầu" vẽ phía trên danh sách lượt. Dùng lại `render_narrative_block` để mọi
/// block của cảnh mở đầu có đúng màu ngữ nghĩa như block trong lượt thật.
fn render_opening_scene(
    ui: &mut Ui,
    scene: &OpeningScene,
    story_font: &FontId,
    focus: &mut FocusedEditorKind,
) {
    let palette = ThemePalette::from_visuals(ui.visuals());
    ui.group(|ui| {
        ui.horizontal(|ui| {
            ui.colored_label(palette.highlight, "✦ MỞ ĐẦU");
            ui.weak(&scene.title);
        });
        ui.separator();
        for block in &scene.blocks {
            render_narrative_block(ui, block, story_font, focus);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vẽ bong bóng trong một khung rộng 600px và trả về rect của chính bong bóng.
    fn bubble_rect(text: &str) -> egui::Rect {
        let ctx = egui::Context::default();
        ctx.run_ui(Default::default(), |_ui| {})
            .textures_delta
            .clear();
        let font = FontId::proportional(14.0);
        let mut rect = egui::Rect::NOTHING;
        let mut output = ctx.run_ui(Default::default(), |ui| {
            ui.scope(|ui| {
                ui.set_max_width(600.0);
                let mut focus = FocusedEditorKind::None;
                rect = render_player_bubble(ui, text, &font, &mut focus);
            });
        });
        output.textures_delta.clear();
        rect
    }

    #[test]
    fn empty_or_blank_player_input_draws_no_bubble() {
        for text in ["", "   ", "\n\t "] {
            let rect = bubble_rect(text);
            assert!(
                rect.width() <= 0.0 && rect.height() <= 0.0,
                "lượt hệ thống sinh không được vẽ bong bóng rỗng, nhưng chiếm {rect:?}"
            );
        }
    }

    #[test]
    fn player_bubble_hugs_the_right_edge_and_stays_under_the_width_cap() {
        let rect = bubble_rect("Ta xin chào lão nhân trước cổng trấn");
        assert!(rect.width() > 0.0, "phải vẽ ra bong bóng");
        assert!(
            rect.width() <= 600.0 * 0.72 + 16.0,
            "bong bóng rộng {} vượt trần 72% của khung 600px",
            rect.width()
        );
        assert!(
            (rect.max.x - 600.0).abs() <= 2.0,
            "bong bóng phải dính mép phải của khung, nhưng mép là {}",
            rect.max.x
        );
    }
}
