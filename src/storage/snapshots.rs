//! Snapshot nhất quán của `world.sqlite` (T31), restore thành save mới (T32) và
//! an toàn migration (T34).
//!
//! Một snapshot là **một thư mục tự chứa**: `world.sqlite` (bản sao nhất quán qua
//! SQLite Backup API, đã gộp WAL) + `manifest.json` (hash từng tệp). Nhờ vậy snapshot
//! mở được độc lập, không cần `-wal`/`-shm` cũ.

use rusqlite::Connection;
use rusqlite::backup::Backup;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use thiserror::Error;

use crate::domain::ids::SaveId;
use crate::storage::migrations::CURRENT_SCHEMA_VERSION;

/// Tên tệp DB bên trong một snapshot.
pub const SNAPSHOT_DB_FILE: &str = "world.sqlite";
/// Tên tệp manifest bên trong một snapshot.
pub const SNAPSHOT_MANIFEST_FILE: &str = "manifest.json";
/// Phiên bản định dạng manifest hiện tại.
pub const SNAPSHOT_FORMAT_VERSION: u32 = 1;
/// Số snapshot giữ lại mặc định cho mỗi save.
pub const DEFAULT_SNAPSHOT_KEEP: usize = 10;

#[derive(Debug, Error)]
pub enum SnapshotError {
    #[error("Lỗi SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Lỗi I/O: {0}")]
    Io(#[from] std::io::Error),

    #[error("Lỗi JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Manifest snapshot không hợp lệ: {0}")]
    InvalidManifest(String),

    #[error("Hash không khớp cho '{file}': mong đợi {expected}, thực tế {actual}")]
    HashMismatch {
        file: String,
        expected: String,
        actual: String,
    },

    #[error("Snapshot dùng schema {found} mới hơn app hỗ trợ ({supported})")]
    FutureSchema { found: u32, supported: u32 },

    #[error("Đường dẫn không an toàn: {0}")]
    UnsafePath(String),

    #[error("Không tìm thấy snapshot tại '{0}'")]
    NotFound(String),

    #[error("Đích đã tồn tại, không ghi đè: '{0}'")]
    DestinationExists(String),

    #[error("Kiểm tra toàn vẹn thất bại: {0}")]
    IntegrityFailed(String),
}

/// Một tệp trong snapshot kèm hash để phát hiện hỏng/giả mạo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotFile {
    pub name: String,
    pub sha256: String,
    pub bytes: u64,
}

/// Manifest mô tả một snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub format_version: u32,
    pub save_id: String,
    pub revision: u64,
    pub schema_version: u32,
    pub created_at: String,
    pub files: Vec<SnapshotFile>,
}

/// Một snapshot đã đọc từ đĩa.
#[derive(Debug, Clone)]
pub struct SnapshotInfo {
    pub dir: PathBuf,
    pub manifest: SnapshotManifest,
}

impl SnapshotInfo {
    /// Đường dẫn tệp DB của snapshot.
    pub fn db_path(&self) -> PathBuf {
        self.dir.join(SNAPSHOT_DB_FILE)
    }
}

/// SHA-256 (hex) của một mảng byte.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect()
}

/// Tên tệp an toàn: chỉ một thành phần, không phân cách, không `..`.
fn is_safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains(':')
        && name != "."
        && name != ".."
}

/// Tạo snapshot nhất quán của `conn` vào `dest_dir`.
///
/// Dùng SQLite Backup API nên bản sao đã gộp WAL và mở được độc lập. Nếu `dest_dir`
/// đã có nội dung thì ghi đè tệp DB và manifest (dùng cho snapshot định kỳ theo revision).
pub fn create_snapshot(
    conn: &Connection,
    save_id: &SaveId,
    revision: u64,
    dest_dir: impl AsRef<Path>,
    now_iso: &str,
) -> Result<SnapshotManifest, SnapshotError> {
    let dest_dir = dest_dir.as_ref();
    fs::create_dir_all(dest_dir)?;

    let db_path = dest_dir.join(SNAPSHOT_DB_FILE);
    // Xoá bản cũ trước khi backup để tránh trang thừa từ snapshot trước.
    if db_path.exists() {
        fs::remove_file(&db_path)?;
    }

    {
        let mut dst = Connection::open(&db_path)?;
        let backup = Backup::new(conn, &mut dst)?;
        backup.run_to_completion(256, Duration::from_millis(0), None)?;
    }

    let db_bytes = fs::read(&db_path)?;
    let manifest = SnapshotManifest {
        format_version: SNAPSHOT_FORMAT_VERSION,
        save_id: save_id.as_str().to_string(),
        revision,
        schema_version: CURRENT_SCHEMA_VERSION,
        created_at: now_iso.to_string(),
        files: vec![SnapshotFile {
            name: SNAPSHOT_DB_FILE.to_string(),
            sha256: sha256_bytes(&db_bytes),
            bytes: db_bytes.len() as u64,
        }],
    };

    let manifest_path = dest_dir.join(SNAPSHOT_MANIFEST_FILE);
    fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;

    Ok(manifest)
}

