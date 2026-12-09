//! Bộ dữ liệu khởi đầu dùng chung cho **save mới** (bootstrap) và **save cũ** (backfill).
//!
//! Vì sao cần một chỗ chung: panel Trạng thái hiển thị Tuổi và Kỹ năng, nhưng hai cột
//! nguồn của chúng ra đời muộn hơn phần lớn bản lưu đang có trên máy người chơi.
//! `age_at_creation` luôn bị ghi `NULL` trước NHAT-KY 146, còn `ability_definitions` /
//! `character_abilities` chưa từng được seed. Nếu chỉ sửa bootstrap thì người chơi cũ
//! vẫn thấy panel trống vĩnh viễn.
//!
//! Hàm ở đây **idempotent**: chạy lại bao nhiêu lần cũng không nhân bản dữ liệu, nên
//! gọi an toàn mỗi lần mở bản lưu.

use rusqlite::{Connection, params};

/// Tuổi mặc định khi bản nháp thế giới không nêu tuổi nhân vật chính.
pub const DEFAULT_PLAYER_AGE: u32 = 18;

/// Một kỹ năng nhập môn được cấp sẵn ở revision 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StarterAbility {
    pub ability_id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub cost_qi: i64,
    pub cost_stamina: i64,
    pub cooldown_ms: i64,
}

/// Danh sách kỹ năng nhập môn. Một môn đủ để mục "Kỹ năng" có nội dung ngay lượt 1 mà
/// không cho người chơi sức mạnh đáng kể.
pub const STARTER_ABILITIES: &[StarterAbility] = &[StarterAbility {
    ability_id: "ability_dan_khi_quyet",
    name: "Dẫn Khí Quyết",
    description: "Pháp môn nhập môn dẫn linh khí vào kinh mạch, nền tảng của mọi pháp quyết tu chân.",
    cost_qi: 5,
    cost_stamina: 10,
    cooldown_ms: 0,
}];

/// Một hiệu ứng trạng thái có sẵn ngay khi nhân vật chính tỉnh dậy.
///
/// Tag phải nằm trong từ vựng của [`crate::storage::snapshot_reader::parse_status_tag`];
/// tag lạ được đọc thành `Custom` nên vẫn hiển thị được, nhưng chỉ các tag chuẩn mới có
/// nhãn tiếng Việt cố định.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpeningEffect {
    pub effect_id: &'static str,
    pub effect_def_id: &'static str,
    pub tags: &'static [&'static str],
}

/// Trạng thái khởi đầu: người chơi tỉnh dậy trong trạng thái trọng thương và mất trí nhớ.
///
/// Đây là lý do panel Trạng thái **không** được hiển thị "Bình thường" ở lượt 1 — chỉ số
/// đầy đủ trong khi đầu óc choảng váng là mâu thuẫn kể chuyện (yêu cầu S1/S2).
pub const OPENING_EFFECTS: &[OpeningEffect] = &[
    OpeningEffect {
        effect_id: "effect_opening_injured",
        effect_def_id: "opening_injured",
        tags: &["injured"],
    },
    OpeningEffect {
        effect_id: "effect_opening_amnesia",
        effect_def_id: "opening_amnesia",
        tags: &["mất trí nhớ"],
    },
];

/// Áp các hiệu ứng khởi đầu cho `player_id` tại `revision`. Idempotent.
pub fn grant_opening_effects(
    conn: &Connection,
    player_id: &str,
    revision: i64,
) -> Result<usize, rusqlite::Error> {
    let mut applied = 0usize;
    for effect in OPENING_EFFECTS {
        let tags_json = serde_json::to_string(effect.tags).unwrap_or_else(|_| "[]".to_string());
        applied += conn.execute(
            "INSERT OR IGNORE INTO status_effects
                (revision, character_id, effect_id, effect_def_id, tags_json,
                 starts_at_game_time_ms, expires_at_game_time_ms, source_event_id)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, NULL, NULL)",
            params![
                revision,
                player_id,
                effect.effect_id,
                effect.effect_def_id,
                tags_json
            ],
        )?;
    }
    Ok(applied)
}

/// Bổ sung hiệu ứng khởi đầu cho **mọi** revision đã chụp của bản lưu.
pub fn backfill_opening_effects(
    conn: &Connection,
    player_id: &str,
) -> Result<usize, rusqlite::Error> {
    let mut stmt = conn.prepare("SELECT revision FROM world_state_revisions ORDER BY revision;")?;
    let revisions: Vec<i64> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<Vec<i64>, _>>()?;
    drop(stmt);
    let mut total = 0usize;
    for revision in revisions {
        total += grant_opening_effects(conn, player_id, revision)?;
    }
    Ok(total)
}

