//! Báo cáo năng lực trợ năng, tương phản màu và thứ tự tab (T36).
//!
//! Nguyên tắc: chỉ khai báo đúng những gì build hiện tại thực sự làm được trên
//! target đang biên dịch. Không quảng cáo `Supported` khi chưa kiểm thử với trình
//! đọc màn hình thật.

/// Phiên bản chính sách trợ năng; đổi khi tập năng lực hoặc thứ tự tab thay đổi.
pub const ACCESSIBILITY_POLICY_VERSION: &str = "a11y_v1";

/// Ngưỡng tương phản WCAG AA cho chữ thường, nhân 100 (450 = 4.5:1).
pub const MIN_CONTRAST_AA_X100: u16 = 450;

/// Mức hỗ trợ trình đọc màn hình mà build này dám khai báo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenReaderSupport {
    /// Target không có API trợ năng nào.
    Unavailable,
    /// Hoạt động qua cầu trợ năng của OS nhưng chưa kiểm thử đầy đủ.
    BestEffort,
    /// Có hỗ trợ tường minh và đã kiểm thử.
    Supported,
}

impl ScreenReaderSupport {
    /// Ba mức có thể khai báo.
    pub const ALL: [Self; 3] = [Self::Unavailable, Self::BestEffort, Self::Supported];

    /// Mã ổn định để ghi log / so sánh.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::BestEffort => "best_effort",
            Self::Supported => "supported",
        }
    }

    /// Nhãn tiếng Việt hiển thị cho người dùng.
    pub fn label_vi(self) -> &'static str {
        match self {
            Self::Unavailable => "Không hỗ trợ",
            Self::BestEffort => "Hỗ trợ tốt nhất có thể",
            Self::Supported => "Đã hỗ trợ và kiểm thử",
        }
    }
}

/// Ảnh chụp năng lực trợ năng của build hiện tại trên target hiện tại.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibilityCapability {
    /// Tên nền tảng, ví dụ `windows`, `linux`, `macos`, `other`.
    pub platform: &'static str,
    /// Mức hỗ trợ trình đọc màn hình.
    pub screen_reader: ScreenReaderSupport,
    /// Có tôn trọng chế độ tương phản cao của OS hay không.
    pub high_contrast_honored: bool,
    /// Có báo trạng thái đang gõ IME cho trợ năng hay không.
    pub ime_composition_reported: bool,
    /// Toàn bộ luồng thao tác có làm được chỉ bằng bàn phím hay không.
    pub keyboard_only_navigable: bool,
    /// Ngưỡng tương phản tối thiểu cam kết, nhân 100 (WCAG AA = 450).
    pub min_contrast_ratio_x100: u16,
}

/// Báo cáo năng lực trợ năng của build hiện tại.
pub fn capability_report() -> AccessibilityCapability {
    AccessibilityCapability {
        platform: current_platform(),
        screen_reader: screen_reader_support(),
        high_contrast_honored: high_contrast_honored(),
        ime_composition_reported: true,
        keyboard_only_navigable: true,
        min_contrast_ratio_x100: MIN_CONTRAST_AA_X100,
    }
}

/// Tên nền tảng ổn định dùng trong báo cáo và nhật ký.
pub fn current_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "other"
    }
}

/// Mức hỗ trợ trình đọc màn hình theo target. Trung thực: chưa nền tảng nào được
/// khai `Supported` vì chưa có bài kiểm thử tự động với trình đọc màn hình thật.
pub fn screen_reader_support() -> ScreenReaderSupport {
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    {
        ScreenReaderSupport::BestEffort
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        ScreenReaderSupport::Unavailable
    }
}

/// Chỉ khai báo tôn trọng tương phản cao trên nền tảng có tín hiệu OS tương ứng.
pub fn high_contrast_honored() -> bool {
    cfg!(any(
        target_os = "windows",
        target_os = "linux",
        target_os = "macos"
    ))
}

/// Độ sáng tương đối theo WCAG 2.x của một màu sRGB (kênh 0..=255).
pub fn relative_luminance(r: u8, g: u8, b: u8) -> f32 {
    fn linearize(channel: u8) -> f32 {
        let c = f32::from(channel) / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linearize(r) + 0.7152 * linearize(g) + 0.0722 * linearize(b)
}

/// Tỷ lệ tương phản giữa hai màu, luôn nằm trong `1.0..=21.0`.
pub fn contrast_ratio(a: (u8, u8, u8), b: (u8, u8, u8)) -> f32 {
    let la = relative_luminance(a.0, a.1, a.2);
    let lb = relative_luminance(b.0, b.1, b.2);
    let (lighter, darker) = if la >= lb { (la, lb) } else { (lb, la) };
    ((lighter + 0.05) / (darker + 0.05)).clamp(1.0, 21.0)
}

/// `true` khi cặp màu đạt WCAG AA cho chữ thường (>= 4.5:1).
pub fn meets_aa_normal_text(a: (u8, u8, u8), b: (u8, u8, u8)) -> bool {
    contrast_ratio(a, b) >= 4.5
}

/// Vùng giao diện mà một điểm dừng focus thuộc về, dùng để khẳng định thứ tự tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusStop {
    MenuBar,
    SavesPanel,
    Transcript,
    Composer,
    ProgressPanel,
    StatusBar,
}

