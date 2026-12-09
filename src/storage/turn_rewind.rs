//! T35 — Tua lại lượt và phân nhánh bản lưu (`.plan/10` T35, `.plan/11` RW01–RW02).
//!
//! Hai thao tác người chơi cần:
//! - `[↻ Thử lại / Sửa hành động]`: quay về trạng thái **trước** một lượt rồi nạp lại
//!   input gốc vào Composer.
//! - `[⑂ Phân nhánh từ lượt này]`: tạo một bản lưu **mới** độc lập tại đúng revision
//!   trước lượt đó, giữ nguyên bản lưu gốc.
//!
//! Nguyên tắc thiết kế (bất biến #9 của `.agent/rules/game-tutien-core.md`):
//! - Snapshot được chụp **ngoài** `BEGIN IMMEDIATE` để không giữ khoá ghi trong lúc
//!   sao lưu; mọi thay đổi dữ liệu sau đó mới mở transaction ghi.
//! - Bản lưu gốc **không bao giờ** bị sửa: nhánh mới được dựng trong thư mục staging
//!   rồi `rename` nguyên tử sang thư mục đích.
//! - `operation_id` bảo đảm bấm đúp không sinh hai bản lưu.
//!
//! Vì sao tua lại bằng "chép DB rồi dựng lại bảng live" thay vì phát lại patch:
//! `snapshot_reader` đã ghi rõ mọi bảng `*_by_revision` là bất biến theo revision, nên
//! đọc thẳng tại `revision_before` là đủ và không thể lệch. Phát lại `CanonicalPatch`
//! ngược lại sẽ phải xử lý mọi phép `MAX(0, MIN(max, x + d))` — không khả nghịch.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, TransactionBehavior};

use crate::domain::action::{InputSegment, SegmentKind, SegmentOrigin};
use crate::domain::ids::{EntityId, Revision, SaveId};
use crate::storage::connection::open_save_connection;
use crate::storage::migrations::calculate_sha256;
use crate::storage::snapshots::{self, SNAPSHOT_DB_FILE, SnapshotError};

/// Giá trị `save_meta.branch_kind` cho nhánh sinh ra từ một lượt đã chơi (`.plan/26` §5).
pub const BRANCH_KIND_BEFORE_TURN_CHOICE: &str = "before_turn_choice";

/// Khoá `world_settings` lưu `operation_id` của lần tạo nhánh, dùng để chống bấm đúp.
pub const BRANCH_OPERATION_SETTING: &str = "branch_operation_id";

#[derive(Debug, thiserror::Error)]
pub enum RewindError {
    #[error("lỗi SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("lỗi I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("lỗi snapshot: {0}")]
    Snapshot(#[from] SnapshotError),
    #[error("lỗi kết nối: {0}")]
    Connection(#[from] crate::storage::connection::ConnectionError),
    #[error("không tìm thấy lượt {0} trong bản lưu")]
    TurnNotFound(i64),
    #[error("revision không hợp lệ: {0}")]
    InvalidRevision(i64),
    #[error("bản lưu đích đã tồn tại: {0}")]
    DestinationExists(String),
    #[error("bản lưu gốc không có save_meta")]
    SaveMetaMissing,
    #[error("không tìm thấy nội dung người chơi của lượt {0}")]
    InputNotFound(i64),
    #[error("lỗi đánh chỉ mục tri thức: {0}")]
    Knowledge(#[from] crate::engine::knowledge::KnowledgeError),
    #[error("lỗi nâng cấp schema: {0}")]
    Migration(#[from] crate::storage::migrations::MigrationError),
}

/// Vị trí một lượt trong lịch sử commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RewindTarget {
    pub turn_id: i64,
    /// Revision **trước** khi lượt này commit — đây là điểm nhánh.
    pub revision_before: Revision,
    pub revision_after: Revision,
}

/// Đọc `revision_before`/`revision_after` của một lượt.
pub fn read_rewind_target(conn: &Connection, turn_id: i64) -> Result<RewindTarget, RewindError> {
    let (before, after) = conn
        .query_row(
            "SELECT revision_before, revision_after FROM turn_commits WHERE turn_id = ?1;",
            [turn_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => RewindError::TurnNotFound(turn_id),
            other => RewindError::Sqlite(other),
        })?;

    Ok(RewindTarget {
        turn_id,
        revision_before: Revision::try_from(before)
            .map_err(|_| RewindError::InvalidRevision(before))?,
        revision_after: Revision::try_from(after)
            .map_err(|_| RewindError::InvalidRevision(after))?,
    })
}

/// Yêu cầu tạo một bản lưu nhánh từ một lượt đã chơi.
pub struct BranchRequest<'a> {
    /// Đường dẫn `world.sqlite` của bản lưu gốc (chỉ đọc).
    pub source_db_path: &'a Path,
    pub source_save_id: &'a SaveId,
    pub turn_id: i64,
    pub new_save_id: &'a SaveId,
    /// Thư mục bản lưu mới, ví dụ `<data_root>/saves/<save_id>`.
    pub final_dir: &'a Path,
    /// Thư mục staging cùng ổ đĩa với `final_dir`.
    pub staging_dir: &'a Path,
    /// Thư mục chứa snapshot của bản lưu gốc tại `revision_before`.
    pub snapshot_dir: &'a Path,
    pub operation_id: &'a str,
    /// Tiêu đề mới; `None` thì giữ nguyên `world_settings.world_name`.
    pub new_title: Option<&'a str>,
    pub now_iso: &'a str,
}

/// Kết quả tạo nhánh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchOutcome {
    pub new_save_id: SaveId,
    pub new_db_path: PathBuf,
    pub revision: Revision,
    pub turn_counter: u64,
    /// `false` khi `operation_id` trùng với lần tạo trước — bấm đúp không sinh save thứ hai.
    pub created: bool,
}

/// Tạo bản lưu nhánh mới tại `revision_before` của `turn_id`.
///
/// Trình tự: kiểm idempotency → đọc `revision_before` → chụp snapshot **ngoài**
/// transaction ghi → chép snapshot vào staging → tua lại bảng live trong
/// `BEGIN IMMEDIATE` → `integrity_check` → `wal_checkpoint(TRUNCATE)` → `rename`.
pub fn create_branch_save(req: &BranchRequest<'_>) -> Result<BranchOutcome, RewindError> {
    let final_db = req.final_dir.join(SNAPSHOT_DB_FILE);

    // 1. Idempotency: bấm đúp (hoặc retry sau crash) không được sinh hai bản lưu.
    if final_db.exists() {
        if read_branch_operation(&final_db)?.as_deref() == Some(req.operation_id) {
            let (revision, turn_counter) = read_save_position(&final_db)?;
            return Ok(BranchOutcome {
                new_save_id: req.new_save_id.clone(),
                new_db_path: final_db,
                revision,
                turn_counter,
                created: false,
            });
        }
        return Err(RewindError::DestinationExists(
            final_db.display().to_string(),
        ));
    }

    // 2. Đọc vị trí nhánh từ bản lưu gốc — chỉ đọc, không mở transaction ghi.
    let source = Connection::open_with_flags(req.source_db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let target = read_rewind_target(&source, req.turn_id)?;
    let lineage_root: String = source
        .query_row("SELECT lineage_root_id FROM save_meta LIMIT 1;", [], |r| {
            r.get(0)
        })
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => RewindError::SaveMetaMissing,
            other => RewindError::Sqlite(other),
        })?;

