-- 0005_quests.sql
-- Append-only migration cho T25: tiến trình nhiệm vụ theo revision và quỹ hệ thống
-- (chủ tài khoản tiền trao thưởng nhiệm vụ). KHÔNG sửa các file migration trước.

CREATE TABLE IF NOT EXISTS quests (
    revision INTEGER NOT NULL,
    quest_id TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('not_started', 'active', 'ready_to_turn_in', 'completed', 'failed')),
    step INTEGER NOT NULL CHECK (step >= 1),
    PRIMARY KEY (revision, quest_id)
);

-- Quỹ hệ thống: entity "phi nhân vật" để TransferCurrency thưởng có nguồn hợp lệ.
-- Không phải character nên không xuất hiện trong Characters/NPC của snapshot.
INSERT OR IGNORE INTO entities (entity_id, kind, name, description, is_active)
VALUES ('entity_system_treasury', 'system', 'Quỹ Hệ Thống', 'Nguồn tài nguyên của thế giới (thưởng nhiệm vụ, sự kiện).', 1);
