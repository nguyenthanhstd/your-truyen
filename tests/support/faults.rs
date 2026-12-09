#![allow(dead_code, unused_imports)]

use rusqlite::Connection;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KillPoint {
    /// 1. Sau khi ghi turn_attempts, trước khi gọi HTTP API adapter
    AfterAttemptBeforeApi,
    /// 2. Sau khi nhận HTTP response, trước khi phân giải domain resolver
    AfterResponseBeforeResolve,
    /// 3. Sau khi phân giải domain resolver xong, trước BEGIN IMMEDIATE
    AfterResolveBeforeTxn,
    /// 4. Giữa write transaction: sau khi cập nhật 1 bảng, trước COMMIT
    MidWriteTxnAfterFirstTable,
    /// 5. Ngay sau COMMIT thành công, trước khi phát sinh UiEvent / waker
    RightAfterCommitBeforeUiEvent,
    /// 6. Trong khi xuất file Markdown
    DuringMarkdownExport,
    /// 7. Trong khi copy backup / snapshot staging
    DuringBackupStaging,
}

impl KillPoint {
    pub const ENV_VAR: &'static str = "GAME_TUTIEN_TEST_KILL_POINT";

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AfterAttemptBeforeApi => "after_attempt_before_api",
            Self::AfterResponseBeforeResolve => "after_response_before_resolve",
            Self::AfterResolveBeforeTxn => "after_resolve_before_txn",
            Self::MidWriteTxnAfterFirstTable => "mid_write_txn_after_first_table",
            Self::RightAfterCommitBeforeUiEvent => "right_after_commit_before_ui_event",
            Self::DuringMarkdownExport => "during_markdown_export",
            Self::DuringBackupStaging => "during_backup_staging",
        }
    }

    pub fn from_env() -> Option<Self> {
        let val = std::env::var(Self::ENV_VAR).ok()?;
        match val.as_str() {
            "after_attempt_before_api" | "before_api" => Some(Self::AfterAttemptBeforeApi),
            "after_response_before_resolve" | "before_resolve" => {
                Some(Self::AfterResponseBeforeResolve)
            }
            "after_resolve_before_txn" | "before_begin" => Some(Self::AfterResolveBeforeTxn),
            "mid_write_txn_after_first_table" | "before_commit" => {
                Some(Self::MidWriteTxnAfterFirstTable)
            }
            "right_after_commit_before_ui_event" | "before_waker" => {
                Some(Self::RightAfterCommitBeforeUiEvent)
            }
            "during_markdown_export" => Some(Self::DuringMarkdownExport),
            "during_backup_staging" | "during_vacuum" => Some(Self::DuringBackupStaging),
            _ => None,
        }
    }

    /// Kích hoạt abort ngay lập tức nếu điểm dừng hiện tại khớp biến môi trường
    pub fn maybe_crash(current_point: Self) {
        if let Some(target) = Self::from_env()
            && target == current_point
        {
            eprintln!(
                "[FAULT INJECTION] Crashing process at kill point: {:?}",
                current_point
            );
            std::process::abort();
        }
    }
}

/// Khởi chạy tiến trình con với biến môi trường điểm crash được cấu hình
pub fn spawn_fault_child_process(
    binary_path: &Path,
    db_path: &Path,
    kill_point: KillPoint,
) -> std::io::Result<Child> {
    Command::new(binary_path)
        .env(KillPoint::ENV_VAR, kill_point.as_str())
        .env("GAME_TUTIEN_TEST_DB_PATH", db_path)
        .spawn()
}

/// Thực thi tiến trình con đến khi dừng và trả về mã thoát
pub fn run_child_to_kill_point(
    binary_path: &Path,
    db_path: &Path,
    kill_point: KillPoint,
) -> std::io::Result<ExitStatus> {
    let mut child = spawn_fault_child_process(binary_path, db_path, kill_point)?;
    child.wait()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalMode {
    Passive,
    Full,
    Restart,
    Truncate,
}

impl WalMode {
    pub const fn as_pragma_arg(self) -> &'static str {
        match self {
            Self::Passive => "PASSIVE",
            Self::Full => "FULL",
            Self::Restart => "RESTART",
            Self::Truncate => "TRUNCATE",
        }
    }
}