    // 3. Snapshot **ngoài** `BEGIN IMMEDIATE` (bất biến #9).
    snapshots::create_snapshot(
        &source,
        req.source_save_id,
        target.revision_before.as_u64(),
        req.snapshot_dir,
        req.now_iso,
    )?;
    drop(source);

    // 4. Dựng bản sao trong staging; bản lưu gốc không bị đụng tới.
    if req.staging_dir.exists() {
        fs::remove_dir_all(req.staging_dir)?;
    }
    fs::create_dir_all(req.staging_dir)?;
    let guard = StagingGuard::new(req.staging_dir);
    let staging_db = req.staging_dir.join(SNAPSHOT_DB_FILE);
    fs::copy(req.snapshot_dir.join(SNAPSHOT_DB_FILE), &staging_db)?;

    // 5. Tua lại trong một transaction ghi duy nhất.
    let mut conn = open_save_connection(&staging_db)?;
    // Snapshot nguồn có thể được tạo bởi phiên bản app cũ hơn; nâng schema trước khi ghi.
    crate::storage::migrations::run_migrations(&mut conn)?;
    let (revision, turn_counter) = rewind_to(
        &mut conn,
        &target,
        req.source_save_id,
        req.new_save_id,
        &lineage_root,
        req.operation_id,
        req.new_title,
        req.now_iso,
    )?;

    // 6. Không bao giờ công bố DB hỏng.
    snapshots::integrity_check(&conn)?;
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    drop(conn);

    // 7. Phát hành nguyên tử.
    if let Some(parent) = req.final_dir.parent() {
        fs::create_dir_all(parent)?;
    }
    if req.final_dir.exists() {
        return Err(RewindError::DestinationExists(
            req.final_dir.display().to_string(),
        ));
    }
    fs::rename(req.staging_dir, req.final_dir)?;
    guard.commit();

    Ok(BranchOutcome {
        new_save_id: req.new_save_id.clone(),
        new_db_path: final_db,
        revision,
        turn_counter,
        created: true,
    })
}

/// Nội dung người chơi của một lượt, đủ để nạp lại Composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryInput {
    pub turn_id: i64,
    pub text: String,
    pub segments: Vec<InputSegment>,
}

/// Đọc lại input gốc của một lượt để trả về Composer (RW01).
///
/// `input_segments` không lưu `target_ids` nên trường đó được dựng rỗng — người chơi
/// vẫn thấy đúng loại đoạn, người nói và nội dung.
pub fn retry_turn_input(conn: &Connection, turn_id: i64) -> Result<RetryInput, RewindError> {
    let request_id: String = conn
        .query_row(
            "SELECT request_id FROM turn_commits WHERE turn_id = ?1;",
            [turn_id],
            |r| r.get(0),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => RewindError::TurnNotFound(turn_id),
            other => RewindError::Sqlite(other),
        })?;

    let text: String = conn
        .query_row(
            "SELECT content FROM messages
             WHERE turn_id = ?1 AND role = 'player'
             ORDER BY message_id LIMIT 1;",
            [turn_id],
            |r| r.get(0),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => RewindError::InputNotFound(turn_id),
            other => RewindError::Sqlite(other),
        })?;

    let mut stmt = conn.prepare(
        "SELECT segment_id, kind, actor_id, channel, text, origin, targets
         FROM input_segments WHERE request_id = ?1 ORDER BY ordinal;",
    )?;
    let rows = stmt.query_map([&request_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
        ))
    })?;

    let mut segments = Vec::new();
    for row in rows {
        let (id, kind, actor_id, channel, seg_text, origin, targets_json) = row?;
        segments.push(InputSegment {
            id,
            kind: parse_segment_kind(&kind),
            actor_id: actor_id.and_then(|a| EntityId::try_from(a).ok()),
            target_ids: parse_target_ids(&targets_json),
            channel,
            text: seg_text,
            origin: parse_segment_origin(&origin),
        });
    }

    Ok(RetryInput {
        turn_id,
        text,
        segments,
    })
}

fn parse_segment_kind(raw: &str) -> SegmentKind {
    serde_json::from_value(serde_json::Value::String(raw.to_string()))
        .unwrap_or(SegmentKind::AutoDetect)
}

fn parse_segment_origin(raw: &str) -> SegmentOrigin {
    serde_json::from_value(serde_json::Value::String(raw.to_string()))
        .unwrap_or(SegmentOrigin::AutoDetected)
}

