-- 0015: Năng lực, capability facts và hồ sơ phát triển (`.plan/17`, T59/T61).
--
-- Slot năng lực: mở slot **chưa chọn** thì không dùng được. Vì vậy `ability_slots`
-- tách khỏi `ability_definitions`; `ability_def_id` NULL = slot mở nhưng trống và
-- engine phải từ chối kích hoạt (test `ability_` kiểm điều này).
--
-- Capability facts giữ **nguồn** của từng khả năng (học từ đâu, chắc chắn tới đâu) để
-- không tự sinh effect ngoài engine và không lẫn lời đồn thành sự thật.

CREATE TABLE IF NOT EXISTS ability_definitions (
    ability_def_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    cost_qi INTEGER NOT NULL DEFAULT 0 CHECK (cost_qi >= 0),
    cost_stamina INTEGER NOT NULL DEFAULT 0 CHECK (cost_stamina >= 0),
    cooldown_ms INTEGER NOT NULL DEFAULT 0 CHECK (cooldown_ms >= 0),
    requires_realm TEXT,
    requires_level INTEGER NOT NULL DEFAULT 1 CHECK (requires_level >= 1),
    effects_json TEXT NOT NULL DEFAULT '[]',
    policy_version TEXT NOT NULL DEFAULT 'ability_policy_v1'
);

CREATE TABLE IF NOT EXISTS character_abilities (
    revision INTEGER NOT NULL,
    character_id TEXT NOT NULL,
    ability_def_id TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('learned', 'available', 'sealed', 'pending')),
    learned_at_game_time_ms INTEGER NOT NULL DEFAULT 0,
    cooldown_until_game_time_ms INTEGER,
    PRIMARY KEY (revision, character_id, ability_def_id)
);

CREATE INDEX IF NOT EXISTS idx_character_abilities_state
    ON character_abilities (revision, character_id, state);

CREATE TABLE IF NOT EXISTS ability_slots (
    revision INTEGER NOT NULL,
    character_id TEXT NOT NULL,
    slot_index INTEGER NOT NULL CHECK (slot_index >= 0 AND slot_index < 4),
    ability_def_id TEXT,
    is_unlocked INTEGER NOT NULL CHECK (is_unlocked IN (0, 1)),
    PRIMARY KEY (revision, character_id, slot_index)
);

CREATE TABLE IF NOT EXISTS capability_facts (
    revision INTEGER NOT NULL,
    character_id TEXT NOT NULL,
    capability_key TEXT NOT NULL,
    level INTEGER NOT NULL DEFAULT 0 CHECK (level >= 0),
    confidence TEXT NOT NULL CHECK (confidence IN ('unknown', 'rumored', 'observed', 'certain')),
    source_event_id TEXT,
    policy_version TEXT NOT NULL DEFAULT 'ability_policy_v1',
    PRIMARY KEY (revision, character_id, capability_key)
);
