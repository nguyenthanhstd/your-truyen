use crate::domain::outcome::NarrativeBlockKind;
use crate::engine::view_models::NarrativeBlockView;
use crate::platform::theme_palette::ThemePalette;
use crate::ui::editor_history::FocusedEditorKind;
use egui::{FontId, Label, RichText, Ui};

pub fn render_narrative_block(
    ui: &mut Ui,
    block: &NarrativeBlockView,
    story_font: &FontId,
    focus: &mut FocusedEditorKind,
) {
    // Màu theo **vai trò** lấy từ bảng rẽ nhánh theme: trước đây là hằng `from_rgb` nên
    // vẫn sáng nguyên trên nền sáng và trượt WCAG AA (test 2, NHAT-KY 133/134).
    let palette = ThemePalette::from_visuals(ui.visuals());
    let mut text_element = RichText::new(&block.text).font(story_font.clone());

    match block.kind {
        NarrativeBlockKind::Dialogue => {
            let speaker = block.speaker_label.as_deref().unwrap_or("Nhân vật");
            ui.horizontal_wrapped(|ui| {
                ui.strong(format!("{}: ", speaker));
                let resp = ui.add(Label::new(text_element).selectable(true).wrap());
                if resp.clicked() {
                    *focus = FocusedEditorKind::TranscriptReadOnly;
                }
            });
            return;
        }
        NarrativeBlockKind::Thought => {
            text_element = text_element.italics().color(palette.thought);
        }
        NarrativeBlockKind::Action => {
            // Standard narration
        }
        NarrativeBlockKind::Scene => {
            text_element = text_element.color(palette.scene);
        }
        NarrativeBlockKind::System => {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(palette.system, "[Hệ thống]");
                let resp = ui.add(Label::new(text_element).selectable(true).wrap());
                if resp.clicked() {
                    *focus = FocusedEditorKind::TranscriptReadOnly;
                }
            });
            return;
        }
        NarrativeBlockKind::Inference => {
            text_element = text_element.color(palette.inference);
        }
        NarrativeBlockKind::Hypothetical => {
            text_element = text_element.italics().color(palette.hypothetical);
        }
    }

    let resp = ui.add(Label::new(text_element).selectable(true).wrap());
    if resp.clicked() {
        *focus = FocusedEditorKind::TranscriptReadOnly;
    }
}