/// Đọc mảng JSON `targets` đã lưu; dữ liệu hỏng/rỗng coi như không nhắm tới ai
/// (`0001` cũ không có cột này nên dòng cũ luôn là `[]`).
fn parse_target_ids(raw: &str) -> Vec<EntityId> {
    serde_json::from_str::<Vec<String>>(raw)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|t| EntityId::try_from(t).ok())
        .collect()
}

fn read_branch_operation(db_path: &Path) -> Result<Option<String>, RewindError> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let value: Option<String> = conn
        .query_row(
            "SELECT setting_value FROM world_settings WHERE setting_key = ?1;",
            [BRANCH_OPERATION_SETTING],
            |r| r.get(0),
        )
        .ok();
    Ok(value)
}

fn read_save_position(db_path: &Path) -> Result<(Revision, u64), RewindError> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let (revision, turn_counter): (i64, i64) = conn.query_row(
        "SELECT revision, turn_counter FROM save_meta LIMIT 1;",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((
        Revision::try_from(revision).map_err(|_| RewindError::InvalidRevision(revision))?,
        turn_counter.max(0) as u64,
    ))
}

/// Một dòng `character_stats_by_revision`: `(character_id, hp, max_hp, qi, max_qi,
/// stamina, max_stamina, attack, defense, accuracy, evasion, cultivation_progress,
/// strength, agility, vitality, energy, unspent_points)`.
type StatRow = (
    String,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
);

