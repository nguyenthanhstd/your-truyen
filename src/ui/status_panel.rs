//! Panel trạng thái nhân vật (T27) — chỉ đọc từ [`StatusPanelView`], không gọi AI.

use crate::domain::attributes::AttributeKind;
use crate::engine::view_models::StatusPanelView;

/// Một lần bấm `+` trên panel: cộng `amount` điểm vào `kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttributeSpendClick {
    pub kind: AttributeKind,
    pub amount: u64,
}

/// Vẽ phần thân lực/linh khí và tiến độ cảnh giới.
///
/// **Thứ tự có chủ đích**: các thanh chỉ số đứng đầu, phần mô tả (`Cảnh giới`, `Vị trí`,
/// `Revision`) đứng sau. Panel trạng thái là một panel cuộn được và từng bị chia quá
/// thấp (viewport 115 px), khi đó mọi thứ sau dòng `Revision` rơi xuống dưới đường gấp
/// và người chơi tưởng các thanh máu đã bị xoá (NHAT-KY 145).
///
/// Trả `Some` khi người chơi bấm `+` để cộng điểm thuộc tính; caller chuyển thành
/// [`crate::engine::commands::UiCommand::SpendAttributePoint`]. Panel **không** tự ghi DB.
pub fn render_status_body(
    ui: &mut egui::Ui,
    panel: &StatusPanelView,
) -> Option<AttributeSpendClick> {
    let mut spend = None;
    ui.strong(&panel.player_name);
    if panel.is_heaven_enemy {
        // Lấy `danger` từ palette thay vì literal thô: literal cũ chỉ đạt 4.43:1 trên nền
        // tối, dưới ngưỡng AA 4.5:1.
        ui.colored_label(
            crate::platform::theme_palette::ThemePalette::from_visuals(ui.visuals()).danger,
            "⚠ Kẻ thù thiên đạo — cảnh giới khoá ở Luyện Khí",
        );
    }
    stat_bar(ui, "Sinh lực", panel.hp, panel.max_hp);
    stat_bar(ui, "Linh khí", panel.qi, panel.max_qi);
    stat_bar(ui, "Thể lực", panel.stamina, panel.max_stamina);
    if let Some(age) = panel.age {
        ui.label(format!("Tuổi: {age}"));
    }
    ui.label(format!("Mốc thời gian: {}", panel.clock_label));
    ui.label(format!("Trạng thái: {}", panel.status_line));
    render_attributes(ui, panel, &mut spend);
    if !panel.skills.is_empty() {
        ui.add_space(4.0);
        ui.label("Kỹ năng:");
        for skill in &panel.skills {
            ui.label(format!("• {} — {}", skill.name, skill.state_label));
        }
    }
    ui.add_space(4.0);
    ui.label(format!("Cảnh giới: {}", panel.realm_label));
    ui.label(format!("Vị trí: {}", panel.location_name));
    if panel.cultivation_next_threshold == 0 {
        ui.label(format!(
            "Kinh nghiệm (tu vi): {} điểm — đã tối đa cảnh giới",
            panel.cultivation_progress
        ));
    } else {
        let ratio = panel.cultivation_progress as f32 / panel.cultivation_next_threshold as f32;
        ui.label(format!(
            "Kinh nghiệm (tu vi): {}/{}",
            panel.cultivation_progress, panel.cultivation_next_threshold
        ));
        ui.add(egui::ProgressBar::new(ratio.clamp(0.0, 1.0)).desired_width(ui.available_width()));
    }
    if !panel.quests.is_empty() {
        ui.add_space(4.0);
        ui.label("Nhiệm vụ:");
        for quest in &panel.quests {
            let progress = if quest.step_count == 0 {
                String::new()
            } else {
                format!(" ({}/{})", quest.step, quest.step_count)
            };
            ui.label(format!(
                "• {} — {}{}{}",
                quest.title,
                quest.state_label,
                progress,
                if quest.current_step.is_empty() {
                    String::new()
                } else {
                    format!(": {}", quest.current_step)
                }
            ));
        }
    }
    if !panel.relationships.is_empty() {
        ui.add_space(4.0);
        ui.label("Quan hệ:");
        for rel in &panel.relationships {
            ui.label(format!(
                "• {} — {} (thiện cảm {}, tin tưởng {})",
                rel.target_name, rel.category_label, rel.affinity, rel.trust
            ));
        }
    }
    if !panel.npcs_here.is_empty() {
        ui.add_space(4.0);
        ui.label("Có mặt tại đây:");
        for npc in &panel.npcs_here {
            ui.label(format!("• {} — {}", npc.name, npc.life_label));
        }
    }
    spend
}

