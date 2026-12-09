//! Retrieval & knowledge theo góc nhìn (T58).
//!
//! Ba nguồn được đánh chỉ mục FTS5 `unicode61` (migration 0016):
//! `documents_fts`, `events_fts`, `claims_fts`. Bất biến cốt tử số 7 (`.agent/rules/
//! game-tutien-core.md`): **không rò rỉ tri thức** — lời đồn không được lên như fact,
//! và claim mà góc nhìn hiện tại không được biết thì không được xuất hiện ở đâu cả,
//! kể cả trong snippet.
//!
//! Hai điểm kỹ thuật quyết định tính đúng:
//!
//! * `unicode61` của SQLite chỉ gập ASCII, nên **mọi** chuỗi ghi vào `*_lower` được hạ
//!   chữ ở Rust bằng [`unicode_lower`], và truy vấn cũng hạ chữ ở Rust trước khi `MATCH`.
//!   Không cần trigger SQL mà `SƯƠNG MÙ` vẫn tìm được `sương mù`.
//! * `*_fts` là bảng FTS5 thường (không external-content), nên ghi lại cùng một id phải
//!   `DELETE` dòng cũ trước. Nếu không, nội dung đã sửa vẫn khớp chỉ mục cũ.
//!
//! Truy vấn của người chơi là văn học, không phải cú pháp tìm kiếm: mỗi token được
//! bọc trong nháy kép rồi nối `AND`, nên `*`, `"`, `-`, `NEAR`, `(` ... chỉ là ký tự.

use rusqlite::{Connection, params};
use thiserror::Error;

use crate::storage::fts_search::unicode_lower;
use crate::storage::recovery::sha256_hex;

/// Phiên bản policy của retrieval/knowledge; đổi khi cách lọc/ghép vào prompt đổi.
pub const KNOWLEDGE_POLICY_VERSION: &str = "knowledge_policy_v1";

/// Ngân sách ký tự mặc định cho đoạn context trích ra từ kho tri thức.
pub const DEFAULT_RETRIEVAL_BUDGET_CHARS: usize = 6000;

/// Số hit tối đa mặc định cho một lượt truy hồi. Nâng từ 12 lên 24 theo yêu cầu
/// "tăng số lần RAG": model cần thấy cả tài liệu thế giới, sự kiện cũ và claim.
pub const DEFAULT_RETRIEVAL_MAX_HITS: usize = 24;

/// Tiêu đề khối tri thức chèn vào system prompt. Đặt thành hằng để test khẳng định
/// được mà không phải chép chuỗi.
pub const KNOWLEDGE_PROMPT_HEADER: &str = "\n## TRI THỨC LIÊN QUAN (TRUY HỒI RAG)\n";

/// Số ký tự ngữ cảnh mỗi bên của từ khóa trong `snippet`.
const SNIPPET_CONTEXT_CHARS: usize = 40;

/// Số ký tự tối thiểu còn lại để cắt một snippet thay vì bỏ hit.
const MIN_TRUNCATED_SNIPPET_CHARS: usize = 8;

/// Lỗi khi đánh chỉ mục hoặc truy hồi tri thức.
#[derive(Debug, Error)]
pub enum KnowledgeError {
    #[error("Lỗi SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Truy vấn rỗng")]
    EmptyQuery,

    #[error("Khóa bản ghi không được rỗng")]
    EmptyId,

    #[error("Không thể đọc known_by_json: {0}")]
    InvalidKnownBy(#[from] serde_json::Error),
}

/// Nguồn của một hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum KnowledgeSource {
    Document,
    Event,
    Claim,
}

impl KnowledgeSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Event => "event",
            Self::Claim => "claim",
        }
    }
}

/// Mức nhận thức của một claim. Lời đồn **không bao giờ** được nâng thành fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EpistemicStatus {
    Fact,
    Inference,
    Rumor,
    Hypothetical,
}

impl EpistemicStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fact => "fact",
            Self::Inference => "inference",
            Self::Rumor => "rumor",
            Self::Hypothetical => "hypothetical",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fact" => Some(Self::Fact),
            "inference" => Some(Self::Inference),
            "rumor" => Some(Self::Rumor),
            "hypothetical" => Some(Self::Hypothetical),
            _ => None,
        }
    }
}