/// Dựng lại toàn bộ trạng thái **live** tại `target.revision_before` và cắt lịch sử.
///
/// 8 tham số là chủ ý: hàm này chỉ được gọi từ `create_branch_save` và mọi tham số
/// đều là dữ liệu định danh bắt buộc, gom vào struct chỉ làm rối chỗ gọi.
#[allow(clippy::too_many_arguments)]
fn rewind_to(
    conn: &mut Connection,
    target: &RewindTarget,
    source_save_id: &SaveId,
    new_save_id: &SaveId,
    lineage_root: &str,
    operation_id: &str,
    new_title: Option<&str>,
    now_iso: &str,
) -> Result<(Revision, u64), RewindError> {
    let rev = target.revision_before.as_u64() as i64;
    let turn_id = target.turn_id;

    // Cột stat "legacy" (0001) không có trong `character_stats_by_revision` (0003) và
    // không bao giờ đổi sau bootstrap, nên phải giữ lại từ bản live trước khi xoá.
    let legacy_stats = read_legacy_stats(conn)?;
    let live_documents = read_live_documents(conn)?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Cho phép xoá/nạp lại theo thứ tự tuỳ ý; FK được kiểm một lần lúc commit.
    tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;

    // ---- 1. Cắt lịch sử lượt (con trước, cha sau) ----
    // Nhánh "trước lựa chọn của lượt N" giữ các lượt < N và bỏ chính lượt N.
    // Chỉ mục FTS của event phải bị cắt **trước** `events`: `events_fts` là bảng FTS5
    // thường (0016), xóa `events` không đụng tới nó, nên nếu bỏ bước này thì nhánh mới
    // vẫn "nhớ" những sự kiện đã bị cắt và RAG sẽ trích lại chúng ở lượt sau.
    tx.execute(
        "DELETE FROM events_fts WHERE event_id IN
            (SELECT event_id FROM events WHERE turn_id >= ?1);",
        [turn_id],
    )?;
    tx.execute(
        "DELETE FROM event_entities WHERE event_id IN
            (SELECT event_id FROM events WHERE turn_id >= ?1);",
        [turn_id],
    )?;
    tx.execute("DELETE FROM events WHERE turn_id >= ?1;", [turn_id])?;
    tx.execute(
        "DELETE FROM narrative_blocks WHERE turn_id >= ?1;",
        [turn_id],
    )?;
    tx.execute("DELETE FROM messages WHERE turn_id >= ?1;", [turn_id])?;
    tx.execute(
        "DELETE FROM input_segments WHERE request_id IN
            (SELECT request_id FROM turn_commits WHERE turn_id >= ?1);",
        [turn_id],
    )?;
    tx.execute(
        "DELETE FROM ai_exchanges WHERE attempt_id IN
            (SELECT attempt_id FROM turn_attempts WHERE turn_id >= ?1);",
        [turn_id],
    )?;
    tx.execute("DELETE FROM turn_attempts WHERE turn_id >= ?1;", [turn_id])?;
    tx.execute("DELETE FROM turn_commits WHERE turn_id >= ?1;", [turn_id])?;
    // Lượt hỏng/chưa commit cũng nằm sau điểm nhánh.
    tx.execute(
        "DELETE FROM attempt_journal WHERE request_id NOT IN
            (SELECT request_id FROM turn_commits);",
        [],
    )?;
    tx.execute(
        "DELETE FROM requests WHERE request_id NOT IN
            (SELECT request_id FROM turn_commits);",
        [],
    )?;

    // ---- 2. Cắt lịch sử theo revision (bảng con trước `world_state_revisions`) ----
    for table in [
        "turn_events_by_revision",
        "timeline_events",
        "timeline_reservations",
        "rng_slots",
        "encounter_opportunities",
        "inventory_stacks",
        "currency_accounts",
        "cultivation_state",
        "quests",
        "relationships",
        "status_effects",
        "shop_stock_by_revision",
        "world_locations_by_revision",
        "world_edges_by_revision",
        "characters_by_revision",
        "character_stats_by_revision",
        "documents_by_revision",
        "character_profiles_by_revision",
        "character_abilities",
        "ability_slots",
        "capability_facts",
    ] {
        // `table` là hằng chuỗi do mã nguồn cung cấp, không phải dữ liệu người dùng.
        tx.execute(&format!("DELETE FROM {table} WHERE revision > ?1;"), [rev])?;
    }
    tx.execute(
        "DELETE FROM threat_instances WHERE spawned_at_revision > ?1;",
        [rev],
    )?;
    tx.execute("DELETE FROM save_revisions WHERE revision > ?1;", [rev])?;
    tx.execute(
        "DELETE FROM world_state_revisions WHERE revision > ?1;",
        [rev],
    )?;

    // ---- 3. Dựng lại bảng live từ ảnh chụp tại `revision_before` ----
    tx.execute("DELETE FROM character_stats;", [])?;
    tx.execute("DELETE FROM characters;", [])?;
    tx.execute("DELETE FROM location_edges;", [])?;
    tx.execute("DELETE FROM locations;", [])?;

    tx.execute(
        "INSERT INTO locations (location_id, name, description, danger_level, danger_class)
         SELECT location_id, name, description, danger_level,
                COALESCE(danger_class,
                         CASE WHEN danger_level <= 0 THEN 'safe'
                              WHEN danger_level < 5 THEN 'mixed'
                              ELSE 'dangerous' END)
         FROM world_locations_by_revision WHERE revision = ?1;",
        [rev],
    )?;
    tx.execute(
        "INSERT INTO location_edges
            (from_location_id, to_location_id, travel_time_ms, is_bidirectional, description)
         SELECT from_location_id, to_location_id, travel_time_ms, is_bidirectional, description
         FROM world_edges_by_revision WHERE revision = ?1;",
        [rev],
    )?;
    tx.execute(
        "INSERT INTO characters
            (character_id, role, location_id, actual_life_state, known_life_status, is_heaven_enemy)
         SELECT character_id, role, location_id, actual_life_state, known_life_status,
                COALESCE(is_heaven_enemy, 0)
         FROM characters_by_revision WHERE revision = ?1;",
        [rev],
    )?;

    // `character_stats` có 22 cột, `character_stats_by_revision` chỉ có 18 (thiếu 5 cột
    // legacy `physical_*`/`speed` được hồi từ bản live).
    let mut stmt = tx.prepare(
        "SELECT character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
                attack, defense, accuracy, evasion, cultivation_progress,
                strength, agility, vitality, energy, unspent_points
         FROM character_stats_by_revision WHERE revision = ?1;",
    )?;
    let stat_rows: Vec<StatRow> = stmt
        .query_map([rev], |r| {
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
                r.get(11)?,
                r.get(12)?,
                r.get(13)?,
                r.get(14)?,
                r.get(15)?,
                r.get(16)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    drop(stmt);

    for row in stat_rows {
        let legacy = legacy_stats.get(&row.0).copied().unwrap_or_default();
        tx.execute(
            "INSERT INTO character_stats
                (character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
                 physical_atk, spiritual_atk, physical_def, spiritual_def, speed,
                 attack, defense, accuracy, evasion, cultivation_progress,
                 strength, agility, vitality, energy, unspent_points)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                     ?18, ?19, ?20, ?21, ?22);",
            rusqlite::params![
                row.0, row.1, row.2, row.3, row.4, row.5, row.6, legacy.0, legacy.1, legacy.2,
                legacy.3, legacy.4, row.7, row.8, row.9, row.10, row.11, row.12, row.13, row.14,
                row.15, row.16,
            ],
        )?;
    }

    // Hồ sơ nhân vật: dựng lại đúng trạng thái tại `rev`. Bảng live bị xoá sạch rồi nạp
    // lại từ ảnh chụp; nhân vật chưa từng sửa hồ sơ nhận bản tối thiểu giống backfill 0009.
    // Giữ bản live là sai: sửa hồ sơ **sau** `rev` sẽ rò ngược vào nhánh (RW01).
    tx.execute("DELETE FROM character_profiles;", [])?;
    tx.execute(
        "INSERT INTO character_profiles
            (character_id, height_mm, weight_g, physique, personality, origin, background, updated_at)
         SELECT p.character_id, p.height_mm, p.weight_g, p.physique, p.personality,
                p.origin, p.background, ?2
         FROM character_profiles_by_revision p
         WHERE p.revision = (SELECT MAX(q.revision) FROM character_profiles_by_revision q
                             WHERE q.character_id = p.character_id AND q.revision <= ?1)
           AND p.character_id IN (SELECT character_id FROM characters);",
        rusqlite::params![rev, now_iso],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO character_profiles (character_id, background, updated_at)
         SELECT character_id, '', ?1 FROM characters;",
        [now_iso],
    )?;

    // Thời gian trong truyện là trạng thái live duy nhất của `world_settings` bị đổi mỗi lượt.
    tx.execute(
        "UPDATE world_settings
         SET setting_value = CAST((SELECT game_time_ms FROM world_state_revisions WHERE revision = ?1) AS TEXT)
         WHERE setting_key = 'game_time_ms'
           AND EXISTS (SELECT 1 FROM world_state_revisions WHERE revision = ?1);",
        [rev],
    )?;

    // Tài liệu: chỉ bị đổi bởi nhập lore, nên dựng lại từ ảnh chụp tại `rev`.
    rewind_documents(&tx, rev, &live_documents)?;

    // Dọn entity mồ côi của nhân vật sinh ra sau điểm nhánh.
    tx.execute(
        "DELETE FROM entity_documents WHERE entity_id IN
            (SELECT entity_id FROM entities
             WHERE kind IN ('character', 'npc')
               AND entity_id NOT IN (SELECT character_id FROM characters));",
        [],
    )?;
    tx.execute(
        "DELETE FROM entities
         WHERE kind IN ('character', 'npc')
           AND entity_id NOT IN (SELECT character_id FROM characters);",
        [],
    )?;
    tx.execute(
        "DELETE FROM event_entities WHERE entity_id NOT IN (SELECT entity_id FROM entities);",
        [],
    )?;

    // ---- 4. Ghi vị trí mới của bản lưu nhánh ----
    let turn_counter: i64 = tx.query_row(
        "SELECT COALESCE(MAX(turn_id), 0) FROM turn_commits;",
        [],
        |r| r.get(0),
    )?;

    // `requests.save_id` tham chiếu `save_meta.save_id`; đổi chủ sở hữu trước khi đổi id.
    tx.execute("UPDATE requests SET save_id = ?1;", [new_save_id.as_str()])?;
    tx.execute(
        "UPDATE attempt_journal SET save_id = ?1;",
        [new_save_id.as_str()],
    )?;
    tx.execute(
        "UPDATE save_meta
         SET save_id = ?1, revision = ?2, turn_counter = ?3, updated_at = ?4,
             lineage_root_id = ?5, parent_save_id = ?6, parent_revision = ?2,
             parent_turn_id = ?7, branch_kind = ?8, branch_note = ?9
         WHERE rowid = (SELECT MIN(rowid) FROM save_meta);",
        rusqlite::params![
            new_save_id.as_str(),
            rev,
            turn_counter,
            now_iso,
            lineage_root,
            source_save_id.as_str(),
            turn_id,
            BRANCH_KIND_BEFORE_TURN_CHOICE,
            format!("Phân nhánh từ lượt {turn_id} của bản lưu gốc"),
        ],
    )?;

    tx.execute(
        "INSERT INTO world_settings (setting_key, setting_value) VALUES (?1, ?2)
         ON CONFLICT(setting_key) DO UPDATE SET setting_value = excluded.setting_value;",
        rusqlite::params![BRANCH_OPERATION_SETTING, operation_id],
    )?;

    if let Some(title) = new_title {
        tx.execute(
            "INSERT INTO world_settings (setting_key, setting_value) VALUES ('world_name', ?1)
             ON CONFLICT(setting_key) DO UPDATE SET setting_value = excluded.setting_value;",
            [title],
        )?;
    }

    tx.commit()?;

    Ok((
        Revision::try_from(rev).map_err(|_| RewindError::InvalidRevision(rev))?,
        turn_counter.max(0) as u64,
    ))
}

type LegacyStats = (i64, i64, i64, i64, i64);

fn read_legacy_stats(conn: &Connection) -> Result<HashMap<String, LegacyStats>, RewindError> {
    let mut stmt = conn.prepare(
        "SELECT character_id, physical_atk, spiritual_atk, physical_def, spiritual_def, speed
         FROM character_stats;",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?),
        ))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        let (id, stats) = row?;
        out.insert(id, stats);
    }
    Ok(out)
}

