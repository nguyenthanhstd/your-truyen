//! Sổ quan hệ/gia đình/đội hình/nghĩa vụ (T61) — chỉ đọc từ [`RosterRow`].
//!
//! Bất biến quan trọng nhất: **`observed_state` là điều nhân vật biết, không phải sự thật
//! toàn tri.** Module này không nhận `ActualLifeState` và không có đường nào để suy ra nó,
//! nên lọc/màu/nhãn đều không thể rò rỉ trạng thái bí mật (`GL12`). Một quan sát `dead` với
//! `confidence = rumor` vẫn hiện "Đã chết" nhưng **kèm nhãn "Tin đồn (chưa chắc)"**, không
//! bao giờ được trình bày như tri thức chắc chắn.
//!
//! Ba luật hiển thị:
//!
//! 1. **Không bịa dòng.** Roster chỉ vẽ những gì có trong `rows`; ô trống nghĩa là chưa biết,
//!    không tự sinh NPC/nghĩa vụ để lấp chỗ.
//! 2. **Bất tỉnh ≠ đã chết.** Bộ lọc "Đã chết" chỉ giữ đúng `observed_state == "dead"`, nên
//!    một dòng `missing`/`unconscious` không bao giờ lọt vào danh sách người đã khuất.
//! 3. **Thứ tự ổn định.** [`filter_roster`] sắp theo tên rồi id (kèm tiebreak đầy đủ), nên
//!    bảng không nhảy dòng giữa hai frame khi engine trả về thứ tự khác nhau.
//!
//! `RosterRow` không mang `contract_id`, nên nút "Khế ước" phát
//! [`RosterAction::OpenContract`] với `contract_id = entity_id` của đối tác; `app.rs` tra
//! đúng dòng `contracts_relations` theo `counterparty_id` khi mở.

use egui::{Color32, RichText, ScrollArea, Ui};

use crate::domain::contracts::{ContractKind, ObservationConfidence, ObservedLifeState};
use crate::platform::theme_palette::ThemePalette;

/// Id egui của cửa sổ sổ quan hệ.
pub const ROSTER_WINDOW_ID: &str = "roster_window";

/// Bộ lọc hiện mọi dòng.
pub const ROSTER_FILTER_ALL: &str = "all";

/// Bộ lọc chỉ giữ khế ước đang mở.
pub const ROSTER_FILTER_ACTIVE_CONTRACT: &str = "active_contract";

/// Bộ lọc chỉ giữ người đã chết theo điều nhân vật biết.
pub const ROSTER_FILTER_DEAD: &str = "dead";

/// Tiêu đề cửa sổ.
pub const ROSTER_WINDOW_TITLE: &str = "Sổ quan hệ";

/// Nhãn trung tính cho thể loại khế ước lạ.
pub const CONTRACT_KIND_UNKNOWN_VI: &str = "Khác";

/// Nhãn trung tính khi chưa có quan sát nào.
pub const OBSERVED_STATE_UNKNOWN_VI: &str = "Chưa rõ";

/// Nhãn mức chắc chắn khi dữ liệu trống hoặc lạ.
pub const CONFIDENCE_UNKNOWN_VI: &str = "Chưa rõ";

/// Hậu tố bắt buộc cho mọi dòng đến từ lời đồn.
pub const RUMOR_SUFFIX_VI: &str = "(chưa chắc)";

const NO_CONTRACT_VI: &str = "Chưa có ràng buộc";
const NO_OBLIGATION_VI: &str = "Không ghi nghĩa vụ";
const NEVER_OBSERVED_VI: &str = "chưa từng quan sát";
const MS_PER_GAME_HOUR: i64 = 3_600_000;

/// Một dòng trong sổ quan hệ. `observed_state` là điều nhân vật BIẾT, không phải sự thật toàn tri.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RosterRow {
    pub entity_id: String,
    pub display_name: String,
    pub contract_kind: Option<String>,
    pub authority_level: Option<u8>,
    pub obligation: Option<String>,
    pub is_contract_active: bool,
    pub observed_state: String,
    pub observation_confidence: String,
    pub last_observed_at_game_time_ms: Option<i64>,
    /// true khi observation này đến từ lời đồn — UI phải đánh dấu khác "chắc chắn".
    pub is_rumor: bool,
}

