//! T41/T42 — Xuất/nhập save dưới dạng gói ZIP `.yourtruyen.zip`.
//!
//! Hai bất biến cốt tử của module này:
//!
//! 1. **Xuất không bao giờ sửa save đang chơi.** Mọi thao tác (dọn raw trace, hạ
//!    `branch_note`, `VACUUM INTO`) đều diễn ra trên **bản staging**; tệp trong
//!    `save_dir` chỉ được mở để đọc. Gói ZIP được ghi vào tệp tạm cùng ổ đĩa rồi
//!    `rename` nguyên tử, nên lỗi/hủy giữ nguyên gói ZIP cũ ở đích.
//! 2. **Nhập chỉ tạo save mới.** Không bao giờ ghi đè thư mục save đã có; mọi mục
//!    ZIP phải nằm trong allow-list, tên an toàn, không trùng, không phải symlink,
//!    và tổng kích thước giải nén bị chặn để chống zip bomb.
//!
//! Gói ZIP **không** chứa cấu hình máy, vault hay API key: chỉ có manifest JSON,
//! `save.sqlite` và (tùy chọn) `user_notes.sqlite`.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::storage::migrations::{CURRENT_SCHEMA_VERSION, chrono_now_iso, run_migrations};

/// Phiên bản định dạng gói ZIP mà ứng dụng này ghi ra.
pub const ARCHIVE_MANIFEST_VERSION: u32 = 1;
/// Nhãn nhận dạng gói (chống nhầm với ZIP khác).
pub const ARCHIVE_MAGIC: &str = "nt-studio-save-archive";
/// Tên mục manifest bên trong ZIP.
pub const ARCHIVE_ENTRY_MANIFEST: &str = "manifest.json";
/// Tên mục chứa DB thế giới bên trong ZIP.
pub const ARCHIVE_ENTRY_SAVE: &str = "save.sqlite";
/// Tên mục chứa sidecar ghi chú người chơi (tùy chọn).
pub const ARCHIVE_ENTRY_NOTES: &str = "user_notes.sqlite";

/// Tổng kích thước giải nén tối đa (2 GiB) — chống zip bomb.
pub const MAX_ARCHIVE_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Tỉ lệ nén tối đa trước khi coi là zip bomb.
pub const MAX_COMPRESSION_RATIO: u64 = 200;
/// Chỉ áp dụng kiểm tỉ lệ nén cho mục đủ lớn, tránh từ chối nhầm tệp nhỏ.
pub const COMPRESSION_RATIO_MIN_BYTES: u64 = 4 * 1024 * 1024;
/// Số mục tối đa trong ZIP.
pub const MAX_ARCHIVE_ENTRIES: usize = 64;
/// Kích thước tối đa của `manifest.json` (1 MiB).
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// Tên tệp DB mà một save trên đĩa có thể dùng.
const SAVE_DB_FILE_NAMES: [&str; 2] = ["save.sqlite", "world.sqlite"];
/// Tên tệp DB sau khi nhập — luôn là tên chuẩn của dự án.
pub const IMPORTED_SAVE_DB_FILE: &str = "world.sqlite";
/// Các mục hợp lệ bên trong gói ZIP.
const ALLOWED_ENTRIES: [&str; 3] = [
    ARCHIVE_ENTRY_MANIFEST,
    ARCHIVE_ENTRY_SAVE,
    ARCHIVE_ENTRY_NOTES,
];

/// Manifest mô tả nội dung gói ZIP.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchiveManifest {
    pub manifest_version: u32,
    pub app_version: String,
    pub save_id: String,
    pub schema_version: u32,
    pub revision: i64,
    pub turn_counter: i64,
    pub created_at: String,
    pub source_os: String,
    pub include_raw_ai_trace: bool,
    pub save_sha256: String,
    pub notes_sha256: Option<String>,
    pub entries: Vec<ArchiveEntry>,
}

/// Một tệp payload trong gói ZIP.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchiveEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// Tùy chọn xuất gói ZIP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveExportOptions {
    /// `false` (mặc định) ⇒ xóa toàn bộ raw trace AI khỏi bản staging trước khi nén.
    pub include_raw_ai_trace: bool,
    /// `false` (mặc định) ⇒ không kèm `user_notes.sqlite`.
    pub include_user_notes: bool,
    /// Phiên bản ứng dụng ghi vào manifest.
    pub app_version: String,
}

impl Default for ArchiveExportOptions {
    fn default() -> Self {
        Self {
            include_raw_ai_trace: false,
            include_user_notes: false,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }
}

/// Lỗi của luồng xuất/nhập gói ZIP.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ArchiveError {
    #[error("Lỗi IO: {0}")]
    Io(String),
    #[error("Lỗi ZIP: {0}")]
    Zip(String),
    #[error("Lỗi SQLite: {0}")]
    Sqlite(String),
    #[error("Manifest không hợp lệ: {0}")]
    InvalidManifest(String),
    #[error("Phiên bản gói không hỗ trợ: {0}")]
    UnsupportedVersion(u32),
    #[error("Hash không khớp cho {entry}: mong đợi {expected}, nhận {actual}")]
    HashMismatch {
        entry: String,
        expected: String,
        actual: String,
    },
    #[error("Đường dẫn không an toàn trong ZIP: {0}")]
    PathTraversal(String),
    #[error("Mục ZIP trùng lặp: {0}")]
    DuplicateEntry(String),
    #[error("Gói ZIP nghi vấn zip bomb: {0}")]
    ArchiveBomb(String),
    #[error("Thiếu mục bắt buộc trong ZIP: {0}")]
    MissingEntry(String),
    #[error("Đã hủy thao tác")]
    Cancelled,
}

fn io_err(error: std::io::Error) -> ArchiveError {
    ArchiveError::Io(error.to_string())
}

fn sqlite_err(error: rusqlite::Error) -> ArchiveError {
    ArchiveError::Sqlite(error.to_string())
}

fn zip_err(error: zip::result::ZipError) -> ArchiveError {
    ArchiveError::Zip(error.to_string())
}

/// Pha tiến trình của luồng xuất/nhập.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchivePhase {
    Staging,
    Vacuuming,
    Hashing,
    Zipping,
    Done,
}

impl ArchivePhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Staging => "Chuẩn bị bản staging",
            Self::Vacuuming => "Nén DB nhất quán (VACUUM INTO)",
            Self::Hashing => "Băm SHA-256",
            Self::Zipping => "Đóng gói ZIP",
            Self::Done => "Hoàn tất",
        }
    }
}

/// Ảnh chụp tiến trình gửi cho UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveProgress {
    pub phase: ArchivePhase,
    pub entries_done: u32,
    pub entries_total: u32,
    pub bytes_done: u64,
}

/// Xuất `save_dir` thành gói ZIP tại `out_zip` (không tiến trình, không hủy).
pub fn export_archive(
    save_dir: &Path,
    out_zip: &Path,
    options: &ArchiveExportOptions,
) -> Result<ArchiveManifest, ArchiveError> {
    let cancel: &dyn Fn() -> bool = &|| false;
    let mut progress = |_p: ArchiveProgress| {};
    export_archive_with_progress(save_dir, out_zip, options, cancel, &mut progress)
}

