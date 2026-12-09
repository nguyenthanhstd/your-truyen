//! T68 — mở rộng lối chơi ngoài M1: tu luyện theo thời gian, đột phá, quan hệ NPC.
use std::collections::BTreeMap;

/// Số mili giây tối đa một lần `cultivate` được tính (một ngày truyện).
pub const MAX_CULTIVATE_DURATION_MS: i64 = 86_400_000;

/// Một phút truyện quy đổi sang mili giây — mẫu số của tốc độ khí.
pub const MS_PER_MINUTE: i64 = 60_000;

/// Mức cộng thêm vào tỉ lệ đột phá cho mỗi lần thất bại trước đó (basis points).
pub const FAILED_BREAKTHROUGH_BONUS_BP: u32 = 500;

/// Trần tỉ lệ đột phá, kể cả khi đã cộng dồn thất bại (basis points).
pub const MAX_BREAKTHROUGH_CHANCE_BP: u32 = 9_500;

/// Toàn bộ thang basis points dùng cho roll đột phá.
pub const BREAKTHROUGH_ROLL_SPACE_BP: u32 = 10_000;

/// Cảnh giới tu luyện, xếp theo thứ tự tăng dần.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum RealmStage {
    LuyenKhi,
    TrucCo,
    KimDan,
    NguyenAnh,
    HoaThan,
    LuyenHu,
    DaiThua,
    DoKiep,
}

impl RealmStage {
    /// Toàn bộ cảnh giới theo thứ tự từ thấp tới cao.
    pub const ALL: [Self; 8] = [
        Self::LuyenKhi,
        Self::TrucCo,
        Self::KimDan,
        Self::NguyenAnh,
        Self::HoaThan,
        Self::LuyenHu,
        Self::DaiThua,
        Self::DoKiep,
    ];

    /// Mã ổn định dùng cho DB/log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LuyenKhi => "luyen_khi",
            Self::TrucCo => "truc_co",
            Self::KimDan => "kim_dan",
            Self::NguyenAnh => "nguyen_anh",
            Self::HoaThan => "hoa_than",
            Self::LuyenHu => "luyen_hu",
            Self::DaiThua => "dai_thua",
            Self::DoKiep => "do_kiep",
        }
    }

    /// Đọc lại cảnh giới từ mã ổn định.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "luyen_khi" => Some(Self::LuyenKhi),
            "truc_co" => Some(Self::TrucCo),
            "kim_dan" => Some(Self::KimDan),
            "nguyen_anh" => Some(Self::NguyenAnh),
            "hoa_than" => Some(Self::HoaThan),
            "luyen_hu" => Some(Self::LuyenHu),
            "dai_thua" => Some(Self::DaiThua),
            "do_kiep" => Some(Self::DoKiep),
            _ => None,
        }
    }

    /// Cảnh giới kế tiếp; `None` khi đã ở đỉnh `DoKiep`.
    pub fn next(self) -> Option<Self> {
        match self {
            Self::LuyenKhi => Some(Self::TrucCo),
            Self::TrucCo => Some(Self::KimDan),
            Self::KimDan => Some(Self::NguyenAnh),
            Self::NguyenAnh => Some(Self::HoaThan),
            Self::HoaThan => Some(Self::LuyenHu),
            Self::LuyenHu => Some(Self::DaiThua),
            Self::DaiThua => Some(Self::DoKiep),
            Self::DoKiep => None,
        }
    }

    /// Lượng khí cần tích để được phép đột phá khỏi cảnh giới này.
    pub fn qi_required(self) -> i64 {
        match self {
            Self::LuyenKhi => 100,
            Self::TrucCo => 600,
            Self::KimDan => 3_000,
            Self::NguyenAnh => 12_000,
            Self::HoaThan => 50_000,
            Self::LuyenHu => 200_000,
            Self::DaiThua => 800_000,
            Self::DoKiep => 3_000_000,
        }
    }

    /// Tỉ lệ đột phá gốc khi chưa từng thất bại (basis points).
    pub fn breakthrough_chance_bp(self) -> u32 {
        match self {
            Self::LuyenKhi => 9_000,
            Self::TrucCo => 8_000,
            Self::KimDan => 7_000,
            Self::NguyenAnh => 6_000,
            Self::HoaThan => 5_000,
            Self::LuyenHu => 4_000,
            Self::DaiThua => 3_000,
            Self::DoKiep => 2_000,
        }
    }
}

