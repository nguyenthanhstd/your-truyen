use egui::{CentralPanel, Panel, ScrollArea};

use crate::engine::events::TurnPhase;
use crate::engine::view_models::AppViewModel;
use crate::platform::appearance::FontSlotsConfig;
use crate::ui::chat_transcript::{TranscriptAction, TranscriptPaging};
use crate::ui::composer::{ComposerOutputAction, ComposerState, render_composer};
use crate::ui::editor_history::FocusedEditorKind;
use crate::ui::presets::{LayoutPresetId, SplitterRatios, compute_panel_widths};
use crate::ui::progress_panel::{ProgressPanelAction, ProgressPanelState, render_progress_panel};

/// Kết quả một khung hình của workspace: hành động từ Composer, từ transcript (T35)
/// và từ panel log tiến trình (T48).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkspaceOutput {
    pub composer: ComposerOutputAction,
    pub transcript: TranscriptAction,
    pub progress: ProgressPanelAction,
    /// Người chơi bấm `+` trên panel trạng thái để cộng điểm thuộc tính.
    pub attribute_spend: Option<crate::ui::status_panel::AttributeSpendClick>,
}

pub const WIDE_LAYOUT_MIN_WIDTH: f32 = 1200.0;
pub const MIN_CHAT_WIDTH: f32 = 480.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NarrowPanelTab {
    Story,
    StatusAndInventory,
    ProgressLog,
}

#[derive(Debug, Clone)]
pub struct LayoutState {
    pub left_drawer_open: bool,
    pub right_drawer_open: bool,
    pub narrow_tab: NarrowPanelTab,
    pub auto_stick_to_bottom: bool,
    pub has_unread_below: bool,
    /// Preset bố cục đang dùng (T49).
    pub preset: LayoutPresetId,
    /// Tỷ lệ splitter người chơi kéo, tách khỏi preset để đổi preset vẫn giữ đúng gốc.
    pub splitter: SplitterRatios,
}

impl Default for LayoutState {
    fn default() -> Self {
        Self {
            left_drawer_open: false,
            right_drawer_open: false,
            narrow_tab: NarrowPanelTab::Story,
            auto_stick_to_bottom: true,
            has_unread_below: false,
            preset: LayoutPresetId::default(),
            splitter: SplitterRatios::default(),
        }
    }
}

fn render_left_panel_contents(
    ui: &mut egui::Ui,
    vm: &AppViewModel,
    used_item: &mut Option<String>,
    left_status_fraction: f32,
) -> Option<crate::ui::status_panel::AttributeSpendClick> {
    let mut attribute_spend = None;
    let avail_h = ui.available_height().max(240.0);
    // Sàn pixel thật cho panel trạng thái: `default_size` chỉ *nới* khoảng cho phép, còn
    // giá trị hiển thị lấy từ `PanelState` đã lưu trong `ctx.data` — một lần resolve lúc
    // `avail_h` nhỏ là panel kẹt ở 115 px suốt phiên, đẩy các thanh máu xuống dưới đường
    // gấp và người chơi tưởng chúng bị xoá (NHAT-KY 145). Sàn phải đủ cho tên + 3 thanh
    // + Tuổi + Cảnh giới/Vị trí + Tu vi, tức khoảng 260 px.
    const STATUS_PANEL_MIN_PX: f32 = 260.0;
    Panel::top("left_status_panel")
        .resizable(true)
        .default_size((avail_h * left_status_fraction).max(STATUS_PANEL_MIN_PX))
        .min_size(STATUS_PANEL_MIN_PX)
        .show(ui, |ui| {
            ScrollArea::vertical()
                .id_salt("status_panel_scroll")
                .show(ui, |ui| {
                    ui.heading("Trạng thái");
                    ui.separator();
                    match &vm.status_panel {
                        Some(panel) => {
                            attribute_spend =
                                crate::ui::status_panel::render_status_body(ui, panel);
                        }
                        None if vm.active_save.is_some() => {
                            ui.weak("Đang đọc trạng thái tại revision hiện tại…");
                        }
                        None => {
                            ui.weak("Chưa tải nhân vật.");
                        }
                    }
                });
        });

    CentralPanel::default().show(ui, |ui| match &vm.status_panel {
        Some(panel) => {
            if let Some(item) = crate::ui::inventory_panel::render_inventory_panel(ui, panel) {
                *used_item = Some(item);
            }
        }
        None => {
            ui.heading("Túi đồ");
            ui.separator();
            ui.weak("Chưa có bản lưu đang mở.");
        }
    });
    attribute_spend
}

