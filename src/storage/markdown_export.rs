//! Markdown export và lore import (T33).
//!
//! Hai chiều **không đối xứng** theo `.plan/09 §4`:
//!
//! * **Export** là *chiếu chỉ đọc* (read-only projection) của bảng `documents`. Nó mang
//!   `source_revision` + hash từng tệp, không mở transaction, không tăng revision, và
//!   không bao giờ chạm vào `turn_commits`. Vì vậy export lỗi **không thể** đảo ngược một
//!   commit đã xong — chỉ là một cảnh báo cho người dùng.
//! * **Import** chỉ chạy khi người dùng bấm xác nhận: `preview_lore_import` chỉ đọc và
//!   so sánh, `commit_lore_import` mới mở `BEGIN IMMEDIATE`, chụp `documents_by_revision`
//!   và tạo revision mới. Một bản export cũ **không** tự ghi ngược vào state khi mở save.
//!
//! Luật cứng (rule pack, `world_settings`) không nằm trong `documents` nên import không
//! thể thay thế chúng.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::domain::ids::{Revision, SaveId};
use crate::storage::migrations::chrono_now_iso;
use crate::storage::recovery::sha256_hex;
use crate::storage::snapshots::read_schema_version;

/// Phiên bản định dạng manifest export.
pub const EXPORT_FORMAT_VERSION: u32 = 1;

/// Tên tệp manifest nằm trong thư mục export.
pub const EXPORT_MANIFEST_FILE: &str = "manifest.json";

/// Thư mục con chứa nội dung Markdown của thế giới.
pub const EXPORT_WORLD_DIR: &str = "world";

/// Thư mục con chứa bản export transcript (T67).
///
/// Nằm **ngoài** `world/` nên `collect_markdown_files` bỏ qua hoàn toàn: nhập lore
/// không bao giờ biến transcript thành tài liệu thế giới.
pub const EXPORT_TRANSCRIPT_DIR: &str = "transcript";

/// Trần số lần thử khi tìm `document_id` không đụng độ.
const MAX_DOC_ID_ATTEMPTS: usize = 1000;

/// Lỗi của export/import Markdown.
#[derive(Debug, thiserror::Error)]
pub enum MarkdownExportError {
    #[error("Lỗi SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Lỗi I/O: {0}")]
    Io(#[from] std::io::Error),

    #[error("Lỗi JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Lỗi snapshot: {0}")]
    Snapshot(#[from] crate::storage::snapshots::SnapshotError),

    #[error("Đường dẫn không an toàn: '{0}'")]
    UnsafePath(String),

    #[error("Đường dẫn là reparse point/symlink, từ chối đọc: '{0}'")]
    ReparsePoint(String),

    #[error("Không tìm thấy manifest export trong '{0}'")]
    ManifestMissing(String),

    #[error("Manifest export không hợp lệ: {0}")]
    InvalidManifest(String),

    #[error("Không tìm thấy save_meta")]
    SaveMetaMissing,

    #[error("Không thể nhập lore khi lượt chơi đang chạy")]
    TurnInFlight,

    #[error("Không có thay đổi nào để nhập")]
    NoChanges,

    #[error("Xung đột revision: mong đợi {expected}, thực tế {actual}")]
    RevisionConflict { expected: u64, actual: u64 },

    #[error("Góc nhìn export không hợp lệ: {0}")]
    InvalidExportPerspective(String),
}

/// Góc nhìn khi export transcript (T67).
///
/// * [`ExportPerspective::CharacterPerspective`] — chỉ những khối người chơi thực sự
///   đọc được: bỏ `restricted`, bỏ khối giới hạn theo nhân vật khác, bỏ lời đồn và
///   khối hệ thống.
/// * [`ExportPerspective::OmniscientReader`] — toàn bộ khối, mỗi khối kèm nhãn
///   `reader_visibility` + `epistemic_status` để người đọc biết đâu là bí mật.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportPerspective {
    CharacterPerspective,
    OmniscientReader,
}

impl ExportPerspective {
    pub const fn slug(self) -> &'static str {
        match self {
            Self::CharacterPerspective => "character",
            Self::OmniscientReader => "omniscient",
        }
    }

    /// Toàn bộ nhãn tiếng Việt cho bản export.
    pub const fn label_vi(self) -> &'static str {
        match self {
            Self::CharacterPerspective => "Góc nhìn nhân vật",
            Self::OmniscientReader => "Toàn tri",
        }
    }
}

/// Một khối đã đọc từ DB để export transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TranscriptRow {
    turn_id: i64,
    ordinal: i64,
    kind: String,
    text: String,
    speaker_id: Option<String>,
    reader_visibility: String,
    epistemic_status: String,
    known_by_json: String,
}

/// Một tệp trong manifest export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportFile {
    /// Đường dẫn tương đối trong thư mục export, dùng `/` làm dấu phân cách.
    pub path: String,
    /// SHA-256 hex của nội dung.
    pub sha256: String,
    /// Số byte của nội dung.
    pub bytes: u64,
}

/// Manifest mô tả một lần export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportManifest {
    pub format_version: u32,
    pub save_id: String,
    /// Revision mà bản export phản ánh.
    pub source_revision: u64,
    pub schema_version: u32,
    pub exported_at: String,
    pub files: Vec<ExportFile>,
}

/// Một tệp Markdown sẽ được nhập.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoreImportFile {
    /// Đường dẫn tương đối, dùng `/`.
    pub path: String,
    pub content: String,
    pub sha256: String,
}

/// Kết quả so sánh giữa một thư mục export và `documents` hiện tại.
///
/// `preview_lore_import` **không ghi** bất cứ thứ gì; đây là toàn bộ dữ liệu cần cho
/// bước xác nhận.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoreImportPreview {
    pub source_dir: PathBuf,
    pub source_revision: u64,
    pub files: Vec<LoreImportFile>,
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub removed: Vec<String>,
}

impl LoreImportPreview {
    /// `true` khi bản export trùng khít state hiện tại.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.modified.is_empty() && self.removed.is_empty()
    }

    /// Tổng số tệp sẽ bị tác động.
    pub fn changed_count(&self) -> usize {
        self.added.len() + self.modified.len() + self.removed.len()
    }
}

/// Kết quả một lần nhập lore đã commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoreImportOutcome {
    pub revision: Revision,
    pub added: usize,
    pub modified: usize,
    pub removed: usize,
}

// ---------------------------------------------------------------------------
// Đường dẫn an toàn
// ---------------------------------------------------------------------------