impl RosterRow {
    /// Dòng chưa biết gì về trạng thái sống — dùng khi mới gặp tên trong truyện.
    pub fn unknown_observation(
        entity_id: impl Into<String>,
        display_name: impl Into<String>,
    ) -> Self {
        Self {
            entity_id: entity_id.into(),
            display_name: display_name.into(),
            contract_kind: None,
            authority_level: None,
            obligation: None,
            is_contract_active: false,
            observed_state: ObservedLifeState::Unknown.as_str().to_string(),
            observation_confidence: ObservationConfidence::Certain.as_str().to_string(),
            last_observed_at_game_time_ms: None,
            is_rumor: false,
        }
    }
}

/// Nhãn tiếng Việt của một loại khế ước; loại lạ rơi về "Khác".
pub fn contract_kind_label_vi(kind: &str) -> &'static str {
    match ContractKind::parse(kind) {
        Some(known) => known.label_vi(),
        None => CONTRACT_KIND_UNKNOWN_VI,
    }
}

/// Nhãn dải quyền hạn: `<45` bề dưới, `45..=55` ngang hàng, `>55` bề trên.
pub fn authority_label_vi(level: u8) -> &'static str {
    match level {
        ..=44 => "Bề dưới",
        45..=55 => "Ngang hàng",
        _ => "Bề trên",
    }
}

/// Nhãn tiếng Việt của trạng thái sống **đã biết**; giá trị lạ rơi về "Chưa rõ".
pub fn observed_state_label_vi(state: &str) -> &'static str {
    match ObservedLifeState::parse(state) {
        Some(ObservedLifeState::Alive) => "Còn sống",
        Some(ObservedLifeState::Unconscious) => "Bất tỉnh",
        Some(ObservedLifeState::Missing) => "Mất tích",
        Some(ObservedLifeState::Dead) => "Đã chết",
        Some(ObservedLifeState::Unknown) | None => OBSERVED_STATE_UNKNOWN_VI,
    }
}

/// Nhãn tiếng Việt của mức chắc chắn.
pub fn confidence_label_vi(confidence: &str) -> &'static str {
    match ObservationConfidence::parse(confidence) {
        Some(ObservationConfidence::Certain) => "Chắc chắn",
        Some(ObservationConfidence::Probable) => "Có thể",
        Some(ObservationConfidence::Rumor) => "Tin đồn",
        None => CONFIDENCE_UNKNOWN_VI,
    }
}

/// `true` khi chuỗi `confidence` thô là lời đồn.
pub fn confidence_is_rumor(confidence: &str) -> bool {
    ObservationConfidence::parse(confidence) == Some(ObservationConfidence::Rumor)
}

/// `true` khi dòng phải được trình bày như lời đồn: tôn trọng cả cờ `is_rumor` lẫn
/// `observation_confidence` thô, để dữ liệu nửa vời không thể vô tình thành tri thức chắc chắn.
pub fn row_reads_as_rumor(row: &RosterRow) -> bool {
    row.is_rumor || confidence_is_rumor(&row.observation_confidence)
}

/// Nhãn chắc chắn hiển thị cho một dòng; lời đồn luôn kèm hậu tố "chưa chắc".
pub fn row_confidence_label_vi(row: &RosterRow) -> &'static str {
    if row_reads_as_rumor(row) {
        "Tin đồn (chưa chắc)"
    } else {
        confidence_label_vi(&row.observation_confidence)
    }
}

/// Icon + chữ của trạng thái sống, để High Contrast vẫn đọc được khi màu bị bỏ.
fn observed_state_mark_vi(state: &str) -> &'static str {
    match ObservedLifeState::parse(state) {
        Some(ObservedLifeState::Alive) => "✔ Còn sống",
        Some(ObservedLifeState::Unconscious) => "◐ Bất tỉnh",
        Some(ObservedLifeState::Missing) => "? Mất tích",
        Some(ObservedLifeState::Dead) => "✖ Đã chết",
        Some(ObservedLifeState::Unknown) | None => "… Chưa rõ",
    }
}

/// Màu xanh/vàng/đỏ — chỉ hỗ trợ; mọi dòng luôn kèm chữ nên không phụ thuộc màu.
/// Lấy từ bảng ngữ nghĩa rẽ nhánh theme (test 2) để không lệch trên nền sáng.
fn observed_state_color(palette: &ThemePalette, state: &str) -> Color32 {
    match ObservedLifeState::parse(state) {
        Some(ObservedLifeState::Alive) => palette.success,
        Some(ObservedLifeState::Unconscious) | Some(ObservedLifeState::Missing) => palette.warning,
        Some(ObservedLifeState::Dead) => palette.danger,
        Some(ObservedLifeState::Unknown) | None => palette.neutral,
    }
}

