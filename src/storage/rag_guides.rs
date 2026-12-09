//! Guide runtime (T57) — nguồn sống của README/AGENT runtime trong save.
//!
//! `guide_resources` là **authority duy nhất**; export Markdown chỉ là ảnh dẫn xuất
//! (`.plan/12`: "Guide summary stale hoặc coi AGENT runtime như quyền OS" là rủi ro cao).
//! Vì vậy:
//!
//! * [`upsert_guide`] **tự tính lại** `sha256` từ `body` (bỏ qua hash do caller truyền) và
//!   đẩy `source_revision` lên `max(existing + 1, given)`. Prompt luôn nạp bản mới nhất,
//!   không phụ thuộc một tệp export đã stale.
//! * [`export_guide_markdown`] in kèm `summary` và `source_revision` để phát hiện export cũ.
//! * [`dedup_guides_for_prompt`] loại guide trùng nội dung (cùng hash body), giữ bản
//!   `source_revision` cao nhất.
//!
//! **Guide không bao giờ là nguồn quyền OS.** Mọi hàm ở đây làm việc trên struct
//! [`GuideResource`] đã được nạp từ SQLite: module này **không** mở tệp, không `std::fs`,
//! không `canonicalize`, không suy ra quyền đọc/ghi đĩa từ `path`. `path` chỉ là khóa
//! định danh văn bản trong DB, y như `document_id`. Một guide nói "được phép xóa save"
//! vẫn không cấp bất kỳ quyền hệ điều hành nào.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, params};
use thiserror::Error;

use crate::storage::recovery::sha256_hex;

/// Phiên bản policy của guide runtime; đổi khi cách nạp/ghép guide vào prompt đổi.
pub const GUIDE_POLICY_VERSION: &str = "guide_policy_v1";

const GUIDE_COLUMNS: &str =
    "guide_id, path, title, summary, body, source_revision, sha256, updated_at";

/// Lỗi khi đọc/ghi guide runtime.
#[derive(Debug, Error)]
pub enum RagGuideError {
    #[error("Lỗi SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Guide id không được rỗng")]
    EmptyGuideId,

    #[error("Guide path không được rỗng")]
    EmptyPath,

    #[error("Guide body không được rỗng")]
    EmptyBody,
}

/// Một guide nguyên tử (README/AGENT/scene note) đã nạp từ `guide_resources`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuideResource {
    pub guide_id: String,
    /// Khóa định danh văn bản trong DB — **không** phải đường dẫn trên đĩa.
    pub path: String,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub source_revision: i64,
    /// SHA-256 (hex) của `body`, luôn do [`upsert_guide`] tính lại.
    pub sha256: String,
    pub updated_at: String,
}

impl GuideResource {
    /// Tạo guide chưa có hash; [`upsert_guide`] sẽ tính hash thật khi ghi.
    pub fn new(
        guide_id: impl Into<String>,
        path: impl Into<String>,
        title: impl Into<String>,
        summary: impl Into<String>,
        body: impl Into<String>,
        source_revision: i64,
        updated_at: impl Into<String>,
    ) -> Self {
        Self {
            guide_id: guide_id.into(),
            path: path.into(),
            title: title.into(),
            summary: summary.into(),
            body: body.into(),
            source_revision,
            sha256: String::new(),
            updated_at: updated_at.into(),
        }
    }

    /// Hash nội dung thân guide, dùng cho dedup.
    fn body_hash(&self) -> String {
        sha256_hex(&self.body)
    }
}

