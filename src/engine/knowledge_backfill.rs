//! Bổ sung chỉ mục RAG cho các bản lưu tạo **trước** khi tính năng truy hồi được bật.
//!
//! Tính năng S3 mới bắt đầu ghi `documents_fts`/`events_fts` từ lúc commit. Bản lưu cũ
//! đã có `documents` và `events` nhưng ba bảng FTS rỗng, nên nếu không backfill thì
//! người chơi cũ mở lại truyện sẽ thấy model "quên" toàn bộ quá khứ. Hàm ở đây chỉ
//! chạy một lần cho mỗi bản lưu (khi FTS rỗng) và hoàn toàn idempotent nhờ
//! `index_document`/`index_event` tự xóa dòng cũ trước khi chèn.
//!
//! Chạy **ngoài** transaction commit là an toàn: đây là dữ liệu suy ra (derived) — mất
//! giữa đường thì lần mở bản lưu sau sẽ làm lại từ đầu.

use rusqlite::Connection;

use crate::engine::knowledge::{flatten_payload_text, index_document, index_event};

/// Kết quả backfill, dùng cho log và test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BackfillReport {
    pub documents: usize,
    pub events: usize,
}

impl BackfillReport {
    pub fn is_empty(&self) -> bool {
        self.documents == 0 && self.events == 0
    }
}

/// Đánh chỉ mục lại toàn bộ `documents` + `events` **khi** chỉ mục đang rỗng.
///
/// Trả `Ok(None)` khi đã có chỉ mục (không đụng vào gì), `Ok(Some(report))` khi vừa
/// backfill xong. Lỗi được trả về cho tầng gọi quyết định: tầng gọi chỉ `warn` vì thiếu
/// RAG không được chặn người chơi mở truyện.
pub fn backfill_if_empty(conn: &Connection) -> Result<Option<BackfillReport>, rusqlite::Error> {
    let indexed_events: i64 =
        conn.query_row("SELECT COUNT(*) FROM events_fts;", [], |r| r.get(0))?;
    let indexed_documents: i64 =
        conn.query_row("SELECT COUNT(*) FROM documents_fts;", [], |r| r.get(0))?;
    if indexed_events > 0 || indexed_documents > 0 {
        return Ok(None);
    }

    let tx = conn.unchecked_transaction()?;
    let mut report = BackfillReport::default();

    // `documents.title` luôn bằng `documents.path` (xem `bootstrap`), nên dùng `path`
    // làm tiêu đề cho khớp với cách ghi chỉ mục lúc tạo thế giới.
    {
        let mut stmt =
            tx.prepare("SELECT document_id, path, content FROM documents ORDER BY path;")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (document_id, path, content) = row?;
            // Revision 1: bản lưu cũ không lưu lại revision gốc của tài liệu thế giới,
            // và tài liệu nền không đổi sau khi tạo thế giới.
            index_document(&tx, &document_id, 1, &path, &content)
                .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
            report.documents += 1;
        }
    }

    {
        let mut stmt = tx.prepare(
            "SELECT event_id, event_type, payload_json FROM events ORDER BY turn_id, ordinal;",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (event_id, event_type, payload) = row?;
            let text = flatten_payload_text(&payload);
            index_event(&tx, &event_id, 1, &event_type, &text)
                .map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
            report.events += 1;
        }
    }

    tx.commit()?;
    Ok(Some(report))
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::storage::connection::open_in_memory_connection;
    use crate::storage::migrations::run_migrations;

    fn seeded() -> Connection {
        let mut conn = open_in_memory_connection().expect("conn");
        run_migrations(&mut conn).expect("migrations");
        conn.execute(
            "INSERT INTO save_meta (save_id, schema_version, revision, turn_counter, created_at, \
             updated_at, lineage_root_id, branch_kind) \
             VALUES ('save_bf', 20, 1, 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', \
             'save_bf', 'root');",
            [],
        )
        .expect("save_meta");
        conn.execute(
            "INSERT INTO world_settings (setting_key, setting_value) VALUES ('game_time_ms', '0');",
            [],
        )
        .expect("world_settings");
        conn
    }

    #[test]
    fn backfill_is_noop_when_index_exists() {
        let conn = seeded();
        index_document(&conn, "doc_1", 1, "world/rag/a.md", "Thanh Phong Trấn").expect("index");
        let report = backfill_if_empty(&conn).expect("backfill");
        assert_eq!(report, None);
    }

    #[test]
    fn backfill_indexes_existing_documents_and_events() {
        let conn = seeded();
        conn.execute(
            "INSERT INTO documents (document_id, path, title, content, sha256) \
             VALUES ('doc_1', 'world/rag/thi_tran.md', 'world/rag/thi_tran.md', \
             'Thanh Phong Trấn là một thị trấn nhỏ.', 'sha');",
            [],
        )
        .expect("document");
        conn.execute(
            "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind, \
             expected_base_revision, status, created_at) \
             VALUES ('req_1', 'save_bf', X'00', 'gameplay', 1, 'committed', \
             '2026-01-01T00:00:00Z');",
            [],
        )
        .expect("request");
        conn.execute(
            "INSERT INTO turn_commits (turn_id, revision_before, revision_after, request_id, \
             committed_at, canonical_receipt_json, canonical_patch_json) \
             VALUES (1, 1, 2, 'req_1', '2026-01-01T00:00:00Z', '{}', '{}');",
            [],
        )
        .expect("turn_commit");
        conn.execute(
            "INSERT INTO events (event_id, turn_id, ordinal, event_type, payload_json, created_at) \
             VALUES ('evt_1', 1, 0, 'character_moved', \
             '{\"MoveCharacter\":{\"actor\":\"player_1\",\"to_location\":\"loc_cho\",\"duration_ms\":1000}}', \
             '2026-01-01T00:00:00Z');",
            [],
        )
        .expect("event");

        let report = backfill_if_empty(&conn).expect("backfill").expect("some");
        assert_eq!(report.documents, 1);
        assert_eq!(report.events, 1);

        let dup = backfill_if_empty(&conn).expect("backfill again");
        assert_eq!(dup, None, "đã có chỉ mục thì không backfill lại");
    }

    #[test]
    fn flatten_payload_text_exposes_scalars_only() {
        let text = flatten_payload_text(
            "{\"MoveCharacter\":{\"actor\":\"player_1\",\"to_location\":\"loc_cho\"}}",
        );
        assert!(text.contains("player_1"));
        assert!(text.contains("loc_cho"));
        assert!(
            !text.contains("MoveCharacter"),
            "khóa kỹ thuật không vào chỉ mục"
        );
        assert!(!text.contains('"'));
    }

    #[test]
    fn flatten_payload_text_keeps_non_json_payload() {
        assert_eq!(flatten_payload_text("plain text"), "plain text");
    }
}