impl FocusStop {
    /// Toàn bộ điểm dừng focus, cũng chính là thứ tự tab chuẩn.
    pub const ALL: [Self; 6] = [
        Self::MenuBar,
        Self::SavesPanel,
        Self::Transcript,
        Self::Composer,
        Self::ProgressPanel,
        Self::StatusBar,
    ];

    /// Mã ổn định để ghi log / so sánh.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MenuBar => "menu_bar",
            Self::SavesPanel => "saves_panel",
            Self::Transcript => "transcript",
            Self::Composer => "composer",
            Self::ProgressPanel => "progress_panel",
            Self::StatusBar => "status_bar",
        }
    }

    /// Nhãn tiếng Việt hiển thị cho người dùng.
    pub fn label_vi(self) -> &'static str {
        match self {
            Self::MenuBar => "Thanh menu",
            Self::SavesPanel => "Bảng bản lưu",
            Self::Transcript => "Khung truyện",
            Self::Composer => "Ô nhập lệnh",
            Self::ProgressPanel => "Bảng tiến trình",
            Self::StatusBar => "Thanh trạng thái",
        }
    }
}

/// Thứ tự tab chuẩn — đúng bằng [`FocusStop::ALL`].
pub fn tab_order() -> &'static [FocusStop] {
    &FocusStop::ALL
}

/// `true` khi một control không bị bỏ ngoài vùng nhìn thấy.
///
/// Control phải vừa hiển thị vừa bật mới tới được; control ẩn hoặc bị vô hiệu hoá
/// không tính là tới được (người dùng bàn phím không thể chạm tới nó).
pub fn control_reachable(visible: bool, enabled: bool) -> bool {
    visible && enabled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_report_is_honest_for_current_target() {
        let report = capability_report();
        assert_eq!(report.platform, current_platform());
        assert_eq!(report.screen_reader, screen_reader_support());
        assert!(report.keyboard_only_navigable);
        assert!(report.min_contrast_ratio_x100 >= MIN_CONTRAST_AA_X100);
        assert!(report.ime_composition_reported);
    }

    #[test]
    fn screen_reader_is_never_overclaimed() {
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        assert_eq!(screen_reader_support(), ScreenReaderSupport::BestEffort);
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        assert_eq!(screen_reader_support(), ScreenReaderSupport::Unavailable);
    }

    #[test]
    fn luminance_of_white_is_one_and_black_is_zero() {
        assert!((relative_luminance(255, 255, 255) - 1.0).abs() < 1e-4);
        assert!(relative_luminance(0, 0, 0).abs() < 1e-6);
    }

    #[test]
    fn contrast_black_on_white_is_about_twenty_one() {
        let ratio = contrast_ratio((0, 0, 0), (255, 255, 255));
        assert!((ratio - 21.0).abs() < 0.05, "nhận {ratio}");
        assert!((contrast_ratio((255, 255, 255), (0, 0, 0)) - ratio).abs() < 1e-5);
    }

    #[test]
    fn contrast_of_same_colour_is_one() {
        assert!((contrast_ratio((30, 30, 30), (30, 30, 30)) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn aa_normal_text_accepts_known_good_pair() {
        assert!(meets_aa_normal_text((0, 0, 0), (255, 255, 255)));
        assert!(meets_aa_normal_text((33, 33, 33), (250, 250, 250)));
    }

    #[test]
    fn aa_normal_text_rejects_known_low_contrast_pair() {
        assert!(!meets_aa_normal_text((150, 150, 150), (255, 255, 255)));
        assert!(!meets_aa_normal_text((120, 120, 120), (110, 110, 110)));
    }

    #[test]
    fn tab_order_matches_all_and_is_unique() {
        let order = tab_order();
        assert_eq!(order, &FocusStop::ALL);
        assert_eq!(order.len(), 6);
        for (index, stop) in order.iter().enumerate() {
            assert!(
                !order[..index].contains(stop),
                "điểm dừng trùng lặp: {}",
                stop.as_str()
            );
        }
    }

    #[test]
    fn focus_stop_strings_are_total_and_distinct() {
        let mut codes = Vec::new();
        let mut labels = Vec::new();
        for stop in FocusStop::ALL {
            assert!(!stop.as_str().is_empty());
            assert!(!stop.label_vi().is_empty());
            assert!(!codes.contains(&stop.as_str()));
            assert!(!labels.contains(&stop.label_vi()));
            codes.push(stop.as_str());
            labels.push(stop.label_vi());
        }
        assert_eq!(codes.len(), 6);
        assert_eq!(labels.len(), 6);
    }

    #[test]
    fn screen_reader_levels_are_total_and_distinct() {
        let codes: Vec<_> = ScreenReaderSupport::ALL
            .iter()
            .map(|s| s.as_str())
            .collect();
        let labels: Vec<_> = ScreenReaderSupport::ALL
            .iter()
            .map(|s| s.label_vi())
            .collect();
        assert_eq!(codes.len(), 3);
        assert_eq!(labels.len(), 3);
        for code in &codes {
            assert!(!code.is_empty());
        }
        for label in &labels {
            assert!(!label.is_empty());
        }
        assert!(codes.contains(&"best_effort"));
        assert!(codes.contains(&"unavailable"));
    }

    #[test]
    fn control_reachable_requires_visible_and_enabled() {
        assert!(control_reachable(true, true));
        assert!(!control_reachable(false, true));
        assert!(!control_reachable(true, false));
        assert!(!control_reachable(false, false));
    }
}
