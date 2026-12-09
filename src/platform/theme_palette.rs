//! Bảng màu ngữ nghĩa **rẽ nhánh theo theme** cho mọi chỗ UI cần màu cụ thể.
//!
//! Vì sao phải có module này: `Visuals::override_text_color` chỉ áp cho chữ **không** có
//! màu tường minh. Mọi `Color32::from_rgb(...)` viết cứng trong `src/ui/` đều lách qua cơ
//! chế theme, nên 27 chỗ đã render y nguyên trên nền sáng và trượt WCAG AA (1.46–3.58:1)
//! — test 2, NHAT-KY 133/134. egui 0.37 không có bảng màu ngữ nghĩa, chỉ có
//! `warn_fg_color`/`error_fg_color`/`hyperlink_color`, nên phần còn lại phải do dự án giữ.
//!
//! Bất biến:
//! - Mọi màu chữ đạt **≥ 4.5:1** (WCAG AA) trên **cả** `panel_fill` và `panel_fill` pha
//!   nhạt (`faint_bg_color`) của theme tương ứng; test trong module khoá bất biến này.
//! - Hàm thuần, không I/O: chỉ đọc `Visuals` sẵn có của `Ui`.
//! - Nhánh chọn theo `visuals.dark_mode` để theme "theo hệ thống" vẫn ra đúng màu.

use egui::{Color32, Visuals};

/// Một bộ màu ngữ nghĩa đầy đủ cho một theme.
///
/// Tên vai trò theo **ý nghĩa**, không theo sắc: UI không cần biết "xanh lá" là gì, chỉ cần
/// biết "thành công" phải nổi bật trên nền đang dùng.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePalette {
    /// Trạng thái tốt: lượt hoàn tất, nhánh đã commit, nhân vật còn sống.
    pub success: Color32,
    /// Trạng thái xấu: lượt hỏng, cha bị xoá, nhân vật đã chết.
    pub danger: Color32,
    /// Cần chú ý nhưng không hỏng: cảnh báo, nháp chưa lưu, trạng thái chưa rõ xấu.
    pub warning: Color32,
    /// Thông tin trung tính nổi bật: đang chờ duyệt, nhánh chưa chọn.
    pub info: Color32,
    /// Chữ phụ không mang nghĩa: nhãn "không rõ", dòng chưa phân loại.
    pub neutral: Color32,
    /// Nhấn mạnh: badge đang xử lý, dòng quan trọng.
    pub highlight: Color32,
    /// Block `Thought` — suy nghĩ nội tâm.
    pub thought: Color32,
    /// Block `Scene` — mô tả cảnh vật.
    pub scene: Color32,
    /// Block `System` — nhãn `[Hệ thống]`.
    pub system: Color32,
    /// Block `Inference` — suy luận của nhân vật.
    pub inference: Color32,
    /// Block `Hypothetical` — giả định, điều chưa xảy ra.
    pub hypothetical: Color32,
    /// Nền bong bóng chat của người chơi.
    ///
    /// Đây là **màu nền**, không phải màu chữ, nên cố ý chỉ chênh nhẹ so với `panel_fill`:
    /// hình khối do `player_bubble_edge` gánh. Vì vậy nó **không** nằm trong [`Self::all`].
    pub player_bubble_fill: Color32,
    /// Chữ thân bong bóng — bắt buộc đặt tường minh vì `override_text_color` không áp
    /// cho chữ nằm trên nền lạ.
    pub player_bubble_ink: Color32,
    /// Viền bong bóng: thứ duy nhất tách bong bóng khỏi nền, cần ≥ 3:1 theo WCAG SC 1.4.11.
    pub player_bubble_edge: Color32,
    /// Nhãn "Bạn" trên đỉnh bong bóng — nhỏ hơn nên phải đạt AA 4.5:1 trên nền bong bóng.
    pub player_bubble_label: Color32,
}

impl ThemePalette {
    /// Bảng màu **tối** (nền `#1c1f22` / panel `#23272b`).
    pub const fn dark() -> Self {
        Self {
            success: Color32::from_rgb(0x7a, 0xd6, 0x95),
            danger: Color32::from_rgb(0xf2, 0x7c, 0x7c),
            warning: Color32::from_rgb(0xe0, 0xa9, 0x4e),
            info: Color32::from_rgb(0x8f, 0xb2, 0xe8),
            neutral: Color32::from_rgb(0x9a, 0xa4, 0xae),
            highlight: Color32::from_rgb(0xe8, 0xc0, 0x7a),
            thought: Color32::from_rgb(0xaa, 0xbe, 0xd2),
            scene: Color32::from_rgb(0xc8, 0xd2, 0xb4),
            system: Color32::from_rgb(0x64, 0xc8, 0xdc),
            inference: Color32::from_rgb(0xd2, 0xb4, 0x8c),
            hypothetical: Color32::from_rgb(0xb4, 0xa0, 0xc8),
            player_bubble_fill: Color32::from_rgb(0x3a, 0x4a, 0x5e),
            player_bubble_ink: Color32::from_rgb(0xf2, 0xf7, 0xff),
            player_bubble_edge: Color32::from_rgb(0x60, 0x76, 0x92),
            player_bubble_label: Color32::from_rgb(0xa8, 0xbd, 0xd8),
        }
    }

