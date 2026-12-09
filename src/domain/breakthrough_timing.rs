//! Thời gian truyện mà một lần **đột phá cảnh giới** tiêu tốn (F31).
//!
//! Trước bản này `resolve_breakthrough` phát `elapsed_game_ms: 0`, nên vượt một cảnh
//! giới (ví dụ Trúc Cơ → Kết Đan) không tốn một phút nào: đồng hồ truyện đứng yên, và
//! vì `plan_froze_clock = total_elapsed_ms == 0` nên cả lượt bị hạ xuống nhịp kể chuyện
//! 15 phút. Trong truyện tiên hiệp, bế quan xung kích bình cảnh mới là thứ tốn thời gian
//! nhất — nên con số phải là **luật cứng của trò chơi**, không phải lựa chọn của AI.
//!
//! ## Vì sao là luật cứng
//!
//! `AttemptBreakthrough` không mang trường `duration_ms` (xem
//! [`crate::domain::action::ActionIntent`]) đúng như thiết kế: người chơi không "chọn"
//! bế quan bao lâu, họ chỉ chọn đột phá. Nếu model tự khai thời lượng thì đó là kẽ hở để
//! nó rút ngắn từ 100 năm xuống 1 giây. Toàn bộ con số vì thế được tính trong
//! [`crate::domain::cultivation_resolver::resolve_breakthrough`] từ chính cấp trước và
//! cấp sau — hai giá trị Rust đã biết chắc.
//!
//! ## Thang thời gian
//!
//! Ba mốc neo bám đúng nhịp truyện quen thuộc (Luyện Khí ~30 phút, Trúc Cơ ~1 ngày,
//! Kết Đan ~10 ngày), từ đó mỗi cảnh giới sau nhân **2,5** cho tới trần
//! [`CAP_STEP_MS`] (100 năm/cấp). Vượt **ranh giới cảnh giới** (tầng cuối của cảnh giới
//! này sang tầng 1 của cảnh giới kế) nhân thêm [`REALM_BORDER_MULTIPLIER`] — đó là cú
//! xung kích bình cảnh lớn, không phải lên tầng thường.
//!
//! Trần tồn tại **không** phải để giới hạn tu luyện (tu tiên không có trần): nó chỉ chặn
//! `u64` tràn và chặn một lượt chơi biến thành nhiều thiên niên kỷ. Từ cảnh giới index 11
//! (Thiên Tiên) trở đi mọi cấp đều tốn 100 năm, ranh giới 400 năm — vẫn là con số khổng
//! lồ, đúng chất "nhất nhập tiên môn thâm tự hải".
//!
//! Thuần số học, 0 I/O, 0 GUI.

use crate::domain::game_clock::{MS_PER_GAME_DAY, MS_PER_GAME_HOUR};
use crate::domain::realm_table;

/// Thời gian đột phá của cảnh giới đầu tiên (Luyện Khí): 30 phút truyện.
pub const FIRST_REALM_STEP_MS: u64 = 30 * 60_000;
/// Bước nhân giữa hai cảnh giới liền kề (dạng phân số `GROWTH_NUMERATOR / 2`).
const GROWTH_NUMERATOR: u64 = 5;
/// Trần thời gian cho **một cấp**: 100 năm truyện.
pub const CAP_STEP_MS: u64 = 36_500 * MS_PER_GAME_DAY;
/// Hệ số cho cú vượt ranh giới cảnh giới (tầng cuối → tầng 1 của cảnh giới sau).
pub const REALM_BORDER_MULTIPLIER: u64 = 4;
/// Thời gian đột phá lớn nhất một lần có thể phát ra (ranh giới ở trần).
pub const MAX_BREAKTHROUGH_MS: u64 = CAP_STEP_MS.saturating_mul(REALM_BORDER_MULTIPLIER);

/// Số mili-giây truyện để lên **một tầng** trong cảnh giới thứ `realm_index`.
///
/// Chỉ số cảnh giới lấy từ [`realm_table::realm_at`]; index 0 là Luyện Khí. Hàm thuần
/// nên tra được cả khi cảnh giới chưa tồn tại trong một bản lưu cũ.
pub fn cost_per_level_ms(realm_index: usize) -> u64 {
    // Ba mốc neo viết thẳng thay vì suy ra, để bảng thời gian đọc được như tài liệu
    // thiết kế và để test neo đúng con số người chơi cảm nhận.
    if realm_index == 0 {
        return FIRST_REALM_STEP_MS;
    }
    if realm_index == 1 {
        return MS_PER_GAME_DAY;
    }
    if realm_index == 2 {
        return 10 * MS_PER_GAME_DAY;
    }
    let mut step = 10 * MS_PER_GAME_DAY;
    // `u128` để phép nhân 2,5 không tràn trước khi kẹp trần; vòng lặp chạy tối đa bằng số
    // cảnh giới (69) nên chi phí không đáng kể.
    let mut value = u128::from(step);
    for _ in 3..=realm_index {
        value = value * u128::from(GROWTH_NUMERATOR) / 2;
        if value >= u128::from(CAP_STEP_MS) {
            return CAP_STEP_MS;
        }
    }
    step = u64::try_from(value).unwrap_or(CAP_STEP_MS);
    step.min(CAP_STEP_MS)
}

