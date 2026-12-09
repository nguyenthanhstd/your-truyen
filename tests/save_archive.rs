//! Nghiệm thu T41/T42/T52 — gói ZIP save + sidecar `user_notes.sqlite`.
//!
//! Bám đúng API thật của `src/storage/archive.rs`:
//! - mục ZIP do ứng dụng ghi: `manifest.json`, `save.sqlite`, `user_notes.sqlite`;
//! - sau khi nhập, DB thế giới đổi tên thành `world.sqlite` (`IMPORTED_SAVE_DB_FILE`);
//! - không có cờ "force": thiết kế từ chối ghi đè thư mục save đã có nội dung.

use std::error::Error;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use your_truyen::storage::archive::{
    ARCHIVE_ENTRY_MANIFEST, ARCHIVE_ENTRY_NOTES, ARCHIVE_ENTRY_SAVE, ARCHIVE_MANIFEST_VERSION,
    ArchiveError, ArchiveExportOptions, ArchiveManifest, IMPORTED_SAVE_DB_FILE, export_archive,
    import_archive, read_manifest,
};
use your_truyen::storage::connection::open_save_connection;
use your_truyen::storage::migrations::{CURRENT_SCHEMA_VERSION, run_migrations};
use your_truyen::storage::user_notes_store::{
    BookmarkAnchor, USER_NOTES_DB_FILE, insert_bookmark, list_bookmarks, open_user_notes_for_save,
};

mod support;
use support::world_seed::{load_minimal_world_fixture, seed_database_at, validate_seed_invariants};

const SAVE_ID: &str = "save_m1_seed_001";
const SEED_REVISION: i64 = 4;
const SEED_TURN_COUNTER: i64 = 3;

/// Tạo thư mục save thật (schema đầy đủ + seed tối thiểu) và đẩy revision lên mức
/// khác fixture để manifest phải phản ánh trạng thái hiện tại, không phải seed gốc.
fn make_save(root: &Path) -> PathBuf {
    let dir = root.join("saves").join(SAVE_ID);
    fs::create_dir_all(&dir).expect("tạo thư mục save");
    {
        let mut conn = seed_database_at(&dir.join("world.sqlite")).expect("seed save");
        // `seed_database_at` chèn `save_meta.schema_version` = 1 sau khi migrate;
        // chạy lại migration (idempotent) để `save_meta` khớp schema hiện hành.
        run_migrations(&mut conn).expect("làm mới schema_version trong save_meta");
        conn.execute(
            "UPDATE save_meta SET revision = ?1, turn_counter = ?2",
            params![SEED_REVISION, SEED_TURN_COUNTER],
        )
        .expect("nâng revision");
    }
    dir
}

fn notes_options() -> ArchiveExportOptions {
    ArchiveExportOptions {
        include_raw_ai_trace: false,
        include_user_notes: true,
        app_version: "0.1.0".to_string(),
    }
}

fn seed_bookmark(save_dir: &Path, title: &str) {
    let conn = open_user_notes_for_save(save_dir).expect("mở sidecar ghi chú");
    insert_bookmark(
        &conn,
        SAVE_ID,
        &BookmarkAnchor::for_entity("player_1"),
        title,
        Some("neo theo nhân vật"),
        "2026-01-02T00:00:00Z",
    )
    .expect("chèn bookmark");
}

fn bookmark_count(save_dir: &Path) -> usize {
    let conn = open_user_notes_for_save(save_dir).expect("mở sidecar ghi chú");
    list_bookmarks(&conn, SAVE_ID)
        .expect("liệt kê bookmark")
        .len()
}

fn zip_entries(path: &Path) -> Vec<(String, Vec<u8>)> {
    let file = File::open(path).expect("mở ZIP");
    let mut archive = ZipArchive::new(file).expect("đọc ZIP");
    let mut out = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).expect("mục ZIP");
        let name = entry.name().expect("tên mục").to_string();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).expect("đọc bytes mục");
        out.push((name, bytes));
    }
    out
}