/// Tiến độ tu luyện hiện tại của nhân vật.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CultivationProgress {
    pub realm: RealmStage,
    pub qi: i64,
    pub failed_breakthroughs: u32,
}

impl Default for CultivationProgress {
    fn default() -> Self {
        Self::new()
    }
}

impl CultivationProgress {
    /// Bắt đầu ở `LuyenKhi` với 0 khí và chưa thất bại lần nào.
    pub fn new() -> Self {
        Self {
            realm: RealmStage::LuyenKhi,
            qi: 0,
            failed_breakthroughs: 0,
        }
    }

    /// Tích khí theo thời gian tu luyện, trả về lượng khí nhận được.
    ///
    /// `duration_ms` được kẹp vào `0..=MAX_CULTIVATE_DURATION_MS`; phần lẻ dưới
    /// một phút bị bỏ (không làm tròn lên) để kết quả tất định.
    pub fn cultivate(&mut self, duration_ms: i64, rate_qi_per_minute: i64) -> i64 {
        let clamped = duration_ms.clamp(0, MAX_CULTIVATE_DURATION_MS);
        let minutes = clamped / MS_PER_MINUTE;
        let gained = minutes.saturating_mul(rate_qi_per_minute);
        self.qi = self.qi.saturating_add(gained);
        gained
    }

    /// Đã đủ khí để thử đột phá chưa.
    pub fn can_breakthrough(&self) -> bool {
        self.qi >= self.realm.qi_required()
    }

    /// Tỉ lệ đột phá thực tế, đã cộng dồn thất bại và kẹp trần.
    pub fn effective_chance_bp(&self) -> u32 {
        let bonus = FAILED_BREAKTHROUGH_BONUS_BP.saturating_mul(self.failed_breakthroughs);
        self.realm
            .breakthrough_chance_bp()
            .saturating_add(bonus)
            .min(MAX_BREAKTHROUGH_CHANCE_BP)
    }

    /// Thử đột phá với một roll trong `0..BREAKTHROUGH_ROLL_SPACE_BP`.
    ///
    /// Thành công khi `roll_bp < effective_chance_bp()`. Ở `DoKiep` không còn
    /// cảnh giới kế tiếp nên luôn `Blocked` dù đủ khí.
    pub fn breakthrough(&mut self, roll_bp: u32) -> BreakthroughOutcome {
        if !self.can_breakthrough() {
            return BreakthroughOutcome::Blocked;
        }
        let Some(next_realm) = self.realm.next() else {
            return BreakthroughOutcome::Blocked;
        };

        if roll_bp < self.effective_chance_bp() {
            let from = self.realm;
            self.qi -= from.qi_required();
            self.failed_breakthroughs = 0;
            self.realm = next_realm;
            BreakthroughOutcome::Success {
                from,
                to: next_realm,
            }
        } else {
            let before = self.qi;
            self.qi = self.qi * 3 / 4;
            let qi_penalty = before - self.qi;
            self.failed_breakthroughs = self.failed_breakthroughs.saturating_add(1);
            BreakthroughOutcome::Failed {
                stage: self.realm,
                qi_penalty,
            }
        }
    }
}

/// Kết quả một lần thử đột phá.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakthroughOutcome {
    /// Tăng cảnh giới, giữ lại phần khí dư.
    Success { from: RealmStage, to: RealmStage },
    /// Mất 25% khí và tăng bộ đếm thất bại.
    Failed { stage: RealmStage, qi_penalty: i64 },
    /// Chưa đủ khí, hoặc đã ở cảnh giới cuối.
    Blocked,
}

/// Thay đổi quan hệ với một NPC trong một lượt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationDelta {
    pub npc_id: String,
    pub trust: i32,
    pub fear: i32,
}

/// Trần/sàn điểm quan hệ.
pub const RELATION_MIN: i32 = -100;
/// Trần/sàn điểm quan hệ.
pub const RELATION_MAX: i32 = 100;

