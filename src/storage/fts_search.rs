//! Tìm kiếm transcript phân trang (T43).
//!
//! T43 yêu cầu "tìm cả lịch sử phân trang không phụ thuộc bảng FTS của T58", nên module
//! này **không** dựa vào `transcript_fts`: nó quét thẳng `narrative_blocks` và
//! `messages` đã có từ migration `0001`, chia trang bằng `LIMIT/OFFSET` trên khóa
//! `(turn_id, ordinal)` ổn định. Khi T58 dựng xong chỉ mục FTS, tầng gọi có thể thay
//! phần thân `search_transcript` mà không đổi hợp đồng dữ liệu trả về.
//!
//! `LIKE` được dùng thay vì `MATCH` vì SQLite chỉ biên dịch FTS khi có
//! `-DSQLITE_ENABLE_FTS5` và vì truy vấn của người chơi là chuỗi văn học ngắn, không
//! phải cú pháp tìm kiếm. Mẫu `LIKE` được escape để `%`/`_` do người dùng gõ là ký tự
//! thường, không phải ký tự đại diện. Transcript là **read-only**: mọi hàm ở đây chỉ
//! đọc, không ghi, đúng nghiệm thu "transcript/log read-only, undo không đảo world".

use rusqlite::{Connection, params};

use crate::domain::outcome::ReaderVisibility;

/// Số kết quả mặc định cho một trang tìm kiếm.
pub const DEFAULT_SEARCH_PAGE_SIZE: u32 = 20;

/// Trần cứng cho một trang, để UI không xin cả bảng một lúc.
pub const MAX_SEARCH_PAGE_SIZE: u32 = 200;

/// Số ký tự ngữ cảnh mỗi bên của từ khóa trong `snippet`.
const SNIPPET_CONTEXT_CHARS: usize = 40;

/// Lỗi khi tìm transcript.
#[derive(Debug, thiserror::Error)]
pub enum TranscriptSearchError {
    #[error("Lỗi SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Từ khóa tìm kiếm rỗng")]
    EmptyQuery,

    #[error("Kích thước trang phải trong khoảng 1..={MAX_SEARCH_PAGE_SIZE}")]
    InvalidPageSize,
}

/// Loại nguồn của một dòng khớp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchHitSource {
    /// Đoạn truyện đã commit trong `narrative_blocks`.
    NarrativeBlock,
    /// Tin nhắn/hành động đã commit trong `messages`.
    Message,
}

impl SearchHitSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NarrativeBlock => "narrative_block",
            Self::Message => "message",
        }
    }
}

/// Một dòng khớp trong transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptSearchHit {
    /// Lượt chứa dòng khớp — dùng để nhảy tới `turn_id`.
    pub turn_id: u64,
    /// Thứ tự trong lượt, để cuộn đúng dòng.
    pub ordinal: u32,
    /// Khóa của dòng: `block_id` hoặc `message_id`.
    pub record_id: String,
    pub source: SearchHitSource,
    /// Trích đoạn quanh từ khóa, đã chuẩn hóa khoảng trắng.
    pub snippet: String,
    /// Vị trí ký tự (không phải byte) của từ khóa trong `snippet`.
    pub match_char_offset: Option<u32>,
}

/// Một trang kết quả kèm tổng số dòng khớp để UI vẽ "trang x/y".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptSearchPage {
    pub query: String,
    pub hits: Vec<TranscriptSearchHit>,
    /// Tổng số dòng khớp trên toàn bộ lịch sử (không chỉ trang hiện tại).
    pub total_hits: u64,
    /// Chỉ số dòng đầu tiên của trang (0-based).
    pub offset: u32,
    pub page_size: u32,
}

impl TranscriptSearchPage {
    /// Còn dòng khớp chưa hiển thị ở các trang sau hay không.
    pub fn has_more(&self) -> bool {
        u64::from(self.offset) + (self.hits.len() as u64) < self.total_hits
    }

    /// Tổng số trang với kích thước hiện tại (tối thiểu 1 để UI không chia cho 0).
    pub fn page_count(&self) -> u32 {
        if self.total_hits == 0 {
            return 1;
        }
        let size = u64::from(self.page_size.max(1));
        u32::try_from(self.total_hits.div_ceil(size)).unwrap_or(u32::MAX)
    }