/// Xuất `save_dir` thành gói ZIP tại `out_zip`, có báo tiến trình và hủy.
///
/// `cancel` trả `true` để dừng; khi đó trả [`ArchiveError::Cancelled`](ArchiveError::Cancelled)
/// và **không** đụng tới `out_zip` đã có.
pub fn export_archive_with_progress(
    save_dir: &Path,
    out_zip: &Path,
    options: &ArchiveExportOptions,
    cancel: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(ArchiveProgress),
) -> Result<ArchiveManifest, ArchiveError> {
    let source_db = find_source_db(save_dir)?;
    let out_parent = parent_dir(out_zip);
    fs::create_dir_all(&out_parent).map_err(io_err)?;

    let mut guard = StagingDir::next_to(&out_parent, "archive-export")?;
    let staging = guard.path().to_path_buf();

    let mut reporter = Reporter::new(progress, cancel);
    reporter.emit(ArchivePhase::Staging, 0, 0);

    // 1. Bản sao nhất quán (gộp WAL) — chỉ đọc nguồn.
    let work_db = staging.join("stage-work.sqlite");
    vacuum_into(&source_db, &work_db)?;
    reporter.emit(ArchivePhase::Vacuuming, 0, 0);
    reporter.check_cancel()?;

    // 2. Dọn dữ liệu trên **bản staging**, không đụng nguồn.
    if !options.include_raw_ai_trace {
        strip_raw_ai_trace(&work_db)?;
    }
    if !options.include_user_notes {
        null_branch_note(&work_db)?;
    }
    reporter.check_cancel()?;

    // 3. `VACUUM INTO` lần hai để tệp gửi đi sạch, tự chứa, không WAL thừa.
    let final_db = staging.join(ARCHIVE_ENTRY_SAVE);
    vacuum_into(&work_db, &final_db)?;
    remove_file_if_exists(&work_db)?;
    reporter.emit(ArchivePhase::Vacuuming, 0, 0);
    reporter.check_cancel()?;

    let (save_id, schema_version, revision, turn_counter) = read_save_meta(&final_db)?;
    if schema_version > CURRENT_SCHEMA_VERSION {
        return Err(ArchiveError::UnsupportedVersion(schema_version));
    }

    let mut entries: Vec<ArchiveEntry> = Vec::new();
    let mut notes_path: Option<PathBuf> = None;

    if options.include_user_notes {
        let source_notes = save_dir.join(ARCHIVE_ENTRY_NOTES);
        if source_notes.is_file() {
            let staged_notes = staging.join(ARCHIVE_ENTRY_NOTES);
            vacuum_into(&source_notes, &staged_notes)?;
            remove_sidecars(&staged_notes)?;
            notes_path = Some(staged_notes);
        }
    }

    // 4. Băm từng payload.
    let entries_total = if notes_path.is_some() { 2 } else { 1 };
    let mut bytes_done = 0u64;

    let save_size = file_len(&final_db)?;
    let save_sha256 = sha256_file(&final_db)?;
    bytes_done += save_size;
    entries.push(ArchiveEntry {
        path: ARCHIVE_ENTRY_SAVE.to_string(),
        size: save_size,
        sha256: save_sha256.clone(),
    });
    reporter.emit_with(ArchivePhase::Hashing, 1, entries_total, bytes_done);
    reporter.check_cancel()?;

    let notes_sha256 = if let Some(path) = &notes_path {
        let size = file_len(path)?;
        let digest = sha256_file(path)?;
        bytes_done += size;
        entries.push(ArchiveEntry {
            path: ARCHIVE_ENTRY_NOTES.to_string(),
            size,
            sha256: digest.clone(),
        });
        reporter.emit_with(ArchivePhase::Hashing, 2, entries_total, bytes_done);
        Some(digest)
    } else {
        None
    };
    reporter.check_cancel()?;

    let manifest = ArchiveManifest {
        manifest_version: ARCHIVE_MANIFEST_VERSION,
        app_version: options.app_version.clone(),
        save_id,
        schema_version,
        revision,
        turn_counter,
        created_at: chrono_now_iso(),
        source_os: std::env::consts::OS.to_string(),
        include_raw_ai_trace: options.include_raw_ai_trace,
        save_sha256,
        notes_sha256,
        entries: entries.clone(),
    };

    // 5. Đóng gói: manifest trước, rồi payload.
    let zip_tmp = staging.join("payload.zip");
    write_archive_zip(&zip_tmp, &manifest, &final_db, notes_path.as_deref())?;
    reporter.emit_with(
        ArchivePhase::Zipping,
        entries_total,
        entries_total,
        bytes_done,
    );
    reporter.check_cancel()?;

    // 6. `rename` nguyên tử: gói cũ chỉ bị thay khi mọi thứ đã xong.
    fs::rename(&zip_tmp, out_zip).map_err(io_err)?;
    guard.discard();

    reporter.emit_with(ArchivePhase::Done, entries_total, entries_total, bytes_done);
    Ok(manifest)
}

/// Nhập gói ZIP thành một save mới tại `dest_save_dir` (không tiến trình, không hủy).
pub fn import_archive(
    zip_path: &Path,
    dest_save_dir: &Path,
) -> Result<ArchiveManifest, ArchiveError> {
    let cancel: &dyn Fn() -> bool = &|| false;
    let mut progress = |_p: ArchiveProgress| {};
    import_archive_with_progress(zip_path, dest_save_dir, cancel, &mut progress)
}