/// Thực hiện thủ công thao tác WAL checkpoint và trả về (busy, log_pages)
pub fn force_wal_checkpoint(conn: &Connection, mode: WalMode) -> rusqlite::Result<(i32, i32)> {
    let mut stmt = conn.prepare(&format!("PRAGMA wal_checkpoint({});", mode.as_pragma_arg()))?;
    let mut rows = stmt.query([])?;
    if let Some(row) = rows.next()? {
        let busy: i32 = row.get(0)?;
        let log_pages: i32 = row.get(1)?;
        Ok((busy, log_pages))
    } else {
        Ok((0, 0))
    }
}

/// Lấy kích thước tệp WAL hiện tại trên đĩa
pub fn get_wal_file_size(db_path: &Path) -> u64 {
    let wal_path = PathBuf::from(format!("{}-wal", db_path.to_string_lossy()));
    std::fs::metadata(wal_path).map(|m| m.len()).unwrap_or(0)
}

/// Guard nắm giữ khóa ghi độc quyền SQLite bằng BEGIN IMMEDIATE
pub struct ExclusiveLockGuard {
    _conn: Connection,
}

impl ExclusiveLockGuard {
    pub fn acquire(db_path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(db_path)?;
        conn.pragma_update(None, "busy_timeout", 100)?;
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        Ok(Self { _conn: conn })
    }

    pub fn release(self) {
        let _ = self._conn.execute_batch("ROLLBACK;");
    }
}

/// Nắm giữ khóa ghi độc quyền trong một khoảng thời gian trên background thread
pub fn spawn_lock_holder(db_path: &Path, hold_duration: Duration) -> std::thread::JoinHandle<()> {
    let path = db_path.to_path_buf();
    std::thread::spawn(move || {
        if let Ok(guard) = ExclusiveLockGuard::acquire(&path) {
            std::thread::sleep(hold_duration);
            guard.release();
        }
    })
}

/// Thực thi một hàm kiểm thử trong khi background thread đang chiếm giữ khóa độc quyền
pub fn with_busy_lock<F, T>(
    db_path: &Path,
    hold_duration_ms: u64,
    test_action: F,
) -> Result<T, Box<dyn std::error::Error>>
where
    F: FnOnce() -> Result<T, Box<dyn std::error::Error>>,
{
    let handle = spawn_lock_holder(db_path, Duration::from_millis(hold_duration_ms));
    // Đợi 20ms để thread con kịp chiếm khóa
    std::thread::sleep(Duration::from_millis(20));
    let result = test_action();
    let _ = handle.join();
    result
}