impl std::fmt::Display for EpistemicStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Góc nhìn người đọc, dùng để lọc cả nội dung lẫn claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaderVisibility {
    PlayerVisible,
    CharacterVisible,
    SystemOnly,
    Private,
}

impl ReaderVisibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PlayerVisible => "player_visible",
            Self::CharacterVisible => "character_visible",
            Self::SystemOnly => "system_only",
            Self::Private => "private",
        }
    }
}

/// Phạm vi tri thức mà **góc nhìn hiện tại** được phép biết.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PerspectiveScope {
    /// Các lớp hiển thị được phép. Rỗng = không thấy gì.
    pub reader_visibility_allowlist: Vec<ReaderVisibility>,
    /// Entity mà góc nhìn này biết (đối chiếu `claims.known_by_json`).
    pub allowed_entity_ids: Vec<String>,
    /// Có được đọc lời đồn hay không. Fact luôn đọc được.
    pub allow_rumors: bool,
}

impl PerspectiveScope {
    /// Góc nhìn của người chơi: chỉ thấy nội dung công khai của thế giới và claim mà
    /// nhân vật chính hoặc người đã gặp được biết. `allow_rumors = false` là bất biến
    /// (lời đồn không bao giờ lên như fact).
    pub fn for_player(allowed_entity_ids: Vec<String>) -> Self {
        Self {
            reader_visibility_allowlist: vec![
                ReaderVisibility::PlayerVisible,
                ReaderVisibility::CharacterVisible,
                ReaderVisibility::SystemOnly,
            ],
            allowed_entity_ids,
            allow_rumors: false,
        }
    }

    fn allows(&self, visibility: ReaderVisibility) -> bool {
        self.reader_visibility_allowlist.contains(&visibility)
    }

    /// Lớp hiển thị cho phép đọc nội dung thế giới (document/event).
    fn allows_world_facts(&self) -> bool {
        self.allows(ReaderVisibility::PlayerVisible)
            || self.allows(ReaderVisibility::CharacterVisible)
            || self.allows(ReaderVisibility::SystemOnly)
    }
}

/// Một dòng trong bảng `claims` (migration 0016).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimRow {
    pub revision: i64,
    pub claim_id: String,
    pub subject_id: String,
    pub predicate: String,
    pub object_text: String,
    pub epistemic_status: EpistemicStatus,
    pub source_event_id: Option<String>,
    /// Mảng JSON các `entity_id` được biết claim này.
    pub known_by_json: String,
    pub content_hash: String,
    pub body_lower: String,
}

impl ClaimRow {
    /// Tạo claim chuẩn hóa: `known_by_json` và `body_lower` suy ra từ tham số.
    pub fn new(
        revision: i64,
        claim_id: impl Into<String>,
        subject_id: impl Into<String>,
        predicate: impl Into<String>,
        object_text: impl Into<String>,
        epistemic_status: EpistemicStatus,
        known_by: &[&str],
    ) -> Self {
        let predicate = predicate.into();
        let object_text = object_text.into();
        let known_by_json = serde_json::to_string(known_by).unwrap_or_else(|_| "[]".to_string());
        Self {
            revision,
            claim_id: claim_id.into(),
            subject_id: subject_id.into(),
            body_lower: claim_body(epistemic_status, &predicate, &object_text),
            predicate,
            object_text,
            epistemic_status,
            source_event_id: None,
            known_by_json,
            content_hash: String::new(),
        }
    }

    /// Gắn sự kiện nguồn (builder, giữ chữ ký [`ClaimRow::new`] ngắn).
    pub fn with_source_event(mut self, event_id: impl Into<String>) -> Self {
        self.source_event_id = Some(event_id.into());
        self
    }
}

/// Thân tìm kiếm tất định của một claim: `"{status} {predicate} {object_text}"` đã hạ chữ.
pub fn claim_body(status: EpistemicStatus, predicate: &str, object_text: &str) -> String {
    unicode_lower(&format!("{status} {predicate} {object_text}"))
}

/// Một kết quả truy hồi đã qua bộ lọc góc nhìn.
#[derive(Debug, Clone, PartialEq)]
pub struct KnowledgeHit {
    pub source: KnowledgeSource,
    pub record_id: String,
    pub revision: i64,
    pub title: String,
    pub snippet: String,
    pub epistemic_status: EpistemicStatus,
    /// Điểm khớp (cao hơn = khớp hơn), lấy từ `bm25` đảo dấu.
    pub score: f64,
}

