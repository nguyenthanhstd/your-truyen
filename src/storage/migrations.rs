use rusqlite::{Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const CURRENT_SCHEMA_VERSION: u32 = 23;

const MIGRATION_0001_SQL: &str = include_str!("../../migrations/0001_core_and_turn_commit.sql");
const MIGRATION_0002_SQL: &str = include_str!("../../migrations/0002_gameplay_mvp.sql");
const MIGRATION_0003_SQL: &str = include_str!("../../migrations/0003_world_state_per_revision.sql");
const MIGRATION_0004_SQL: &str =
    include_str!("../../migrations/0004_refinement_and_combat_slots.sql");
const MIGRATION_0005_SQL: &str = include_str!("../../migrations/0005_quests.sql");
const MIGRATION_0006_SQL: &str =
    include_str!("../../migrations/0006_stat_columns_and_shop_stock.sql");
const MIGRATION_0007_SQL: &str = include_str!("../../migrations/0007_narrative_block_speaker.sql");
const MIGRATION_0008_SQL: &str = include_str!("../../migrations/0008_zones_and_encounters.sql");
const MIGRATION_0009_SQL: &str = include_str!("../../migrations/0009_character_profiles.sql");
const MIGRATION_0010_SQL: &str = include_str!("../../migrations/0010_attempt_journal.sql");
const MIGRATION_0011_SQL: &str = include_str!("../../migrations/0011_difficulty.sql");
const MIGRATION_0012_SQL: &str = include_str!("../../migrations/0012_scene_memory.sql");
const MIGRATION_0013_SQL: &str =
    include_str!("../../migrations/0013_relationships_and_contracts.sql");
const MIGRATION_0014_SQL: &str =
    include_str!("../../migrations/0014_timeline_and_pending_plans.sql");
const MIGRATION_0015_SQL: &str =
    include_str!("../../migrations/0015_abilities_and_capabilities.sql");
const MIGRATION_0016_SQL: &str = include_str!("../../migrations/0016_guides_and_retrieval.sql");
const MIGRATION_0017_SQL: &str =
    include_str!("../../migrations/0017_typed_blocks_and_segments.sql");
const MIGRATION_0018_SQL: &str =
    include_str!("../../migrations/0018_fix_auxiliary_vocabularies.sql");
const MIGRATION_0019_SQL: &str = include_str!("../../migrations/0019_input_segment_targets.sql");
const MIGRATION_0020_SQL: &str = include_str!("../../migrations/0020_attributes_and_levels.sql");
const MIGRATION_0021_SQL: &str =
    include_str!("../../migrations/0021_repair_attribute_backfill.sql");
const MIGRATION_0022_SQL: &str = include_str!("../../migrations/0022_seed_item_catalog.sql");
const MIGRATION_0023_SQL: &str = include_str!("../../migrations/0023_repair_travel_time_scale.sql");

#[derive(Debug, Error)]
pub enum MigrationError {
    #[error("SQLite error during migration: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error(
        "Checksum mismatch for migration {version} ('{name}'): expected {expected}, recorded {recorded}"
    )]
    ChecksumMismatch {
        version: u32,
        name: String,
        expected: String,
        recorded: String,
    },

    #[error(
        "Future schema version detected: save has schema version {found}, but app only supports up to {supported}"
    )]
    FutureSchemaVersion { found: u32, supported: u32 },
}

pub struct Migration {
    pub version: u32,
    pub name: &'static str,
    pub sql: &'static str,
}