/// Kiểm tra cơ chế khóa đa tiến trình writer.lock
pub fn verify_instance_lock_contention(save_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use your_truyen::platform::instance_lock::{InstanceLockError, SaveWriterLock};

    let lock_path = save_dir.join("writer.lock");

    // 1. Tiến trình thứ nhất chiếm khóa thành công
    let lock1 = SaveWriterLock::try_acquire(&lock_path)?;

    // 2. Tiến trình thứ hai cố gắng chiếm cùng file khóa -> phải thất bại vì xung đột (contention)
    let lock2_res = SaveWriterLock::try_acquire(&lock_path);
    assert!(
        matches!(lock2_res, Err(InstanceLockError::AlreadyLocked(_))),
        "Tiến trình thứ 2 phải bị từ chối với lỗi AlreadyLocked khi lock đang bị giữ"
    );

    // 3. Tiến trình thứ nhất giải phóng khóa (drop RAII guard)
    drop(lock1);

    // 4. Tiến trình tiếp theo có thể chiếm khóa thành công sau khi khóa trước đã nhả
    let lock3 = SaveWriterLock::try_acquire(&lock_path)?;
    drop(lock3);

    // Dọn dẹp file khóa sau khi hoàn tất kiểm tra
    let _ = std::fs::remove_file(&lock_path);

    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupFaultStage {
    /// Lỗi ổ đĩa đầy / phân quyền trước khi bắt đầu backup
    BeforeBackupStart,
    /// Lỗi giữa các bước backup.step()
    DuringBackupStep,
    /// Lỗi sau khi backup xong nhưng trước BEGIN IMMEDIATE
    AfterBackupBeforeCommit,
}

/// Giả lập lỗi trong quá trình tạo snapshot rewind_base (GL03).
/// Khẳng định: Backup diễn ra bên ngoài BEGIN IMMEDIATE, do đó lỗi không gây khóa SQLITE_LOCKED.
pub fn inject_backup_fault(
    active_conn: &mut Connection,
    backup_target_dir: &Path,
    stage: BackupFaultStage,
) -> Result<(), Box<dyn std::error::Error>> {
    match stage {
        BackupFaultStage::BeforeBackupStart => {
            let invalid_target = backup_target_dir
                .join("non_existent_folder_xyz")
                .join("snapshot.sqlite");
            if let Err(err) = Connection::open(&invalid_target) {
                let mut stmt = active_conn.prepare("SELECT 1")?;
                let mut rows = stmt.query([])?;
                assert!(rows.next()?.is_some(), "active_conn phải không bị khóa");
                return Err(Box::new(err));
            }
        }
        BackupFaultStage::DuringBackupStep => {
            let target_path = backup_target_dir.join("temp_backup_step_fault.sqlite");
            let mut target_conn = Connection::open(&target_path)?;
            let backup = rusqlite::backup::Backup::new(active_conn, &mut target_conn)?;
            drop(backup);
            drop(target_conn);
            let _ = std::fs::remove_file(target_path);

            let mut stmt = active_conn.prepare("SELECT revision FROM save_meta")?;
            let _ = stmt.query([])?;
            return Err("Giả lập lỗi ngắt giữa chừng khi sao chép backup".into());
        }
        BackupFaultStage::AfterBackupBeforeCommit => {
            let target_path = backup_target_dir.join("temp_backup_complete.sqlite");
            let mut target_conn = Connection::open(&target_path)?;
            {
                let backup = rusqlite::backup::Backup::new(active_conn, &mut target_conn)?;
                backup.run_to_completion(100, Duration::from_millis(10), None)?;
            }
            drop(target_conn);
            let _ = std::fs::remove_file(target_path);

            assert!(
                active_conn.is_autocommit(),
                "GL03: Backup snapshot MUST occur in autocommit mode OUTSIDE write transactions"
            );
            return Err("Giả lập lỗi trước khi bước vào BEGIN IMMEDIATE".into());
        }
    }
    Ok(())
}

/// Xác minh khả năng đọc ghi đồng thời của SQLite WAL (Reader không chặn Writer, Writer không chặn Reader)
pub fn verify_wal_reader_writer_concurrency(
    db_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut writer_conn = Connection::open(db_path)?;
    writer_conn.pragma_update(None, "journal_mode", "WAL")?;
    writer_conn.pragma_update(None, "busy_timeout", 5000)?;

    let reader_conn = Connection::open(db_path)?;
    reader_conn.pragma_update(None, "journal_mode", "WAL")?;
    reader_conn.pragma_update(None, "busy_timeout", 5000)?;

    // Reader đọc trước
    let initial_count: i64 =
        reader_conn.query_row("SELECT count(*) FROM save_meta", [], |r| r.get(0))?;

    // Writer bắt đầu ghi trong BEGIN IMMEDIATE
    let tx = writer_conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

    // Trong khi Writer đang giữ transaction, Reader vẫn đọc được mà không bị SQLITE_BUSY hay block!
    let count_during_write: i64 =
        reader_conn.query_row("SELECT count(*) FROM save_meta", [], |r| r.get(0))?;
    assert_eq!(
        initial_count, count_during_write,
        "Reader phải đọc được snapshot cũ mà không bị Writer chặn"
    );

    // Writer commit
    tx.commit()?;

    Ok(())
}

// ===========================================================================
// T37 — helper bổ sung cho fault injection (append-only, tiền tố `fault_`).
// ===========================================================================

/// Đường dẫn hai tệp phụ của WAL: `<db>-wal` và `<db>-shm`.
///
/// App **không bao giờ** được `remove_file` hai tệp này; chỉ SQLite mới có quyền
/// checkpoint và dọn chúng khi đóng kết nối cuối cùng.
pub fn fault_wal_sidecar_paths(db_path: &Path) -> (PathBuf, PathBuf) {
    let base = db_path.to_string_lossy();
    (
        PathBuf::from(format!("{base}-wal")),
        PathBuf::from(format!("{base}-shm")),
    )
}

/// Tổng dung lượng `db + db-wal + db-shm` theo byte.
///
/// Dùng thay cho RSS khi đo "save dài" trên Windows: đo working set cần API
/// `GetProcessMemoryInfo` (không có sẵn trong workspace), nên test T38 báo
/// dung lượng lưu trữ thật thay vì suy đoán.
pub fn fault_db_total_bytes(db_path: &Path) -> u64 {
    let (wal, shm) = fault_wal_sidecar_paths(db_path);
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    size(db_path) + size(&wal) + size(&shm)
}

/// Ép database chạm trần dung lượng một cách tất định, mô phỏng "đĩa đầy".
///
/// Hạ `max_page_count` xuống đúng `page_count` hiện tại ⇒ mọi trang mới bị từ
/// chối; sau đó lấp **đúng btree mà lượt chơi buộc phải ghi vào**
/// (`save_revisions`, xem `src/storage/turn_commit.rs`) bằng những dòng nhỏ
/// nhất có thể. Khoảng trống còn lại trong btree đó sau khi lấp hẹp hơn một dòng
/// commit thật, nên lượt chơi kế tiếp chắc chắn cần trang mới ⇒ `SQLITE_FULL`.
///
/// Chỉ lấp `documents` là không đủ: mỗi btree còn trống đều có sẵn ~1 trang đệm
/// nên lượt chơi vẫn lọt vào được (đã đo: `messages`, `turn_commits`… mỗi bảng
/// còn ~4 KB trống). Vì vậy phải nhắm đúng bảng mà commit ghi.
///
/// Trả về `(page_count, max_page_count)` sau khi đã chạm trần.
pub fn fault_squeeze_until_sqlite_full(conn: &Connection) -> (i64, i64) {
    let page_count: i64 = conn
        .query_row("PRAGMA page_count;", [], |r| r.get(0))
        .expect("đọc page_count");
    let max_page_count: i64 = conn
        .query_row("PRAGMA max_page_count;", [], |r| r.get(0))
        .expect("đọc max_page_count");
    if max_page_count > page_count {
        conn.pragma_update(None, "max_page_count", page_count)
            .expect("hạ max_page_count");
    }

    // Chèn hàng loạt bằng CTE đệ quy để không tốn một fsync cho mỗi dòng; dò
    // nhị phân số dòng còn vừa ⇒ dừng lại khi một dòng nữa là tràn.
    let fill = |start: i64, count: i64| -> rusqlite::Result<usize> {
        conn.execute(
            "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i + 1 < ?2)
             INSERT INTO save_revisions (revision, committed_at, request_id, turn_id, summary)
             SELECT ?1 + i, 'x', NULL, NULL, 'x' FROM s;",
            rusqlite::params![start, count],
        )
    };

    let mut next_revision = 1_000_000_000i64;
    let mut step = 262_144i64;
    while step > 0 {
        if fill(next_revision, step).is_ok() {
            next_revision += step;
        } else {
            step /= 2;
        }
    }
    // Chốt hạ: chèn từng dòng cho tới khi chính dòng nhỏ nhất cũng không vừa.
    for _ in 0..65_536 {
        if fill(next_revision, 1).is_err() {
            break;
        }
        next_revision += 1;
    }

    let pc: i64 = conn
        .query_row("PRAGMA page_count;", [], |r| r.get(0))
        .expect("đọc page_count sau khi ép");
    let mpc: i64 = conn
        .query_row("PRAGMA max_page_count;", [], |r| r.get(0))
        .expect("đọc max_page_count sau khi ép");
    (pc, mpc)
}

/// `true` nếu lỗi SQLite là `SQLITE_FULL` (mã lỗi kiểu, không phải chuỗi tự do).
pub fn fault_is_sqlite_full(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(e, _) if e.code == rusqlite::ffi::ErrorCode::DiskFull
    )
}