/// Ngân sách trả về cho một lần truy hồi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetrievalBudget {
    pub max_chars: usize,
    pub max_hits: usize,
}

impl RetrievalBudget {
    pub const fn new(max_chars: usize, max_hits: usize) -> Self {
        Self {
            max_chars,
            max_hits,
        }
    }
}

impl Default for RetrievalBudget {
    fn default() -> Self {
        Self {
            max_chars: DEFAULT_RETRIEVAL_BUDGET_CHARS,
            max_hits: DEFAULT_RETRIEVAL_MAX_HITS,
        }
    }
}

/// Tách truy vấn thành token chữ/số theo Unicode (giữ nguyên dấu tiếng Việt).
fn tokenize(query: &str) -> Vec<String> {
    let lowered = unicode_lower(query);
    lowered
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// Dựng biểu thức `MATCH` an toàn: mỗi token thành một phrase trong nháy kép, nối `AND`.
fn build_match_expression(tokens: &[String]) -> Result<String, KnowledgeError> {
    if tokens.is_empty() {
        return Err(KnowledgeError::EmptyQuery);
    }
    let quoted: Vec<String> = tokens
        .iter()
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    Ok(quoted.join(" AND "))
}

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

/// Trích đoạn quanh từ khóa (tính theo ký tự để không vỡ glyph tiếng Việt).
///
/// `text` ở đây đã là bản hạ chữ đã đánh chỉ mục, nên snippet cũng ở dạng hạ chữ.
fn build_snippet(text: &str, needle: &str) -> String {
    let flat = squeeze_whitespace(text);
    let chars: Vec<char> = flat.chars().collect();
    let total = chars.len();
    let needle_chars: Vec<char> = needle.chars().collect();

    let found = if needle_chars.is_empty() {
        None
    } else {
        (0..total).find(|&start| {
            start + needle_chars.len() <= total
                && chars[start..start + needle_chars.len()] == needle_chars[..]
        })
    };

    let Some(offset) = found else {
        let mut head: String = chars.iter().take(SNIPPET_CONTEXT_CHARS * 2).collect();
        if total > SNIPPET_CONTEXT_CHARS * 2 {
            head.push('…');
        }
        return head;
    };

    let start = offset.saturating_sub(SNIPPET_CONTEXT_CHARS);
    let end = (offset + needle_chars.len() + SNIPPET_CONTEXT_CHARS).min(total);
    let mut snippet: String = chars[start..end].iter().collect();
    if start > 0 {
        snippet.insert(0, '…');
    }
    if end < total {
        snippet.push('…');
    }
    snippet
}

/// `known_by_json` → danh sách entity. JSON hỏng coi như "không ai biết" (fail closed).
fn known_by_ids(claim: &ClaimRow) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(&claim.known_by_json).unwrap_or_default()
}

/// Claim này có được góc nhìn hiện tại đọc hay không.
///
/// * Lời đồn cần `scope.allow_rumors`.
/// * `known_by` rỗng nghĩa là chỉ hệ thống biết → cần `SystemOnly`.
/// * `known_by` không giao với `scope.allowed_entity_ids` → vô hình tuyệt đối.
pub fn is_claim_visible(claim: &ClaimRow, scope: &PerspectiveScope) -> bool {
    if claim.epistemic_status == EpistemicStatus::Rumor && !scope.allow_rumors {
        return false;
    }

    let known_by = known_by_ids(claim);
    if known_by.is_empty() {
        return scope.allows(ReaderVisibility::SystemOnly);
    }

    let known_to_scope = known_by
        .iter()
        .any(|id| scope.allowed_entity_ids.iter().any(|allowed| allowed == id));
    if !known_to_scope {
        return false;
    }

    scope.allows(ReaderVisibility::PlayerVisible)
        || scope.allows(ReaderVisibility::CharacterVisible)
        || scope.allows(ReaderVisibility::SystemOnly)
}

fn require_id(record_id: &str) -> Result<(), KnowledgeError> {
    if record_id.trim().is_empty() {
        Err(KnowledgeError::EmptyId)
    } else {
        Ok(())
    }
}