fn read_live_documents(
    conn: &Connection,
) -> Result<HashMap<String, (String, String)>, RewindError> {
    let mut stmt = conn.prepare("SELECT path, document_id, content FROM documents;")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            (r.get::<_, String>(1)?, r.get::<_, String>(2)?),
        ))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        let (path, value) = row?;
        out.insert(path, value);
    }
    Ok(out)
}

fn rewind_documents(
    tx: &rusqlite::Transaction<'_>,
    rev: i64,
    live: &HashMap<String, (String, String)>,
) -> Result<(), RewindError> {
    let mut stmt =
        tx.prepare("SELECT path, content FROM documents_by_revision WHERE revision = ?1;")?;
    let rows = stmt.query_map([rev], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut snapshot = HashMap::new();
    for row in rows {
        let (path, content) = row?;
        snapshot.insert(path, content);
    }
    drop(stmt);

    for (path, (document_id, content)) in live {
        match snapshot.get(path) {
            None => {
                tx.execute(
                    "DELETE FROM entity_documents WHERE document_id = ?1;",
                    [document_id],
                )?;
                tx.execute(
                    "DELETE FROM documents WHERE document_id = ?1;",
                    [document_id],
                )?;
                tx.execute(
                    "DELETE FROM documents_fts WHERE document_id = ?1;",
                    [document_id],
                )?;
            }
            Some(expected) if expected != content => {
                tx.execute(
                    "UPDATE documents SET content = ?1, sha256 = ?2 WHERE document_id = ?3;",
                    rusqlite::params![expected, calculate_sha256(expected), document_id],
                )?;
                // `documents_fts` là bảng FTS5 thường (0016) nên phải đánh lại chỉ mục
                // bằng nội dung của nhánh; nếu không, RAG vẫn trích bản lore đã bị bỏ.
                // `documents.title` luôn bằng `path` (bootstrap gán `?2` cho cả hai).
                crate::engine::knowledge::index_document(tx, document_id, rev, path, expected)?;
            }
            Some(_) => {}
        }
    }

    Ok(())
}

/// Dọn thư mục staging nếu quá trình dựng nhánh thất bại giữa đường.
pub(crate) struct StagingGuard<'a> {
    path: &'a Path,
    committed: bool,
}

impl<'a> StagingGuard<'a> {
    pub(crate) fn new(path: &'a Path) -> Self {
        Self {
            path,
            committed: false,
        }
    }

    pub(crate) fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for StagingGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_dir_all(self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::migrations::run_migrations;
    use tempfile::TempDir;

    fn now() -> &'static str {
        "2026-01-01T00:00:00Z"
    }

    fn save_id(raw: &str) -> SaveId {
        SaveId::try_from(raw.to_string()).expect("save id hợp lệ")
    }

