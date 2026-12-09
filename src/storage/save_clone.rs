//! Nhân bản một bản lưu tại **đầu hiện tại** (menu Tệp → "Nhân bản…").
//!
//! Khác `turn_rewind::create_branch_save`: nhánh từ lượt cắt lịch sử về *trước* một
//! lượt, còn nhân bản giữ **nguyên toàn bộ** lịch sử và trạng thái live rồi chỉ đổi
//! chủ sở hữu sang `save_id` mới. Vì vậy ở đây không có bước "tua lại" nào — chỉ có
//! chép DB, đổi ba cột `save_id` và ghi lại dấu vết nguồn gốc.
//!
//! Nguyên tắc giữ nguyên từ `turn_rewind`:
//! - Bản lưu gốc **không bao giờ** bị sửa: mọi thao tác diễn ra trên bản sao trong
//!   thư mục staging, rồi `rename` nguyên tử sang thư mục đích.
//! - `operation_id` bảo đảm bấm đúp không sinh hai bản lưu.
//! - Không bao giờ công bố DB hỏng: `integrity_check` + `wal_checkpoint(TRUNCATE)`
//!   trước khi phát hành.
//!
//! `branch_kind` của bản nhân bản là `committed_snapshot` — nhãn "Mốc đã lưu" mà
//! `branch_tree_view` đã khai báo từ trước nhưng chưa có nguồn sinh nào.

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

use crate::domain::ids::{Revision, SaveId};
use crate::storage::connection::open_save_connection;
use crate::storage::snapshots::{self, SNAPSHOT_DB_FILE};
use crate::storage::turn_rewind::{BRANCH_OPERATION_SETTING, RewindError, StagingGuard};

/// Giá trị `save_meta.branch_kind` cho bản lưu do người chơi chủ động nhân bản.
pub const BRANCH_KIND_COMMITTED_SNAPSHOT: &str = "committed_snapshot";

/// Yêu cầu nhân bản một bản lưu tại đầu hiện tại.
#[derive(Debug)]
pub struct CloneRequest<'a> {
    /// `world.sqlite` của bản lưu gốc.
    pub source_db_path: &'a Path,
    pub source_save_id: &'a SaveId,
    pub new_save_id: &'a SaveId,
    /// Thư mục đích cuối cùng (`<data>/saves/<new_save_id>`).
    pub final_dir: &'a Path,
    /// Thư mục staging để dựng bản sao trước khi phát hành.
    pub staging_dir: &'a Path,
    /// Thư mục chứa snapshot an toàn của bản gốc tại revision hiện tại.
    pub snapshot_dir: &'a Path,
    pub operation_id: &'a str,
    /// Tiêu đề mới; `None`/rỗng thì giữ nguyên `world_name` của bản gốc.
    pub new_title: Option<&'a str>,
    pub now_iso: &'a str,
}

/// Kết quả nhân bản.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneOutcome {
    pub new_save_id: SaveId,
    pub new_db_path: PathBuf,
    pub revision: Revision,
    pub turn_counter: u64,
    /// `false` khi bản lưu đích đã tồn tại với đúng `operation_id` (bấm đúp).
    pub created: bool,
}

