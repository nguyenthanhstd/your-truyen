-- Fixture T34: save ở schema cũ (v1) chưa có `_schema_migrations`.
--
-- Dùng để chứng minh `run_migrations` nâng cấp được save cũ mà không mất dữ liệu,
-- và `pre_migration_snapshot` chụp được bản phòng hờ trước khi nâng.
--
-- Chỉ khai báo phần tối thiểu mà một save v1 thật sự có: `save_meta` + một bảng
-- nội dung để kiểm chứng dữ liệu người dùng còn nguyên sau migration.

CREATE TABLE IF NOT EXISTS save_meta (
    save_id TEXT PRIMARY KEY NOT NULL,
    schema_version INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    turn_counter INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    lineage_root_id TEXT NOT NULL,
    parent_save_id TEXT,
    parent_revision INTEGER,
    parent_turn_id INTEGER,
    branch_kind TEXT NOT NULL,
    branch_note TEXT
);

CREATE TABLE IF NOT EXISTS world_settings (
    setting_key TEXT PRIMARY KEY NOT NULL,
    setting_value TEXT NOT NULL
);

INSERT INTO save_meta (
    save_id, schema_version, revision, turn_counter, created_at, updated_at,
    lineage_root_id, parent_save_id, parent_revision, parent_turn_id, branch_kind, branch_note
) VALUES (
    'save_old_schema_001', 1, 42, 7,
    '2025-06-01T00:00:00Z', '2025-06-01T00:00:00Z',
    'save_old_schema_001', NULL, NULL, NULL, 'root', NULL
);

INSERT INTO world_settings (setting_key, setting_value)
VALUES ('world_title', 'Truyện cũ cần nâng cấp');
