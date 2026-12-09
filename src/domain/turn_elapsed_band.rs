//! Dải thời gian trôi hợp lý cho **một lượt** kể chuyện, và phép kẹp đề xuất của model.
//!
//! ## Vì sao cần
//!
//! Trước bản này, lượt kể chuyện cộng phẳng
//! [`NARRATIVE_TURN_ELAPSED_MS`](crate::domain::narrative_effect_resolver::NARRATIVE_TURN_ELAPSED_MS)
//! = 15 phút, bất kể lời kể là "ta nhìn quanh" hay "ta chạy trốn suốt đêm". Người chơi báo
//! đúng: chạy trốn mà đồng hồ nhích từ 06h00 sang 06h01, trong khi lời kể tả một cuộc vật
//! lộn dài. Ngược lại một câu "ta ngồi xuống" cũng bị tính 15 phút.
//!
//! Cách sửa không phải "cho model tự do đặt số" — NHAT-KY 147 cấm đúng điều đó: mẫu ghi
//! cứng `60000` từng khiến model chép y nguyên rồi bị `FinalVerifier` bước 7 từ chối sáu
//! vòng và chết lượt. Cách sửa là **model đề xuất trong một dải, Rust kẹp về dải** — cùng
//! nguyên tắc đã dùng cho `stat_delta` (trần 60 %, sàn 0) và cho
//! [`breakthrough_timing`](crate::domain::breakthrough_timing).
//!
//! ## Luật
//!
//! 1. Đề xuất **dưới** sàn bị nâng lên sàn, **trên** trần bị hạ về trần. Không từ chối:
//!    từ chối một con số mà model không thể suy ra chính xác là cách chắc chắn nhất để
//!    giết lượt (NHAT-KY 147, 169).
//! 2. Số `0` của model được hiểu là "không khai" ⇒ Rust dùng mốc mặc định của dải.
//! 3. Mọi phép tính bão hoà: `u64` cộng tràn sẽ thành `0` và đồng hồ chạy ngược.
//!
//! Thuần số học, không I/O.

use crate::domain::action::ActionIntent;
use crate::domain::game_clock::MS_PER_GAME_HOUR;
use crate::domain::narrative_effect_resolver::NARRATIVE_TURN_ELAPSED_MS;

/// Một dải thời gian đóng: `[min_ms, max_ms]` kèm mốc mặc định khi model không khai.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElapsedBand {
    pub min_ms: u64,
    pub max_ms: u64,
    pub default_ms: u64,
}

impl ElapsedBand {
    const fn new(min_ms: u64, max_ms: u64, default_ms: u64) -> Self {
        Self {
            min_ms,
            max_ms,
            default_ms,
        }
    }

    /// Kẹp một đề xuất của model về dải. `0` được hiểu là "không khai".
    ///
    /// Trả `(ms, was_clamped)`. Cờ thứ hai để tầng gọi ghi được nhật ký "model xin 3 ngày,
    /// Rust hạ về 2 giờ" mà không phải so sánh lại.
    pub fn clamp(&self, proposed_ms: u64) -> (u64, bool) {
        if proposed_ms == 0 {
            return (self.default_ms, false);
        }
        if proposed_ms < self.min_ms {
            return (self.min_ms, true);
        }
        if proposed_ms > self.max_ms {
            return (self.max_ms, true);
        }
        (proposed_ms, false)
    }

    /// Câu mô tả dải để nhét vào prompt: `từ 5 phút đến 2 giờ`.
    pub fn describe_vi(&self) -> String {
        format!(
            "từ {} đến {}",
            crate::domain::breakthrough_timing::format_span_vi(self.min_ms),
            crate::domain::breakthrough_timing::format_span_vi(self.max_ms)
        )
    }
}

/// Dải cho một lượt **kể chuyện thuần** (không có node tất định nào chạy được).
///
/// Dải rộng có chủ ý: một câu "ta nhìn quanh" là vài phút, một cuộc chạy trốn qua đêm là
/// vài giờ. Trần 8 giờ chặn trường hợp model tả "ba ngày ba đêm" cho một lượt — nếu người
/// chơi thật sự muốn ngủ một đêm thì đó là hành động `rest`, có resolver riêng.
pub const NARRATIVE_BAND: ElapsedBand =
    ElapsedBand::new(5 * 60_000, 8 * MS_PER_GAME_HOUR, NARRATIVE_TURN_ELAPSED_MS);

/// Dải cho lượt **hành động ngắn trong cùng một chỗ**: nói, quan sát, tra hỏi, dùng vật
/// phẩm, tương tác.
pub const SHORT_ACTION_BAND: ElapsedBand = ElapsedBand::new(60_000, 2 * MS_PER_GAME_HOUR, 600_000);

/// Dải cho lượt **chiến đấu / chạy trốn**: vài giây tới vài giờ.
pub const COMBAT_BAND: ElapsedBand = ElapsedBand::new(60_000, 6 * MS_PER_GAME_HOUR, 1_800_000);

