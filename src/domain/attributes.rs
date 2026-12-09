//! Bốn thuộc tính gốc kiểu MU Online: Sức mạnh · Nhanh nhẹn · Thể chất · Năng lượng.
//!
//! Người chơi cộng điểm vào 4 thuộc tính này (5 điểm mỗi cấp, thêm điểm từ kỳ duyên),
//! rồi mọi chỉ số dẫn xuất (`max_hp`, `max_qi`, `max_stamina`, `attack`, `defense`,
//! `accuracy`, `evasion`) được **tính lại từ đầu**. Không bao giờ cộng dồn `+=` vào chỉ
//! số dẫn xuất, vì như thế rewind/khôi phục bản lưu sẽ trôi số.
//!
//! Công thức là hợp đồng cứng với người dùng — không được "cải tiến":
//!
//! ```text
//! max_hp      = 20 + VIT×3/2 + cấp×2
//! max_qi      =  5 + ENE×4/5 + cấp
//! max_stamina = 10 + VIT     + cấp
//! attack      = (STR + ENE) / 3
//! defense     = VIT/4 + AGI/6
//! accuracy    = AGI×3/2 + cấp×5
//! evasion     = AGI×3/5
//! qi_cost(kỹ năng) = qi_cost_gốc × 200 / (200 + ENE)
//! ```
//!
//! Thuần số học, không I/O.

use crate::domain::character::CharacterStats;

/// Giá trị khởi điểm của mỗi thuộc tính.
pub const BASE_ATTRIBUTE: u64 = 10;
/// Điểm thuộc tính nhận mỗi lần lên cấp.
pub const POINTS_PER_LEVEL: u64 = 5;
/// Điểm thuộc tính khởi điểm người chơi có thể tiêu ngay.
pub const STARTING_POINTS: u64 = 5;
/// Trần kỹ thuật của `u64` an toàn khi đổ vào SQLite (`i64`).
const MAX_SAFE: u64 = i64::MAX as u64;

/// Bốn thuộc tính gốc mà người chơi cộng điểm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AttributeKind {
    Strength,
    Agility,
    Vitality,
    Energy,
}

impl AttributeKind {
    pub const ALL: [AttributeKind; 4] = [
        AttributeKind::Strength,
        AttributeKind::Agility,
        AttributeKind::Vitality,
        AttributeKind::Energy,
    ];

    /// Khoá ổn định dùng trong JSON, SQL và tên tham số của AI.
    pub fn as_str(self) -> &'static str {
        match self {
            AttributeKind::Strength => "strength",
            AttributeKind::Agility => "agility",
            AttributeKind::Vitality => "vitality",
            AttributeKind::Energy => "energy",
        }
    }

    /// Nhãn tiếng Việt hiển thị trên bảng trạng thái.
    pub fn label_vi(self) -> &'static str {
        match self {
            AttributeKind::Strength => "Sức mạnh",
            AttributeKind::Agility => "Nhanh nhẹn",
            AttributeKind::Vitality => "Thể chất",
            AttributeKind::Energy => "Năng lượng",
        }
    }

    /// Hiệu ứng mô tả cho AI hiểu cộng điểm này ảnh hưởng gì.
    pub fn effect_hint_vi(self) -> &'static str {
        match self {
            AttributeKind::Strength => "tăng công kích cận chiến, luyện thể",
            AttributeKind::Agility => "tăng chính xác và né tránh",
            AttributeKind::Vitality => "tăng sinh lực và thể lực",
            AttributeKind::Energy => "tăng linh khí và giảm tiêu hao khi điều khiển phi kiếm",
        }
    }

    pub fn parse(value: &str) -> Option<AttributeKind> {
        Self::ALL.into_iter().find(|k| k.as_str() == value)
    }

    pub fn read(self, attributes: &Attributes) -> u64 {
        match self {
            AttributeKind::Strength => attributes.strength,
            AttributeKind::Agility => attributes.agility,
            AttributeKind::Vitality => attributes.vitality,
            AttributeKind::Energy => attributes.energy,
        }
    }

    pub fn write(self, attributes: &mut Attributes, value: u64) {
        match self {
            AttributeKind::Strength => attributes.strength = value,
            AttributeKind::Agility => attributes.agility = value,
            AttributeKind::Vitality => attributes.vitality = value,
            AttributeKind::Energy => attributes.energy = value,
        }
    }
}