fn entry_bytes(path: &Path, name: &str) -> Vec<u8> {
    let mut entries = zip_entries(path);
    entries
        .iter()
        .position(|(entry_name, _)| entry_name == name)
        .map(|index| entries.remove(index).1)
        .unwrap_or_else(|| panic!("phải có mục {name} trong ZIP"))
}

fn write_zip(path: &Path, entries: &[(String, Vec<u8>)]) {
    let file = File::create(path).expect("tạo ZIP");
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default();
    for (name, bytes) in entries {
        writer
            .start_file(name.as_str(), options)
            .expect("start_file");
        writer.write_all(bytes).expect("ghi mục");
    }
    writer.finish().expect("kết thúc ZIP");
}

fn table_counts(db_path: &Path) -> Vec<i64> {
    let conn = open_save_connection(db_path).expect("mở DB");
    [
        "entities",
        "characters",
        "documents",
        "world_settings",
        "save_revisions",
    ]
    .into_iter()
    .map(|table| {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table};"), [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap_or_else(|error| panic!("đếm {table}: {error}"))
    })
    .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn normalized(manifest: ArchiveManifest) -> ArchiveManifest {
    ArchiveManifest {
        created_at: String::new(),
        ..manifest
    }
}

fn staging_leftovers(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .expect("đọc thư mục")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with(".archive-"))
        .collect()
}

// ---------------------------------------------------------------------------
// T41 — xuất gói ZIP
// ---------------------------------------------------------------------------

#[test]
fn export_produces_zip_with_manifest_and_world_db() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let save_dir = make_save(temp.path());
    let zip_path = temp.path().join("out.yourtruyen.zip");

    let manifest = export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default())?;
    assert!(zip_path.is_file(), "gói ZIP phải tồn tại");
    assert_eq!(manifest.manifest_version, ARCHIVE_MANIFEST_VERSION);

    let entries = zip_entries(&zip_path);
    let names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, vec![ARCHIVE_ENTRY_MANIFEST, ARCHIVE_ENTRY_SAVE]);
    let read_back = read_manifest(&zip_path)?;
    assert_eq!(
        read_back, manifest,
        "manifest trong ZIP phải khớp kết quả xuất"
    );

    let save_bytes = entry_bytes(&zip_path, ARCHIVE_ENTRY_SAVE);
    assert_eq!(
        sha256_hex(&save_bytes),
        manifest.save_sha256,
        "hash mục save.sqlite phải khớp manifest"
    );
    assert_eq!(manifest.entries.len(), 1);
    assert_eq!(manifest.entries[0].path, ARCHIVE_ENTRY_SAVE);
    assert_eq!(manifest.entries[0].size, save_bytes.len() as u64);

    // Nhập lại: DB thế giới mang tên chuẩn `world.sqlite` và byte-identical.
    let dest = temp.path().join("restored").join("save_copy");
    let imported = import_archive(&zip_path, &dest)?;
    assert_eq!(imported, manifest);
    let restored = fs::read(dest.join(IMPORTED_SAVE_DB_FILE))?;
    assert_eq!(sha256_hex(&restored), manifest.save_sha256);
    assert_eq!(restored, save_bytes, "round-trip phải giữ nguyên bytes");
    Ok(())
}

#[test]
fn export_includes_user_notes_sidecar() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let save_dir = make_save(temp.path());
    seed_bookmark(&save_dir, "Mốc đầu tiên");
    assert_eq!(bookmark_count(&save_dir), 1);
    let zip_path = temp.path().join("out.zip");

    let manifest = export_archive(&save_dir, &zip_path, &notes_options())?;
    let notes_bytes = entry_bytes(&zip_path, ARCHIVE_ENTRY_NOTES);
    let notes_hash = sha256_hex(&notes_bytes);

    let expected = manifest
        .notes_sha256
        .as_ref()
        .expect("manifest phải ghi hash sidecar");
    assert_eq!(expected, &notes_hash);
    let entry = manifest
        .entries
        .iter()
        .find(|entry| entry.path == ARCHIVE_ENTRY_NOTES)
        .expect("manifest phải liệt kê user_notes.sqlite");
    assert_eq!(entry.sha256, notes_hash);
    assert_eq!(entry.size, notes_bytes.len() as u64);
    Ok(())
}

