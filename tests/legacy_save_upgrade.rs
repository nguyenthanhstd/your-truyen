//! Bản lưu tạo bởi phiên bản app cũ hơn phải **tự nâng schema** khi mở.
//!
//! `bootstrap_world_save` chạy migration cho bản lưu mới tạo, nhưng bản lưu đã nằm trên
//! đĩa ở schema cũ (ví dụ v19 trước khi có 4 thuộc tính) không đi qua `bootstrap`. Nếu
//! đường `load_save` không nâng schema thì mọi câu `SELECT` của `snapshot_reader` (có
//! `s.strength`) thất bại với `no such column`, và người chơi thấy "Chưa tải nhân vật."
//! thay vì bản lưu của mình.

use std::sync::Arc;

use rusqlite::Connection;
use tempfile::tempdir;

use your_truyen::domain::ids::SaveId;
use your_truyen::engine::coordinator::CoordinatorBackend;
use your_truyen::engine::database_backend::DatabaseCoordinatorBackend;
use your_truyen::platform::paths::AppPaths;
use your_truyen::storage::migrations::{CURRENT_SCHEMA_VERSION, run_migrations};

mod support;

use support::mock_provider::MockAiProvider;
use support::world_seed::seed_minimal_world;

/// Schema của bản lưu cũ: bản cuối cùng **trước** migration thêm thuộc tính.
const LEGACY_SCHEMA_VERSION: u32 = 19;

/// Cột mà migration 0020 thêm vào từng bảng.
const V20_COLUMNS: &[(&str, &str)] = &[
    ("character_stats", "strength"),
    ("character_stats", "agility"),
    ("character_stats", "vitality"),
    ("character_stats", "energy"),
    ("character_stats", "unspent_points"),
    ("characters", "is_heaven_enemy"),
];

fn table_columns(conn: &Connection, table: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table});"))
        .unwrap();
    stmt.query_map([], |r| r.get::<_, String>(1))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

fn read_applied_version(conn: &Connection) -> u32 {
    conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM _schema_migrations;",
        [],
        |r| r.get::<_, u32>(0),
    )
    .unwrap()
}

/// Dựng một DB đúng như bản lưu cũ trên đĩa: dữ liệu đầy đủ, nhưng schema v19.
///
/// Cách làm: seed bằng fixture thật ở schema hiện hành rồi **gỡ** đúng những gì
/// migration 0020 thêm vào (cột + index + dòng `_schema_migrations` + `save_meta`).
/// Như vậy test không phải chép lại 19 khối SQL và luôn bám theo fixture thật.
fn seed_legacy_save(db_path: &std::path::Path) {
    let mut conn = Connection::open(db_path).expect("mở DB");
    conn.pragma_update(None, "journal_mode", "WAL").unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    conn.pragma_update(None, "synchronous", "FULL").unwrap();
    conn.pragma_update(None, "busy_timeout", 5000).unwrap();

    seed_minimal_world(&mut conn).expect("seed thế giới tối thiểu");

    conn.execute_batch("DROP INDEX IF EXISTS idx_characters_heaven_enemy;")
        .unwrap();
    for table in ["character_stats", "character_stats_by_revision"] {
        for column in [
            "strength",
            "agility",
            "vitality",
            "energy",
            "unspent_points",
        ] {
            if table_columns(&conn, table).iter().any(|c| c == column) {
                conn.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {column};"))
                    .unwrap_or_else(|e| panic!("gỡ {table}.{column}: {e}"));
            }
        }
    }
    for table in ["characters", "characters_by_revision"] {
        if table_columns(&conn, table)
            .iter()
            .any(|c| c == "is_heaven_enemy")
        {
            conn.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN is_heaven_enemy;"))
                .unwrap();
        }
    }
    conn.execute("DELETE FROM _schema_migrations WHERE version >= ?1;", [20])
        .unwrap();
    conn.execute(
        "UPDATE save_meta SET schema_version = ?1;",
        [LEGACY_SCHEMA_VERSION],
    )
    .unwrap();

    for (table, column) in V20_COLUMNS {
        assert!(
            !table_columns(&conn, table).iter().any(|c| c == column),
            "{table}.{column} phải bị gỡ — nếu còn thì test không kiểm tra gì"
        );
    }
    assert_eq!(read_applied_version(&conn), LEGACY_SCHEMA_VERSION);
}