fn render_right_panel_contents(
    ui: &mut egui::Ui,
    vm: &AppViewModel,
    progress: &mut ProgressPanelState,
    font_config: &FontSlotsConfig,
) -> ProgressPanelAction {
    // Transcript và log tiến trình là **chỉ đọc** (T43/T48): panel chỉ vẽ, mọi thao tác
    // sửa/xoá văn bản đã commit đều bị chặn ở tầng engine.
    render_progress_panel(ui, progress, vm, font_config)
}

fn render_center_chat_and_composer(
    ui: &mut egui::Ui,
    vm: &AppViewModel,
    composer: &mut ComposerState,
    layout: &mut LayoutState,
    focus: &mut FocusedEditorKind,
    font_config: &FontSlotsConfig,
    paging: TranscriptPaging,
) -> WorkspaceOutput {
    let mut out = WorkspaceOutput::default();

    Panel::bottom("composer_panel")
        .resizable(true)
        .default_size(150.0)
        .min_size(110.0)
        .show(ui, |ui| {
            out.composer = render_composer(ui, composer, focus, font_config.ui_size_pt);
        });

    CentralPanel::default().show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.heading("Diễn biến câu chuyện");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if layout.has_unread_below && ui.small_button("Có kết quả mới ↓").clicked()
                {
                    layout.auto_stick_to_bottom = true;
                    layout.has_unread_below = false;
                }
                if vm.active_phase != TurnPhase::Idle {
                    ui.weak(format!("Đang xử lý: {}", vm.active_phase));
                }
            });
        });
        ui.separator();

        if let Some(err) = &vm.last_error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("[{}] {}", err.code, err.message),
            );
            ui.separator();
        }

        let (at_bottom, transcript_action) = crate::ui::chat_transcript::render_transcript(
            ui,
            crate::ui::chat_transcript::TranscriptContent {
                opening: vm.opening_scene.as_ref(),
                turns: &vm.turns,
                draft_preview: vm.draft_preview.as_ref(),
            },
            layout.auto_stick_to_bottom,
            focus,
            font_config,
            paging,
        );
        out.transcript = transcript_action;
        // `auto_stick_to_bottom` là **ý định của người dùng**, không phải trạng thái
        // dò lại được: `stick_to_bottom(true)` để egui tự nhả dính khi người chơi lăn
        // lên và tự dính lại khi họ lăn về đáy. Trước đây gán `= at_bottom` ở đây khiến
        // app tự bật lại dính sau mỗi khung (tính bằng `max_offset` của khung trước),
        // đúng triệu chứng "kéo lên nhưng tự giật xuống" mà người test báo.
        // Chỉ nhãn "Có kết quả mới" phụ thuộc vị trí thật.
        if at_bottom {
            layout.has_unread_below = false;
        }

        // Kết quả truy vấn phụ (giả định/ngoài truyện) — hiển thị tách khỏi transcript vì
        // nó KHÔNG phải lượt đã commit (`.plan/21`, T65/T66).
        if let Some(aux) = &vm.auxiliary_result {
            ui.separator();
            ui.group(|ui| {
                ui.horizontal(|ui| {
                    ui.strong(format!("⟡ {}", aux.scope_label));
                    ui.weak("chỉ để tham khảo — chưa ghi vào truyện");
                });
                ui.separator();
                let story_font = egui::FontId::proportional(font_config.story_size_pt);
                for block in &aux.blocks {
                    crate::ui::narrative_renderer::render_narrative_block(
                        ui,
                        block,
                        &story_font,
                        focus,
                    );
                }
            });
        }
    });

    out
}