/// Bộ bốn thuộc tính gốc của một nhân vật.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attributes {
    pub strength: u64,
    pub agility: u64,
    pub vitality: u64,
    pub energy: u64,
}

impl Default for Attributes {
    fn default() -> Self {
        Self {
            strength: BASE_ATTRIBUTE,
            agility: BASE_ATTRIBUTE,
            vitality: BASE_ATTRIBUTE,
            energy: BASE_ATTRIBUTE,
        }
    }
}

impl Attributes {
    pub fn new(strength: u64, agility: u64, vitality: u64, energy: u64) -> Self {
        Self {
            strength,
            agility,
            vitality,
            energy,
        }
    }

    /// Tổng 4 thuộc tính — dùng để kiểm tra bất biến "không mất điểm".
    pub fn total(self) -> u64 {
        self.strength
            .saturating_add(self.agility)
            .saturating_add(self.vitality)
            .saturating_add(self.energy)
    }

    pub fn get(self, kind: AttributeKind) -> u64 {
        kind.read(&self)
    }

    /// Cộng điểm vào một thuộc tính; trả về `false` nếu chạm trần an toàn.
    pub fn add(&mut self, kind: AttributeKind, amount: u64) -> bool {
        let next = kind.read(self).saturating_add(amount);
        if next > MAX_SAFE {
            return false;
        }
        kind.write(self, next);
        true
    }
}

/// Chỉ số dẫn xuất, luôn được tính lại từ `(attributes, level)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DerivedStats {
    pub max_hp: u64,
    pub max_qi: u64,
    pub max_stamina: u64,
    pub attack: u64,
    pub defense: u64,
    pub accuracy: u64,
    pub evasion: u64,
}

/// Tính toàn bộ chỉ số dẫn xuất. **Hàm thuần** — gọi lại bao nhiêu lần cũng ra một kết quả.
pub fn derive(attributes: Attributes, level: u32) -> DerivedStats {
    let level = u64::from(level.max(1));
    let strength = attributes.strength;
    let agility = attributes.agility;
    let vitality = attributes.vitality;
    let energy = attributes.energy;

    let max_hp = 20u64
        .saturating_add(vitality.saturating_mul(3) / 2)
        .saturating_add(level.saturating_mul(2));
    let max_qi = 5u64
        .saturating_add(energy.saturating_mul(4) / 5)
        .saturating_add(level);
    let max_stamina = 10u64.saturating_add(vitality).saturating_add(level);
    let attack = strength.saturating_add(energy) / 3;
    let defense = vitality / 4 + agility / 6;
    let accuracy = agility.saturating_mul(3) / 2 + level.saturating_mul(5);
    let evasion = agility.saturating_mul(3) / 5;

    DerivedStats {
        max_hp,
        max_qi,
        max_stamina,
        attack,
        defense,
        accuracy,
        evasion,
    }
}

/// Tiêu hao linh khí thực tế của một kỹ năng sau khi trừ hiệu quả Năng lượng.
///
/// `chi phí gốc × 200 / (200 + ENE)` — Năng lượng càng cao thì giữ phi kiếm càng lâu.
/// Luôn trả về ít nhất `1` để kỹ năng không bao giờ miễn phí hoàn toàn.
pub fn effective_qi_cost(base_cost: u64, energy: u64) -> u64 {
    let denominator = 200u64.saturating_add(energy);
    let cost = base_cost.saturating_mul(200) / denominator.max(1);
    cost.max(1)
}