fn game_time_label(ms: i64) -> String {
    if ms < 0 {
        return "chưa rõ mốc".to_string();
    }
    let hours = ms / MS_PER_GAME_HOUR;
    let days = hours / 24;
    let rest_hours = hours % 24;
    if days > 0 {
        format!("ngày {days}, {rest_hours:02} giờ truyện")
    } else {
        format!("{rest_hours} giờ truyện")
    }
}

fn matches_filter(row: &RosterRow, filter: &str) -> bool {
    match filter {
        ROSTER_FILTER_ALL => true,
        ROSTER_FILTER_ACTIVE_CONTRACT => row.contract_kind.is_some() && row.is_contract_active,
        ROSTER_FILTER_DEAD => row.observed_state == ObservedLifeState::Dead.as_str(),
        _ => false,
    }
}

/// Lọc + sắp xếp ổn định theo `(display_name, entity_id)` và tiebreak đầy đủ để hai frame
/// liên tiếp không đổi thứ tự. Bộ lọc lạ trả danh sách rỗng, không panic.
pub fn filter_roster(rows: &[RosterRow], filter: &str) -> Vec<RosterRow> {
    let wanted = filter.trim();
    let mut out: Vec<RosterRow> = rows
        .iter()
        .filter(|row| matches_filter(row, wanted))
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        a.display_name
            .cmp(&b.display_name)
            .then_with(|| a.entity_id.cmp(&b.entity_id))
            .then_with(|| a.contract_kind.cmp(&b.contract_kind))
            .then_with(|| a.authority_level.cmp(&b.authority_level))
            .then_with(|| a.obligation.cmp(&b.obligation))
            .then_with(|| a.is_contract_active.cmp(&b.is_contract_active))
            .then_with(|| a.observed_state.cmp(&b.observed_state))
            .then_with(|| a.observation_confidence.cmp(&b.observation_confidence))
            .then_with(|| {
                a.last_observed_at_game_time_ms
                    .cmp(&b.last_observed_at_game_time_ms)
            })
            .then_with(|| a.is_rumor.cmp(&b.is_rumor))
    });
    out
}

/// Hành động do sổ quan hệ phát ra; `app.rs` là nơi duy nhất thực thi.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RosterAction {
    OpenContract {
        contract_id: String,
    },
    OpenEntity {
        entity_id: String,
    },
    SetFilter {
        filter: String,
    },
    #[default]
    None,
}

/// Trạng thái cục bộ của cửa sổ sổ quan hệ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RosterWindowState {
    pub open: bool,
    pub filter: String,
    pub selected_entity: Option<String>,
}

impl RosterWindowState {
    pub fn new() -> Self {
        Self {
            open: false,
            filter: ROSTER_FILTER_ALL.to_string(),
            selected_entity: None,
        }
    }

    /// Mở sổ với một bộ lọc cụ thể (ví dụ bấm "Đã chết" từ nơi khác).
    pub fn open_with_filter(&mut self, filter: impl Into<String>) {
        self.open = true;
        self.filter = filter.into();
    }

    pub fn is_open(&self) -> bool {
        self.open
    }
}

impl Default for RosterWindowState {
    fn default() -> Self {
        Self::new()
    }
}

fn filter_label_vi(filter: &str) -> &'static str {
    match filter {
        ROSTER_FILTER_ACTIVE_CONTRACT => "Khế ước đang mở",
        ROSTER_FILTER_DEAD => "Đã chết",
        _ => "Tất cả",
    }
}