/// Đọc và xác minh một snapshot: manifest hợp lệ, tên tệp an toàn, hash khớp.
pub fn verify_snapshot(dir: impl AsRef<Path>) -> Result<SnapshotManifest, SnapshotError> {
    let dir = dir.as_ref();
    let manifest_path = dir.join(SNAPSHOT_MANIFEST_FILE);
    if !manifest_path.is_file() {
        return Err(SnapshotError::NotFound(dir.display().to_string()));
    }

    let manifest: SnapshotManifest = serde_json::from_slice(&fs::read(&manifest_path)?)?;

    if manifest.format_version != SNAPSHOT_FORMAT_VERSION {
        return Err(SnapshotError::InvalidManifest(format!(
            "format_version {} không hỗ trợ (chỉ hỗ trợ {})",
            manifest.format_version, SNAPSHOT_FORMAT_VERSION
        )));
    }
    if manifest.files.is_empty() {
        return Err(SnapshotError::InvalidManifest(
            "manifest không liệt kê tệp nào".to_string(),
        ));
    }

    for file in &manifest.files {
        if !is_safe_file_name(&file.name) {
            return Err(SnapshotError::UnsafePath(file.name.clone()));
        }
        let path = dir.join(&file.name);
        let bytes =
            fs::read(&path).map_err(|_| SnapshotError::NotFound(path.display().to_string()))?;
        let actual = sha256_bytes(&bytes);
        if actual != file.sha256 {
            return Err(SnapshotError::HashMismatch {
                file: file.name.clone(),
                expected: file.sha256.clone(),
                actual,
            });
        }
        if bytes.len() as u64 != file.bytes {
            return Err(SnapshotError::HashMismatch {
                file: file.name.clone(),
                expected: format!("{} byte", file.bytes),
                actual: format!("{} byte", bytes.len()),
            });
        }
    }

    Ok(manifest)
}

/// Liệt kê snapshot trong `root`, mới nhất trước. Bỏ qua thư mục không có manifest hợp lệ.
pub fn list_snapshots(root: impl AsRef<Path>) -> Result<Vec<SnapshotInfo>, SnapshotError> {
    let root = root.as_ref();
    if !root.is_dir() {
        return Ok(Vec::new());
    }

    let mut out = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let dir = entry.path();
        if !dir.join(SNAPSHOT_MANIFEST_FILE).is_file() {
            continue;
        }
        if let Ok(manifest) = verify_snapshot(&dir) {
            out.push(SnapshotInfo { dir, manifest });
        }
    }

    out.sort_by(|a, b| {
        b.manifest
            .created_at
            .cmp(&a.manifest.created_at)
            .then_with(|| b.manifest.revision.cmp(&a.manifest.revision))
    });
    Ok(out)
}

/// Xoá snapshot cũ, chỉ giữ `keep` bản mới nhất.
///
/// Chỉ đụng thư mục con trực tiếp của `root` có manifest hợp lệ — không bao giờ xoá
/// ngoài `root` và không xoá thư mục lạ.
pub fn prune_snapshots(root: impl AsRef<Path>, keep: usize) -> Result<usize, SnapshotError> {
    let root = root.as_ref();
    let snapshots = list_snapshots(root)?;
    let mut removed = 0usize;
    for info in snapshots.into_iter().skip(keep) {
        // Chốt chặn: chỉ xoá khi thư mục nằm ngay dưới root.
        if info.dir.parent() != Some(root) {
            continue;
        }
        fs::remove_dir_all(&info.dir)?;
        removed += 1;
    }
    Ok(removed)
}