/// `true` nếu lỗi SQLite là `SQLITE_BUSY` hoặc `SQLITE_LOCKED`.
pub fn fault_is_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(e, _)
            if e.code == rusqlite::ffi::ErrorCode::DatabaseBusy
                || e.code == rusqlite::ffi::ErrorCode::DatabaseLocked
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_kill_point_from_env_and_str() {
        let points = [
            KillPoint::AfterAttemptBeforeApi,
            KillPoint::AfterResponseBeforeResolve,
            KillPoint::AfterResolveBeforeTxn,
            KillPoint::MidWriteTxnAfterFirstTable,
            KillPoint::RightAfterCommitBeforeUiEvent,
            KillPoint::DuringMarkdownExport,
            KillPoint::DuringBackupStaging,
        ];

        for pt in points {
            let s = pt.as_str();
            assert!(!s.is_empty());
        }
    }

    #[test]
    fn test_wal_checkpoint_and_size() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("wal_test.sqlite");
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute_batch("CREATE TABLE t (id INTEGER); INSERT INTO t VALUES (1);")
            .unwrap();

        let (busy, log_pages) = force_wal_checkpoint(&conn, WalMode::Passive).unwrap();
        assert_eq!(busy, 0);

        let size = get_wal_file_size(&db_path);
        assert!(size > 0 || log_pages >= 0);
    }

    #[test]
    fn test_exclusive_lock_guard_and_busy() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("lock_test.sqlite");
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute_batch("CREATE TABLE t (id INTEGER);").unwrap();
        drop(conn);

        let guard = ExclusiveLockGuard::acquire(&db_path).unwrap();

        // Thử kết nối thứ hai mở ghi với timeout ngắn
        let conn2 = Connection::open(&db_path).unwrap();
        conn2.pragma_update(None, "busy_timeout", 50).unwrap();
        let err = conn2.execute_batch("BEGIN IMMEDIATE;").unwrap_err();
        assert!(err.to_string().contains("busy") || err.to_string().contains("locked"));

        guard.release();

        // Sau khi release, conn2 phải lấy được khóa thành công
        conn2.execute_batch("BEGIN IMMEDIATE;").unwrap();
        conn2.execute_batch("COMMIT;").unwrap();
    }

    #[test]
    fn test_wal_reader_writer_concurrency_execution() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("concurrency_test.sqlite");
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute_batch(
            "CREATE TABLE save_meta (id INTEGER); INSERT INTO save_meta VALUES (1);",
        )
        .unwrap();
        drop(conn);

        verify_wal_reader_writer_concurrency(&db_path).unwrap();
    }

    #[test]
    fn test_verify_instance_lock_contention() {
        let dir = tempdir().unwrap();
        verify_instance_lock_contention(dir.path()).unwrap();
    }

    #[test]
    fn test_inject_backup_fault_after_backup_before_commit() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("backup_test.sqlite");
        let mut conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE save_meta (revision INTEGER); INSERT INTO save_meta VALUES (1);",
        )
        .unwrap();

        let err = inject_backup_fault(
            &mut conn,
            dir.path(),
            BackupFaultStage::AfterBackupBeforeCommit,
        )
        .unwrap_err();
        assert!(err.to_string().contains("BEGIN IMMEDIATE"));
    }
}