    /// Chỉ số trang hiện tại (1-based) để hiển thị.
    pub fn current_page(&self) -> u32 {
        let size = u64::from(self.page_size.max(1));
        u32::try_from(u64::from(self.offset) / size + 1).unwrap_or(u32::MAX)
    }
}

/// Bộ lọc quyền đọc cho [`search_transcript_scoped`] (T67).
///
/// Cố tình nằm ở tầng `storage` để module này không phải phụ thuộc `engine`: tầng gọi
/// dựng bộ lọc từ góc nhìn của mình (`ai::block_stream::transcript_filter` ánh xạ
/// `engine::knowledge::PerspectiveScope` sang đây).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptVisibilityFilter {
    /// Lớp `reader_visibility` của `narrative_blocks` được phép đọc. Rỗng = không thấy gì.
    pub allowed: Vec<ReaderVisibility>,
    /// Đọc được khối `known_by` rỗng không phải cảnh người chơi (tương đương `SystemOnly`).
    pub allow_system_blocks: bool,
    /// Đọc được khối `epistemic_status = 'rumor'`.
    pub allow_rumors: bool,
    /// Entity mà góc nhìn biết. Rỗng = **không** giới hạn theo nhân vật.
    pub allowed_entity_ids: Vec<String>,
}

impl TranscriptVisibilityFilter {
    /// Góc nhìn người chơi: chỉ cảnh của mình, không đọc lời đồn.
    pub fn player(allowed_entity_ids: &[&str]) -> Self {
        Self {
            allowed: vec![ReaderVisibility::PlayerScene, ReaderVisibility::Omniscient],
            allow_system_blocks: false,
            allow_rumors: false,
            allowed_entity_ids: allowed_entity_ids
                .iter()
                .map(|id| (*id).to_string())
                .collect(),
        }
    }

    /// Góc nhìn người đọc toàn tri: thấy mọi lớp, kể cả lời đồn và khối hệ thống.
    pub fn omniscient() -> Self {
        Self {
            allowed: vec![
                ReaderVisibility::PlayerScene,
                ReaderVisibility::Omniscient,
                ReaderVisibility::Restricted,
            ],
            allow_system_blocks: true,
            allow_rumors: true,
            allowed_entity_ids: Vec::new(),
        }
    }

    /// `true` khi bộ lọc không giới hạn gì (đọc được mọi khối).
    pub fn is_unrestricted(&self) -> bool {
        self.allowed.len() == 3 && self.allow_system_blocks && self.allow_rumors
    }
}

/// Từ vựng `reader_visibility` thật trong DB (xem `storage::turn_commit`).
const fn db_visibility(visibility: ReaderVisibility) -> &'static str {
    match visibility {
        ReaderVisibility::PlayerScene => "player_scene",
        ReaderVisibility::Omniscient => "omniscient",
        ReaderVisibility::Restricted => "restricted",
    }
}

/// Escape `%`, `_` và `\` để `LIKE ... ESCAPE '\'` hiểu chúng là ký tự thường.
fn escape_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

/// Hạ chữ thường một chuỗi để so khớp không phân biệt hoa thường. `LIKE` của SQLite chỉ
/// gập ASCII (`A`→`a`), nên `SƯƠNG` sẽ **không** khớp `sương`. Hàm này là thân của
/// scalar function `nt_lower` đăng ký trên mỗi connection, cho kết quả đúng cho tiếng Việt.
pub fn unicode_lower(raw: &str) -> String {
    raw.to_lowercase()
}

/// Đăng ký các scalar function cần cho tìm kiếm trên một connection.
///
/// Tách khỏi [`search_transcript`] để connection do engine mở (qua
/// [`crate::storage::connection::open_save_connection`]) có thể đăng ký cùng bộ hàm; hàm
/// idempotent nên gọi lại nhiều lần vẫn an toàn.
pub fn register_search_functions(conn: &Connection) -> Result<(), rusqlite::Error> {
    use rusqlite::functions::FunctionFlags;
    conn.create_scalar_function(
        "nt_lower",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let raw: Option<String> = ctx.get(0)?;
            Ok(raw.map(|s| unicode_lower(&s)))
        },
    )
}

