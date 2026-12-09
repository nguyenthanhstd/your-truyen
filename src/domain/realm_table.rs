//! Bảng cảnh giới tu luyện: **ánh xạ cấp → cảnh giới**, không chia tiểu cảnh giới rời.
//!
//! Một trục tiến hoá duy nhất: `cấp` (= `CultivationStage::stage`). Cấp ánh xạ sang
//! `(cảnh giới, tầng)` theo bảng dưới đây. Luyện Khí là cảnh giới duy nhất có 4 cấp/tầng
//! (10 tầng = cấp 1–40); mọi cảnh giới sau đều 6 cấp/tầng (10 tầng = 60 cấp).
//!
//! Cảnh giới cuối (`Vô Giới Hạn`) không có trần: từ cấp 4121 trở đi mỗi 6 cấp là một
//! tầng mới, tầng 11, 12, … vô hạn — "tu tiên mà, chuyện gì cũng có thể xảy ra".
//!
//! **Kẻ thù thiên đạo** bị khoá cứng ở Luyện Khí: `tầng == cấp` (1:1), không bao giờ
//! lên được Trúc Cơ, nhưng cấp thì vô hạn (Luyện Khí tầng 10 000 vẫn là hợp lệ).
//!
//! Thuần logic, không I/O.

pub struct Realm {
    pub id: &'static str,
    pub name: &'static str,
}

/// Cảnh giới khoá của "kẻ thù thiên đạo" khi bị thiên đạo đánh dấu.
pub const HEAVEN_ENEMY_REALM_INDEX: usize = 0;

/// Số cấp mỗi tầng của Luyện Khí (cấp 1–40 cho 10 tầng).
pub const QI_REFINEMENT_LEVELS_PER_TIER: u32 = 4;
/// Số cấp mỗi tầng của mọi cảnh giới từ Trúc Cơ trở lên.
pub const LEVELS_PER_TIER: u32 = 6;
/// Cấp cao nhất mà Luyện Khí còn ở tầng 10 (cấp 40).
pub const QI_REFINEMENT_MAX_LEVEL: u32 = QI_REFINEMENT_LEVELS_PER_TIER * 10;
/// Mỗi cảnh giới (trừ Luyện Khí) chiếm đúng 10 tầng.
pub const LEVELS_PER_REALM: u32 = LEVELS_PER_TIER * 10;
/// Tầng cao nhất của 68 cảnh giới sau (cấp 4120).
pub const FINITE_MAX_LEVEL: u32 =
    QI_REFINEMENT_MAX_LEVEL + (REALM_COUNT as u32 - 1) * LEVELS_PER_REALM;
/// Số cảnh giới trong bảng.
pub const REALM_COUNT: usize = 69;

