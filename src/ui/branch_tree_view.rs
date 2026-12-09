//! Cây nhánh bản lưu (T74).
//!
//! Module thuần logic + vẽ egui: dựng rừng nhánh từ các cột lineage của bảng `save_meta`
//! (`lineage_root_id`, `parent_save_id`, `parent_revision`, `parent_turn_id`,
//! `branch_kind`, `branch_note`) rồi hiển thị thành cây.
//!
//! Hai bất biến:
//!
//! 1. **Không I/O.** Module không mở connection, không ghi đĩa. `app.rs` đọc `save_meta`
//!    rồi truyền vào [`BranchRow`]; mọi thao tác người chơi chỉ phát ra [`BranchTreeAction`].
//! 2. **Dữ liệu hỏng vẫn phải dựng xong.** Nút có `parent_save_id` trỏ tới save đã xoá trở
//!    thành gốc với `is_missing_parent = true`; nút nằm trong chu trình (không tới được từ
//!    gốc nào) được đưa phẳng vào [`BranchForest::orphans`] — không đệ quy, không treo,
//!    không tràn ngăn xếp.

use std::collections::{HashMap, HashSet};

use egui::{Color32, RichText, ScrollArea, Ui};

use crate::platform::theme_palette::ThemePalette;

/// Id egui của vùng cây nhánh.
pub const BRANCH_TREE_VIEW_ID: &str = "branch_tree";

/// `save_meta.branch_kind` của nhánh sinh ra ngay trước một lựa chọn ở lượt chơi.
pub const BRANCH_KIND_BEFORE_CHOICE: &str = "before_turn_choice";

/// `save_meta.branch_kind` của mốc người chơi chủ động lưu.
pub const BRANCH_KIND_COMMITTED_SNAPSHOT: &str = "committed_snapshot";

/// `branch_kind` của nút gốc khi dữ liệu không ghi rõ loại nhánh.
pub const BRANCH_KIND_ROOT: &str = "root";

/// Nhãn trung tính cho loại nhánh lạ **có** cha (không phải gốc).
pub const BRANCH_KIND_NEUTRAL_LABEL_VI: &str = "Nhánh";

/// Một nút trong cây nhánh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchNode {
    /// `save_meta.save_id`.
    pub save_id: String,
    /// Tiêu đề hiển thị.
    pub display_name: String,
    /// Gốc lineage mà nút thuộc về.
    pub lineage_root_id: String,
    /// Save cha; `None` khi là gốc.
    pub parent_save_id: Option<String>,
    /// Revision của save cha tại điểm rẽ nhánh.
    pub parent_revision: Option<i64>,
    /// Lượt mà nhánh rẽ ra.
    pub parent_turn_id: Option<u64>,
    /// Loại nhánh (`before_turn_choice` / `committed_snapshot` / …).
    pub branch_kind: String,
    /// Ghi chú người chơi gắn cho nhánh.
    pub branch_note: Option<String>,
    /// `true` khi `parent_save_id` trỏ tới một save đã bị xoá khỏi danh sách.
    pub is_missing_parent: bool,
    /// Các nhánh con, đã sắp xếp ổn định.
    pub children: Vec<BranchNode>,
}

/// Kết quả dựng cây từ danh sách save.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchForest {
    /// Các nút gốc (không có cha, hoặc cha đã bị xoá).
    pub roots: Vec<BranchNode>,
    /// Các nút không tới được từ gốc nào (dữ liệu chu trình), đã làm phẳng.
    pub orphans: Vec<BranchNode>,
}

/// Một dòng `save_meta` cần cho việc dựng cây.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRow {
    pub save_id: String,
    pub display_name: String,
    pub lineage_root_id: String,
    pub parent_save_id: Option<String>,
    pub parent_revision: Option<i64>,
    pub parent_turn_id: Option<u64>,
    pub branch_kind: String,
    pub branch_note: Option<String>,
}

/// Nhãn tiếng Việt cho một `branch_kind` đã biết.
///
/// Loại lạ trả về nhãn trung tính vì hàm này không biết nút có cha hay không; dùng
/// [`branch_node_label_vi`] khi đã có nút để quyết định nhãn "Gốc".
pub fn branch_kind_label_vi(kind: &str) -> &'static str {
    match kind {
        BRANCH_KIND_BEFORE_CHOICE => "Trước lựa chọn",
        BRANCH_KIND_COMMITTED_SNAPSHOT => "Mốc đã lưu",
        BRANCH_KIND_ROOT => "Gốc",
        _ => BRANCH_KIND_NEUTRAL_LABEL_VI,
    }
}

