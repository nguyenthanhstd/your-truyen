-- 0002_gameplay_mvp.sql
-- Append-only migration for M3 gameplay MVP (T21 inventory/trade, T22 combat,
-- T23 cultivation, T26 relations) and per-revision world state snapshots.
--
-- Nguyên tắc bất biến: KHÔNG sửa 0001_core_and_turn_commit.sql. Mọi thứ ở đây là
-- bảng BỔ SUNG. Mọi bảng trạng thái thế giới đều gắn `revision` để đọc snapshot tại
-- `base_revision` thay vì đọc trạng thái hiện tại (sửa khiếm khuyết C3).

-- Đồng hồ thế giới & vật phẩm của người chơi, chụp lại mỗi revision commit.
CREATE TABLE IF NOT EXISTS world_state_revisions (
    revision INTEGER PRIMARY KEY NOT NULL,
    game_time_ms INTEGER NOT NULL
);

-- Định nghĩa vật phẩm (danh mục tĩnh theo thế giới).
CREATE TABLE IF NOT EXISTS item_definitions (
    item_def_id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    category TEXT NOT NULL,
    max_stack INTEGER NOT NULL DEFAULT 99,
    heal_hp INTEGER NOT NULL DEFAULT 0,
    heal_qi INTEGER NOT NULL DEFAULT 0,
    qi_cost INTEGER NOT NULL DEFAULT 0,
    base_price INTEGER NOT NULL DEFAULT 0
);

-- Bảng stack tồn kho: một dòng cho mỗi (owner, item_def) tại một revision.
CREATE TABLE IF NOT EXISTS inventory_stacks (
    revision INTEGER NOT NULL REFERENCES world_state_revisions(revision),
    owner_id TEXT NOT NULL REFERENCES entities(entity_id),
    item_def_id TEXT NOT NULL REFERENCES item_definitions(item_def_id),
    quantity INTEGER NOT NULL,
    PRIMARY KEY (revision, owner_id, item_def_id)
);

-- Bảng tiền tệ: số dư không bao giờ âm tại một revision.
CREATE TABLE IF NOT EXISTS currency_accounts (
    revision INTEGER NOT NULL REFERENCES world_state_revisions(revision),
    owner_id TEXT NOT NULL REFERENCES entities(entity_id),
    currency TEXT NOT NULL,
    balance INTEGER NOT NULL CHECK (balance >= 0),
    PRIMARY KEY (revision, owner_id, currency)
);

-- Bảng shop: offer tĩnh theo cửa hàng của một địa điểm.
CREATE TABLE IF NOT EXISTS shop_offers (
    offer_id TEXT PRIMARY KEY NOT NULL,
    location_id TEXT NOT NULL REFERENCES locations(location_id),
    seller_id TEXT NOT NULL REFERENCES entities(entity_id),
    item_def_id TEXT NOT NULL REFERENCES item_definitions(item_def_id),
    unit_price INTEGER NOT NULL,
    stock INTEGER NOT NULL,
    is_buy_offer INTEGER NOT NULL DEFAULT 1
);

-- Hiệu ứng trạng thái đang áp trên nhân vật tại một revision.
CREATE TABLE IF NOT EXISTS status_effects (
    revision INTEGER NOT NULL REFERENCES world_state_revisions(revision),
    character_id TEXT NOT NULL REFERENCES characters(character_id),
    effect_id TEXT NOT NULL,
    effect_def_id TEXT NOT NULL,
    tags_json TEXT NOT NULL,
    starts_at_game_time_ms INTEGER NOT NULL,
    expires_at_game_time_ms INTEGER,
    source_event_id TEXT,
    PRIMARY KEY (revision, character_id, effect_id)
);

-- Tu luyện: cảnh giới, tiến độ tích lũy tại một revision.
CREATE TABLE IF NOT EXISTS cultivation_state (
    revision INTEGER NOT NULL REFERENCES world_state_revisions(revision),
    character_id TEXT NOT NULL REFERENCES characters(character_id),
    realm_id TEXT NOT NULL,
    realm_name TEXT NOT NULL,
    stage INTEGER NOT NULL,
    progress INTEGER NOT NULL,
    breakthrough_threshold INTEGER NOT NULL,
    is_sealed INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (revision, character_id)
);

-- Quan hệ xã hội hai chiều có nguồn gốc (T26).
CREATE TABLE IF NOT EXISTS relationships (
    revision INTEGER NOT NULL REFERENCES world_state_revisions(revision),
    owner_id TEXT NOT NULL REFERENCES characters(character_id),
    target_id TEXT NOT NULL REFERENCES characters(character_id),
    affinity INTEGER NOT NULL,
    trust INTEGER NOT NULL,
    category TEXT NOT NULL,
    PRIMARY KEY (revision, owner_id, target_id)
);

-- Bản ghi sự kiện có alias đọc theo revision (T13: blocks/events cùng transaction).
CREATE TABLE IF NOT EXISTS turn_events_by_revision (
    revision INTEGER NOT NULL,
    event_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    summary TEXT NOT NULL,
    PRIMARY KEY (revision, event_id)
);

CREATE INDEX IF NOT EXISTS idx_inventory_stacks_owner ON inventory_stacks(owner_id, revision);
CREATE INDEX IF NOT EXISTS idx_narrative_blocks_turn ON narrative_blocks(turn_id, ordinal);
CREATE INDEX IF NOT EXISTS idx_events_turn ON events(turn_id);
CREATE INDEX IF NOT EXISTS idx_turn_commits_request ON turn_commits(request_id);
CREATE INDEX IF NOT EXISTS idx_requests_save ON requests(save_id, request_id);