/// Kiểm tra một đường dẫn tương đối đến từ DB/export có nằm trong root hay không.
///
/// Từ chối: rỗng, tuyệt đối, có ổ đĩa, có `..`, có `\` hoặc `:` (phân cách Windows).
pub fn safe_relative_path(raw: &str) -> Result<PathBuf, MarkdownExportError> {
    if raw.is_empty() {
        return Err(MarkdownExportError::UnsafePath(raw.to_string()));
    }
    if raw.contains('\\') || raw.contains(':') {
        return Err(MarkdownExportError::UnsafePath(raw.to_string()));
    }
    let candidate = Path::new(raw);
    if candidate.is_absolute() {
        return Err(MarkdownExportError::UnsafePath(raw.to_string()));
    }
    let mut out = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(MarkdownExportError::UnsafePath(raw.to_string()));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err(MarkdownExportError::UnsafePath(raw.to_string()));
    }
    Ok(out)
}

#[cfg(windows)]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

fn read_live_revision(conn: &Connection) -> Result<u64, MarkdownExportError> {
    let raw: Option<i64> = conn
        .query_row(
            "SELECT revision FROM save_meta WHERE rowid = (SELECT MIN(rowid) FROM save_meta);",
            [],
            |r| r.get(0),
        )
        .optional()?;
    raw.map(|v| v.max(0) as u64)
        .ok_or(MarkdownExportError::SaveMetaMissing)
}

fn read_live_documents(conn: &Connection) -> Result<BTreeMap<String, String>, MarkdownExportError> {
    let mut stmt = conn.prepare("SELECT path, content FROM documents ORDER BY path;")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (path, content) = row?;
        out.insert(path, content);
    }
    Ok(out)
}