/// Vẽ toàn bộ workspace. 8 tham số là chủ ý: đây là điểm vào duy nhất của layout,
/// gom thêm struct chỉ khiến `app.rs` phải dựng thêm một lớp trung gian vô nghĩa.
#[allow(clippy::too_many_arguments)]
pub fn render_workspace_layout(
    ui: &mut egui::Ui,
    vm: &AppViewModel,
    composer: &mut ComposerState,
    layout: &mut LayoutState,
    focus: &mut FocusedEditorKind,
    font_config: &FontSlotsConfig,
    used_item: &mut Option<String>,
    progress: &mut ProgressPanelState,
    paging: TranscriptPaging,
) -> WorkspaceOutput {
    let viewport_width = ui.available_width();
    let widths = compute_panel_widths(viewport_width, layout.preset.spec(), layout.splitter);
    let is_wide = widths.wide;
    let mut progress_action = ProgressPanelAction::None;
    let mut attribute_spend: Option<crate::ui::status_panel::AttributeSpendClick> = None;

    if is_wide {
        let left_resp = Panel::left("left_panel")
            .resizable(true)
            .default_size(widths.left)
            .min_size(widths.side_min())
            .show(ui, |ui| {
                attribute_spend = render_left_panel_contents(
                    ui,
                    vm,
                    used_item,
                    layout.splitter.effective_left_status(),
                );
            });
        // Ghi lại tỷ lệ người chơi vừa kéo để T51 lưu được vào preferences.
        if viewport_width > 0.0 {
            let ratio = (left_resp.response.rect.width() / viewport_width).clamp(0.10, 0.45);
            if (ratio - layout.splitter.left).abs() > 0.002 {
                layout.splitter.left = ratio;
            }
        }

        if widths.right_visible {
            let right_resp = Panel::right("right_log")
                .resizable(true)
                .default_size(widths.right)
                .min_size(widths.side_min())
                .show(ui, |ui| {
                    progress_action = render_right_panel_contents(ui, vm, progress, font_config);
                });
            if viewport_width > 0.0 {
                let ratio = (right_resp.response.rect.width() / viewport_width).clamp(0.10, 0.45);
                if (ratio - layout.splitter.right).abs() > 0.002 {
                    layout.splitter.right = ratio;
                }
            }
        }

        let mut out = CentralPanel::default()
            .show(ui, |ui| {
                render_center_chat_and_composer(
                    ui,
                    vm,
                    composer,
                    layout,
                    focus,
                    font_config,
                    paging,
                )
            })
            .inner;
        out.progress = progress_action;
        out.attribute_spend = attribute_spend;
        return out;
    }

    // Viewport hẹp (< 1.200 px): giữ cột chat >= 480 px bằng tab/drawer.
    Panel::top("narrow_tabs_bar").show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut layout.narrow_tab, NarrowPanelTab::Story, "Câu chuyện");
            ui.selectable_value(
                &mut layout.narrow_tab,
                NarrowPanelTab::StatusAndInventory,
                "Nhân vật & Túi",
            );
            ui.selectable_value(
                &mut layout.narrow_tab,
                NarrowPanelTab::ProgressLog,
                "Tiến trình",
            );
        });
    });

    let mut out = CentralPanel::default()
        .show(ui, |ui| match layout.narrow_tab {
            NarrowPanelTab::Story => render_center_chat_and_composer(
                ui,
                vm,
                composer,
                layout,
                focus,
                font_config,
                paging,
            ),
            NarrowPanelTab::StatusAndInventory => {
                attribute_spend = render_left_panel_contents(
                    ui,
                    vm,
                    used_item,
                    layout.splitter.effective_left_status(),
                );
                WorkspaceOutput::default()
            }
            NarrowPanelTab::ProgressLog => {
                progress_action = render_right_panel_contents(ui, vm, progress, font_config);
                WorkspaceOutput::default()
            }
        })
        .inner;
    out.progress = progress_action;
    out.attribute_spend = attribute_spend;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::presets::{LayoutPresetId, SplitterRatios, compute_panel_widths};

    #[test]
    fn default_state_is_balanced_preset() {
        let state = LayoutState::default();
        assert_eq!(state.preset, LayoutPresetId::Balanced);
        assert_eq!(
            state.splitter,
            SplitterRatios::from_preset(LayoutPresetId::Balanced)
        );
    }

    #[test]
    fn ldpi_wide_viewport_keeps_quarter_layout() {
        let state = LayoutState::default();
        let widths = compute_panel_widths(1920.0, state.preset.spec(), state.splitter);
        assert!(widths.wide);
        assert!((widths.left - 480.0).abs() < 1.0);
        assert!((widths.right - 480.0).abs() < 1.0);
        assert!((widths.center - 960.0).abs() < 1.0);
    }

    #[test]
    fn hi_dpi_wide_viewport_scales_proportionally() {
        let state = LayoutState::default();
        let widths = compute_panel_widths(2560.0, state.preset.spec(), state.splitter);
        assert!(widths.center >= MIN_CHAT_WIDTH);
        assert!((widths.left / widths.center - 0.5).abs() < 0.02);
    }

    #[test]
    fn narrow_viewport_uses_drawer_not_side_panels() {
        let state = LayoutState::default();
        let widths = compute_panel_widths(
            WIDE_LAYOUT_MIN_WIDTH - 1.0,
            state.preset.spec(),
            state.splitter,
        );
        assert!(!widths.wide);
        assert_eq!(widths.left, 0.0);
    }

    #[test]
    fn changing_preset_keeps_other_layout_state() {
        let mut state = LayoutState {
            auto_stick_to_bottom: false,
            narrow_tab: NarrowPanelTab::ProgressLog,
            ..LayoutState::default()
        };
        state.preset = LayoutPresetId::ReadingFocus;
        state.splitter.reset(state.preset);
        assert!(!state.auto_stick_to_bottom);
        assert_eq!(state.narrow_tab, NarrowPanelTab::ProgressLog);
    }
}