/// Nhãn tiếng Việt cho một nút: loại lạ chỉ thành "Gốc" khi nút không có cha.
pub fn branch_node_label_vi(node: &BranchNode) -> &'static str {
    match node.branch_kind.as_str() {
        BRANCH_KIND_BEFORE_CHOICE => "Trước lựa chọn",
        BRANCH_KIND_COMMITTED_SNAPSHOT => "Mốc đã lưu",
        _ if node.parent_save_id.is_none() => "Gốc",
        _ => BRANCH_KIND_NEUTRAL_LABEL_VI,
    }
}

/// Hành động người chơi phát ra từ cây nhánh.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum BranchTreeAction {
    /// Mở save trong cây.
    OpenSave { save_id: String },
    /// Đổi tên save.
    RenameSave { save_id: String },
    /// Xuất save ra tệp.
    ExportSave { save_id: String },
    /// Chọn nút (không mở save).
    SelectNode { save_id: String },
    #[default]
    None,
}

/// Trạng thái cục bộ của cây: nút đang chọn và các nút đang thu gọn.
#[derive(Debug, Clone, Default)]
pub struct BranchTreeState {
    /// `save_id` đang được chọn.
    pub selected: Option<String>,
    /// Các `save_id` đang thu gọn.
    pub collapsed: Vec<String>,
}

impl BranchTreeState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_collapsed(&self, id: &str) -> bool {
        self.collapsed.iter().any(|entry| entry == id)
    }

    pub fn toggle(&mut self, id: &str) {
        if let Some(pos) = self.collapsed.iter().position(|entry| entry == id) {
            self.collapsed.remove(pos);
        } else {
            self.collapsed.push(id.to_string());
        }
    }
}

fn sort_key(row: &BranchRow) -> (&str, &str) {
    (row.branch_kind.as_str(), row.save_id.as_str())
}

struct Frame {
    idx: usize,
    next_child: usize,
    built: Vec<BranchNode>,
}

fn node_from_row(
    row: &BranchRow,
    is_missing_parent: bool,
    children: Vec<BranchNode>,
) -> BranchNode {
    BranchNode {
        save_id: row.save_id.clone(),
        display_name: row.display_name.clone(),
        lineage_root_id: row.lineage_root_id.clone(),
        parent_save_id: row.parent_save_id.clone(),
        parent_revision: row.parent_revision,
        parent_turn_id: row.parent_turn_id,
        branch_kind: row.branch_kind.clone(),
        branch_note: row.branch_note.clone(),
        is_missing_parent,
        children,
    }
}

/// Dựng cây con từ `start` bằng vòng lặp có ngăn xếp tường minh: không đệ quy nên dữ liệu
/// sâu hay có chu trình cũng không thể treo/tràn ngăn xếp.
fn build_subtree(
    start: usize,
    rows: &[&BranchRow],
    children: &[Vec<usize>],
    missing: &[bool],
    taken: &mut HashSet<usize>,
) -> BranchNode {
    taken.insert(start);
    let mut stack = vec![Frame {
        idx: start,
        next_child: 0,
        built: Vec::new(),
    }];

    loop {
        let top = stack.len() - 1;
        let mut next = None;
        {
            let frame = &mut stack[top];
            while frame.next_child < children[frame.idx].len() {
                let child = children[frame.idx][frame.next_child];
                frame.next_child += 1;
                if !taken.contains(&child) {
                    next = Some(child);
                    break;
                }
            }
        }
        if let Some(child) = next {
            taken.insert(child);
            stack.push(Frame {
                idx: child,
                next_child: 0,
                built: Vec::new(),
            });
            continue;
        }

        let frame = stack.pop().expect("ngăn xếp dựng cây không rỗng");
        let node = node_from_row(rows[frame.idx], missing[frame.idx], frame.built);
        match stack.last_mut() {
            Some(parent) => parent.built.push(node),
            None => return node,
        }
    }
}

