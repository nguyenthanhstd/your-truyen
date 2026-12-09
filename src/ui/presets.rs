//! Preset bố cục 25/50/25 (T49): 4 preset + splitter có ràng buộc kích thước.
//!
//! Mọi tính toán ở đây là hàm thuần trên số `f32` để `layout.rs` chỉ việc gọi và
//! test được không cần dựng `egui`.

use crate::platform::preferences::LayoutPresetChoice;
use crate::ui::layout::MIN_CHAT_WIDTH;

/// Bề rộng tối thiểu của một panel bên.
pub const MIN_SIDE_PANEL_WIDTH: f32 = 200.0;

/// Bề rộng tối thiểu của cột chat (giữa).
pub const MIN_CENTER_WIDTH: f32 = MIN_CHAT_WIDTH;

/// Quy đổi preset bố cục sang lựa chọn lưu trong `preferences.toml`.
pub const fn preset_choice_of(id: LayoutPresetId) -> LayoutPresetChoice {
    match id {
        LayoutPresetId::Balanced => LayoutPresetChoice::Balanced,
        LayoutPresetId::ReadingFocus => LayoutPresetChoice::ReadingFocus,
        LayoutPresetId::WideSidebars => LayoutPresetChoice::WideSidebars,
        LayoutPresetId::CompactNarrow => LayoutPresetChoice::CompactNarrow,
    }
}

/// Quy đổi ngược lại. `None` khi `preferences.toml` mang giá trị lạ.
pub const fn preset_id_from_choice(choice: LayoutPresetChoice) -> Option<LayoutPresetId> {
    match choice {
        LayoutPresetChoice::Balanced => Some(LayoutPresetId::Balanced),
        LayoutPresetChoice::ReadingFocus => Some(LayoutPresetId::ReadingFocus),
        LayoutPresetChoice::WideSidebars => Some(LayoutPresetId::WideSidebars),
        LayoutPresetChoice::CompactNarrow => Some(LayoutPresetId::CompactNarrow),
    }
}

const MIN_SIDE_FRACTION: f32 = 0.10;
const MAX_SIDE_FRACTION: f32 = 0.45;
/// Sàn tỉ lệ cho nửa trên panel trái (Trạng thái). `0.15` cũ cho phép panel trạng thái
/// co xuống còn ~115 px, cắt mất các thanh Sinh lực/Linh khí/Thể lực khỏi màn hình và
/// người chơi đọc thành "đã bị xoá" (NHAT-KY 145). `0.30` cùng sàn pixel trong
/// `layout::render_left_panel_contents` giữ các thanh luôn thấy được.
const MIN_LEFT_STATUS_FRACTION: f32 = 0.30;
const MAX_LEFT_STATUS_FRACTION: f32 = 0.85;

/// Bốn preset bố cục người chơi chọn được trong menu Xem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LayoutPresetId {
    #[default]
    Balanced,
    ReadingFocus,
    WideSidebars,
    CompactNarrow,
}

impl LayoutPresetId {
    pub const ALL: [Self; 4] = [
        Self::Balanced,
        Self::ReadingFocus,
        Self::WideSidebars,
        Self::CompactNarrow,
    ];

    pub fn label_vi(self) -> &'static str {
        match self {
            Self::Balanced => "Cân bằng 25/50/25",
            Self::ReadingFocus => "Tập trung đọc truyện",
            Self::WideSidebars => "Panel bên rộng",
            Self::CompactNarrow => "Gọn cho màn hẹp",
        }
    }

    pub fn spec(self) -> LayoutPreset {
        match self {
            Self::Balanced => LayoutPreset {
                id: self,
                left_fraction: 0.25,
                right_fraction: 0.25,
                left_status_fraction: 0.50,
                right_visible: true,
            },
            Self::ReadingFocus => LayoutPreset {
                id: self,
                left_fraction: 0.16,
                right_fraction: 0.14,
                left_status_fraction: 0.55,
                right_visible: true,
            },
            Self::WideSidebars => LayoutPreset {
                id: self,
                left_fraction: 0.32,
                right_fraction: 0.30,
                left_status_fraction: 0.45,
                right_visible: true,
            },
            Self::CompactNarrow => LayoutPreset {
                id: self,
                left_fraction: 0.18,
                right_fraction: 0.0,
                left_status_fraction: 0.50,
                right_visible: false,
            },
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|p| *p == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }
}

/// Tỷ lệ đích của một preset; `center_fraction` là phần còn lại.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutPreset {
    pub id: LayoutPresetId,
    pub left_fraction: f32,
    pub right_fraction: f32,
    pub left_status_fraction: f32,
    pub right_visible: bool,
}

impl LayoutPreset {
    pub fn center_fraction(self) -> f32 {
        let used = self.left_fraction
            + if self.right_visible {
                self.right_fraction
            } else {
                0.0
            };
        (1.0 - used).max(0.0)
    }
}

impl Default for LayoutPreset {
    fn default() -> Self {
        LayoutPresetId::default().spec()
    }
}