/// Ghi đè các chỉ số dẫn xuất trong `stats` bằng giá trị vừa tính lại từ thuộc tính.
///
/// Chỉ chạm vào 7 chỉ số dẫn xuất; `hp/qi/stamina` hiện tại và `cultivation_progress`
/// được giữ nguyên, sau đó kẹp lại theo trần mới.
pub fn refresh_derived(stats: &mut CharacterStats, level: u32) {
    let attributes = Attributes::new(stats.strength, stats.agility, stats.vitality, stats.energy);
    let derived = derive(attributes, level);
    stats.max_hp = derived.max_hp;
    stats.max_qi = derived.max_qi;
    stats.max_stamina = derived.max_stamina;
    stats.attack = derived.attack;
    stats.defense = derived.defense;
    stats.accuracy = derived.accuracy;
    stats.evasion = derived.evasion;
    stats.hp = stats.hp.min(stats.max_hp);
    stats.qi = stats.qi.min(stats.max_qi);
    stats.stamina = stats.stamina.min(stats.max_stamina);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_attributes_produce_the_documented_level_one_block() {
        let derived = derive(Attributes::default(), 1);
        assert_eq!(derived.max_hp, 20 + 15 + 2);
        assert_eq!(derived.max_qi, 5 + 8 + 1);
        assert_eq!(derived.max_stamina, 10 + 10 + 1);
        assert_eq!(derived.attack, 6);
        assert_eq!(derived.defense, 2 + 1);
        assert_eq!(derived.accuracy, 15 + 5);
        assert_eq!(derived.evasion, 6);
    }

    #[test]
    fn derive_is_idempotent() {
        let attributes = Attributes::new(37, 21, 44, 19);
        assert_eq!(derive(attributes, 173), derive(attributes, 173));
    }

    #[test]
    fn strength_only_moves_attack() {
        let base = derive(Attributes::default(), 10);
        let strong = derive(Attributes::new(310, 10, 10, 10), 10);
        assert!(strong.attack > base.attack);
        assert_eq!(strong.max_hp, base.max_hp);
        assert_eq!(strong.evasion, base.evasion);
    }

    #[test]
    fn energy_lowers_qi_cost_and_raises_max_qi() {
        let low = derive(Attributes::new(10, 10, 10, 10), 10);
        let high = derive(Attributes::new(10, 10, 10, 1_000), 10);
        assert!(high.max_qi > low.max_qi);
        assert!(effective_qi_cost(100, 1_000) < effective_qi_cost(100, 10));
        assert_eq!(effective_qi_cost(0, 1_000), 1);
    }

    #[test]
    fn refresh_derived_clamps_current_pools_but_keeps_progress() {
        let mut stats = CharacterStats {
            hp: 500,
            max_hp: 500,
            qi: 300,
            max_qi: 300,
            stamina: 400,
            max_stamina: 400,
            attack: 999,
            defense: 999,
            accuracy: 999,
            evasion: 999,
            cultivation_progress: 42,
            strength: 10,
            agility: 10,
            vitality: 10,
            energy: 10,
            unspent_points: 0,
        };
        refresh_derived(&mut stats, 1);
        assert_eq!(stats.hp, stats.max_hp);
        assert_eq!(stats.qi, stats.max_qi);
        assert_eq!(stats.stamina, stats.max_stamina);
        assert_eq!(stats.cultivation_progress, 42);
        assert_eq!(stats.attack, 6);
    }

    #[test]
    fn attribute_kind_round_trips_through_its_key() {
        for kind in AttributeKind::ALL {
            assert_eq!(AttributeKind::parse(kind.as_str()), Some(kind));
            assert!(!kind.label_vi().is_empty());
            assert!(!kind.effect_hint_vi().is_empty());
        }
        assert_eq!(AttributeKind::parse("unknown"), None);
    }

    #[test]
    fn attributes_total_tracks_points_spent() {
        let mut attributes = Attributes::default();
        let before = attributes.total();
        assert!(attributes.add(AttributeKind::Strength, POINTS_PER_LEVEL));
        assert_eq!(attributes.total(), before + POINTS_PER_LEVEL);
        assert_eq!(attributes.strength, BASE_ATTRIBUTE + POINTS_PER_LEVEL);
    }
}