/// 69 cảnh giới, theo thứ tự từ thấp tới cao.
pub static REALMS: [Realm; 69] = [
    Realm {
        id: "qi_refinement",
        name: "Luyện Khí",
    },
    Realm {
        id: "foundation_establishment",
        name: "Trúc Cơ",
    },
    Realm {
        id: "core_formation",
        name: "Kết Đan",
    },
    Realm {
        id: "nascent_soul",
        name: "Nguyên Anh",
    },
    Realm {
        id: "spirit_transformation",
        name: "Hóa Thần",
    },
    Realm {
        id: "void_refinement",
        name: "Luyện Hư",
    },
    Realm {
        id: "body_integration",
        name: "Hợp Thể",
    },
    Realm {
        id: "great_ascension",
        name: "Đại Thừa",
    },
    Realm {
        id: "tribulation",
        name: "Độ Kiếp",
    },
    Realm {
        id: "human_immortal",
        name: "Nhân Tiên",
    },
    Realm {
        id: "earth_immortal",
        name: "Địa Tiên",
    },
    Realm {
        id: "heaven_immortal",
        name: "Thiên Tiên",
    },
    Realm {
        id: "true_immortal",
        name: "Chân Tiên",
    },
    Realm {
        id: "mystic_immortal",
        name: "Huyền Tiên",
    },
    Realm {
        id: "golden_immortal",
        name: "Kim Tiên",
    },
    Realm {
        id: "supreme_immortal",
        name: "Thái Ất Kim Tiên",
    },
    Realm {
        id: "grand_immortal",
        name: "Đại La Kim Tiên",
    },
    Realm {
        id: "immortal_lord",
        name: "Tiên Quân",
    },
    Realm {
        id: "immortal_venerable",
        name: "Tiên Tôn",
    },
    Realm {
        id: "immortal_king",
        name: "Tiên Vương",
    },
    Realm {
        id: "quasi_immortal_emperor",
        name: "Chuẩn Tiên Đế",
    },
    Realm {
        id: "immortal_emperor",
        name: "Tiên Đế",
    },
    Realm {
        id: "heavenly_emperor",
        name: "Thiên Đế",
    },
    Realm {
        id: "divine_human",
        name: "Thần Nhân",
    },
    Realm {
        id: "true_god",
        name: "Chân Thần",
    },
    Realm {
        id: "heavenly_god",
        name: "Thiên Thần",
    },
    Realm {
        id: "god_lord",
        name: "Thần Quân",
    },
    Realm {
        id: "god_king",
        name: "Thần Vương",
    },
    Realm {
        id: "god_emperor",
        name: "Thần Hoàng",
    },
    Realm {
        id: "god_venerable",
        name: "Thần Tôn",
    },
    Realm {
        id: "god_sovereign",
        name: "Thần Đế",
    },
    Realm {
        id: "half_sage",
        name: "Bán Thánh",
    },
    Realm {
        id: "sage",
        name: "Thánh Nhân",
    },
    Realm {
        id: "sage_king",
        name: "Thánh Vương",
    },
    Realm {
        id: "great_sage",
        name: "Đại Thánh",
    },
    Realm {
        id: "sage_emperor",
        name: "Thánh Hoàng",
    },
    Realm {
        id: "sage_venerable",
        name: "Thánh Tôn",
    },
    Realm {
        id: "sage_sovereign",
        name: "Thánh Đế",
    },
    Realm {
        id: "supreme_honored",
        name: "Chí Tôn",
    },
    Realm {
        id: "great_supreme_honored",
        name: "Đại Chí Tôn",
    },
    Realm {
        id: "dao_lord",
        name: "Đạo Quân",
    },
    Realm {
        id: "dao_venerable",
        name: "Đạo Tôn",
    },
    Realm {
        id: "dao_master",
        name: "Đạo Chủ",
    },
    Realm {
        id: "dao_ancestor",
        name: "Đạo Tổ",
    },
    Realm {
        id: "supreme_dao_ancestor",
        name: "Chí Tôn Đạo Tổ",
    },
    Realm {
        id: "primordial_chaos",
        name: "Hỗn Nguyên",
    },
    Realm {
        id: "boundless_primordial_chaos",
        name: "Hỗn Nguyên Vô Cực",
    },
    Realm {
        id: "heavenly_dao",
        name: "Thiên Đạo",
    },
    Realm {
        id: "great_dao",
        name: "Đại Đạo",
    },
    Realm {
        id: "sacrificial_dao",
        name: "Tế Đạo",
    },
    Realm {
        id: "beyond_sacrificial_dao",
        name: "Tế Đạo Chi Thượng",
    },
    Realm {
        id: "grand_primordial",
        name: "Hồng Mông",
    },
    Realm {
        id: "primordial_beginning",
        name: "Thái Sơ",
    },
    Realm {
        id: "primordial_ancient",
        name: "Thái Cổ",
    },
    Realm {
        id: "source_origin",
        name: "Bản Nguyên",
    },
    Realm {
        id: "realm_master",
        name: "Giới Chủ",
    },
    Realm {
        id: "universe_master",
        name: "Vũ Trụ Chi Chủ",
    },
    Realm {
        id: "multiverse_master",
        name: "Đa Vũ Trụ Chi Chủ",
    },
    Realm {
        id: "myriad_worlds_sovereign",
        name: "Vạn Giới Chúa Tể",
    },
    Realm {
        id: "epoch_sovereign",
        name: "Kỷ Nguyên Chúa Tể",
    },
    Realm {
        id: "creation_god",
        name: "Sáng Thế Thần",
    },
    Realm {
        id: "eternal",
        name: "Vĩnh Hằng",
    },
    Realm {
        id: "undying",
        name: "Bất Hủ",
    },
    Realm {
        id: "boundless",
        name: "Vô Cực",
    },
    Realm {
        id: "unsurpassed",
        name: "Vô Thượng",
    },
    Realm {
        id: "transcendent",
        name: "Siêu Thoát",
    },
    Realm {
        id: "great_transcendent",
        name: "Đại Siêu Thoát",
    },
    Realm {
        id: "absolute",
        name: "Tuyệt Đối",
    },
    Realm {
        id: "limitless",
        name: "Vô Giới Hạn",
    },
];