    /// Bảng màu **sáng** (nền `#f7f6f2` / panel `#ffffff`).
    pub const fn light() -> Self {
        Self {
            success: Color32::from_rgb(0x1f, 0x6b, 0x3a),
            danger: Color32::from_rgb(0xb3, 0x2d, 0x2d),
            warning: Color32::from_rgb(0x8a, 0x52, 0x00),
            info: Color32::from_rgb(0x1f, 0x4f, 0x9c),
            neutral: Color32::from_rgb(0x5b, 0x63, 0x6b),
            highlight: Color32::from_rgb(0x8f, 0x5a, 0x00),
            thought: Color32::from_rgb(0x3b, 0x56, 0x73),
            scene: Color32::from_rgb(0x4a, 0x5a, 0x2e),
            system: Color32::from_rgb(0x0f, 0x6b, 0x7d),
            inference: Color32::from_rgb(0x7a, 0x5a, 0x1e),
            hypothetical: Color32::from_rgb(0x5b, 0x46, 0x80),
            player_bubble_fill: Color32::from_rgb(0xdc, 0xe7, 0xf8),
            player_bubble_ink: Color32::from_rgb(0x0e, 0x29, 0x52),
            player_bubble_edge: Color32::from_rgb(0x7a, 0x94, 0xbf),
            player_bubble_label: Color32::from_rgb(0x2a, 0x55, 0x8f),
        }
    }

    /// Chọn bảng màu theo theme đang áp cho `visuals`.
    ///
    /// Dùng `dark_mode` (egui 0.37 đặt đúng cho cả `ThemePreference::System`) chứ không
    /// suy từ độ sáng `panel_fill`: người dùng có thể chỉnh nền nhưng theme vẫn là tối.
    pub fn from_visuals(visuals: &Visuals) -> Self {
        if visuals.dark_mode {
            Self::dark()
        } else {
            Self::light()
        }
    }

