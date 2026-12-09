use egui::{ScrollArea, TextEdit};

use crate::domain::world::NarrationPerspective;
use crate::engine::bootstrap::DifficultyPreset;
use crate::engine::view_models::WorldCreationViewModel;
use crate::ui::editor_history::FocusedEditorKind;

pub const WORLD_SETUP_WORLD_NAME_ID: &str = "world_setup_world_name";
pub const WORLD_SETUP_PLAYER_NAME_ID: &str = "world_setup_player_name";
pub const WORLD_SETUP_LORE_ID: &str = "world_setup_lore";
pub const WORLD_SETUP_TONE_ID: &str = "world_setup_tone";
pub const WORLD_SETUP_SEED_ID: &str = "world_setup_seed";

#[derive(Debug, Clone, Default)]
pub struct WorldSetupView {
    pub vm: WorldCreationViewModel,
    pub seed_input: String,
}

impl WorldSetupView {
    pub fn sync_seed_from_input(&mut self) -> Result<(), String> {
        let trimmed = self.seed_input.trim();
        if trimmed.is_empty() {
            self.vm.world_seed = None;
            return Ok(());
        }
        match trimmed.parse::<u64>() {
            Ok(seed) => {
                self.vm.world_seed = Some(seed);
                Ok(())
            }
            Err(_) => {
                let err = "Seed thế giới phải là số nguyên không âm (u64).".to_string();
                self.vm.inline_error = Some(err.clone());
                Err(err)
            }
        }
    }