    /// Dựng một bản lưu tối thiểu ở revision 1 rồi chạy 2 lượt để có lịch sử.
    fn seed_save(dir: &Path) -> PathBuf {
        let db_path = dir.join(SNAPSHOT_DB_FILE);
        let mut conn = open_save_connection(&db_path).expect("mở DB");
        run_migrations(&mut conn).expect("migrate");

        conn.execute_batch(
            "INSERT INTO save_meta (save_id, schema_version, revision, turn_counter, created_at,
                                    updated_at, lineage_root_id, branch_kind)
             VALUES ('save_src_001', 10, 1, 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z',
                     'save_src_001', 'root');
             INSERT INTO world_settings (setting_key, setting_value) VALUES
                ('world_name', 'Truyện gốc'),
                ('game_time_ms', '1000');
             INSERT INTO save_revisions (revision, committed_at, summary) VALUES (1, '2026-01-01T00:00:00Z', 'Khởi tạo');
             INSERT INTO world_state_revisions (revision, game_time_ms) VALUES (1, 1000);
             INSERT INTO entities (entity_id, kind, name, description) VALUES
                ('world', 'world', 'Thế giới', ''),
                ('player_1', 'character', 'Người chơi', ''),
                ('loc_a', 'location', 'Sân', ''),
                ('loc_b', 'location', 'Rừng', '');
             INSERT INTO locations (location_id, name, description, danger_level, danger_class) VALUES
                ('loc_a', 'Sân', '', 0, 'safe'),
                ('loc_b', 'Rừng', '', 6, 'dangerous');
             INSERT INTO location_edges (from_location_id, to_location_id, travel_time_ms, is_bidirectional)
                VALUES ('loc_a', 'loc_b', 1000, 1);
             INSERT INTO characters (character_id, role, location_id, actual_life_state, known_life_status)
                VALUES ('player_1', 'player', 'loc_a', 'alive', 'alive');
             INSERT INTO character_stats (character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
                    physical_atk, spiritual_atk, physical_def, spiritual_def, speed,
                    attack, defense, accuracy, evasion, cultivation_progress,
                    strength, agility, vitality, energy, unspent_points)
                VALUES ('player_1', 100, 100, 50, 50, 80, 80, 5, 5, 3, 3, 10, 10, 6, 90, 10, 0,
                        10, 10, 10, 10, 0);
             INSERT INTO character_profiles (character_id, background, updated_at)
                VALUES ('player_1', 'mồ côi', '1970-01-01T00:00:00Z');
             INSERT INTO character_profiles_by_revision (revision, character_id, background)
                VALUES (1, 'player_1', 'mồ côi');
             INSERT INTO documents (document_id, path, title, content, sha256) VALUES
                ('doc_world_knowledge_md', 'world/knowledge.md', 'world/knowledge.md', 'tri thức gốc', 'x');
             INSERT INTO world_locations_by_revision (revision, location_id, name, description, danger_level)
                SELECT 1, location_id, name, description, danger_level FROM locations;
             INSERT INTO world_edges_by_revision (revision, from_location_id, to_location_id, travel_time_ms, is_bidirectional, description)
                SELECT 1, from_location_id, to_location_id, travel_time_ms, is_bidirectional, description FROM location_edges;
             INSERT INTO characters_by_revision (revision, character_id, role, location_id, actual_life_state, known_life_status)
                SELECT 1, character_id, role, location_id, actual_life_state, known_life_status FROM characters;
             INSERT INTO character_stats_by_revision (revision, character_id, hp, max_hp, qi, max_qi, stamina, max_stamina, attack, defense, accuracy, evasion, cultivation_progress, strength, agility, vitality, energy, unspent_points)
                SELECT 1, character_id, hp, max_hp, qi, max_qi, stamina, max_stamina, attack, defense, accuracy, evasion, cultivation_progress, strength, agility, vitality, energy, unspent_points FROM character_stats;
             INSERT INTO documents_by_revision (revision, path, content) VALUES (1, 'world/knowledge.md', 'tri thức gốc');",
        )
        .expect("seed revision 1");

        // Lượt 1: rev 1 -> 2, người chơi đi sang loc_b.
        conn.execute_batch(
            "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind, expected_base_revision, status, committed_revision, created_at)
                VALUES ('req_1', 'save_src_001', x'00', 'gameplay', 1, 'committed', 2, '2026-01-01T00:00:01Z');
             INSERT INTO turn_commits (turn_id, revision_before, revision_after, request_id, committed_at, canonical_receipt_json, canonical_patch_json)
                VALUES (1, 1, 2, 'req_1', '2026-01-01T00:00:01Z', '{}', '{}');
             INSERT INTO messages (message_id, turn_id, role, content, created_at)
                VALUES ('msg_1_player', 1, 'player', 'đi vào rừng', '2026-01-01T00:00:01Z');
             INSERT INTO input_segments (segment_id, request_id, ordinal, kind, actor_id, channel, text, origin)
                VALUES ('seg_1_0', 'req_1', 0, 'action', 'player_1', NULL, 'đi vào rừng', 'user_tagged');
             INSERT INTO save_revisions (revision, committed_at, request_id, turn_id, summary)
                VALUES (2, '2026-01-01T00:00:01Z', 'req_1', 1, 'Đi vào rừng');
             INSERT INTO world_state_revisions (revision, game_time_ms) VALUES (2, 2000);
             UPDATE save_meta SET revision = 2, turn_counter = 1;
             UPDATE world_settings SET setting_value = '2000' WHERE setting_key = 'game_time_ms';
             UPDATE characters SET location_id = 'loc_b';
             UPDATE character_stats SET hp = 70;
             INSERT INTO world_locations_by_revision (revision, location_id, name, description, danger_level)
                SELECT 2, location_id, name, description, danger_level FROM locations;
             INSERT INTO world_edges_by_revision (revision, from_location_id, to_location_id, travel_time_ms, is_bidirectional, description)
                SELECT 2, from_location_id, to_location_id, travel_time_ms, is_bidirectional, description FROM location_edges;
             INSERT INTO characters_by_revision (revision, character_id, role, location_id, actual_life_state, known_life_status)
                SELECT 2, character_id, role, location_id, actual_life_state, known_life_status FROM characters;
             INSERT INTO character_stats_by_revision (revision, character_id, hp, max_hp, qi, max_qi, stamina, max_stamina, attack, defense, accuracy, evasion, cultivation_progress, strength, agility, vitality, energy, unspent_points)
                SELECT 2, character_id, hp, max_hp, qi, max_qi, stamina, max_stamina, attack, defense, accuracy, evasion, cultivation_progress, strength, agility, vitality, energy, unspent_points FROM character_stats;
             INSERT INTO documents_by_revision (revision, path, content) VALUES (2, 'world/knowledge.md', 'tri thức gốc');",
        )
        .expect("seed lượt 1");