pub fn get_all_migrations() -> Vec<Migration> {
    vec![
        Migration {
            version: 1,
            name: "0001_core_and_turn_commit",
            sql: MIGRATION_0001_SQL,
        },
        Migration {
            version: 2,
            name: "0002_gameplay_mvp",
            sql: MIGRATION_0002_SQL,
        },
        Migration {
            version: 3,
            name: "0003_world_state_per_revision",
            sql: MIGRATION_0003_SQL,
        },
        Migration {
            version: 4,
            name: "0004_refinement_and_combat_slots",
            sql: MIGRATION_0004_SQL,
        },
        Migration {
            version: 5,
            name: "0005_quests",
            sql: MIGRATION_0005_SQL,
        },
        Migration {
            version: 6,
            name: "0006_stat_columns_and_shop_stock",
            sql: MIGRATION_0006_SQL,
        },
        Migration {
            version: 7,
            name: "0007_narrative_block_speaker",
            sql: MIGRATION_0007_SQL,
        },
        Migration {
            version: 8,
            name: "0008_zones_and_encounters",
            sql: MIGRATION_0008_SQL,
        },
        Migration {
            version: 9,
            name: "0009_character_profiles",
            sql: MIGRATION_0009_SQL,
        },
        Migration {
            version: 10,
            name: "0010_attempt_journal",
            sql: MIGRATION_0010_SQL,
        },
        Migration {
            version: 11,
            name: "0011_difficulty",
            sql: MIGRATION_0011_SQL,
        },
        Migration {
            version: 12,
            name: "0012_scene_memory",
            sql: MIGRATION_0012_SQL,
        },
        Migration {
            version: 13,
            name: "0013_relationships_and_contracts",
            sql: MIGRATION_0013_SQL,
        },
        Migration {
            version: 14,
            name: "0014_timeline_and_pending_plans",
            sql: MIGRATION_0014_SQL,
        },
        Migration {
            version: 15,
            name: "0015_abilities_and_capabilities",
            sql: MIGRATION_0015_SQL,
        },
        Migration {
            version: 16,
            name: "0016_guides_and_retrieval",
            sql: MIGRATION_0016_SQL,
        },
        Migration {
            version: 17,
            name: "0017_typed_blocks_and_segments",
            sql: MIGRATION_0017_SQL,
        },
        Migration {
            version: 18,
            name: "0018_fix_auxiliary_vocabularies",
            sql: MIGRATION_0018_SQL,
        },
        Migration {
            version: 19,
            name: "0019_input_segment_targets",
            sql: MIGRATION_0019_SQL,
        },
        Migration {
            version: 20,
            name: "0020_attributes_and_levels",
            sql: MIGRATION_0020_SQL,
        },
        Migration {
            version: 21,
            name: "0021_repair_attribute_backfill",
            sql: MIGRATION_0021_SQL,
        },
        Migration {
            version: 22,
            name: "0022_seed_item_catalog",
            sql: MIGRATION_0022_SQL,
        },
        Migration {
            version: 23,
            name: "0023_repair_travel_time_scale",
            sql: MIGRATION_0023_SQL,
        },
    ]
}

pub fn calculate_sha256(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect()
}

pub fn run_migrations(conn: &mut Connection) -> Result<(), MigrationError> {
    // 1. Create migration tracking table if not present
    conn.execute(
        "CREATE TABLE IF NOT EXISTS _schema_migrations (
            version INTEGER PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            sha256 TEXT NOT NULL,
            applied_at TEXT NOT NULL
        );",
        [],
    )?;

    // 2. Check if save_meta exists and has a higher schema_version
    let table_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='save_meta');",
        [],
        |r| r.get(0),
    )?;

    if table_exists {
        let save_version: Option<u32> = conn
            .query_row("SELECT schema_version FROM save_meta LIMIT 1;", [], |r| {
                r.get(0)
            })
            .optional()?;

        if let Some(v) = save_version
            && v > CURRENT_SCHEMA_VERSION
        {
            return Err(MigrationError::FutureSchemaVersion {
                found: v,
                supported: CURRENT_SCHEMA_VERSION,
            });
        }
    }

    // 3. Run migrations sequentially in an append-only fashion
    let migrations = get_all_migrations();
    for m in migrations {
        let expected_hash = calculate_sha256(m.sql);

        let recorded: Option<(String, String)> = conn
            .query_row(
                "SELECT name, sha256 FROM _schema_migrations WHERE version = ?1;",
                [m.version],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        if let Some((rec_name, rec_hash)) = recorded {
            if rec_hash != expected_hash {
                return Err(MigrationError::ChecksumMismatch {
                    version: m.version,
                    name: rec_name,
                    expected: expected_hash,
                    recorded: rec_hash,
                });
            }
        } else {
            // Apply migration in a transaction
            let tx = conn.transaction()?;
            tx.execute_batch(m.sql)?;
            let now = chrono_now_iso();
            tx.execute(
                "INSERT INTO _schema_migrations (version, name, sha256, applied_at) VALUES (?1, ?2, ?3, ?4);",
                rusqlite::params![m.version, m.name, expected_hash, now],
            )?;
            tx.commit()?;
        }
    }

    // 4. Ghi lại schema hiện tại vào `save_meta` để app cũ đọc được và tự từ chối.
    //    Không có bước này thì guard `FutureSchemaVersion` ở trên không bao giờ kích hoạt.
    if table_exists {
        conn.execute(
            "UPDATE save_meta SET schema_version = ?1 WHERE schema_version < ?1;",
            [CURRENT_SCHEMA_VERSION],
        )?;
    }

    Ok(())
}

/// RFC 3339 UTC timestamp (giây nguyên) — không cần crate `chrono`.
pub(crate) fn chrono_now_iso() -> String {
    let now = std::time::SystemTime::now();
    let secs = now
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format_rfc3339_utc(secs)
}