/// Ghi định nghĩa + gán kỹ năng nhập môn cho `player_id` tại `revision`.
///
/// Dùng `INSERT OR IGNORE` để không đụng dữ liệu đã có: một bản lưu đã được cấp kỹ năng
/// (hoặc AI đã dạy thêm) sẽ giữ nguyên trạng thái `learned`/`sealed` thật.
pub fn grant_starter_abilities(
    conn: &Connection,
    player_id: &str,
    revision: i64,
) -> Result<usize, rusqlite::Error> {
    let mut granted = 0usize;
    for ability in STARTER_ABILITIES {
        conn.execute(
            "INSERT OR IGNORE INTO ability_definitions
                (ability_def_id, name, description, cost_qi, cost_stamina, cooldown_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                ability.ability_id,
                ability.name,
                ability.description,
                ability.cost_qi,
                ability.cost_stamina,
                ability.cooldown_ms
            ],
        )?;
        granted += conn.execute(
            "INSERT OR IGNORE INTO character_abilities (revision, character_id, ability_def_id, state)
             VALUES (?1, ?2, ?3, 'learned')",
            params![revision, player_id, ability.ability_id],
        )?;
    }
    Ok(granted)
}

/// Bổ sung tuổi còn thiếu cho nhân vật chính ở **mọi** revision đã chụp.
///
/// `turn_commit::snapshot_per_revision` lấy tuổi từ `world_settings['character.<id>.age']`
/// cho các revision sau, nên khóa đó phải tồn tại; còn revision cũ đã chụp với `NULL`
/// thì phải sửa trực tiếp cột `age_at_creation`.
pub fn backfill_player_age(conn: &Connection, player_id: &str) -> Result<bool, rusqlite::Error> {
    let key = format!("character.{player_id}.age");
    let existing: Option<String> = conn
        .query_row(
            "SELECT setting_value FROM world_settings WHERE setting_key = ?1;",
            params![key],
            |r| r.get(0),
        )
        .ok();
    let mut changed = false;
    if existing.is_none() {
        conn.execute(
            "INSERT INTO world_settings (setting_key, setting_value) VALUES (?1, ?2)
             ON CONFLICT (setting_key) DO UPDATE SET setting_value = excluded.setting_value",
            params![key, DEFAULT_PLAYER_AGE.to_string()],
        )?;
        changed = true;
    }
    changed |= conn.execute(
        "UPDATE characters_by_revision SET age_at_creation = ?1
         WHERE character_id = ?2 AND age_at_creation IS NULL;",
        params![DEFAULT_PLAYER_AGE as i64, player_id],
    )? > 0;
    Ok(changed)
}

/// Cấp kỹ năng nhập môn cho **mọi revision đã có** của bản lưu, không chỉ revision hiện
/// tại: panel Trạng thái đọc theo `revision` của transcript đang xem, nên xem lại lượt cũ
/// cũng phải thấy kỹ năng.
pub fn backfill_starter_abilities(
    conn: &Connection,
    player_id: &str,
) -> Result<usize, rusqlite::Error> {
    let mut stmt = conn.prepare("SELECT revision FROM world_state_revisions ORDER BY revision;")?;
    let revisions: Vec<i64> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<Vec<i64>, _>>()?;
    drop(stmt);
    let mut total = 0usize;
    for revision in revisions {
        total += grant_starter_abilities(conn, player_id, revision)?;
    }
    Ok(total)
}