/// Chuẩn hóa khoảng trắng (gộp mọi `\s+` thành một dấu cách) để snippet không có
/// xuống dòng làm vỡ bố cục danh sách kết quả.
fn squeeze_whitespace(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_was_space = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !last_was_space && !out.is_empty() {
                out.push(' ');
            }
            last_was_space = true;
        } else {
            out.push(ch);
            last_was_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Tìm vị trí **ký tự** (không phải byte) của `needle` trong `haystack`, không phân
/// biệt hoa thường theo Unicode.
///
/// Duyệt theo `char_indices` và hạ chữ thường từng hậu tố thay vì tính byte offset trên
/// chuỗi đã hạ chữ thường: `to_lowercase` có thể đổi độ dài byte (và cả số ký tự) nên
/// phép chia byte sẽ lệch với văn bản tiếng Việt có dấu.
fn find_char_offset(haystack: &str, needle: &str) -> Option<u32> {
    if needle.is_empty() {
        return None;
    }
    let needle_lower = needle.to_lowercase();
    for (char_idx, (byte_idx, _)) in haystack.char_indices().enumerate() {
        if haystack[byte_idx..]
            .to_lowercase()
            .starts_with(&needle_lower)
        {
            return Some(u32::try_from(char_idx).unwrap_or(u32::MAX));
        }
    }
    None
}

/// Cắt một trích đoạn quanh từ khóa, tính theo **ký tự** để không vỡ glyph tiếng Việt.
fn build_snippet(text: &str, needle: &str) -> (String, Option<u32>) {
    let flat = squeeze_whitespace(text);
    let Some(offset) = find_char_offset(&flat, needle) else {
        // Không thấy (do khác biệt Unicode khi so trong SQL) → trả đầu dòng.
        let mut head: String = flat.chars().take(SNIPPET_CONTEXT_CHARS * 2).collect();
        if flat.chars().count() > SNIPPET_CONTEXT_CHARS * 2 {
            head.push('…');
        }
        return (head, None);
    };

    let total_chars = flat.chars().count();
    let needle_chars = needle.chars().count();
    let prefix_len = SNIPPET_CONTEXT_CHARS.min(offset as usize);
    let start = offset as usize - prefix_len;
    let end = (offset as usize + needle_chars + SNIPPET_CONTEXT_CHARS).min(total_chars);

    let mut snippet: String = flat.chars().skip(start).take(end - start).collect();
    let has_leading_ellipsis = start > 0;
    if has_leading_ellipsis {
        snippet.insert(0, '…');
    }
    if end < total_chars {
        snippet.push('…');
    }
    let new_offset = offset - start as u32 + u32::from(has_leading_ellipsis);
    (snippet, Some(new_offset))
}

/// Đếm số dòng khớp trên toàn bộ lịch sử đã commit.
fn count_hits(conn: &Connection, pattern: &str) -> Result<u64, TranscriptSearchError> {
    let blocks: i64 = conn.query_row(
        "SELECT COUNT(*) FROM narrative_blocks WHERE nt_lower(text) LIKE ?1 ESCAPE '\\';",
        params![pattern],
        |r| r.get(0),
    )?;
    let messages: i64 = conn.query_row(
        "SELECT COUNT(*) FROM messages WHERE nt_lower(content) LIKE ?1 ESCAPE '\\';",
        params![pattern],
        |r| r.get(0),
    )?;
    Ok(u64::try_from(blocks.saturating_add(messages)).unwrap_or(u64::MAX))
}

/// Tìm kiếm transcript theo từ khóa, trả về đúng một trang.
///
/// `offset` là chỉ số dòng đầu tiên (0-based). `page_size` bị chặn bởi
/// [`MAX_SEARCH_PAGE_SIZE`]; `0` trả [`TranscriptSearchError::InvalidPageSize`].
pub fn search_transcript(
    conn: &Connection,
    query: &str,
    offset: u32,
    page_size: u32,
) -> Result<TranscriptSearchPage, TranscriptSearchError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(TranscriptSearchError::EmptyQuery);
    }
    if page_size == 0 || page_size > MAX_SEARCH_PAGE_SIZE {
        return Err(TranscriptSearchError::InvalidPageSize);
    }

    let pattern = format!("%{}%", escape_like(&unicode_lower(trimmed)));
    let total_hits = count_hits(conn, &pattern)?;

    // UNION ALL hai nguồn rồi sắp xếp ổn định theo (turn_id, ordinal, record_id) để
    // phân trang không nhảy dòng khi transcript chỉ được append.
    let rows: Vec<(i64, i64, String, String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT turn_id, ordinal, block_id AS record_id, 'narrative_block' AS src, text
             FROM narrative_blocks
             WHERE nt_lower(text) LIKE ?1 ESCAPE '\\'
             UNION ALL
             SELECT turn_id, 0 AS ordinal, message_id AS record_id, 'message' AS src, content
             FROM messages
             WHERE nt_lower(content) LIKE ?1 ESCAPE '\\'
             ORDER BY turn_id ASC, ordinal ASC, record_id ASC
             LIMIT ?2 OFFSET ?3;",
        )?;
        let mapped = stmt.query_map(
            params![pattern, i64::from(page_size), i64::from(offset)],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )?;
        mapped.collect::<Result<Vec<_>, _>>()?
    };

    let hits = rows
        .into_iter()
        .map(|(turn_id, ordinal, record_id, src, text)| {
            let (snippet, match_char_offset) = build_snippet(&text, trimmed);
            TranscriptSearchHit {
                turn_id: u64::try_from(turn_id).unwrap_or(0),
                ordinal: u32::try_from(ordinal).unwrap_or(0),
                record_id,
                source: if src == SearchHitSource::Message.as_str() {
                    SearchHitSource::Message
                } else {
                    SearchHitSource::NarrativeBlock
                },
                snippet,
                match_char_offset,
            }
        })
        .collect();

    Ok(TranscriptSearchPage {
        query: trimmed.to_string(),
        hits,
        total_hits,
        offset,
        page_size,
    })
}