/// Thời gian truyện để đi từ `stage_before` lên `stage_after`.
///
/// Mốc neo lấy theo cảnh giới **đang rời đi** (`stage_before`), không phải cảnh giới đích:
/// cú vượt 40 → 41 là "xung kích bình cảnh của Luyện Khí", nên giá 30 phút × 4 = 2 giờ,
/// chứ không phải giá của Trúc Cơ. Nhờ vậy kẻ thù thiên đạo (cảnh giới khoá ở index 0,
/// tầng bằng cấp) luôn trả 30 phút mỗi tầng, đúng luật "không có trần nhưng cũng không
/// được nhảy cóc".
pub fn breakthrough_cost_ms(stage_before: u32, stage_after: u32, heaven_enemy: bool) -> u64 {
    let before = realm_table::realm_at(stage_before, heaven_enemy);
    let after = realm_table::realm_at(stage_after, heaven_enemy);
    let base = cost_per_level_ms(before.index);
    if before.index == after.index {
        base
    } else {
        base.saturating_mul(REALM_BORDER_MULTIPLIER)
    }
}

/// Nhãn thời lượng đọc được cho người chơi: `30 phút`, `2 giờ`, `10 ngày`, `1,7 năm`.
///
/// Không dùng [`crate::domain::action::duration_label_vi`] vì hàm đó dừng ở `12 giờ` —
/// đột phá cảnh giới cao tính bằng năm nên cần thêm bậc ngày/năm.
pub fn format_span_vi(ms: u64) -> String {
    if ms == 0 {
        return "tức thì".to_string();
    }
    if ms < 60_000 {
        return "dưới 1 phút".to_string();
    }
    if ms < MS_PER_GAME_HOUR {
        return format!("{} phút", ms / 60_000);
    }
    if ms < MS_PER_GAME_DAY {
        let hours = ms / MS_PER_GAME_HOUR;
        let minutes = (ms % MS_PER_GAME_HOUR) / 60_000;
        return if minutes == 0 {
            format!("{hours} giờ")
        } else {
            format!("{hours} giờ {minutes} phút")
        };
    }
    // Từ đây trở lên luôn là số ngày nguyên hoặc lẻ một chữ số thập phân; dùng `f64` vì
    // phép chia này chỉ để hiển thị, không bao giờ quay lại tính toán.
    let days = ms as f64 / MS_PER_GAME_DAY as f64;
    if days < 365.0 {
        let whole = ms / MS_PER_GAME_DAY;
        let tenths = (ms % MS_PER_GAME_DAY) * 10 / MS_PER_GAME_DAY;
        return if tenths == 0 || whole >= 100 {
            format!("{whole} ngày")
        } else {
            format!("{whole},{tenths} ngày")
        };
    }
    let years = days / 365.0;
    // Tròn 100 năm trở lên in số nguyên: "400 năm" dễ đọc hơn "400,0 năm", và trần
    // [`CAP_STEP_MS`] vốn đã là 36 500 ngày chẵn.
    if years >= 99.95 {
        return format!("{} năm", years.round() as u64);
    }
    let rounded = (years * 10.0).round() / 10.0;
    format!("{} năm", format!("{rounded:.1}").replace('.', ","))
}