#[test]
fn export_refuses_when_save_has_no_meta() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let save_dir = temp.path().join("saves").join("empty_save");
    fs::create_dir_all(&save_dir)?;

    // (a) không có tệp DB nào.
    let zip_missing = temp.path().join("missing.zip");
    let error = export_archive(&save_dir, &zip_missing, &ArchiveExportOptions::default())
        .expect_err("thiếu DB phải lỗi");
    assert!(
        matches!(error, ArchiveError::MissingEntry(_)),
        "nhận: {error:?}"
    );
    assert!(!zip_missing.exists(), "không được để lại ZIP dở dang");

    // (b) DB tồn tại nhưng chưa migrate ⇒ không có `save_meta`.
    let _ = Connection::open(save_dir.join("world.sqlite"))?;
    let zip_no_meta = temp.path().join("no_meta.zip");
    let error = export_archive(&save_dir, &zip_no_meta, &ArchiveExportOptions::default())
        .expect_err("thiếu save_meta phải lỗi");
    assert!(
        matches!(error, ArchiveError::InvalidManifest(_)),
        "nhận: {error:?}"
    );
    assert!(!zip_no_meta.exists(), "không được để lại ZIP dở dang");
    assert!(
        staging_leftovers(temp.path()).is_empty(),
        "staging phải được dọn: {:?}",
        staging_leftovers(temp.path())
    );
    Ok(())
}

#[test]
fn export_manifest_records_schema_version_and_revision() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let save_dir = make_save(temp.path());
    let zip_path = temp.path().join("out.zip");

    let manifest = export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default())?;
    assert_eq!(manifest.schema_version, CURRENT_SCHEMA_VERSION);
    assert_eq!(manifest.revision, SEED_REVISION);
    assert_eq!(manifest.turn_counter, SEED_TURN_COUNTER);
    assert_eq!(manifest.save_id, SAVE_ID);
    assert_eq!(
        read_manifest(&zip_path)?.schema_version,
        CURRENT_SCHEMA_VERSION
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// T42 — nhập gói ZIP
// ---------------------------------------------------------------------------

#[test]
fn import_restores_world_and_sidecar_round_trip() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let save_dir = make_save(temp.path());
    seed_bookmark(&save_dir, "Mốc trước khi xuất");
    let source_counts = table_counts(&save_dir.join("world.sqlite"));
    let zip_path = temp.path().join("out.zip");
    export_archive(&save_dir, &zip_path, &notes_options())?;

    fs::remove_dir_all(&save_dir)?;
    assert!(!save_dir.exists());

    let dest = temp.path().join("imported").join(SAVE_ID);
    let manifest = import_archive(&zip_path, &dest)?;
    assert_eq!(manifest.revision, SEED_REVISION);

    // Migration idempotent trên save vừa nhập.
    let mut conn = open_save_connection(dest.join(IMPORTED_SAVE_DB_FILE))?;
    run_migrations(&mut conn)?;
    let integrity: String = conn.query_row("PRAGMA integrity_check;", [], |row| row.get(0))?;
    assert_eq!(integrity.to_ascii_lowercase(), "ok");
    let orphan_rows = {
        let mut stmt = conn.prepare("PRAGMA foreign_key_check;")?;
        let mut rows = stmt.query([])?;
        rows.next()?.is_some()
    };
    assert!(!orphan_rows, "khoá ngoại phải nguyên vẹn");

    let seed = load_minimal_world_fixture()?;
    validate_seed_invariants(&seed)?;
    // `validate_seed_invariants` kiểm tra fixture JSON (nguồn của seed), nên số bản
    // ghi sau round-trip được đối chiếu với DB nguồn ngay trước khi xuất.
    assert_eq!(
        table_counts(&dest.join(IMPORTED_SAVE_DB_FILE)),
        source_counts,
        "số bản ghi mọi bảng phải giữ nguyên sau round-trip"
    );
    let exported_version: u32 =
        conn.query_row("SELECT schema_version FROM save_meta LIMIT 1;", [], |row| {
            row.get(0)
        })?;
    assert_eq!(exported_version, CURRENT_SCHEMA_VERSION);
    drop(conn);

    assert!(
        dest.join(USER_NOTES_DB_FILE).is_file(),
        "sidecar phải đi kèm"
    );
    assert_eq!(bookmark_count(&dest), 1, "bookmark phải được giữ nguyên");
    Ok(())
}