/// Cảnh giới tương ứng một cấp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RealmAt {
    pub index: usize,
    pub tier: u32,
}

impl RealmAt {
    pub fn realm(&self) -> &'static Realm {
        &REALMS[self.index]
    }

    pub fn id(&self) -> &'static str {
        self.realm().id
    }

    pub fn name(&self) -> &'static str {
        self.realm().name
    }
}

/// Ánh xạ cấp → cảnh giới + tầng. `heaven_enemy` khoá cảnh giới ở Luyện Khí, `tầng == cấp`.
pub fn realm_at(level: u32, heaven_enemy: bool) -> RealmAt {
    let level = level.max(1);
    if heaven_enemy {
        return RealmAt {
            index: HEAVEN_ENEMY_REALM_INDEX,
            tier: level,
        };
    }
    if level <= QI_REFINEMENT_MAX_LEVEL {
        return RealmAt {
            index: 0,
            tier: (level - 1) / QI_REFINEMENT_LEVELS_PER_TIER + 1,
        };
    }
    let offset = level - QI_REFINEMENT_MAX_LEVEL - 1;
    let index = 1 + (offset / LEVELS_PER_REALM) as usize;
    let within_realm = offset % LEVELS_PER_REALM;
    if index < REALMS.len() {
        return RealmAt {
            index,
            tier: within_realm / LEVELS_PER_TIER + 1,
        };
    }
    // Vượt bảng: cảnh giới cuối mở rộng vô hạn (tầng 11, 12, … không trần).
    let extra = offset - (REALMS.len() as u32 - 1) * LEVELS_PER_REALM;
    RealmAt {
        index: REALMS.len() - 1,
        tier: 11 + extra / LEVELS_PER_TIER,
    }
}

/// Nhãn hiển thị chuẩn: `"<cảnh giới> tầng <n>"`.
pub fn label(level: u32, heaven_enemy: bool) -> String {
    let at = realm_at(level, heaven_enemy);
    format!("{} tầng {}", at.name(), at.tier)
}

/// Tìm cảnh giới theo id ổn định (dùng khi đọc lại bản lưu).
pub fn realm_by_id(id: &str) -> Option<&'static Realm> {
    REALMS.iter().find(|r| r.id == id)
}

/// Vị trí (0-based) của cảnh giới theo id — dùng để so sánh "cảnh giới đủ cao chưa".
pub fn realm_index_of_id(id: &str) -> Option<usize> {
    REALMS.iter().position(|r| r.id == id)
}

/// Nhãn `"{cảnh giới} tầng {tầng}"` suy từ **id cảnh giới đã lưu** + cấp.
///
/// Dùng khi chỉ có atom `CultivationAdvance` trong tay (không kèm cờ `is_heaven_enemy`).
/// Với kẻ thù thiên đạo, id luôn là `qi_refinement` còn cấp vượt 40 — nhận ra đúng ca đó
/// để tầng hiển thị là `stage` (1:1) thay vì suy từ bảng (sẽ ra cảnh giới khác).
#[must_use]
pub fn label_for_realm_id(realm_id: &str, level: u32) -> String {
    let level = level.max(1);
    let name = realm_by_id(realm_id).map_or("Luyện Khí", |r| r.name);
    let tier = if realm_id == REALMS[HEAVEN_ENEMY_REALM_INDEX].id && level > QI_REFINEMENT_MAX_LEVEL
    {
        level
    } else {
        realm_at(level, false).tier
    };
    format!("{name} tầng {tier}")
}