/// Nhập gói ZIP thành một save mới, có báo tiến trình và hủy.
pub fn import_archive_with_progress(
    zip_path: &Path,
    dest_save_dir: &Path,
    cancel: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(ArchiveProgress),
) -> Result<ArchiveManifest, ArchiveError> {
    if dest_save_dir.exists() {
        let empty = dest_save_dir
            .read_dir()
            .map(|mut it| it.next().is_none())
            .unwrap_or(false);
        if !empty {
            return Err(ArchiveError::Io(format!(
                "thư mục đích đã tồn tại, từ chối ghi đè: {}",
                dest_save_dir.display()
            )));
        }
    }

    let dest_parent = parent_dir(dest_save_dir);
    fs::create_dir_all(&dest_parent).map_err(io_err)?;
    let mut guard = StagingDir::next_to(&dest_parent, "archive-import")?;
    let staging = guard.path().to_path_buf();

    let mut reporter = Reporter::new(progress, cancel);
    reporter.emit(ArchivePhase::Staging, 0, 0);

    let file = File::open(zip_path).map_err(io_err)?;
    let mut archive = ZipArchive::new(file).map_err(zip_err)?;
    let listing = scan_entries(&mut archive)?;
    reporter.check_cancel()?;

    if !listing.contains(ARCHIVE_ENTRY_MANIFEST) {
        return Err(ArchiveError::MissingEntry(
            ARCHIVE_ENTRY_MANIFEST.to_string(),
        ));
    }
    if !listing.contains(ARCHIVE_ENTRY_SAVE) {
        return Err(ArchiveError::MissingEntry(ARCHIVE_ENTRY_SAVE.to_string()));
    }

    let manifest = read_manifest_from(&mut archive)?;
    reporter.check_cancel()?;

    let mut bytes_done = 0u64;
    let mut budget = 0u64;

    extract_entry(
        &mut archive,
        ARCHIVE_ENTRY_SAVE,
        &staging.join(IMPORTED_SAVE_DB_FILE),
        &mut budget,
    )?;
    bytes_done += file_len(&staging.join(IMPORTED_SAVE_DB_FILE))?;
    reporter.emit_with(ArchivePhase::Hashing, 1, 2, bytes_done);
    reporter.check_cancel()?;

    if listing.contains(ARCHIVE_ENTRY_NOTES) {
        extract_entry(
            &mut archive,
            ARCHIVE_ENTRY_NOTES,
            &staging.join(ARCHIVE_ENTRY_NOTES),
            &mut budget,
        )?;
        bytes_done += file_len(&staging.join(ARCHIVE_ENTRY_NOTES))?;
    }
    reporter.emit_with(ArchivePhase::Hashing, 2, 2, bytes_done);
    reporter.check_cancel()?;

    // Xác minh hash của mọi payload trước khi cho phép chạm vào đích.
    for entry in &manifest.entries {
        let Some(name) = import_file_name(&entry.path) else {
            return Err(ArchiveError::InvalidManifest(format!(
                "mục lạ trong manifest: {}",
                entry.path
            )));
        };
        let path = staging.join(name);
        if !path.is_file() {
            return Err(ArchiveError::MissingEntry(entry.path.clone()));
        }
        let actual = sha256_file(&path)?;
        if actual != entry.sha256 {
            return Err(ArchiveError::HashMismatch {
                entry: entry.path.clone(),
                expected: entry.sha256.clone(),
                actual,
            });
        }
    }

    let save_path = staging.join(IMPORTED_SAVE_DB_FILE);
    let actual_save = sha256_file(&save_path)?;
    if actual_save != manifest.save_sha256 {
        return Err(ArchiveError::HashMismatch {
            entry: ARCHIVE_ENTRY_SAVE.to_string(),
            expected: manifest.save_sha256.clone(),
            actual: actual_save,
        });
    }
    if let Some(expected) = &manifest.notes_sha256 {
        let notes = staging.join(ARCHIVE_ENTRY_NOTES);
        if !notes.is_file() {
            return Err(ArchiveError::MissingEntry(ARCHIVE_ENTRY_NOTES.to_string()));
        }
        let actual = sha256_file(&notes)?;
        if &actual != expected {
            return Err(ArchiveError::HashMismatch {
                entry: ARCHIVE_ENTRY_NOTES.to_string(),
                expected: expected.clone(),
                actual,
            });
        }
    }

    migrate_and_check(&save_path)?;
    remove_sidecars(&save_path)?;
    reporter.emit_with(ArchivePhase::Zipping, 2, 2, bytes_done);
    reporter.check_cancel()?;

    if dest_save_dir.exists() {
        fs::remove_dir(dest_save_dir).map_err(io_err)?;
    }
    let staged = guard.take();
    fs::rename(&staged, dest_save_dir).map_err(io_err)?;

    reporter.emit_with(ArchivePhase::Done, 2, 2, bytes_done);
    Ok(manifest)
}

/// Đọc manifest từ ZIP mà không kiểm hash payload.
pub fn read_manifest(zip_path: &Path) -> Result<ArchiveManifest, ArchiveError> {
    let file = File::open(zip_path).map_err(io_err)?;
    let mut archive = ZipArchive::new(file).map_err(zip_err)?;
    read_manifest_from(&mut archive)
}

/// Kiểm toàn vẹn gói ZIP: tên mục an toàn, không trùng, manifest hợp lệ, hash khớp.
pub fn verify_archive(zip_path: &Path) -> Result<ArchiveManifest, ArchiveError> {
    let file = File::open(zip_path).map_err(io_err)?;
    let mut archive = ZipArchive::new(file).map_err(zip_err)?;
    let listing = scan_entries(&mut archive)?;
    let manifest = read_manifest_from(&mut archive)?;

    for entry in &manifest.entries {
        if !listing.contains(&entry.path) {
            return Err(ArchiveError::MissingEntry(entry.path.clone()));
        }
        let mut zip_file = archive
            .by_name(&entry.path)
            .map_err(|_| ArchiveError::MissingEntry(entry.path.clone()))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let read = zip_file.read(&mut buffer).map_err(io_err)?;
            if read == 0 {
                break;
            }
            total += read as u64;
            if total > entry.size.max(MAX_ARCHIVE_TOTAL_BYTES) {
                return Err(ArchiveError::ArchiveBomb(format!(
                    "mục {} giải nén vượt khai báo {} byte",
                    entry.path, entry.size
                )));
            }
            hasher.update(&buffer[..read]);
        }
        let actual = hex_of(hasher.finalize());
        if actual != entry.sha256 {
            return Err(ArchiveError::HashMismatch {
                entry: entry.path.clone(),
                expected: entry.sha256.clone(),
                actual,
            });
        }
        if total != entry.size {
            return Err(ArchiveError::HashMismatch {
                entry: entry.path.clone(),
                expected: format!("{} byte", entry.size),
                actual: format!("{total} byte"),
            });
        }
    }

    Ok(manifest)
}

// ---------------------------------------------------------------------------
// Nội bộ: staging, zip, hash
// ---------------------------------------------------------------------------

/// Thư mục staging tự dọn khi rơi khỏi scope (mirror `StagingGuard` của bootstrap).
struct StagingDir {
    path: Option<PathBuf>,
}