/// Đánh chỉ mục (hoặc đánh lại) một document. Dòng FTS cũ cùng `document_id` bị xóa trước.
pub fn index_document(
    conn: &Connection,
    document_id: &str,
    revision: i64,
    title: &str,
    body: &str,
) -> Result<(), KnowledgeError> {
    require_id(document_id)?;
    // `body_lower` gộp cả title để một biểu thức MATCH phủ được cả hai mà không cần
    // hạ chữ cột `title` (cột này giữ nguyên để hiển thị).
    let searchable = unicode_lower(&format!("{title}\n{body}"));
    conn.execute(
        "DELETE FROM documents_fts WHERE document_id = ?1;",
        params![document_id],
    )?;
    conn.execute(
        "INSERT INTO documents_fts (document_id, revision, title, body_lower)
         VALUES (?1, ?2, ?3, ?4);",
        params![document_id, revision, title, searchable],
    )?;
    Ok(())
}

/// Đánh chỉ mục (hoặc đánh lại) một event.
pub fn index_event(
    conn: &Connection,
    event_id: &str,
    revision: i64,
    event_type: &str,
    body: &str,
) -> Result<(), KnowledgeError> {
    require_id(event_id)?;
    let searchable = unicode_lower(&format!("{event_type}\n{body}"));
    conn.execute(
        "DELETE FROM events_fts WHERE event_id = ?1;",
        params![event_id],
    )?;
    conn.execute(
        "INSERT INTO events_fts (event_id, revision, event_type, body_lower)
         VALUES (?1, ?2, ?3, ?4);",
        params![event_id, revision, event_type, searchable],
    )?;
    Ok(())
}

/// Ghi claim vào bảng nguồn rồi đánh lại chỉ mục FTS của nó.
pub fn index_claim(conn: &Connection, claim: &ClaimRow) -> Result<(), KnowledgeError> {
    require_id(&claim.claim_id)?;
    let body_lower = if claim.body_lower.trim().is_empty() {
        claim_body(claim.epistemic_status, &claim.predicate, &claim.object_text)
    } else {
        unicode_lower(&claim.body_lower)
    };
    let content_hash = if claim.content_hash.trim().is_empty() {
        sha256_hex(&body_lower)
    } else {
        claim.content_hash.clone()
    };

    conn.execute(
        "INSERT INTO claims
            (revision, claim_id, subject_id, predicate, object_text, epistemic_status,
             source_event_id, known_by_json, content_hash, body_lower)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(revision, claim_id) DO UPDATE SET
            subject_id = excluded.subject_id,
            predicate = excluded.predicate,
            object_text = excluded.object_text,
            epistemic_status = excluded.epistemic_status,
            source_event_id = excluded.source_event_id,
            known_by_json = excluded.known_by_json,
            content_hash = excluded.content_hash,
            body_lower = excluded.body_lower;",
        params![
            claim.revision,
            claim.claim_id,
            claim.subject_id,
            claim.predicate,
            claim.object_text,
            claim.epistemic_status.as_str(),
            claim.source_event_id,
            claim.known_by_json,
            content_hash,
            body_lower,
        ],
    )?;

    conn.execute(
        "DELETE FROM claims_fts WHERE claim_id = ?1 AND revision = ?2;",
        params![claim.claim_id, claim.revision],
    )?;
    conn.execute(
        "INSERT INTO claims_fts (claim_id, revision, subject_id, body_lower)
         VALUES (?1, ?2, ?3, ?4);",
        params![claim.claim_id, claim.revision, claim.subject_id, body_lower],
    )?;
    Ok(())
}

/// Ghép **mọi giá trị vô hướng** của một payload JSON thành văn bản phẳng để đánh chỉ mục.
///
/// `payload_json` của bảng `events` là JSON của `EffectAtom` (khóa kỹ thuật, escape,
/// dấu ngoặc). Đưa nguyên chuỗi đó vào chỉ mục thì người chơi gõ "thanh phong tran" sẽ
/// không khớp vì tên khóa và dấu `"` chen giữa các từ. Payload không phải JSON hợp lệ
/// được giữ nguyên — thà chỉ mục thô còn hơn mất nội dung.
pub fn flatten_payload_text(payload: &str) -> String {
    fn collect(value: &serde_json::Value, out: &mut Vec<String>) {
        match value {
            serde_json::Value::String(s) => out.push(s.clone()),
            serde_json::Value::Number(n) => out.push(n.to_string()),
            serde_json::Value::Bool(b) => out.push(b.to_string()),
            serde_json::Value::Array(items) => items.iter().for_each(|v| collect(v, out)),
            serde_json::Value::Object(map) => map.values().for_each(|v| collect(v, out)),
            serde_json::Value::Null => {}
        }
    }

    let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
        return payload.to_string();
    };
    let mut parts = Vec::new();
    collect(&value, &mut parts);
    if parts.is_empty() {
        payload.to_string()
    } else {
        parts.join(" ")
    }
}

