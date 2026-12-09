-- 0010: Attempt journal, recovery và retention trace (`.plan/24`, T29).
--
-- Mục tiêu: mọi lượt gọi AI đều để lại dấu vết đủ để (a) tìm lại một commit đã xảy ra
-- nhưng UI không nhận được, (b) chẩn đoán vì sao một lượt hỏng, (c) dọn raw body quá
-- ngưỡng mà **không** mất truyện/receipt/idempotency/token metadata.
--
-- Nguyên tắc:
-- - `raw_body`/`normalized_body` là **cột riêng** để retention có thể `UPDATE ... = NULL`
--   mà giữ nguyên dòng exchange (round, token, hash, trạng thái).
-- - `normalization_steps` chỉ lưu **mã/offset/hash**, không bao giờ lưu nội dung — tránh
--   rò rỉ secret hoặc nội dung người chơi vào log.
-- - `attempt_journal` là bản ghi nhẹ luôn tồn tại kể cả khi exchange bị dọn, nên
--   `interrupted` vẫn tra được sau retention.

-- 1. Mở rộng `ai_exchanges` bằng các cột tách raw/normalized + hash + trạng thái.
ALTER TABLE ai_exchanges ADD COLUMN normalized_body TEXT;
ALTER TABLE ai_exchanges ADD COLUMN raw_body_sha256 TEXT;
ALTER TABLE ai_exchanges ADD COLUMN normalized_body_sha256 TEXT;
ALTER TABLE ai_exchanges ADD COLUMN normalization_steps_json TEXT;
ALTER TABLE ai_exchanges ADD COLUMN request_kind TEXT;
ALTER TABLE ai_exchanges ADD COLUMN status TEXT NOT NULL DEFAULT 'ok';
ALTER TABLE ai_exchanges ADD COLUMN error_code TEXT;
ALTER TABLE ai_exchanges ADD COLUMN raw_body_bytes INTEGER NOT NULL DEFAULT 0;

-- 2. Mở rộng `turn_attempts` để phân biệt lượt đang chạy / hỏng / bị ngắt.
ALTER TABLE turn_attempts ADD COLUMN request_kind TEXT;
ALTER TABLE turn_attempts ADD COLUMN finished_at TEXT;
ALTER TABLE turn_attempts ADD COLUMN error_code TEXT;
ALTER TABLE turn_attempts ADD COLUMN error_message TEXT;
ALTER TABLE turn_attempts ADD COLUMN exchange_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE turn_attempts ADD COLUMN total_tokens INTEGER NOT NULL DEFAULT 0;

-- 3. Journal nhẹ: một dòng cho mỗi attempt, **không** chứa payload.
--    Tồn tại độc lập với `ai_exchanges` nên retention dọn exchange vẫn tra được.
CREATE TABLE IF NOT EXISTS attempt_journal (
    attempt_id TEXT PRIMARY KEY NOT NULL,
    save_id TEXT NOT NULL,
    request_id TEXT NOT NULL,
    request_kind TEXT NOT NULL,
    status TEXT NOT NULL,
    started_at TEXT NOT NULL,
    finished_at TEXT,
    exchange_count INTEGER NOT NULL DEFAULT 0,
    total_tokens INTEGER NOT NULL DEFAULT 0,
    error_code TEXT,
    error_message TEXT,
    committed_revision INTEGER
);

CREATE INDEX IF NOT EXISTS idx_attempt_journal_save_started
    ON attempt_journal (save_id, started_at DESC);
CREATE INDEX IF NOT EXISTS idx_attempt_journal_status
    ON attempt_journal (status, started_at DESC);
CREATE INDEX IF NOT EXISTS idx_ai_exchanges_attempt_round
    ON ai_exchanges (attempt_id, round_number);
CREATE INDEX IF NOT EXISTS idx_ai_exchanges_created
    ON ai_exchanges (created_at);