/// Nhóm thế giới (10 tầng thế giới) của một cảnh giới.
pub fn world_tier_name(index: usize) -> &'static str {
    match index {
        0..=4 => "Phàm Nhân giới",
        5..=8 => "Linh giới",
        9..=22 => "Tiên giới",
        23..=30 => "Thần giới",
        31..=39 => "Thánh giới",
        40..=44 => "Đạo giới",
        45..=50 => "Hỗn Độn giới",
        51..=54 => "Hồng Mông giới",
        55..=60 => "Chư Thiên Vạn Giới",
        _ => "Siêu Thoát giới",
    }
}

/// Cảnh giới có phải nhóm cao hơn Phàm Nhân giới (tức đã vượt khỏi trần phàm nhân).
pub fn is_beyond_mortal(index: usize) -> bool {
    index > 4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_has_69_realms_and_ids_are_unique() {
        assert_eq!(REALMS.len(), 69);
        let mut ids: Vec<&str> = REALMS.iter().map(|r| r.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), REALMS.len(), "realm id phải duy nhất");
    }

    #[test]
    fn level_boundaries_map_to_expected_realm_and_tier() {
        let cases = [
            (1, 0, 1),
            (4, 0, 1),
            (5, 0, 2),
            (40, 0, 10),
            (41, 1, 1),
            (100, 1, 10),
            (101, 2, 1),
            (400, 6, 10),
            (401, 7, 1),
            (460, 7, 10),
            (4120, 68, 10),
        ];
        for (level, index, tier) in cases {
            let at = realm_at(level, false);
            assert_eq!(
                (at.index, at.tier),
                (index, tier),
                "cấp {level} phải là cảnh giới #{index} tầng {tier}"
            );
        }
    }

    #[test]
    fn cultivation_order_puts_body_integration_before_great_ascension() {
        // F32: trước bản này hai cảnh giới bị đảo — Đại Thừa đứng trước Hợp Thể, nên
        // truyện kể "lên Đại Thừa" rồi mới "lên Hợp Thể". Thứ tự chuẩn của Luyện Hư
        // nhất mạch là Luyện Hư → Hợp Thể → Đại Thừa → Độ Kiếp.
        assert_eq!(REALMS[5].name, "Luyện Hư");
        assert_eq!(REALMS[6].name, "Hợp Thể");
        assert_eq!(REALMS[6].id, "body_integration");
        assert_eq!(REALMS[7].name, "Đại Thừa");
        assert_eq!(REALMS[7].id, "great_ascension");
        assert_eq!(REALMS[8].name, "Độ Kiếp");
    }

    #[test]
    fn last_realm_has_no_ceiling() {
        let at = realm_at(FINITE_MAX_LEVEL + 600, false);
        assert_eq!(at.index, REALMS.len() - 1);
        assert_eq!(at.name(), "Vô Giới Hạn");
        assert!(at.tier > 10);
        assert_eq!(realm_at(4121, false).tier, 11);
    }

    #[test]
    fn heaven_enemy_is_locked_at_qi_refinement_with_unbounded_tier() {
        let at = realm_at(10_000, true);
        assert_eq!(at.id(), "qi_refinement");
        assert_eq!(at.tier, 10_000);
        assert_eq!(label(10_000, true), "Luyện Khí tầng 10000");
    }

    #[test]
    fn labels_use_the_word_tang() {
        assert_eq!(label(1, false), "Luyện Khí tầng 1");
        assert_eq!(label(41, false), "Trúc Cơ tầng 1");
        assert_eq!(label(4120, false), "Vô Giới Hạn tầng 10");
    }

    #[test]
    fn level_zero_is_clamped_not_panicking() {
        let at = realm_at(0, false);
        assert_eq!((at.index, at.tier), (0, 1));
    }
}