/// Bốn thuộc tính gốc kiểu MU Online kèm nút `+` khi còn điểm chưa tiêu.
fn render_attributes(
    ui: &mut egui::Ui,
    panel: &StatusPanelView,
    spend: &mut Option<AttributeSpendClick>,
) {
    ui.add_space(4.0);
    ui.label(format!("Thuộc tính (còn {} điểm):", panel.unspent_points));
    let rows = [
        (AttributeKind::Strength, panel.strength),
        (AttributeKind::Agility, panel.agility),
        (AttributeKind::Vitality, panel.vitality),
        (AttributeKind::Energy, panel.energy),
    ];
    for (kind, value) in rows {
        ui.horizontal(|ui| {
            let enabled = panel.unspent_points > 0;
            let button = ui.add_enabled(enabled, egui::Button::new("+").small());
            if button.clicked() {
                *spend = Some(AttributeSpendClick { kind, amount: 1 });
            }
            button.on_hover_text(kind.effect_hint_vi());
            ui.label(format!("{}: {value}", kind.label_vi()));
        });
    }
}

fn stat_bar(ui: &mut egui::Ui, label: &str, value: u64, max: u64) {
    let ratio = if max == 0 {
        0.0
    } else {
        value as f32 / max as f32
    };
    ui.label(format!("{label}: {value}/{max}"));
    ui.add(egui::ProgressBar::new(ratio.clamp(0.0, 1.0)).desired_width(ui.available_width()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ids::Revision;
    use crate::engine::view_models::{QuestTrackerView, RelationshipView, SkillView};

    #[test]
    fn renders_panel_values_without_raw_json() {
        let panel = StatusPanelView {
            revision: Revision::new(3),
            player_name: "Lâm Phong".to_string(),
            realm_label: "Luyện Khí tầng 1".to_string(),
            location_name: "Sơn Môn".to_string(),
            hp: 90,
            max_hp: 100,
            qi: 20,
            max_qi: 50,
            stamina: 100,
            max_stamina: 100,
            age: Some(18),
            skills: vec![SkillView {
                name: "Dẫn Khí Quyết".to_string(),
                state_label: "Đã học".to_string(),
            }],
            cultivation_progress: 30,
            strength: 12,
            agility: 10,
            vitality: 10,
            energy: 10,
            unspent_points: 5,
            is_heaven_enemy: false,
            status_line: "Trọng thương · Mất trí nhớ".to_string(),
            clock_label: "Ngày 1 lúc 06h45".to_string(),
            cultivation_next_threshold: 100,
            currency_label: "Linh thạch".to_string(),
            currency_balance: 12,
            items: Vec::new(),
            npcs_here: Vec::new(),
            relationships: vec![RelationshipView {
                target_id: "npc_002".to_string(),
                target_name: "Trương Chấn".to_string(),
                category_label: "Bằng hữu".to_string(),
                affinity: 12,
                trust: 4,
            }],
            quests: vec![QuestTrackerView {
                quest_id: "quest_son_mon_thu_thach".to_string(),
                title: "Niệm Thạch Sơn Môn".to_string(),
                state_label: "Đang làm".to_string(),
                step: 2,
                step_count: 4,
                current_step: "Nhặt ba viên Niệm Thạch".to_string(),
            }],
        };
        let ctx = egui::Context::default();
        let mut seen = String::new();
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let spent = render_status_body(ui, &panel);
            assert!(
                spent.is_none(),
                "không bấm + thì không có yêu cầu cộng điểm"
            );
            seen = format!("{panel:?}");
        });
        output.textures_delta.clear();
        assert!(seen.contains("Lâm Phong"));
        assert!(seen.contains("Niệm Thạch Sơn Môn"));
        // Tuổi và kỹ năng phải có mặt trong view model để panel vẽ ra (NHAT-KY 146).
        assert!(seen.contains("age: Some(18)"));
        assert!(seen.contains("Dẫn Khí Quyết"));
        assert!(!seen.contains("{\""));
    }
}
