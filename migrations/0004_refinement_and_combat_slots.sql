-- 0004_refinement_and_combat_slots.sql
-- Append-only migration cho T22/T23: seed danh mục vật phẩm mẫu, offer cửa hàng mẫu và
-- bảng nhật ký slot RNG (mỗi quyết định roll một lần, lưu receipt để replay không đổi).
--
-- KHÔNG sửa các file migration trước. Mọi dữ liệu seed dùng `INSERT OR IGNORE` để bootstrap
-- thế giới (đã tự seed catalog riêng) không bị nhân đôi.

-- Slot RNG theo (save, revision, slot). `receipt_json` là kết quả roll đã áp dụng.
CREATE TABLE IF NOT EXISTS rng_slots (
    revision INTEGER NOT NULL,
    slot_id TEXT NOT NULL,
    namespace TEXT NOT NULL,
    rules_version TEXT NOT NULL,
    seed_hex TEXT NOT NULL,
    receipt_json TEXT NOT NULL,
    PRIMARY KEY (revision, slot_id)
);

-- Danh mục vật phẩm mẫu của rule pack tu tiên cơ bản.
INSERT OR IGNORE INTO item_definitions
    (item_def_id, name, description, category, max_stack, heal_hp, heal_qi, qi_cost, base_price)
VALUES
    ('item_hoi_linh_dan', 'Hồi Linh Đan', 'Đan dược hồi phục mười điểm sinh lực.', 'consumable', 20, 10, 0, 0, 20),
    ('item_tu_khi_dan', 'Tụ Khí Đan', 'Đan dược hồi phục mười lăm điểm linh khí.', 'consumable', 20, 0, 15, 0, 25);
