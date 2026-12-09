//! Roll "kẻ thù thiên đạo" — nhân vật bị thiên đạo ghét từ lúc sinh ra.
//!
//! Hệ quả (`.agent/rules/game-tutien-core.md`, yêu cầu S4): cảnh giới **khoá vĩnh viễn**
//! ở `Luyện Khí`, nhưng `tầng == cấp` theo tỉ lệ 1:1 nên không có trần nào — Luyện Khí
//! tầng 10 000 vẫn đánh được Hóa Thần. Toàn bộ kỹ năng từ Trúc Cơ trở lên bị chặn.
//!
//! Roll phải **tất định**: cùng `world_seed` luôn ra cùng kết quả, để khôi phục bản lưu
//! hoặc nhập lại cùng bản nháp không làm thay đổi số phận nhân vật.

use crate::domain::ids::DecisionSlotId;
use crate::domain::rng::DeterministicRng;

/// Namespace RNG riêng để roll này không đụng luồng roll của combat/loot.
pub const NAMESPACE: &str = "heaven_enemy";
/// Slot cố định: roll một lần cho cả đời nhân vật.
pub const SLOT: &str = "origin";
/// Tỉ lệ 5% — đủ hiếm để là "số phận đặc biệt", đủ thường để người chơi gặp khi lập
/// nhiều bản lưu.
pub const CHANCE_BP: u32 = 500;
/// Xác suất dùng khi roll ở chế độ kiểm thử/chẩn đoán.
pub const RULES_VERSION: &str = "heaven_enemy_v1";

/// Trả `true` nếu nhân vật chính của bản lưu này là kẻ thù thiên đạo.
pub fn roll(world_seed: u64) -> bool {
    let Ok(slot) = DecisionSlotId::new(SLOT) else {
        return false;
    };
    let mut rng = DeterministicRng::for_slot(world_seed, NAMESPACE, RULES_VERSION, &slot);
    rng.roll_chance_bp(CHANCE_BP)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roll_is_deterministic_for_the_same_seed() {
        let first = roll(42);
        for _ in 0..16 {
            assert_eq!(roll(42), first);
        }
    }

    #[test]
    fn roll_varies_across_seeds() {
        // 5% trên 400 seed: cả hai nhánh phải xuất hiện, nếu không roll đang bị kẹt.
        let hits = (0..400u64).filter(|s| roll(*s)).count();
        assert!(hits > 0, "không seed nào trúng — roll hỏng");
        assert!(hits < 400, "seed nào cũng trúng — roll hỏng");
    }
}