/// Khôi phục snapshot thành một save **mới** tại `final_dir`.
///
/// Ghi vào `staging_dir` trước, xác minh hash bản sao, rồi `rename` sang `final_dir`
/// (nguyên tử trên cùng ổ đĩa). Nếu `final_dir` đã tồn tại thì từ chối — save gốc
/// không bao giờ bị ghi đè.
pub fn restore_snapshot_to_new_save(
    snapshot_dir: impl AsRef<Path>,
    staging_dir: impl AsRef<Path>,
    final_dir: impl AsRef<Path>,
) -> Result<SnapshotManifest, SnapshotError> {
    let snapshot_dir = snapshot_dir.as_ref();
    let staging_dir = staging_dir.as_ref();
    let final_dir = final_dir.as_ref();

    let manifest = verify_snapshot(snapshot_dir)?;

    if manifest.schema_version > CURRENT_SCHEMA_VERSION {
        return Err(SnapshotError::FutureSchema {
            found: manifest.schema_version,
            supported: CURRENT_SCHEMA_VERSION,
        });
    }

    if final_dir.exists() {
        return Err(SnapshotError::DestinationExists(
            final_dir.display().to_string(),
        ));
    }

    if staging_dir.exists() {
        fs::remove_dir_all(staging_dir)?;
    }
    fs::create_dir_all(staging_dir)?;

    for file in &manifest.files {
        let src = snapshot_dir.join(&file.name);
        let dst = staging_dir.join(&file.name);
        fs::copy(&src, &dst)?;
        let copied = fs::read(&dst)?;
        let actual = sha256_bytes(&copied);
        if actual != file.sha256 {
            let _ = fs::remove_dir_all(staging_dir);
            return Err(SnapshotError::HashMismatch {
                file: file.name.clone(),
                expected: file.sha256.clone(),
                actual,
            });
        }
    }

    // Manifest đi kèm save mới để lần sau vẫn kiểm được nguồn gốc.
    fs::write(
        staging_dir.join(SNAPSHOT_MANIFEST_FILE),
        serde_json::to_vec_pretty(&manifest)?,
    )?;

    if let Some(parent) = final_dir.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(staging_dir, final_dir)?;

    Ok(manifest)
}

/// Chạy `PRAGMA integrity_check` và `PRAGMA foreign_key_check`.
///
/// Gọi sau migration và trước khi publish save để không bao giờ công bố DB hỏng.
pub fn integrity_check(conn: &Connection) -> Result<(), SnapshotError> {
    let result: String = conn.query_row("PRAGMA integrity_check;", [], |r| r.get(0))?;
    if !result.eq_ignore_ascii_case("ok") {
        return Err(SnapshotError::IntegrityFailed(result));
    }

    let mut stmt = conn.prepare("PRAGMA foreign_key_check;")?;
    let mut rows = stmt.query([])?;
    if let Some(row) = rows.next()? {
        let table: String = row.get(0).unwrap_or_else(|_| "?".to_string());
        let rowid: i64 = row.get(1).unwrap_or(-1);
        return Err(SnapshotError::IntegrityFailed(format!(
            "khoá ngoại hỏng ở bảng '{table}' dòng {rowid}"
        )));
    }

    Ok(())
}

/// Đọc `schema_version` đang ghi trong `save_meta`, nếu có.
pub fn read_schema_version(conn: &Connection) -> Result<Option<u32>, SnapshotError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='save_meta');",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(None);
    }
    let version: Option<u32> = conn
        .query_row("SELECT schema_version FROM save_meta LIMIT 1;", [], |r| {
            r.get(0)
        })
        .ok();
    Ok(version)
}

