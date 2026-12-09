//! Panel túi đồ (T27) — danh sách vật phẩm từ view model tại đúng revision của transcript.

use crate::engine::view_models::StatusPanelView;

/// Vẽ túi đồ + số dư tiền tệ. Trả `Some(item_def_id)` khi người chơi bấm "Dùng".
pub fn render_inventory_panel(ui: &mut egui::Ui, panel: &StatusPanelView) -> Option<String> {
    ui.heading("Túi đồ");
    ui.label(format!(
        "{}: {}",
        panel.currency_label,
        panel.currency_balance.max(0)
    ));
    ui.separator();
    if panel.items.is_empty() {
        ui.weak("Túi đồ trống.");
        return None;
    }
    let mut used = None;
    egui::ScrollArea::vertical()
        .id_salt("inventory_scroll")
        .show(ui, |ui| {
            for item in &panel.items {
                ui.horizontal(|ui| {
                    ui.label(format!("{} ×{}", item.name, item.quantity));
                    ui.weak(&item.category_label);
                    if item.usable && ui.small_button("Dùng").clicked() {
                        used = Some(item.item_def_id.clone());
                    }
                });
                if !item.description.is_empty() {
                    ui.weak(&item.description);
                }
                ui.separator();
            }
        });
    used
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ids::Revision;
    use crate::engine::view_models::InventoryItemView;

    fn panel_with(items: Vec<InventoryItemView>) -> StatusPanelView {
        StatusPanelView {
            revision: Revision::new(1),
            currency_label: "Linh thạch".to_string(),
            currency_balance: 5,
            items,
            ..Default::default()
        }
    }

    #[test]
    fn empty_inventory_reports_none() {
        let panel = panel_with(Vec::new());
        let ctx = egui::Context::default();
        let mut used = Some("x".to_string());
        let mut output = ctx.run_ui(Default::default(), |ui| {
            used = render_inventory_panel(ui, &panel);
        });
        output.textures_delta.clear();
        assert_eq!(used, None);
    }

    #[test]
    fn panel_view_has_no_raw_json() {
        let panel = panel_with(vec![InventoryItemView {
            item_def_id: "item_hoi_linh_dan".to_string(),
            name: "Hồi Linh Đan".to_string(),
            description: "Hồi máu".to_string(),
            quantity: 2,
            category_label: "Đan dược".to_string(),
            usable: true,
        }]);
        let rendered = format!("{panel:?}");
        assert!(rendered.contains("Hồi Linh Đan"));
        assert!(!rendered.contains("{\""));
    }
}
