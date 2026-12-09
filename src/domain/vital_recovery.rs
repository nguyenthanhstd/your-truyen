//! Hồi phục sinh lực / linh khí / thể lực theo **thời gian truyện** (NHAT-KY 169).
//!
//! Trước module này, ba bể sinh mệnh chỉ biết **giảm**: không resolver nào, không atom
//! nào và không đường nào cộng lại. Người chơi bị thương một lần là mất máu vĩnh viễn,
//! nên sau vài lượt nhân vật kẹt ở sàn và mọi kế hoạch đều hỏng — đó là lỗi F30 (kẹt
//! 1 máu) và F6 (không hồi phục).
//!
//! Module này là **nguồn duy nhất** quyết định hồi bao nhiêu. Nó tính từ thời gian
//! truyện trôi qua, nên lời kể của AI không thể tự ban máu: model vẫn chỉ đề xuất
//! (bị cắt trần 60%/lượt ở [`crate::domain::narrative_effect_resolver`]), còn hồi phục
//! là chuyện của đồng hồ.
//!
//! Bất biến:
//! - Hàm thuần, 0 I/O, 0 RNG, 0 GUI.
//! - Không bao giờ hồi quá `max_*` của bể.
//! - Bể đã đầy ⇒ hồi 0 (để nơi gọi không sinh ra atom rỗng).
//! - Bể còn thiếu và có thời gian trôi qua ⇒ hồi **ít nhất 1 điểm**, để người chơi
//!   không bao giờ kẹt vĩnh viễn ở sàn 0 máu.
//! - Nhân vật `Dead` không hồi gì: chết là chết, khôi phục bằng bản lưu.

use crate::domain::character::{ActualLifeState, CharacterStats};

/// Thời gian truyện để hồi đầy sinh lực từ 0 lên `max_hp`.
pub const FULL_HP_MS: u64 = 8 * 60 * 60 * 1_000;

/// Thời gian truyện để hồi đầy linh khí từ 0 lên `max_qi`.
///
/// Nhanh hơn máu vì linh khí là thứ thiền định bù lại được, còn vết thương thì phải lành.
pub const FULL_QI_MS: u64 = 4 * 60 * 60 * 1_000;

/// Thời gian truyện để hồi đầy thể lực từ 0 lên `max_stamina`.
pub const FULL_STAMINA_MS: u64 = 2 * 60 * 60 * 1_000;

/// Nhân vật bất tỉnh nằm yên nên hồi nhanh gấp đôi — cũng là đường thoát khỏi cơn bất tỉnh.
pub const UNCONSCIOUS_SPEEDUP: u64 = 2;

/// Phần trăm `max_hp` tối thiểu để tỉnh lại sau cơn bất tỉnh.
///
/// Không tỉnh ngay khi vừa có 1–2 máu: nếu vậy người chơi sẽ "sống dậy rồi gục lại" mỗi
/// lượt và không làm được gì. 25% đủ để đứng lên, đồng thời vẫn thoát được trạng thái
/// trong vài lượt nghỉ (xem `settling_stays_unconscious_until_hp_is_high_enough`).
pub const WAKE_HP_PERCENT: u64 = 25;

/// Lượng hồi của một lượt cho cả ba bể. `0` nghĩa là bể đó không đổi.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RecoveryGain {
    pub hp: u64,
    pub qi: u64,
    pub stamina: u64,
}

impl RecoveryGain {
    /// `true` khi không bể nào hồi — nơi gọi bỏ qua, không sinh atom.
    pub const fn is_empty(&self) -> bool {
        self.hp == 0 && self.qi == 0 && self.stamina == 0
    }
}

/// Hồi của **một** bể trong `elapsed_ms`.
///
/// `u128` ở phép nhân để `max * elapsed` không tràn: kẻ thù thiên đạo có thể lên cấp
/// hàng chục nghìn nên `max_hp` cũng lớn theo.
fn pool_gain(current: u64, max: u64, elapsed_ms: u64, full_ms: u64) -> u64 {
    if current >= max || elapsed_ms == 0 || full_ms == 0 {
        return 0;
    }
    let missing = max - current;
    let scaled = (max as u128 * elapsed_ms as u128 / full_ms as u128) as u64;
    scaled.max(1).min(missing)
}