/// Chạy toàn bộ backfill cho một bản lưu vừa mở. Trả về `true` nếu có ghi gì đó.
///
/// Không tìm được nhân vật chính (bản lưu hỏng/chưa bootstrap xong) thì trả `Ok(false)`
/// thay vì lỗi: đây là bước làm đầy dữ liệu hiển thị, không phải điều kiện mở bản lưu.
pub fn ensure_starter_kit(conn: &Connection) -> Result<bool, rusqlite::Error> {
    let player_id: Option<String> = conn
        .query_row(
            "SELECT character_id FROM characters WHERE role = 'player' LIMIT 1;",
            [],
            |r| r.get(0),
        )
        .ok();
    let Some(player_id) = player_id else {
        return Ok(false);
    };
    let mut changed = backfill_player_age(conn, &player_id)?;
    changed |= backfill_starter_abilities(conn, &player_id)? > 0;
    changed |= backfill_opening_effects(conn, &player_id)? > 0;
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::migrations::run_migrations;

    fn seeded_connection() -> Connection {
        let mut conn = crate::storage::connection::open_in_memory_connection().unwrap();
        run_migrations(&mut conn).unwrap();
        conn.execute_batch(
            "INSERT INTO save_meta
                (save_id, schema_version, revision, turn_counter, created_at, updated_at,
                 lineage_root_id, branch_kind)
             VALUES ('s', 19, 3, 0, 'now', 'now', 's', 'root');
             INSERT INTO entities (entity_id, kind, name, description, is_active)
             VALUES ('player_1', 'character', 'Lâm Phong', '', 1),
                    ('loc_a', 'location', 'Thanh Phong Trấn', '', 1);
             INSERT INTO locations (location_id, name, description, danger_level)
             VALUES ('loc_a', 'Thanh Phong Trấn', '', 0);
             INSERT INTO characters (character_id, role, location_id, actual_life_state, known_life_status)
             VALUES ('player_1', 'player', 'loc_a', 'alive', 'alive');
             INSERT INTO character_stats
                (character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
                 physical_atk, spiritual_atk, physical_def, spiritual_def, speed,
                 attack, defense, accuracy, evasion, cultivation_progress,
                 strength, agility, vitality, energy, unspent_points)
             VALUES ('player_1', 18, 37, 7, 14, 10, 21, 6, 6, 3, 3, 6,
                     6, 3, 20, 6, 0, 10, 10, 10, 10, 5);
             INSERT INTO world_settings (setting_key, setting_value)
             VALUES ('game_time_ms', '0');
             INSERT INTO world_state_revisions (revision, game_time_ms) VALUES (1, 0), (2, 0), (3, 0);
             INSERT INTO characters_by_revision
                (revision, character_id, role, location_id, actual_life_state, known_life_status, age_at_creation)
             VALUES (1, 'player_1', 'player', 'loc_a', 'alive', 'alive', NULL),
                    (2, 'player_1', 'player', 'loc_a', 'alive', 'alive', NULL),
                    (3, 'player_1', 'player', 'loc_a', 'alive', 'alive', NULL);",
        )
        .unwrap();
        conn
    }

    #[test]
    fn backfill_fills_age_for_every_revision() {
        let conn = seeded_connection();
        assert!(ensure_starter_kit(&conn).unwrap());
        let filled: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM characters_by_revision WHERE age_at_creation = ?1;",
                params![DEFAULT_PLAYER_AGE as i64],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(filled, 3, "mọi revision đã chụp phải có tuổi");
        let key: String = conn
            .query_row(
                "SELECT setting_value FROM world_settings WHERE setting_key = 'character.player_1.age';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(key, DEFAULT_PLAYER_AGE.to_string());
    }

    #[test]
    fn backfill_grants_starter_ability_at_every_revision_once() {
        let conn = seeded_connection();
        assert!(ensure_starter_kit(&conn).unwrap());
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM character_abilities;", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 3, "mỗi revision một dòng cho mỗi kỹ năng nhập môn");
        // Chạy lại không được nhân bản.
        assert!(!ensure_starter_kit(&conn).unwrap());
        let again: i64 = conn
            .query_row("SELECT COUNT(*) FROM character_abilities;", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(again, 3);
    }

    #[test]
    fn opening_effects_appear_at_every_revision_and_are_idempotent() {
        let conn = seeded_connection();
        assert!(ensure_starter_kit(&conn).unwrap());
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM status_effects;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 6, "2 hiệu ứng khởi đầu × 3 revision đã chụp");
        let tags: String = conn
            .query_row(
                "SELECT tags_json FROM status_effects WHERE revision = 1 AND effect_id = 'effect_opening_amnesia';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tags, "[\"mất trí nhớ\"]");
        assert!(!ensure_starter_kit(&conn).unwrap(), "chạy lại không ghi gì");
        let again: i64 = conn
            .query_row("SELECT COUNT(*) FROM status_effects;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(again, 6);
    }

    #[test]
    fn opening_effects_read_back_as_vietnamese_labels() {
        let conn = seeded_connection();
        ensure_starter_kit(&conn).unwrap();
        let world = crate::storage::snapshot_reader::read_world_snapshot(
            &conn,
            crate::domain::ids::Revision::new(3),
        )
        .unwrap();
        let player_id = crate::domain::ids::EntityId::new("player_1").unwrap();
        let player = world.characters.get(&player_id).unwrap();
        let line = crate::domain::status_effects_line::describe_player(player, 0);
        assert_eq!(line, "Trọng thương · Mất trí nhớ");
    }

    #[test]
    fn existing_age_is_preserved() {
        let conn = seeded_connection();
        conn.execute(
            "UPDATE characters_by_revision SET age_at_creation = 40 WHERE revision = 1;",
            [],
        )
        .unwrap();
        ensure_starter_kit(&conn).unwrap();
        let kept: i64 = conn
            .query_row(
                "SELECT age_at_creation FROM characters_by_revision WHERE revision = 1;",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(kept, 40, "backfill không được ghi đè tuổi đã có");
    }
}