    pub fn reset(&mut self) {
        self.vm.cancel();
        self.vm.world_seed = None;
        self.seed_input.clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldSetupAction {
    None,
    GeneratePreview,
    Regenerate,
    Confirm,
    Cancel,
}

const TEMPLATE_NAMES: &[&str] = &["Mặc định", "Tu Tiên Cổ Điển", "Hắc Ám Tu Chân"];

const DIFFICULTY_PRESETS: &[DifficultyPreset] = &[
    DifficultyPreset::VeryEasy,
    DifficultyPreset::Easy,
    DifficultyPreset::Normal,
    DifficultyPreset::Hard,
    DifficultyPreset::Hardcore,
];

const PERSPECTIVE_OPTIONS: &[NarrationPerspective] = &[
    NarrationPerspective::SecondPersonLimited,
    NarrationPerspective::ThirdPersonLimited,
    NarrationPerspective::ThirdPersonOmniscient,
];

pub fn render_world_setup_view(
    ui: &mut egui::Ui,
    view: &mut WorldSetupView,
    focus: &mut FocusedEditorKind,
) -> WorldSetupAction {
    let mut action = WorldSetupAction::None;
    let editable = !view.vm.is_generating && !view.vm.is_confirming;
    let mut any_text_focused = false;

    if !editable {
        ui.ctx().memory_mut(|mem| {
            for id_str in [
                WORLD_SETUP_WORLD_NAME_ID,
                WORLD_SETUP_PLAYER_NAME_ID,
                WORLD_SETUP_LORE_ID,
                WORLD_SETUP_TONE_ID,
                WORLD_SETUP_SEED_ID,
            ] {
                let id = egui::Id::unique(id_str);
                if mem.has_focus(id) {
                    mem.surrender_focus(id);
                }
            }
        });
    }

    ScrollArea::vertical()
        .id_salt("world_setup_scroll")
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Tạo thế giới mới");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(!view.vm.is_confirming, egui::Button::new("Quay lại"))
                        .clicked()
                    {
                        action = WorldSetupAction::Cancel;
                    }
                });
            });
            ui.separator();

            // Template selection chips
            ui.label("Mẫu thế giới khởi đầu:");
            ui.horizontal_wrapped(|ui| {
                for &tpl in TEMPLATE_NAMES {
                    let selected = view.vm.selected_template == tpl;
                    if ui
                        .add_enabled(editable, egui::Button::selectable(selected, tpl))
                        .clicked()
                    {
                        view.vm.select_template(tpl);
                    }
                }
            });
            ui.add_space(8.0);

            // Form inputs
            ui.label("Tên thế giới:");
            let world_name_out = ui.add_enabled(
                editable,
                TextEdit::singleline(&mut view.vm.world_name)
                    .id(egui::Id::unique(WORLD_SETUP_WORLD_NAME_ID))
                    .interactive(editable)
                    .desired_width(f32::INFINITY)
                    .hint_text("Nhập tên thế giới..."),
            );
            any_text_focused |= world_name_out.has_focus();

            ui.add_space(4.0);
            ui.label("Tên nhân vật chính:");
            let player_name_out = ui.add_enabled(
                editable,
                TextEdit::singleline(&mut view.vm.player_name)
                    .id(egui::Id::unique(WORLD_SETUP_PLAYER_NAME_ID))
                    .interactive(editable)
                    .desired_width(f32::INFINITY)
                    .hint_text("Nhập tên nhân vật chính..."),
            );
            any_text_focused |= player_name_out.has_focus();

            ui.add_space(4.0);
            ui.label("Mô tả bối cảnh / Lore:");
            let lore_out = ui.add_enabled(
                editable,
                TextEdit::multiline(&mut view.vm.lore_description)
                    .id(egui::Id::unique(WORLD_SETUP_LORE_ID))
                    .interactive(editable)
                    .desired_rows(4)
                    .desired_width(f32::INFINITY)
                    .hint_text("Mô tả bối cảnh thế giới, tông môn, linh khí..."),
            );
            any_text_focused |= lore_out.has_focus();

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label("Giọng điệu (Tone):");
                    let tone_out = ui.add_enabled(
                        editable,
                        TextEdit::singleline(&mut view.vm.tone)
                            .id(egui::Id::unique(WORLD_SETUP_TONE_ID))
                            .interactive(editable)
                            .desired_width(180.0),
                    );
                    any_text_focused |= tone_out.has_focus();
                });

                ui.vertical(|ui| {
                    ui.label("Seed thế giới (tùy chọn):");
                    let seed_out = ui.add_enabled(
                        editable,
                        TextEdit::singleline(&mut view.seed_input)
                            .id(egui::Id::unique(WORLD_SETUP_SEED_ID))
                            .interactive(editable)
                            .desired_width(180.0)
                            .hint_text("Để trống để dùng mặc định"),
                    );
                    any_text_focused |= seed_out.has_focus();
                    if seed_out.changed()
                        && let Ok(seed) = view.seed_input.trim().parse::<u64>()
                    {
                        view.vm.world_seed = Some(seed);
                    } else if seed_out.changed() && view.seed_input.trim().is_empty() {
                        view.vm.world_seed = None;
                    }
                });
            });

            ui.add_space(6.0);
            ui.label("Độ khó:");
            ui.horizontal_wrapped(|ui| {
                for &preset in DIFFICULTY_PRESETS {
                    let selected = view.vm.selected_preset == preset;
                    if ui
                        .add_enabled(
                            editable,
                            egui::Button::selectable(selected, preset.display_name()),
                        )
                        .clicked()
                    {
                        view.vm.selected_preset = preset;
                    }
                }
            });

            ui.add_space(6.0);
            ui.label("Ngôi kể:");
            ui.horizontal_wrapped(|ui| {
                for &persp in PERSPECTIVE_OPTIONS {
                    let selected = view.vm.narration_perspective == persp;
                    if ui
                        .add_enabled(
                            editable,
                            egui::Button::selectable(selected, persp.display_name()),
                        )
                        .clicked()
                    {
                        view.vm.narration_perspective = persp;
                    }
                }
            });

            ui.add_space(6.0);
            ui.add_enabled(
                editable,
                egui::Checkbox::new(&mut view.vm.use_ai_generator, "Dùng AI sinh thế giới"),
            );

            // Inline error banner (always preserves user inputs)
            if let Some(err) = &view.vm.inline_error {
                ui.add_space(6.0);
                ui.colored_label(ui.visuals().error_fg_color, format!("Lỗi: {err}"));
            }

            // Action row + spinner
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let has_preview = view.vm.preview.is_some();
                let gen_label = if has_preview {
                    "Tạo lại"
                } else {
                    "Tạo bản xem trước"
                };

                if ui
                    .add_enabled(editable, egui::Button::new(gen_label))
                    .clicked()
                {
                    action = if has_preview {
                        WorldSetupAction::Regenerate
                    } else {
                        WorldSetupAction::GeneratePreview
                    };
                }

                if ui
                    .add_enabled(!view.vm.is_confirming, egui::Button::new("Hủy"))
                    .clicked()
                {
                    action = WorldSetupAction::Cancel;
                }

                if view.vm.is_generating {
                    ui.spinner();
                    ui.label("Đang tạo bản xem trước...");
                } else if view.vm.is_confirming {
                    ui.spinner();
                    ui.label("Đang khởi tạo bản lưu...");
                }
            });

            // Preview card
            if let Some(preview) = &view.vm.preview {
                ui.add_space(10.0);
                ui.group(|ui| {
                    ui.heading("Xem trước thế giới");
                    ui.separator();
                    ui.strong(&preview.world_name);
                    ui.label(&preview.lore_summary);
                    ui.add_space(4.0);
                    ui.label(format!("Nhân vật chính: {}", preview.player_name));
                    ui.label(format!("Điểm xuất phát: {}", preview.start_location_name));
                    ui.label(format!("Số địa điểm: {}", preview.location_count));

                    if let Some(draft) = &view.vm.draft {
                        if let Some(player) = &draft.player {
                            ui.label(format!(
                                "Chỉ số khởi đầu: Sinh lực {}/{} · Linh khí {}/{}",
                                player.initial_hp,
                                player.initial_max_hp,
                                player.initial_qi,
                                player.initial_max_qi
                            ));
                        }

                        ui.add_space(4.0);
                        ui.label("Danh sách địa điểm:");
                        for loc in &draft.locations {
                            ui.label(format!(
                                "• {} (Nguy hiểm: {}/10) — {}",
                                loc.name, loc.danger_level, loc.description
                            ));
                        }
                    }

                    if !preview.unsupported_mechanisms.is_empty() {
                        ui.add_space(4.0);
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!(
                                "Cơ chế chưa hỗ trợ: {}",
                                preview.unsupported_mechanisms.join(", ")
                            ),
                        );
                    }

                    if !preview.warnings.is_empty() {
                        ui.add_space(4.0);
                        for warn in &preview.warnings {
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                format!("Cảnh báo: {warn}"),
                            );
                        }
                    }

                    ui.add_space(8.0);
                    let can_confirm =
                        !view.vm.is_confirming && !view.vm.is_generating && view.vm.draft.is_some();
                    if ui
                        .add_enabled(can_confirm, egui::Button::new("Xác nhận tạo thế giới"))
                        .clicked()
                    {
                        action = WorldSetupAction::Confirm;
                    }
                });
            }
        });

    if any_text_focused && editable {
        *focus = FocusedEditorKind::OtherTextInput;
    } else if *focus == FocusedEditorKind::OtherTextInput {
        *focus = FocusedEditorKind::None;
    }

    action
}