#[test]
fn import_rejects_checksum_mismatch() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let save_dir = make_save(temp.path());
    let zip_path = temp.path().join("out.zip");
    export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default())?;

    // Lật một byte trong nội dung `save.sqlite` rồi dựng lại ZIP (manifest giữ nguyên).
    let mut entries = zip_entries(&zip_path);
    let index = entries
        .iter()
        .position(|(name, _)| name == ARCHIVE_ENTRY_SAVE)
        .expect("phải có save.sqlite");
    let bytes = &mut entries[index].1;
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xFF;
    let tampered = temp.path().join("tampered.zip");
    write_zip(&tampered, &entries);

    let dest = temp.path().join("dest_save");
    let error = import_archive(&tampered, &dest).expect_err("hash sai phải bị từ chối");
    assert!(
        matches!(error, ArchiveError::HashMismatch { .. }),
        "nhận: {error:?}"
    );
    assert!(!dest.exists(), "không được tạo thư mục đích khi hash sai");
    Ok(())
}

/// Bất biến thiết kế của `archive.rs`: **không** có cờ force — mọi lần nhập đều
/// tạo save mới, chỉ chấp nhận thư mục đích không tồn tại hoặc rỗng.
#[test]
fn import_refuses_to_overwrite_existing_save_unless_forced() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let save_dir = make_save(temp.path());
    let zip_path = temp.path().join("out.zip");
    export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default())?;

    let dest = temp.path().join("existing_save");
    fs::create_dir_all(&dest)?;
    let old_db = dest.join(IMPORTED_SAVE_DB_FILE);
    fs::write(&old_db, b"db-cu-khong-duoc-doi")?;
    let before = fs::read(&old_db)?;

    let error = import_archive(&zip_path, &dest).expect_err("phải từ chối ghi đè");
    assert!(matches!(error, ArchiveError::Io(_)), "nhận: {error:?}");
    assert_eq!(fs::read(&old_db)?, before, "DB cũ phải byte-identical");

    // Đường duy nhất được phép "ghi đè": thư mục đích tồn tại nhưng rỗng.
    let empty_dest = temp.path().join("empty_save");
    fs::create_dir_all(&empty_dest)?;
    let manifest = import_archive(&zip_path, &empty_dest)?;
    assert_eq!(manifest.save_id, SAVE_ID);
    assert!(empty_dest.join(IMPORTED_SAVE_DB_FILE).is_file());
    Ok(())
}

#[test]
fn import_rejects_newer_schema_version() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let save_dir = make_save(temp.path());
    let zip_path = temp.path().join("out.zip");
    export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default())?;

    let mut entries = zip_entries(&zip_path);
    let index = entries
        .iter()
        .position(|(name, _)| name == ARCHIVE_ENTRY_MANIFEST)
        .expect("phải có manifest.json");
    let mut manifest: serde_json::Value = serde_json::from_slice(&entries[index].1)?;
    manifest["schema_version"] = serde_json::json!(CURRENT_SCHEMA_VERSION + 1);
    entries[index].1 = serde_json::to_vec(&manifest)?;
    let patched = temp.path().join("newer.zip");
    write_zip(&patched, &entries);

    let dest = temp.path().join("dest_save");
    let error = import_archive(&patched, &dest).expect_err("schema mới hơn phải bị từ chối");
    assert!(
        matches!(error, ArchiveError::UnsupportedVersion(version) if version == CURRENT_SCHEMA_VERSION + 1),
        "nhận: {error:?}"
    );
    assert!(!dest.exists(), "không được ghi một phần save");
    Ok(())
}

