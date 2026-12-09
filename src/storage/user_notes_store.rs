//! Sidecar SQLite cho ghi chú do **người chơi** sở hữu (T70–T73).
//!
//! Sidecar này là `saves/<save-id>/user_notes.sqlite`, **hoàn toàn tách biệt** khỏi
//! `world.sqlite`. Trách nhiệm duy nhất: lưu recap view state, bookmark, báo cáo AI
//! hiểu sai và sổ tay điều tra của người chơi.
//!
//! Bất biến:
//! - Không bao giờ chạm `world.sqlite`, `save_meta.revision` hay `game_time_ms`; API
//!   ở đây **không nhận** connection của `world.sqlite`.
//! - Ghi sidecar vì thế **không bump revision** và an toàn khi dùng offline hoặc ngay
//!   giữa một lượt chơi (không khoá, không đụng transaction của lượt).
//! - Schema tạo idempotent, mọi bảng dùng `IF NOT EXISTS`.
//! - Mọi giá trị thời gian là chuỗi UTC do caller truyền vào (`now_utc`).

use rusqlite::backup::Backup;
use rusqlite::{Connection, OptionalExtension, params};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use thiserror::Error;

/// Tên tệp sidecar bên trong thư mục save.
pub const USER_NOTES_DB_FILE: &str = "user_notes.sqlite";
/// Phiên bản schema hiện tại của sidecar.
pub const USER_NOTES_SCHEMA_VERSION: u32 = 1;

