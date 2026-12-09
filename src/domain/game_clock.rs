//! Đồng hồ truyện 24 giờ hiển thị cho người chơi: `Ngày 1 lúc 06h00`.
//!
//! `game_time_ms` là **thời gian truyện tích luỹ** kể từ lúc bắt đầu bản lưu, không phải
//! đồng hồ thực. Vì thế `format_clock` suy ra "ngày" từ chính elapsed chứ không lưu thêm
//! cột epoch nào.
//!
//! Một ngày truyện **bắt đầu lúc 06h00**, không phải 00h00 — nhân vật tỉnh dậy lúc rạng
//! sáng, nên `elapsed = 0` phải đọc là `Ngày 1 lúc 06h00`. Nhưng **số ngày vẫn nhảy khi
//! qua nửa đêm**, giống lịch thật: người chơi đọc `Ngày 1 lúc 23h00` rồi `Ngày 2 lúc
//! 01h00`, chứ không phải `Ngày 1 lúc 01h00` sau `Ngày 1 lúc 23h00`. Hệ quả: Ngày 1 chỉ
//! dài 18 giờ (06h00 → 23h59), các ngày sau đủ 24 giờ.
//!
//! Thuần số học, không I/O.

/// Số mili-giây trong một giờ truyện.
pub const MS_PER_GAME_HOUR: u64 = 3_600_000;
/// Số mili-giây trong một ngày truyện (24 giờ).
pub const MS_PER_GAME_DAY: u64 = 24 * MS_PER_GAME_HOUR;
/// Mốc bắt đầu một ngày truyện, tính bằng mili-giây trong ngày: 06h00.
pub const DAY_START_MS: u64 = 6 * MS_PER_GAME_HOUR;

/// Định dạng `game_time_ms` tích luỹ thành nhãn 24 giờ: `Ngày 3 lúc 14h05`.
///
/// `elapsed = 0` → `Ngày 1 lúc 06h00` (giờ nhân vật tỉnh dậy).
pub fn format_clock(game_time_ms: u64) -> String {
    // Số ngày đếm theo lịch thật, nên phải dịch thêm 06h trước khi chia: đúng
    // `elapsed = 18h` là nửa đêm, tức bắt đầu Ngày 2.
    let day = 1 + game_time_ms.saturating_add(DAY_START_MS) / MS_PER_GAME_DAY;
    let time_of_day = (DAY_START_MS + game_time_ms % MS_PER_GAME_DAY) % MS_PER_GAME_DAY;
    let hours = time_of_day / MS_PER_GAME_HOUR;
    let minutes = (time_of_day % MS_PER_GAME_HOUR) / 60_000;
    format!("Ngày {day} lúc {hours:02}h{minutes:02}")
}

/// Tên buổi trong ngày của `game_time_ms`: `buổi sáng`, `buổi trưa`, `buổi chiều`,
/// `buổi tối`, `ban đêm`.
///
/// Vì sao cần: model chỉ được đọc thời gian qua prompt dạng chữ, và số `06h00` một mình
/// không đủ để nó đừng tả "sương đen đặc quánh". Người chơi đã báo đúng lỗi đó — đồng hồ
/// 06h00 mà lời kể là đêm. Một câu `buổi sáng` ràng buộc ánh sáng mạnh hơn giờ số.
///
/// Mốc chia theo cách nói thường ngày ở Việt Nam, không theo mốc thiên văn:
/// 05h–10h59 sáng · 11h–12h59 trưa · 13h–17h59 chiều · 18h–21h59 tối · 22h–04h59 đêm.
pub fn time_of_day_vi(game_time_ms: u64) -> &'static str {
    let time_of_day = (DAY_START_MS + game_time_ms % MS_PER_GAME_DAY) % MS_PER_GAME_DAY;
    let hours = time_of_day / MS_PER_GAME_HOUR;
    match hours {
        5..=10 => "buổi sáng",
        11..=12 => "buổi trưa",
        13..=17 => "buổi chiều",
        18..=21 => "buổi tối",
        _ => "ban đêm",
    }
}