// ---------------------------------------------------------------------------
// T52 — bố cục gói lưu trữ
// ---------------------------------------------------------------------------

#[test]
fn export_is_deterministic_for_same_save_state() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let save_dir = make_save(temp.path());
    seed_bookmark(&save_dir, "Mốc ổn định");
    let first = temp.path().join("a.zip");
    let second = temp.path().join("b.zip");

    let m1 = export_archive(&save_dir, &first, &notes_options())?;
    let m2 = export_archive(&save_dir, &second, &notes_options())?;

    // `created_at` do đồng hồ hệ thống sinh ra; phần còn lại phải trùng khít.
    assert_eq!(normalized(m1), normalized(m2));

    let e1 = zip_entries(&first);
    let e2 = zip_entries(&second);
    let names = |entries: &[(String, Vec<u8>)]| -> Vec<String> {
        entries.iter().map(|(name, _)| name.clone()).collect()
    };
    assert_eq!(names(&e1), names(&e2));
    for ((name, bytes_a), (other_name, bytes_b)) in e1.iter().zip(e2.iter()) {
        assert_eq!(name, other_name);
        assert_eq!(bytes_a.len(), bytes_b.len(), "kích thước mục {name}");
        if name == ARCHIVE_ENTRY_MANIFEST {
            let parsed_a: ArchiveManifest = serde_json::from_slice(bytes_a)?;
            let parsed_b: ArchiveManifest = serde_json::from_slice(bytes_b)?;
            assert_eq!(normalized(parsed_a), normalized(parsed_b));
        } else {
            assert_eq!(sha256_hex(bytes_a), sha256_hex(bytes_b), "bytes mục {name}");
        }
    }
    Ok(())
}

/// Deviation so với T52: `archive.rs` **không** có mục avatar/snapshot metadata.
/// Bố cục thật chỉ gồm `manifest.json` + `save.sqlite` (+ sidecar), và danh sách
/// mục là allow-list đóng, nên test nghiệm thu trường bố cục thật là
/// `manifest_version` và tính đóng của allow-list.
#[test]
fn export_records_archive_layout_version() -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let save_dir = make_save(temp.path());
    let zip_path = temp.path().join("out.zip");
    let manifest = export_archive(&save_dir, &zip_path, &ArchiveExportOptions::default())?;

    assert_eq!(manifest.manifest_version, ARCHIVE_MANIFEST_VERSION);
    assert_eq!(ARCHIVE_MANIFEST_VERSION, 1, "định dạng gói hiện hành");
    let names: Vec<String> = zip_entries(&zip_path)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    for unsupported in ["avatar", "snapshot", "portrait.png"] {
        assert!(
            !names.iter().any(|name| name.starts_with(unsupported)),
            "bố cục hiện tại không có mục {unsupported}: {names:?}"
        );
    }

    // Mục ngoài allow-list bị từ chối ⇒ bố cục là hợp đồng đóng, không suy diễn thêm.
    let mut entries = zip_entries(&zip_path);
    entries.push(("portrait.png".to_string(), b"png".to_vec()));
    let stray = temp.path().join("stray.zip");
    write_zip(&stray, &entries);
    let error = import_archive(&stray, &temp.path().join("stray_dest"))
        .expect_err("mục lạ phải bị từ chối");
    assert!(
        matches!(error, ArchiveError::InvalidManifest(_)),
        "nhận: {error:?}"
    );
    Ok(())
}