/// Tỷ lệ splitter do người chơi kéo, luôn được kẹp trong biên an toàn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplitterRatios {
    pub left: f32,
    pub right: f32,
    pub left_status: f32,
}

impl Default for SplitterRatios {
    fn default() -> Self {
        Self::from_preset(LayoutPresetId::default())
    }
}

impl SplitterRatios {
    pub fn from_preset(id: LayoutPresetId) -> Self {
        let spec = id.spec();
        Self {
            left: spec.left_fraction,
            right: spec.right_fraction,
            left_status: spec.left_status_fraction,
        }
    }

    /// Trả splitter về đúng tỷ lệ gốc của preset.
    pub fn reset(&mut self, id: LayoutPresetId) {
        *self = Self::from_preset(id);
    }

    pub fn with_left(mut self, left: f32) -> Self {
        self.left = left;
        self
    }

    pub fn with_right(mut self, right: f32) -> Self {
        self.right = right;
        self
    }

    pub fn with_left_status(mut self, left_status: f32) -> Self {
        self.left_status = left_status;
        self
    }

    pub fn effective_left(&self) -> f32 {
        self.left.clamp(MIN_SIDE_FRACTION, MAX_SIDE_FRACTION)
    }

    pub fn effective_right(&self) -> f32 {
        self.right.clamp(MIN_SIDE_FRACTION, MAX_SIDE_FRACTION)
    }

    pub fn effective_left_status(&self) -> f32 {
        self.left_status
            .clamp(MIN_LEFT_STATUS_FRACTION, MAX_LEFT_STATUS_FRACTION)
    }
}

/// Bề rộng thực tế (pixel) của ba cột sau khi áp preset + splitter + biên tối thiểu.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PanelWidths {
    pub left: f32,
    pub center: f32,
    pub right: f32,
    pub right_visible: bool,
    pub wide: bool,
}

impl PanelWidths {
    pub fn side_min(&self) -> f32 {
        MIN_SIDE_PANEL_WIDTH
    }
}

