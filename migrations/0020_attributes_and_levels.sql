-- 0020_attributes_and_levels.sql
-- Append-only. Mở rộng hệ thống tu luyện từ "3 tầng Luyện Khí" thành thang 69 cảnh giới
-- (4120 cấp hữu hạn, tầng 11+ vô hạn) với 4 thuộc tính kiểu MU Online.
--
-- 1. `character_stats` (0001) + `character_stats_by_revision` (0003) chỉ có chỉ số dẫn
--    xuất (attack/defense/accuracy/evasion) mà không có gốc sinh ra chúng. Người chơi
--    không có gì để cộng điểm, và mỗi lần đổi thuộc tính phải sửa tay từng chỉ số.
--    Nay lưu 4 thuộc tính gốc (`strength/agility/vitality/energy`) + `unspent_points`;
--    chỉ số dẫn xuất được TÍNH LẠI từ chúng (không bao giờ cộng dồn `+=`).
--
-- 2. `is_heaven_enemy`: nhân vật bị thiên đạo gán là kẻ thù bị khoá cứng cảnh giới ở
--    Luyện Khí, chỉ số vô hạn theo cấp, không dùng được kỹ năng từ Trúc Cơ trở lên.
--
-- Điểm quan trọng: bảng `*_by_revision` phải mang **cùng** bộ cột, nếu không thì rewind
-- (turn_rewind) sẽ làm mất thuộc tính vừa cộng — đúng lỗi mà 0006 đã ghi lại.

ALTER TABLE character_stats ADD COLUMN strength INTEGER NOT NULL DEFAULT 10;
ALTER TABLE character_stats ADD COLUMN agility INTEGER NOT NULL DEFAULT 10;
ALTER TABLE character_stats ADD COLUMN vitality INTEGER NOT NULL DEFAULT 10;
ALTER TABLE character_stats ADD COLUMN energy INTEGER NOT NULL DEFAULT 10;
ALTER TABLE character_stats ADD COLUMN unspent_points INTEGER NOT NULL DEFAULT 0;

ALTER TABLE character_stats_by_revision ADD COLUMN strength INTEGER NOT NULL DEFAULT 10;
ALTER TABLE character_stats_by_revision ADD COLUMN agility INTEGER NOT NULL DEFAULT 10;
ALTER TABLE character_stats_by_revision ADD COLUMN vitality INTEGER NOT NULL DEFAULT 10;
ALTER TABLE character_stats_by_revision ADD COLUMN energy INTEGER NOT NULL DEFAULT 10;
ALTER TABLE character_stats_by_revision ADD COLUMN unspent_points INTEGER NOT NULL DEFAULT 0;

ALTER TABLE characters ADD COLUMN is_heaven_enemy INTEGER NOT NULL DEFAULT 0;
ALTER TABLE characters_by_revision ADD COLUMN is_heaven_enemy INTEGER NOT NULL DEFAULT 0;

-- Suy ngược thuộc tính từ chỉ số dẫn xuất đang có, để bản lưu cũ không hiện 0 điểm.
--   attack      = (STR + ENE) / 3   → STR = 2x, ENE = x  với x = attack
--   agility     = evasion * 5 / 3
--   vitality    = (defense - agility / 6) * 4
UPDATE character_stats
SET agility = evasion * 5 / 3,
    strength = attack * 2,
    energy = attack,
    vitality = CASE
        WHEN defense - (evasion * 5 / 3) / 6 > 0
            THEN (defense - (evasion * 5 / 3) / 6) * 4
        ELSE 10
    END;

UPDATE character_stats_by_revision
SET agility = evasion * 5 / 3,
    strength = attack * 2,
    energy = attack,
    vitality = CASE
        WHEN defense - (evasion * 5 / 3) / 6 > 0
            THEN (defense - (evasion * 5 / 3) / 6) * 4
        ELSE 10
    END;

-- Ngưỡng đột phá giờ là hàm của CẤP: need(n) = (n + 9) * n^2 * 10.
-- Bản lưu cũ mang ngưỡng theo bảng 3 tầng (0/100/250) nên phải tính lại toàn bộ, nếu
-- không thì thanh tiến độ hiển thị một ngưỡng không tồn tại trong luật mới.
UPDATE cultivation_state
SET breakthrough_threshold = (stage + 9) * stage * stage * 10;

CREATE INDEX IF NOT EXISTS idx_characters_heaven_enemy
    ON characters (is_heaven_enemy);