/// Chụp snapshot phòng hờ **trước** khi chạy migration.
///
/// Trả `Ok(None)` khi save đã ở schema hiện tại (không cần phòng hờ). Nếu migration
/// sau đó lỗi, bản snapshot này vẫn còn để người dùng khôi phục.
pub fn pre_migration_snapshot(
    conn: &Connection,
    save_id: &SaveId,
    backup_root: impl AsRef<Path>,
    now_iso: &str,
) -> Result<Option<SnapshotManifest>, SnapshotError> {
    let Some(version) = read_schema_version(conn)? else {
        // DB trống/chưa có save_meta: chưa có gì để mất.
        return Ok(None);
    };
    if version >= CURRENT_SCHEMA_VERSION {
        return Ok(None);
    }

    let revision: u64 = conn
        .query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap_or(0)
        .max(0) as u64;

    let dir = backup_root
        .as_ref()
        .join(format!("pre_migration_v{version}_r{revision}"));
    let manifest = create_snapshot(conn, save_id, revision, &dir, now_iso)?;
    Ok(Some(manifest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::connection::open_in_memory_connection;
    use crate::storage::migrations::run_migrations;
    use tempfile::TempDir;

    fn migrated_conn() -> Connection {
        let mut conn = open_in_memory_connection().expect("open");
        run_migrations(&mut conn).expect("migrate");
        conn.execute(
            "INSERT INTO save_meta (save_id, schema_version, revision, turn_counter, created_at,
                                    updated_at, lineage_root_id, branch_kind)
             VALUES ('save_snap_1', ?1, 7, 3, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z',
                     'save_snap_1', 'root');",
            rusqlite::params![CURRENT_SCHEMA_VERSION],
        )
        .expect("save_meta");
        conn
    }

    fn save() -> SaveId {
        SaveId::new("save_snap_1").expect("save id")
    }

    #[test]
    fn snapshot_roundtrip_verifies_and_opens_independently() {
        let tmp = TempDir::new().expect("tmp");
        let conn = migrated_conn();
        let dir = tmp.path().join("snap_1");

        let manifest =
            create_snapshot(&conn, &save(), 7, &dir, "2026-01-01T00:00:05Z").expect("create");
        assert_eq!(manifest.revision, 7);
        assert_eq!(manifest.save_id, "save_snap_1");
        assert_eq!(manifest.files.len(), 1);

        let verified = verify_snapshot(&dir).expect("verify");
        assert_eq!(verified, manifest);

        // Mở độc lập: không cần WAL cũ, đọc được dữ liệu.
        let restored = Connection::open(dir.join(SNAPSHOT_DB_FILE)).expect("open snapshot");
        let revision: i64 = restored
            .query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| r.get(0))
            .expect("read revision");
        assert_eq!(revision, 7);
    }

    #[test]
    fn snapshot_detects_tampered_file() {
        let tmp = TempDir::new().expect("tmp");
        let conn = migrated_conn();
        let dir = tmp.path().join("snap_tamper");
        create_snapshot(&conn, &save(), 1, &dir, "2026-01-01T00:00:00Z").expect("create");

        fs::write(dir.join(SNAPSHOT_DB_FILE), b"khong-phai-sqlite").expect("tamper");

        match verify_snapshot(&dir) {
            Err(SnapshotError::HashMismatch { file, .. }) => assert_eq!(file, SNAPSHOT_DB_FILE),
            other => panic!("mong đợi HashMismatch, nhận {other:?}"),
        }
    }

    #[test]
    fn snapshot_rejects_path_traversal_in_manifest() {
        let tmp = TempDir::new().expect("tmp");
        let dir = tmp.path().join("snap_traversal");
        fs::create_dir_all(&dir).expect("mkdir");
        let manifest = SnapshotManifest {
            format_version: SNAPSHOT_FORMAT_VERSION,
            save_id: "save_snap_1".to_string(),
            revision: 1,
            schema_version: 10,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            files: vec![SnapshotFile {
                name: "../escape.sqlite".to_string(),
                sha256: "00".to_string(),
                bytes: 0,
            }],
        };
        fs::write(
            dir.join(SNAPSHOT_MANIFEST_FILE),
            serde_json::to_vec(&manifest).expect("json"),
        )
        .expect("write");

        match verify_snapshot(&dir) {
            Err(SnapshotError::UnsafePath(name)) => assert_eq!(name, "../escape.sqlite"),
            other => panic!("mong đợi UnsafePath, nhận {other:?}"),
        }
    }

    #[test]
    fn prune_keeps_newest_and_never_leaves_root() {
        let tmp = TempDir::new().expect("tmp");
        let conn = migrated_conn();
        let root = tmp.path().join("snapshots");
        fs::create_dir_all(&root).expect("mkdir root");

        for (i, ts) in [
            "2026-01-01T00:00:01Z",
            "2026-01-01T00:00:02Z",
            "2026-01-01T00:00:03Z",
        ]
        .iter()
        .enumerate()
        {
            create_snapshot(&conn, &save(), i as u64, root.join(format!("s{i}")), ts)
                .expect("snap");
        }
        // Thư mục lạ không có manifest — prune không được đụng.
        let stranger = root.join("khong-phai-snapshot");
        fs::create_dir_all(&stranger).expect("mkdir stranger");
        fs::write(stranger.join("giu-lai.txt"), b"x").expect("write");

        let removed = prune_snapshots(&root, 2).expect("prune");
        assert_eq!(removed, 1);
        assert!(!root.join("s0").exists(), "snapshot cũ nhất phải bị xoá");
        assert!(root.join("s1").exists());
        assert!(root.join("s2").exists());
        assert!(stranger.join("giu-lai.txt").exists());
    }

    #[test]
    fn restore_publishes_new_save_and_refuses_to_overwrite() {
        let tmp = TempDir::new().expect("tmp");
        let conn = migrated_conn();
        let snap_dir = tmp.path().join("snap_restore");
        create_snapshot(&conn, &save(), 4, &snap_dir, "2026-01-01T00:00:00Z").expect("create");

        let staging = tmp.path().join("staging_restore");
        let final_dir = tmp.path().join("saves").join("save_restored");
        let manifest =
            restore_snapshot_to_new_save(&snap_dir, &staging, &final_dir).expect("restore");
        assert_eq!(manifest.revision, 4);
        assert!(final_dir.join(SNAPSHOT_DB_FILE).is_file());
        assert!(!staging.exists(), "staging phải được dọn sau khi publish");

        // Lần hai phải từ chối, không ghi đè save đã publish.
        match restore_snapshot_to_new_save(&snap_dir, &staging, &final_dir) {
            Err(SnapshotError::DestinationExists(_)) => {}
            other => panic!("mong đợi DestinationExists, nhận {other:?}"),
        }
    }

    #[test]
    fn restore_rejects_future_schema_snapshot() {
        let tmp = TempDir::new().expect("tmp");
        let conn = migrated_conn();
        let snap_dir = tmp.path().join("snap_future");
        let mut manifest =
            create_snapshot(&conn, &save(), 1, &snap_dir, "2026-01-01T00:00:00Z").expect("create");
        manifest.schema_version = CURRENT_SCHEMA_VERSION + 1;
        fs::write(
            snap_dir.join(SNAPSHOT_MANIFEST_FILE),
            serde_json::to_vec(&manifest).expect("json"),
        )
        .expect("write");

        match restore_snapshot_to_new_save(
            &snap_dir,
            tmp.path().join("stg"),
            tmp.path().join("out"),
        ) {
            Err(SnapshotError::FutureSchema { found, .. }) => {
                assert_eq!(found, CURRENT_SCHEMA_VERSION + 1)
            }
            other => panic!("mong đợi FutureSchema, nhận {other:?}"),
        }
    }

    #[test]
    fn integrity_check_passes_on_migrated_db() {
        let conn = migrated_conn();
        integrity_check(&conn).expect("integrity");
    }

    #[test]
    fn pre_migration_snapshot_skips_when_already_current() {
        let tmp = TempDir::new().expect("tmp");
        let conn = migrated_conn();
        let result = pre_migration_snapshot(&conn, &save(), tmp.path(), "2026-01-01T00:00:00Z")
            .expect("pre snapshot");
        assert!(result.is_none(), "schema hiện tại thì không cần phòng hờ");
    }

    #[test]
    fn pre_migration_snapshot_captures_older_schema() {
        let tmp = TempDir::new().expect("tmp");
        let conn = migrated_conn();
        conn.execute("UPDATE save_meta SET schema_version = 3;", [])
            .expect("downgrade marker");

        let manifest = pre_migration_snapshot(&conn, &save(), tmp.path(), "2026-01-01T00:00:00Z")
            .expect("pre snapshot")
            .expect("phải có snapshot");
        assert_eq!(manifest.revision, 7);
        assert!(tmp.path().join("pre_migration_v3_r7").is_dir());
    }

    #[test]
    fn read_schema_version_returns_none_for_empty_db() {
        let conn = open_in_memory_connection().expect("open");
        assert_eq!(read_schema_version(&conn).expect("read"), None);
    }
}
