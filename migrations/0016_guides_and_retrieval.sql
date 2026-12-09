-- 0016: Guide runtime, retrieval và claim (`.plan/17`, T57/T58).
--
-- `guide_resources` là **nguồn sống** của README/AGENT runtime. Export Markdown chỉ là
-- ảnh dẫn xuất: khi guide đổi, `source_revision` tăng nên prompt luôn nạp bản mới và
-- không phụ thuộc một tệp export cũ đã stale.
--
-- FTS: tokenizer `unicode61` của SQLite **chỉ** gập ASCII, nên `body_lower` được Rust
-- ghi sẵn bằng `unicode_lower` (xem `storage::fts_search`). Truy vấn cũng hạ chữ ở
-- Rust trước khi khớp — nhờ vậy `SƯƠNG` tìm được `sương` mà không cần trigger SQL.

CREATE TABLE IF NOT EXISTS guide_resources (
    guide_id TEXT PRIMARY KEY,
    path TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL,
    source_revision INTEGER NOT NULL DEFAULT 0,
    sha256 TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_guide_resources_revision
    ON guide_resources (source_revision DESC);

CREATE TABLE IF NOT EXISTS guide_links (
    guide_id TEXT NOT NULL,
    target_kind TEXT NOT NULL CHECK (target_kind IN ('document', 'event', 'claim', 'entity', 'guide')),
    target_id TEXT NOT NULL,
    PRIMARY KEY (guide_id, target_kind, target_id)
);

-- Claim = phát biểu có thể đúng/sai và có người tin. Tách khỏi `documents` để lời đồn
-- không bị đọc như fact: `epistemic_status` quyết định có được nạp vào context không.
CREATE TABLE IF NOT EXISTS claims (
    revision INTEGER NOT NULL,
    claim_id TEXT NOT NULL,
    subject_id TEXT NOT NULL,
    predicate TEXT NOT NULL,
    object_text TEXT NOT NULL DEFAULT '',
    epistemic_status TEXT NOT NULL CHECK (epistemic_status IN ('fact', 'inference', 'rumor', 'hypothetical')),
    source_event_id TEXT,
    known_by_json TEXT NOT NULL DEFAULT '[]',
    content_hash TEXT NOT NULL DEFAULT '',
    body_lower TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (revision, claim_id)
);

CREATE INDEX IF NOT EXISTS idx_claims_subject ON claims (revision, subject_id);

CREATE VIRTUAL TABLE IF NOT EXISTS documents_fts USING fts5 (
    document_id UNINDEXED,
    revision UNINDEXED,
    title,
    body_lower,
    tokenize = 'unicode61'
);

CREATE VIRTUAL TABLE IF NOT EXISTS events_fts USING fts5 (
    event_id UNINDEXED,
    revision UNINDEXED,
    event_type,
    body_lower,
    tokenize = 'unicode61'
);

CREATE VIRTUAL TABLE IF NOT EXISTS claims_fts USING fts5 (
    claim_id UNINDEXED,
    revision UNINDEXED,
    subject_id UNINDEXED,
    body_lower,
    tokenize = 'unicode61'
);