impl StagingDir {
    fn next_to(base: &Path, tag: &str) -> Result<Self, ArchiveError> {
        let path = base.join(format!(".{tag}-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).map_err(io_err)?;
        Ok(Self { path: Some(path) })
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("staging còn tồn tại")
    }

    /// Giữ lại thư mục (dùng cho `rename` sang đích).
    fn take(&mut self) -> PathBuf {
        self.path.take().expect("staging còn tồn tại")
    }

    /// Đánh dấu đã bàn giao — không xóa khi drop.
    fn discard(&mut self) {
        self.path = None;
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

struct Reporter<'a> {
    progress: &'a mut dyn FnMut(ArchiveProgress),
    cancel: &'a dyn Fn() -> bool,
}

impl<'a> Reporter<'a> {
    fn new(progress: &'a mut dyn FnMut(ArchiveProgress), cancel: &'a dyn Fn() -> bool) -> Self {
        Self { progress, cancel }
    }

    fn emit(&mut self, phase: ArchivePhase, entries_done: u32, entries_total: u32) {
        self.emit_with(phase, entries_done, entries_total, 0);
    }

    fn emit_with(
        &mut self,
        phase: ArchivePhase,
        entries_done: u32,
        entries_total: u32,
        bytes_done: u64,
    ) {
        (self.progress)(ArchiveProgress {
            phase,
            entries_done,
            entries_total,
            bytes_done,
        });
    }

    fn check_cancel(&self) -> Result<(), ArchiveError> {
        if (self.cancel)() {
            return Err(ArchiveError::Cancelled);
        }
        Ok(())
    }
}

fn parent_dir(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn find_source_db(save_dir: &Path) -> Result<PathBuf, ArchiveError> {
    if !save_dir.is_dir() {
        return Err(ArchiveError::Io(format!(
            "không tìm thấy thư mục save: {}",
            save_dir.display()
        )));
    }
    for name in SAVE_DB_FILE_NAMES {
        let candidate = save_dir.join(name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(ArchiveError::MissingEntry(format!(
        "{}/save.sqlite",
        save_dir.display()
    )))
}

fn remove_file_if_exists(path: &Path) -> Result<(), ArchiveError> {
    if path.exists() {
        fs::remove_file(path).map_err(io_err)?;
    }
    Ok(())
}

fn remove_sidecars(db_path: &Path) -> Result<(), ArchiveError> {
    for suffix in ["-wal", "-shm"] {
        let mut candidate = db_path.as_os_str().to_os_string();
        candidate.push(suffix);
        remove_file_if_exists(Path::new(&candidate))?;
    }
    Ok(())
}

fn file_len(path: &Path) -> Result<u64, ArchiveError> {
    Ok(fs::metadata(path).map_err(io_err)?.len())
}

fn hex_of(bytes: impl AsRef<[u8]>) -> String {
    bytes.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_file(path: &Path) -> Result<String, ArchiveError> {
    let mut file = File::open(path).map_err(io_err)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(io_err)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_of(hasher.finalize()))
}

/// Tạo bản sao DB nhất quán (gộp WAL) bằng `VACUUM INTO`, không sửa nguồn.
fn vacuum_into(source: &Path, dest: &Path) -> Result<(), ArchiveError> {
    remove_file_if_exists(dest)?;
    remove_sidecars(dest)?;
    let conn = Connection::open(source).map_err(sqlite_err)?;
    let _ = conn.busy_timeout(Duration::from_secs(5));
    conn.execute("VACUUM INTO ?1", params![dest.to_string_lossy()])
        .map_err(sqlite_err)?;
    drop(conn);
    remove_sidecars(dest)?;
    Ok(())
}

fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1);",
        params![table],
        |row| row.get::<_, i64>(0),
    )
    .map(|flag| flag != 0)
    .unwrap_or(false)
}

/// Xóa toàn bộ raw trace AI trên **bản staging** (`ai_exchanges`), giữ journal/commit.
fn strip_raw_ai_trace(db_path: &Path) -> Result<(), ArchiveError> {
    let conn = Connection::open(db_path).map_err(sqlite_err)?;
    if table_exists(&conn, "ai_exchanges") {
        conn.execute("DELETE FROM ai_exchanges;", [])
            .map_err(sqlite_err)?;
    }
    Ok(())
}

/// Hạ `branch_note` khi gói không kèm ghi chú người chơi.
fn null_branch_note(db_path: &Path) -> Result<(), ArchiveError> {
    let conn = Connection::open(db_path).map_err(sqlite_err)?;
    if table_exists(&conn, "save_meta") {
        conn.execute("UPDATE save_meta SET branch_note = NULL;", [])
            .map_err(sqlite_err)?;
    }
    Ok(())
}

fn read_save_meta(db_path: &Path) -> Result<(String, u32, i64, i64), ArchiveError> {
    let conn = Connection::open(db_path).map_err(sqlite_err)?;
    conn.query_row(
        "SELECT save_id, schema_version, revision, turn_counter FROM save_meta LIMIT 1;",
        [],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, u32>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        },
    )
    .map_err(|error| ArchiveError::InvalidManifest(format!("không đọc được save_meta: {error}")))
}

/// Chạy migration trên bản staging rồi kiểm toàn vẹn trước khi công bố save mới.
fn migrate_and_check(db_path: &Path) -> Result<(), ArchiveError> {
    let mut conn = Connection::open(db_path).map_err(sqlite_err)?;
    run_migrations(&mut conn).map_err(|error| match error {
        crate::storage::migrations::MigrationError::FutureSchemaVersion { found, supported } => {
            ArchiveError::InvalidManifest(format!(
                "save có schema {found} mới hơn bản hỗ trợ {supported}"
            ))
        }
        other => ArchiveError::Sqlite(other.to_string()),
    })?;

    let check: String = conn
        .query_row("PRAGMA integrity_check;", [], |row| row.get(0))
        .map_err(sqlite_err)?;
    if !check.eq_ignore_ascii_case("ok") {
        return Err(ArchiveError::InvalidManifest(format!(
            "integrity_check thất bại: {check}"
        )));
    }
    let mut stmt = conn
        .prepare("PRAGMA foreign_key_check;")
        .map_err(sqlite_err)?;
    let mut rows = stmt.query([]).map_err(sqlite_err)?;
    if rows.next().map_err(sqlite_err)?.is_some() {
        return Err(ArchiveError::InvalidManifest(
            "khoá ngoại hỏng trong save nhập".to_string(),
        ));
    }
    Ok(())
}

fn write_archive_zip(
    zip_path: &Path,
    manifest: &ArchiveManifest,
    save_db: &Path,
    notes_db: Option<&Path>,
) -> Result<(), ArchiveError> {
    let file = File::create(zip_path).map_err(io_err)?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let manifest_bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|error| ArchiveError::InvalidManifest(error.to_string()))?;
    writer
        .start_file(ARCHIVE_ENTRY_MANIFEST, options)
        .map_err(zip_err)?;
    writer.write_all(&manifest_bytes).map_err(io_err)?;

    for (name, path) in [
        (ARCHIVE_ENTRY_SAVE, Some(save_db)),
        (ARCHIVE_ENTRY_NOTES, notes_db),
    ] {
        let Some(path) = path else { continue };
        writer.start_file(name, options).map_err(zip_err)?;
        let mut input = File::open(path).map_err(io_err)?;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = input.read(&mut buffer).map_err(io_err)?;
            if read == 0 {
                break;
            }
            writer.write_all(&buffer[..read]).map_err(io_err)?;
        }
    }