fn render_row(
    ui: &mut Ui,
    row: &RosterRow,
    selected: bool,
    action: &mut RosterAction,
    palette: &ThemePalette,
) {
    let state_text = observed_state_mark_vi(&row.observed_state);
    let color = observed_state_color(palette, &row.observed_state);
    let rumored = row_reads_as_rumor(row);

    ui.group(|ui| {
        ui.horizontal_wrapped(|ui| {
            let name = if rumored {
                RichText::new(&row.display_name).italics()
            } else {
                RichText::new(&row.display_name).strong()
            };
            if ui.selectable_label(selected, name).clicked() {
                *action = RosterAction::OpenEntity {
                    entity_id: row.entity_id.clone(),
                };
            }
            ui.colored_label(color, state_text);
            if rumored {
                ui.weak(RUMOR_SUFFIX_VI);
            }
        });

        ui.horizontal_wrapped(|ui| {
            ui.weak(row_confidence_label_vi(row));
            ui.weak(match row.last_observed_at_game_time_ms {
                Some(ms) => format!("lần cuối: {}", game_time_label(ms)),
                None => NEVER_OBSERVED_VI.to_string(),
            });
            if let Some(level) = row.authority_level {
                ui.weak(format!("quyền hạn: {}", authority_label_vi(level)));
            }
        });

        ui.horizontal_wrapped(|ui| {
            match row.contract_kind.as_deref() {
                Some(kind) => {
                    let active = if row.is_contract_active {
                        "đang hiệu lực"
                    } else {
                        "đã đóng"
                    };
                    ui.label(format!("{} — {active}", contract_kind_label_vi(kind)));
                    if ui.small_button("Khế ước").clicked() {
                        *action = RosterAction::OpenContract {
                            contract_id: row.entity_id.clone(),
                        };
                    }
                }
                None => {
                    ui.weak(NO_CONTRACT_VI);
                }
            }
            let obligation = row.obligation.as_deref().unwrap_or("").trim();
            if obligation.is_empty() {
                ui.weak(NO_OBLIGATION_VI);
            } else {
                ui.label(format!("Nghĩa vụ: {obligation}"));
            }
        });
    });
    ui.add_space(4.0);
}