fn query_documents(
    conn: &Connection,
    match_expr: &str,
    needle: &str,
    limit: usize,
) -> Result<Vec<KnowledgeHit>, KnowledgeError> {
    let mut stmt = conn.prepare(
        "SELECT document_id, revision, title, body_lower, bm25(documents_fts)
         FROM documents_fts
         WHERE documents_fts MATCH ?1
         ORDER BY bm25(documents_fts) ASC, document_id ASC
         LIMIT ?2;",
    )?;
    let rows = stmt.query_map(
        params![match_expr, i64::try_from(limit).unwrap_or(i64::MAX)],
        |r| {
            Ok(KnowledgeHit {
                source: KnowledgeSource::Document,
                record_id: r.get(0)?,
                revision: r.get(1)?,
                title: r.get::<_, String>(2)?,
                snippet: build_snippet(&r.get::<_, String>(3)?, needle),
                epistemic_status: EpistemicStatus::Fact,
                score: -r.get::<_, f64>(4)?,
            })
        },
    )?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn query_events(
    conn: &Connection,
    match_expr: &str,
    needle: &str,
    limit: usize,
) -> Result<Vec<KnowledgeHit>, KnowledgeError> {
    let mut stmt = conn.prepare(
        "SELECT event_id, revision, event_type, body_lower, bm25(events_fts)
         FROM events_fts
         WHERE events_fts MATCH ?1
         ORDER BY bm25(events_fts) ASC, event_id ASC
         LIMIT ?2;",
    )?;
    let rows = stmt.query_map(
        params![match_expr, i64::try_from(limit).unwrap_or(i64::MAX)],
        |r| {
            Ok(KnowledgeHit {
                source: KnowledgeSource::Event,
                record_id: r.get(0)?,
                revision: r.get(1)?,
                title: r.get::<_, String>(2)?,
                snippet: build_snippet(&r.get::<_, String>(3)?, needle),
                epistemic_status: EpistemicStatus::Fact,
                score: -r.get::<_, f64>(4)?,
            })
        },
    )?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn query_claims(
    conn: &Connection,
    match_expr: &str,
    needle: &str,
    limit: usize,
    scope: &PerspectiveScope,
) -> Result<Vec<KnowledgeHit>, KnowledgeError> {
    let mut stmt = conn.prepare(
        "SELECT claims_fts.claim_id, claims_fts.revision, claims_fts.body_lower,
                c.subject_id, c.predicate, c.object_text, c.epistemic_status,
                c.known_by_json, c.content_hash, bm25(claims_fts)
         FROM claims_fts
         LEFT JOIN claims AS c
                ON c.revision = claims_fts.revision
               AND c.claim_id = claims_fts.claim_id
         WHERE claims_fts MATCH ?1
         ORDER BY bm25(claims_fts) ASC, claims_fts.claim_id ASC
         LIMIT ?2;",
    )?;
    let rows = stmt.query_map(
        params![match_expr, i64::try_from(limit).unwrap_or(i64::MAX)],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, f64>(9)?,
            ))
        },
    )?;

    let mut hits = Vec::new();
    for row in rows {
        let (
            claim_id,
            revision,
            body_lower,
            subject_id,
            predicate,
            object_text,
            status_raw,
            known_by_json,
            content_hash,
            bm25,
        ) = row?;

        // Thiếu dòng nguồn hoặc status lạ → bỏ (fail closed), không đoán.
        let (Some(subject_id), Some(predicate), Some(object_text), Some(status_raw)) =
            (subject_id, predicate, object_text, status_raw)
        else {
            continue;
        };
        let Some(epistemic_status) = EpistemicStatus::parse(&status_raw) else {
            continue;
        };

        let claim = ClaimRow {
            revision,
            claim_id: claim_id.clone(),
            subject_id: subject_id.clone(),
            predicate: predicate.clone(),
            object_text,
            epistemic_status,
            source_event_id: None,
            known_by_json: known_by_json.unwrap_or_else(|| "[]".to_string()),
            content_hash: content_hash.unwrap_or_default(),
            body_lower: body_lower.clone(),
        };
        if !is_claim_visible(&claim, scope) {
            continue;
        }

        // Lọc xong mới dựng snippet: nội dung không được phép biết không thể lọt ra.
        hits.push(KnowledgeHit {
            source: KnowledgeSource::Claim,
            record_id: claim_id,
            revision,
            title: format!("{subject_id} · {predicate}"),
            snippet: build_snippet(&body_lower, needle),
            epistemic_status,
            score: -bm25,
        });
    }
    Ok(hits)
}