#[tokio::test]
async fn load_save_upgrades_legacy_save_before_reading_snapshot() {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    seed_legacy_save(&db_path);

    let backend =
        DatabaseCoordinatorBackend::new(paths.clone(), Arc::new(MockAiProvider::new()) as Arc<_>);

    let view_model = backend
        .load_save(save_id.clone())
        .await
        .expect("bản lưu cũ phải mở được sau khi tự nâng schema");

    assert_eq!(view_model.save_id, save_id);
    assert_eq!(view_model.revision.as_u64(), 1);
    assert_eq!(view_model.player_name, "Lâm Phong");

    // Schema trên đĩa đã lên bản hiện hành và các cột mới đã tồn tại.
    let conn = Connection::open(&db_path).unwrap();
    assert_eq!(read_applied_version(&conn), CURRENT_SCHEMA_VERSION);
    for (table, column) in V20_COLUMNS {
        assert!(
            table_columns(&conn, table).iter().any(|c| c == column),
            "{table} phải có cột {column} sau khi nâng schema"
        );
    }

    // Ngưỡng đột phá được tính lại theo đường cong cấp mới, không giữ số của luật cũ.
    let (stage, threshold): (i64, i64) = conn
        .query_row(
            "SELECT stage, breakthrough_threshold FROM cultivation_state \
             WHERE character_id = 'player_1';",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        threshold,
        (stage + 9) * stage * stage * 10,
        "ngưỡng đột phá phải theo need(n) = (n + 9) * n^2 * 10"
    );

    // Bảng theo revision phải mang cùng bộ cột, nếu không rewind sẽ làm mất thuộc tính.
    let by_revision_columns = table_columns(&conn, "character_stats_by_revision");
    for column in [
        "strength",
        "agility",
        "vitality",
        "energy",
        "unspent_points",
    ] {
        assert!(
            by_revision_columns.iter().any(|c| c == column),
            "character_stats_by_revision phải có cột {column}"
        );
    }
}

#[tokio::test]
async fn reopening_upgraded_save_is_idempotent() {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    seed_legacy_save(&db_path);

    let backend =
        DatabaseCoordinatorBackend::new(paths.clone(), Arc::new(MockAiProvider::new()) as Arc<_>);
    backend.load_save(save_id.clone()).await.unwrap();
    let second = backend.load_save(save_id.clone()).await.unwrap();
    assert_eq!(second.revision.as_u64(), 1);

    let mut conn = Connection::open(&db_path).unwrap();
    run_migrations(&mut conn).expect("nâng schema lần hai phải là no-op");
    let applied: i64 = conn
        .query_row("SELECT COUNT(*) FROM _schema_migrations;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        applied as u32, CURRENT_SCHEMA_VERSION,
        "mỗi migration chỉ được ghi đúng một dòng"
    );
}

/// Bốn thuộc tính gốc + chỉ số dẫn xuất của một nhân vật tại bảng live.
fn live_stats(conn: &Connection, character_id: &str) -> Vec<i64> {
    conn.query_row(
        "SELECT hp, max_hp, qi, max_qi, stamina, max_stamina, attack, defense, \
                accuracy, evasion, strength, agility, vitality, energy, unspent_points \
         FROM character_stats WHERE character_id = ?1;",
        [character_id],
        |r| {
            Ok((0..15)
                .map(|i| r.get::<_, i64>(i).unwrap())
                .collect::<Vec<_>>())
        },
    )
    .expect("đọc character_stats")
}