/// Trả dải áp cho một intent của kế hoạch **đã duyệt**.
///
/// Chỉ dùng cho các intent **không có resolver tất định** hoặc có nhưng trả 0 ms — intent
/// có thời lượng riêng (`cultivate`, `rest`, `move`) đã tự chốt số của nó và không đi qua
/// đây.
pub fn band_for_intent(intent: &ActionIntent) -> ElapsedBand {
    match intent {
        ActionIntent::Move { .. } | ActionIntent::Cultivate { .. } | ActionIntent::Rest { .. } => {
            // Ba intent này có resolver riêng quyết định thời lượng; dải ở đây chỉ là lưới
            // an toàn nếu resolver trả 0 (ví dụ `move` tới chính chỗ đang đứng).
            NARRATIVE_BAND
        }
        ActionIntent::Attack { .. }
        | ActionIntent::Retreat { .. }
        | ActionIntent::UseAbility { .. }
        | ActionIntent::AttemptBreakthrough => COMBAT_BAND,
        ActionIntent::Speak { .. }
        | ActionIntent::Inspect { .. }
        | ActionIntent::Interact { .. }
        | ActionIntent::UseItem { .. }
        | ActionIntent::Buy { .. }
        | ActionIntent::Sell { .. }
        | ActionIntent::ApplyEffect { .. }
        | ActionIntent::Delegate { .. }
        | ActionIntent::Research { .. }
        | ActionIntent::ProposeContract { .. }
        | ActionIntent::Wait { .. } => SHORT_ACTION_BAND,
    }
}

/// Tổng hợp dải cho cả một kế hoạch: **hợp** các dải của mọi node.
///
/// Hợp chứ không phải giao: một kế hoạch vừa nói chuyện vừa chạy trốn phải được phép kéo
/// dài tới trần của nhánh dài nhất, nếu không lượt hay nhất lại bị kẹp ngắn nhất.
pub fn band_for_plan<'a>(intents: impl IntoIterator<Item = &'a ActionIntent>) -> ElapsedBand {
    let mut band = SHORT_ACTION_BAND;
    let mut seen = false;
    for intent in intents {
        let other = band_for_intent(intent);
        if !seen {
            band = other;
            seen = true;
            continue;
        }
        band = ElapsedBand::new(
            band.min_ms.min(other.min_ms),
            band.max_ms.max(other.max_ms),
            band.default_ms.max(other.default_ms),
        );
    }
    band
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ids::{EntityId, LocationId};

    fn loc() -> LocationId {
        LocationId::new("loc_1").expect("loc id")
    }

    fn entity() -> EntityId {
        EntityId::new("npc_1").expect("entity id")
    }

    #[test]
    fn zero_means_not_stated_and_uses_the_default() {
        let (ms, clamped) = NARRATIVE_BAND.clamp(0);
        assert_eq!(ms, NARRATIVE_TURN_ELAPSED_MS);
        assert!(!clamped);
    }

    #[test]
    fn inside_the_band_is_kept_verbatim() {
        let (ms, clamped) = NARRATIVE_BAND.clamp(45 * 60_000);
        assert_eq!(ms, 45 * 60_000);
        assert!(!clamped);
    }

    #[test]
    fn below_the_floor_is_lifted_and_reported() {
        let (ms, clamped) = NARRATIVE_BAND.clamp(1_000);
        assert_eq!(ms, NARRATIVE_BAND.min_ms);
        assert!(clamped);
    }

    #[test]
    fn above_the_ceiling_is_lowered_and_reported() {
        // Model xin ba ngày cho một lượt kể chuyện — hạ về trần 8 giờ.
        let (ms, clamped) = NARRATIVE_BAND.clamp(3 * 24 * MS_PER_GAME_HOUR);
        assert_eq!(ms, NARRATIVE_BAND.max_ms);
        assert!(clamped);
    }

    #[test]
    fn a_plan_band_unions_its_nodes() {
        let intents = vec![
            ActionIntent::Speak {
                channel: None,
                target_ids: vec![entity()],
                text: "Chào.".to_string(),
            },
            ActionIntent::Attack {
                target_id: entity(),
            },
        ];
        let band = band_for_plan(&intents);
        // Hợp: trần lấy của combat (6 giờ), không phải của speak (2 giờ).
        assert_eq!(band.max_ms, COMBAT_BAND.max_ms);
    }

    #[test]
    fn an_empty_plan_falls_back_to_the_short_band() {
        let band = band_for_plan(std::iter::empty());
        assert_eq!(band, SHORT_ACTION_BAND);
    }

    #[test]
    fn combat_intents_get_the_combat_band() {
        assert_eq!(
            band_for_intent(&ActionIntent::Retreat {
                to_location_id: Some(loc())
            }),
            COMBAT_BAND
        );
    }

    #[test]
    fn describe_vi_reads_as_a_human_range() {
        assert_eq!(NARRATIVE_BAND.describe_vi(), "từ 5 phút đến 8 giờ");
    }
}