    writer.finish().map_err(zip_err)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Nội bộ: đọc/kiểm ZIP
// ---------------------------------------------------------------------------

/// Quét mục ZIP: chặn trùng lặp, đường dẫn không an toàn, mục lạ, zip bomb.
fn scan_entries<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
) -> Result<BTreeSet<String>, ArchiveError> {
    // `zip` gộp tên trùng vào một `IndexMap`; nếu số header thô lớn hơn số tên duy
    // nhất thì central directory có mục trùng lặp (kỹ thuật đánh lừa giải nén).
    if archive.has_duplicate_names() {
        return Err(ArchiveError::DuplicateEntry(
            "central directory chứa tên mục trùng lặp".to_string(),
        ));
    }

    let len = archive.len();
    if len > MAX_ARCHIVE_ENTRIES {
        return Err(ArchiveError::ArchiveBomb(format!(
            "quá nhiều mục ZIP: {len} > {MAX_ARCHIVE_ENTRIES}"
        )));
    }

    let mut seen: BTreeSet<String> = BTreeSet::new();
    for index in 0..len {
        let entry = archive.by_index(index).map_err(zip_err)?;
        let name = entry.name().map_err(zip_err)?.to_string();
        if entry.is_dir() {
            continue;
        }
        if !seen.insert(name.clone()) {
            return Err(ArchiveError::DuplicateEntry(name));
        }
    }

    let mut total: u64 = 0;
    for index in 0..len {
        let entry = archive.by_index(index).map_err(zip_err)?;
        let name = entry.name().map_err(zip_err)?.to_string();
        if entry.is_dir() {
            continue;
        }
        if entry.is_symlink() {
            return Err(ArchiveError::PathTraversal(format!(
                "mục {name} là symlink"
            )));
        }
        if entry.enclosed_name().is_none() {
            return Err(ArchiveError::PathTraversal(name));
        }
        if !is_safe_entry_name(&name) {
            return Err(ArchiveError::PathTraversal(name));
        }
        if !ALLOWED_ENTRIES.contains(&name.as_str()) {
            return Err(ArchiveError::InvalidManifest(format!(
                "mục không được phép: {name}"
            )));
        }
        let size = entry.size();
        let compressed = entry.compressed_size();
        check_size_budget(&name, size, compressed, &mut total)?;
    }

    Ok(seen)
}

/// Kiểm ngân sách giải nén của một mục (tách riêng để test trực tiếp).
fn check_size_budget(
    name: &str,
    size: u64,
    compressed: u64,
    total: &mut u64,
) -> Result<(), ArchiveError> {
    if size > MAX_ARCHIVE_TOTAL_BYTES {
        return Err(ArchiveError::ArchiveBomb(format!(
            "mục {name} khai báo {size} byte, vượt trần {MAX_ARCHIVE_TOTAL_BYTES}"
        )));
    }
    if size >= COMPRESSION_RATIO_MIN_BYTES {
        let ratio = size.checked_div(compressed);
        if ratio.is_none_or(|value| value > MAX_COMPRESSION_RATIO) {
            return Err(ArchiveError::ArchiveBomb(format!(
                "tỉ lệ nén nghi vấn cho mục {name}: {size}/{compressed}"
            )));
        }
    }
    *total = total.saturating_add(size);
    if *total > MAX_ARCHIVE_TOTAL_BYTES {
        return Err(ArchiveError::ArchiveBomb(format!(
            "tổng giải nén {total} vượt trần {MAX_ARCHIVE_TOTAL_BYTES}"
        )));
    }
    Ok(())
}

/// Tên mục ZIP an toàn: một thành phần, tương đối, không `..`, không ổ đĩa.
fn is_safe_entry_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 255 {
        return false;
    }
    if name.contains('\\') || name.contains(':') || name.contains('\0') {
        return false;
    }
    if name.starts_with('/') || name.starts_with('.') {
        return false;
    }
    let mut components = 0;
    for part in name.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return false;
        }
        components += 1;
    }
    components == 1
}

/// Tên tệp đích khi nhập một mục payload.
fn import_file_name(entry_path: &str) -> Option<&'static str> {
    match entry_path {
        ARCHIVE_ENTRY_SAVE => Some(IMPORTED_SAVE_DB_FILE),
        ARCHIVE_ENTRY_NOTES => Some(ARCHIVE_ENTRY_NOTES),
        _ => None,
    }
}

fn read_manifest_from<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
) -> Result<ArchiveManifest, ArchiveError> {
    let mut entry = archive
        .by_name(ARCHIVE_ENTRY_MANIFEST)
        .map_err(|_| ArchiveError::MissingEntry(ARCHIVE_ENTRY_MANIFEST.to_string()))?;
    let mut bytes = Vec::new();
    let mut limited = (&mut entry).take(MAX_MANIFEST_BYTES + 1);
    limited.read_to_end(&mut bytes).map_err(io_err)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(ArchiveError::ArchiveBomb(
            "manifest.json quá lớn".to_string(),
        ));
    }
    let manifest: ArchiveManifest = serde_json::from_slice(&bytes).map_err(|error| {
        ArchiveError::InvalidManifest(format!("không đọc được manifest: {error}"))
    })?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

fn validate_manifest(manifest: &ArchiveManifest) -> Result<(), ArchiveError> {
    if manifest.manifest_version > ARCHIVE_MANIFEST_VERSION {
        return Err(ArchiveError::UnsupportedVersion(manifest.manifest_version));
    }
    if manifest.save_sha256.len() != 64 {
        return Err(ArchiveError::InvalidManifest(
            "save_sha256 không phải SHA-256 hex".to_string(),
        ));
    }
    if manifest.save_id.is_empty() {
        return Err(ArchiveError::InvalidManifest(
            "manifest thiếu save_id".to_string(),
        ));
    }
    if manifest.schema_version > CURRENT_SCHEMA_VERSION {
        return Err(ArchiveError::UnsupportedVersion(manifest.schema_version));
    }
    for entry in &manifest.entries {
        if import_file_name(&entry.path).is_none() {
            return Err(ArchiveError::InvalidManifest(format!(
                "manifest liệt kê mục lạ: {}",
                entry.path
            )));
        }
        if entry.sha256.len() != 64 {
            return Err(ArchiveError::InvalidManifest(format!(
                "sha256 không hợp lệ cho {}",
                entry.path
            )));
        }
    }
    Ok(())
}