/// Tìm bản ghi đang chiếm `path` hoặc `guide_id` để biết revision hiện tại.
fn find_existing(
    conn: &Connection,
    guide: &GuideResource,
) -> Result<Option<(String, i64)>, RagGuideError> {
    Ok(conn
        .query_row(
            "SELECT guide_id, source_revision
             FROM guide_resources
             WHERE path = ?1 OR guide_id = ?2
             ORDER BY (path = ?1) DESC, source_revision DESC
             LIMIT 1;",
            params![guide.path, guide.guide_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?)
}

/// Ghi một guide: tính lại `sha256` từ `body` và bump `source_revision`.
///
/// `source_revision` lưu vào DB luôn là `max(existing + 1, guide.source_revision)`, nên
/// một lần ghi không thể làm revision lùi — export/prompt cũ không thể "thắng" bản mới.
pub fn upsert_guide(conn: &Connection, guide: &GuideResource) -> Result<(), RagGuideError> {
    if guide.guide_id.trim().is_empty() {
        return Err(RagGuideError::EmptyGuideId);
    }
    if guide.path.trim().is_empty() {
        return Err(RagGuideError::EmptyPath);
    }
    if guide.body.trim().is_empty() {
        return Err(RagGuideError::EmptyBody);
    }

    let sha256 = guide.body_hash();
    let (target_id, previous_revision) = match find_existing(conn, guide)? {
        Some((id, revision)) => (id, revision),
        None => (guide.guide_id.clone(), 0),
    };
    let next_revision = (previous_revision + 1).max(guide.source_revision.max(1));

    conn.execute(
        "INSERT INTO guide_resources
            (guide_id, path, title, summary, body, source_revision, sha256, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(guide_id) DO UPDATE SET
            path = excluded.path,
            title = excluded.title,
            summary = excluded.summary,
            body = excluded.body,
            source_revision = excluded.source_revision,
            sha256 = excluded.sha256,
            updated_at = excluded.updated_at;",
        params![
            target_id,
            guide.path,
            guide.title,
            guide.summary,
            guide.body,
            next_revision,
            sha256,
            guide.updated_at,
        ],
    )?;
    Ok(())
}

fn row_to_guide(row: &rusqlite::Row<'_>) -> rusqlite::Result<GuideResource> {
    Ok(GuideResource {
        guide_id: row.get(0)?,
        path: row.get(1)?,
        title: row.get(2)?,
        summary: row.get(3)?,
        body: row.get(4)?,
        source_revision: row.get(5)?,
        sha256: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

/// Nạp guide theo `path` (khóa logic trong DB). Trả `None` nếu chưa có.
pub fn load_guide(conn: &Connection, path: &str) -> Result<Option<GuideResource>, RagGuideError> {
    let sql = format!("SELECT {GUIDE_COLUMNS} FROM guide_resources WHERE path = ?1;");
    Ok(conn
        .query_row(&sql, params![path], row_to_guide)
        .optional()?)
}

/// Liệt kê toàn bộ guide, thứ tự xác định theo `guide_id`.
pub fn list_guides(conn: &Connection) -> Result<Vec<GuideResource>, RagGuideError> {
    let sql = format!("SELECT {GUIDE_COLUMNS} FROM guide_resources ORDER BY guide_id ASC;");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], row_to_guide)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Export Markdown dẫn xuất của một guide.
///
/// Luôn chứa `summary` và `source_revision`: ai đọc bản export so được với DB để biết
/// mình đang cầm bản cũ hay mới. Hàm thuần (không I/O) — nhận struct đã nạp sẵn.
pub fn export_guide_markdown(guide: &GuideResource) -> String {
    format!(
        "# {}\n\n> {}\n\n<!-- {policy} source_revision: {revision} sha256: {sha256} -->\n\n{}\n",
        guide.title,
        guide.summary.trim(),
        guide.body,
        policy = GUIDE_POLICY_VERSION,
        revision = guide.source_revision,
        sha256 = guide.body_hash(),
    )
}

/// Loại guide trùng nội dung trước khi ghép vào prompt.
///
/// Khóa dedup là hash **thân** guide (tính lại từ `body`, không tin `sha256` của caller),
/// giữ bản `source_revision` cao nhất; hòa revision thì giữ `guide_id` nhỏ hơn để tất
/// định. Kết quả sắp theo `guide_id` nên prompt ổn định giữa các lần chạy.
pub fn dedup_guides_for_prompt(guides: &[GuideResource]) -> Vec<GuideResource> {
    let mut by_hash: BTreeMap<String, GuideResource> = BTreeMap::new();
    for guide in guides {
        let hash = guide.body_hash();
        let replace = match by_hash.get(&hash) {
            None => true,
            Some(current) => {
                guide.source_revision > current.source_revision
                    || (guide.source_revision == current.source_revision
                        && guide.guide_id < current.guide_id)
            }
        };
        if replace {
            by_hash.insert(hash, guide.clone());
        }
    }
    let mut kept: Vec<GuideResource> = by_hash.into_values().collect();
    kept.sort_by(|a, b| a.guide_id.cmp(&b.guide_id));
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::connection::open_in_memory_connection;
    use crate::storage::migrations::run_migrations;

    fn migrated() -> Connection {
        let mut conn = open_in_memory_connection().expect("in-memory conn");
        run_migrations(&mut conn).expect("migrations");
        conn
    }

    fn guide(path: &str, revision: i64, body: &str) -> GuideResource {
        GuideResource::new(
            format!("guide_{path}"),
            path,
            "Runtime README",
            "Tóm tắt runtime cơ bản.",
            body,
            revision,
            "2026-01-01T00:00:00Z",
        )
    }

    #[test]
    fn guides_upsert_recomputes_sha_and_bumps_revision() {
        let conn = migrated();
        let mut first = guide("world/rag/README.md", 5, "Body một.");
        first.sha256 = "hash-gia".to_string();
        upsert_guide(&conn, &first).expect("upsert 1");

        let stored = load_guide(&conn, "world/rag/README.md")
            .expect("load")
            .expect("phải có");
        assert_eq!(stored.source_revision, 5);
        assert_eq!(stored.sha256, sha256_hex("Body một."));

        // Ghi với revision thấp hơn phải bị bump, không được lùi.
        upsert_guide(&conn, &guide("world/rag/README.md", 2, "Body hai.")).expect("upsert 2");
        let stored = load_guide(&conn, "world/rag/README.md")
            .expect("load")
            .expect("phải có");
        assert_eq!(stored.source_revision, 6);
        assert_eq!(stored.sha256, sha256_hex("Body hai."));

        // Ghi với revision cao hơn thì tôn trọng giá trị caller.
        upsert_guide(&conn, &guide("world/rag/README.md", 40, "Body ba.")).expect("upsert 3");
        let stored = load_guide(&conn, "world/rag/README.md")
            .expect("load")
            .expect("phải có");
        assert_eq!(stored.source_revision, 40);
    }

    #[test]
    fn guides_dedup_keeps_newest_revision() {
        let mut old = guide("a.md", 1, "Nội dung trùng.");
        old.guide_id = "guide_a".to_string();
        let mut mid = guide("b.md", 3, "Nội dung trùng.");
        mid.guide_id = "guide_b".to_string();
        let mut new = guide("c.md", 9, "Nội dung trùng.");
        new.guide_id = "guide_c".to_string();

        let kept = dedup_guides_for_prompt(&[old, mid, new.clone()]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].guide_id, "guide_c");
        assert_eq!(kept[0].source_revision, 9);

        // Hòa revision → giữ guide_id nhỏ hơn, kết quả vẫn tất định.
        let mut twin = new.clone();
        twin.guide_id = "guide_0".to_string();
        let kept = dedup_guides_for_prompt(&[new, twin]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].guide_id, "guide_0");
    }

    #[test]
    fn guides_export_contains_summary_and_revision() {
        let conn = migrated();
        upsert_guide(&conn, &guide("AGENT.md", 7, "Thân guide.")).expect("upsert");
        let stored = load_guide(&conn, "AGENT.md").expect("load").expect("có");
        let md = export_guide_markdown(&stored);
        assert!(md.starts_with("# Runtime README\n"));
        assert!(md.contains("Tóm tắt runtime cơ bản."));
        assert!(md.contains("source_revision: 7"));
        assert!(md.contains("Thân guide."));
    }

    #[test]
    fn guides_are_not_os_permissions() {
        // `path` trỏ tới nơi không tồn tại: guide vẫn hoạt động bình thường vì không
        // hàm nào ở đây đọc đĩa. Nếu module này biến `path` thành quyền OS thì test đỏ.
        let ghost_path = "__khong_ton_tai__/README.md";
        let ghost = GuideResource::new(
            "guide_ghost",
            ghost_path,
            "Ghost",
            "Không có trên đĩa.",
            "Nội dung.",
            3,
            "2026-01-01T00:00:00Z",
        );
        let kept = dedup_guides_for_prompt(std::slice::from_ref(&ghost));
        assert_eq!(kept.len(), 1);
        let md = export_guide_markdown(&ghost);
        assert!(md.contains("Nội dung."));
        assert!(!std::path::Path::new(ghost_path).exists());
    }

    #[test]
    fn guides_list_and_load_round_trip() {
        let conn = migrated();
        assert!(list_guides(&conn).expect("list").is_empty());
        upsert_guide(&conn, &guide("scenes/current.md", 1, "Cảnh hiện tại.")).expect("a");
        upsert_guide(&conn, &guide("world/rag/AGENT.md", 1, "AGENT runtime.")).expect("b");

        let all = list_guides(&conn).expect("list");
        assert_eq!(all.len(), 2);
        assert!(all.windows(2).all(|w| w[0].guide_id <= w[1].guide_id));
        assert!(load_guide(&conn, "khong-co.md").expect("load").is_none());
        assert!(matches!(
            upsert_guide(&conn, &guide("empty.md", 1, "   ")),
            Err(RagGuideError::EmptyBody)
        ));
    }

    #[test]
    fn guides_policy_version_is_pinned() {
        assert_eq!(GUIDE_POLICY_VERSION, "guide_policy_v1");
    }

    #[test]
    fn guides_stale_export_is_detectable_after_body_change() {
        let conn = migrated();
        upsert_guide(&conn, &guide("AGENT.md", 1, "Bản cũ.")).expect("upsert 1");
        let old = load_guide(&conn, "AGENT.md").expect("load").expect("có");
        let old_md = export_guide_markdown(&old);

        upsert_guide(&conn, &guide("AGENT.md", 1, "Bản mới.")).expect("upsert 2");
        let new = load_guide(&conn, "AGENT.md").expect("load").expect("có");
        let new_md = export_guide_markdown(&new);

        assert_ne!(old_md, new_md);
        assert!(!old_md.contains("Bản mới."));
        assert!(new.source_revision > old.source_revision);
        assert!(new_md.contains(&format!("source_revision: {}", new.source_revision)));
    }
}
