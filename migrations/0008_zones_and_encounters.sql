-- 0008: Vùng nguy hiểm, hazard và threat (`.plan/17`, T54/T55).
--
-- `danger_class` được lưu tường minh để save cũ vẫn đọc được sau khi đổi ngưỡng phân
-- loại; giá trị được backfill từ `danger_level` theo `zone_policy_v1`
-- (0 = safe, 1..4 = mixed, >= 5 = dangerous).

ALTER TABLE locations ADD COLUMN danger_class TEXT;
ALTER TABLE world_locations_by_revision ADD COLUMN danger_class TEXT;

UPDATE locations
SET danger_class = CASE
    WHEN danger_level <= 0 THEN 'safe'
    WHEN danger_level < 5 THEN 'mixed'
    ELSE 'dangerous'
END
WHERE danger_class IS NULL;

UPDATE world_locations_by_revision
SET danger_class = CASE
    WHEN danger_level <= 0 THEN 'safe'
    WHEN danger_level < 5 THEN 'mixed'
    ELSE 'dangerous'
END
WHERE danger_class IS NULL;

INSERT OR IGNORE INTO world_settings (setting_key, setting_value)
VALUES ('danger_policy_version', 'zone_policy_v1');

-- Cơ hội khám phá đã đánh giá. Ghi lại roll + seed để retry/tải lại/đổi API không roll lại.
CREATE TABLE IF NOT EXISTS encounter_opportunities (
    revision INTEGER NOT NULL,
    opportunity_id TEXT NOT NULL,
    location_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    exploration_sequence INTEGER NOT NULL CHECK (exploration_sequence >= 0),
    world_seed INTEGER NOT NULL,
    roll INTEGER CHECK (roll IS NULL OR (roll >= 0 AND roll < 10000)),
    triggered INTEGER NOT NULL CHECK (triggered IN (0, 1)),
    policy_version TEXT NOT NULL,
    PRIMARY KEY (revision, opportunity_id)
);

CREATE INDEX IF NOT EXISTS idx_encounter_opportunities_location
    ON encounter_opportunities (location_id, exploration_sequence);

-- Hazard có dấu hiệu quan sát được; không bao giờ giết ngay khi bước vào.
CREATE TABLE IF NOT EXISTS hazards (
    hazard_id TEXT PRIMARY KEY,
    location_id TEXT NOT NULL,
    trigger_kind TEXT NOT NULL,
    threshold INTEGER NOT NULL,
    observable_sign TEXT NOT NULL CHECK (length(trim(observable_sign)) > 0),
    damage INTEGER NOT NULL CHECK (damage >= 0),
    policy_version TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_hazards_location ON hazards (location_id);

-- Threat đang tồn tại trong khu. Không có nguy hiểm mới thì không xóa threat cũ.
CREATE TABLE IF NOT EXISTS threat_instances (
    threat_id TEXT PRIMARY KEY,
    location_id TEXT NOT NULL,
    source_entity_id TEXT,
    power_level INTEGER NOT NULL CHECK (power_level >= 0),
    is_active INTEGER NOT NULL CHECK (is_active IN (0, 1)),
    spawned_at_revision INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_threat_instances_location
    ON threat_instances (location_id, is_active);