/// Xuất toàn bộ `documents` ra `dest_dir` dưới dạng Markdown + `manifest.json`.
///
/// Hàm này **chỉ đọc** DB. Không transaction, không tăng revision, không đụng
/// `turn_commits` — nên một lần export lỗi không thể đảo ngược commit nào.
///
/// Manifest được ghi **sau cùng**: thư mục export dở dang không có manifest nên
/// [`read_export_manifest`] sẽ từ chối, tránh nhập nhầm bản cụt.
pub fn export_world_markdown(
    conn: &Connection,
    save_id: &SaveId,
    dest_dir: &Path,
    now_iso: &str,
) -> Result<ExportManifest, MarkdownExportError> {
    let source_revision = read_live_revision(conn)?;
    let schema_version = read_schema_version(conn)?.unwrap_or(0);
    let documents = read_live_documents(conn)?;

    std::fs::create_dir_all(dest_dir)?;
    let root = std::fs::canonicalize(dest_dir)?;

    let mut files = Vec::with_capacity(documents.len());
    for (path, content) in &documents {
        let relative = safe_relative_path(path)?;
        let target = root.join(&relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
            // Kiểm tra lại sau khi tạo: không cho ghi ra ngoài root.
            let parent_canon = std::fs::canonicalize(parent)?;
            if !parent_canon.starts_with(&root) {
                return Err(MarkdownExportError::UnsafePath(path.clone()));
            }
        }
        std::fs::write(&target, content.as_bytes())?;
        files.push(ExportFile {
            path: relative.to_string_lossy().replace('\\', "/"),
            sha256: sha256_hex(content),
            bytes: content.len() as u64,
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));

    let manifest = ExportManifest {
        format_version: EXPORT_FORMAT_VERSION,
        save_id: save_id.as_str().to_string(),
        source_revision,
        schema_version,
        exported_at: now_iso.to_string(),
        files,
    };
    let manifest_path = root.join(EXPORT_MANIFEST_FILE);
    std::fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;
    Ok(manifest)
}

fn read_transcript_rows(conn: &Connection) -> Result<Vec<TranscriptRow>, MarkdownExportError> {
    let mut stmt = conn.prepare(
        "SELECT turn_id, ordinal, kind, text, speaker_id, reader_visibility,
                epistemic_status, known_by_entities_json
         FROM narrative_blocks
         ORDER BY turn_id ASC, ordinal ASC;",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(TranscriptRow {
            turn_id: r.get(0)?,
            ordinal: r.get(1)?,
            kind: r.get(2)?,
            text: r.get(3)?,
            speaker_id: r.get(4)?,
            reader_visibility: r.get(5)?,
            epistemic_status: r.get(6)?,
            known_by_json: r.get(7)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Tên entity được nhắc trong `known_by_entities_json` (rỗng nếu không có).
fn known_by_ids(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

/// Khối này có được góc nhìn nhân vật (người chơi) đọc hay không.
///
/// Phản chiếu đúng luật của [`crate::storage::fts_search::TranscriptVisibilityFilter::player`]:
/// không `restricted`, không lời đồn, không khối hệ thống, và không bị giới hạn cho
/// nhân vật khác.
fn visible_to_character(row: &TranscriptRow) -> bool {
    if row.reader_visibility == "restricted" {
        return false;
    }
    if row.epistemic_status == "rumor" {
        return false;
    }
    if row.kind == "system" {
        return false;
    }
    let known = known_by_ids(&row.known_by_json);
    known.is_empty() || known.iter().any(|id| id == "player_1")
}

fn render_transcript_block(row: &TranscriptRow, mode: ExportPerspective) -> String {
    let kind = row.kind.as_str();
    let header = match kind {
        "scene" => "Cảnh",
        "action" => "Hành động",
        "dialogue" => "Thoại",
        "thought" => "Suy nghĩ",
        "inference" => "Suy luận",
        "hypothetical" => "Giả định",
        "system" => "Hệ thống",
        _ => "Khối",
    };
    let speaker = row
        .speaker_id
        .as_deref()
        .map(|id| format!(" — {id}"))
        .unwrap_or_default();
    let mut out = format!("## {header}{speaker}\n\n{}\n", row.text.trim_end());
    if mode == ExportPerspective::OmniscientReader {
        let visibility = match row.reader_visibility.as_str() {
            "player_scene" => "cảnh người chơi",
            "omniscient" => "toàn tri",
            "restricted" => "giới hạn",
            other => other,
        };
        let epistemic = match row.epistemic_status.as_str() {
            "fact" => "sự thật",
            "character_belief" => "niềm tin nhân vật",
            "rumor" => "lời đồn",
            "hypothetical" => "giả định",
            "unknown" => "chưa rõ",
            other => other,
        };
        out.push_str(&format!(
            "\n> Quyền đọc: {visibility} · Tri thức: {epistemic}\n"
        ));
    }
    out.push('\n');
    out
}

/// Xuất transcript đã commit ra Markdown theo **góc nhìn** (T67).
///
/// Đọc `narrative_blocks` (không đụng `messages` — đó là văn bản người chơi gõ, vốn đã
/// nằm trong `input_segments`) và ghi vào `dest_dir/transcript/<mode>-transcript.md`.
/// Tệp transcript nằm ngoài `world/` nên [`preview_lore_import`] bỏ qua.
///
/// Giống [`export_world_markdown`], hàm chỉ đọc DB: không transaction, không tăng
/// revision, không chạm `turn_commits`.
pub fn export_transcript_markdown(
    conn: &Connection,
    save_id: &SaveId,
    dest_dir: &Path,
    mode: ExportPerspective,
    now_iso: &str,
) -> Result<ExportManifest, MarkdownExportError> {
    let source_revision = read_live_revision(conn)?;
    let schema_version = read_schema_version(conn)?.unwrap_or(0);
    let rows = read_transcript_rows(conn)?;

    let mut body = String::new();
    body.push_str(&format!("# Hồi ký — {}\n\n", mode.label_vi()));
    body.push_str(&format!(
        "- Save: `{}`\n- Revision: {}\n- Xuất lúc: {}\n\n",
        save_id.as_str(),
        source_revision,
        now_iso
    ));

    let mut emitted = 0usize;
    let mut withholder = 0usize;
    let mut current_turn: Option<i64> = None;
    for row in &rows {
        let visible = match mode {
            ExportPerspective::CharacterPerspective => visible_to_character(row),
            ExportPerspective::OmniscientReader => true,
        };
        if !visible {
            withholder += 1;
            continue;
        }
        if current_turn != Some(row.turn_id) {
            body.push_str(&format!("## Lượt {}\n\n", row.turn_id));
            current_turn = Some(row.turn_id);
        }
        body.push_str(&render_transcript_block(row, mode));
        emitted += 1;
    }
    if emitted == 0 {
        body.push_str("_Chưa có khối tường thuật nào được ghi._\n");
    }

    std::fs::create_dir_all(dest_dir)?;
    let root = std::fs::canonicalize(dest_dir)?;
    let relative = safe_relative_path(&format!(
        "{EXPORT_TRANSCRIPT_DIR}/{}-transcript.md",
        mode.slug()
    ))?;
    let target = root.join(&relative);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
        let parent_canon = std::fs::canonicalize(parent)?;
        if !parent_canon.starts_with(&root) {
            return Err(MarkdownExportError::UnsafePath(
                relative.display().to_string(),
            ));
        }
    }
    std::fs::write(&target, body.as_bytes())?;

    let manifest = ExportManifest {
        format_version: EXPORT_FORMAT_VERSION,
        save_id: save_id.as_str().to_string(),
        source_revision,
        schema_version,
        exported_at: now_iso.to_string(),
        files: vec![ExportFile {
            path: relative.to_string_lossy().replace('\\', "/"),
            sha256: sha256_hex(&body),
            bytes: body.len() as u64,
        }],
    };
    if withholder > 0 {
        tracing::debug!(
            withheld = withholder,
            mode = mode.slug(),
            "transcript export bỏ qua khối ngoài góc nhìn"
        );
    }
    let manifest_path = root.join(EXPORT_MANIFEST_FILE);
    std::fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;
    Ok(manifest)
}

/// Đọc và kiểm tra manifest của một thư mục export.
pub fn read_export_manifest(dir: &Path) -> Result<ExportManifest, MarkdownExportError> {
    let manifest_path = dir.join(EXPORT_MANIFEST_FILE);
    if !manifest_path.is_file() {
        return Err(MarkdownExportError::ManifestMissing(
            dir.to_string_lossy().to_string(),
        ));
    }
    let raw = std::fs::read(&manifest_path)?;
    let manifest: ExportManifest = serde_json::from_slice(&raw)?;
    if manifest.format_version != EXPORT_FORMAT_VERSION {
        return Err(MarkdownExportError::InvalidManifest(format!(
            "format_version {} không được hỗ trợ (chỉ nhận {})",
            manifest.format_version, EXPORT_FORMAT_VERSION
        )));
    }
    Ok(manifest)
}

/// Kiểm tra hash của mọi tệp được liệt kê trong manifest.
pub fn verify_export(dir: &Path) -> Result<ExportManifest, MarkdownExportError> {
    let manifest = read_export_manifest(dir)?;
    let root = std::fs::canonicalize(dir)?;
    for file in &manifest.files {
        let relative = safe_relative_path(&file.path)?;
        let target = root.join(&relative);
        let meta = std::fs::symlink_metadata(&target)?;
        if is_reparse_point(&meta) {
            return Err(MarkdownExportError::ReparsePoint(file.path.clone()));
        }
        let bytes = std::fs::read(&target)?;
        if bytes.len() as u64 != file.bytes {
            return Err(MarkdownExportError::InvalidManifest(format!(
                "'{}' có {} byte, manifest ghi {}",
                file.path,
                bytes.len(),
                file.bytes
            )));
        }
        let content = String::from_utf8_lossy(&bytes).to_string();
        if sha256_hex(&content) != file.sha256 {
            return Err(MarkdownExportError::InvalidManifest(format!(
                "hash của '{}' không khớp manifest",
                file.path
            )));
        }
    }
    Ok(manifest)
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

fn collect_markdown_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<LoreImportFile>,
) -> Result<(), MarkdownExportError> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<_, _>>()?;
    entries.sort();

    for entry in entries {
        let meta = std::fs::symlink_metadata(&entry)?;
        if is_reparse_point(&meta) {
            return Err(MarkdownExportError::ReparsePoint(
                entry.to_string_lossy().to_string(),
            ));
        }
        if meta.is_dir() {
            collect_markdown_files(root, &entry, out)?;
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        if entry.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let canonical = std::fs::canonicalize(&entry)?;
        if !canonical.starts_with(root) {
            return Err(MarkdownExportError::UnsafePath(
                entry.to_string_lossy().to_string(),
            ));
        }
        let relative = canonical
            .strip_prefix(root)
            .map_err(|_| MarkdownExportError::UnsafePath(entry.to_string_lossy().to_string()))?;
        let path = relative.to_string_lossy().replace('\\', "/");
        // Bỏ qua manifest và các tệp ngoài `world/`.
        if path == EXPORT_MANIFEST_FILE || !path.starts_with(&format!("{EXPORT_WORLD_DIR}/")) {
            continue;
        }
        let content = std::fs::read_to_string(&canonical)?;
        out.push(LoreImportFile {
            sha256: sha256_hex(&content),
            path,
            content,
        });
    }
    Ok(())
}

/// So sánh một thư mục export với `documents` hiện tại. **Không ghi gì cả.**
pub fn preview_lore_import(
    conn: &Connection,
    source_dir: &Path,
) -> Result<LoreImportPreview, MarkdownExportError> {
    let manifest = read_export_manifest(source_dir)?;
    let root = std::fs::canonicalize(source_dir)?;

    let mut files = Vec::new();
    collect_markdown_files(&root, &root, &mut files)?;
    files.sort_by(|a, b| a.path.cmp(&b.path));

    let current = read_live_documents(conn)?;
    let mut added = Vec::new();
    let mut modified = Vec::new();
    for file in &files {
        match current.get(&file.path) {
            None => added.push(file.path.clone()),
            Some(existing) if sha256_hex(existing) != file.sha256 => {
                modified.push(file.path.clone());
            }
            Some(_) => {}
        }
    }
    let incoming: std::collections::BTreeSet<&str> =
        files.iter().map(|f| f.path.as_str()).collect();
    let removed: Vec<String> = current
        .keys()
        .filter(|path| !incoming.contains(path.as_str()))
        .cloned()
        .collect();

    Ok(LoreImportPreview {
        source_dir: root,
        source_revision: manifest.source_revision,
        files,
        added,
        modified,
        removed,
    })
}

fn resolve_entity_target(conn: &Connection, path: &str) -> Result<String, MarkdownExportError> {
    if path == "world/player/status.md" {
        return Ok("player_1".to_string());
    }
    if let Some(rest) = path.strip_prefix("world/locations/")
        && let Some(loc_id) = rest.strip_suffix(".md")
    {
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM locations WHERE location_id = ?1;",
                [loc_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Ok(loc_id.to_string());
        }
    }
    if let Some(rest) = path.strip_prefix("world/npcs/")
        && let Some(npc_id) = rest.strip_suffix(".md")
    {
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM characters WHERE character_id = ?1;",
                [npc_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Ok(npc_id.to_string());
        }
    }
    Ok("world".to_string())
}

fn ensure_document_id(conn: &Connection, path: &str) -> Result<String, MarkdownExportError> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT document_id FROM documents WHERE path = ?1;",
            [path],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        return Ok(id);
    }

    let base = format!("doc_{}", path.replace(['/', '.'], "_"));
    for attempt in 0..MAX_DOC_ID_ATTEMPTS {
        let candidate = if attempt == 0 {
            base.clone()
        } else {
            format!("{base}_{}", attempt + 1)
        };
        let taken: Option<String> = conn
            .query_row(
                "SELECT path FROM documents WHERE document_id = ?1;",
                [&candidate],
                |r| r.get(0),
            )
            .optional()?;
        match taken {
            None => return Ok(candidate),
            Some(owner) if owner == path => return Ok(candidate),
            Some(_) => continue,
        }
    }
    Err(MarkdownExportError::InvalidManifest(format!(
        "không sinh được document_id cho '{path}'"
    )))
}

/// Áp preview vào state trong một revision mới.
///
/// Thứ tự: mở `IMMEDIATE` → đọc revision hiện tại → ghi `documents` → chụp
/// `documents_by_revision` tại revision mới → tăng `save_meta.revision` → ghi
/// `save_revisions`. Không đụng `turn_counter`, `world_state_revisions`,
/// `character_stats` hay `game_time_ms`.
pub fn commit_lore_import(
    conn: &mut Connection,
    preview: &LoreImportPreview,
    turn_in_flight: bool,
) -> Result<LoreImportOutcome, MarkdownExportError> {
    if turn_in_flight {
        return Err(MarkdownExportError::TurnInFlight);
    }
    if preview.is_empty() {
        return Err(MarkdownExportError::NoChanges);
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let current_rev: Option<i64> = tx
        .query_row(
            "SELECT revision FROM save_meta WHERE rowid = (SELECT MIN(rowid) FROM save_meta);",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(current_rev) = current_rev else {
        return Err(MarkdownExportError::SaveMetaMissing);
    };
    let current_rev =
        Revision::try_from(current_rev).map_err(|_| MarkdownExportError::RevisionConflict {
            expected: 0,
            actual: u64::try_from(current_rev).unwrap_or(0),
        })?;
    let new_rev =
        current_rev
            .checked_next()
            .map_err(|_| MarkdownExportError::RevisionConflict {
                expected: current_rev.as_u64(),
                actual: u64::MAX,
            })?;
    let new_rev_i64 = new_rev
        .try_to_i64()
        .map_err(|_| MarkdownExportError::RevisionConflict {
            expected: current_rev.as_u64(),
            actual: new_rev.as_u64(),
        })?;
    let now = chrono_now_iso();

    for file in &preview.files {
        let relative = safe_relative_path(&file.path)?;
        let path = relative.to_string_lossy().replace('\\', "/");
        let document_id = ensure_document_id(&tx, &path)?;
        let entity_id = resolve_entity_target(&tx, &path)?;
        tx.execute(
            "INSERT INTO documents (document_id, path, title, content, sha256)
             VALUES (?1, ?2, ?2, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET
                 content = excluded.content,
                 sha256 = excluded.sha256;",
            params![document_id, path, file.content, file.sha256],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO entity_documents (entity_id, document_id) VALUES (?1, ?2);",
            params![entity_id, document_id],
        )?;
    }

    for path in &preview.removed {
        let document_id: Option<String> = tx
            .query_row(
                "SELECT document_id FROM documents WHERE path = ?1;",
                [path],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(document_id) = document_id {
            tx.execute(
                "DELETE FROM entity_documents WHERE document_id = ?1;",
                [&document_id],
            )?;
            tx.execute(
                "DELETE FROM documents WHERE document_id = ?1;",
                [&document_id],
            )?;
        }
    }

    // Chụp lại toàn bộ tài liệu tại revision mới để timeline đọc được.
    tx.execute(
        "INSERT OR REPLACE INTO documents_by_revision (revision, path, content)
         SELECT ?1, path, content FROM documents;",
        [new_rev_i64],
    )?;

    tx.execute(
        "UPDATE save_meta SET revision = ?1, updated_at = ?2
         WHERE rowid = (SELECT MIN(rowid) FROM save_meta);",
        params![new_rev_i64, now],
    )?;

    let summary = format!(
        "Nhập lore từ bản export revision {}: +{} ~{} -{}",
        preview.source_revision,
        preview.added.len(),
        preview.modified.len(),
        preview.removed.len()
    );
    tx.execute(
        "INSERT INTO save_revisions (revision, committed_at, request_id, turn_id, summary)
         VALUES (?1, ?2, NULL, NULL, ?3);",
        params![new_rev_i64, now, summary],
    )?;

    tx.commit()?;

    Ok(LoreImportOutcome {
        revision: new_rev,
        added: preview.added.len(),
        modified: preview.modified.len(),
        removed: preview.removed.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::migrations::run_migrations;
    use tempfile::TempDir;

    const SAVE_ID: &str = "save_m1_seed_001";

    fn fresh_db() -> Connection {
        let mut conn = Connection::open_in_memory().expect("open in-memory db");
        conn.pragma_update(None, "foreign_keys", "ON")
            .expect("enable foreign keys");
        run_migrations(&mut conn).expect("run migrations");
        conn.execute(
            "INSERT INTO save_meta (
                 save_id, schema_version, revision, turn_counter, created_at, updated_at,
                 lineage_root_id, parent_save_id, parent_revision, parent_turn_id,
                 branch_kind, branch_note)
             VALUES (?1, ?2, 3, 0, '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z',
                     ?1, NULL, NULL, NULL, 'root', NULL);",
            params![SAVE_ID, crate::storage::migrations::CURRENT_SCHEMA_VERSION],
        )
        .expect("insert save_meta");
        conn.execute(
            "INSERT INTO entities (entity_id, kind, name, description, is_active)
             VALUES ('world', 'world', 'Thế giới', 'Gốc', 1);",
            [],
        )
        .expect("insert world entity");
        conn.execute(
            "INSERT INTO entities (entity_id, kind, name, description, is_active)
             VALUES ('player_1', 'character', 'Lâm Phong', 'Nhân vật chính', 1);",
            [],
        )
        .expect("insert player entity");
        conn.execute(
            "INSERT INTO entities (entity_id, kind, name, description, is_active)
             VALUES ('loc_sect_gate', 'location', 'Cổng tông môn', 'Cổng', 1);",
            [],
        )
        .expect("insert location entity");
        conn.execute(
            "INSERT INTO locations (location_id, name, description, danger_level)
             VALUES ('loc_sect_gate', 'Cổng tông môn', 'Cổng', 0);",
            [],
        )
        .expect("insert location");
        conn.execute(
            "INSERT INTO documents (document_id, path, title, content, sha256)
             VALUES ('doc_world_knowledge_md', 'world/knowledge.md', 'world/knowledge.md',
                     '# Tri thức\n\nBản gốc.\n', ?1);",
            params![sha256_hex("# Tri thức\n\nBản gốc.\n")],
        )
        .expect("insert document");
        conn.execute(
            "INSERT INTO entity_documents (entity_id, document_id)
             VALUES ('world', 'doc_world_knowledge_md');",
            [],
        )
        .expect("insert entity_documents");
        conn
    }

    fn save_id() -> SaveId {
        SaveId::new(SAVE_ID).expect("valid save id")
    }

    /// Thêm một request + turn_commit để `narrative_blocks` thoả khoá ngoại.
    fn seed_turn(conn: &Connection, turn_id: i64) {
        conn.execute(
            "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind,
                 expected_base_revision, status, committed_revision, created_at)
             VALUES (?1, ?2, x'00', 'move', 0, 'committed', 3, '2025-01-01T00:00:00Z');",
            params![format!("req_{turn_id}"), SAVE_ID],
        )
        .expect("insert request");
        conn.execute(
            "INSERT INTO turn_commits (turn_id, revision_before, revision_after, request_id,
                 committed_at, canonical_receipt_json, canonical_patch_json)
             VALUES (?1, 2, 3, ?2, '2025-01-01T00:00:00Z', '{}', '{}');",
            params![turn_id, format!("req_{turn_id}")],
        )
        .expect("insert turn_commit");
    }

    #[allow(clippy::too_many_arguments)]
    fn seed_block(
        conn: &Connection,
        block_id: &str,
        turn_id: i64,
        ordinal: i64,
        kind: &str,
        text: &str,
        visibility: &str,
        epistemic: &str,
        known_by: &[&str],
    ) {
        let json = serde_json::to_string(known_by).expect("known_by json");
        let speaker: Option<&str> = if kind == "dialogue" {
            Some("player_1")
        } else {
            None
        };
        conn.execute(
            "INSERT INTO narrative_blocks (block_id, turn_id, ordinal, kind, text,
                 speaker_id, channel, reader_visibility, epistemic_status,
                 known_by_entities_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8, ?9);",
            params![
                block_id, turn_id, ordinal, kind, text, speaker, visibility, epistemic, json
            ],
        )
        .expect("insert narrative block");
    }

    /// Bộ dữ liệu transcript có đủ lớp quyền đọc để kiểm tra lọc theo góc nhìn.
    fn transcript_db() -> Connection {
        let conn = fresh_db();
        seed_turn(&conn, 1);
        seed_block(
            &conn,
            "blk_1",
            1,
            0,
            "scene",
            "Sương mù phủ kín cổng tông môn.",
            "player_scene",
            "fact",
            &[],
        );
        seed_block(
            &conn,
            "blk_2",
            1,
            1,
            "dialogue",
            "Ta đã tới rồi.",
            "player_scene",
            "fact",
            &[],
        );
        seed_turn(&conn, 2);
        seed_block(
            &conn,
            "blk_3",
            2,
            0,
            "scene",
            "Kiếm khí phong ấn dưới núi đang thức tỉnh.",
            "restricted",
            "fact",
            &[],
        );
        seed_block(
            &conn,
            "blk_4",
            2,
            1,
            "scene",
            "Hàn Tuyết cảm nhận kiếm khí của mình.",
            "player_scene",
            "fact",
            &["npc_han_tuyet"],
        );
        seed_block(
            &conn,
            "blk_5",
            2,
            2,
            "scene",
            "Lời đồn nói kiếm khí đã mất.",
            "player_scene",
            "rumor",
            &[],
        );
        seed_block(
            &conn,
            "blk_6",
            2,
            3,
            "system",
            "Hệ thống: đã lưu tiến trình.",
            "omniscient",
            "fact",
            &[],
        );
        conn
    }

    fn read_transcript(dir: &Path, mode: ExportPerspective) -> String {
        let path = dir.join(format!(
            "{EXPORT_TRANSCRIPT_DIR}/{}-transcript.md",
            mode.slug()
        ));
        std::fs::read_to_string(&path).expect("read transcript")
    }

    fn live_revision(conn: &Connection) -> u64 {
        conn.query_row(
            "SELECT revision FROM save_meta WHERE rowid = (SELECT MIN(rowid) FROM save_meta);",
            [],
            |r| r.get::<_, i64>(0),
        )
        .expect("read revision") as u64
    }

    fn doc_content(conn: &Connection, path: &str) -> Option<String> {
        conn.query_row(
            "SELECT content FROM documents WHERE path = ?1;",
            [path],
            |r| r.get(0),
        )
        .optional()
        .expect("read document")
    }

    #[test]
    fn export_writes_manifest_with_revision_and_hashes() {
        let conn = fresh_db();
        let dir = TempDir::new().expect("temp dir");
        let manifest = export_world_markdown(&conn, &save_id(), dir.path(), "2025-02-01T00:00:00Z")
            .expect("export");

        assert_eq!(manifest.format_version, EXPORT_FORMAT_VERSION);
        assert_eq!(manifest.save_id, SAVE_ID);
        assert_eq!(manifest.source_revision, 3);
        assert_eq!(manifest.files.len(), 1);
        assert_eq!(manifest.files[0].path, "world/knowledge.md");
        assert_eq!(
            manifest.files[0].sha256,
            sha256_hex("# Tri thức\n\nBản gốc.\n")
        );

        let written = std::fs::read_to_string(dir.path().join("world/knowledge.md"))
            .expect("read exported file");
        assert_eq!(written, "# Tri thức\n\nBản gốc.\n");
        assert!(dir.path().join(EXPORT_MANIFEST_FILE).is_file());
        verify_export(dir.path()).expect("verify export");
    }

    #[test]
    fn export_is_read_only_and_never_bumps_revision() {
        let conn = fresh_db();
        let dir = TempDir::new().expect("temp dir");
        let before = live_revision(&conn);
        let revisions_before: i64 = conn
            .query_row("SELECT COUNT(*) FROM save_revisions;", [], |r| r.get(0))
            .expect("count revisions");

        export_world_markdown(&conn, &save_id(), dir.path(), "2025-02-01T00:00:00Z")
            .expect("export");

        assert_eq!(live_revision(&conn), before);
        let revisions_after: i64 = conn
            .query_row("SELECT COUNT(*) FROM save_revisions;", [], |r| r.get(0))
            .expect("count revisions");
        assert_eq!(revisions_after, revisions_before);
    }

    #[test]
    fn export_failure_leaves_committed_state_untouched() {
        let conn = fresh_db();
        // Đường dẫn đích trỏ vào một tệp thường ⇒ create_dir_all thất bại.
        let dir = TempDir::new().expect("temp dir");
        let blocker = dir.path().join("blocked");
        std::fs::write(&blocker, b"not a directory").expect("write blocker");

        let before = live_revision(&conn);
        let err = export_world_markdown(&conn, &save_id(), &blocker, "2025-02-01T00:00:00Z")
            .expect_err("export must fail");
        assert!(matches!(err, MarkdownExportError::Io(_)));
        assert_eq!(live_revision(&conn), before);
        assert_eq!(
            doc_content(&conn, "world/knowledge.md").as_deref(),
            Some("# Tri thức\n\nBản gốc.\n")
        );
    }

    #[test]
    fn export_rejects_unsafe_document_path() {
        let conn = fresh_db();
        conn.execute(
            "INSERT INTO documents (document_id, path, title, content, sha256)
             VALUES ('doc_evil', '../escape.md', '../escape.md', 'x', ?1);",
            params![sha256_hex("x")],
        )
        .expect("insert evil document");

        let dir = TempDir::new().expect("temp dir");
        let err = export_world_markdown(&conn, &save_id(), dir.path(), "2025-02-01T00:00:00Z")
            .expect_err("must reject traversal");
        assert!(matches!(err, MarkdownExportError::UnsafePath(_)));
        assert!(!dir.path().join("..").join("escape.md").exists());
    }

    #[test]
    fn preview_reports_added_modified_removed_without_writing() {
        let conn = fresh_db();
        let dir = TempDir::new().expect("temp dir");
        export_world_markdown(&conn, &save_id(), dir.path(), "2025-02-01T00:00:00Z")
            .expect("export");

        // Sửa một tệp, thêm một tệp mới trong bản export.
        std::fs::write(
            dir.path().join("world/knowledge.md"),
            "# Tri thức\n\nBản sửa từ ngoài.\n",
        )
        .expect("rewrite knowledge");
        std::fs::create_dir_all(dir.path().join("world/npcs")).expect("mkdir npcs");
        std::fs::write(
            dir.path().join("world/npcs/npc_002.md"),
            "# NPC 002\n\nMới.\n",
        )
        .expect("write npc doc");

        let before = live_revision(&conn);
        let preview = preview_lore_import(&conn, dir.path()).expect("preview");

        assert_eq!(preview.source_revision, 3);
        assert_eq!(preview.added, vec!["world/npcs/npc_002.md".to_string()]);
        assert_eq!(preview.modified, vec!["world/knowledge.md".to_string()]);
        assert!(preview.removed.is_empty());
        assert_eq!(preview.changed_count(), 2);
        // Preview không được ghi gì.
        assert_eq!(live_revision(&conn), before);
        assert_eq!(
            doc_content(&conn, "world/knowledge.md").as_deref(),
            Some("# Tri thức\n\nBản gốc.\n")
        );
        assert!(doc_content(&conn, "world/npcs/npc_002.md").is_none());
    }

    #[test]
    fn preview_reports_removed_documents() {
        let conn = fresh_db();
        let dir = TempDir::new().expect("temp dir");
        export_world_markdown(&conn, &save_id(), dir.path(), "2025-02-01T00:00:00Z")
            .expect("export");
        std::fs::remove_file(dir.path().join("world/knowledge.md")).expect("remove file");

        let preview = preview_lore_import(&conn, dir.path()).expect("preview");
        assert_eq!(preview.removed, vec!["world/knowledge.md".to_string()]);
        assert!(preview.added.is_empty());
        assert!(preview.modified.is_empty());
    }

    #[test]
    fn preview_rejects_missing_manifest() {
        let conn = fresh_db();
        let dir = TempDir::new().expect("temp dir");
        std::fs::create_dir_all(dir.path().join("world")).expect("mkdir world");
        std::fs::write(dir.path().join("world/knowledge.md"), "# x\n").expect("write");

        let err = preview_lore_import(&conn, dir.path()).expect_err("must reject");
        assert!(matches!(err, MarkdownExportError::ManifestMissing(_)));
    }

    #[test]
    fn preview_rejects_path_outside_root() {
        let conn = fresh_db();
        let dir = TempDir::new().expect("temp dir");
        export_world_markdown(&conn, &save_id(), dir.path(), "2025-02-01T00:00:00Z")
            .expect("export");

        // Tạo symlink trỏ ra ngoài root (chỉ chạy được khi OS cho phép).
        let outside = TempDir::new().expect("outside dir");
        let outside_file = outside.path().join("leak.md");
        std::fs::write(&outside_file, "# leak\n").expect("write outside");
        let link = dir.path().join("world/leak.md");
        let linked = {
            #[cfg(windows)]
            {
                std::os::windows::fs::symlink_file(&outside_file, &link).is_ok()
            }
            #[cfg(not(windows))]
            {
                std::os::unix::fs::symlink(&outside_file, &link).is_ok()
            }
        };
        if !linked {
            // Môi trường không cho tạo symlink (Windows thiếu quyền) ⇒ bỏ qua nhánh này.
            return;
        }

        let err = preview_lore_import(&conn, dir.path()).expect_err("must reject symlink");
        assert!(matches!(
            err,
            MarkdownExportError::ReparsePoint(_) | MarkdownExportError::UnsafePath(_)
        ));
    }

    #[test]
    fn commit_creates_new_revision_and_snapshot() {
        let mut conn = fresh_db();
        let dir = TempDir::new().expect("temp dir");
        export_world_markdown(&conn, &save_id(), dir.path(), "2025-02-01T00:00:00Z")
            .expect("export");
        std::fs::write(
            dir.path().join("world/knowledge.md"),
            "# Tri thức\n\nBản sửa từ ngoài.\n",
        )
        .expect("rewrite knowledge");

        let preview = preview_lore_import(&conn, dir.path()).expect("preview");
        let outcome = commit_lore_import(&mut conn, &preview, false).expect("commit");

        assert_eq!(outcome.revision, Revision::new(4));
        assert_eq!(outcome.modified, 1);
        assert_eq!(live_revision(&conn), 4);
        assert_eq!(
            doc_content(&conn, "world/knowledge.md").as_deref(),
            Some("# Tri thức\n\nBản sửa từ ngoài.\n")
        );

        let snapshot: Option<String> = conn
            .query_row(
                "SELECT content FROM documents_by_revision WHERE revision = 4 AND path = 'world/knowledge.md';",
                [],
                |r| r.get(0),
            )
            .optional()
            .expect("read snapshot");
        assert_eq!(
            snapshot.as_deref(),
            Some("# Tri thức\n\nBản sửa từ ngoài.\n")
        );

        let summary: Option<String> = conn
            .query_row(
                "SELECT summary FROM save_revisions WHERE revision = 4;",
                [],
                |r| r.get(0),
            )
            .optional()
            .expect("read summary");
        assert!(summary.expect("summary exists").contains("Nhập lore"));
    }

    #[test]
    fn commit_does_not_touch_turn_counter_or_game_time() {
        let mut conn = fresh_db();
        conn.execute(
            "INSERT INTO world_settings (setting_key, setting_value) VALUES ('game_time_ms', '1234');",
            [],
        )
        .expect("insert game time");
        let dir = TempDir::new().expect("temp dir");
        export_world_markdown(&conn, &save_id(), dir.path(), "2025-02-01T00:00:00Z")
            .expect("export");
        std::fs::write(dir.path().join("world/knowledge.md"), "# Mới\n").expect("rewrite");

        let preview = preview_lore_import(&conn, dir.path()).expect("preview");
        commit_lore_import(&mut conn, &preview, false).expect("commit");

        let turn_counter: i64 = conn
            .query_row("SELECT turn_counter FROM save_meta;", [], |r| r.get(0))
            .expect("read turn_counter");
        assert_eq!(turn_counter, 0);
        let game_time: String = conn
            .query_row(
                "SELECT setting_value FROM world_settings WHERE setting_key = 'game_time_ms';",
                [],
                |r| r.get(0),
            )
            .expect("read game time");
        assert_eq!(game_time, "1234");
        let world_revs: i64 = conn
            .query_row("SELECT COUNT(*) FROM world_state_revisions;", [], |r| {
                r.get(0)
            })
            .expect("count world revisions");
        assert_eq!(world_revs, 0);
    }

    #[test]
    fn commit_rejects_when_turn_in_flight() {
        let mut conn = fresh_db();
        let dir = TempDir::new().expect("temp dir");
        export_world_markdown(&conn, &save_id(), dir.path(), "2025-02-01T00:00:00Z")
            .expect("export");
        std::fs::write(dir.path().join("world/knowledge.md"), "# Mới\n").expect("rewrite");
        let preview = preview_lore_import(&conn, dir.path()).expect("preview");

        let err = commit_lore_import(&mut conn, &preview, true).expect_err("must reject");
        assert!(matches!(err, MarkdownExportError::TurnInFlight));
        assert_eq!(live_revision(&conn), 3);
    }

    #[test]
    fn commit_rejects_empty_preview() {
        let mut conn = fresh_db();
        let dir = TempDir::new().expect("temp dir");
        export_world_markdown(&conn, &save_id(), dir.path(), "2025-02-01T00:00:00Z")
            .expect("export");
        let preview = preview_lore_import(&conn, dir.path()).expect("preview");
        assert!(preview.is_empty());

        let err = commit_lore_import(&mut conn, &preview, false).expect_err("must reject");
        assert!(matches!(err, MarkdownExportError::NoChanges));
        assert_eq!(live_revision(&conn), 3);
    }

    #[test]
    fn old_export_never_writes_back_without_explicit_import() {
        let conn = fresh_db();
        let dir = TempDir::new().expect("temp dir");
        export_world_markdown(&conn, &save_id(), dir.path(), "2025-02-01T00:00:00Z")
            .expect("export");

        // State tiến hoá sau khi export (mô phỏng một lượt chơi đã commit).
        conn.execute(
            "UPDATE documents SET content = '# Tri thức\n\nBản mới trong DB.\n', sha256 = ?1
             WHERE path = 'world/knowledge.md';",
            params![sha256_hex("# Tri thức\n\nBản mới trong DB.\n")],
        )
        .expect("update document");

        // Chỉ đọc lại save: bản export cũ không được tự ghi ngược.
        assert_eq!(
            doc_content(&conn, "world/knowledge.md").as_deref(),
            Some("# Tri thức\n\nBản mới trong DB.\n")
        );

        // Preview chỉ ra khác biệt, vẫn không ghi.
        let preview = preview_lore_import(&conn, dir.path()).expect("preview");
        assert_eq!(preview.modified, vec!["world/knowledge.md".to_string()]);
        assert_eq!(
            doc_content(&conn, "world/knowledge.md").as_deref(),
            Some("# Tri thức\n\nBản mới trong DB.\n")
        );
    }

    #[test]
    fn commit_removes_documents_absent_from_export() {
        let mut conn = fresh_db();
        let dir = TempDir::new().expect("temp dir");
        export_world_markdown(&conn, &save_id(), dir.path(), "2025-02-01T00:00:00Z")
            .expect("export");
        std::fs::remove_file(dir.path().join("world/knowledge.md")).expect("remove file");

        let preview = preview_lore_import(&conn, dir.path()).expect("preview");
        let outcome = commit_lore_import(&mut conn, &preview, false).expect("commit");

        assert_eq!(outcome.removed, 1);
        assert!(doc_content(&conn, "world/knowledge.md").is_none());
        let links: i64 = conn
            .query_row("SELECT COUNT(*) FROM entity_documents;", [], |r| r.get(0))
            .expect("count links");
        assert_eq!(links, 0);
    }

    #[test]
    fn commit_attaches_new_documents_to_matching_entity() {
        let mut conn = fresh_db();
        let dir = TempDir::new().expect("temp dir");
        export_world_markdown(&conn, &save_id(), dir.path(), "2025-02-01T00:00:00Z")
            .expect("export");
        std::fs::create_dir_all(dir.path().join("world/locations")).expect("mkdir locations");
        std::fs::write(
            dir.path().join("world/locations/loc_sect_gate.md"),
            "# Cổng tông môn\n\nMô tả mới.\n",
        )
        .expect("write location doc");

        let preview = preview_lore_import(&conn, dir.path()).expect("preview");
        commit_lore_import(&mut conn, &preview, false).expect("commit");

        let owner: Option<String> = conn
            .query_row(
                "SELECT ed.entity_id FROM entity_documents ed
                 JOIN documents d ON d.document_id = ed.document_id
                 WHERE d.path = 'world/locations/loc_sect_gate.md';",
                [],
                |r| r.get(0),
            )
            .optional()
            .expect("read owner");
        assert_eq!(owner.as_deref(), Some("loc_sect_gate"));
    }

    #[test]
    fn safe_relative_path_rejects_escapes() {
        assert!(safe_relative_path("world/knowledge.md").is_ok());
        assert!(safe_relative_path("").is_err());
        assert!(safe_relative_path("../escape.md").is_err());
        assert!(safe_relative_path("world/../../escape.md").is_err());
        assert!(safe_relative_path("/abs/path.md").is_err());
        assert!(safe_relative_path("C:/abs/path.md").is_err());
        assert!(safe_relative_path("world\\knowledge.md").is_err());
        assert!(safe_relative_path("./world/knowledge.md").is_ok());
    }

    #[test]
    fn export_transcript_character_perspective_hides_secrets() {
        let conn = transcript_db();
        let dir = TempDir::new().expect("temp dir");
        let manifest = export_transcript_markdown(
            &conn,
            &save_id(),
            dir.path(),
            ExportPerspective::CharacterPerspective,
            "2025-02-02T00:00:00Z",
        )
        .expect("export");
        assert_eq!(manifest.files.len(), 1);
        assert_eq!(manifest.files[0].path, "transcript/character-transcript.md");
        let body = read_transcript(dir.path(), ExportPerspective::CharacterPerspective);

        assert!(
            body.contains("Sương mù phủ kín"),
            "phải giữ cảnh người chơi"
        );
        assert!(body.contains("Ta đã tới rồi"), "phải giữ thoại người chơi");
        assert!(
            !body.contains("Kiếm khí phong ấn"),
            "không được rò khối restricted"
        );
        assert!(
            !body.contains("Hàn Tuyết cảm nhận"),
            "không được rò khối known_by của nhân vật khác"
        );
        assert!(!body.contains("Lời đồn"), "không được rò lời đồn");
        assert!(
            !body.contains("Hệ thống: đã lưu"),
            "không được rò khối hệ thống"
        );
        assert!(
            !body.contains("Quyền đọc:"),
            "bản nhân vật không dán nhãn metadata"
        );
    }

    #[test]
    fn export_transcript_omniscient_keeps_every_block_with_labels() {
        let conn = transcript_db();
        let dir = TempDir::new().expect("temp dir");
        export_transcript_markdown(
            &conn,
            &save_id(),
            dir.path(),
            ExportPerspective::OmniscientReader,
            "2025-02-02T00:00:00Z",
        )
        .expect("export");
        let body = read_transcript(dir.path(), ExportPerspective::OmniscientReader);

        for expected in [
            "Sương mù phủ kín",
            "Kiếm khí phong ấn",
            "Hàn Tuyết cảm nhận",
            "Lời đồn",
            "Hệ thống: đã lưu",
        ] {
            assert!(body.contains(expected), "bản toàn tri thiếu: {expected}");
        }
        assert!(body.contains("Quyền đọc: giới hạn · Tri thức: sự thật"));
        assert!(body.contains("Tri thức: lời đồn"));
    }

    #[test]
    fn export_transcript_appends_speaker_and_turn_headings() {
        let conn = transcript_db();
        let dir = TempDir::new().expect("temp dir");
        export_transcript_markdown(
            &conn,
            &save_id(),
            dir.path(),
            ExportPerspective::OmniscientReader,
            "2025-02-02T00:00:00Z",
        )
        .expect("export");
        let body = read_transcript(dir.path(), ExportPerspective::OmniscientReader);
        assert!(body.contains("## Lượt 1"));
        assert!(body.contains("## Lượt 2"));
        assert!(
            body.contains("## Thoại — player_1"),
            "khối dialogue phải kèm người nói"
        );
    }

    #[test]
    fn export_transcript_is_outside_world_dir_so_import_ignores_it() {
        let conn = transcript_db();
        let dir = TempDir::new().expect("temp dir");
        export_transcript_markdown(
            &conn,
            &save_id(),
            dir.path(),
            ExportPerspective::OmniscientReader,
            "2025-02-02T00:00:00Z",
        )
        .expect("transcript");
        export_world_markdown(&conn, &save_id(), dir.path(), "2025-02-02T00:00:00Z")
            .expect("world");

        let preview = preview_lore_import(&conn, dir.path()).expect("preview");
        assert!(
            !preview
                .files
                .iter()
                .any(|f| f.path.starts_with("transcript/")),
            "lore import không được đọc transcript: {:?}",
            preview.files.iter().map(|f| &f.path).collect::<Vec<_>>()
        );
        assert!(preview.is_empty(), "transcript không được tạo diff lore");
    }

    #[test]
    fn export_transcript_manifest_verifies() {
        let conn = transcript_db();
        let dir = TempDir::new().expect("temp dir");
        let manifest = export_transcript_markdown(
            &conn,
            &save_id(),
            dir.path(),
            ExportPerspective::OmniscientReader,
            "2025-02-02T00:00:00Z",
        )
        .expect("export");
        // Transcript export không được đụng revision của save.
        assert_eq!(manifest.source_revision, live_revision(&conn));
        let verified = verify_export(dir.path()).expect("verify");
        assert_eq!(verified.files, manifest.files);
    }

    #[test]
    fn export_transcript_does_not_change_save_revision() {
        let conn = transcript_db();
        let before = live_revision(&conn);
        let blocks_before: i64 = conn
            .query_row("SELECT COUNT(*) FROM narrative_blocks;", [], |r| r.get(0))
            .expect("count");
        let dir = TempDir::new().expect("temp dir");
        export_transcript_markdown(
            &conn,
            &save_id(),
            dir.path(),
            ExportPerspective::CharacterPerspective,
            "2025-02-02T00:00:00Z",
        )
        .expect("export");
        let blocks_after: i64 = conn
            .query_row("SELECT COUNT(*) FROM narrative_blocks;", [], |r| r.get(0))
            .expect("count");
        assert_eq!(live_revision(&conn), before, "export là read-only");
        assert_eq!(blocks_before, blocks_after, "export không ghi block");
    }

    #[test]
    fn export_transcript_with_no_blocks_explains_emptiness() {
        let conn = fresh_db();
        let dir = TempDir::new().expect("temp dir");
        export_transcript_markdown(
            &conn,
            &save_id(),
            dir.path(),
            ExportPerspective::CharacterPerspective,
            "2025-02-02T00:00:00Z",
        )
        .expect("export");
        let body = read_transcript(dir.path(), ExportPerspective::CharacterPerspective);
        assert!(body.contains("Chưa có khối tường thuật nào"));
    }
}