/// Nhãn cho một lần đột phá: `true` khi cú đó vượt ranh giới cảnh giới.
pub fn crosses_realm_border(stage_before: u32, stage_after: u32, heaven_enemy: bool) -> bool {
    realm_table::realm_at(stage_before, heaven_enemy).index
        != realm_table::realm_at(stage_after, heaven_enemy).index
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_match_the_design_table() {
        assert_eq!(cost_per_level_ms(0), 30 * 60_000);
        assert_eq!(cost_per_level_ms(1), MS_PER_GAME_DAY);
        assert_eq!(cost_per_level_ms(2), 10 * MS_PER_GAME_DAY);
    }

    #[test]
    fn each_realm_multiplies_by_two_and_a_half_until_the_cap() {
        // 10 ngày → 25 ngày → 62,5 ngày, đúng bảng thời gian đã duyệt.
        assert_eq!(cost_per_level_ms(3), 25 * MS_PER_GAME_DAY);
        assert_eq!(cost_per_level_ms(4), 625 * MS_PER_GAME_DAY / 10);
        // 62,5 ngày × 2,5 = 156,25 ngày — giữ đúng phần lẻ, không cắt thành 156,2.
        assert_eq!(cost_per_level_ms(5), 15_625 * MS_PER_GAME_DAY / 100);
    }

    #[test]
    fn saturated_realms_all_cost_the_cap_and_never_overflow() {
        // Cảnh giới 11 (Thiên Tiên) chạm trần; mọi cảnh giới sau giữ nguyên trần thay vì
        // phình tiếp tới `u64::MAX`.
        for index in 11..=68 {
            assert_eq!(cost_per_level_ms(index), CAP_STEP_MS, "index {index}");
        }
        assert_eq!(CAP_STEP_MS, 36_500 * MS_PER_GAME_DAY);
        assert_eq!(MAX_BREAKTHROUGH_MS, CAP_STEP_MS * 4);
    }

    #[test]
    fn intra_realm_breakthrough_uses_the_plain_step() {
        // Luyện Khí tầng 1 → 2: 30 phút, không nhân ranh giới.
        assert_eq!(breakthrough_cost_ms(1, 2, false), 30 * 60_000);
        // Trúc Cơ 41 → 42: 1 ngày.
        assert_eq!(breakthrough_cost_ms(41, 42, false), MS_PER_GAME_DAY);
    }

    #[test]
    fn crossing_a_realm_border_multiplies_by_four() {
        // 40 → 41 là bình cảnh của Luyện Khí: 30 phút × 4 = 2 giờ.
        assert_eq!(breakthrough_cost_ms(40, 41, false), 4 * 30 * 60_000);
        assert!(crosses_realm_border(40, 41, false));
        assert!(!crosses_realm_border(1, 2, false));
        // 100 → 101: 1 ngày × 4.
        assert_eq!(breakthrough_cost_ms(100, 101, false), 4 * MS_PER_GAME_DAY);
    }

    #[test]
    fn heaven_enemy_always_pays_the_first_realm_step() {
        // Cảnh giới khoá ở Luyện Khí, tầng bằng cấp: không bao giờ vượt ranh giới, nên
        // 10 000 tầng vẫn là 10 000 × 30 phút chứ không nhảy sang thang Trúc Cơ.
        assert_eq!(breakthrough_cost_ms(40, 41, true), 30 * 60_000);
        assert_eq!(breakthrough_cost_ms(9_999, 10_000, true), 30 * 60_000);
        assert!(!crosses_realm_border(9_999, 10_000, true));
    }

    #[test]
    fn border_cost_never_exceeds_the_declared_maximum() {
        for stage in 1..=2_000u32 {
            let cost = breakthrough_cost_ms(stage, stage + 1, false);
            assert!(cost <= MAX_BREAKTHROUGH_MS, "stage {stage} → {cost}");
        }
    }

    #[test]
    fn spans_read_like_vietnamese() {
        assert_eq!(format_span_vi(0), "tức thì");
        assert_eq!(format_span_vi(30_000), "dưới 1 phút");
        assert_eq!(format_span_vi(30 * 60_000), "30 phút");
        assert_eq!(format_span_vi(MS_PER_GAME_HOUR), "1 giờ");
        assert_eq!(format_span_vi(2 * MS_PER_GAME_HOUR), "2 giờ");
        assert_eq!(format_span_vi(90 * 60_000), "1 giờ 30 phút");
        assert_eq!(format_span_vi(MS_PER_GAME_DAY), "1 ngày");
        assert_eq!(format_span_vi(10 * MS_PER_GAME_DAY), "10 ngày");
        assert_eq!(format_span_vi(100 * MS_PER_GAME_DAY), "100 ngày");
        // 62,5 ngày giữ một chữ số thập phân.
        assert_eq!(
            format_span_vi(62 * MS_PER_GAME_DAY + MS_PER_GAME_DAY / 2),
            "62,5 ngày"
        );
        assert_eq!(format_span_vi(CAP_STEP_MS), "100 năm");
        assert_eq!(format_span_vi(MAX_BREAKTHROUGH_MS), "400 năm");
    }
}
