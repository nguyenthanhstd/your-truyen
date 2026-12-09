//! Co giãn DPI / zoom / bố cục cho GUI desktop (T36).
//!
//! Toàn bộ hàm ở đây là hàm thuần, không mở cửa sổ, để kiểm thử được ở 100/150/200 %
//! và ở các giá trị rác do backend OS trả về. Chỉ [`apply_scale`] cần tới
//! [`egui::Context`] và nó chỉ ghi lại `pixels_per_point` + cỡ chữ.

/// DPI nền ứng với hệ số 1.0 (mốc "96 DPI" của Windows).
pub const BASE_DPI: f32 = 96.0;

/// Các bước DPI được hỗ trợ, đúng 1.00 / 1.50 / 2.00.
pub const SUPPORTED_DPI_SCALES: [f32; 3] = [1.0, 1.5, 2.0];

/// Sàn `pixels_per_point` — dưới mức này chữ không còn đọc được.
pub const MIN_PIXELS_PER_POINT: f32 = 0.75;

/// Trần `pixels_per_point` — trên mức này bố cục tràn ra ngoài cửa sổ.
pub const MAX_PIXELS_PER_POINT: f32 = 3.0;

/// Cỡ chữ truyện nhỏ nhất (point) còn đọc được.
pub const MIN_STORY_POINT: f32 = 9.0;

/// Cỡ chữ truyện lớn nhất (point) trước khi phải chuyển sang chế độ hẹp.
pub const MAX_STORY_POINT: f32 = 28.0;

/// Bề rộng tối thiểu (point) để bố cục hai cột còn dùng được; hẹp hơn phải
/// chuyển sang chế độ hẹp để không mất nút.
pub const MIN_WINDOW_POINTS_WIDE: f32 = 900.0;

/// Bắt giá trị scale bất kỳ của OS về bước được hỗ trợ gần nhất.
///
/// Giá trị không hữu hạn hoặc `<= 0` rơi về `1.0`. Khi hoà (ví dụ `1.25` cách đều
/// `1.0` và `1.5`) luôn chọn bước nhỏ hơn, để không tự ý phóng to giao diện.
pub fn snap_dpi_scale(raw: f32) -> f32 {
    if !raw.is_finite() || raw <= 0.0 {
        return SUPPORTED_DPI_SCALES[0];
    }

    let mut best = SUPPORTED_DPI_SCALES[0];
    let mut best_distance = f32::INFINITY;
    for candidate in SUPPORTED_DPI_SCALES {
        let distance = (raw - candidate).abs();
        if distance < best_distance {
            best_distance = distance;
            best = candidate;
        }
    }
    best
}

/// Đổi `pixels_per_point` sang phần trăm kiểu 100/150/200.
pub fn pixels_per_point_to_percent(pixels_per_point: f32) -> u16 {
    if !pixels_per_point.is_finite() || pixels_per_point <= 0.0 {
        return 100;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "giá trị đã được chặn vào khoảng dương hữu hạn"
    )]
    let percent = (pixels_per_point * 100.0).round() as u16;
    percent
}

/// Chặn `pixels_per_point` vào `[MIN_PIXELS_PER_POINT, MAX_PIXELS_PER_POINT]`.
pub fn clamp_pixels_per_point(pixels_per_point: f32) -> f32 {
    if pixels_per_point.is_nan() {
        return 1.0;
    }
    pixels_per_point.clamp(MIN_PIXELS_PER_POINT, MAX_PIXELS_PER_POINT)
}

/// Cỡ chữ truyện hiệu dụng (point) = cỡ gốc × hệ số chữ, chặn hai đầu.
///
/// `font_scale_percent` tính theo mốc 100.
pub fn effective_story_point_size(base_pt: f32, font_scale_percent: u16) -> f32 {
    if !base_pt.is_finite() || base_pt <= 0.0 {
        return MIN_STORY_POINT;
    }
    let scaled = base_pt * f32::from(font_scale_percent) / 100.0;
    if scaled.is_nan() {
        return MIN_STORY_POINT;
    }
    scaled.clamp(MIN_STORY_POINT, MAX_STORY_POINT)
}