/// Tính bề rộng ba cột. Không bao giờ trả cột chat nhỏ hơn [`MIN_CENTER_WIDTH`]
/// khi `available` đủ chỗ; khi quá hẹp thì rơi về chế độ drawer (`wide == false`).
pub fn compute_panel_widths(
    available: f32,
    preset: LayoutPreset,
    splitter: SplitterRatios,
) -> PanelWidths {
    let available = available.max(0.0);
    let wide = available >= crate::ui::layout::WIDE_LAYOUT_MIN_WIDTH;
    if !wide {
        return PanelWidths {
            left: 0.0,
            center: available,
            right: 0.0,
            right_visible: false,
            wide: false,
        };
    }

    let right_visible = preset.right_visible;
    let mut left = available * splitter.effective_left();
    let mut right = if right_visible {
        available * splitter.effective_right()
    } else {
        0.0
    };

    left = left.max(MIN_SIDE_PANEL_WIDTH);
    if right_visible {
        right = right.max(MIN_SIDE_PANEL_WIDTH);
    }

    // Nếu tổng hai panel bên ăn vào cột chat, cắt đều theo tỷ lệ hiện tại.
    let budget = (available - MIN_CENTER_WIDTH).max(0.0);
    let sides = left + right;
    if sides > budget && sides > 0.0 {
        let scale = budget / sides;
        left *= scale;
        right *= scale;
    }

    let left = left.max(0.0);
    let right = right.max(0.0);
    let center = (available - left - right).max(0.0);

    PanelWidths {
        left,
        center,
        right,
        right_visible: right_visible && right > 0.0,
        wide: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_presets_have_labels() {
        for id in LayoutPresetId::ALL {
            assert!(!id.label_vi().is_empty());
        }
    }

    #[test]
    fn balanced_is_exact_quarter_layout() {
        let widths = compute_panel_widths(
            1600.0,
            LayoutPresetId::Balanced.spec(),
            SplitterRatios::from_preset(LayoutPresetId::Balanced),
        );
        assert!(widths.wide);
        assert!((widths.left - 400.0).abs() < 0.5, "{}", widths.left);
        assert!((widths.right - 400.0).abs() < 0.5, "{}", widths.right);
        assert!((widths.center - 800.0).abs() < 0.5, "{}", widths.center);
    }

    #[test]
    fn center_never_below_min_chat_width() {
        for available in [1200.0_f32, 1280.0, 1600.0, 2560.0, 3840.0] {
            for id in LayoutPresetId::ALL {
                let widths =
                    compute_panel_widths(available, id.spec(), SplitterRatios::from_preset(id));
                assert!(
                    widths.center >= MIN_CENTER_WIDTH - 0.5,
                    "preset {id:?} available {available} center {}",
                    widths.center
                );
            }
        }
    }

    #[test]
    fn narrow_viewport_falls_back_to_drawer() {
        let widths = compute_panel_widths(
            900.0,
            LayoutPresetId::Balanced.spec(),
            SplitterRatios::default(),
        );
        assert!(!widths.wide);
        assert_eq!(widths.left, 0.0);
        assert_eq!(widths.right, 0.0);
        assert!(!widths.right_visible);
        assert!((widths.center - 900.0).abs() < 0.5);
    }

    #[test]
    fn compact_preset_hides_right_panel() {
        let widths = compute_panel_widths(
            1600.0,
            LayoutPresetId::CompactNarrow.spec(),
            SplitterRatios::from_preset(LayoutPresetId::CompactNarrow),
        );
        assert!(!widths.right_visible);
        assert_eq!(widths.right, 0.0);
        assert!((widths.center - 1600.0 * 0.82).abs() < 0.5);
    }

    #[test]
    fn splitter_clamps_out_of_range_values() {
        let splitter = SplitterRatios {
            left: 0.99,
            right: -3.0,
            left_status: 5.0,
        };
        assert!((splitter.effective_left() - MAX_SIDE_FRACTION).abs() < 1e-6);
        assert!((splitter.effective_right() - MIN_SIDE_FRACTION).abs() < 1e-6);
        assert!((splitter.effective_left_status() - MAX_LEFT_STATUS_FRACTION).abs() < 1e-6);
    }

    #[test]
    fn huge_splitter_still_respects_chat_width() {
        let widths = compute_panel_widths(
            1200.0,
            LayoutPresetId::Balanced.spec(),
            SplitterRatios {
                left: 0.45,
                right: 0.45,
                left_status: 0.5,
            },
        );
        assert!(widths.center >= MIN_CHAT_WIDTH - 0.5, "{}", widths.center);
    }

    #[test]
    fn reset_restores_preset_ratios() {
        let mut splitter = SplitterRatios::default().with_left(0.40).with_right(0.12);
        splitter.reset(LayoutPresetId::WideSidebars);
        assert!((splitter.left - 0.32).abs() < 1e-6);
        assert!((splitter.right - 0.30).abs() < 1e-6);
    }

    #[test]
    fn next_cycles_through_all_presets() {
        let mut id = LayoutPresetId::Balanced;
        let mut seen = Vec::new();
        for _ in 0..LayoutPresetId::ALL.len() {
            seen.push(id);
            id = id.next();
        }
        assert_eq!(id, LayoutPresetId::Balanced);
        for expected in LayoutPresetId::ALL {
            assert!(seen.contains(&expected));
        }
    }

    #[test]
    fn center_fraction_matches_side_sum() {
        for id in LayoutPresetId::ALL {
            let spec = id.spec();
            let sides = spec.left_fraction
                + if spec.right_visible {
                    spec.right_fraction
                } else {
                    0.0
                };
            assert!((spec.center_fraction() - (1.0 - sides)).abs() < 1e-6);
        }
    }

    #[test]
    fn widths_are_never_negative() {
        for available in [0.0_f32, 1.0, 500.0, 1200.0, 4000.0] {
            let widths = compute_panel_widths(
                available,
                LayoutPresetId::WideSidebars.spec(),
                SplitterRatios::default(),
            );
            assert!(widths.left >= 0.0);
            assert!(widths.center >= 0.0);
            assert!(widths.right >= 0.0);
        }
    }

    #[test]
    fn left_status_ratio_is_clamped_for_panel_split() {
        let splitter = SplitterRatios::default().with_left_status(0.02);
        assert!((splitter.effective_left_status() - MIN_LEFT_STATUS_FRACTION).abs() < 1e-6);
        let splitter = SplitterRatios::default().with_left_status(0.97);
        assert!((splitter.effective_left_status() - MAX_LEFT_STATUS_FRACTION).abs() < 1e-6);
    }

    /// Sàn tỉ lệ phải đủ chỗ cho tên + 3 thanh máu + tuổi + cảnh giới + tu vi ngay cả
    /// trên cửa sổ thấp nhất mà app chấp nhận — dưới ngưỡng cũ (0.15) các thanh bị cắt
    /// khỏi màn hình và người chơi tưởng đã bị xoá (NHAT-KY 145).
    #[test]
    fn left_status_minimum_keeps_bars_visible() {
        // Đọc qua giá trị runtime (không dùng assert trên hằng) để clippy không coi là
        // assertion hằng số.
        let floor = SplitterRatios::default()
            .with_left_status(0.0)
            .effective_left_status();
        assert!(
            floor >= 0.30,
            "sàn {floor} không đủ chỗ cho các thanh chỉ số"
        );
        assert!(floor < MAX_LEFT_STATUS_FRACTION);
        // Ở mọi preset, nửa trên panel trái không được nhỏ hơn sàn.
        for preset in LayoutPresetId::ALL {
            let splitter = SplitterRatios::from_preset(preset);
            assert!(
                splitter.effective_left_status() >= floor,
                "{preset:?} cho panel trạng thái thấp dưới sàn"
            );
        }
    }
}
