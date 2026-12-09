-- 0009: Hồ sơ nhân vật có kiểu (`.plan/24`, T44).
--
-- Số đo lưu dạng **số nguyên** (`height_mm`, `weight_g`) nên không thể sinh `NaN`/`Infinity`
-- hay tràn số thực. `NULL` = "chưa nhập", khác hẳn `0` — đúng yêu cầu nghiệm thu T44.
-- Bảng `*_by_revision` giữ ảnh chụp theo từng revision để tua lại/so sánh không đọc dữ liệu sống.

CREATE TABLE IF NOT EXISTS character_profiles (
    character_id TEXT PRIMARY KEY REFERENCES characters (character_id),
    height_mm INTEGER CHECK (height_mm IS NULL OR (height_mm >= 0 AND height_mm <= 5000)),
    weight_g INTEGER CHECK (weight_g IS NULL OR (weight_g >= 0 AND weight_g <= 1000000)),
    physique TEXT,
    personality TEXT,
    origin TEXT,
    background TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS character_profiles_by_revision (
    revision INTEGER NOT NULL,
    character_id TEXT NOT NULL,
    height_mm INTEGER,
    weight_g INTEGER,
    physique TEXT,
    personality TEXT,
    origin TEXT,
    background TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (revision, character_id)
);

CREATE INDEX IF NOT EXISTS idx_character_profiles_by_revision_character
    ON character_profiles_by_revision (character_id, revision);

-- Backfill hồ sơ tối thiểu cho nhân vật đã có để UI không phải xử lý "chưa có hồ sơ".
INSERT OR IGNORE INTO character_profiles (character_id, background, updated_at)
SELECT character_id, '', '1970-01-01T00:00:00Z'
FROM characters;