/// Dựng rừng nhánh từ các dòng `save_meta`.
///
/// Thứ tự luôn ổn định: sắp theo `(branch_kind, save_id)` trước khi ghép, nên cùng một
/// tập dòng ở bất kỳ thứ tự đầu vào nào đều cho ra cùng một cây.
pub fn build_branch_forest(rows: &[BranchRow]) -> BranchForest {
    let mut sorted: Vec<&BranchRow> = rows.iter().collect();
    sorted.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));
    sorted.dedup_by(|a, b| a.save_id == b.save_id);

    let index_of: HashMap<&str, usize> = sorted
        .iter()
        .enumerate()
        .map(|(index, row)| (row.save_id.as_str(), index))
        .collect();

    let mut children: Vec<Vec<usize>> = vec![Vec::new(); sorted.len()];
    let mut missing: Vec<bool> = vec![false; sorted.len()];
    let mut root_indices: Vec<usize> = Vec::new();

    for (index, row) in sorted.iter().enumerate() {
        let Some(parent) = row.parent_save_id.as_deref() else {
            root_indices.push(index);
            continue;
        };
        if parent == row.save_id {
            // Tự trỏ chính mình: không phải gốc, sẽ rơi vào `orphans`.
            continue;
        }
        match index_of.get(parent) {
            Some(&parent_index) => children[parent_index].push(index),
            None => {
                missing[index] = true;
                root_indices.push(index);
            }
        }
    }

    let mut taken: HashSet<usize> = HashSet::new();
    let mut roots: Vec<BranchNode> = Vec::with_capacity(root_indices.len());
    for index in root_indices {
        if taken.contains(&index) {
            continue;
        }
        roots.push(build_subtree(
            index, &sorted, &children, &missing, &mut taken,
        ));
    }

    let mut orphans: Vec<BranchNode> = Vec::new();
    for (index, row) in sorted.iter().enumerate() {
        if taken.contains(&index) {
            continue;
        }
        taken.insert(index);
        orphans.push(node_from_row(row, missing[index], Vec::new()));
    }

    BranchForest { roots, orphans }
}

/// Màu nhãn theo loại nhánh, lấy từ bảng ngữ nghĩa rẽ nhánh theme (test 2).
fn kind_color(palette: &ThemePalette, kind: &str) -> Color32 {
    match kind {
        BRANCH_KIND_BEFORE_CHOICE => palette.info,
        BRANCH_KIND_COMMITTED_SNAPSHOT => palette.success,
        _ => palette.neutral,
    }
}

fn render_node_row(
    ui: &mut Ui,
    state: &mut BranchTreeState,
    node: &BranchNode,
    depth: usize,
    action: &mut BranchTreeAction,
    palette: &ThemePalette,
) {
    let selected = state.selected.as_deref() == Some(node.save_id.as_str());
    ui.horizontal(|ui| {
        ui.add_space(depth as f32 * 16.0);
        if node.children.is_empty() {
            ui.add_space(18.0);
        } else {
            let arrow = if state.is_collapsed(&node.save_id) {
                "▶"
            } else {
                "▼"
            };
            if ui.small_button(arrow).clicked() {
                state.toggle(&node.save_id);
            }
        }

        if ui
            .selectable_label(selected, RichText::new(&node.display_name).strong())
            .clicked()
        {
            state.selected = Some(node.save_id.clone());
            *action = BranchTreeAction::SelectNode {
                save_id: node.save_id.clone(),
            };
        }
        ui.colored_label(
            kind_color(palette, &node.branch_kind),
            branch_node_label_vi(node),
        );
        if node.is_missing_parent {
            let parent = node.parent_save_id.as_deref().unwrap_or("?");
            ui.colored_label(palette.danger, format!("⚠ cha {parent} đã bị xoá"));
        }
    });

    ui.horizontal(|ui| {
        ui.add_space(depth as f32 * 16.0 + 22.0);
        if ui.small_button("Mở").clicked() {
            *action = BranchTreeAction::OpenSave {
                save_id: node.save_id.clone(),
            };
        }
        if ui.small_button("✎").on_hover_text("Đổi tên").clicked() {
            *action = BranchTreeAction::RenameSave {
                save_id: node.save_id.clone(),
            };
        }
        if ui.small_button("⤓").on_hover_text("Xuất bản lưu").clicked() {
            *action = BranchTreeAction::ExportSave {
                save_id: node.save_id.clone(),
            };
        }
        if let Some(revision) = node.parent_revision {
            ui.weak(format!("từ rev {revision}"));
        }
        if let Some(turn_id) = node.parent_turn_id {
            ui.weak(format!("· lượt {turn_id}"));
        }
        if let Some(note) = node.branch_note.as_deref().filter(|note| !note.is_empty()) {
            ui.weak(format!("· {note}"));
        }
    });
}