/// Vẽ sổ quan hệ; trả về **một** hành động cho `app.rs`.
pub fn render_roster_window(
    ctx: &egui::Context,
    state: &mut RosterWindowState,
    rows: &[RosterRow],
) -> RosterAction {
    if !state.open {
        return RosterAction::None;
    }

    let visible = filter_roster(rows, &state.filter);
    let dead_count = rows
        .iter()
        .filter(|row| matches_filter(row, ROSTER_FILTER_DEAD))
        .count();
    let contract_count = rows
        .iter()
        .filter(|row| matches_filter(row, ROSTER_FILTER_ACTIVE_CONTRACT))
        .count();

    let mut open = state.open;
    let mut action = RosterAction::None;

    egui::Window::new(ROSTER_WINDOW_TITLE)
        .id(egui::Id::unique(ROSTER_WINDOW_ID))
        .open(&mut open)
        .resizable(true)
        .default_width(480.0)
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                for (filter, count) in [
                    (ROSTER_FILTER_ALL, rows.len()),
                    (ROSTER_FILTER_ACTIVE_CONTRACT, contract_count),
                    (ROSTER_FILTER_DEAD, dead_count),
                ] {
                    let label = format!("{} ({count})", filter_label_vi(filter));
                    if ui.selectable_label(state.filter == filter, label).clicked() {
                        state.filter = filter.to_string();
                        action = RosterAction::SetFilter {
                            filter: filter.to_string(),
                        };
                    }
                }
            });
            ui.separator();

            if visible.is_empty() {
                ui.weak(if state.filter == ROSTER_FILTER_ALL {
                    "Sổ quan hệ chưa có ai — chưa gặp ai đáng ghi nhớ."
                } else {
                    "Không có dòng nào khớp bộ lọc này."
                });
                return;
            }

            let palette = ThemePalette::from_visuals(ui.visuals());
            ScrollArea::vertical()
                .id_salt(ROSTER_WINDOW_ID)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for row in &visible {
                        let selected = state.selected_entity.as_deref() == Some(&row.entity_id);
                        render_row(ui, row, selected, &mut action, &palette);
                    }
                });
        });

    state.open = open;
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, name: &str, state: &str, confidence: &str) -> RosterRow {
        RosterRow {
            entity_id: id.to_string(),
            display_name: name.to_string(),
            contract_kind: None,
            authority_level: None,
            obligation: None,
            is_contract_active: false,
            observed_state: state.to_string(),
            observation_confidence: confidence.to_string(),
            last_observed_at_game_time_ms: None,
            is_rumor: confidence_is_rumor(confidence),
        }
    }

    fn contract_row(id: &str, name: &str, kind: &str, active: bool) -> RosterRow {
        RosterRow {
            contract_kind: Some(kind.to_string()),
            authority_level: Some(50),
            obligation: Some("Hộ tống về sơn môn".to_string()),
            is_contract_active: active,
            ..row(id, name, "alive", "certain")
        }
    }

    #[test]
    fn roster_contract_kind_labels_are_distinct() {
        let kinds: Vec<&str> = ContractKind::ALL.iter().map(|k| k.as_str()).collect();
        let labels: Vec<&str> = kinds.iter().map(|k| contract_kind_label_vi(k)).collect();
        for (i, a) in labels.iter().enumerate() {
            for b in labels.iter().skip(i + 1) {
                assert_ne!(a, b, "nhãn khế ước bị trùng: {a}");
            }
        }
        assert_eq!(labels.len(), 7);
        assert_eq!(contract_kind_label_vi("family"), "Gia đình");
        assert_eq!(contract_kind_label_vi("party"), "Đồng đội");
        assert_eq!(contract_kind_label_vi("dependent"), "Người phụ thuộc");
        assert_eq!(contract_kind_label_vi("retainer"), "Thuộc hạ");
        assert_eq!(contract_kind_label_vi("slave"), "Nô lệ");
        assert_eq!(contract_kind_label_vi("ally"), "Đồng minh");
        assert_eq!(contract_kind_label_vi("contract"), "Khế ước");
        assert_eq!(contract_kind_label_vi("chủ nợ"), "Khác");
        assert_eq!(contract_kind_label_vi(""), "Khác");
    }

    #[test]
    fn roster_authority_bands_are_boundary_correct() {
        assert_eq!(authority_label_vi(0), "Bề dưới");
        assert_eq!(authority_label_vi(44), "Bề dưới");
        assert_eq!(authority_label_vi(45), "Ngang hàng");
        assert_eq!(authority_label_vi(55), "Ngang hàng");
        assert_eq!(authority_label_vi(56), "Bề trên");
        assert_eq!(authority_label_vi(100), "Bề trên");
    }

    #[test]
    fn roster_observed_state_labels_cover_all_five_states() {
        let states = [
            ObservedLifeState::Alive,
            ObservedLifeState::Unconscious,
            ObservedLifeState::Missing,
            ObservedLifeState::Dead,
            ObservedLifeState::Unknown,
        ];
        let labels: Vec<&str> = states
            .iter()
            .map(|s| observed_state_label_vi(s.as_str()))
            .collect();
        for (i, a) in labels.iter().enumerate() {
            for b in labels.iter().skip(i + 1) {
                assert_ne!(a, b, "nhãn trạng thái bị trùng: {a}");
            }
        }
        assert_eq!(labels.len(), 5);
        assert_eq!(observed_state_label_vi("dead"), "Đã chết");
        assert_eq!(observed_state_label_vi("bịa"), OBSERVED_STATE_UNKNOWN_VI);
    }

    #[test]
    fn roster_rumor_is_marked_not_certain() {
        let certain_row = row("npc_1", "Trương Chấn", "alive", "certain");
        let rumor_row = row("npc_2", "Vô Danh", "alive", "rumor");

        assert!(!certain_row.is_rumor);
        assert!(rumor_row.is_rumor, "confidence=rumor phải bật is_rumor");
        assert!(!confidence_is_rumor("certain"));
        assert!(confidence_is_rumor("rumor"));

        assert_ne!(
            confidence_label_vi("rumor"),
            confidence_label_vi("certain"),
            "tin đồn không được mang nhãn của tri thức chắc chắn"
        );
        assert_eq!(confidence_label_vi("rumor"), "Tin đồn");
        assert_eq!(confidence_label_vi("certain"), "Chắc chắn");
        assert_ne!(
            row_confidence_label_vi(&rumor_row),
            row_confidence_label_vi(&certain_row),
            "dòng tin đồn phải được đánh dấu khác dòng chắc chắn"
        );
        assert!(row_confidence_label_vi(&rumor_row).contains("chưa chắc"));
        // "alive" đến từ lời đồn vẫn không phải tri thức chắc chắn.
        assert_eq!(
            observed_state_label_vi(&rumor_row.observed_state),
            "Còn sống"
        );
        assert_ne!(row_confidence_label_vi(&rumor_row), "Chắc chắn");
    }

    #[test]
    fn roster_filter_all_returns_every_row() {
        let rows = vec![
            row("npc_1", "A", "alive", "certain"),
            row("npc_2", "B", "dead", "certain"),
            contract_row("npc_3", "C", "ally", true),
        ];
        let out = filter_roster(&rows, ROSTER_FILTER_ALL);
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn roster_filter_active_contract_only_keeps_open_contracts() {
        let rows = vec![
            contract_row("npc_1", "A", "family", true),
            contract_row("npc_2", "B", "contract", false),
            row("npc_3", "C", "alive", "certain"),
            RosterRow {
                is_contract_active: true,
                ..row("npc_4", "D", "alive", "certain")
            },
        ];
        let out = filter_roster(&rows, ROSTER_FILTER_ACTIVE_CONTRACT);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].entity_id, "npc_1");
        assert!(out[0].is_contract_active);
        assert!(out[0].contract_kind.is_some());
    }

    #[test]
    fn roster_filter_dead_only_keeps_dead_rows() {
        let rows = vec![
            row("npc_1", "A", "dead", "certain"),
            row("npc_2", "B", "missing", "certain"),
            row("npc_3", "C", "unconscious", "certain"),
            row("npc_4", "D", "dead", "rumor"),
        ];
        let out = filter_roster(&rows, ROSTER_FILTER_DEAD);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|r| r.observed_state == "dead"));
        assert!(
            out.iter().all(|r| r.entity_id != "npc_2"),
            "mất tích không được lọt vào danh sách đã chết"
        );
    }

    #[test]
    fn roster_filter_unknown_returns_empty_and_does_not_panic() {
        let rows = vec![row("npc_1", "A", "alive", "certain")];
        assert!(filter_roster(&rows, "sinh_tu").is_empty());
        assert!(filter_roster(&rows, "").is_empty());
        assert!(filter_roster(&[], ROSTER_FILTER_DEAD).is_empty());
    }

    #[test]
    fn roster_state_open_with_filter_sets_open_and_filter() {
        let mut state = RosterWindowState::new();
        assert!(!state.is_open());
        assert_eq!(state.filter, ROSTER_FILTER_ALL);
        assert!(state.selected_entity.is_none());

        state.open_with_filter(ROSTER_FILTER_DEAD);
        assert!(state.is_open());
        assert_eq!(state.filter, ROSTER_FILTER_DEAD);
        assert_eq!(state.selected_entity, None);
        assert_eq!(
            state,
            RosterWindowState {
                open: true,
                filter: ROSTER_FILTER_DEAD.to_string(),
                selected_entity: None,
            }
        );
        assert_eq!(RosterWindowState::default(), RosterWindowState::new());
    }

    #[test]
    fn roster_filter_is_stable_ordered_by_name_then_id() {
        let rows = vec![
            row("npc_9", "Trương Chấn", "alive", "certain"),
            row("npc_2", "Lâm Phong", "alive", "certain"),
            row("npc_1", "Lâm Phong", "dead", "certain"),
            row("npc_3", "An Nhiên", "alive", "certain"),
        ];
        let first = filter_roster(&rows, ROSTER_FILTER_ALL);
        let names: Vec<(&str, &str)> = first
            .iter()
            .map(|r| (r.display_name.as_str(), r.entity_id.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("An Nhiên", "npc_3"),
                ("Lâm Phong", "npc_1"),
                ("Lâm Phong", "npc_2"),
                ("Trương Chấn", "npc_9"),
            ]
        );

        let mut shuffled = rows.clone();
        shuffled.reverse();
        assert_eq!(first, filter_roster(&shuffled, ROSTER_FILTER_ALL));
    }

    #[test]
    fn roster_window_is_closed_by_default_and_renders_without_panic() {
        let ctx = egui::Context::default();
        let mut closed = RosterWindowState::new();
        assert_eq!(
            render_roster_window(&ctx, &mut closed, &[]),
            RosterAction::None
        );

        let mut open = RosterWindowState::new();
        open.open_with_filter(ROSTER_FILTER_ALL);
        let rows = vec![
            row("npc_1", "Trương Chấn", "alive", "certain"),
            row("npc_2", "Vô Danh", "dead", "rumor"),
            contract_row("npc_3", "An Nhiên", "family", true),
        ];
        let mut action = RosterAction::SetFilter {
            filter: "stale".to_string(),
        };
        let mut output = ctx.run_pass(Default::default(), |ctx| {
            action = render_roster_window(ctx, &mut open, &rows);
        });
        output.textures_delta.clear();
        assert_eq!(action, RosterAction::None);
        assert!(open.is_open());
    }
}