fn apply_budget(hits: Vec<KnowledgeHit>, budget: &RetrievalBudget) -> Vec<KnowledgeHit> {
    let mut kept = Vec::new();
    let mut used_chars = 0usize;
    for mut hit in hits {
        if kept.len() >= budget.max_hits {
            break;
        }
        let remaining = budget.max_chars.saturating_sub(used_chars);
        if remaining == 0 {
            break;
        }
        let snippet_chars = hit.snippet.chars().count();
        if snippet_chars > remaining {
            if remaining < MIN_TRUNCATED_SNIPPET_CHARS {
                break;
            }
            let mut truncated: String = hit
                .snippet
                .chars()
                .take(remaining.saturating_sub(1))
                .collect();
            truncated.push('…');
            hit.snippet = truncated;
            kept.push(hit);
            break;
        }
        used_chars += snippet_chars;
        kept.push(hit);
    }
    kept
}

/// Truy hồi fact/claim liên quan tới `query`, chỉ trong phạm vi `scope` được biết.
///
/// Kết quả sắp giảm dần theo `score`, hòa thì theo thứ tự nguồn rồi `record_id`, nên
/// cùng đầu vào luôn cho cùng thứ tự. `budget.max_hits` và `budget.max_chars` (tổng
/// ký tự snippet) đều được tôn trọng.
pub fn retrieve(
    conn: &Connection,
    query: &str,
    scope: &PerspectiveScope,
    budget: &RetrievalBudget,
) -> Result<Vec<KnowledgeHit>, KnowledgeError> {
    let tokens = tokenize(query);
    let match_expr = build_match_expression(&tokens)?;
    if budget.max_hits == 0 || budget.max_chars == 0 {
        return Ok(Vec::new());
    }
    let needle = tokens.first().cloned().unwrap_or_default();
    let limit = budget.max_hits;

    let mut hits = Vec::new();
    if scope.allows_world_facts() {
        hits.extend(query_documents(conn, &match_expr, &needle, limit)?);
        hits.extend(query_events(conn, &match_expr, &needle, limit)?);
    }
    hits.extend(query_claims(conn, &match_expr, &needle, limit, scope)?);

    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.record_id.cmp(&b.record_id))
    });
    Ok(apply_budget(hits, budget))
}

/// Số ký tự tối đa của một snippet khi ghép vào prompt (snippet FTS đã ngắn, đây là
/// chốt chặn cuối để một document lớn không chiếm hết khối tri thức).
const MAX_PROMPT_SNIPPET_CHARS: usize = 320;