/// Tính lượng hồi cho một lượt dài `elapsed_ms` (thời gian truyện, không phải thời gian thật).
pub fn recover(stats: &CharacterStats, life: ActualLifeState, elapsed_ms: u64) -> RecoveryGain {
    if life.is_dead() {
        return RecoveryGain::default();
    }
    let speed = if life == ActualLifeState::Unconscious {
        UNCONSCIOUS_SPEEDUP
    } else {
        1
    };
    let elapsed = elapsed_ms.saturating_mul(speed);
    RecoveryGain {
        hp: pool_gain(stats.hp, stats.max_hp, elapsed, FULL_HP_MS),
        qi: pool_gain(stats.qi, stats.max_qi, elapsed, FULL_QI_MS),
        stamina: pool_gain(stats.stamina, stats.max_stamina, elapsed, FULL_STAMINA_MS),
    }
}

/// `true` khi máu đã cạn ⇒ phải chuyển sang bất tỉnh.
///
/// Tách khỏi [`recover`] để nơi gọi quyết định **sau** khi áp hồi phục: hồi xong mà vẫn
/// 0 máu thì mới gục.
pub const fn collapses(stats: &CharacterStats) -> bool {
    stats.hp == 0
}

/// Kết quả một lần "chốt thời gian": hồi được bao nhiêu và trạng thái sinh mệnh sau đó.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VitalSettle {
    pub gain: RecoveryGain,
    pub next_life: ActualLifeState,
}

impl VitalSettle {
    /// `true` khi không có gì để ghi — nơi gọi bỏ qua, không sinh atom.
    pub const fn is_empty(&self) -> bool {
        self.gain.is_empty()
    }
}

/// Chốt sổ một khoảng thời gian truyện: hết máu thì gục, nằm nghỉ thì hồi, hồi được máu
/// thì tỉnh.
///
/// Đầu vào là chỉ số **sau khi patch của lượt đã áp** — nhờ vậy cú đánh làm máu về 0 được
/// xử lý ngay trong cùng lượt chứ không phải chờ lượt sau.
///
/// Quy tắc:
/// - `Dead` là chấm hết: không hồi, không tỉnh (khôi phục bằng bản lưu).
/// - Máu về 0 khi đang `Alive` ⇒ gục (`Unconscious`) **trước**, rồi mới hồi — nằm yên nên
///   hưởng tốc độ gấp đôi của [`UNCONSCIOUS_SPEEDUP`].
/// - Hồi xong mà có máu trở lại ⇒ tỉnh (`Alive`).
pub fn settle(stats: &CharacterStats, life: ActualLifeState, elapsed_ms: u64) -> VitalSettle {
    if life.is_dead() {
        return VitalSettle {
            gain: RecoveryGain::default(),
            next_life: ActualLifeState::Dead,
        };
    }
    let effective_life = if collapses(stats) {
        ActualLifeState::Unconscious
    } else {
        life
    };
    let gain = recover(stats, effective_life, elapsed_ms);
    // Áp thử để biết sau khi hồi còn 0 máu hay không; trần `max_*` được tôn trọng như writer.
    let hp_after = stats.hp.saturating_add(gain.hp).min(stats.max_hp);
    let next_life = if hp_after == 0
        || (effective_life == ActualLifeState::Unconscious
            && hp_after < wake_threshold(stats.max_hp))
    {
        ActualLifeState::Unconscious
    } else {
        ActualLifeState::Alive
    };
    VitalSettle { gain, next_life }
}

