-- 0014: Scheduler thời gian trong truyện (`.plan/17`, T63/T64).
--
-- Mọi mốc là `game_time_ms` — đồng hồ **trong truyện**, không phải đồng hồ máy. Nhờ
-- vậy fixture A/B/C/D cho cùng receipt bất kể JSON đổi thứ tự hay người chơi tải lại
-- save sau nhiều ngày.
--
-- `timeline_events` là hàng đợi sự kiện đã lên lịch; `timeline_reservations` giữ chỗ
-- tài nguyên (thể lực, linh khí, vật phẩm) để hai action không tiêu cùng một lượt.

CREATE TABLE IF NOT EXISTS timeline_events (
    revision INTEGER NOT NULL,
    event_uid TEXT NOT NULL,
    game_time_ms INTEGER NOT NULL,
    phase INTEGER NOT NULL CHECK (phase >= 0),
    actor_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('cast', 'move', 'attack', 'effect', 'interrupt', 'tick')),
    payload_json TEXT NOT NULL DEFAULT '{}',
    causality_id TEXT,
    policy_version TEXT NOT NULL DEFAULT 'timeline_policy_v1',
    PRIMARY KEY (revision, event_uid)
);

CREATE INDEX IF NOT EXISTS idx_timeline_events_order
    ON timeline_events (revision, game_time_ms, phase, event_uid);

CREATE TABLE IF NOT EXISTS timeline_reservations (
    revision INTEGER NOT NULL,
    reservation_id TEXT NOT NULL,
    owner_actor_id TEXT NOT NULL,
    resource TEXT NOT NULL CHECK (resource IN ('stamina', 'qi', 'hp', 'item', 'slot')),
    resource_key TEXT NOT NULL DEFAULT '',
    amount INTEGER NOT NULL CHECK (amount >= 0),
    start_game_time_ms INTEGER NOT NULL,
    end_game_time_ms INTEGER NOT NULL,
    is_released INTEGER NOT NULL CHECK (is_released IN (0, 1)),
    PRIMARY KEY (revision, reservation_id)
);

CREATE INDEX IF NOT EXISTS idx_timeline_reservations_window
    ON timeline_reservations (revision, owner_actor_id, is_released);

-- Kế hoạch đang chờ người chơi quyết định (checkpoint trả quyền). Phải serialize được
-- node/reservation/timer để tải lại save vẫn tiếp tục đúng việc đang dở.
CREATE TABLE IF NOT EXISTS pending_plans (
    revision INTEGER NOT NULL,
    plan_id TEXT NOT NULL,
    scene_id TEXT NOT NULL DEFAULT '',
    paused_at_node_id TEXT,
    plan_json TEXT NOT NULL,
    reason TEXT NOT NULL DEFAULT '',
    created_at_game_time_ms INTEGER NOT NULL DEFAULT 0,
    policy_version TEXT NOT NULL DEFAULT 'plan_policy_v1',
    PRIMARY KEY (revision, plan_id)
);

CREATE INDEX IF NOT EXISTS idx_pending_plans_scene
    ON pending_plans (revision, scene_id);