/// Ghép các hit thành khối văn bản cho system prompt.
///
/// Trả về chuỗi bắt đầu bằng [`KNOWLEDGE_PROMPT_HEADER`]. Danh sách rỗng ⇒ trả về
/// chuỗi rỗng để tầng gọi không phải phân nhánh (prompt không đổi so với trước khi có
/// RAG, nên test cũ vẫn so khớp được).
pub fn describe_hits_for_prompt(hits: &[KnowledgeHit]) -> String {
    if hits.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(256 + hits.len() * 120);
    out.push_str(KNOWLEDGE_PROMPT_HEADER);
    out.push_str(
        "Đây là những gì Rust đã truy hồi được từ kho tri thức của bản lưu. Dùng để giữ \
tính liên tục và nhất quán; KHÔNG bịa thêm chi tiết ngoài các mục này khi nói về quá khứ.\n",
    );
    for hit in hits {
        let mut snippet: String = hit.snippet.chars().take(MAX_PROMPT_SNIPPET_CHARS).collect();
        if hit.snippet.chars().count() > MAX_PROMPT_SNIPPET_CHARS {
            snippet.push('…');
        }
        out.push_str(&format!(
            "- [{}:{}] {} ({}, rev {}): {}\n",
            hit.source.as_str(),
            hit.record_id,
            hit.title,
            hit.epistemic_status.as_str(),
            hit.revision,
            snippet
        ));
    }
    out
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

    fn player_scope() -> PerspectiveScope {
        PerspectiveScope {
            reader_visibility_allowlist: vec![ReaderVisibility::PlayerVisible],
            allowed_entity_ids: vec!["player".to_string()],
            allow_rumors: false,
        }
    }

    #[test]
    fn knowledge_rumor_hidden_unless_allowed_and_never_upgraded() {
        let conn = migrated();
        index_claim(
            &conn,
            &ClaimRow::new(
                1,
                "claim_rumor",
                "npc_1",
                "đã đánh cắp",
                "linh thạch",
                EpistemicStatus::Rumor,
                &["player"],
            ),
        )
        .expect("index");

        let hidden = retrieve(
            &conn,
            "đánh cắp",
            &player_scope(),
            &RetrievalBudget::new(4000, 10),
        )
        .expect("retrieve");
        assert!(
            hidden.is_empty(),
            "lời đồn không được trả khi chưa cho phép"
        );

        let mut scope = player_scope();
        scope.allow_rumors = true;
        let shown =
            retrieve(&conn, "đánh cắp", &scope, &RetrievalBudget::new(4000, 10)).expect("retrieve");
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].epistemic_status, EpistemicStatus::Rumor);
    }

    #[test]
    fn knowledge_secret_claim_never_leaks_snippet() {
        let conn = migrated();
        index_claim(
            &conn,
            &ClaimRow::new(
                1,
                "claim_secret",
                "npc_2",
                "giữ bí mật",
                "secret_phrase ẩn mật",
                EpistemicStatus::Fact,
                &["npc_2"],
            ),
        )
        .expect("index");

        let mut scope = player_scope();
        scope.allowed_entity_ids = vec!["player".to_string()];
        let hits = retrieve(
            &conn,
            "secret_phrase",
            &scope,
            &RetrievalBudget::new(4000, 10),
        )
        .expect("retrieve");
        assert!(hits.is_empty());
        let all_snippets = hits
            .iter()
            .map(|h| h.snippet.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(!all_snippets.contains("secret_phrase"));
    }

    #[test]
    fn knowledge_reindex_replaces_stale_content() {
        let conn = migrated();
        index_document(&conn, "doc_1", 1, "Lore", "sương mù dày đặc").expect("index 1");
        index_document(&conn, "doc_1", 2, "Lore", "nắng gắt").expect("index 2");

        let stale = retrieve(
            &conn,
            "sương",
            &player_scope(),
            &RetrievalBudget::new(4000, 10),
        )
        .expect("retrieve");
        assert!(stale.is_empty(), "nội dung cũ không được khớp chỉ mục cũ");

        let fresh = retrieve(
            &conn,
            "nắng",
            &player_scope(),
            &RetrievalBudget::new(4000, 10),
        )
        .expect("retrieve");
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].revision, 2);
    }

    #[test]
    fn knowledge_vietnamese_is_case_insensitive() {
        let conn = migrated();
        index_document(&conn, "doc_vn", 1, "Thời tiết", "Sương Mù phủ kín").expect("index");
        for query in ["sương mù", "SƯƠNG MÙ", "Sương Mù"] {
            let hits = retrieve(
                &conn,
                query,
                &player_scope(),
                &RetrievalBudget::new(4000, 10),
            )
            .expect("retrieve");
            assert_eq!(hits.len(), 1, "truy vấn {query} phải khớp");
        }
    }

    #[test]
    fn knowledge_budget_is_respected() {
        let conn = migrated();
        for i in 0..5 {
            index_document(
                &conn,
                &format!("doc_{i}"),
                1,
                "Lore",
                "sương mù kéo dài trên đỉnh núi rất dài và nhiều chữ nữa",
            )
            .expect("index");
        }
        let budget = RetrievalBudget::new(60, 2);
        let hits = retrieve(&conn, "sương", &player_scope(), &budget).expect("retrieve");
        assert!(hits.len() <= 2);
        let total: usize = hits.iter().map(|h| h.snippet.chars().count()).sum();
        assert!(total <= 60, "tổng snippet {total} vượt ngân sách");
        assert!(!hits.is_empty(), "ngân sách nhỏ vẫn phải trả được hit");
    }

    #[test]
    fn knowledge_rejects_empty_query_and_missing_visibility() {
        let conn = migrated();
        assert!(matches!(
            retrieve(&conn, "   ", &player_scope(), &RetrievalBudget::default()),
            Err(KnowledgeError::EmptyQuery)
        ));
        let empty_scope = PerspectiveScope::default();
        let hits =
            retrieve(&conn, "sương", &empty_scope, &RetrievalBudget::default()).expect("retrieve");
        assert!(hits.is_empty(), "allowlist rỗng thì không thấy gì");
        assert_eq!(KNOWLEDGE_POLICY_VERSION, "knowledge_policy_v1");
    }

    #[test]
    fn knowledge_claim_body_is_deterministic() {
        assert_eq!(
            claim_body(EpistemicStatus::Fact, "Đánh Bại", "Hắc Long"),
            "fact đánh bại hắc long"
        );
        assert_eq!(
            EpistemicStatus::parse("RUMOR"),
            Some(EpistemicStatus::Rumor)
        );
        assert_eq!(EpistemicStatus::parse("không"), None);
    }

    #[test]
    fn knowledge_quotes_fts_syntax_tokens() {
        let conn = migrated();
        index_document(&conn, "doc_q", 1, "Lore", "kiếm khí rít trong gió").expect("index");
        // Token cú pháp FTS bị quote nên không thể làm câu lệnh lỗi; token lạ chỉ đơn
        // giản là không khớp.
        let hits = retrieve(
            &conn,
            "* NEAR( \"kiếm\" -",
            &player_scope(),
            &RetrievalBudget::default(),
        )
        .expect("cú pháp FTS không được làm lỗi");
        assert!(hits.len() <= 1);

        let quoted_ok = retrieve(
            &conn,
            "kiếm khí",
            &player_scope(),
            &RetrievalBudget::default(),
        )
        .expect("retrieve");
        assert_eq!(quoted_ok.len(), 1);
    }

    #[test]
    fn knowledge_prompt_block_is_empty_without_hits() {
        assert!(describe_hits_for_prompt(&[]).is_empty());
    }

    #[test]
    fn knowledge_prompt_block_renders_hits() {
        let conn = migrated();
        index_document(
            &conn,
            "doc_p",
            1,
            "Thanh Phong Trấn",
            "sương mù phủ kín con đường",
        )
        .expect("index");
        let hits = retrieve(
            &conn,
            "sương mù",
            &PerspectiveScope::for_player(vec!["player".to_string()]),
            &RetrievalBudget::default(),
        )
        .expect("retrieve");
        assert_eq!(hits.len(), 1);

        let block = describe_hits_for_prompt(&hits);
        assert!(block.starts_with(KNOWLEDGE_PROMPT_HEADER));
        assert!(block.contains("document:doc_p"));
        assert!(block.contains("Thanh Phong Trấn"));
        assert!(block.contains("sương mù"));
    }

    #[test]
    fn knowledge_default_budget_recalls_generously() {
        // Yêu cầu người dùng: RAG phải lấy nhiều hơn con số 6/12 cũ.
        let budget = RetrievalBudget::default();
        assert_eq!(budget.max_hits, DEFAULT_RETRIEVAL_MAX_HITS);
        assert!(budget.max_hits > 12);
        assert!(budget.max_chars >= DEFAULT_RETRIEVAL_BUDGET_CHARS);
    }

    #[test]
    fn knowledge_prompt_snippet_is_capped() {
        let long_body = "kiếm ".repeat(400);
        let conn = migrated();
        index_document(&conn, "doc_long", 1, "Bí Kíp", &long_body).expect("index");
        let hits = retrieve(
            &conn,
            "kiếm",
            &PerspectiveScope::for_player(vec!["player".to_string()]),
            &RetrievalBudget::default(),
        )
        .expect("retrieve");
        let block = describe_hits_for_prompt(&hits);
        // Header + 1 dòng; mỗi dòng bị chặn ở MAX_PROMPT_SNIPPET_CHARS ký tự snippet.
        assert!(block.chars().count() < 1_500);
        assert!(block.contains('…'));
    }
}