/// Dựng mệnh đề `WHERE` cho `narrative_blocks` theo bộ lọc quyền đọc (T67).
///
/// Trả về mệnh đề và số tham số đã bind vào `binds` (bắt đầu từ `?1` là mẫu `LIKE`).
fn block_visibility_clause(
    filter: &TranscriptVisibilityFilter,
    binds: &mut Vec<Box<dyn rusqlite::ToSql>>,
) -> String {
    if filter.allowed.is_empty() {
        // Fail-closed: allowlist rỗng nghĩa là góc nhìn này không thấy khối nào.
        return "0".to_string();
    }
    let mut placeholders = Vec::with_capacity(filter.allowed.len());
    for visibility in &filter.allowed {
        binds.push(Box::new(db_visibility(*visibility).to_string()));
        placeholders.push(format!("?{}", binds.len()));
    }
    let mut clause = format!("reader_visibility IN ({})", placeholders.join(", "));

    // Khối `kind = 'system'` chỉ dành cho góc nhìn toàn tri.
    if !filter.allow_system_blocks {
        clause.push_str(" AND kind <> 'system'");
    }
    if !filter.allow_rumors {
        clause.push_str(" AND epistemic_status <> 'rumor'");
    }
    // Khối bị giới hạn theo nhân vật (`known_by` khác rỗng) chỉ đọc được khi góc nhìn
    // biết ít nhất một entity trong đó. Danh sách entity rỗng = không bị giới hạn.
    if !filter.allowed_entity_ids.is_empty() {
        let mut entity_placeholders = Vec::with_capacity(filter.allowed_entity_ids.len());
        for entity_id in &filter.allowed_entity_ids {
            binds.push(Box::new(entity_id.clone()));
            entity_placeholders.push(format!("?{}", binds.len()));
        }
        clause.push_str(&format!(
            " AND (json_array_length(known_by_entities_json) = 0
                   OR EXISTS (SELECT 1 FROM json_each(known_by_entities_json)
                              WHERE json_each.value IN ({})))",
            entity_placeholders.join(", ")
        ));
    }
    clause
}

