-- 0006_stat_columns_and_shop_stock.sql
-- Append-only. Sửa hai khiếm khuyết nghiêm trọng của M3:
--
-- 1. `character_stats` (0001) chỉ có `physical_atk/spiritual_atk/physical_def/
--    spiritual_def/speed`, trong khi `character_stats_by_revision` (0003) lại dùng
--    `attack/defense/accuracy/evasion/cultivation_progress`. Hệ quả: `StatDelta` ghi
--    vào các cột không tồn tại → transaction rollback, hoặc tệ hơn là UPDATE khớp 0
--    dòng và mọi thay đổi chỉ số bị mất im lặng.
--
--    Nay `character_stats` mang ĐÚNG bộ cột của bảng theo revision. `physical_atk`…
--    `speed` giữ vai trò "thành phần gốc" (dùng khi tạo nhân vật); `attack`… là giá
--    trị hiệu lực mà resolver cập nhật.
--
-- 2. `shop_offers.stock` chưa bao giờ bị trừ → mua vô hạn. Thêm bảng tồn kho theo
--    revision để mỗi lượt mua ghi được lượng đã bán mà vẫn giữ được lịch sử.

ALTER TABLE character_stats ADD COLUMN attack INTEGER NOT NULL DEFAULT 0;
ALTER TABLE character_stats ADD COLUMN defense INTEGER NOT NULL DEFAULT 0;
ALTER TABLE character_stats ADD COLUMN accuracy INTEGER NOT NULL DEFAULT 80;
ALTER TABLE character_stats ADD COLUMN evasion INTEGER NOT NULL DEFAULT 0;
ALTER TABLE character_stats ADD COLUMN cultivation_progress INTEGER NOT NULL DEFAULT 0;

UPDATE character_stats
SET attack = physical_atk + spiritual_atk,
    defense = physical_def + spiritual_def,
    accuracy = 80 + speed,
    evasion = speed;

-- Tồn kho của shop theo từng revision. `stock` là số còn lại sau lượt đó.
CREATE TABLE IF NOT EXISTS shop_stock_by_revision (
    revision INTEGER NOT NULL,
    offer_id TEXT NOT NULL,
    stock INTEGER NOT NULL CHECK (stock >= 0),
    PRIMARY KEY (revision, offer_id)
);

CREATE INDEX IF NOT EXISTS idx_shop_stock_by_revision ON shop_stock_by_revision(revision);