/// `true` khi một dãy ngang cần `min_total_pt` point vẫn vừa trong `available_pt`
/// point ở mức `pixels_per_point` đã cho, tức không nút nào bị đẩy ra ngoài màn hình.
///
/// Mỗi mép phải chừa một pixel vật lý cho việc bắt điểm ảnh; ở DPI cao hơn khoản
/// dự phòng này nhỏ lại nên cùng một bề rộng point có thể vừa hơn.
pub fn fits_without_clipping(available_pt: f32, min_total_pt: f32, pixels_per_point: f32) -> bool {
    if !available_pt.is_finite() || available_pt <= 0.0 || !min_total_pt.is_finite() {
        return false;
    }
    if min_total_pt <= 0.0 {
        return true;
    }
    let pixels_per_point = clamp_pixels_per_point(pixels_per_point);
    let snap_slack_pt = 2.0 / pixels_per_point;
    min_total_pt + snap_slack_pt <= available_pt
}

/// Áp DPI scale và hệ số chữ vào một [`egui::Context`].
///
/// Cỡ chữ được tính lại từ cỡ mặc định của egui nhân hệ số chữ, nên gọi lại nhiều
/// lần với cùng tham số không làm chữ phình dần (hàm luỹ đẳng).
pub fn apply_scale(ctx: &egui::Context, pixels_per_point: f32, font_scale_percent: u16) {
    ctx.set_pixels_per_point(clamp_pixels_per_point(pixels_per_point));

    let base = egui::Style::default();
    ctx.all_styles_mut(|style| {
        for (text_style, font_id) in &mut style.text_styles {
            if let Some(base_font) = base.text_styles.get(text_style) {
                font_id.size = effective_story_point_size(base_font.size, font_scale_percent);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_keeps_supported_steps_and_rounds_noise() {
        assert!((snap_dpi_scale(1.0) - 1.0).abs() < f32::EPSILON);
        assert!((snap_dpi_scale(1.5) - 1.5).abs() < f32::EPSILON);
        assert!((snap_dpi_scale(2.0) - 2.0).abs() < f32::EPSILON);
        // 1.25 cách đều 1.0 và 1.5 -> chọn bước nhỏ hơn (1.0), đã ghim.
        assert!((snap_dpi_scale(1.25) - 1.0).abs() < f32::EPSILON);
        assert!((snap_dpi_scale(1.4) - 1.5).abs() < f32::EPSILON);
        assert!((snap_dpi_scale(1.9) - 2.0).abs() < f32::EPSILON);
        assert!((snap_dpi_scale(3.0) - 2.0).abs() < f32::EPSILON);
    }

    #[test]
    fn snap_falls_back_to_one_on_garbage_input() {
        assert!((snap_dpi_scale(f32::NAN) - 1.0).abs() < f32::EPSILON);
        assert!((snap_dpi_scale(f32::INFINITY) - 1.0).abs() < f32::EPSILON);
        assert!((snap_dpi_scale(f32::NEG_INFINITY) - 1.0).abs() < f32::EPSILON);
        assert!((snap_dpi_scale(-2.0) - 1.0).abs() < f32::EPSILON);
        assert!((snap_dpi_scale(0.0) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn percent_mapping_is_exact_for_supported_steps() {
        assert_eq!(pixels_per_point_to_percent(1.0), 100);
        assert_eq!(pixels_per_point_to_percent(1.5), 150);
        assert_eq!(pixels_per_point_to_percent(2.0), 200);
        assert_eq!(pixels_per_point_to_percent(f32::NAN), 100);
        assert_eq!(pixels_per_point_to_percent(-1.0), 100);
    }

    #[test]
    fn clamp_respects_bounds() {
        assert!((clamp_pixels_per_point(0.1) - MIN_PIXELS_PER_POINT).abs() < f32::EPSILON);
        assert!((clamp_pixels_per_point(9.0) - MAX_PIXELS_PER_POINT).abs() < f32::EPSILON);
        assert!((clamp_pixels_per_point(1.5) - 1.5).abs() < f32::EPSILON);
        assert!((clamp_pixels_per_point(f32::NAN) - 1.0).abs() < f32::EPSILON);
        assert!(
            (clamp_pixels_per_point(f32::NEG_INFINITY) - MIN_PIXELS_PER_POINT).abs() < f32::EPSILON
        );
        assert!(
            (clamp_pixels_per_point(f32::INFINITY) - MAX_PIXELS_PER_POINT).abs() < f32::EPSILON
        );
    }

    #[test]
    fn story_size_scales_linearly_between_bounds() {
        assert!((effective_story_point_size(15.0, 100) - 15.0).abs() < f32::EPSILON);
        assert!((effective_story_point_size(15.0, 125) - 18.75).abs() < f32::EPSILON);
        assert!((effective_story_point_size(16.0, 150) - 24.0).abs() < f32::EPSILON);
    }

    #[test]
    fn story_size_clamps_at_both_ends() {
        assert!((effective_story_point_size(15.0, 200) - MAX_STORY_POINT).abs() < f32::EPSILON);
        assert!((effective_story_point_size(6.0, 100) - MIN_STORY_POINT).abs() < f32::EPSILON);
        assert!((effective_story_point_size(15.0, 0) - MIN_STORY_POINT).abs() < f32::EPSILON);
        assert!((effective_story_point_size(f32::NAN, 100) - MIN_STORY_POINT).abs() < f32::EPSILON);
    }

    #[test]
    fn fits_without_clipping_true_when_room_is_enough() {
        assert!(fits_without_clipping(MIN_WINDOW_POINTS_WIDE, 880.0, 1.0));
        assert!(fits_without_clipping(1000.0, 900.0, 1.5));
        assert!(fits_without_clipping(100.0, 0.0, 1.0));
    }

    #[test]
    fn fits_without_clipping_false_when_controls_would_be_pushed_out() {
        assert!(!fits_without_clipping(800.0, 900.0, 1.0));
        assert!(!fits_without_clipping(0.0, 10.0, 1.0));
        assert!(!fits_without_clipping(f32::NAN, 10.0, 1.0));
    }

    #[test]
    fn fits_without_clipping_accounts_for_pixel_snap_slack() {
        // 901.5 point chứa 900 point + 2 pixel vật lý dự phòng:
        // ở 1.0x cần 902 -> không vừa; ở 2.0x chỉ cần 901 -> vừa.
        assert!(!fits_without_clipping(901.5, 900.0, 1.0));
        assert!(fits_without_clipping(901.5, 900.0, 2.0));
    }

    #[test]
    fn apply_scale_on_fresh_context_does_not_panic_and_clamps() {
        let ctx = egui::Context::default();
        apply_scale(&ctx, 99.0, 150);
        let ppp = ctx.pixels_per_point();
        assert!(
            (MIN_PIXELS_PER_POINT..=MAX_PIXELS_PER_POINT).contains(&ppp),
            "pixels_per_point {ppp} phải nằm trong biên"
        );

        apply_scale(&ctx, f32::NAN, 100);
        let ppp = ctx.pixels_per_point();
        assert!((MIN_PIXELS_PER_POINT..=MAX_PIXELS_PER_POINT).contains(&ppp));
    }

    #[test]
    fn apply_scale_scales_fonts_and_is_idempotent() {
        let ctx = egui::Context::default();
        apply_scale(&ctx, 1.0, 200);
        let body = ctx.style_of(egui::Theme::Dark).text_styles[&egui::TextStyle::Body].size;
        assert!((body - 26.0).abs() < 0.01, "Body 13pt x2 = 26, nhận {body}");

        apply_scale(&ctx, 1.0, 200);
        let body_again = ctx.style_of(egui::Theme::Dark).text_styles[&egui::TextStyle::Body].size;
        assert!(
            (body_again - body).abs() < 0.01,
            "gọi lại không được phình chữ: {body} -> {body_again}"
        );

        apply_scale(&ctx, 1.0, 100);
        let body_restored =
            ctx.style_of(egui::Theme::Dark).text_styles[&egui::TextStyle::Body].size;
        assert!((body_restored - 13.0).abs() < 0.01);
    }
}