        // Lượt 2: rev 2 -> 3, thêm NPC và đổi tài liệu.
        conn.execute_batch(
            "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind, expected_base_revision, status, committed_revision, created_at)
                VALUES ('req_2', 'save_src_001', x'01', 'gameplay', 2, 'committed', 3, '2026-01-01T00:00:02Z');
             INSERT INTO turn_commits (turn_id, revision_before, revision_after, request_id, committed_at, canonical_receipt_json, canonical_patch_json)
                VALUES (2, 2, 3, 'req_2', '2026-01-01T00:00:02Z', '{}', '{}');
             INSERT INTO messages (message_id, turn_id, role, content, created_at)
                VALUES ('msg_2_player', 2, 'player', 'nói chuyện', '2026-01-01T00:00:02Z');",
        )
        .expect("seed lượt 2 phần đầu");
        // Dùng tham số thay vì nhúng JSON vào raw string để dấu ngoặc kép không đóng chuỗi.
        conn.execute(
            "INSERT INTO input_segments (segment_id, request_id, ordinal, kind, actor_id, channel, text, origin, targets)
             VALUES ('seg_2_0', 'req_2', 0, 'dialogue', 'player_1', 'speech', 'nói chuyện', 'user_tagged', ?1);",
            [r#"["npc_1"]"#],
        )
        .expect("seed segment lượt 2");
        conn.execute_batch(
            "INSERT INTO save_revisions (revision, committed_at, request_id, turn_id, summary)
                VALUES (3, '2026-01-01T00:00:02Z', 'req_2', 2, 'Nói chuyện');
             INSERT INTO world_state_revisions (revision, game_time_ms) VALUES (3, 3000);
             UPDATE save_meta SET revision = 3, turn_counter = 2;
             UPDATE world_settings SET setting_value = '3000' WHERE setting_key = 'game_time_ms';
             INSERT INTO entities (entity_id, kind, name, description) VALUES ('npc_1', 'character', 'Lão Trần', '');
             INSERT INTO characters (character_id, role, location_id, actual_life_state, known_life_status)
                VALUES ('npc_1', 'npc', 'loc_b', 'alive', 'alive');
             INSERT INTO character_stats (character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
                    physical_atk, spiritual_atk, physical_def, spiritual_def, speed,
                    attack, defense, accuracy, evasion, cultivation_progress,
                    strength, agility, vitality, energy, unspent_points)
                VALUES ('npc_1', 40, 40, 0, 0, 20, 20, 2, 0, 1, 0, 5, 2, 1, 85, 5, 0,
                        10, 10, 10, 10, 0);
             UPDATE documents SET content = 'tri thức mới', sha256 = 'y' WHERE path = 'world/knowledge.md';
             INSERT INTO world_locations_by_revision (revision, location_id, name, description, danger_level)
                SELECT 3, location_id, name, description, danger_level FROM locations;
             INSERT INTO world_edges_by_revision (revision, from_location_id, to_location_id, travel_time_ms, is_bidirectional, description)
                SELECT 3, from_location_id, to_location_id, travel_time_ms, is_bidirectional, description FROM location_edges;
             INSERT INTO characters_by_revision (revision, character_id, role, location_id, actual_life_state, known_life_status)
                SELECT 3, character_id, role, location_id, actual_life_state, known_life_status FROM characters;
             INSERT INTO character_stats_by_revision (revision, character_id, hp, max_hp, qi, max_qi, stamina, max_stamina, attack, defense, accuracy, evasion, cultivation_progress, strength, agility, vitality, energy, unspent_points)
                SELECT 3, character_id, hp, max_hp, qi, max_qi, stamina, max_stamina, attack, defense, accuracy, evasion, cultivation_progress, strength, agility, vitality, energy, unspent_points FROM character_stats;
             INSERT INTO documents_by_revision (revision, path, content) VALUES (3, 'world/knowledge.md', 'tri thức mới');",
        )
        .expect("seed lượt 2");

        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .expect("checkpoint");
        drop(conn);
        db_path
    }