    /// Toàn bộ vai trò **màu chữ** `(tên, màu)` — dùng cho test tương phản và tài liệu.
    ///
    /// Không chứa bốn vai trò `player_bubble_*`: `player_bubble_fill`/`_edge` là **nền và
    /// viền**, cố ý chỉ chênh nhẹ so với `panel_fill`, nên nếu đưa vào đây thì bất biến
    /// "≥ 4.5:1 trên panel" sẽ mâu thuẫn với thiết kế. Dùng [`Self::bubble_roles`].
    pub fn all(self) -> [(&'static str, Color32); 11] {
        [
            ("success", self.success),
            ("danger", self.danger),
            ("warning", self.warning),
            ("info", self.info),
            ("neutral", self.neutral),
            ("highlight", self.highlight),
            ("thought", self.thought),
            ("scene", self.scene),
            ("system", self.system),
            ("inference", self.inference),
            ("hypothetical", self.hypothetical),
        ]
    }

    /// Bốn vai trò của bong bóng chat người chơi `(tên, màu)` — nền, chữ, viền, nhãn.
    pub fn bubble_roles(self) -> [(&'static str, Color32); 4] {
        [
            ("player_bubble_fill", self.player_bubble_fill),
            ("player_bubble_ink", self.player_bubble_ink),
            ("player_bubble_edge", self.player_bubble_edge),
            ("player_bubble_label", self.player_bubble_label),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Độ sáng tương đối theo WCAG 2.1 §relative luminance.
    fn relative_luminance(c: Color32) -> f64 {
        let channel = |raw: u8| {
            let s = f64::from(raw) / 255.0;
            if s <= 0.039_28 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
    }

    fn contrast(a: Color32, b: Color32) -> f64 {
        let (la, lb) = (relative_luminance(a), relative_luminance(b));
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// Nền panel và nền pha nhạt của cả hai theme — mọi màu chữ phải đọc được trên cả hai.
    const BACKGROUNDS: [(&str, Color32); 4] = [
        ("dark panel", Color32::from_rgb(0x23, 0x27, 0x2b)),
        ("dark bg", Color32::from_rgb(0x1c, 0x1f, 0x22)),
        ("light panel", Color32::from_rgb(0xff, 0xff, 0xff)),
        ("light bg", Color32::from_rgb(0xf7, 0xf6, 0xf2)),
    ];

    #[test]
    fn every_dark_role_meets_wcag_aa_on_dark_backgrounds() {
        for (role, color) in ThemePalette::dark().all() {
            for (bg_name, bg) in BACKGROUNDS.iter().filter(|(n, _)| n.starts_with("dark")) {
                let ratio = contrast(color, *bg);
                assert!(
                    ratio >= 4.5,
                    "theme tối, vai trò '{role}' (#{:02x}{:02x}{:02x}) trên {bg_name} \
                     chỉ đạt {ratio:.2}:1, cần ≥ 4.5:1",
                    color.r(),
                    color.g(),
                    color.b()
                );
            }
        }
    }

    #[test]
    fn every_light_role_meets_wcag_aa_on_light_backgrounds() {
        for (role, color) in ThemePalette::light().all() {
            for (bg_name, bg) in BACKGROUNDS.iter().filter(|(n, _)| n.starts_with("light")) {
                let ratio = contrast(color, *bg);
                assert!(
                    ratio >= 4.5,
                    "theme sáng, vai trò '{role}' (#{:02x}{:02x}{:02x}) trên {bg_name} \
                     chỉ đạt {ratio:.2}:1, cần ≥ 4.5:1",
                    color.r(),
                    color.g(),
                    color.b()
                );
            }
        }
    }

    #[test]
    fn dark_and_light_palettes_differ_in_every_role() {
        let dark = ThemePalette::dark().all();
        let light = ThemePalette::light().all();
        for (dark_role, light_role) in dark.iter().zip(light.iter()) {
            assert_eq!(
                dark_role.0, light_role.0,
                "hai bảng phải cùng thứ tự vai trò"
            );
            assert_ne!(
                dark_role.1, light_role.1,
                "vai trò '{}' không được dùng chung một màu cho hai theme",
                dark_role.0
            );
        }
    }

    #[test]
    fn from_visuals_follows_dark_mode_flag() {
        let mut visuals = egui::Visuals::dark();
        visuals.dark_mode = true;
        assert_eq!(ThemePalette::from_visuals(&visuals), ThemePalette::dark());
        visuals.dark_mode = false;
        assert_eq!(ThemePalette::from_visuals(&visuals), ThemePalette::light());
    }

    /// Bug 10: bong bóng chat của người chơi là **hình khối**, không phải chữ, nên
    /// `all()` (bất biến 4.5:1 trên panel) không áp được cho nền/viền. Bộ test riêng này
    /// khoá đúng thứ cần khoá: chữ đọc được **trên nền bong bóng**, và viền đủ tương phản
    /// để nhìn ra hình khối (WCAG 2.1 SC 1.4.11 — thành phần giao diện, ngưỡng 3:1).
    #[test]
    fn player_bubble_stays_legible_on_its_own_fill() {
        for (theme, palette, panel) in [
            (
                "tối",
                ThemePalette::dark(),
                Color32::from_rgb(0x23, 0x27, 0x2b),
            ),
            (
                "sáng",
                ThemePalette::light(),
                Color32::from_rgb(0xff, 0xff, 0xff),
            ),
        ] {
            let fill = palette.player_bubble_fill;

            let ink = contrast(palette.player_bubble_ink, fill);
            assert!(
                ink >= 4.5,
                "theme {theme}: chữ thân bong bóng trên nền chỉ đạt {ink:.2}:1, cần ≥ 4.5:1"
            );

            let label = contrast(palette.player_bubble_label, fill);
            assert!(
                label >= 4.5,
                "theme {theme}: nhãn \"Bạn\" trên nền bong bóng chỉ đạt {label:.2}:1, cần ≥ 4.5:1"
            );

            let edge = contrast(palette.player_bubble_edge, panel);
            assert!(
                edge >= 3.0,
                "theme {theme}: viền bong bóng trên panel chỉ đạt {edge:.2}:1, cần ≥ 3.0:1"
            );

            assert_ne!(
                fill, panel,
                "theme {theme}: nền bong bóng phải khác nền panel thì mới thấy khối"
            );
        }
    }

    /// Bốn vai trò bong bóng phải rẽ nhánh theo theme như mọi vai trò khác — nếu không,
    /// bong bóng tối sẽ dán lên nền sáng.
    #[test]
    fn bubble_roles_differ_between_themes() {
        for (dark_role, light_role) in ThemePalette::dark()
            .bubble_roles()
            .iter()
            .zip(ThemePalette::light().bubble_roles().iter())
        {
            assert_eq!(
                dark_role.0, light_role.0,
                "hai bảng phải cùng thứ tự vai trò bong bóng"
            );
            assert_ne!(
                dark_role.1, light_role.1,
                "vai trò bong bóng '{}' không được dùng chung một màu cho hai theme",
                dark_role.0
            );
        }
    }
}
