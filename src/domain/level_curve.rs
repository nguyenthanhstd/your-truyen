//! Đường cong cấp độ (kinh nghiệm) theo kiểu MU Online nhưng **không có trần**.
//!
//! `need(n) = (n + 9) · n² · 10` — kinh nghiệm cần để đi từ cấp `n` lên cấp `n + 1`.
//! Càng lên cao càng khó theo bậc ba, nhưng luôn hữu hạn với mọi `n` trong `u64`:
//! `need(1) = 100`, `need(40) = 784 000`, `need(100) = 10 900 000`,
//! `need(4120) ≈ 7,01×10¹¹`.
//!
//! Kẻ thù thiên đạo vẫn dùng đúng đường cong này, chỉ khác là không bao giờ đổi cảnh
//! giới (xem [`crate::domain::realm_table`]).
//!
//! Thuần số học, không I/O.

/// Kinh nghiệm cần để đi từ cấp `level` lên cấp `level + 1`.
pub fn need(level: u32) -> u64 {
    let n = u64::from(level.max(1));
    n.saturating_mul(n)
        .saturating_mul(n.saturating_add(9))
        .saturating_mul(10)
}

/// Khoảng kinh nghiệm hợp lý mà AI được phép ban cho trong **một** lượt ở cấp `level`.
///
/// `(need / 8, need / 2)` — dưới ngưỡng này thì lượt chơi vô nghĩa, trên ngưỡng này thì
/// người chơi nhảy cấp quá nhanh và mất cảm giác tu luyện.
pub fn per_turn_band(level: u32) -> (u64, u64) {
    let n = need(level);
    ((n / 8).max(1), (n / 2).max(1))
}

/// Cấp mà từ đó [`practice_gain`] chạm cận dưới của [`per_turn_band`].
pub const RAMP_LEVELS: u32 = 400;

/// Điểm tu vi nhận được trong **một** lượt luyện tập ở cấp `level`.
///
/// Luôn nằm trong [`per_turn_band`] và trượt dần từ cận trên xuống cận dưới theo cấp:
/// cấp 1 cần ~2 lượt/tầng, từ cấp [`RAMP_LEVELS`] trở đi cần ~8 lượt/tầng, trong khi
/// ngưỡng tuyệt đối vẫn tăng theo bậc ba. Nhờ vậy luyện tập không bao giờ rơi vào
/// trạng thái "10 điểm/lượt" trước ngưỡng 784 000 của cấp 40 — đó là lỗi F25.
pub fn practice_gain(level: u32) -> u64 {
    let (low, high) = per_turn_band(level);
    let span = high.saturating_sub(low);
    let steps = u64::from(level.clamp(1, RAMP_LEVELS) - 1);
    let poured = span.saturating_mul(steps) / u64::from(RAMP_LEVELS - 1);
    high.saturating_sub(poured).max(low)
}

/// Kinh nghiệm mất khi chết (khoảng 10% của cấp hiện tại).
pub fn death_loss(level: u32) -> u64 {
    need(level) / 10
}

/// Tổng kinh nghiệm cần để đạt tới cấp `level` tính từ cấp 1.
///
/// Dùng cho hiển thị "tu vi tích luỹ"; tổng tới cấp 4120 vẫn nằm gọn trong `u64`.
pub fn total_to_reach(level: u32) -> u64 {
    let top = u64::from(level.max(1));
    let mut sum = 0u64;
    let mut n = 1u64;
    while n < top {
        sum = sum.saturating_add(need(n as u32));
        n += 1;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_matches_the_agreed_reference_points() {
        assert_eq!(need(1), 100);
        assert_eq!(need(40), 784_000);
        assert_eq!(need(100), 10_900_000);
        assert_eq!(need(400), 654_400_000);
        assert_eq!(need(4120), 700_872_976_000);
    }

    #[test]
    fn curve_is_strictly_increasing_and_never_overflows() {
        let mut previous = need(1);
        for level in 2..=4120 {
            let current = need(level);
            assert!(current > previous, "need phải tăng ở cấp {level}");
            previous = current;
        }
        assert_eq!(need(u32::MAX), u64::MAX, "phải bão hoà, không panic");
    }

    #[test]
    fn per_turn_band_is_ordered_and_non_zero() {
        for level in [1u32, 2, 40, 41, 400, 4120, 100_000] {
            let (low, high) = per_turn_band(level);
            assert!(low >= 1, "band dưới phải > 0 ở cấp {level}");
            assert!(low <= high, "band phải có thứ tự ở cấp {level}");
        }
        assert_eq!(per_turn_band(1), (12, 50));
    }

    #[test]
    fn practice_gain_stays_inside_the_per_turn_band() {
        for level in [1u32, 2, 10, 40, 41, 100, 400, 401, 4120, 1_000_000] {
            let (low, high) = per_turn_band(level);
            let gain = practice_gain(level);
            assert!(
                gain >= low && gain <= high,
                "gain {gain} phải nằm trong [{low}, {high}] ở cấp {level}"
            );
        }
    }

    #[test]
    fn practice_gain_decays_towards_the_lower_band() {
        // Cấp 1 nhận đúng cận trên (2 lượt mỗi tầng thuở ban đầu)...
        assert_eq!(practice_gain(1), per_turn_band(1).1);
        // ...và từ cấp RAMP_LEVELS trở đi chỉ còn đúng cận dưới.
        assert_eq!(practice_gain(RAMP_LEVELS), per_turn_band(RAMP_LEVELS).0);
        assert_eq!(practice_gain(4120), per_turn_band(4120).0);
        // Không bao giờ tăng lại theo cấp: mỗi lượt ở cấp cao hơn tuyệt đối lớn hơn,
        // nhưng **tỉ lệ so với ngưỡng** luôn giảm.
        let ratio_low = practice_gain(1) as f64 / need(1) as f64;
        let ratio_high = practice_gain(400) as f64 / need(400) as f64;
        assert!(
            ratio_high < ratio_low,
            "tỉ lệ tiến độ mỗi lượt phải giảm dần: {ratio_high} < {ratio_low}"
        );
    }

    #[test]
    fn death_loss_is_a_tenth_of_the_level_requirement() {
        assert_eq!(death_loss(1), 10);
        assert_eq!(death_loss(100), 1_090_000);
    }

    #[test]
    fn total_to_reach_is_zero_at_level_one() {
        assert_eq!(total_to_reach(1), 0);
        assert_eq!(total_to_reach(2), 100);
        assert_eq!(total_to_reach(4120), total_to_reach(4119) + need(4119));
    }
}
