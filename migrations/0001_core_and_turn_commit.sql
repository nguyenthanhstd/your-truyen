-- 0001_core_and_turn_commit.sql
-- 19 core tables for Milestone 1 (Move turn) and save branch lineage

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
