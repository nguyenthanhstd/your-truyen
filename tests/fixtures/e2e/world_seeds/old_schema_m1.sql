-- old_schema_m1.sql
-- Standalone Milestone 1 (schema 0001) SQLite fixture for GL05 / S10 append-only migration upgrade E2E tests.
-- Matches migrations/0001_core_and_turn_commit.sql (19 tables) with a valid committed Turn 1 (revision = 2, turn_counter = 1).

PRAGMA foreign_keys = ON;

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

CREATE TABLE IF NOT EXISTS save_revisions (
    revision INTEGER PRIMARY KEY NOT NULL,
    committed_at TEXT NOT NULL,
    request_id TEXT,
    turn_id INTEGER,
    summary TEXT
);

CREATE TABLE IF NOT EXISTS entities (
    entity_id TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    is_active INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS locations (
    location_id TEXT PRIMARY KEY NOT NULL REFERENCES entities(entity_id),
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    danger_level INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS location_edges (
    from_location_id TEXT NOT NULL REFERENCES locations(location_id),
    to_location_id TEXT NOT NULL REFERENCES locations(location_id),
    travel_time_ms INTEGER NOT NULL DEFAULT 1000,
    is_bidirectional INTEGER NOT NULL DEFAULT 1,
    description TEXT,
    PRIMARY KEY (from_location_id, to_location_id)
);

CREATE TABLE IF NOT EXISTS characters (
    character_id TEXT PRIMARY KEY NOT NULL REFERENCES entities(entity_id),
    role TEXT NOT NULL,
    location_id TEXT NOT NULL REFERENCES locations(location_id),
    actual_life_state TEXT NOT NULL,
    known_life_status TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS character_stats (
    character_id TEXT PRIMARY KEY NOT NULL REFERENCES characters(character_id),
    hp INTEGER NOT NULL,
    max_hp INTEGER NOT NULL,
    qi INTEGER NOT NULL,
    max_qi INTEGER NOT NULL,
    stamina INTEGER NOT NULL,
    max_stamina INTEGER NOT NULL,
    physical_atk INTEGER NOT NULL,
    spiritual_atk INTEGER NOT NULL,
    physical_def INTEGER NOT NULL,
    spiritual_def INTEGER NOT NULL,
    speed INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS documents (
    document_id TEXT PRIMARY KEY NOT NULL,
    path TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    content TEXT NOT NULL,
    sha256 TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS entity_documents (
    entity_id TEXT NOT NULL REFERENCES entities(entity_id),
    document_id TEXT NOT NULL REFERENCES documents(document_id),
    PRIMARY KEY (entity_id, document_id)
);

CREATE TABLE IF NOT EXISTS requests (
    request_id TEXT PRIMARY KEY NOT NULL,
    save_id TEXT NOT NULL REFERENCES save_meta(save_id),
    input_fingerprint BLOB NOT NULL,
    request_kind TEXT NOT NULL,
    expected_base_revision INTEGER NOT NULL,
    status TEXT NOT NULL,
    committed_revision INTEGER,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS turn_attempts (
    attempt_id TEXT PRIMARY KEY NOT NULL,
    request_id TEXT NOT NULL REFERENCES requests(request_id),
    turn_id INTEGER NOT NULL,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS ai_exchanges (
    exchange_id TEXT PRIMARY KEY NOT NULL,
    attempt_id TEXT NOT NULL REFERENCES turn_attempts(attempt_id),
    round_number INTEGER NOT NULL,
    request_payload TEXT NOT NULL,
    response_payload TEXT NOT NULL,
    token_count INTEGER,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS turn_commits (
    turn_id INTEGER PRIMARY KEY NOT NULL,
    revision_before INTEGER NOT NULL,
    revision_after INTEGER NOT NULL,
    request_id TEXT NOT NULL REFERENCES requests(request_id),
    committed_at TEXT NOT NULL,
    canonical_receipt_json TEXT NOT NULL,
    canonical_patch_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS messages (
    message_id TEXT PRIMARY KEY NOT NULL,
    turn_id INTEGER NOT NULL REFERENCES turn_commits(turn_id),
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS input_segments (
    segment_id TEXT PRIMARY KEY NOT NULL,
    request_id TEXT NOT NULL REFERENCES requests(request_id),
    ordinal INTEGER NOT NULL,
    kind TEXT NOT NULL,
    actor_id TEXT,
    channel TEXT,
    text TEXT NOT NULL,
    origin TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS narrative_blocks (
    block_id TEXT PRIMARY KEY NOT NULL,
    turn_id INTEGER NOT NULL REFERENCES turn_commits(turn_id),
    ordinal INTEGER NOT NULL,
    kind TEXT NOT NULL,
    text TEXT NOT NULL,
    reader_visibility TEXT NOT NULL,
    epistemic_status TEXT NOT NULL,
    known_by_entities_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS events (
    event_id TEXT PRIMARY KEY NOT NULL,
    turn_id INTEGER NOT NULL REFERENCES turn_commits(turn_id),
    ordinal INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS event_entities (
    event_id TEXT NOT NULL REFERENCES events(event_id),
    entity_id TEXT NOT NULL REFERENCES entities(entity_id),
    role TEXT NOT NULL,
    PRIMARY KEY (event_id, entity_id, role)
);

-- Seed data (M1 save at revision 2, turn_counter 1)
INSERT OR IGNORE INTO save_meta (
    save_id, schema_version, revision, turn_counter,
    created_at, updated_at, lineage_root_id,
    parent_save_id, parent_revision, parent_turn_id,
    branch_kind, branch_note
) VALUES (
    'save_old_m1_001', 1, 2, 1,
    '2026-01-01T00:00:00Z', '2026-01-01T00:05:00Z', 'save_old_m1_001',
    NULL, NULL, NULL,
    'root', 'Hạt giống M1 cũ để kiểm thử nâng cấp schema'
);

INSERT OR IGNORE INTO world_settings (setting_key, setting_value) VALUES
    ('tone', 'xianxia'),
    ('content_profile', 'standard'),
    ('game_time_ms', '3000'),
    ('world_seed', '1234567890123456789'),
    ('rng_algorithm_version', '1'),
    ('narration_perspective', 'second_person');

INSERT OR IGNORE INTO save_revisions (revision, committed_at, request_id, turn_id, summary) VALUES
    (1, '2026-01-01T00:00:00Z', NULL, NULL, 'Khởi tạo thế giới M1'),
    (2, '2026-01-01T00:05:00Z', 'req_m1_turn_001', 1, 'Di chuyển từ Sơn Môn sang Ngoại Viện');

INSERT OR IGNORE INTO entities (entity_id, kind, name, description, is_active) VALUES
    ('player_1', 'character', 'Lâm Phong', 'Nhân vật người chơi', 1),
    ('npc_002', 'character', 'Đệ tử trực cổng 002', 'Đệ tử ngoại môn trực cổng tại Ngoại Viện', 1),
    ('loc_sect_gate', 'location', 'Sơn Môn', 'Cổng chính dẫn vào Thanh Vân Tông', 1),
    ('loc_outer_courtyard', 'location', 'Ngoại Viện', 'Khuôn viên ngoại viện của Thanh Vân Tông', 1),
    ('doc_loc_sect_gate', 'document', 'Tài liệu Sơn Môn', 'Mô tả Sơn Môn', 1),
    ('doc_loc_outer_courtyard', 'document', 'Tài liệu Ngoại Viện', 'Mô tả Ngoại Viện', 1),
    ('doc_player_status', 'document', 'Trạng thái người chơi', 'Bản ghi trạng thái Lâm Phong', 1),
    ('doc_npc_002', 'document', 'Hồ sơ Đệ tử 002', 'Bản ghi hồ sơ đệ tử trực cổng', 1);

INSERT OR IGNORE INTO locations (location_id, name, description, danger_level) VALUES
    ('loc_sect_gate', 'Sơn Môn', 'Cổng chính dẫn vào Thanh Vân Tông. Bậc đá ngàn cấp phủ rêu phong, hai bên trụ đá khắc đại tự cổ kính.', 0),
    ('loc_outer_courtyard', 'Ngoại Viện', 'Khuôn viên ngoại viện rộng rãi, nơi các đệ tử ngoại môn sinh hoạt và luyện công.', 0);

INSERT OR IGNORE INTO location_edges (from_location_id, to_location_id, travel_time_ms, is_bidirectional, description) VALUES
    ('loc_sect_gate', 'loc_outer_courtyard', 3000, 1, 'Đường bậc đá dẫn từ Sơn Môn vào Ngoại Viện'),
    ('loc_outer_courtyard', 'loc_sect_gate', 3000, 1, 'Đường bậc đá dẫn từ Ngoại Viện ra Sơn Môn');

INSERT OR IGNORE INTO characters (character_id, role, location_id, actual_life_state, known_life_status) VALUES
    ('player_1', 'player', 'loc_outer_courtyard', 'alive', 'alive'),
    ('npc_002', 'npc', 'loc_outer_courtyard', 'alive', 'alive');

INSERT OR IGNORE INTO character_stats (
    character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
    physical_atk, spiritual_atk, physical_def, spiritual_def, speed
) VALUES
    ('player_1', 90, 100, 40, 50, 80, 100, 12, 10, 8, 6, 10),
    ('npc_002', 100, 100, 50, 50, 100, 100, 10, 10, 10, 10, 10);

INSERT OR IGNORE INTO documents (document_id, path, title, content, sha256) VALUES
    ('doc_loc_sect_gate', 'world/locations/loc_sect_gate.md', 'Sơn Môn',
     '# Sơn Môn' || char(10) || 'Cổng chính dẫn vào Thanh Vân Tông. Bậc đá ngàn cấp phủ rêu phong, hai bên trụ đá khắc đại tự cổ kính.',
     '89c1049ae2b86226c3ffef96bb8c21f64bf7c8da192ce565528d7939e6469a03'),
    ('doc_loc_outer_courtyard', 'world/locations/loc_outer_courtyard.md', 'Ngoại Viện',
     '# Ngoại Viện' || char(10) || 'Khuôn viên ngoại viện rộng rãi, nơi các đệ tử ngoại môn sinh hoạt và luyện công.',
     '1e70c764fecce20b6549837910f3b65ced1a90f47817726e0bd11d80d2bc4c0f'),
    ('doc_player_status', 'world/player/status.md', 'Trạng thái nhân vật',
     '# Nhân vật' || char(10) || 'HP: 90/100' || char(10) || 'Qi: 40/50' || char(10) || 'Vị trí: Sơn Môn',
     'ce18937c01e242c5c35c5057accb2cb5e372fa16708263845d7c70978935fd92'),
    ('doc_npc_002', 'world/npcs/npc_002.md', 'Hồ sơ Đệ tử 002',
     '# Đệ tử 002' || char(10) || 'Đệ tử ngoại môn trực cổng tại Ngoại Viện. Có trách nhiệm hướng dẫn đồng môn.',
     '27073f1e2c9a5c52e8b2f3d76ebee562b19645c06c2af2a48b7c7e6333f57526');

INSERT OR IGNORE INTO entity_documents (entity_id, document_id) VALUES
    ('loc_sect_gate', 'doc_loc_sect_gate'),
    ('loc_outer_courtyard', 'doc_loc_outer_courtyard'),
    ('player_1', 'doc_player_status'),
    ('npc_002', 'doc_npc_002');

INSERT OR IGNORE INTO requests (
    request_id, save_id, input_fingerprint, request_kind,
    expected_base_revision, status, committed_revision, created_at
) VALUES (
    'req_m1_turn_001', 'save_old_m1_001', X'0102030405060708', 'gameplay',
    1, 'committed', 2, '2026-01-01T00:05:00Z'
);

INSERT OR IGNORE INTO turn_attempts (attempt_id, request_id, turn_id, status, created_at) VALUES
    ('att_m1_turn_001', 'req_m1_turn_001', 1, 'committed', '2026-01-01T00:05:00Z');

INSERT OR IGNORE INTO ai_exchanges (
    exchange_id, attempt_id, round_number, request_payload, response_payload, token_count, created_at
) VALUES (
    'ex_m1_turn_001_r1', 'att_m1_turn_001', 1,
    '{"loop_flag":"loop_1","action":"Đi tới Ngoại Viện"}',
    '{"protocol_version":2,"type":"final_result","request_id":"req_m1_turn_001","loop_flag":"loop_1","base_revision":1}',
    512, '2026-01-01T00:05:00Z'
);

INSERT OR IGNORE INTO turn_commits (
    turn_id, revision_before, revision_after, request_id, committed_at,
    canonical_receipt_json, canonical_patch_json
) VALUES (
    1, 1, 2, 'req_m1_turn_001', '2026-01-01T00:05:00Z',
    '{"elapsed_game_ms":3000,"effects":[{"cause":"n1","ordinal":0,"atom":"MoveCharacter(player_1,loc_sect_gate,loc_outer_courtyard)"}]}',
    '{"move":{"character_id":"player_1","to_location_id":"loc_outer_courtyard"}}'
);

INSERT OR IGNORE INTO messages (message_id, turn_id, role, content, created_at) VALUES
    ('msg_m1_u1', 1, 'user', 'Đi tới Ngoại Viện', '2026-01-01T00:05:00Z'),
    ('msg_m1_a1', 1, 'assistant', 'Ngươi rời khỏi Sơn Môn, men theo bậc đá tiến vào Ngoại Viện.', '2026-01-01T00:05:00Z');

INSERT OR IGNORE INTO input_segments (
    segment_id, request_id, ordinal, kind, actor_id, channel, text, origin
) VALUES (
    'seg_m1_1', 'req_m1_turn_001', 0, 'action', 'player_1', NULL, 'Đi tới Ngoại Viện', 'auto_detected'
);

INSERT OR IGNORE INTO narrative_blocks (
    block_id, turn_id, ordinal, kind, text, reader_visibility, epistemic_status, known_by_entities_json
) VALUES (
    'blk_m1_1', 1, 0, 'action',
    'Ngươi rời khỏi Sơn Môn, men theo bậc đá tiến vào Ngoại Viện. Trước sân đã thấy đệ tử 002 đứng chờ.',
    'player_scene', 'fact', '["player_1"]'
);

INSERT OR IGNORE INTO events (event_id, turn_id, ordinal, event_type, payload_json, created_at) VALUES (
    'ev_m1_move_1', 1, 0, 'character_moved',
    '{"character_id":"player_1","from":"loc_sect_gate","to":"loc_outer_courtyard","elapsed_game_ms":3000}',
    '2026-01-01T00:05:00Z'
);

INSERT OR IGNORE INTO event_entities (event_id, entity_id, role) VALUES
    ('ev_m1_move_1', 'player_1', 'actor'),
    ('ev_m1_move_1', 'loc_outer_courtyard', 'destination');
