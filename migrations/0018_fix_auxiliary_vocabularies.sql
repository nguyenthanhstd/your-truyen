-- 0018: Sửa từ vựng hai bảng do 0017 khai báo sai (T65/T66).
--
-- 0017 đã áp nên **không được sửa tệp đó** (bất biến 8 — Migration Append-Only).
-- Bản 0018 dựng lại đúng hai bảng với CHECK khớp chính xác giá trị mà lớp Rust
-- thực sự ghi xuống:
--
-- * `auxiliary_outputs.reader_visibility` / `epistemic_status` phải dùng **cùng**
--   từ vựng với `narrative_blocks` (`player_scene`/`omniscient`/`restricted` và
--   `fact`/`character_belief`/`rumor`/`hypothetical`/`unknown`) vì đó là giá trị
--   `serde(rename_all = "snake_case")` của `ReaderVisibility`/`EpistemicStatus`
--   trong `src/domain/outcome.rs`. 0017 ghi `player`/`character`/`system`/`private`
--   và `inference`, tức là mọi INSERT thật đều vi phạm CHECK.
-- * `composer_segments.kind` phải dùng `SegmentKind` (thoại/hành động/suy nghĩ/
--   tự nhận diện/giả định/ngoài truyện) và `origin` phải dùng `SegmentOrigin`
--   (`user_tagged`/`auto_detected`). 0017 ghi `say`/`do`/`ask` và
--   `typed`/`recovered` — hai giá trị không tồn tại trong domain.
--
-- Bản 0018 cũng bổ sung `request_id` cho `auxiliary_outputs` (hợp đồng `.plan/05`
-- mục `auxiliary_outputs`: `request_id, status, input, typed_blocks, source_revision`).
-- Khoá chính vì thế chuyển sang `(request_id, output_id)`: hai truy vấn giả định /
-- ngoài truyện khác nhau ở **cùng** revision (không bump revision) vẫn phân biệt
-- được, và mọi block của một truy vấn tra được theo request.
--
-- Bảng của 0017 luôn rỗng ở thời điểm này (chưa có mã nào ghi vào), nên dựng lại
-- không mất dữ liệu; vẫn giữ lại chỉ mục để tra cứu theo revision/turn.

DROP TABLE IF EXISTS auxiliary_outputs;
DROP TABLE IF EXISTS composer_segments;

CREATE TABLE auxiliary_outputs (
    request_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    output_id TEXT NOT NULL,
    turn_id INTEGER,
    block_id TEXT,
    kind TEXT NOT NULL
        CHECK (kind IN ('scene', 'action', 'dialogue', 'thought', 'inference', 'hypothetical')),
    ordinal INTEGER NOT NULL DEFAULT 0 CHECK (ordinal >= 0),
    speaker_id TEXT,
    text TEXT NOT NULL,
    reader_visibility TEXT NOT NULL DEFAULT 'player_scene'
        CHECK (reader_visibility IN ('player_scene', 'omniscient', 'restricted')),
    epistemic_status TEXT NOT NULL DEFAULT 'fact'
        CHECK (epistemic_status IN ('fact', 'character_belief', 'rumor', 'hypothetical', 'unknown')),
    known_by_json TEXT NOT NULL DEFAULT '[]',
    body_lower TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (request_id, output_id)
);

CREATE INDEX idx_auxiliary_outputs_request
    ON auxiliary_outputs (request_id, ordinal);

CREATE INDEX idx_auxiliary_outputs_turn
    ON auxiliary_outputs (revision, turn_id, ordinal);

CREATE INDEX idx_auxiliary_outputs_visibility
    ON auxiliary_outputs (revision, reader_visibility);

CREATE TABLE composer_segments (
    segment_id TEXT PRIMARY KEY,
    request_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
    kind TEXT NOT NULL
        CHECK (kind IN ('auto_detect', 'action', 'dialogue', 'thought', 'inference', 'hypothetical',
                        'out_of_story')),
    actor_id TEXT,
    target_id TEXT,
    channel TEXT,
    text TEXT NOT NULL,
    origin TEXT NOT NULL DEFAULT 'user_tagged'
        CHECK (origin IN ('user_tagged', 'auto_detected'))
);

CREATE INDEX idx_composer_segments_request
    ON composer_segments (request_id, ordinal);
