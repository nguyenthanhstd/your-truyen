//! Danh sách bản lưu, đổi tên và chuyển bản lưu (T35).
//!
//! Chỉ đọc `AppViewModel.saves` do engine trả về; mọi thao tác ghi đều đi qua
//! `UiCommand` để giữ đúng luật "UI không tự ghi đĩa".

use egui::{ScrollArea, Ui};

use crate::domain::ids::SaveId;
use crate::engine::view_models::SaveSummaryView;

/// Hành động người chơi phát ra từ panel bản lưu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavesAction {
    None,
    /// Mở bản lưu khác.
    Switch(SaveId),
    /// Đổi tên bản lưu.
    Rename {
        save_id: SaveId,
        new_title: String,
    },
    /// Nạp lại danh sách từ đĩa.
    Refresh,
}

/// Trạng thái cục bộ của panel (ô nhập tên đang sửa).
#[derive(Debug, Clone, Default)]
pub struct SavesViewState {
    /// `(save_id, buffer)` khi người chơi đang sửa tên.
    pub renaming: Option<(SaveId, String)>,
}

pub fn render_saves_panel(
    ui: &mut Ui,
    saves: &[SaveSummaryView],
    active_save_id: Option<&SaveId>,
    state: &mut SavesViewState,
) -> SavesAction {
    let mut action = SavesAction::None;

    ui.horizontal(|ui| {
        ui.heading("Bản lưu");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("↻ Nạp lại").clicked() {
                action = SavesAction::Refresh;
            }
        });
    });
    ui.separator();

    if saves.is_empty() {
        ui.weak("Chưa có bản lưu nào trên đĩa.");
        return action;
    }

    ScrollArea::vertical()
        .id_salt("saves_list_scroll")
        .show(ui, |ui| {
            for save in saves {
                let is_active = active_save_id == Some(&save.save_id);
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        let label = if is_active {
                            format!("▶ {}", save.title)
                        } else {
                            save.title.clone()
                        };
                        if ui
                            .add_enabled(!is_active, egui::Button::new(label).frame(false))
                            .on_hover_text(format!(
                                "save_id: {}\nbranch_kind: {}\nparent: {}",
                                save.save_id.as_str(),
                                save.branch_kind,
                                save.parent_save_id
                                    .as_ref()
                                    .map(|p| p.as_str())
                                    .unwrap_or("—")
                            ))
                            .clicked()
                        {
                            action = SavesAction::Switch(save.save_id.clone());
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("✎").on_hover_text("Đổi tên").clicked() {
                                state.renaming = Some((save.save_id.clone(), save.title.clone()));
                            }
                        });
                    });
                    ui.weak(format!(
                        "rev {} · {} lượt · {} · {}",
                        save.revision, save.turn_counter, save.branch_kind, save.updated_at
                    ));

                    if let Some((editing_id, mut buffer)) = state.renaming.take() {
                        if editing_id == save.save_id {
                            let mut keep = true;
                            ui.horizontal(|ui| {
                                let resp = ui.text_edit_singleline(&mut buffer);
                                let submitted = resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                let save_clicked = ui.small_button("Lưu").clicked();
                                let cancel_clicked = ui.small_button("Hủy").clicked();
                                if submitted || save_clicked {
                                    let trimmed = buffer.trim().to_string();
                                    if !trimmed.is_empty() {
                                        action = SavesAction::Rename {
                                            save_id: save.save_id.clone(),
                                            new_title: trimmed,
                                        };
                                    }
                                    keep = false;
                                } else if cancel_clicked {
                                    keep = false;
                                }
                            });
                            if keep {
                                state.renaming = Some((editing_id, buffer));
                            }
                        } else {
                            state.renaming = Some((editing_id, buffer));
                        }
                    }
                });
                ui.add_space(4.0);
            }
        });

    action
}
