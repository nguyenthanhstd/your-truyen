-- 0011: Preset mức độ chơi theo save (`.plan/17`, T53).
--
-- Độ khó phải đọc lại được đúng ngữ nghĩa tại từng revision: `world_settings` giữ
-- giá trị *hiện hành*, còn `difficulty_profiles_by_revision` giữ ảnh chụp để tua lại
-- hoặc so sánh không áp hồi tố. `policy_version` đi kèm mỗi dòng để save cũ vẫn giải
-- thích đúng hệ số đã dùng khi hệ số đổi ở phiên bản sau.
--
-- Bảng này **không** chứa seed, ngưỡng validator hay tên model: độ khó chỉ đổi gợi ý
-- chiến thuật và ngân sách tài nguyên, đúng nghiệm thu "không đổi model hay validator".

CREATE TABLE IF NOT EXISTS difficulty_profiles_by_revision (
    revision INTEGER NOT NULL,
    preset TEXT NOT NULL CHECK (preset IN ('sieu_de', 'de', 'trung_binh', 'kho', 'than_thanh')),
    policy_version TEXT NOT NULL,
    damage_received_multiplier REAL NOT NULL CHECK (damage_received_multiplier > 0),
    cultivation_speed_multiplier REAL NOT NULL CHECK (cultivation_speed_multiplier > 0),
    resource_budget_multiplier REAL NOT NULL CHECK (resource_budget_multiplier > 0),
    retreat_penalty INTEGER NOT NULL CHECK (retreat_penalty >= 0),
    PRIMARY KEY (revision)
);

-- Backfill cho save đã tồn tại: mọi revision đã ghi nhận đều dùng preset đang lưu
-- trong `world_settings` (mặc định `trung_binh` nếu chưa có), để bảng không có lỗ
-- hổng lịch sử và không áp hồi tố một preset khác.
--
-- Cố ý **không** seed sẵn `difficulty_preset` vào `world_settings`: save mới do
-- `bootstrap` ghi giá trị người chơi chọn, còn save cũ đã có sẵn khoá này từ M2.
INSERT OR IGNORE INTO difficulty_profiles_by_revision
    (revision, preset, policy_version, damage_received_multiplier, cultivation_speed_multiplier, resource_budget_multiplier, retreat_penalty)
SELECT
    sr.revision,
    COALESCE((SELECT setting_value FROM world_settings WHERE setting_key = 'difficulty_preset'), 'trung_binh'),
    'difficulty_policy_v1',
    CASE COALESCE((SELECT setting_value FROM world_settings WHERE setting_key = 'difficulty_preset'), 'trung_binh')
        WHEN 'sieu_de' THEN 0.5
        WHEN 'de' THEN 0.75
        WHEN 'kho' THEN 1.5
        WHEN 'than_thanh' THEN 2.0
        ELSE 1.0
    END,
    CASE COALESCE((SELECT setting_value FROM world_settings WHERE setting_key = 'difficulty_preset'), 'trung_binh')
        WHEN 'sieu_de' THEN 1.5
        WHEN 'de' THEN 1.25
        WHEN 'kho' THEN 0.85
        WHEN 'than_thanh' THEN 0.7
        ELSE 1.0
    END,
    CASE COALESCE((SELECT setting_value FROM world_settings WHERE setting_key = 'difficulty_preset'), 'trung_binh')
        WHEN 'sieu_de' THEN 1.5
        WHEN 'de' THEN 1.25
        WHEN 'kho' THEN 0.8
        WHEN 'than_thanh' THEN 0.6
        ELSE 1.0
    END,
    CASE COALESCE((SELECT setting_value FROM world_settings WHERE setting_key = 'difficulty_preset'), 'trung_binh')
        WHEN 'sieu_de' THEN 0
        WHEN 'de' THEN 5
        WHEN 'kho' THEN 20
        WHEN 'than_thanh' THEN 50
        ELSE 10
    END
FROM save_revisions sr;

CREATE INDEX IF NOT EXISTS idx_difficulty_profiles_by_revision_preset
    ON difficulty_profiles_by_revision (preset, revision);