/// Ngưỡng máu để tỉnh lại: [`WAKE_HP_PERCENT`] của `max_hp`, tối thiểu 1.
fn wake_threshold(max_hp: u64) -> u64 {
    (max_hp.saturating_mul(WAKE_HP_PERCENT) / 100).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(hp: u64, qi: u64, stamina: u64) -> CharacterStats {
        CharacterStats {
            hp,
            max_hp: 37,
            qi,
            max_qi: 14,
            stamina,
            max_stamina: 21,
            attack: 6,
            defense: 3,
            accuracy: 20,
            evasion: 6,
            cultivation_progress: 0,
            strength: 10,
            agility: 10,
            vitality: 10,
            energy: 10,
            unspent_points: 0,
        }
    }

    #[test]
    fn a_full_pool_recovers_nothing() {
        let gain = recover(&stats(37, 14, 21), ActualLifeState::Alive, 900_000);
        assert!(gain.is_empty(), "bể đầy không được sinh atom: {gain:?}");
    }

    #[test]
    fn zero_elapsed_recovers_nothing() {
        let gain = recover(&stats(10, 5, 5), ActualLifeState::Alive, 0);
        assert!(gain.is_empty(), "không có thời gian trôi qua thì không hồi");
    }

    #[test]
    fn a_dead_character_never_recovers() {
        let gain = recover(&stats(0, 0, 0), ActualLifeState::Dead, 24 * 60 * 60 * 1_000);
        assert!(gain.is_empty(), "chết là chết, không hồi");
    }

    #[test]
    fn a_fifteen_minute_turn_heals_at_least_one_point_per_pool() {
        let gain = recover(&stats(10, 5, 5), ActualLifeState::Alive, 900_000);
        // 15 phút trên nền 8 giờ / 4 giờ / 2 giờ ⇒ 1 / 1 / 2 điểm, luôn ít nhất 1.
        assert_eq!(gain.hp, 1);
        assert_eq!(gain.qi, 1);
        assert_eq!(gain.stamina, 2);
    }

    #[test]
    fn a_long_rest_heals_towards_the_cap_but_never_over_it() {
        // 8 giờ truyện ⇒ hồi đầy sinh lực nhưng không vượt 37.
        let gain = recover(&stats(10, 0, 0), ActualLifeState::Alive, FULL_HP_MS);
        assert_eq!(gain.hp, 27, "chỉ hồi đúng phần còn thiếu");
        assert_eq!(gain.qi, 14);
        assert_eq!(gain.stamina, 21);
    }

    #[test]
    fn unconscious_doubles_the_rate() {
        let awake = recover(
            &stats(10, 5, 5),
            ActualLifeState::Alive,
            4 * 60 * 60 * 1_000,
        );
        let out = recover(
            &stats(10, 5, 5),
            ActualLifeState::Unconscious,
            4 * 60 * 60 * 1_000,
        );
        // Thức: 4 giờ trên 8 giờ để hồi đầy ⇒ 18 máu. Bất tỉnh: 4 giờ × 2 = 8 giờ ⇒ 27.
        assert_eq!(awake.hp, 18);
        assert_eq!(out.hp, 27, "bất tỉnh hồi gấp đôi");
        assert!(
            out.hp > awake.hp && out.qi >= awake.qi && out.stamina >= awake.stamina,
            "bất tỉnh không được hồi chậm hơn: {out:?} vs {awake:?}"
        );
    }

    #[test]
    fn a_zero_max_pool_is_never_touched() {
        let mut s = stats(0, 0, 0);
        s.max_qi = 0;
        let gain = recover(&s, ActualLifeState::Alive, FULL_QI_MS);
        assert_eq!(gain.qi, 0, "bể có max 0 thì không hồi");
    }

    #[test]
    fn huge_pools_do_not_overflow() {
        let mut s = stats(0, 0, 0);
        s.max_hp = 1_000_000;
        s.max_qi = 1_000_000;
        s.max_stamina = 1_000_000;
        let gain = recover(&s, ActualLifeState::Alive, u64::MAX);
        assert_eq!(gain.hp, 1_000_000);
        assert_eq!(gain.qi, 1_000_000);
    }

    #[test]
    fn collapse_is_exactly_zero_hp() {
        assert!(collapses(&stats(0, 5, 5)));
        assert!(!collapses(&stats(1, 5, 5)));
    }

    #[test]
    fn settling_at_zero_hp_collapses_then_heals_faster() {
        let settle = super::settle(&stats(0, 5, 5), ActualLifeState::Alive, 900_000);
        assert_eq!(settle.next_life, ActualLifeState::Unconscious);
        assert_eq!(settle.gain.hp, 2, "nằm yên hồi gấp đôi ⇒ 2 máu");
    }

    #[test]
    fn settling_stays_unconscious_until_hp_is_high_enough() {
        // 2/37 máu vẫn dưới ngưỡng tỉnh (25% của 37 = 9) ⇒ còn bất tỉnh.
        let early = super::settle(&stats(0, 5, 5), ActualLifeState::Unconscious, 900_000);
        assert_eq!(early.next_life, ActualLifeState::Unconscious);
        // Nghỉ một giờ: 0 → 37*2*3600000/28800000 = 9 máu ⇒ đủ ngưỡng, tỉnh dậy.
        let later = super::settle(&stats(0, 5, 5), ActualLifeState::Unconscious, 3_600_000);
        assert_eq!(later.gain.hp, 9);
        assert_eq!(later.next_life, ActualLifeState::Alive);
    }

    #[test]
    fn settling_a_healthy_character_keeps_them_awake() {
        let settle = super::settle(&stats(20, 5, 5), ActualLifeState::Alive, 900_000);
        assert_eq!(settle.next_life, ActualLifeState::Alive);
        assert!(!settle.is_empty());
    }

    #[test]
    fn settling_a_corpse_changes_nothing() {
        let settle = super::settle(&stats(0, 0, 0), ActualLifeState::Dead, 24 * 60 * 60 * 1_000);
        assert_eq!(settle.next_life, ActualLifeState::Dead);
        assert!(settle.is_empty(), "chết là chết");
    }
}