/// Lỗi khi thao tác trên sidecar ghi chú người chơi.
#[derive(Debug, Error)]
pub enum UserNotesError {
    /// Lỗi từ SQLite.
    #[error("Lỗi SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// Lỗi vào/ra tệp.
    #[error("Lỗi I/O: {0}")]
    Io(#[from] std::io::Error),

    /// Lỗi tuần tự hoá JSON.
    #[error("Lỗi JSON: {0}")]
    Json(#[from] serde_json::Error),

    /// Bản ghi được yêu cầu không tồn tại.
    #[error("Không tìm thấy: {0}")]
    NotFound(String),

    /// Neo bookmark không có nhóm khóa hoàn chỉnh.
    #[error("Neo không hợp lệ: {0}")]
    InvalidAnchor(String),

    /// Tham số đầu vào sai (rỗng, sai miền giá trị...).
    #[error("Tham số không hợp lệ: {0}")]
    InvalidArgument(String),
}

const USER_NOTES_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS user_notes_meta (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS recap_view_state (
    save_id TEXT PRIMARY KEY NOT NULL,
    last_opened_wallclock_utc TEXT,
    last_dismissed_recap_revision INTEGER,
    updated_at_utc TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS player_bookmarks (
    bookmark_id TEXT PRIMARY KEY NOT NULL,
    save_id TEXT NOT NULL,
    turn_id TEXT,
    message_id TEXT,
    block_ordinal INTEGER,
    source_revision INTEGER,
    event_id TEXT,
    entity_id TEXT,
    title TEXT NOT NULL,
    note TEXT,
    created_at_utc TEXT NOT NULL,
    updated_at_utc TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_player_bookmarks_save
    ON player_bookmarks (save_id, created_at_utc DESC);

CREATE TABLE IF NOT EXISTS ai_misread_reports (
    report_id TEXT PRIMARY KEY NOT NULL,
    save_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    request_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    message_id TEXT NOT NULL,
    block_ordinal INTEGER NOT NULL,
    issue_kind TEXT NOT NULL,
    user_note TEXT,
    created_at_utc TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_ai_misread_reports_save
    ON ai_misread_reports (save_id, created_at_utc DESC);

CREATE TABLE IF NOT EXISTS mystery_questions (
    question_id TEXT PRIMARY KEY NOT NULL,
    save_id TEXT NOT NULL,
    question TEXT NOT NULL CHECK (length(trim(question)) > 0),
    hypothesis TEXT,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open','closed')),
    created_at_utc TEXT NOT NULL,
    updated_at_utc TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_mystery_questions_save
    ON mystery_questions (save_id, created_at_utc DESC);

CREATE TABLE IF NOT EXISTS mystery_clues (
    clue_id TEXT PRIMARY KEY NOT NULL,
    question_id TEXT NOT NULL REFERENCES mystery_questions (question_id) ON DELETE CASCADE,
    save_id TEXT NOT NULL,
    clue_text TEXT NOT NULL,
    source_turn_id TEXT,
    source_message_id TEXT,
    source_block_ordinal INTEGER,
    claim_id TEXT,
    fact_id TEXT,
    event_id TEXT,
    created_at_utc TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_mystery_clues_question
    ON mystery_clues (question_id, created_at_utc);
";

/// Mở sidecar tại đường dẫn `path`, tạo file + schema nếu chưa có.
pub fn open_user_notes_connection(path: impl AsRef<Path>) -> Result<Connection, UserNotesError> {
    let conn = Connection::open(path)?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA busy_timeout = 5000;",
    )?;
    verify_common_pragmas(&conn)?;
    ensure_schema(&conn)?;
    Ok(conn)
}

/// Mở sidecar trong bộ nhớ (chỉ dùng cho test).
pub fn open_in_memory_user_notes_connection() -> Result<Connection, UserNotesError> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA synchronous = FULL;
         PRAGMA busy_timeout = 5000;",
    )?;
    verify_common_pragmas(&conn)?;
    ensure_schema(&conn)?;
    Ok(conn)
}

/// Mở (và tạo nếu chưa có) sidecar cho `save_dir` = thư mục `saves/<save-id>/`.
pub fn open_user_notes_for_save(save_dir: impl AsRef<Path>) -> Result<Connection, UserNotesError> {
    let dir = save_dir.as_ref();
    fs::create_dir_all(dir)?;
    open_user_notes_connection(dir.join(USER_NOTES_DB_FILE))
}

/// Đọc phiên bản schema của sidecar; trả `0` khi chưa có bản ghi meta.
pub fn user_notes_schema_version(conn: &Connection) -> Result<u32, UserNotesError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM user_notes_meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    match raw {
        None => Ok(0),
        Some(value) => value.parse::<u32>().map_err(|_| {
            UserNotesError::InvalidArgument(format!("schema_version không phải số: '{value}'"))
        }),
    }
}

fn verify_common_pragmas(conn: &Connection) -> Result<(), UserNotesError> {
    let fk: i64 = conn.query_row("PRAGMA foreign_keys;", [], |r| r.get(0))?;
    if fk != 1 {
        return Err(UserNotesError::InvalidArgument(format!(
            "PRAGMA foreign_keys mong đợi 1, nhận {fk}"
        )));
    }
    let timeout: i64 = conn.query_row("PRAGMA busy_timeout;", [], |r| r.get(0))?;
    if timeout != 5000 {
        return Err(UserNotesError::InvalidArgument(format!(
            "PRAGMA busy_timeout mong đợi 5000, nhận {timeout}"
        )));
    }
    Ok(())
}

fn ensure_schema(conn: &Connection) -> Result<(), UserNotesError> {
    conn.execute_batch(USER_NOTES_SCHEMA_SQL)?;
    conn.execute(
        "INSERT INTO user_notes_meta (key, value) VALUES ('schema_version', ?1)
         ON CONFLICT(key) DO NOTHING",
        params![USER_NOTES_SCHEMA_VERSION.to_string()],
    )?;
    Ok(())
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn require_non_empty(label: &str, value: &str) -> Result<(), UserNotesError> {
    if value.trim().is_empty() {
        return Err(UserNotesError::InvalidArgument(format!(
            "{label} không được rỗng"
        )));
    }
    Ok(())
}

// --- recap (T70) ---

/// Trạng thái xem recap của một save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecapViewState {
    /// Save sở hữu trạng thái.
    pub save_id: String,
    /// Wallclock UTC lần cuối người chơi mở recap.
    pub last_opened_wallclock_utc: Option<String>,
    /// Revision recap cuối cùng người chơi đã bỏ qua.
    pub last_dismissed_recap_revision: Option<i64>,
}

/// Đọc trạng thái recap; `None` khi save chưa từng mở recap.
pub fn read_recap_view_state(
    conn: &Connection,
    save_id: &str,
) -> Result<Option<RecapViewState>, UserNotesError> {
    require_non_empty("save_id", save_id)?;
    conn.query_row(
        "SELECT save_id, last_opened_wallclock_utc, last_dismissed_recap_revision
         FROM recap_view_state WHERE save_id = ?1",
        params![save_id],
        |row| {
            Ok(RecapViewState {
                save_id: row.get(0)?,
                last_opened_wallclock_utc: row.get(1)?,
                last_dismissed_recap_revision: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(UserNotesError::from)
}

/// Ghi nhận người chơi vừa mở recap của `save_id`.
pub fn record_recap_opened(
    conn: &Connection,
    save_id: &str,
    wallclock_utc: &str,
) -> Result<(), UserNotesError> {
    require_non_empty("save_id", save_id)?;
    require_non_empty("wallclock_utc", wallclock_utc)?;
    conn.execute(
        "INSERT INTO recap_view_state
             (save_id, last_opened_wallclock_utc, last_dismissed_recap_revision, updated_at_utc)
         VALUES (?1, ?2, NULL, ?2)
         ON CONFLICT(save_id) DO UPDATE SET
             last_opened_wallclock_utc = excluded.last_opened_wallclock_utc,
             updated_at_utc = excluded.updated_at_utc",
        params![save_id, wallclock_utc],
    )?;
    Ok(())
}

/// Ghi nhận người chơi đã bỏ qua recap ở `revision`.
pub fn record_recap_dismissed(
    conn: &Connection,
    save_id: &str,
    revision: i64,
    wallclock_utc: &str,
) -> Result<(), UserNotesError> {
    require_non_empty("save_id", save_id)?;
    require_non_empty("wallclock_utc", wallclock_utc)?;
    conn.execute(
        "INSERT INTO recap_view_state
             (save_id, last_opened_wallclock_utc, last_dismissed_recap_revision, updated_at_utc)
         VALUES (?1, NULL, ?2, ?3)
         ON CONFLICT(save_id) DO UPDATE SET
             last_dismissed_recap_revision = excluded.last_dismissed_recap_revision,
             updated_at_utc = excluded.updated_at_utc",
        params![save_id, revision, wallclock_utc],
    )?;
    Ok(())
}

// --- bookmarks (T71) ---

/// Khóa neo bền vững. Chỉ cần MỘT trong các nhóm khóa; `validate()` bắt buộc
/// `(turn_id, message_id, block_ordinal, source_revision)` đủ bộ HOẶC `event_id` HOẶC `entity_id`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BookmarkAnchor {
    /// Turn chứa khối được neo.
    pub turn_id: Option<String>,
    /// Message chứa khối được neo.
    pub message_id: Option<String>,
    /// Thứ tự khối trong message.
    pub block_ordinal: Option<i64>,
    /// Revision nguồn của khối.
    pub source_revision: Option<i64>,
    /// Neo theo event.
    pub event_id: Option<String>,
    /// Neo theo entity (nhân vật/vật phẩm/địa điểm).
    pub entity_id: Option<String>,
}

impl BookmarkAnchor {
    /// Neo vào một khối cụ thể của message.
    pub fn for_block(
        turn_id: impl Into<String>,
        message_id: impl Into<String>,
        block_ordinal: i64,
        source_revision: i64,
    ) -> Self {
        Self {
            turn_id: Some(turn_id.into()),
            message_id: Some(message_id.into()),
            block_ordinal: Some(block_ordinal),
            source_revision: Some(source_revision),
            event_id: None,
            entity_id: None,
        }
    }

    /// Neo vào một event.
    pub fn for_event(event_id: impl Into<String>) -> Self {
        Self {
            event_id: Some(event_id.into()),
            ..Self::default()
        }
    }

    /// Neo vào một entity.
    pub fn for_entity(entity_id: impl Into<String>) -> Self {
        Self {
            entity_id: Some(entity_id.into()),
            ..Self::default()
        }
    }

    /// Kiểm tra neo có ít nhất một nhóm khóa hoàn chỉnh.
    pub fn validate(&self) -> Result<(), UserNotesError> {
        let block_complete = non_empty(&self.turn_id).is_some()
            && non_empty(&self.message_id).is_some()
            && self.block_ordinal.is_some()
            && self.source_revision.is_some();
        let has_event = non_empty(&self.event_id).is_some();
        let has_entity = non_empty(&self.entity_id).is_some();
        if block_complete || has_event || has_entity {
            Ok(())
        } else {
            Err(UserNotesError::InvalidAnchor(
                "cần đủ (turn_id, message_id, block_ordinal, source_revision) hoặc event_id hoặc entity_id"
                    .to_string(),
            ))
        }
    }

    /// Khóa ổn định, dùng để dedupe bookmark trên cùng một neo.
    pub fn stable_key(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(v) = non_empty(&self.turn_id) {
            parts.push(format!("turn:{v}"));
        }
        if let Some(v) = non_empty(&self.message_id) {
            parts.push(format!("msg:{v}"));
        }
        if let Some(v) = self.block_ordinal {
            parts.push(format!("block:{v}"));
        }
        if let Some(v) = self.source_revision {
            parts.push(format!("rev:{v}"));
        }
        if let Some(v) = non_empty(&self.event_id) {
            parts.push(format!("event:{v}"));
        }
        if let Some(v) = non_empty(&self.entity_id) {
            parts.push(format!("entity:{v}"));
        }
        parts.join("|")
    }
}

/// Một bookmark do người chơi tạo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    /// Định danh bookmark.
    pub bookmark_id: String,
    /// Save sở hữu bookmark.
    pub save_id: String,
    /// Neo bền vững của bookmark.
    pub anchor: BookmarkAnchor,
    /// Tiêu đề ngắn hiển thị trong danh sách.
    pub title: String,
    /// Ghi chú tuỳ chọn của người chơi.
    pub note: Option<String>,
    /// Thời điểm tạo (UTC).
    pub created_at_utc: String,
    /// Thời điểm cập nhật gần nhất (UTC).
    pub updated_at_utc: String,
}

fn map_bookmark(row: &rusqlite::Row<'_>) -> rusqlite::Result<Bookmark> {
    Ok(Bookmark {
        bookmark_id: row.get(0)?,
        save_id: row.get(1)?,
        anchor: BookmarkAnchor {
            turn_id: row.get(2)?,
            message_id: row.get(3)?,
            block_ordinal: row.get(4)?,
            source_revision: row.get(5)?,
            event_id: row.get(6)?,
            entity_id: row.get(7)?,
        },
        title: row.get(8)?,
        note: row.get(9)?,
        created_at_utc: row.get(10)?,
        updated_at_utc: row.get(11)?,
    })
}

const BOOKMARK_COLUMNS: &str = "bookmark_id, save_id, turn_id, message_id, block_ordinal, \
     source_revision, event_id, entity_id, title, note, created_at_utc, updated_at_utc";

/// Tạo bookmark mới; `anchor` phải qua `validate()`.
pub fn insert_bookmark(
    conn: &Connection,
    save_id: &str,
    anchor: &BookmarkAnchor,
    title: &str,
    note: Option<&str>,
    now_utc: &str,
) -> Result<Bookmark, UserNotesError> {
    require_non_empty("save_id", save_id)?;
    require_non_empty("title", title)?;
    require_non_empty("now_utc", now_utc)?;
    anchor.validate()?;
    let bookmark_id = uuid::Uuid::new_v4().to_string();
    let note = note.map(str::trim).filter(|v| !v.is_empty());
    conn.execute(
        "INSERT INTO player_bookmarks
             (bookmark_id, save_id, turn_id, message_id, block_ordinal, source_revision,
              event_id, entity_id, title, note, created_at_utc, updated_at_utc)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
        params![
            bookmark_id,
            save_id,
            anchor.turn_id,
            anchor.message_id,
            anchor.block_ordinal,
            anchor.source_revision,
            anchor.event_id,
            anchor.entity_id,
            title.trim(),
            note,
            now_utc
        ],
    )?;
    get_bookmark(conn, &bookmark_id)
}

/// Cập nhật bookmark. `None` giữ nguyên giá trị cũ; `Some("")` xoá ghi chú.
pub fn update_bookmark(
    conn: &Connection,
    bookmark_id: &str,
    title: Option<&str>,
    note: Option<&str>,
    now_utc: &str,
) -> Result<Bookmark, UserNotesError> {
    require_non_empty("bookmark_id", bookmark_id)?;
    require_non_empty("now_utc", now_utc)?;
    let existing = get_bookmark(conn, bookmark_id)?;
    let new_title = match title {
        None => existing.title,
        Some(value) if value.trim().is_empty() => {
            return Err(UserNotesError::InvalidArgument(
                "title không được rỗng".to_string(),
            ));
        }
        Some(value) => value.trim().to_string(),
    };
    let new_note = match note {
        None => existing.note,
        Some(value) if value.trim().is_empty() => None,
        Some(value) => Some(value.trim().to_string()),
    };
    conn.execute(
        "UPDATE player_bookmarks
         SET title = ?1, note = ?2, updated_at_utc = ?3
         WHERE bookmark_id = ?4",
        params![new_title, new_note, now_utc, bookmark_id],
    )?;
    get_bookmark(conn, bookmark_id)
}

/// Xoá bookmark; lỗi `NotFound` nếu không tồn tại.
pub fn delete_bookmark(conn: &Connection, bookmark_id: &str) -> Result<(), UserNotesError> {
    let affected = conn.execute(
        "DELETE FROM player_bookmarks WHERE bookmark_id = ?1",
        params![bookmark_id],
    )?;
    if affected == 0 {
        return Err(UserNotesError::NotFound(format!(
            "bookmark '{bookmark_id}'"
        )));
    }
    Ok(())
}

/// Liệt kê bookmark của một save, mới nhất trước.
pub fn list_bookmarks(conn: &Connection, save_id: &str) -> Result<Vec<Bookmark>, UserNotesError> {
    require_non_empty("save_id", save_id)?;
    let sql = format!(
        "SELECT {BOOKMARK_COLUMNS} FROM player_bookmarks
         WHERE save_id = ?1 ORDER BY created_at_utc DESC, bookmark_id DESC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![save_id], map_bookmark)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(UserNotesError::from)
}

/// Đọc một bookmark theo id.
pub fn get_bookmark(conn: &Connection, bookmark_id: &str) -> Result<Bookmark, UserNotesError> {
    let sql = format!("SELECT {BOOKMARK_COLUMNS} FROM player_bookmarks WHERE bookmark_id = ?1");
    conn.query_row(&sql, params![bookmark_id], map_bookmark)
        .optional()?
        .ok_or_else(|| UserNotesError::NotFound(format!("bookmark '{bookmark_id}'")))
}

// --- misread reports (T72) ---

/// Các loại lỗi AI hiểu sai được chấp nhận.
pub const MISREAD_ISSUE_KINDS: [&str; 5] = [
    "intent_misread",     // Hiểu sai ý định
    "entity_confusion",   // Nhầm nhân vật hoặc vật phẩm
    "forgot_fact",        // Quên dữ kiện
    "knowledge_leak",     // Nhân vật biết điều chưa được biết
    "narration_mismatch", // Lời kể lệch kết quả
];

/// Một báo cáo "AI hiểu sai" do người chơi gửi ở cấp khối.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MisreadReport {
    /// Định danh báo cáo.
    pub report_id: String,
    /// Save sở hữu báo cáo.
    pub save_id: String,
    /// Turn bị báo cáo.
    pub turn_id: String,
    /// Request id của lượt.
    pub request_id: String,
    /// Revision tại thời điểm báo cáo.
    pub revision: i64,
    /// Message chứa khối bị báo cáo.
    pub message_id: String,
    /// Thứ tự khối trong message.
    pub block_ordinal: i64,
    /// Một trong `MISREAD_ISSUE_KINDS`.
    pub issue_kind: String,
    /// Ghi chú tự do của người chơi.
    pub user_note: Option<String>,
    /// Thời điểm tạo (UTC).
    pub created_at_utc: String,
}

/// Lưu một báo cáo hiểu sai; `issue_kind` phải thuộc `MISREAD_ISSUE_KINDS`.
pub fn insert_misread_report(
    conn: &Connection,
    report: &MisreadReport,
) -> Result<(), UserNotesError> {
    require_non_empty("report_id", &report.report_id)?;
    require_non_empty("save_id", &report.save_id)?;
    require_non_empty("turn_id", &report.turn_id)?;
    require_non_empty("request_id", &report.request_id)?;
    require_non_empty("message_id", &report.message_id)?;
    require_non_empty("created_at_utc", &report.created_at_utc)?;
    if !MISREAD_ISSUE_KINDS.contains(&report.issue_kind.as_str()) {
        return Err(UserNotesError::InvalidArgument(format!(
            "issue_kind không hỗ trợ: '{}'",
            report.issue_kind
        )));
    }
    let note = report
        .user_note
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());
    conn.execute(
        "INSERT INTO ai_misread_reports
             (report_id, save_id, turn_id, request_id, revision, message_id,
              block_ordinal, issue_kind, user_note, created_at_utc)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            report.report_id,
            report.save_id,
            report.turn_id,
            report.request_id,
            report.revision,
            report.message_id,
            report.block_ordinal,
            report.issue_kind,
            note,
            report.created_at_utc
        ],
    )?;
    Ok(())
}

/// Liệt kê báo cáo hiểu sai của một save, mới nhất trước.
pub fn list_misread_reports(
    conn: &Connection,
    save_id: &str,
) -> Result<Vec<MisreadReport>, UserNotesError> {
    require_non_empty("save_id", save_id)?;
    let mut stmt = conn.prepare(
        "SELECT report_id, save_id, turn_id, request_id, revision, message_id,
                block_ordinal, issue_kind, user_note, created_at_utc
         FROM ai_misread_reports
         WHERE save_id = ?1 ORDER BY created_at_utc DESC, report_id DESC",
    )?;
    let rows = stmt.query_map(params![save_id], |row| {
        Ok(MisreadReport {
            report_id: row.get(0)?,
            save_id: row.get(1)?,
            turn_id: row.get(2)?,
            request_id: row.get(3)?,
            revision: row.get(4)?,
            message_id: row.get(5)?,
            block_ordinal: row.get(6)?,
            issue_kind: row.get(7)?,
            user_note: row.get(8)?,
            created_at_utc: row.get(9)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(UserNotesError::from)
}

// --- mystery notebook (T73) ---

/// Một câu hỏi bí ẩn người chơi đang theo đuổi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MysteryQuestion {
    /// Định danh câu hỏi.
    pub question_id: String,
    /// Save sở hữu câu hỏi.
    pub save_id: String,
    /// Nội dung câu hỏi.
    pub question: String,
    /// Giả thuyết hiện tại của người chơi.
    pub hypothesis: Option<String>,
    /// `open` hoặc `closed`.
    pub status: String,
    /// Thời điểm tạo (UTC).
    pub created_at_utc: String,
    /// Thời điểm cập nhật gần nhất (UTC).
    pub updated_at_utc: String,
}

/// Một manh mối gắn với câu hỏi bí ẩn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MysteryClue {
    /// Định danh manh mối.
    pub clue_id: String,
    /// Câu hỏi mà manh mối thuộc về.
    pub question_id: String,
    /// Save sở hữu manh mối.
    pub save_id: String,
    /// Nội dung manh mối.
    pub clue_text: String,
    /// Turn nguồn (nếu có).
    pub source_turn_id: Option<String>,
    /// Message nguồn (nếu có).
    pub source_message_id: Option<String>,
    /// Thứ tự khối nguồn (nếu có).
    pub source_block_ordinal: Option<i64>,
    /// Claim nguồn (nếu có).
    pub claim_id: Option<String>,
    /// Fact nguồn (nếu có).
    pub fact_id: Option<String>,
    /// Event nguồn (nếu có).
    pub event_id: Option<String>,
    /// Thời điểm tạo (UTC).
    pub created_at_utc: String,
}

/// Tạo câu hỏi bí ẩn mới ở trạng thái `open`.
pub fn insert_mystery_question(
    conn: &Connection,
    save_id: &str,
    question: &str,
    hypothesis: Option<&str>,
    now_utc: &str,
) -> Result<MysteryQuestion, UserNotesError> {
    require_non_empty("save_id", save_id)?;
    require_non_empty("question", question)?;
    require_non_empty("now_utc", now_utc)?;
    let question_id = uuid::Uuid::new_v4().to_string();
    let hypothesis = hypothesis.map(str::trim).filter(|v| !v.is_empty());
    conn.execute(
        "INSERT INTO mystery_questions
             (question_id, save_id, question, hypothesis, status, created_at_utc, updated_at_utc)
         VALUES (?1, ?2, ?3, ?4, 'open', ?5, ?5)",
        params![question_id, save_id, question.trim(), hypothesis, now_utc],
    )?;
    Ok(MysteryQuestion {
        question_id,
        save_id: save_id.to_string(),
        question: question.trim().to_string(),
        hypothesis: hypothesis.map(str::to_string),
        status: "open".to_string(),
        created_at_utc: now_utc.to_string(),
        updated_at_utc: now_utc.to_string(),
    })
}

/// Đổi trạng thái câu hỏi sang `open` hoặc `closed`.
pub fn set_mystery_question_status(
    conn: &Connection,
    question_id: &str,
    status: &str,
    now_utc: &str,
) -> Result<(), UserNotesError> {
    if !matches!(status, "open" | "closed") {
        return Err(UserNotesError::InvalidArgument(format!(
            "status không hỗ trợ: '{status}'"
        )));
    }
    require_non_empty("now_utc", now_utc)?;
    let affected = conn.execute(
        "UPDATE mystery_questions SET status = ?1, updated_at_utc = ?2 WHERE question_id = ?3",
        params![status, now_utc, question_id],
    )?;
    if affected == 0 {
        return Err(UserNotesError::NotFound(format!(
            "mystery question '{question_id}'"
        )));
    }
    Ok(())
}

/// Liệt kê câu hỏi bí ẩn của một save, mới nhất trước.
pub fn list_mystery_questions(
    conn: &Connection,
    save_id: &str,
) -> Result<Vec<MysteryQuestion>, UserNotesError> {
    require_non_empty("save_id", save_id)?;
    let mut stmt = conn.prepare(
        "SELECT question_id, save_id, question, hypothesis, status, created_at_utc, updated_at_utc
         FROM mystery_questions
         WHERE save_id = ?1 ORDER BY created_at_utc DESC, question_id DESC",
    )?;
    let rows = stmt.query_map(params![save_id], |row| {
        Ok(MysteryQuestion {
            question_id: row.get(0)?,
            save_id: row.get(1)?,
            question: row.get(2)?,
            hypothesis: row.get(3)?,
            status: row.get(4)?,
            created_at_utc: row.get(5)?,
            updated_at_utc: row.get(6)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(UserNotesError::from)
}

/// Thêm manh mối cho một câu hỏi; `question_id` phải tồn tại.
pub fn insert_mystery_clue(conn: &Connection, clue: &MysteryClue) -> Result<(), UserNotesError> {
    require_non_empty("clue_id", &clue.clue_id)?;
    require_non_empty("question_id", &clue.question_id)?;
    require_non_empty("save_id", &clue.save_id)?;
    require_non_empty("clue_text", &clue.clue_text)?;
    require_non_empty("created_at_utc", &clue.created_at_utc)?;
    conn.execute(
        "INSERT INTO mystery_clues
             (clue_id, question_id, save_id, clue_text, source_turn_id, source_message_id,
              source_block_ordinal, claim_id, fact_id, event_id, created_at_utc)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            clue.clue_id,
            clue.question_id,
            clue.save_id,
            clue.clue_text.trim(),
            clue.source_turn_id,
            clue.source_message_id,
            clue.source_block_ordinal,
            clue.claim_id,
            clue.fact_id,
            clue.event_id,
            clue.created_at_utc
        ],
    )?;
    Ok(())
}

/// Liệt kê manh mối của một câu hỏi theo thứ tự thời gian.
pub fn list_mystery_clues(
    conn: &Connection,
    question_id: &str,
) -> Result<Vec<MysteryClue>, UserNotesError> {
    require_non_empty("question_id", question_id)?;
    let mut stmt = conn.prepare(
        "SELECT clue_id, question_id, save_id, clue_text, source_turn_id, source_message_id,
                source_block_ordinal, claim_id, fact_id, event_id, created_at_utc
         FROM mystery_clues
         WHERE question_id = ?1 ORDER BY created_at_utc ASC, clue_id ASC",
    )?;
    let rows = stmt.query_map(params![question_id], |row| {
        Ok(MysteryClue {
            clue_id: row.get(0)?,
            question_id: row.get(1)?,
            save_id: row.get(2)?,
            clue_text: row.get(3)?,
            source_turn_id: row.get(4)?,
            source_message_id: row.get(5)?,
            source_block_ordinal: row.get(6)?,
            claim_id: row.get(7)?,
            fact_id: row.get(8)?,
            event_id: row.get(9)?,
            created_at_utc: row.get(10)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(UserNotesError::from)
}

// --- ZIP integration (T71) ---

fn resolve_dest_file(dest: &Path) -> PathBuf {
    if dest.is_dir() {
        return dest.join(USER_NOTES_DB_FILE);
    }
    let looks_like_db = dest
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sqlite") || ext.eq_ignore_ascii_case("db"));
    if looks_like_db {
        dest.to_path_buf()
    } else {
        dest.join(USER_NOTES_DB_FILE)
    }
}

/// Sao chép sidecar sang `dest` và remap `save_id` của mọi bảng sang `new_save_id`.
///
/// `dest` được hiểu là tệp DB nếu đã là thư mục hoặc có đuôi `.sqlite`/`.db`; ngược lại
/// được hiểu là thư mục đích và sidecar sẽ nằm tại `dest/user_notes.sqlite`.
pub fn clone_user_notes_with_new_save_id(
    src: &Path,
    dest: &Path,
    new_save_id: &str,
) -> Result<(), UserNotesError> {
    require_non_empty("new_save_id", new_save_id)?;
    if !src.exists() {
        return Err(UserNotesError::NotFound(format!(
            "user notes source '{}'",
            src.display()
        )));
    }
    let dest_file = resolve_dest_file(dest);
    if let Some(parent) = dest_file.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    for suffix in ["", "-wal", "-shm"] {
        let mut candidate = dest_file.clone().into_os_string();
        candidate.push(suffix);
        let candidate = PathBuf::from(candidate);
        if candidate.exists() {
            fs::remove_file(candidate)?;
        }
    }

    // Mở nguồn đọc-ghi: Backup API vẫn cho bản sao nhất quán (gồm cả WAL đã commit)
    // và tránh lỗi khi tệp -wal/-shm chưa được checkpoint.
    let src_conn = open_user_notes_connection(src)?;
    {
        let mut dst_conn = Connection::open(&dest_file)?;
        let backup = Backup::new(&src_conn, &mut dst_conn)?;
        backup.run_to_completion(256, Duration::from_millis(0), None)?;
    }

    let mut dst_conn = open_user_notes_connection(&dest_file)?;
    let tx = dst_conn.transaction()?;
    for sql in [
        "UPDATE recap_view_state SET save_id = ?1",
        "UPDATE player_bookmarks SET save_id = ?1",
        "UPDATE ai_misread_reports SET save_id = ?1",
        "UPDATE mystery_questions SET save_id = ?1",
        "UPDATE mystery_clues SET save_id = ?1",
    ] {
        tx.execute(sql, params![new_save_id])?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn mem() -> Connection {
        open_in_memory_user_notes_connection().expect("open in-memory sidecar")
    }

    fn sample_report(id: &str, kind: &str) -> MisreadReport {
        MisreadReport {
            report_id: id.to_string(),
            save_id: "save-1".to_string(),
            turn_id: "turn-1".to_string(),
            request_id: "req-1".to_string(),
            revision: 7,
            message_id: "msg-1".to_string(),
            block_ordinal: 2,
            issue_kind: kind.to_string(),
            user_note: Some("lệch kết quả".to_string()),
            created_at_utc: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn schema_creation_is_idempotent() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join(USER_NOTES_DB_FILE);
        let conn = open_user_notes_connection(&path).expect("first open");
        ensure_schema(&conn).expect("second ensure");
        drop(conn);
        let conn = open_user_notes_connection(&path).expect("third open");
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'player_bookmarks'",
                [],
                |r| r.get(0),
            )
            .expect("count tables");
        assert_eq!(count, 1);
    }

    #[test]
    fn schema_version_matches_constant() {
        let conn = mem();
        assert_eq!(
            user_notes_schema_version(&conn).expect("version"),
            USER_NOTES_SCHEMA_VERSION
        );
    }

    #[test]
    fn recap_open_and_dismiss_round_trip() {
        let conn = mem();
        assert_eq!(
            read_recap_view_state(&conn, "save-1").expect("read empty"),
            None
        );

        record_recap_opened(&conn, "save-1", "2026-01-01T00:00:00Z").expect("opened");
        let state = read_recap_view_state(&conn, "save-1")
            .expect("read")
            .expect("present");
        assert_eq!(state.save_id, "save-1");
        assert_eq!(
            state.last_opened_wallclock_utc.as_deref(),
            Some("2026-01-01T00:00:00Z")
        );
        assert_eq!(state.last_dismissed_recap_revision, None);

        record_recap_dismissed(&conn, "save-1", 42, "2026-01-02T00:00:00Z").expect("dismissed");
        let state = read_recap_view_state(&conn, "save-1")
            .expect("read")
            .expect("present");
        assert_eq!(state.last_dismissed_recap_revision, Some(42));
        assert_eq!(
            state.last_opened_wallclock_utc.as_deref(),
            Some("2026-01-01T00:00:00Z")
        );
    }

    #[test]
    fn recap_state_missing_for_unknown_save() {
        let conn = mem();
        record_recap_opened(&conn, "save-1", "2026-01-01T00:00:00Z").expect("opened");
        assert_eq!(
            read_recap_view_state(&conn, "save-other").expect("read"),
            None
        );
    }

    #[test]
    fn bookmark_insert_list_and_get() {
        let conn = mem();
        let anchor = BookmarkAnchor::for_block("turn-1", "msg-1", 3, 5);
        let created = insert_bookmark(
            &conn,
            "save-1",
            &anchor,
            "Khoảnh khắc",
            Some("rất hay"),
            "2026-01-01T00:00:00Z",
        )
        .expect("insert");
        assert_eq!(created.anchor, anchor);
        assert_eq!(created.note.as_deref(), Some("rất hay"));

        let fetched = get_bookmark(&conn, &created.bookmark_id).expect("get");
        assert_eq!(fetched, created);

        let listed = list_bookmarks(&conn, "save-1").expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].bookmark_id, created.bookmark_id);
        assert!(
            list_bookmarks(&conn, "save-other")
                .expect("list")
                .is_empty()
        );
    }

    #[test]
    fn bookmark_update_changes_title_and_note() {
        let conn = mem();
        let created = insert_bookmark(
            &conn,
            "save-1",
            &BookmarkAnchor::for_event("evt-1"),
            "Cũ",
            Some("ghi chú cũ"),
            "2026-01-01T00:00:00Z",
        )
        .expect("insert");

        let updated = update_bookmark(
            &conn,
            &created.bookmark_id,
            Some("Mới"),
            Some(""),
            "2026-01-02T00:00:00Z",
        )
        .expect("update");
        assert_eq!(updated.title, "Mới");
        assert_eq!(updated.note, None);
        assert_eq!(updated.updated_at_utc, "2026-01-02T00:00:00Z");
        assert_eq!(updated.created_at_utc, "2026-01-01T00:00:00Z");

        let kept = update_bookmark(
            &conn,
            &created.bookmark_id,
            None,
            None,
            "2026-01-03T00:00:00Z",
        )
        .expect("update no-op");
        assert_eq!(kept.title, "Mới");
    }

    #[test]
    fn bookmark_delete_removes_row() {
        let conn = mem();
        let created = insert_bookmark(
            &conn,
            "save-1",
            &BookmarkAnchor::for_entity("npc-1"),
            "Nhân vật",
            None,
            "2026-01-01T00:00:00Z",
        )
        .expect("insert");
        delete_bookmark(&conn, &created.bookmark_id).expect("delete");
        assert!(matches!(
            get_bookmark(&conn, &created.bookmark_id),
            Err(UserNotesError::NotFound(_))
        ));
        assert!(matches!(
            delete_bookmark(&conn, &created.bookmark_id),
            Err(UserNotesError::NotFound(_))
        ));
    }

    #[test]
    fn anchor_validate_rejects_empty() {
        let anchor = BookmarkAnchor::default();
        assert!(matches!(
            anchor.validate(),
            Err(UserNotesError::InvalidAnchor(_))
        ));
        let partial = BookmarkAnchor {
            turn_id: Some("turn-1".to_string()),
            ..BookmarkAnchor::default()
        };
        assert!(matches!(
            partial.validate(),
            Err(UserNotesError::InvalidAnchor(_))
        ));
        assert!(matches!(
            insert_bookmark(
                &mem(),
                "save-1",
                &BookmarkAnchor::default(),
                "x",
                None,
                "2026-01-01T00:00:00Z"
            ),
            Err(UserNotesError::InvalidAnchor(_))
        ));
    }

    #[test]
    fn anchor_validate_accepts_three_key_shapes() {
        assert!(
            BookmarkAnchor::for_block("turn-1", "msg-1", 0, 1)
                .validate()
                .is_ok()
        );
        assert!(BookmarkAnchor::for_event("evt-1").validate().is_ok());
        assert!(BookmarkAnchor::for_entity("npc-1").validate().is_ok());
        assert!(
            BookmarkAnchor {
                event_id: Some("   ".to_string()),
                ..BookmarkAnchor::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn stable_key_is_stable_and_distinct() {
        let block = BookmarkAnchor::for_block("turn-1", "msg-1", 2, 9);
        assert_eq!(block.stable_key(), block.clone().stable_key());
        assert_ne!(
            block.stable_key(),
            BookmarkAnchor::for_event("evt-1").stable_key()
        );
        assert_ne!(
            BookmarkAnchor::for_event("evt-1").stable_key(),
            BookmarkAnchor::for_event("evt-2").stable_key()
        );
        assert!(BookmarkAnchor::default().stable_key().is_empty());
    }

    #[test]
    fn misread_report_insert_and_list() {
        let conn = mem();
        insert_misread_report(&conn, &sample_report("rep-1", "forgot_fact")).expect("insert");
        let listed = list_misread_reports(&conn, "save-1").expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].report_id, "rep-1");
        assert_eq!(listed[0].issue_kind, "forgot_fact");
        assert_eq!(listed[0].revision, 7);
        assert!(
            list_misread_reports(&conn, "save-other")
                .expect("list")
                .is_empty()
        );
    }

    #[test]
    fn misread_accepts_every_issue_kind() {
        let conn = mem();
        for (index, kind) in MISREAD_ISSUE_KINDS.iter().enumerate() {
            let mut report = sample_report(&format!("rep-{index}"), kind);
            report.created_at_utc = format!("2026-01-0{}T00:00:00Z", index + 1);
            insert_misread_report(&conn, &report).expect("insert kind");
        }
        assert_eq!(
            list_misread_reports(&conn, "save-1").expect("list").len(),
            MISREAD_ISSUE_KINDS.len()
        );
        let bad = sample_report("rep-bad", "not_a_kind");
        assert!(matches!(
            insert_misread_report(&conn, &bad),
            Err(UserNotesError::InvalidArgument(_))
        ));
    }

    #[test]
    fn mystery_question_insert_close_and_list() {
        let conn = mem();
        let question = insert_mystery_question(
            &conn,
            "save-1",
            "Ai đã lấy thanh kiếm?",
            Some("người hầu"),
            "2026-01-01T00:00:00Z",
        )
        .expect("insert");
        assert_eq!(question.status, "open");
        assert_eq!(question.hypothesis.as_deref(), Some("người hầu"));

        set_mystery_question_status(
            &conn,
            &question.question_id,
            "closed",
            "2026-01-02T00:00:00Z",
        )
        .expect("close");
        let listed = list_mystery_questions(&conn, "save-1").expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].status, "closed");
        assert_eq!(listed[0].updated_at_utc, "2026-01-02T00:00:00Z");
        assert!(
            list_mystery_questions(&conn, "save-other")
                .expect("list")
                .is_empty()
        );
    }

    #[test]
    fn mystery_question_rejects_blank_and_bad_status() {
        let conn = mem();
        assert!(matches!(
            insert_mystery_question(&conn, "save-1", "   ", None, "2026-01-01T00:00:00Z"),
            Err(UserNotesError::InvalidArgument(_))
        ));
        let question = insert_mystery_question(
            &conn,
            "save-1",
            "Câu hỏi hợp lệ?",
            None,
            "2026-01-01T00:00:00Z",
        )
        .expect("insert");
        assert!(matches!(
            set_mystery_question_status(
                &conn,
                &question.question_id,
                "unknown",
                "2026-01-02T00:00:00Z"
            ),
            Err(UserNotesError::InvalidArgument(_))
        ));
        assert!(matches!(
            set_mystery_question_status(&conn, "missing", "closed", "2026-01-02T00:00:00Z"),
            Err(UserNotesError::NotFound(_))
        ));
    }

    fn sample_clue(clue_id: &str, question_id: &str) -> MysteryClue {
        MysteryClue {
            clue_id: clue_id.to_string(),
            question_id: question_id.to_string(),
            save_id: "save-1".to_string(),
            clue_text: "Dấu chân trên tuyết".to_string(),
            source_turn_id: Some("turn-1".to_string()),
            source_message_id: Some("msg-1".to_string()),
            source_block_ordinal: Some(1),
            claim_id: Some("claim-1".to_string()),
            fact_id: Some("fact-1".to_string()),
            event_id: Some("evt-1".to_string()),
            created_at_utc: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn mystery_clue_insert_and_list() {
        let conn = mem();
        let question = insert_mystery_question(
            &conn,
            "save-1",
            "Ai đã ở đây?",
            None,
            "2026-01-01T00:00:00Z",
        )
        .expect("insert question");
        insert_mystery_clue(&conn, &sample_clue("clue-1", &question.question_id))
            .expect("insert clue");
        let clues = list_mystery_clues(&conn, &question.question_id).expect("list");
        assert_eq!(clues.len(), 1);
        assert_eq!(clues[0].clue_text, "Dấu chân trên tuyết");
        assert_eq!(clues[0].event_id.as_deref(), Some("evt-1"));
    }

    #[test]
    fn mystery_clues_cascade_delete_with_question() {
        let conn = mem();
        let question = insert_mystery_question(
            &conn,
            "save-1",
            "Ai đã ở đây?",
            None,
            "2026-01-01T00:00:00Z",
        )
        .expect("insert question");
        insert_mystery_clue(&conn, &sample_clue("clue-1", &question.question_id))
            .expect("insert clue");
        conn.execute(
            "DELETE FROM mystery_questions WHERE question_id = ?1",
            params![question.question_id],
        )
        .expect("delete question");
        assert!(
            list_mystery_clues(&conn, &question.question_id)
                .expect("list")
                .is_empty()
        );
    }

    #[test]
    fn clue_requires_existing_question() {
        let conn = mem();
        assert!(matches!(
            insert_mystery_clue(&conn, &sample_clue("clue-1", "missing-question")),
            Err(UserNotesError::Sqlite(_))
        ));
    }

    #[test]
    fn clone_remaps_save_id_in_all_tables() {
        let dir = tempdir().expect("tempdir");
        let src_dir = dir.path().join("save-src");
        {
            let conn = open_user_notes_for_save(&src_dir).expect("open src");
            record_recap_opened(&conn, "save-1", "2026-01-01T00:00:00Z").expect("recap");
            insert_bookmark(
                &conn,
                "save-1",
                &BookmarkAnchor::for_event("evt-1"),
                "Mốc",
                None,
                "2026-01-01T00:00:00Z",
            )
            .expect("bookmark");
            insert_misread_report(&conn, &sample_report("rep-1", "intent_misread"))
                .expect("report");
            let question =
                insert_mystery_question(&conn, "save-1", "Vì sao?", None, "2026-01-01T00:00:00Z")
                    .expect("question");
            insert_mystery_clue(&conn, &sample_clue("clue-1", &question.question_id))
                .expect("clue");
        }

        let dest_dir = dir.path().join("save-clone");
        clone_user_notes_with_new_save_id(&src_dir.join(USER_NOTES_DB_FILE), &dest_dir, "save-2")
            .expect("clone");

        let cloned = open_user_notes_for_save(&dest_dir).expect("open clone");
        assert_eq!(
            read_recap_view_state(&cloned, "save-2")
                .expect("recap")
                .expect("present")
                .save_id,
            "save-2"
        );
        let bookmarks = list_bookmarks(&cloned, "save-2").expect("bookmarks");
        assert_eq!(bookmarks.len(), 1);
        assert_eq!(bookmarks[0].save_id, "save-2");
        let reports = list_misread_reports(&cloned, "save-2").expect("reports");
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].save_id, "save-2");
        let questions = list_mystery_questions(&cloned, "save-2").expect("questions");
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].save_id, "save-2");
        let clues = list_mystery_clues(&cloned, &questions[0].question_id).expect("clues");
        assert_eq!(clues.len(), 1);
        assert_eq!(clues[0].save_id, "save-2");

        assert!(list_bookmarks(&cloned, "save-1").expect("old").is_empty());
        assert!(
            read_recap_view_state(&cloned, "save-1")
                .expect("old recap")
                .is_none()
        );
    }

    #[test]
    fn clone_rejects_missing_source() {
        let dir = tempdir().expect("tempdir");
        let src = dir.path().join("nope.sqlite");
        assert!(matches!(
            clone_user_notes_with_new_save_id(&src, &dir.path().join("dest"), "save-2"),
            Err(UserNotesError::NotFound(_))
        ));
    }
}
