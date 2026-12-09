-- 0017: Typed block đầu ra phụ và segment composer (`.plan/17`, T65/T66/T67).
--
-- `auxiliary_outputs` giữ block **đã validate** tách khỏi `narrative_blocks` gốc để
-- sửa/đổi visibility không phải rewrite bảng lớn. `reader_visibility` +
-- `epistemic_status` ở đây là **cùng** nguồn quyết định với `narrative_blocks`: search
-- và export phải lọc theo hai cột này, không dựa vào việc block đã được render.
--
-- `input_segments` đã có từ `0002`; phần bổ sung ở đây là tag composer (speaker,
-- target, intent) để chip không tự gửi và thought không thành thoại công khai.

CREATE TABLE IF NOT EXISTS auxiliary_outputs (
    revision INTEGER NOT NULL,
    output_id TEXT NOT NULL,
    turn_id INTEGER,
    block_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('scene', 'action', 'dialogue', 'thought', 'inference', 'hypothetical')),
    ordinal INTEGER NOT NULL DEFAULT 0 CHECK (ordinal >= 0),
    speaker_id TEXT,
    text TEXT NOT NULL,
    reader_visibility TEXT NOT NULL DEFAULT 'player'
        CHECK (reader_visibility IN ('player', 'character', 'system', 'private')),
    epistemic_status TEXT NOT NULL DEFAULT 'fact'
        CHECK (epistemic_status IN ('fact', 'inference', 'rumor', 'hypothetical')),
    known_by_json TEXT NOT NULL DEFAULT '[]',
    body_lower TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (revision, output_id)
);

CREATE INDEX IF NOT EXISTS idx_auxiliary_outputs_turn
    ON auxiliary_outputs (revision, turn_id, ordinal);

CREATE INDEX IF NOT EXISTS idx_auxiliary_outputs_visibility
    ON auxiliary_outputs (revision, reader_visibility);

CREATE TABLE IF NOT EXISTS composer_segments (
    segment_id TEXT PRIMARY KEY,
    request_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
    kind TEXT NOT NULL CHECK (kind IN ('say', 'do', 'think', 'ask')),
    actor_id TEXT,
    target_id TEXT,
    channel TEXT,
    text TEXT NOT NULL,
    origin TEXT NOT NULL DEFAULT 'typed'
        CHECK (origin IN ('typed', 'recovered', 'auto_detected'))
);

CREATE INDEX IF NOT EXISTS idx_composer_segments_request
    ON composer_segments (request_id, ordinal);