/// Vẽ cây nhánh; trả về **một** hành động cho `app.rs`.
pub fn render_branch_tree(
    ui: &mut Ui,
    state: &mut BranchTreeState,
    forest: &BranchForest,
) -> BranchTreeAction {
    let mut action = BranchTreeAction::None;

    ui.horizontal(|ui| {
        ui.heading("Cây nhánh");
        ui.weak(format!(
            "{} gốc · {} nhánh mồ côi",
            forest.roots.len(),
            forest.orphans.len()
        ));
    });
    ui.separator();

    if forest.roots.is_empty() && forest.orphans.is_empty() {
        ui.weak("Chưa có bản lưu nào để dựng cây nhánh.");
        return action;
    }

    let palette = ThemePalette::from_visuals(ui.visuals());

    ScrollArea::vertical()
        .id_salt(BRANCH_TREE_VIEW_ID)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut stack: Vec<(&BranchNode, usize)> =
                forest.roots.iter().rev().map(|node| (node, 0)).collect();
            while let Some((node, depth)) = stack.pop() {
                render_node_row(ui, state, node, depth, &mut action, &palette);
                if !state.is_collapsed(&node.save_id) {
                    for child in node.children.iter().rev() {
                        stack.push((child, depth + 1));
                    }
                }
            }

            if !forest.orphans.is_empty() {
                ui.separator();
                ui.colored_label(
                    palette.warning,
                    "Nhánh mồ côi (lineage bị vòng, không tới được từ gốc):",
                );
                for node in &forest.orphans {
                    render_node_row(ui, state, node, 0, &mut action, &palette);
                }
            }
        });

    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, parent: Option<&str>, kind: &str) -> BranchRow {
        BranchRow {
            save_id: id.to_string(),
            display_name: format!("Bản lưu {id}"),
            lineage_root_id: "save_goc".to_string(),
            parent_save_id: parent.map(str::to_string),
            parent_revision: parent.map(|_| 7),
            parent_turn_id: parent.map(|_| 3),
            branch_kind: kind.to_string(),
            branch_note: None,
        }
    }

    fn ids(nodes: &[BranchNode]) -> Vec<&str> {
        nodes.iter().map(|node| node.save_id.as_str()).collect()
    }

    #[test]
    fn branch_tree_builds_from_lineage_columns_and_flags_missing_parent() {
        // 5 save còn lại + 1 cha đã bị xoá (`save_xoa`).
        let rows = vec![
            row("save_goc", None, BRANCH_KIND_COMMITTED_SNAPSHOT),
            row("save_a", Some("save_goc"), BRANCH_KIND_BEFORE_CHOICE),
            row("save_b", Some("save_goc"), BRANCH_KIND_BEFORE_CHOICE),
            row("save_a1", Some("save_a"), BRANCH_KIND_COMMITTED_SNAPSHOT),
            row("save_a1x", Some("save_a1"), BRANCH_KIND_BEFORE_CHOICE),
            row("save_mo", Some("save_xoa"), BRANCH_KIND_BEFORE_CHOICE),
            row("save_mo1", Some("save_mo"), BRANCH_KIND_COMMITTED_SNAPSHOT),
        ];

        let forest = build_branch_forest(&rows);

        // Gốc cũng sắp theo `(branch_kind, save_id)` nên `before_turn_choice` lên trước.
        assert_eq!(ids(&forest.roots), vec!["save_mo", "save_goc"]);
        let goc = &forest.roots[1];
        assert!(!goc.is_missing_parent);
        assert_eq!(goc.parent_revision, None);
        assert_eq!(ids(&goc.children), vec!["save_a", "save_b"]);

        let mo = &forest.roots[0];
        assert!(mo.is_missing_parent, "cha bị xoá phải được đánh dấu");
        assert_eq!(mo.parent_save_id.as_deref(), Some("save_xoa"));
        assert_eq!(ids(&mo.children), vec!["save_mo1"]);

        let a1 = &goc.children[0].children[0];
        assert_eq!(a1.save_id, "save_a1");
        assert_eq!(a1.lineage_root_id, "save_goc");
        assert_eq!(a1.parent_revision, Some(7));
        assert_eq!(a1.parent_turn_id, Some(3));
        assert!(forest.orphans.is_empty());
    }

    #[test]
    fn branch_tree_kind_labels_distinguish_known_kinds_and_neutral_fallback() {
        assert_eq!(
            branch_kind_label_vi(BRANCH_KIND_BEFORE_CHOICE),
            "Trước lựa chọn"
        );
        assert_eq!(
            branch_kind_label_vi(BRANCH_KIND_COMMITTED_SNAPSHOT),
            "Mốc đã lưu"
        );
        assert_eq!(branch_kind_label_vi(BRANCH_KIND_ROOT), "Gốc");

        // Loại lạ: chỉ thành "Gốc" khi nút không có cha.
        let mut la = node_from_row(&row("save_la", None, "kind_la"), false, Vec::new());
        assert_eq!(branch_node_label_vi(&la), "Gốc");
        la.parent_save_id = Some("save_goc".to_string());
        assert_eq!(branch_node_label_vi(&la), BRANCH_KIND_NEUTRAL_LABEL_VI);
        assert_eq!(
            branch_kind_label_vi("kind_la"),
            BRANCH_KIND_NEUTRAL_LABEL_VI
        );
    }

    #[test]
    fn branch_tree_cycle_terminates_without_stack_overflow() {
        let rows = vec![
            row("save_a", Some("save_b"), BRANCH_KIND_BEFORE_CHOICE),
            row("save_b", Some("save_a"), BRANCH_KIND_BEFORE_CHOICE),
        ];
        let forest = build_branch_forest(&rows);

        assert!(forest.roots.is_empty(), "chu trình không có gốc");
        assert_eq!(
            ids(&forest.orphans),
            vec!["save_a", "save_b"],
            "cả hai thành viên vòng phải nằm trong orphans"
        );

        // Chu trình tự trỏ cũng phải kết thúc.
        let self_cycle = build_branch_forest(&[row("save_self", Some("save_self"), "la")]);
        assert_eq!(self_cycle.orphans.len(), 1);
        assert!(self_cycle.roots.is_empty());

        // Chuỗi sâu 5.000 nút: không đệ quy nên không tràn ngăn xếp.
        let chain: Vec<BranchRow> = (0..5_000u32)
            .map(|index| {
                let id = format!("save_{index:04}");
                if index == 0 {
                    row(&id, None, BRANCH_KIND_COMMITTED_SNAPSHOT)
                } else {
                    row(&id, Some(&format!("save_{:04}", index - 1)), "la")
                }
            })
            .collect();
        let deep = build_branch_forest(&chain);
        assert_eq!(deep.roots.len(), 1);
        let mut cursor = &deep.roots[0];
        let mut depth = 0;
        while let Some(next) = cursor.children.first() {
            cursor = next;
            depth += 1;
        }
        assert_eq!(depth, 4_999);
    }

    #[test]
    fn branch_tree_order_is_stable_across_input_shuffles() {
        let rows = vec![
            row("save_goc", None, BRANCH_KIND_COMMITTED_SNAPSHOT),
            row("save_z", Some("save_goc"), BRANCH_KIND_COMMITTED_SNAPSHOT),
            row("save_a", Some("save_goc"), BRANCH_KIND_COMMITTED_SNAPSHOT),
            row("save_m", Some("save_goc"), BRANCH_KIND_BEFORE_CHOICE),
            row("save_b", Some("save_m"), BRANCH_KIND_BEFORE_CHOICE),
            row("save_la", Some("save_m"), "kind_la"),
        ];
        let baseline = build_branch_forest(&rows);

        let mut reversed = rows.clone();
        reversed.reverse();
        assert_eq!(build_branch_forest(&reversed), baseline);

        let mut rotated = rows.clone();
        rotated.rotate_left(3);
        assert_eq!(build_branch_forest(&rotated), baseline);

        // Trong một gốc: trước lựa chọn đứng trước mốc đã lưu, cùng loại thì theo save_id.
        let goc = &baseline.roots[0];
        assert_eq!(ids(&goc.children), vec!["save_m", "save_a", "save_z"]);
        assert_eq!(ids(&goc.children[0].children), vec!["save_b", "save_la"]);
    }

    #[test]
    fn branch_tree_state_toggles_collapse_and_defaults_to_none() {
        let mut state = BranchTreeState::new();
        assert_eq!(state.selected, None);
        assert!(!state.is_collapsed("save_a"));
        state.toggle("save_a");
        assert!(state.is_collapsed("save_a"));
        state.toggle("save_a");
        assert!(!state.is_collapsed("save_a"));
        assert_eq!(BranchTreeAction::default(), BranchTreeAction::None);
    }

    #[test]
    fn branch_tree_renders_empty_and_populated_forest_without_panic() {
        let forests = [
            BranchForest::default(),
            build_branch_forest(&[
                row("save_goc", None, BRANCH_KIND_COMMITTED_SNAPSHOT),
                row("save_mo", Some("save_xoa"), BRANCH_KIND_BEFORE_CHOICE),
            ]),
        ];
        for forest in forests {
            let mut state = BranchTreeState::new();
            state.toggle("save_goc");
            let ctx = egui::Context::default();
            let mut action = BranchTreeAction::OpenSave {
                save_id: String::new(),
            };
            let mut output = ctx.run_ui(Default::default(), |ui| {
                action = render_branch_tree(ui, &mut state, &forest);
            });
            output.textures_delta.clear();
            assert_eq!(action, BranchTreeAction::None);
        }
    }
}
