//! Bộ sinh số giả ngẫu nhiên tất định gắn namespace (`RV01`, `.plan/24 §2.3`).
//!
//! Mọi roll RNG của game phải đi qua `DeterministicRng` với seed suy ra từ
//! `(world_seed, rng_namespace, rules_version, decision_slot_id)`. Không lấy ID model,
//! thời gian hệ thống hay `rand::thread_rng()` làm seed — cùng plan/seed/version phải
//! cho cùng receipt.

use rand_chacha::ChaCha8Rng;
use rand_core::{Rng, SeedableRng};
use sha2::{Digest, Sha256};

use crate::domain::ids::DecisionSlotId;

/// Suy ra seed 32 byte cho một decision slot. Chiều dài từng phần được ghi kèm để
/// không có hai bộ tham số khác nhau nào tạo cùng chuỗi byte (chống đụng độ nối chuỗi).
pub fn derive_slot_seed(
    world_seed: u64,
    rng_namespace: &str,
    rules_version: &str,
    decision_slot_id: &DecisionSlotId,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"yourtruyen-rng-v1");
    hasher.update(world_seed.to_le_bytes());
    for part in [
        rng_namespace.as_bytes(),
        rules_version.as_bytes(),
        decision_slot_id.as_str().as_bytes(),
    ] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// Sinh số ngẫu nhiên trên `[0, exclusive_upper)` theo phương pháp loại bỏ để không
/// lệch phân phối. Trả `0` khi biên là 0.
fn bounded_u64(rng: &mut ChaCha8Rng, exclusive_upper: u64) -> u64 {
    if exclusive_upper == 0 {
        return 0;
    }
    // Vùng chấp nhận: bội số lớn nhất của `exclusive_upper` nằm trong u64.
    let zone = u64::MAX - (u64::MAX % exclusive_upper);
    loop {
        let candidate = rng.next_u64();
        if candidate < zone {
            return candidate % exclusive_upper;
        }
    }
}

/// Bộ roll tất định cho một slot. Mọi phương thức lấy mẫu cùng một luồng nên thứ tự
/// gọi phải cố định trong resolver.
pub struct DeterministicRng {
    inner: ChaCha8Rng,
}

impl DeterministicRng {
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self {
            inner: ChaCha8Rng::from_seed(seed),
        }
    }

    pub fn for_slot(
        world_seed: u64,
        rng_namespace: &str,
        rules_version: &str,
        slot: &DecisionSlotId,
    ) -> Self {
        Self::from_seed(derive_slot_seed(
            world_seed,
            rng_namespace,
            rules_version,
            slot,
        ))
    }

    /// Giá trị nguyên trên `[0, exclusive_upper)`.
    pub fn roll_below(&mut self, exclusive_upper: u64) -> u64 {
        bounded_u64(&mut self.inner, exclusive_upper)
    }

    /// Điểm phần vạn trên `[0, 10000)` — dùng khớp với cơ chế "50/50" (`< 5000`).
    pub fn roll_basis_points(&mut self) -> u32 {
        bounded_u64(&mut self.inner, 10_000) as u32
    }

    /// Trúng hay không dựa trên xác suất phần vạn (`chance_bp` trên `10_000`).
    /// `chance_bp >= 10000` luôn trúng; `0` không bao giờ trúng.
    pub fn roll_chance_bp(&mut self, chance_bp: u32) -> bool {
        if chance_bp == 0 {
            return false;
        }
        if chance_bp >= 10_000 {
            return true;
        }
        self.roll_below(10_000) < u64::from(chance_bp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(id: &str) -> DecisionSlotId {
        DecisionSlotId::new(id).unwrap()
    }

    #[test]
    fn same_seed_replays_identically() {
        let mut a = DeterministicRng::for_slot(42, "combat", "rules_v1", &slot("slot_1"));
        let mut b = DeterministicRng::for_slot(42, "combat", "rules_v1", &slot("slot_1"));
        for _ in 0..64 {
            assert_eq!(a.roll_below(1000), b.roll_below(1000));
        }
    }

    #[test]
    fn different_slot_namespace_or_version_changes_stream() {
        let samples = |seed, ns, ver, s| {
            let mut rng = DeterministicRng::for_slot(seed, ns, ver, &slot(s));
            (0..8).map(|_| rng.roll_below(u64::MAX)).collect::<Vec<_>>()
        };
        let base = samples(42, "combat", "rules_v1", "slot_1");
        assert_ne!(base, samples(43, "combat", "rules_v1", "slot_1"));
        assert_ne!(base, samples(42, "loot", "rules_v1", "slot_1"));
        assert_ne!(base, samples(42, "combat", "rules_v2", "slot_1"));
        assert_ne!(base, samples(42, "combat", "rules_v1", "slot_2"));
    }

    #[test]
    fn chance_bounds_are_exact() {
        let mut rng = DeterministicRng::for_slot(7, "combat", "v1", &slot("slot_1"));
        for _ in 0..100 {
            assert!(!rng.roll_chance_bp(0));
            assert!(rng.roll_chance_bp(10_000));
        }
    }

    #[test]
    fn rolls_stay_in_range_and_cover_them() {
        let mut rng = DeterministicRng::for_slot(1, "x", "v1", &slot("slot_1"));
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..2000 {
            let r = rng.roll_below(10);
            assert!(r < 10);
            seen.insert(r);
        }
        assert_eq!(seen.len(), 10);
        assert_eq!(rng.roll_below(0), 0);
    }
}