/// Dữ liệu hỏng do 0020 suy ngược thuộc tính từ cột chỉ số cũ: nếu `attack`/`evasion`
/// bằng 0 thì cả 4 thuộc tính thành 0 và mọi chỉ số dẫn xuất sập về 0; nếu cột cũ còn
/// giá trị rác thì thuộc tính thành 40/16/72/20 và `max_hp` phồng lên 130.
///
/// Hệ quả người chơi thấy: dòng trạng thái ghi "Trọng thương" mà thanh máu vẫn
/// 100/100, thuộc tính hiện 0 và nút `+` không bấm được. Migration 0021 phải dọn sạch
/// **cả hai** dạng, ở **cả** bảng live và bảng theo revision.
#[tokio::test]
async fn upgrade_repairs_attributes_destroyed_by_reverse_derivation() {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    seed_legacy_save(&db_path);

    // Bản lưu thật của người dùng có hai hiệu ứng khởi đầu ở **mọi** revision. Thêm vào
    // đây để nhánh "đang Trọng thương" của 0021 thật sự được chạy, thay vì chỉ kiểm
    // nhánh không có hiệu ứng.
    {
        let conn = Connection::open(&db_path).unwrap();
        let revisions: Vec<i64> = conn
            .prepare("SELECT revision FROM save_meta;")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        for revision in revisions {
            conn.execute(
                "INSERT INTO status_effects \
                 (revision, character_id, effect_id, effect_def_id, tags_json, \
                  starts_at_game_time_ms, expires_at_game_time_ms, source_event_id) \
                 VALUES (?1, 'player_1', 'effect_opening_injured', 'opening_injured', \
                         '[\"injured\"]', 0, NULL, NULL);",
                [revision],
            )
            .unwrap();
        }
    }

    let backend =
        DatabaseCoordinatorBackend::new(paths.clone(), Arc::new(MockAiProvider::new()) as Arc<_>);
    backend.load_save(save_id.clone()).await.unwrap();

    let conn = Connection::open(&db_path).unwrap();
    let expected = your_truyen::domain::attributes::derive(
        your_truyen::domain::attributes::Attributes::default(),
        1,
    );

    // player_1: hp, max_hp, qi, max_qi, stamina, max_stamina, atk, def, acc, eva, STR/AGI/VIT/ENE, points
    let player = live_stats(&conn, "player_1");

    // Không còn thuộc tính 0 — đây chính là lỗi người dùng báo.
    for (index, name) in [
        (10, "strength"),
        (11, "agility"),
        (12, "vitality"),
        (13, "energy"),
    ] {
        assert!(
            player[index] > 0,
            "player_1.{name} phải > 0 sau khi nâng schema, đang là {}",
            player[index]
        );
        assert_eq!(
            player[index], 10,
            "player_1.{name} phải về đúng gốc 10, đang là {}",
            player[index]
        );
    }

    // Chỉ số dẫn xuất phải tính lại từ công thức chốt, không giữ số cũ (100/50/100).
    assert_eq!(player[1], expected.max_hp as i64, "max_hp của player_1");
    assert_eq!(player[3], expected.max_qi as i64, "max_qi của player_1");
    assert_eq!(player[5], expected.max_stamina as i64, "max_stamina");
    assert_eq!(player[6], expected.attack as i64, "attack");
    assert_eq!(player[7], expected.defense as i64, "defense");
    assert_eq!(player[8], expected.accuracy as i64, "accuracy");
    assert_eq!(player[9], expected.evasion as i64, "evasion");

    // Trần chỉ số mới thấp hơn trần cũ nên lượng hiện tại phải được kẹp lại.
    assert!(
        player[0] <= player[1] && player[2] <= player[3] && player[4] <= player[5],
        "hp/qi/stamina phải nằm trong trần mới, đang là {}/{}/{}",
        player[0],
        player[2],
        player[4]
    );

    // Người chơi mang `opening_injured` phải vào game với nửa trần chỉ số, khớp
    // `OPENING_VITAL_FRACTION_BP` — "vừa tỉnh lại" mà đầy máu là sai. Ngược lại, bản
    // lưu **không** có hiệu ứng đó thì đầy trần mới là đúng, nên test kiểm tra sự
    // nhất quán giữa dòng trạng thái và thanh chỉ số chứ không áp đặt một con số.
    let injured: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM status_effects \
             WHERE character_id = 'player_1' AND effect_def_id = 'opening_injured');",
            [],
            |r| r.get(0),
        )
        .unwrap();
    if injured {
        assert_eq!(player[1], 37, "trần máu ở cấp 1 với 10 VIT phải là 37");
        assert_eq!(
            player[0],
            player[1] / 2,
            "đang 'Trọng thương' thì máu khởi đầu phải là nửa trần, không phải đầy"
        );
    } else {
        assert_eq!(
            player[0], player[1],
            "không có hiệu ứng thương tích thì máu phải đầy trần"
        );
    }

    // Phải có điểm để cộng, nếu không nút `+` vĩnh viễn bị vô hiệu.
    assert_eq!(player[14], 5, "player_1 phải có 5 điểm chưa tiêu");

    // NPC không được nhận điểm thuộc tính.
    assert_eq!(live_stats(&conn, "npc_002")[14], 0, "NPC không có điểm");

    // Bảng theo revision: mọi dòng phải sạch rác 40/16/72/20 và mang trần mới.
    let mut stmt = conn
        .prepare(
            "SELECT revision, strength, agility, vitality, energy, \
                    max_hp, max_qi, max_stamina, hp, qi, stamina \
             FROM character_stats_by_revision ORDER BY revision, character_id;",
        )
        .unwrap();
    /// Một dòng `character_stats_by_revision` đã rút gọn: `(revision, STR, AGI, VIT, ENE,
    /// max_hp, max_qi, max_stamina, hp, qi, stamina)`.
    type RevisionStatsRow = (i64, i64, i64, i64, i64, i64, i64, i64, i64, i64, i64);

    let rows: Vec<RevisionStatsRow> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
            ))
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert!(!rows.is_empty(), "phải có dòng lịch sử để kiểm tra");
    for (
        revision,
        strength,
        agility,
        vitality,
        energy,
        max_hp,
        max_qi,
        max_stamina,
        hp,
        qi,
        stamina,
    ) in rows
    {
        assert_eq!(
            (strength, agility, vitality, energy),
            (10, 10, 10, 10),
            "revision {revision}: thuộc tính phải về gốc, không giữ rác 40/16/72/20"
        );
        assert_eq!(
            (max_hp, max_qi, max_stamina),
            (
                expected.max_hp as i64,
                expected.max_qi as i64,
                expected.max_stamina as i64
            ),
            "revision {revision}: trần chỉ số phải tính lại từ thuộc tính"
        );
        assert!(
            hp <= max_hp && qi <= max_qi && stamina <= max_stamina,
            "revision {revision}: lượng hiện tại vượt trần ({hp}/{max_hp}, {qi}/{max_qi}, \
             {stamina}/{max_stamina}) — rewind sẽ trả về chỉ số vô lý"
        );
    }
}