/// Nhân bản bản lưu tại đúng revision hiện tại.
///
/// Thứ tự bước giống `create_branch_save`: idempotency → snapshot ngoài transaction →
/// staging → ghi trong một transaction duy nhất → kiểm tra toàn vẹn → `rename`.
pub fn clone_save(req: &CloneRequest<'_>) -> Result<CloneOutcome, RewindError> {
    let final_db = req.final_dir.join(SNAPSHOT_DB_FILE);

    // 1. Idempotency: bấm đúp (hoặc retry sau crash) không được sinh hai bản lưu.
    if final_db.exists() {
        if read_clone_operation(&final_db)?.as_deref() == Some(req.operation_id) {
            let (revision, turn_counter) = read_position(&final_db)?;
            return Ok(CloneOutcome {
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

    // 2. Đọc vị trí hiện tại của bản gốc — chỉ đọc, không mở transaction ghi.
    let source = Connection::open_with_flags(req.source_db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let current = read_clone_position(&source)?;

    // 3. Snapshot **ngoài** `BEGIN IMMEDIATE` (bất biến #9): ảnh chụp an toàn của
    //    bản gốc ngay trước khi nhân bản, dùng lại pipeline đã kiểm chứng.
    snapshots::create_snapshot(
        &source,
        req.source_save_id,
        current.revision.as_u64(),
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

    // 5. Đổi chủ sở hữu trong một transaction ghi duy nhất.
    let mut conn = open_save_connection(&staging_db)?;
    // Snapshot nguồn có thể được tạo bởi phiên bản app cũ hơn; nâng schema trước khi ghi.
    crate::storage::migrations::run_migrations(&mut conn)?;
    let (revision, turn_counter) = reassign_owner(
        &mut conn,
        &current,
        req.source_save_id,
        req.new_save_id,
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

    Ok(CloneOutcome {
        new_save_id: req.new_save_id.clone(),
        new_db_path: final_db,
        revision,
        turn_counter,
        created: true,
    })
}

/// Vị trí đầu hiện tại của bản lưu gốc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClonePosition {
    revision: Revision,
    turn_counter: u64,
    /// `turn_id` lớn nhất đã commit — mốc "lượt cuối" để ghi `parent_turn_id`.
    last_turn_id: Option<i64>,
}

fn read_clone_position(conn: &Connection) -> Result<ClonePosition, RewindError> {
    let (revision, turn_counter, last_turn_raw): (i64, i64, Option<i64>) = conn
        .query_row(
            "SELECT revision, turn_counter, (SELECT MAX(turn_id) FROM turn_commits)
             FROM save_meta LIMIT 1;",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => RewindError::SaveMetaMissing,
            other => RewindError::Sqlite(other),
        })?;
    Ok(ClonePosition {
        revision: Revision::try_from(revision)
            .map_err(|_| RewindError::InvalidRevision(revision))?,
        turn_counter: turn_counter.max(0) as u64,
        last_turn_id: last_turn_raw,
    })
}

fn read_position(db_path: &Path) -> Result<(Revision, u64), RewindError> {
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

fn read_clone_operation(db_path: &Path) -> Result<Option<String>, RewindError> {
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

/// Ghi chủ sở hữu mới cho bản sao.
///
/// Chỉ ba bảng mang `save_id` của màn chơi; thứ tự bắt buộc là `requests` (có FK tới
/// `save_meta`) trước `save_meta`, vì `save_meta.save_id` là khoá được tham chiếu.
fn reassign_owner(
    conn: &mut Connection,
    current: &ClonePosition,
    source_save_id: &SaveId,
    new_save_id: &SaveId,
    operation_id: &str,
    new_title: Option<&str>,
    now_iso: &str,
) -> Result<(Revision, u64), RewindError> {
    let rev = current.revision.as_u64() as i64;
    let lineage_root: String = conn
        .query_row("SELECT lineage_root_id FROM save_meta LIMIT 1;", [], |r| {
            r.get(0)
        })
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => RewindError::SaveMetaMissing,
            other => RewindError::Sqlite(other),
        })?;

    let tx = conn.transaction()?;
    // `requests.save_id` có FK tới `save_meta(save_id)`; hoãn kiểm tới lúc commit để
    // đổi chủ sở hữu trước rồi mới đổi `save_meta` (giống `rewind_to`).
    tx.execute_batch("PRAGMA defer_foreign_keys = ON;")?;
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
            current.turn_counter as i64,
            now_iso,
            lineage_root,
            source_save_id.as_str(),
            current.last_turn_id,
            BRANCH_KIND_COMMITTED_SNAPSHOT,
            format!("Nhân bản từ bản lưu gốc tại revision {rev}"),
        ],
    )?;

    tx.execute(
        "INSERT INTO world_settings (setting_key, setting_value) VALUES (?1, ?2)
         ON CONFLICT(setting_key) DO UPDATE SET setting_value = excluded.setting_value;",
        rusqlite::params![BRANCH_OPERATION_SETTING, operation_id],
    )?;

    if let Some(title) = new_title.map(str::trim).filter(|t| !t.is_empty()) {
        tx.execute(
            "INSERT INTO world_settings (setting_key, setting_value) VALUES ('world_name', ?1)
             ON CONFLICT(setting_key) DO UPDATE SET setting_value = excluded.setting_value;",
            [title],
        )?;
    }

    tx.commit()?;
    Ok((current.revision, current.turn_counter))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::migrations::run_migrations;
    use tempfile::TempDir;

    const NOW: &str = "2026-02-01T00:00:00Z";
    const SOURCE_ID: &str = "save_src_001";

    fn sid(raw: &str) -> SaveId {
        SaveId::try_from(raw.to_string()).expect("save id hợp lệ")
    }

    /// Bản lưu gốc: 2 lượt đã commit, revision 3.
    fn seed_source(dir: &Path) -> PathBuf {
        fs::create_dir_all(dir).expect("tạo thư mục nguồn");
        let db_path = dir.join(SNAPSHOT_DB_FILE);
        let mut conn = open_save_connection(&db_path).expect("mở DB");
        run_migrations(&mut conn).expect("migrate");
        conn.execute_batch(
            "INSERT INTO save_meta (save_id, schema_version, revision, turn_counter, created_at,
                                    updated_at, lineage_root_id, branch_kind)
             VALUES ('save_src_001', 10, 3, 2, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z',
                     'save_src_001', 'root');
             INSERT INTO world_settings (setting_key, setting_value) VALUES
                ('world_name', 'Truyện gốc'), ('game_time_ms', '3000');
             INSERT INTO save_revisions (revision, committed_at, request_id, turn_id, summary) VALUES
                (1, '2026-01-01T00:00:00Z', NULL, NULL, 'Khởi tạo'),
                (2, '2026-01-01T00:00:01Z', 'req_1', 1, 'Lượt 1'),
                (3, '2026-01-01T00:00:02Z', 'req_2', 2, 'Lượt 2');
             INSERT INTO world_state_revisions (revision, game_time_ms) VALUES
                (1, 1000), (2, 2000), (3, 3000);
             INSERT INTO entities (entity_id, kind, name, description) VALUES
                ('world', 'world', 'Thế giới', ''),
                ('player_1', 'character', 'Người chơi', ''),
                ('loc_a', 'location', 'Sân', '');
             INSERT INTO locations (location_id, name, description, danger_level, danger_class)
                VALUES ('loc_a', 'Sân', '', 0, 'safe');
             INSERT INTO characters (character_id, role, location_id, actual_life_state, known_life_status)
                VALUES ('player_1', 'player', 'loc_a', 'alive', 'alive');
             INSERT INTO character_stats (character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
                    physical_atk, spiritual_atk, physical_def, spiritual_def, speed,
                    attack, defense, accuracy, evasion, cultivation_progress)
                VALUES ('player_1', 70, 100, 50, 50, 80, 80, 5, 5, 3, 3, 10, 10, 6, 90, 10, 0);
             INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind,
                    expected_base_revision, status, committed_revision, created_at) VALUES
                ('req_1', 'save_src_001', x'01', 'gameplay', 1, 'committed', 2, '2026-01-01T00:00:01Z'),
                ('req_2', 'save_src_001', x'02', 'gameplay', 2, 'committed', 3, '2026-01-01T00:00:02Z');
             INSERT INTO turn_commits (turn_id, revision_before, revision_after, request_id,
                    committed_at, canonical_receipt_json, canonical_patch_json) VALUES
                (1, 1, 2, 'req_1', '2026-01-01T00:00:01Z', '{}', '{}'),
                (2, 2, 3, 'req_2', '2026-01-01T00:00:02Z', '{}', '{}');
             INSERT INTO messages (message_id, turn_id, role, content, created_at) VALUES
                ('m_1', 1, 'player', 'đi vào rừng', '2026-01-01T00:00:01Z'),
                ('m_2', 2, 'player', 'tấn công', '2026-01-01T00:00:02Z');",
        )
        .expect("seed bản gốc");
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .expect("checkpoint");
        db_path
    }

    /// Ba thư mục cố định của một ca thử.
    struct Layout {
        root: PathBuf,
    }

    impl Layout {
        fn new(tmp: &TempDir, name: &str) -> Self {
            Self {
                root: tmp.path().join(name),
            }
        }

        fn source_db(&self) -> PathBuf {
            self.source_dir().join(SNAPSHOT_DB_FILE)
        }

        fn source_dir(&self) -> PathBuf {
            self.root.join("source")
        }

        fn final_dir(&self, name: &str) -> PathBuf {
            self.root.join("saves").join(name)
        }

        fn staging(&self) -> PathBuf {
            self.root.join("staging")
        }

        fn snapshots(&self) -> PathBuf {
            self.root.join("snapshots")
        }
    }

    /// Dựng request với đường dẫn do [`Layout`] cung cấp.
    fn make_request<'a>(
        layout: &Layout,
        src: &'a SaveId,
        new_id: &'a SaveId,
        final_dir: &'a Path,
        op: &'a str,
        title: Option<&'a str>,
    ) -> CloneRequestOwned<'a> {
        CloneRequestOwned {
            source_db_path: layout.source_db(),
            staging_dir: layout.staging(),
            snapshot_dir: layout.snapshots(),
            source_save_id: src,
            new_save_id: new_id,
            final_dir,
            operation_id: op,
            new_title: title,
        }
    }

    /// Giữ các `PathBuf` sống lâu hơn `CloneRequest` mượn chúng.
    struct CloneRequestOwned<'a> {
        source_db_path: PathBuf,
        staging_dir: PathBuf,
        snapshot_dir: PathBuf,
        source_save_id: &'a SaveId,
        new_save_id: &'a SaveId,
        final_dir: &'a Path,
        operation_id: &'a str,
        new_title: Option<&'a str>,
    }

    impl<'a> CloneRequestOwned<'a> {
        fn as_req(&'a self) -> CloneRequest<'a> {
            CloneRequest {
                source_db_path: &self.source_db_path,
                source_save_id: self.source_save_id,
                new_save_id: self.new_save_id,
                final_dir: self.final_dir,
                staging_dir: &self.staging_dir,
                snapshot_dir: &self.snapshot_dir,
                operation_id: self.operation_id,
                new_title: self.new_title,
                now_iso: NOW,
            }
        }
    }

    /// Các cột nhận diện của `save_meta` sau khi nhân bản.
    struct MetaRow {
        save_id: String,
        revision: i64,
        turn_counter: i64,
        branch_kind: String,
        parent: Option<String>,
        parent_revision: Option<i64>,
        parent_turn: Option<i64>,
        lineage_root: String,
        branch_note: Option<String>,
        world_name: Option<String>,
    }

    fn read_meta(conn: &Connection) -> MetaRow {
        conn.query_row(
            "SELECT save_id, revision, turn_counter, branch_kind, parent_save_id,
                    parent_revision, parent_turn_id, lineage_root_id, branch_note,
                    (SELECT setting_value FROM world_settings WHERE setting_key = 'world_name')
             FROM save_meta LIMIT 1;",
            [],
            |r| {
                Ok(MetaRow {
                    save_id: r.get(0)?,
                    revision: r.get(1)?,
                    turn_counter: r.get(2)?,
                    branch_kind: r.get(3)?,
                    parent: r.get(4)?,
                    parent_revision: r.get(5)?,
                    parent_turn: r.get(6)?,
                    lineage_root: r.get(7)?,
                    branch_note: r.get(8)?,
                    world_name: r.get(9)?,
                })
            },
        )
        .expect("đọc save_meta")
    }

    #[test]
    fn clone_copies_full_history_and_reassigns_save_id() {
        let tmp = TempDir::new().unwrap();
        let layout = Layout::new(&tmp, "full-history");
        seed_source(&layout.source_dir());
        let src = sid(SOURCE_ID);
        let new_id = sid("save_clone_001");
        let final_dir = layout.final_dir("save_clone_001");
        let req = make_request(
            &layout,
            &src,
            &new_id,
            &final_dir,
            "op-clone-1",
            Some("Bản sao"),
        );

        let out = clone_save(&req.as_req()).expect("nhân bản");
        assert!(out.created);
        assert_eq!(out.revision, Revision::try_from(3).unwrap());
        assert_eq!(out.turn_counter, 2);

        let conn = open_save_connection(&out.new_db_path).unwrap();
        let meta = read_meta(&conn);
        assert_eq!(meta.save_id, "save_clone_001");
        assert_eq!(meta.revision, 3);
        assert_eq!(meta.turn_counter, 2);
        assert_eq!(meta.branch_kind, BRANCH_KIND_COMMITTED_SNAPSHOT);
        assert_eq!(meta.parent.as_deref(), Some(SOURCE_ID));
        assert_eq!(meta.parent_revision, Some(3));
        assert_eq!(
            meta.parent_turn,
            Some(2),
            "parent_turn_id là lượt cuối đã commit"
        );
        assert_eq!(meta.lineage_root, SOURCE_ID);
        assert!(meta.branch_note.unwrap().contains("revision 3"));
        assert_eq!(meta.world_name.as_deref(), Some("Bản sao"));

        // Toàn bộ lịch sử phải còn nguyên, không cắt lượt nào.
        let commits: i64 = conn
            .query_row("SELECT COUNT(*) FROM turn_commits;", [], |r| r.get(0))
            .unwrap();
        let messages: i64 = conn
            .query_row("SELECT COUNT(*) FROM messages;", [], |r| r.get(0))
            .unwrap();
        let requests: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM requests WHERE save_id = 'save_clone_001';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(commits, 2);
        assert_eq!(messages, 2);
        assert_eq!(requests, 2, "mọi request phải chuyển sang save_id mới");
        let hp: i64 = conn
            .query_row(
                "SELECT hp FROM character_stats WHERE character_id = 'player_1';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hp, 70, "trạng thái live giữ nguyên tại đầu hiện tại");
    }

    #[test]
    fn clone_does_not_touch_source_save() {
        let tmp = TempDir::new().unwrap();
        let layout = Layout::new(&tmp, "source-untouched");
        let src_db = seed_source(&layout.source_dir());
        let src = sid(SOURCE_ID);
        let new_id = sid("save_clone_002");
        let final_dir = layout.final_dir("save_clone_002");
        let req = make_request(&layout, &src, &new_id, &final_dir, "op-clone-2", None);
        clone_save(&req.as_req()).expect("nhân bản");

        let conn = Connection::open_with_flags(&src_db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let meta = read_meta(&conn);
        assert_eq!(meta.save_id, SOURCE_ID);
        assert_eq!(meta.revision, 3);
        assert_eq!(meta.branch_kind, "root");
        let requests: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM requests WHERE save_id = 'save_src_001';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(requests, 2);
    }

    #[test]
    fn clone_is_idempotent_on_operation_id() {
        let tmp = TempDir::new().unwrap();
        let layout = Layout::new(&tmp, "idempotent");
        seed_source(&layout.source_dir());
        let src = sid(SOURCE_ID);
        let new_id = sid("save_clone_003");
        let final_dir = layout.final_dir("save_clone_003");
        let req = make_request(&layout, &src, &new_id, &final_dir, "op-clone-3", None);

        assert!(clone_save(&req.as_req()).unwrap().created);
        let second = clone_save(&req.as_req()).expect("lần hai phải trả created=false");
        assert!(!second.created);
        assert_eq!(second.revision, Revision::try_from(3).unwrap());
    }

    #[test]
    fn clone_rejects_different_operation_on_existing_dir() {
        let tmp = TempDir::new().unwrap();
        let layout = Layout::new(&tmp, "different-op");
        seed_source(&layout.source_dir());
        let src = sid(SOURCE_ID);
        let new_id = sid("save_clone_004");
        let final_dir = layout.final_dir("save_clone_004");
        let first = make_request(&layout, &src, &new_id, &final_dir, "op-a", None);
        clone_save(&first.as_req()).unwrap();
        let second = make_request(&layout, &src, &new_id, &final_dir, "op-b", None);
        let err = clone_save(&second.as_req()).unwrap_err();
        assert!(matches!(err, RewindError::DestinationExists(_)));
    }

    #[test]
    fn clone_without_title_keeps_source_world_name() {
        let tmp = TempDir::new().unwrap();
        let layout = Layout::new(&tmp, "blank-title");
        seed_source(&layout.source_dir());
        let src = sid(SOURCE_ID);
        let new_id = sid("save_clone_005");
        let final_dir = layout.final_dir("save_clone_005");
        let req = make_request(
            &layout,
            &src,
            &new_id,
            &final_dir,
            "op-clone-5",
            Some("   "),
        );
        let out = clone_save(&req.as_req()).unwrap();
        let conn = open_save_connection(&out.new_db_path).unwrap();
        assert_eq!(read_meta(&conn).world_name.as_deref(), Some("Truyện gốc"));
    }
}
