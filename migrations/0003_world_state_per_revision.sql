-- 0003_world_state_per_revision.sql
-- Append-only: chụp trạng thái thế giới theo từng revision để đọc snapshot tại
-- `base_revision` (sửa khiếm khuyết C3 — snapshot phải bất biến theo revision, không
-- đọc trạng thái hiện tại).
--
-- Compiled-in (Cargo feature `bundled-migrations`): writer ghi các bảng này ngay trong
-- cùng transaction commit; reader lấy snapshot tại `revision` yêu cầu từ đây.

CREATE TABLE IF NOT EXISTS world_locations_by_revision (
    revision INTEGER NOT NULL,
    location_id TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    danger_level INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (revision, location_id)
);

CREATE TABLE IF NOT EXISTS world_edges_by_revision (
    revision INTEGER NOT NULL,
    from_location_id TEXT NOT NULL,
    to_location_id TEXT NOT NULL,
    travel_time_ms INTEGER NOT NULL,
    is_bidirectional INTEGER NOT NULL,
    description TEXT,
    PRIMARY KEY (revision, from_location_id, to_location_id)
);

CREATE TABLE IF NOT EXISTS characters_by_revision (
    revision INTEGER NOT NULL,
    character_id TEXT NOT NULL,
    role TEXT NOT NULL,
    location_id TEXT NOT NULL,
    actual_life_state TEXT NOT NULL,
    known_life_status TEXT NOT NULL,
    age_at_creation INTEGER,
    PRIMARY KEY (revision, character_id)
);

CREATE TABLE IF NOT EXISTS character_stats_by_revision (
    revision INTEGER NOT NULL,
    character_id TEXT NOT NULL,
    hp INTEGER NOT NULL,
    max_hp INTEGER NOT NULL,
    qi INTEGER NOT NULL,
    max_qi INTEGER NOT NULL,
    stamina INTEGER NOT NULL,
    max_stamina INTEGER NOT NULL,
    attack INTEGER NOT NULL,
    defense INTEGER NOT NULL,
    accuracy INTEGER NOT NULL,
    evasion INTEGER NOT NULL,
    cultivation_progress INTEGER NOT NULL,
    PRIMARY KEY (revision, character_id)
);

CREATE TABLE IF NOT EXISTS documents_by_revision (
    revision INTEGER NOT NULL,
    path TEXT NOT NULL,
    content TEXT NOT NULL,
    PRIMARY KEY (revision, path)
);

CREATE INDEX IF NOT EXISTS idx_characters_by_revision ON characters_by_revision(revision);
CREATE INDEX IF NOT EXISTS idx_stats_by_revision ON character_stats_by_revision(revision);