/// Nhân vật đã tiêu điểm hợp lệ **không** được bị đặt lại: migration chỉ sửa dấu vân
/// tay hỏng, nếu không thì mọi lần nâng schema sau này sẽ xoá sạch công sức cộng điểm.
#[tokio::test]
async fn upgrade_leaves_healthy_attribute_allocation_untouched() {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    let save_id = SaveId::new("save_m1_seed_001").unwrap();
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    seed_legacy_save(&db_path);

    let backend =
        DatabaseCoordinatorBackend::new(paths.clone(), Arc::new(MockAiProvider::new()) as Arc<_>);
    backend.load_save(save_id.clone()).await.unwrap();

    // Người chơi tiêu hết 5 điểm vào Sức mạnh qua đúng đường production.
    use your_truyen::domain::attributes::AttributeKind;
    backend
        .spend_attribute_point(save_id.clone(), AttributeKind::Strength, 5)
        .await
        .expect("cộng 5 điểm vào Sức mạnh");

    let conn = Connection::open(&db_path).unwrap();
    let after_spend = live_stats(&conn, "player_1");
    assert_eq!(after_spend[10], 15, "Sức mạnh phải là 15 sau khi cộng 5");
    assert_eq!(after_spend[14], 0, "phải tiêu hết điểm");
    drop(conn);

    // Mở lại (chạy lại migration) không được xoá 15 điểm Sức mạnh.
    backend.load_save(save_id.clone()).await.unwrap();
    let conn = Connection::open(&db_path).unwrap();
    let after_reload = live_stats(&conn, "player_1");
    assert_eq!(
        after_reload[10], 15,
        "nâng schema lại không được đặt lại thuộc tính đã cộng"
    );
    assert_eq!(
        after_reload[6],
        your_truyen::domain::attributes::derive(
            your_truyen::domain::attributes::Attributes::new(15, 10, 10, 10),
            1
        )
        .attack as i64,
        "attack phải phản ánh Sức mạnh mới"
    );
}

/// Chặn tái phát ở mức mã nguồn: mọi đường mở bản lưu trong backend phải đi qua
/// `open_upgraded_connection`, không được gọi `open_save_connection` trực tiếp.
#[test]
fn backend_never_opens_save_without_migrating() {
    let source = include_str!("../src/engine/database_backend.rs");
    assert_eq!(
        source.matches("fn open_upgraded_connection(").count(),
        1,
        "phải có đúng một helper nâng schema dùng chung"
    );
    assert!(
        source.contains("run_migrations(&mut conn)"),
        "helper phải thật sự chạy run_migrations"
    );
    let direct_call_sites = source
        .lines()
        .filter(|line| line.contains("open_save_connection("))
        .count();
    assert_eq!(
        direct_call_sites, 1,
        "chỉ thân helper được gọi `open_save_connection` trực tiếp; \
         hãy dùng `Self::open_upgraded_connection` ở mọi nơi khác"
    );
}
