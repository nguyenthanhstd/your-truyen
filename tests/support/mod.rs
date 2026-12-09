#![allow(dead_code, unused_imports)]

pub mod character_profile_helper;
pub mod faults;
pub mod http_mock;
pub mod long_session;
pub mod mock_provider;
pub mod world_seed;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tempfile::TempDir;

use your_truyen::domain::ids::{LocationId, RequestId, Revision, SaveId};
use your_truyen::engine::waker::UiWaker;

pub use character_profile_helper::*;
pub use faults::*;
pub use mock_provider::*;
pub use world_seed::*;

#[derive(Default)]
pub struct TestUiWaker {
    pub wake_count: AtomicU64,
}

impl UiWaker for TestUiWaker {
    fn wake(&self) {
        self.wake_count.fetch_add(1, Ordering::SeqCst);
    }
}

impl TestUiWaker {
    pub fn get_wake_count(&self) -> u64 {
        self.wake_count.load(Ordering::SeqCst)
    }
}

pub struct TestHarness {
    pub temp_dir: TempDir,
    pub save_id: SaveId,
    pub db_path: PathBuf,
    pub staging_context_dir: PathBuf,
    pub mock_provider: Arc<MockAiProvider>,
    pub test_waker: Arc<TestUiWaker>,
}

impl Default for TestHarness {
    fn default() -> Self {
        Self::new()
    }
}

impl TestHarness {
    /// Khởi tạo thư mục tạm cô lập, đường dẫn DB, mock provider và test waker
    pub fn new() -> Self {
        let temp_dir = TempDir::new().expect("phải tạo được tempdir cho test harness");
        let save_id = SaveId::new("save_test_001").expect("SaveId hợp lệ");
        let db_path = temp_dir.path().join("world.sqlite");
        let staging_context_dir = temp_dir.path().join("staging").join("context");
        std::fs::create_dir_all(&staging_context_dir).expect("tạo staging context dir");

        Self {
            temp_dir,
            save_id,
            db_path,
            staging_context_dir,
            mock_provider: Arc::new(MockAiProvider::new()),
            test_waker: Arc::new(TestUiWaker::default()),
        }
    }

    /// Mở kết nối SQLite với đầy đủ 4 PRAGMAs bắt buộc theo R2
    pub fn open_connection(&self) -> rusqlite::Connection {
        let conn =
            rusqlite::Connection::open(&self.db_path).expect("phải mở được SQLite connection");
        conn.pragma_update(None, "journal_mode", "WAL")
            .expect("PRAGMA journal_mode=WAL");
        conn.pragma_update(None, "foreign_keys", "ON")
            .expect("PRAGMA foreign_keys=ON");
        conn.pragma_update(None, "synchronous", "FULL")
            .expect("PRAGMA synchronous=FULL");
        conn.pragma_update(None, "busy_timeout", 5000)
            .expect("PRAGMA busy_timeout=5000");
        conn
    }

    /// Khởi tạo schema 0001 và nạp seed thế giới tối thiểu
    pub fn setup_seeded_world(&self) -> (rusqlite::Connection, MinimalWorldSeed) {
        let mut conn = self.open_connection();
        self.apply_schema_0001(&mut conn);
        let seed = WorldSeedBuilder::default()
            .with_save_id(self.save_id.clone())
            .build();
        seed.apply(&mut conn).expect("seed world thành công");
        (conn, seed)
    }

    /// Thực thi toàn bộ migration đã đăng ký để harness có cùng schema với sản phẩm
    pub fn apply_schema_0001(&self, conn: &mut rusqlite::Connection) {
        your_truyen::storage::migrations::run_migrations(conn)
            .expect("migration phải thực thi thành công");
    }
}

/// Helper assertion kiểm tra revision trong save_meta
pub fn assert_revision(conn: &rusqlite::Connection, expected: Revision) {
    let mut stmt = conn
        .prepare("SELECT revision FROM save_meta LIMIT 1")
        .expect("query save_meta");
    let actual_rev_num: i64 = stmt
        .query_row([], |row| row.get(0))
        .expect("phải đọc được revision từ save_meta");
    assert_eq!(
        actual_rev_num,
        expected.as_u64() as i64,
        "revision trong save_meta không khớp"
    );
}

/// Helper assertion kiểm tra vị trí nhân vật trong characters
pub fn assert_player_location(
    conn: &rusqlite::Connection,
    player_id: &str,
    expected_loc: &LocationId,
) {
    let mut stmt = conn
        .prepare("SELECT location_id FROM characters WHERE character_id = ?1")
        .expect("query characters");
    let actual_loc: String = stmt
        .query_row([player_id], |row| row.get(0))
        .expect("phải tìm thấy nhân vật trong characters");
    assert_eq!(
        actual_loc,
        expected_loc.as_str(),
        "vị trí của nhân vật không khớp với mong đợi"
    );
}

/// Helper assertion kiểm tra cache idempotency trong requests
pub fn assert_idempotency_cached(
    conn: &rusqlite::Connection,
    req_id: &RequestId,
    expected_rev: Revision,
) {
    let mut stmt = conn
        .prepare("SELECT status, committed_revision FROM requests WHERE request_id = ?1")
        .expect("query requests");
    let (status, committed_rev): (String, Option<i64>) = stmt
        .query_row([req_id.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("phải tìm thấy request trong bảng requests");
    assert_eq!(status, "committed", "request chưa ở trạng thái committed");
    assert_eq!(
        committed_rev,
        Some(expected_rev.as_u64() as i64),
        "committed_revision không khớp"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_harness_lifecycle_and_pragmas() {
        let harness = TestHarness::new();
        let conn = harness.open_connection();

        let fk: i64 = conn
            .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
            .unwrap();
        let jm: String = conn
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .unwrap();
        let sync: i64 = conn
            .query_row("PRAGMA synchronous;", [], |r| r.get(0))
            .unwrap();
        let timeout: i64 = conn
            .query_row("PRAGMA busy_timeout;", [], |r| r.get(0))
            .unwrap();

        assert_eq!(fk, 1);
        assert_eq!(jm.to_lowercase(), "wal");
        assert_eq!(sync, 2); // 2 = FULL
        assert_eq!(timeout, 5000);
    }

    #[test]
    fn test_harness_setup_seeded_world_and_assertions() {
        let harness = TestHarness::new();
        let (conn, _seed) = harness.setup_seeded_world();

        assert_revision(&conn, Revision::new(1));
        assert_player_location(
            &conn,
            "player_1",
            &LocationId::new("loc_sect_gate").unwrap(),
        );
    }

    #[test]
    fn test_ui_waker_atomic() {
        let waker = TestUiWaker::default();
        assert_eq!(waker.get_wake_count(), 0);
        waker.wake();
        waker.wake();
        assert_eq!(waker.get_wake_count(), 2);
    }
}