/// Định dạng `secs` (giây kể từ epoch) thành `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn format_rfc3339_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (hour, minute, second) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Chuyển số ngày kể từ 1970-01-01 sang (năm, tháng, ngày) theo lịch Gregory.
/// Thuật toán của Howard Hinnant (`civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::connection::open_in_memory_connection;

    #[test]
    fn test_migrations_apply_cleanly() {
        let mut conn = open_in_memory_connection().unwrap();
        run_migrations(&mut conn).unwrap();

        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM _schema_migrations;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, i64::from(CURRENT_SCHEMA_VERSION));
    }

    /// Các bảng của migration 0012–0017 phải tồn tại sau khi chạy migration,
    /// bao gồm bảng ảo FTS5 (`CREATE VIRTUAL TABLE` nằm trong batch của transaction).
    #[test]
    fn block_m_tables_exist_after_migration() {
        let mut conn = open_in_memory_connection().unwrap();
        run_migrations(&mut conn).unwrap();

        for (table, kind) in [
            ("scenes", "table"),
            ("scene_participants", "table"),
            ("contracts_relations", "table"),
            ("life_observations", "table"),
            ("timeline_events", "table"),
            ("timeline_reservations", "table"),
            ("pending_plans", "table"),
            ("ability_definitions", "table"),
            ("character_abilities", "table"),
            ("ability_slots", "table"),
            ("capability_facts", "table"),
            ("guide_resources", "table"),
            ("guide_links", "table"),
            ("claims", "table"),
            ("documents_fts", "table"),
            ("events_fts", "table"),
            ("claims_fts", "table"),
            ("auxiliary_outputs", "table"),
            ("composer_segments", "table"),
        ] {
            let found: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = ?1 AND name = ?2;",
                    rusqlite::params![kind, table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(found, 1, "bảng `{table}` phải tồn tại sau migration");
        }
    }

    #[test]
    fn current_schema_version_matches_migration_count() {
        assert_eq!(
            CURRENT_SCHEMA_VERSION as usize,
            get_all_migrations().len(),
            "CURRENT_SCHEMA_VERSION phải bằng số migration đã đăng ký"
        );
    }

    /// Migration 0023 phải nâng cạnh đi lại kiểu "3 giây" lên cỡ đi bộ thật, ở **cả hai**
    /// bảng, và không được hạ cạnh ai đó đã cố ý đặt dài.
    ///
    /// Đây là bản vá dữ liệu cho lỗi người chơi báo: bỏ chạy khỏi trấn mà đồng hồ nhích
    /// 06h00 → 06h01. Seed cũ (3 000 ms / 60 000 ms) nằm trong chính bản nháp thế giới,
    /// nên sửa hằng số trong code là chưa đủ — mọi bản lưu đã tạo vẫn giữ số cũ.
    #[test]
    fn migration_0023_raises_degenerate_travel_times_in_both_tables() {
        let mut conn = open_in_memory_connection().unwrap();
        run_migrations(&mut conn).unwrap();

        conn.execute(
            "INSERT INTO entities (entity_id, kind, name, description) VALUES \
             ('loc_a', 'location', 'A', ''), ('loc_b', 'location', 'B', '');",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO locations (location_id, name, description, danger_level) VALUES \
             ('loc_a', 'A', '', 0), ('loc_b', 'B', '', 0);",
            [],
        )
        .unwrap();

        // Số cũ = seed hỏng; 30 phút = ai đó cố ý đặt dài, phải giữ nguyên.
        for (from, to, ms) in [("loc_a", "loc_b", 3_000_i64), ("loc_b", "loc_a", 1_800_000)] {
            conn.execute(
                "INSERT INTO location_edges (from_location_id, to_location_id, travel_time_ms) \
                 VALUES (?1, ?2, ?3);",
                rusqlite::params![from, to, ms],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO world_edges_by_revision \
                 (revision, from_location_id, to_location_id, travel_time_ms, is_bidirectional) \
                 VALUES (1, ?1, ?2, ?3, 1);",
                rusqlite::params![from, to, ms],
            )
            .unwrap();
        }

        conn.execute_batch(MIGRATION_0023_SQL).unwrap();

        let live: i64 = conn
            .query_row(
                "SELECT travel_time_ms FROM location_edges \
                 WHERE from_location_id = 'loc_a' AND to_location_id = 'loc_b';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(live, 600_000, "3 giây phải thành 10 phút đi bộ");

        let untouched: i64 = conn
            .query_row(
                "SELECT travel_time_ms FROM location_edges \
                 WHERE from_location_id = 'loc_b' AND to_location_id = 'loc_a';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(untouched, 1_800_000, "cạnh 30 phút không được bị hạ");

        let snapshot: i64 = conn
            .query_row(
                "SELECT travel_time_ms FROM world_edges_by_revision \
                 WHERE from_location_id = 'loc_a' AND to_location_id = 'loc_b';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            snapshot, 600_000,
            "ảnh chụp theo revision cũng phải được nâng, không thì rewind trả lại 3 giây"
        );
    }

    #[test]
    fn rfc3339_formatter_matches_known_instants() {
        assert_eq!(format_rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_rfc3339_utc(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(format_rfc3339_utc(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn test_checksum_mismatch_detected() {
        let mut conn = open_in_memory_connection().unwrap();
        run_migrations(&mut conn).unwrap();

        // Tamper with recorded checksum
        conn.execute(
            "UPDATE _schema_migrations SET sha256 = 'tampered_hash' WHERE version = 1;",
            [],
        )
        .unwrap();

        let res = run_migrations(&mut conn);
        assert!(matches!(res, Err(MigrationError::ChecksumMismatch { .. })));
    }
}