/// Tìm kiếm transcript **theo góc nhìn** — bản mở rộng của [`search_transcript`].
///
/// Khác biệt duy nhất: nhánh `narrative_blocks` bị lọc theo
/// [`TranscriptVisibilityFilter`] nên người chơi không đọc được khối `restricted`,
/// khối `known_by` của nhân vật khác, hay lời đồn khi chưa được phép. `messages` là
/// văn bản do chính người chơi gõ nên luôn hiển thị.
///
/// Tách thành hàm riêng thay vì thêm tham số vào [`search_transcript`]: 6 impl
/// `CoordinatorBackend::search_transcript` và UI tìm kiếm cũ đang gọi hàm gốc, đổi chữ
/// ký sẽ phá vỡ hợp đồng đó.
pub fn search_transcript_scoped(
    conn: &Connection,
    query: &str,
    offset: u32,
    page_size: u32,
    filter: &TranscriptVisibilityFilter,
) -> Result<TranscriptSearchPage, TranscriptSearchError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(TranscriptSearchError::EmptyQuery);
    }
    if page_size == 0 || page_size > MAX_SEARCH_PAGE_SIZE {
        return Err(TranscriptSearchError::InvalidPageSize);
    }

    let pattern = format!("%{}%", escape_like(&unicode_lower(trimmed)));

    let mut binds: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(pattern)];
    let clause = block_visibility_clause(filter, &mut binds);

    let blocks_sql = format!(
        "SELECT COUNT(*) FROM narrative_blocks WHERE nt_lower(text) LIKE ?1 ESCAPE '\\' AND {clause};"
    );
    let blocks: i64 = conn.query_row(
        &blocks_sql,
        rusqlite::params_from_iter(binds.iter().map(|b| b.as_ref())),
        |r| r.get(0),
    )?;
    let messages: i64 = conn.query_row(
        "SELECT COUNT(*) FROM messages WHERE nt_lower(content) LIKE ?1 ESCAPE '\\';",
        params![binds_first(&binds)],
        |r| r.get(0),
    )?;
    let total_hits = u64::try_from(blocks.saturating_add(messages)).unwrap_or(u64::MAX);

    let page_sql = format!(
        "SELECT turn_id, ordinal, block_id AS record_id, 'narrative_block' AS src, text
         FROM narrative_blocks
         WHERE nt_lower(text) LIKE ?1 ESCAPE '\\' AND {clause}
         UNION ALL
         SELECT turn_id, 0 AS ordinal, message_id AS record_id, 'message' AS src, content
         FROM messages
         WHERE nt_lower(content) LIKE ?1 ESCAPE '\\'
         ORDER BY turn_id ASC, ordinal ASC, record_id ASC
         LIMIT ?{} OFFSET ?{};",
        binds.len() + 1,
        binds.len() + 2
    );
    let mut page_binds = binds;
    page_binds.push(Box::new(i64::from(page_size)));
    page_binds.push(Box::new(i64::from(offset)));

    let rows: Vec<(i64, i64, String, String, String)> = {
        let mut stmt = conn.prepare(&page_sql)?;
        let mapped = stmt.query_map(
            rusqlite::params_from_iter(page_binds.iter().map(|b| b.as_ref())),
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )?;
        mapped.collect::<Result<Vec<_>, _>>()?
    };

    let hits = rows
        .into_iter()
        .map(|(turn_id, ordinal, record_id, src, text)| {
            let (snippet, match_char_offset) = build_snippet(&text, trimmed);
            TranscriptSearchHit {
                turn_id: u64::try_from(turn_id).unwrap_or(0),
                ordinal: u32::try_from(ordinal).unwrap_or(0),
                record_id,
                source: if src == SearchHitSource::Message.as_str() {
                    SearchHitSource::Message
                } else {
                    SearchHitSource::NarrativeBlock
                },
                snippet,
                match_char_offset,
            }
        })
        .collect();

    Ok(TranscriptSearchPage {
        query: trimmed.to_string(),
        hits,
        total_hits,
        offset,
        page_size,
    })
}

