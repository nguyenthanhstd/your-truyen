-- 0013: Hợp đồng và nghĩa vụ theo revision (`.plan/17`, T60).
--
-- Quan hệ xã hội đã có ở `0002` (affinity/trust/category). Bảng dưới đây bổ sung phần
-- **nghĩa vụ có điều khoản** và **vai trò chồng lấn**: một NPC có thể vừa là người
-- thân, vừa là đồng đội, vừa là chủ nợ — mỗi vai trò một dòng, không gộp.
--
-- `authority_level` **không** đồng nghĩa `trust`: chủ nợ có quyền cao nhưng trust
-- thấp là hợp lệ, nên hai cột tách rời và validator không được suy ra nhau.

CREATE TABLE IF NOT EXISTS contracts_relations (
    revision INTEGER NOT NULL,
    contract_id TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    counterparty_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('family', 'party', 'dependent', 'retainer', 'slave', 'ally', 'contract')),
    authority_level INTEGER NOT NULL DEFAULT 0 CHECK (authority_level >= 0 AND authority_level <= 100),
    obligation TEXT NOT NULL DEFAULT '',
    terms_json TEXT NOT NULL DEFAULT '{}',
    started_at_game_time_ms INTEGER NOT NULL DEFAULT 0,
    expires_at_game_time_ms INTEGER,
    is_active INTEGER NOT NULL CHECK (is_active IN (0, 1)),
    policy_version TEXT NOT NULL DEFAULT 'relationship_policy_v1',
    PRIMARY KEY (revision, contract_id)
);

CREATE INDEX IF NOT EXISTS idx_contracts_counterparty
    ON contracts_relations (revision, counterparty_id, is_active);

-- Quan sát "trạng thái sống đã biết" phải tính **chỉ** từ tập quan sát mà người xem có
-- quyền biết, cộng tuổi bằng chứng. Không đọc `characters.actual_life_state` để đổi
-- màu xanh sang vàng — đó là bất biến ở tệp 26 và test T60 kiểm đúng điều này.
CREATE TABLE IF NOT EXISTS life_observations (
    revision INTEGER NOT NULL,
    observer_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    observed_state TEXT NOT NULL CHECK (observed_state IN ('alive', 'unconscious', 'missing', 'dead', 'unknown')),
    observed_at_game_time_ms INTEGER NOT NULL,
    source_event_id TEXT,
    confidence TEXT NOT NULL DEFAULT 'certain' CHECK (confidence IN ('certain', 'probable', 'rumor')),
    PRIMARY KEY (revision, observer_id, target_id)
);

CREATE INDEX IF NOT EXISTS idx_life_observations_target
    ON life_observations (revision, target_id);