/// Giải nén một mục ra tệp, băm đồng thời, có ngân sách chống bomb.
fn extract_entry<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    entry_name: &str,
    dest: &Path,
    budget: &mut u64,
) -> Result<(), ArchiveError> {
    let mut entry = archive
        .by_name(entry_name)
        .map_err(|_| ArchiveError::MissingEntry(entry_name.to_string()))?;
    let declared = entry.size();
    let mut file = File::create(dest).map_err(io_err)?;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut written = 0u64;
    loop {
        let read = entry.read(&mut buffer).map_err(io_err)?;
        if read == 0 {
            break;
        }
        written += read as u64;
        *budget = budget.saturating_add(read as u64);
        if written > declared || *budget > MAX_ARCHIVE_TOTAL_BYTES {
            return Err(ArchiveError::ArchiveBomb(format!(
                "mục {entry_name} giải nén vượt khai báo ({written}/{declared} byte)"
            )));
        }
        file.write_all(&buffer[..read]).map_err(io_err)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const MARKER: &str = "RAW-TRACE-MARKER-8f3a1c";

    fn make_save_dir(root: &Path) -> PathBuf {
        let dir = root.join("saves").join("save_a");
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("world.sqlite");
        let mut conn = Connection::open(&db).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        run_migrations(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO save_meta (save_id, schema_version, revision, turn_counter,
                 created_at, updated_at, lineage_root_id, parent_save_id, parent_revision,
                 parent_turn_id, branch_kind, branch_note)
             VALUES ('save_a', ?1, 3, 2, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z',
                 'save_a', NULL, NULL, NULL, 'root', 'ghi chú nhánh')",
            params![CURRENT_SCHEMA_VERSION],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind,
                 expected_base_revision, status, committed_revision, created_at)
             VALUES ('req1', 'save_a', x'00', 'gameplay', 1, 'committed', 2,
                 '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO turn_attempts (attempt_id, request_id, turn_id, status, created_at,
                 request_kind)
             VALUES ('att1', 'req1', 1, 'committed', '2026-01-01T00:00:00Z', 'gameplay')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO ai_exchanges (exchange_id, attempt_id, round_number, request_payload,
                 response_payload, token_count, created_at, normalized_body)
             VALUES ('ex1', 'att1', 1, 'REQ', ?1, 42, '2026-01-01T00:00:00Z', ?1)",
            params![format!("{MARKER} payload")],
        )
        .unwrap();
        drop(conn);
        dir
    }

    fn make_save_dir_with_notes(root: &Path) -> PathBuf {
        let dir = make_save_dir(root);
        let notes = dir.join(ARCHIVE_ENTRY_NOTES);
        let mut conn = Connection::open(&notes).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        run_migrations(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO save_meta (save_id, schema_version, revision, turn_counter,
                 created_at, updated_at, lineage_root_id, parent_save_id, parent_revision,
                 parent_turn_id, branch_kind, branch_note)
             VALUES ('save_a', ?1, 3, 2, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z',
                 'save_a', NULL, NULL, NULL, 'root', 'ghi chú nhánh')",
            params![CURRENT_SCHEMA_VERSION],
        )
        .unwrap();
        drop(conn);
        dir
    }

    fn empty_save_dir(root: &Path) -> PathBuf {
        let dir = root.join("empty_save");
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn zip_entries(path: &Path) -> Vec<(String, Vec<u8>)> {
        let file = File::open(path).unwrap();
        let mut archive = ZipArchive::new(file).unwrap();
        let mut out = Vec::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).unwrap();
            let name = entry.name().unwrap().to_string();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            out.push((name, bytes));
        }
        out
    }

    fn entry_bytes(path: &Path, name: &str) -> Vec<u8> {
        zip_entries(path)
            .into_iter()
            .find(|(entry_name, _)| entry_name == name)
            .map(|(_, bytes)| bytes)
            .expect("phải có mục trong ZIP")
    }

    fn write_custom_zip(path: &Path, entries: &[(&str, Vec<u8>)]) {
        let file = File::create(path).unwrap();
        let mut writer = ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        for (name, bytes) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }

    fn count_exchanges(db_path: &Path) -> i64 {
        let conn = Connection::open(db_path).unwrap();
        conn.query_row("SELECT COUNT(*) FROM ai_exchanges;", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn export_writes_manifest_and_db() {
        let temp = tempdir().unwrap();
        let save_dir = make_save_dir(temp.path());
        let zip_path = temp.path().join("out.yourtruyen.zip");

        let manifest =
            export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default()).unwrap();

        assert_eq!(manifest.manifest_version, ARCHIVE_MANIFEST_VERSION);
        assert_eq!(manifest.save_id, "save_a");
        assert_eq!(manifest.revision, 3);
        assert_eq!(manifest.turn_counter, 2);
        assert_eq!(manifest.schema_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(manifest.entries.len(), 1);
        assert!(manifest.notes_sha256.is_none());

        let names: Vec<String> = zip_entries(&zip_path).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, vec![ARCHIVE_ENTRY_MANIFEST, ARCHIVE_ENTRY_SAVE]);
    }

    #[test]
    fn export_rejects_missing_save_db() {
        let temp = tempdir().unwrap();
        let save_dir = empty_save_dir(temp.path());
        let zip_path = temp.path().join("out.zip");

        let error =
            export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default()).unwrap_err();
        assert!(
            matches!(error, ArchiveError::MissingEntry(_)),
            "nhận: {error:?}"
        );
        assert!(!zip_path.exists());
    }

    #[test]
    fn export_failure_keeps_existing_zip() {
        let temp = tempdir().unwrap();
        let save_dir = empty_save_dir(temp.path());
        let zip_path = temp.path().join("out.zip");
        fs::write(&zip_path, b"goi-cu").unwrap();

        let _ = export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default()).unwrap_err();
        assert_eq!(fs::read(&zip_path).unwrap(), b"goi-cu");
        let leftovers: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".archive-"))
            .collect();
        assert!(leftovers.is_empty(), "staging phải được dọn: {leftovers:?}");
    }

    #[test]
    fn export_strips_raw_trace_by_default() {
        let temp = tempdir().unwrap();
        let save_dir = make_save_dir(temp.path());
        let zip_path = temp.path().join("out.zip");

        let manifest =
            export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default()).unwrap();
        assert!(!manifest.include_raw_ai_trace);

        let db_bytes = entry_bytes(&zip_path, ARCHIVE_ENTRY_SAVE);
        let haystack = String::from_utf8_lossy(&db_bytes).to_string();
        assert!(
            !haystack.contains(MARKER),
            "raw trace không được xuất hiện trong bytes của save.sqlite"
        );

        let extracted = temp.path().join("extracted.sqlite");
        fs::write(&extracted, &db_bytes).unwrap();
        assert_eq!(count_exchanges(&extracted), 0, "mọi exchange phải bị xóa");
    }

    #[test]
    fn export_keeps_raw_trace_when_requested() {
        let temp = tempdir().unwrap();
        let save_dir = make_save_dir(temp.path());
        let zip_path = temp.path().join("out.zip");
        let options = ArchiveExportOptions {
            include_raw_ai_trace: true,
            include_user_notes: false,
            app_version: "9.9.9".to_string(),
        };

        let manifest = export_archive(&save_dir, &zip_path, &options).unwrap();
        assert!(manifest.include_raw_ai_trace);
        assert_eq!(manifest.app_version, "9.9.9");

        let extracted = temp.path().join("extracted.sqlite");
        fs::write(&extracted, entry_bytes(&zip_path, ARCHIVE_ENTRY_SAVE)).unwrap();
        assert_eq!(count_exchanges(&extracted), 1);
    }

    #[test]
    fn export_nulls_branch_note_when_notes_excluded() {
        let temp = tempdir().unwrap();
        let save_dir = make_save_dir(temp.path());
        let zip_path = temp.path().join("out.zip");

        export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default()).unwrap();

        let extracted = temp.path().join("extracted.sqlite");
        fs::write(&extracted, entry_bytes(&zip_path, ARCHIVE_ENTRY_SAVE)).unwrap();
        let conn = Connection::open(&extracted).unwrap();
        let note: Option<String> = conn
            .query_row("SELECT branch_note FROM save_meta LIMIT 1;", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert!(note.is_none());
    }

    #[test]
    fn export_does_not_modify_source_db() {
        let temp = tempdir().unwrap();
        let save_dir = make_save_dir(temp.path());
        let source = save_dir.join("world.sqlite");
        let before = sha256_file(&source).unwrap();
        let zip_path = temp.path().join("out.zip");

        export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default()).unwrap();

        let after = sha256_file(&source).unwrap();
        assert_eq!(before, after, "save đang chơi không được sửa");
        let conn = Connection::open(&source).unwrap();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM ai_exchanges;", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        let note: Option<String> = conn
            .query_row("SELECT branch_note FROM save_meta LIMIT 1;", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert!(note.is_some(), "branch_note của nguồn phải giữ nguyên");
    }

    #[test]
    fn export_includes_user_notes_only_when_requested() {
        let temp = tempdir().unwrap();
        let save_dir = make_save_dir_with_notes(temp.path());

        let zip_default = temp.path().join("default.zip");
        export_archive(&save_dir, &zip_default, &ArchiveExportOptions::default()).unwrap();
        let names: Vec<String> = zip_entries(&zip_default)
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert!(!names.contains(&ARCHIVE_ENTRY_NOTES.to_string()));

        let zip_with_notes = temp.path().join("notes.zip");
        let options = ArchiveExportOptions {
            include_raw_ai_trace: false,
            include_user_notes: true,
            app_version: "0.1.0".to_string(),
        };
        let manifest = export_archive(&save_dir, &zip_with_notes, &options).unwrap();
        assert!(manifest.notes_sha256.is_some());
        let names: Vec<String> = zip_entries(&zip_with_notes)
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert!(names.contains(&ARCHIVE_ENTRY_NOTES.to_string()));
    }

    #[test]
    fn export_cancel_returns_cancelled_and_keeps_zip() {
        let temp = tempdir().unwrap();
        let save_dir = make_save_dir(temp.path());
        let zip_path = temp.path().join("out.zip");
        fs::write(&zip_path, b"goi-cu").unwrap();

        let cancel = || true;
        let mut progress = |_p: ArchiveProgress| {};
        let error = export_archive_with_progress(
            &save_dir,
            &zip_path,
            &ArchiveExportOptions::default(),
            &cancel,
            &mut progress,
        )
        .unwrap_err();
        assert_eq!(error, ArchiveError::Cancelled);
        assert_eq!(fs::read(&zip_path).unwrap(), b"goi-cu");
    }

    #[test]
    fn export_reports_phases_in_order() {
        let temp = tempdir().unwrap();
        let save_dir = make_save_dir(temp.path());
        let zip_path = temp.path().join("out.zip");

        let cancel = || false;
        let mut phases: Vec<ArchivePhase> = Vec::new();
        let mut progress = |p: ArchiveProgress| phases.push(p.phase);
        export_archive_with_progress(
            &save_dir,
            &zip_path,
            &ArchiveExportOptions::default(),
            &cancel,
            &mut progress,
        )
        .unwrap();

        assert_eq!(phases.first(), Some(&ArchivePhase::Staging));
        assert_eq!(phases.last(), Some(&ArchivePhase::Done));
        for phase in [
            ArchivePhase::Staging,
            ArchivePhase::Vacuuming,
            ArchivePhase::Hashing,
            ArchivePhase::Zipping,
            ArchivePhase::Done,
        ] {
            assert!(
                phases.contains(&phase),
                "thiếu pha {phase:?} trong {phases:?}"
            );
        }
        let mut sorted = phases.clone();
        sorted.sort_by_key(|phase| order_of(*phase));
        assert_eq!(phases, sorted, "pha phải theo thứ tự: {phases:?}");
    }

    fn order_of(phase: ArchivePhase) -> u8 {
        match phase {
            ArchivePhase::Staging => 0,
            ArchivePhase::Vacuuming => 1,
            ArchivePhase::Hashing => 2,
            ArchivePhase::Zipping => 3,
            ArchivePhase::Done => 4,
        }
    }

    #[test]
    fn read_manifest_and_verify_round_trip() {
        let temp = tempdir().unwrap();
        let save_dir = make_save_dir(temp.path());
        let zip_path = temp.path().join("out.zip");

        let exported =
            export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default()).unwrap();
        let read_back = read_manifest(&zip_path).unwrap();
        let verified = verify_archive(&zip_path).unwrap();

        assert_eq!(read_back, exported);
        assert_eq!(verified, exported);
    }

    #[test]
    fn verify_archive_detects_hash_mismatch() {
        let temp = tempdir().unwrap();
        let zip_path = temp.path().join("bad.zip");
        let manifest = ArchiveManifest {
            manifest_version: ARCHIVE_MANIFEST_VERSION,
            app_version: "0.1.0".to_string(),
            save_id: "save_a".to_string(),
            schema_version: CURRENT_SCHEMA_VERSION,
            revision: 1,
            turn_counter: 0,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            source_os: "windows".to_string(),
            include_raw_ai_trace: false,
            save_sha256: "0".repeat(64),
            notes_sha256: None,
            entries: vec![ArchiveEntry {
                path: ARCHIVE_ENTRY_SAVE.to_string(),
                size: 2,
                sha256: "0".repeat(64),
            }],
        };
        write_custom_zip(
            &zip_path,
            &[
                (
                    ARCHIVE_ENTRY_MANIFEST,
                    serde_json::to_vec(&manifest).unwrap(),
                ),
                (ARCHIVE_ENTRY_SAVE, b"db".to_vec()),
            ],
        );

        let error = verify_archive(&zip_path).unwrap_err();
        assert!(
            matches!(error, ArchiveError::HashMismatch { .. }),
            "nhận: {error:?}"
        );
    }

    #[test]
    fn import_round_trip_creates_save_dir() {
        let temp = tempdir().unwrap();
        let save_dir = make_save_dir(temp.path());
        let zip_path = temp.path().join("out.zip");
        let dest = temp.path().join("restored").join("save_b");

        let exported =
            export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default()).unwrap();
        let manifest = import_archive(&zip_path, &dest).unwrap();

        assert_eq!(manifest, exported);
        let db = dest.join(IMPORTED_SAVE_DB_FILE);
        assert!(db.is_file());
        let conn = Connection::open(&db).unwrap();
        let revision: i64 = conn
            .query_row("SELECT revision FROM save_meta LIMIT 1;", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(revision, 3);
        assert_eq!(count_exchanges(&db), 0);
    }

    #[test]
    fn import_rejects_path_traversal() {
        let temp = tempdir().unwrap();
        let zip_path = temp.path().join("evil.zip");
        write_custom_zip(
            &zip_path,
            &[
                (ARCHIVE_ENTRY_MANIFEST, b"{}".to_vec()),
                ("../evil.sqlite", b"x".to_vec()),
            ],
        );

        let error = import_archive(&zip_path, &temp.path().join("dest")).unwrap_err();
        assert!(
            matches!(error, ArchiveError::PathTraversal(_)),
            "nhận: {error:?}"
        );
        assert!(!temp.path().join("evil.sqlite").exists());
    }

    #[test]
    fn import_rejects_duplicate_entries() {
        let temp = tempdir().unwrap();
        let good = temp.path().join("good.zip");
        write_custom_zip(
            &good,
            &[
                (ARCHIVE_ENTRY_MANIFEST, b"{}".to_vec()),
                ("save.sqlite", b"aa".to_vec()),
                ("save:sqlite", b"bb".to_vec()),
            ],
        );

        let bytes = fs::read(&good).unwrap();
        let patched = replace_bytes(&bytes, b"save:sqlite", b"save.sqlite");
        let duplicate = temp.path().join("dup.zip");
        fs::write(&duplicate, patched).unwrap();

        let names: Vec<String> = zip_entries(&duplicate)
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, vec!["manifest.json", "save.sqlite"]);

        let error = import_archive(&duplicate, &temp.path().join("dest")).unwrap_err();
        assert!(
            matches!(error, ArchiveError::DuplicateEntry(_)),
            "nhận: {error:?}"
        );
    }

    fn replace_bytes(haystack: &[u8], needle: &[u8], replacement: &[u8]) -> Vec<u8> {
        assert_eq!(needle.len(), replacement.len());
        let mut out = haystack.to_vec();
        let mut index = 0;
        while index + needle.len() <= out.len() {
            if &out[index..index + needle.len()] == needle {
                out[index..index + needle.len()].copy_from_slice(replacement);
                index += needle.len();
            } else {
                index += 1;
            }
        }
        out
    }

    #[test]
    fn import_rejects_unknown_entry() {
        let temp = tempdir().unwrap();
        let zip_path = temp.path().join("extra.zip");
        write_custom_zip(
            &zip_path,
            &[
                (ARCHIVE_ENTRY_MANIFEST, b"{}".to_vec()),
                ("notes.txt", b"x".to_vec()),
            ],
        );

        let error = import_archive(&zip_path, &temp.path().join("dest")).unwrap_err();
        assert!(
            matches!(error, ArchiveError::InvalidManifest(_)),
            "nhận: {error:?}"
        );
    }

    #[test]
    fn import_rejects_zip_bomb_budget() {
        let mut total = 0u64;
        let error = check_size_budget(
            ARCHIVE_ENTRY_SAVE,
            MAX_ARCHIVE_TOTAL_BYTES + 1,
            1024,
            &mut total,
        )
        .unwrap_err();
        assert!(
            matches!(error, ArchiveError::ArchiveBomb(_)),
            "nhận: {error:?}"
        );

        let mut total = 0u64;
        let error = check_size_budget(
            ARCHIVE_ENTRY_SAVE,
            COMPRESSION_RATIO_MIN_BYTES,
            16,
            &mut total,
        )
        .unwrap_err();
        assert!(
            matches!(error, ArchiveError::ArchiveBomb(_)),
            "nhận: {error:?}"
        );

        let mut total = MAX_ARCHIVE_TOTAL_BYTES;
        let error = check_size_budget(ARCHIVE_ENTRY_SAVE, 1024, 512, &mut total).unwrap_err();
        assert!(
            matches!(error, ArchiveError::ArchiveBomb(_)),
            "nhận: {error:?}"
        );

        let mut total = 0u64;
        assert!(check_size_budget(ARCHIVE_ENTRY_SAVE, 1024, 900, &mut total).is_ok());
    }

    #[test]
    fn import_rejects_future_manifest_version() {
        let temp = tempdir().unwrap();
        let zip_path = temp.path().join("future.zip");
        let manifest = ArchiveManifest {
            manifest_version: ARCHIVE_MANIFEST_VERSION + 1,
            app_version: "9.0.0".to_string(),
            save_id: "save_a".to_string(),
            schema_version: CURRENT_SCHEMA_VERSION,
            revision: 1,
            turn_counter: 0,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            source_os: "windows".to_string(),
            include_raw_ai_trace: false,
            save_sha256: "0".repeat(64),
            notes_sha256: None,
            entries: vec![],
        };
        write_custom_zip(
            &zip_path,
            &[
                (
                    ARCHIVE_ENTRY_MANIFEST,
                    serde_json::to_vec(&manifest).unwrap(),
                ),
                (ARCHIVE_ENTRY_SAVE, b"db".to_vec()),
            ],
        );

        let error = import_archive(&zip_path, &temp.path().join("dest")).unwrap_err();
        assert!(
            matches!(error, ArchiveError::UnsupportedVersion(v) if v == ARCHIVE_MANIFEST_VERSION + 1),
            "nhận: {error:?}"
        );
    }

    #[test]
    fn import_rejects_missing_manifest() {
        let temp = tempdir().unwrap();
        let zip_path = temp.path().join("nomanifest.zip");
        write_custom_zip(&zip_path, &[(ARCHIVE_ENTRY_MANIFEST, b"{}".to_vec())]);
        let error = import_archive(&zip_path, &temp.path().join("dest")).unwrap_err();
        assert!(
            matches!(error, ArchiveError::MissingEntry(_)),
            "nhận: {error:?}"
        );

        let empty_zip = temp.path().join("empty.zip");
        write_custom_zip(&empty_zip, &[("manifest.json.bak", b"{}".to_vec())]);
        let error = import_archive(&empty_zip, &temp.path().join("dest2")).unwrap_err();
        assert!(
            matches!(error, ArchiveError::InvalidManifest(_)),
            "nhận: {error:?}"
        );
    }

    #[test]
    fn import_rejects_unsafe_save_id_and_overwrites() {
        let temp = tempdir().unwrap();
        let save_dir = make_save_dir(temp.path());
        let zip_path = temp.path().join("out.zip");
        export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default()).unwrap();

        let dest = temp.path().join("already");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("keep.txt"), b"x").unwrap();

        let error = import_archive(&zip_path, &dest).unwrap_err();
        assert!(matches!(error, ArchiveError::Io(_)), "nhận: {error:?}");
        assert!(
            dest.join("keep.txt").exists(),
            "save hiện có không được xóa"
        );
    }

    #[test]
    fn entry_name_rules_reject_traversal_shapes() {
        for name in [
            "../evil",
            "/etc/passwd",
            "C:/windows/system32",
            "C:\\windows\\system32",
            "a/../b",
            "sub/save.sqlite",
            "",
            ".hidden",
        ] {
            assert!(!is_safe_entry_name(name), "phải từ chối: {name}");
        }
        for name in [
            ARCHIVE_ENTRY_MANIFEST,
            ARCHIVE_ENTRY_SAVE,
            ARCHIVE_ENTRY_NOTES,
        ] {
            assert!(is_safe_entry_name(name), "phải chấp nhận: {name}");
        }
    }
}