    fn branch_request<'a>(
        source_db: &'a Path,
        source_save: &'a SaveId,
        new_save: &'a SaveId,
        final_dir: &'a Path,
        staging_dir: &'a Path,
        snapshot_dir: &'a Path,
        operation_id: &'a str,
    ) -> BranchRequest<'a> {
        BranchRequest {
            source_db_path: source_db,
            source_save_id: source_save,
            turn_id: 2,
            new_save_id: new_save,
            final_dir,
            staging_dir,
            snapshot_dir,
            operation_id,
            new_title: None,
            now_iso: now(),
        }
    }

    #[test]
    fn read_rewind_target_returns_revision_before() {
        let tmp = TempDir::new().unwrap();
        let db = seed_save(tmp.path());
        let conn = open_save_connection(&db).unwrap();
        let target = read_rewind_target(&conn, 2).unwrap();
        assert_eq!(target.revision_before, Revision::new(2));
        assert_eq!(target.revision_after, Revision::new(3));
    }

    #[test]
    fn read_rewind_target_rejects_unknown_turn() {
        let tmp = TempDir::new().unwrap();
        let db = seed_save(tmp.path());
        let conn = open_save_connection(&db).unwrap();
        assert!(matches!(
            read_rewind_target(&conn, 99),
            Err(RewindError::TurnNotFound(99))
        ));
    }

    #[test]
    fn branch_rewinds_live_tables_and_truncates_history() {
        let tmp = TempDir::new().unwrap();
        let source_db = seed_save(tmp.path());
        let source_save = save_id("save_src_001");
        let new_save = save_id("save_branch_001");
        let final_dir = tmp.path().join("saves").join("save_branch_001");
        let staging = tmp.path().join("staging").join("save_branch_001");
        let snapshot = tmp.path().join("snapshots").join("r2");

        let outcome = create_branch_save(&branch_request(
            &source_db,
            &source_save,
            &new_save,
            &final_dir,
            &staging,
            &snapshot,
            "op-1",
        ))
        .expect("tạo nhánh");

        assert!(outcome.created);
        assert_eq!(outcome.revision, Revision::new(2));
        assert_eq!(outcome.turn_counter, 1);

        let conn = open_save_connection(&outcome.new_db_path).unwrap();

        // Lịch sử bị cắt đúng tại lượt 1.
        let turns: i64 = conn
            .query_row("SELECT COUNT(*) FROM turn_commits;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(turns, 1);
        let requests: i64 = conn
            .query_row("SELECT COUNT(*) FROM requests;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(requests, 1);

        // Trạng thái live quay về revision 2.
        let (revision, turn_counter): (i64, i64) = conn
            .query_row("SELECT revision, turn_counter FROM save_meta;", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((revision, turn_counter), (2, 1));

        let game_time: String = conn
            .query_row(
                "SELECT setting_value FROM world_settings WHERE setting_key = 'game_time_ms';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(game_time, "2000");

        // NPC sinh ở lượt 2 biến mất, cả entity lẫn character.
        let npc: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM characters WHERE character_id = 'npc_1';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(npc, 0);
        let npc_entity: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM entities WHERE entity_id = 'npc_1';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(npc_entity, 0);

        // Tài liệu quay về nội dung tại revision 2.
        let content: String = conn
            .query_row(
                "SELECT content FROM documents WHERE path = 'world/knowledge.md';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(content, "tri thức gốc");

        // Cột stat legacy được giữ lại dù `character_stats_by_revision` không có.
        let (hp, physical_atk): (i64, i64) = conn
            .query_row(
                "SELECT hp, physical_atk FROM character_stats WHERE character_id = 'player_1';",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(hp, 70);
        assert_eq!(physical_atk, 5);

        // Nhánh ghi đúng genealogy.
        let (parent, kind, root): (String, String, String) = conn
            .query_row(
                "SELECT parent_save_id, branch_kind, lineage_root_id FROM save_meta;",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(parent, "save_src_001");
        assert_eq!(kind, BRANCH_KIND_BEFORE_TURN_CHOICE);
        assert_eq!(root, "save_src_001");

        // Bản lưu gốc không bị đụng tới.
        let src = open_save_connection(&source_db).unwrap();
        let src_turns: i64 = src
            .query_row("SELECT COUNT(*) FROM turn_commits;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(src_turns, 2);
    }

    #[test]
    fn branch_is_idempotent_on_operation_id() {
        let tmp = TempDir::new().unwrap();
        let source_db = seed_save(tmp.path());
        let source_save = save_id("save_src_001");
        let new_save = save_id("save_branch_002");
        let final_dir = tmp.path().join("saves").join("save_branch_002");
        let staging = tmp.path().join("staging").join("save_branch_002");
        let snapshot = tmp.path().join("snapshots").join("r2");

        let first = create_branch_save(&branch_request(
            &source_db,
            &source_save,
            &new_save,
            &final_dir,
            &staging,
            &snapshot,
            "op-dup",
        ))
        .expect("lần đầu");
        assert!(first.created);

        let second = create_branch_save(&branch_request(
            &source_db,
            &source_save,
            &new_save,
            &final_dir,
            &staging,
            &snapshot,
            "op-dup",
        ))
        .expect("lần hai");
        assert!(!second.created);
        assert_eq!(second.revision, first.revision);
    }

    #[test]
    fn branch_rejects_different_operation_on_existing_dir() {
        let tmp = TempDir::new().unwrap();
        let source_db = seed_save(tmp.path());
        let source_save = save_id("save_src_001");
        let new_save = save_id("save_branch_003");
        let final_dir = tmp.path().join("saves").join("save_branch_003");
        let staging = tmp.path().join("staging").join("save_branch_003");
        let snapshot = tmp.path().join("snapshots").join("r2");

        create_branch_save(&branch_request(
            &source_db,
            &source_save,
            &new_save,
            &final_dir,
            &staging,
            &snapshot,
            "op-a",
        ))
        .expect("lần đầu");

        let err = create_branch_save(&branch_request(
            &source_db,
            &source_save,
            &new_save,
            &final_dir,
            &staging,
            &snapshot,
            "op-b",
        ))
        .expect_err("phải từ chối");
        assert!(matches!(err, RewindError::DestinationExists(_)));
    }

    #[test]
    fn retry_turn_input_restores_text_and_segments() {
        let tmp = TempDir::new().unwrap();
        let db = seed_save(tmp.path());
        let conn = open_save_connection(&db).unwrap();

        let input = retry_turn_input(&conn, 2).unwrap();
        assert_eq!(input.text, "nói chuyện");
        assert_eq!(input.segments.len(), 1);
        assert_eq!(input.segments[0].kind, SegmentKind::Dialogue);
        assert_eq!(input.segments[0].origin, SegmentOrigin::UserTagged);
        assert_eq!(input.segments[0].channel.as_deref(), Some("speech"));
        assert_eq!(
            input.segments[0].actor_id.as_ref().map(|a| a.as_str()),
            Some("player_1")
        );
        // Migration 0019: target phải sống sót qua Retry (trước đây luôn rỗng).
        assert_eq!(
            input.segments[0]
                .target_ids
                .iter()
                .map(|t| t.as_str())
                .collect::<Vec<_>>(),
            vec!["npc_1"]
        );
    }

    #[test]
    fn retry_turn_input_tolerates_missing_targets() {
        let tmp = TempDir::new().unwrap();
        let db = seed_save(tmp.path());
        let conn = open_save_connection(&db).unwrap();
        // Dòng cũ trước 0019 luôn là [] ; phải không lỗi và trả rỗng.
        let input = retry_turn_input(&conn, 1).unwrap();
        assert!(input.segments[0].target_ids.is_empty());
    }

    #[test]
    fn retry_turn_input_rejects_unknown_turn() {
        let tmp = TempDir::new().unwrap();
        let db = seed_save(tmp.path());
        let conn = open_save_connection(&db).unwrap();
        assert!(matches!(
            retry_turn_input(&conn, 42),
            Err(RewindError::TurnNotFound(42))
        ));
    }
}