/// Nhãn đầy đủ để đưa vào prompt: `Ngày 1 lúc 06h00 (buổi sáng)`.
pub fn format_clock_with_part_of_day(game_time_ms: u64) -> String {
    format!(
        "{} ({})",
        format_clock(game_time_ms),
        time_of_day_vi(game_time_ms)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_elapsed_is_day_one_at_six_in_the_morning() {
        assert_eq!(format_clock(0), "Ngày 1 lúc 06h00");
    }

    #[test]
    fn quarters_of_an_hour_render_as_two_digit_minutes() {
        assert_eq!(format_clock(45 * 60_000), "Ngày 1 lúc 06h45");
        assert_eq!(format_clock(5 * 60_000), "Ngày 1 lúc 06h05");
    }

    #[test]
    fn a_full_day_advances_the_day_number_not_the_label() {
        assert_eq!(format_clock(MS_PER_GAME_DAY), "Ngày 2 lúc 06h00");
        assert_eq!(format_clock(2 * MS_PER_GAME_DAY), "Ngày 3 lúc 06h00");
    }

    #[test]
    fn the_last_millisecond_of_day_one_is_just_before_midnight() {
        // 06h00 + 18h = nửa đêm → bắt đầu Ngày 2, nên 1ms trước đó vẫn là Ngày 1.
        assert_eq!(format_clock(18 * MS_PER_GAME_HOUR - 1), "Ngày 1 lúc 23h59");
        // 1ms trước mốc 24h elapsed là 05h59 của Ngày 2.
        assert_eq!(format_clock(MS_PER_GAME_DAY - 1), "Ngày 2 lúc 05h59");
    }

    #[test]
    fn evening_hours_stay_within_the_same_day() {
        // 06h00 + 17h = 23h00, vẫn là Ngày 1.
        assert_eq!(format_clock(17 * MS_PER_GAME_HOUR), "Ngày 1 lúc 23h00");
        // 06h00 + 19h = 01h00 hôm sau → Ngày 2.
        assert_eq!(format_clock(19 * MS_PER_GAME_HOUR), "Ngày 2 lúc 01h00");
    }

    #[test]
    fn part_of_day_covers_all_five_bands() {
        // elapsed = 0 → 06h00.
        assert_eq!(time_of_day_vi(0), "buổi sáng");
        // +5h → 11h00.
        assert_eq!(time_of_day_vi(5 * MS_PER_GAME_HOUR), "buổi trưa");
        // +8h → 14h00.
        assert_eq!(time_of_day_vi(8 * MS_PER_GAME_HOUR), "buổi chiều");
        // +13h → 19h00.
        assert_eq!(time_of_day_vi(13 * MS_PER_GAME_HOUR), "buổi tối");
        // +17h → 23h00.
        assert_eq!(time_of_day_vi(17 * MS_PER_GAME_HOUR), "ban đêm");
    }

    #[test]
    fn part_of_day_wraps_past_midnight() {
        // 06h00 + 19h = 01h00 hôm sau, vẫn là ban đêm.
        assert_eq!(time_of_day_vi(19 * MS_PER_GAME_HOUR), "ban đêm");
        // 06h00 + 23h = 05h00 hôm sau → sáng.
        assert_eq!(time_of_day_vi(23 * MS_PER_GAME_HOUR), "buổi sáng");
    }

    #[test]
    fn clock_with_part_of_day_renders_both_halves() {
        assert_eq!(
            format_clock_with_part_of_day(0),
            "Ngày 1 lúc 06h00 (buổi sáng)"
        );
        assert_eq!(
            format_clock_with_part_of_day(13 * MS_PER_GAME_HOUR),
            "Ngày 1 lúc 19h00 (buổi tối)"
        );
    }
}