fn binds_first(binds: &[Box<dyn rusqlite::ToSql>]) -> &dyn rusqlite::ToSql {
    binds[0].as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::migrations::run_migrations;

    fn seeded_db() -> Connection {
        let mut conn = Connection::open_in_memory().expect("open");
        conn.pragma_update(None, "foreign_keys", "ON").expect("fk");
        run_migrations(&mut conn).expect("migrate");
        register_search_functions(&conn).expect("register search functions");
        conn.execute(
            "INSERT INTO save_meta (save_id, schema_version, revision, turn_counter, created_at,
                                    updated_at, lineage_root_id, branch_kind)
             VALUES ('save_fts', ?1, 1, 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z',
                     'save_fts', 'root');",
            params![crate::storage::migrations::CURRENT_SCHEMA_VERSION],
        )
        .expect("save_meta");
        conn.execute(
            "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind,
                                   expected_base_revision, status, created_at)
             VALUES ('req_1', 'save_fts', X'00', 'turn', 0, 'committed', '2026-01-01T00:00:00Z');",
            [],
        )
        .expect("request");
        for turn in 1..=3_i64 {
            conn.execute(
                "INSERT INTO turn_commits (turn_id, revision_before, revision_after, request_id,
                                           committed_at, canonical_receipt_json, canonical_patch_json)
                 VALUES (?1, ?1, ?2, 'req_1', '2026-01-01T00:00:00Z', '{}', '{}');",
                params![turn, turn + 1],
            )
            .expect("turn_commit");
        }
        let blocks = [
            (
                "b_1",
                1_i64,
                0_i64,
                "Lâm Phong bước qua cổng tông môn, sương mù phủ kín.",
            ),
            ("b_2", 1, 1, "Chàng nghe tiếng kiếm khí rít trong gió."),
            ("b_3", 2, 0, "Sương mù tan dần khi trời sáng."),
            ("b_4", 3, 0, "Lâm Phong xuống núi, mang theo thanh kiếm."),
        ];
        for (id, turn, ordinal, text) in blocks {
            conn.execute(
                "INSERT INTO narrative_blocks (block_id, turn_id, ordinal, kind, text,
                     reader_visibility, epistemic_status, known_by_entities_json)
                 VALUES (?1, ?2, ?3, 'scene', ?4, 'player_scene', 'fact', '[]');",
                params![id, turn, ordinal, text],
            )
            .expect("block");
        }
        conn.execute(
            "INSERT INTO messages (message_id, turn_id, role, content, created_at)
             VALUES ('m_1', 2, 'player', 'Ta muốn xuống núi tìm sương mù.', '2026-01-01T00:00:00Z');",
            [],
        )
        .expect("message");
        conn
    }

    #[test]
    fn search_finds_blocks_and_messages_across_turns() {
        let conn = seeded_db();
        let page = search_transcript(&conn, "sương mù", 0, 20).expect("search");
        assert_eq!(page.total_hits, 3, "2 block + 1 message");
        assert_eq!(page.hits.len(), 3);
        assert_eq!(page.current_page(), 1);
        assert!(!page.has_more());
        assert_eq!(page.hits[0].turn_id, 1);
        assert_eq!(page.hits[2].turn_id, 2);
        assert!(
            page.hits
                .iter()
                .any(|h| h.source == SearchHitSource::Message)
        );
    }

    #[test]
    fn search_paginates_without_duplicates_or_gaps() {
        let conn = seeded_db();
        let first = search_transcript(&conn, "Lâm Phong", 0, 1).expect("page 1");
        assert_eq!(first.total_hits, 2);
        assert_eq!(first.hits.len(), 1);
        assert!(first.has_more());
        assert_eq!(first.page_count(), 2);

        let second = search_transcript(&conn, "Lâm Phong", 1, 1).expect("page 2");
        assert_eq!(second.hits.len(), 1);
        assert!(!second.has_more());
        assert_eq!(second.current_page(), 2);
        assert_ne!(
            first.hits[0].record_id, second.hits[0].record_id,
            "hai trang không được trùng dòng"
        );
    }

    #[test]
    fn search_beyond_last_page_returns_empty_with_correct_total() {
        let conn = seeded_db();
        let page = search_transcript(&conn, "Lâm Phong", 100, 20).expect("search");
        assert_eq!(page.total_hits, 2);
        assert!(page.hits.is_empty());
        assert!(!page.has_more());
    }

    #[test]
    fn search_treats_like_wildcards_as_literal_characters() {
        let conn = seeded_db();
        let page = search_transcript(&conn, "%", 0, 20).expect("search");
        assert_eq!(
            page.total_hits, 0,
            "% không được hoạt động như ký tự đại diện"
        );

        let page = search_transcript(&conn, "_", 0, 20).expect("search");
        assert_eq!(
            page.total_hits, 0,
            "_ không được hoạt động như ký tự đại diện"
        );
    }

    #[test]
    fn search_is_case_insensitive_for_vietnamese_diacritics() {
        let conn = seeded_db();
        let lower = search_transcript(&conn, "sương mù", 0, 20).expect("lower");
        let upper = search_transcript(&conn, "SƯƠNG MÙ", 0, 20).expect("upper");
        assert_eq!(lower.total_hits, upper.total_hits);
        assert_eq!(lower.total_hits, 3);
    }

    #[test]
    fn search_rejects_empty_query_and_bad_page_size() {
        let conn = seeded_db();
        assert!(matches!(
            search_transcript(&conn, "   ", 0, 20),
            Err(TranscriptSearchError::EmptyQuery)
        ));
        assert!(matches!(
            search_transcript(&conn, "kiếm", 0, 0),
            Err(TranscriptSearchError::InvalidPageSize)
        ));
        assert!(matches!(
            search_transcript(&conn, "kiếm", 0, MAX_SEARCH_PAGE_SIZE + 1),
            Err(TranscriptSearchError::InvalidPageSize)
        ));
    }

    #[test]
    fn snippet_keeps_match_offset_on_char_boundaries() {
        let (snippet, offset) = build_snippet(
            "Một đoạn dài mở đầu để đẩy từ khóa ra xa. Sương mù phủ kín núi rồi tan.",
            "Sương mù",
        );
        let offset = offset.expect("phải tìm thấy");
        let chars: Vec<char> = snippet.chars().collect();
        let from_offset: String = chars
            .iter()
            .skip(offset as usize)
            .take("Sương mù".chars().count())
            .collect();
        assert_eq!(from_offset, "Sương mù", "offset phải trỏ đúng từ khóa");
    }

    #[test]
    fn snippet_squeezes_newlines() {
        let (snippet, _) = build_snippet("dòng một\n\ndòng hai sương mù\n", "sương");
        assert!(!snippet.contains('\n'), "snippet phải là một dòng");
        assert!(snippet.contains("sương"));
    }

    /// Thêm các block có đủ lớp quyền đọc + lời đồn + `known_by` khác người chơi.
    fn seed_visibility_cases(conn: &Connection) {
        let cases: [(&str, i64, i64, &str, &str, &str, &str); 5] = [
            (
                "b_restricted",
                3,
                1,
                "Bí mật tông môn: kiếm khí đang phong ấn dưới núi.",
                "restricted",
                "fact",
                "[]",
            ),
            (
                "b_omniscient",
                3,
                2,
                "Lâm Phong cảm nhận kiếm khí chạy trong kinh mạch.",
                "omniscient",
                "fact",
                "[]",
            ),
            (
                "b_rumor",
                3,
                3,
                "Lời đồn trong trấn nói kiếm khí đã mất.",
                "player_scene",
                "rumor",
                "[]",
            ),
            (
                "b_other_entity",
                3,
                4,
                "Kiếm khí của Hàn Tuyết đang dao động.",
                "player_scene",
                "fact",
                r#"["npc_han_tuyet"]"#,
            ),
            (
                "b_system_only",
                3,
                5,
                "Kiếm khí bị khóa bởi hệ thống pháp trận.",
                "omniscient",
                "fact",
                "[]",
            ),
        ];
        for (id, turn, ordinal, text, visibility, epistemic, known_by) in cases {
            conn.execute(
                "INSERT INTO narrative_blocks (block_id, turn_id, ordinal, kind, text,
                     reader_visibility, epistemic_status, known_by_entities_json)
                 VALUES (?1, ?2, ?3, 'scene', ?4, ?5, ?6, ?7);",
                params![id, turn, ordinal, text, visibility, epistemic, known_by],
            )
            .expect("visibility block");
        }
    }

    fn scoped_fixture() -> Connection {
        let conn = seeded_db();
        seed_visibility_cases(&conn);
        conn
    }

    #[test]
    fn scoped_search_player_hides_restricted_and_other_entity_blocks() {
        let conn = scoped_fixture();
        let filter = TranscriptVisibilityFilter::player(&["player_1"]);
        let page = search_transcript_scoped(&conn, "kiếm khí", 0, 20, &filter).expect("search");
        let ids: Vec<&str> = page.hits.iter().map(|h| h.record_id.as_str()).collect();
        assert!(
            !ids.contains(&"b_restricted"),
            "player không được đọc khối restricted: {ids:?}"
        );
        assert!(
            !ids.contains(&"b_other_entity"),
            "player không được đọc known_by của nhân vật khác: {ids:?}"
        );
        assert!(
            ids.contains(&"b_omniscient"),
            "player vẫn đọc được khối omniscient: {ids:?}"
        );
    }

    #[test]
    fn scoped_search_hides_rumors_unless_allowed() {
        let conn = scoped_fixture();
        let player = search_transcript_scoped(
            &conn,
            "lời đồn",
            0,
            20,
            &TranscriptVisibilityFilter::player(&["player_1"]),
        )
        .expect("player");
        assert!(player.hits.is_empty(), "player chưa được phép đọc lời đồn");

        let oracle = search_transcript_scoped(
            &conn,
            "lời đồn",
            0,
            20,
            &TranscriptVisibilityFilter::omniscient(),
        )
        .expect("omniscient");
        assert_eq!(oracle.total_hits, 1);
        assert_eq!(oracle.hits[0].record_id, "b_rumor");
    }

    #[test]
    fn scoped_search_omniscient_sees_every_layer() {
        let conn = scoped_fixture();
        let filter = TranscriptVisibilityFilter::omniscient();
        assert!(filter.is_unrestricted());
        let page = search_transcript_scoped(&conn, "kiếm khí", 0, 20, &filter).expect("search");
        let ids: Vec<&str> = page.hits.iter().map(|h| h.record_id.as_str()).collect();
        for expected in [
            "b_restricted",
            "b_omniscient",
            "b_other_entity",
            "b_system_only",
        ] {
            assert!(ids.contains(&expected), "thiếu {expected} trong {ids:?}");
        }
    }

    #[test]
    fn scoped_search_empty_allowlist_is_fail_closed() {
        let conn = scoped_fixture();
        let filter = TranscriptVisibilityFilter {
            allowed: Vec::new(),
            allow_system_blocks: false,
            allow_rumors: false,
            allowed_entity_ids: Vec::new(),
        };
        let page = search_transcript_scoped(&conn, "kiếm khí", 0, 20, &filter).expect("search");
        assert_eq!(
            page.total_hits, 0,
            "allowlist rỗng phải chặn hết, không được mở toàn bộ"
        );
    }

    #[test]
    fn scoped_search_still_returns_player_messages() {
        let conn = scoped_fixture();
        let filter = TranscriptVisibilityFilter::player(&["player_1"]);
        let page = search_transcript_scoped(&conn, "sương mù", 0, 20, &filter).expect("search");
        assert!(
            page.hits
                .iter()
                .any(|h| h.source == SearchHitSource::Message),
            "văn bản người chơi gõ luôn hiển thị"
        );
    }

    #[test]
    fn scoped_search_rejects_empty_query_and_bad_page_size() {
        let conn = scoped_fixture();
        let filter = TranscriptVisibilityFilter::omniscient();
        assert!(matches!(
            search_transcript_scoped(&conn, "  ", 0, 20, &filter),
            Err(TranscriptSearchError::EmptyQuery)
        ));
        assert!(matches!(
            search_transcript_scoped(&conn, "kiếm", 0, 0, &filter),
            Err(TranscriptSearchError::InvalidPageSize)
        ));
    }

    #[test]
    fn search_is_read_only() {
        let conn = seeded_db();
        let before: i64 = conn
            .query_row("SELECT COUNT(*) FROM narrative_blocks;", [], |r| r.get(0))
            .expect("count");
        search_transcript(&conn, "Lâm Phong", 0, 20).expect("search");
        let after: i64 = conn
            .query_row("SELECT COUNT(*) FROM narrative_blocks;", [], |r| r.get(0))
            .expect("count");
        assert_eq!(before, after, "tìm kiếm không được ghi vào transcript");
    }

    #[test]
    fn page_count_is_one_when_no_hits() {
        let conn = seeded_db();
        let page = search_transcript(&conn, "không bao giờ xuất hiện", 0, 20).expect("search");
        assert_eq!(page.total_hits, 0);
        assert_eq!(page.page_count(), 1);
        assert_eq!(page.current_page(), 1);
    }
}
