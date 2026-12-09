-- 0012: Scene memory đúng revision (`.plan/17`, T56).
--
-- Trạng thái cảnh phải đọc lại được **đúng** tại `base_revision`: người tham gia, vị
-- trí, hoạt động đang dở, chuyển cảnh/kế hoạch còn treo, timer và mục tiêu. Vì vậy
-- mọi bảng ở đây khoá theo `revision` chứ không phải "trạng thái hiện tại".
--
-- Bất biến cốt tử: `deadline_game_time_ms` là **giờ trong truyện**, không phải đồng
-- hồ máy. Đóng/mở cửa sổ ứng dụng không được làm deadline tự chạy — chỉ lượt chơi
-- (commit) mới được đẩy thời gian. Nhờ vậy save tải lại sau một tuần vẫn ở đúng mốc.

CREATE TABLE IF NOT EXISTS scenes (
    revision INTEGER NOT NULL,
    scene_id TEXT NOT NULL,
    location_id TEXT NOT NULL,
    activity TEXT NOT NULL DEFAULT '',
    started_at_game_time_ms INTEGER NOT NULL DEFAULT 0,
    deadline_game_time_ms INTEGER,
    is_open INTEGER NOT NULL CHECK (is_open IN (0, 1)),
    summary TEXT NOT NULL DEFAULT '',
    pending_transfer_json TEXT,
    pending_plan_json TEXT,
    goals_json TEXT NOT NULL DEFAULT '[]',
    policy_version TEXT NOT NULL DEFAULT 'scene_policy_v1',
    PRIMARY KEY (revision, scene_id)
);

CREATE INDEX IF NOT EXISTS idx_scenes_location ON scenes (revision, location_id);
CREATE INDEX IF NOT EXISTS idx_scenes_open ON scenes (revision, is_open);

CREATE TABLE IF NOT EXISTS scene_participants (
    revision INTEGER NOT NULL,
    scene_id TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'bystander',
    activity TEXT NOT NULL DEFAULT '',
    position_x INTEGER,
    position_y INTEGER,
    is_present INTEGER NOT NULL CHECK (is_present IN (0, 1)),
    PRIMARY KEY (revision, scene_id, entity_id)
);

CREATE INDEX IF NOT EXISTS idx_scene_participants_entity
    ON scene_participants (revision, entity_id);