/// Cộng dồn thay đổi quan hệ vào bảng điểm nền rồi kẹp về `-100..=100`.
///
/// Không có delta nào cho một `npc_id` thì giữ nguyên giá trị nền.
pub fn apply_relation_deltas(
    base: &BTreeMap<String, i32>,
    deltas: &[RelationDelta],
) -> BTreeMap<String, i32> {
    let mut result = base.clone();
    for delta in deltas {
        let entry = result.entry(delta.npc_id.clone()).or_insert(0);
        let combined = entry.saturating_add(delta.trust).saturating_sub(delta.fear);
        *entry = combined.clamp(RELATION_MIN, RELATION_MAX);
    }
    result
}

/// Nhãn thiện cảm suy ra từ điểm tin cậy.
pub fn relation_tier(trust: i32) -> &'static str {
    if trust <= -60 {
        "thù địch"
    } else if trust <= -20 {
        "lạnh nhạt"
    } else if trust < 40 {
        "quen biết"
    } else if trust < 80 {
        "tin cậy"
    } else {
        "tri kỷ"
    }
}

/// Câu tóm tắt tiếng Việt về tiến độ tu luyện.
pub fn summarize_progress(p: &CultivationProgress) -> String {
    format!(
        "Cảnh giới {} — {} / {} khí (đột phá thất bại: {})",
        p.realm.as_str(),
        p.qi,
        p.realm.qi_required(),
        p.failed_breakthroughs
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress_at(realm: RealmStage, qi: i64, failed: u32) -> CultivationProgress {
        CultivationProgress {
            realm,
            qi,
            failed_breakthroughs: failed,
        }
    }

    #[test]
    fn expanded_gameplay_realm_stage_roundtrip_and_next() {
        assert_eq!(RealmStage::ALL.len(), 8);
        for (index, stage) in RealmStage::ALL.iter().enumerate() {
            assert_eq!(RealmStage::parse(stage.as_str()), Some(*stage));
            assert_eq!(stage.next(), RealmStage::ALL.get(index + 1).copied());
        }
        assert_eq!(RealmStage::DoKiep.next(), None);
    }

    #[test]
    fn expanded_gameplay_cultivate_clamps_duration() {
        let mut p = CultivationProgress::new();

        assert_eq!(p.cultivate(-5_000, 10), 0);
        assert_eq!(p.qi, 0);

        assert_eq!(p.cultivate(MS_PER_MINUTE * 3, 10), 30);
        assert_eq!(p.qi, 30);

        // Kẹp trần: một ngày truyện = 1440 phút.
        let mut capped = CultivationProgress::new();
        let expected = MAX_CULTIVATE_DURATION_MS / MS_PER_MINUTE * 10;
        assert_eq!(capped.cultivate(i64::MAX, 10), expected);
        assert_eq!(capped.qi, expected);

        // Phần lẻ dưới một phút bị bỏ.
        let mut partial = CultivationProgress::new();
        assert_eq!(partial.cultivate(MS_PER_MINUTE - 1, 100), 0);
    }

    #[test]
    fn expanded_gameplay_can_breakthrough_threshold() {
        let required = RealmStage::LuyenKhi.qi_required();

        assert!(!progress_at(RealmStage::LuyenKhi, required - 1, 0).can_breakthrough());
        assert!(progress_at(RealmStage::LuyenKhi, required, 0).can_breakthrough());
        assert!(progress_at(RealmStage::LuyenKhi, required + 1, 0).can_breakthrough());
    }

    #[test]
    fn expanded_gameplay_breakthrough_success_advances_realm_and_keeps_surplus_qi() {
        let required = RealmStage::LuyenKhi.qi_required();
        let mut p = progress_at(RealmStage::LuyenKhi, required + 42, 2);

        let outcome = p.breakthrough(0);

        assert_eq!(
            outcome,
            BreakthroughOutcome::Success {
                from: RealmStage::LuyenKhi,
                to: RealmStage::TrucCo,
            }
        );
        assert_eq!(p.realm, RealmStage::TrucCo);
        assert_eq!(p.qi, 42);
        assert_eq!(p.failed_breakthroughs, 0);
    }

    #[test]
    fn expanded_gameplay_breakthrough_failure_penalises_quarter_and_counts() {
        let required = RealmStage::LuyenKhi.qi_required();
        let mut p = progress_at(RealmStage::LuyenKhi, required, 0);
        // 9000 bp gốc ⇒ roll 9999 chắc chắn thất bại.
        let outcome = p.breakthrough(BREAKTHROUGH_ROLL_SPACE_BP - 1);

        assert_eq!(
            outcome,
            BreakthroughOutcome::Failed {
                stage: RealmStage::LuyenKhi,
                qi_penalty: required / 4,
            }
        );
        assert_eq!(p.qi, required * 3 / 4);
        assert_eq!(p.failed_breakthroughs, 1);
        assert_eq!(p.realm, RealmStage::LuyenKhi);
    }

    #[test]
    fn expanded_gameplay_breakthrough_blocked_without_qi() {
        let mut p = progress_at(
            RealmStage::LuyenKhi,
            RealmStage::LuyenKhi.qi_required() - 1,
            0,
        );
        assert_eq!(p.breakthrough(0), BreakthroughOutcome::Blocked);
        assert_eq!(p.qi, RealmStage::LuyenKhi.qi_required() - 1);
        assert_eq!(p.failed_breakthroughs, 0);
    }

    #[test]
    fn expanded_gameplay_dokiep_is_terminal() {
        let required = RealmStage::DoKiep.qi_required();
        let mut p = progress_at(RealmStage::DoKiep, required * 2, 0);

        assert!(p.can_breakthrough());
        assert_eq!(p.breakthrough(0), BreakthroughOutcome::Blocked);
        assert_eq!(p.realm, RealmStage::DoKiep);
        assert_eq!(p.qi, required * 2);
    }

    #[test]
    fn expanded_gameplay_effective_chance_caps_at_max() {
        for stage in RealmStage::ALL {
            assert_eq!(
                progress_at(stage, 0, 0).effective_chance_bp(),
                stage.breakthrough_chance_bp()
            );
            assert_eq!(
                progress_at(stage, 0, 1).effective_chance_bp(),
                stage.breakthrough_chance_bp() + FAILED_BREAKTHROUGH_BONUS_BP
            );
            assert_eq!(
                progress_at(stage, 0, u32::MAX).effective_chance_bp(),
                MAX_BREAKTHROUGH_CHANCE_BP
            );
        }
    }

    #[test]
    fn expanded_gameplay_relation_deltas_clamp_both_ends() {
        let mut base = BTreeMap::new();
        base.insert("npc_a".to_string(), 95);
        base.insert("npc_b".to_string(), -95);

        let result = apply_relation_deltas(
            &base,
            &[
                RelationDelta {
                    npc_id: "npc_a".to_string(),
                    trust: 50,
                    fear: 0,
                },
                RelationDelta {
                    npc_id: "npc_b".to_string(),
                    trust: -50,
                    fear: 0,
                },
                RelationDelta {
                    npc_id: "npc_c".to_string(),
                    trust: 10,
                    fear: 3,
                },
            ],
        );

        assert_eq!(result.get("npc_a").copied(), Some(RELATION_MAX));
        assert_eq!(result.get("npc_b").copied(), Some(RELATION_MIN));
        assert_eq!(result.get("npc_c").copied(), Some(7));
        // Bảng nền không bị sửa tại chỗ.
        assert_eq!(base.get("npc_a").copied(), Some(95));
    }

    #[test]
    fn expanded_gameplay_relation_tier_boundaries() {
        assert_eq!(relation_tier(-100), "thù địch");
        assert_eq!(relation_tier(-60), "thù địch");
        assert_eq!(relation_tier(-59), "lạnh nhạt");
        assert_eq!(relation_tier(-20), "lạnh nhạt");
        assert_eq!(relation_tier(-19), "quen biết");
        assert_eq!(relation_tier(39), "quen biết");
        assert_eq!(relation_tier(40), "tin cậy");
        assert_eq!(relation_tier(79), "tin cậy");
        assert_eq!(relation_tier(80), "tri kỷ");
        assert_eq!(relation_tier(100), "tri kỷ");
    }

    #[test]
    fn expanded_gameplay_summarize_progress_mentions_realm_and_qi() {
        let p = progress_at(RealmStage::KimDan, 1_234, 2);
        let summary = summarize_progress(&p);

        assert!(summary.contains(RealmStage::KimDan.as_str()));
        assert!(summary.contains("1234"));
        assert!(summary.contains(&RealmStage::KimDan.qi_required().to_string()));
    }
}
