-- 0022_seed_item_catalog.sql
-- Sửa khiếm khuyết F2: danh mục vật phẩm runtime thiếu 8/10 món.
--
-- 1. `src/domain/item.rs::ItemCatalog::tu_tien_default()` khai 10 món (đan dược, vũ khí,
--    giáp, pháp bảo, nguyên liệu) nhưng migration `0004_refinement_and_combat_slots.sql`
--    chỉ seed 2 đan dược. Runtime KHÔNG đọc `tu_tien_default()`: mọi resolver và prompt
--    đều đọc bảng `item_definitions` qua `src/engine/turn_runner.rs::load_catalog`, nên
--    người chơi không bao giờ thấy, mua, bán hay dùng được vũ khí/nguyên liệu.
--
-- 2. Cửa hàng khởi đầu (`src/engine/bootstrap.rs::STARTING_SHOP_OFFERS`) chỉ bán 2 đan
--    dược ở đúng địa điểm xuất phát. Bản lưu đã tạo trước bản vá này có người chơi đứng
--    ở địa điểm khác ⇒ prompt không có một dòng manh mối nào về cửa hàng, AI kể chuyện
--    như một thế giới không có chợ búa.
--
-- Hợp đồng:
--   * `item_def_id`, `name`, `category`, `max_stack`, `heal_hp`, `heal_qi`, `qi_cost`,
--     `base_price` phải khớp đúng `ItemCatalog::tu_tien_default()` để panel Trạng thái
--     (đọc DB) và resolver (đọc DB) không lệch nhau nữa.
--   * `category` dùng chuỗi snake_case của `ItemCategory` (`consumable|weapon|armor|
--     artifact|material|quest`) vì `load_catalog` parse bằng `serde_json::from_value`.
--   * `qi_cost` là **chi phí** (bị trừ khi dùng), không phải phần thưởng linh khí —
--     xem `src/domain/item_resolver.rs::resolve_use_item`. Vì vậy dòng nào không có
--     tác dụng hồi thì để 0 ở cả `heal_hp` và `heal_qi`; chúng vẫn mua/bán được vì
--     `resolve_buy`/`resolve_sell` không đòi `is_consumable`, chỉ `resolve_use_item` đòi.
--   * `max_stack >= 1` và `base_price >= 0` (`ItemDefinition::validate`).
--
-- Cửa hàng: seed theo **địa điểm của người chơi**, không hard-code `loc_1`/`loc_2`/
-- `loc_sect_gate`, vì bản lưu do người dùng tạo dùng ID địa điểm tự do. Ở thời điểm
-- `run_migrations` chạy bên trong bootstrap, bảng `characters` còn rỗng nên khối
-- `INSERT ... SELECT` dưới đây không chèn dòng nào; bootstrap tự seed cửa hàng khởi đầu
-- sau đó (`STARTING_SHOP_OFFERS`). Với bản lưu cũ (đã có nhân vật), khối này mới là thứ
-- bổ sung cửa hàng tại đúng chỗ người chơi đang đứng.
--
-- `shop_stock_by_revision` KHÔNG cần seed: `load_offers` đọc `COALESCE(s.stock, o.stock)`
-- và `apply_shop_stock_delta` lấy `shop_offers.stock` làm gốc.

-- 1. Danh mục vật phẩm đầy đủ.
INSERT OR IGNORE INTO item_definitions
    (item_def_id, name, description, category, max_stack, heal_hp, heal_qi, qi_cost, base_price)
VALUES
    ('item_hoi_linh_dan', 'Hồi Linh Đan',
     'Đan dược hồi phục mười điểm sinh lực.', 'consumable', 20, 10, 0, 0, 20),
    ('item_tu_khi_dan', 'Tụ Khí Đan',
     'Đan dược hồi phục mười lăm điểm linh khí.', 'consumable', 20, 0, 15, 0, 25),
    ('item_thanh_phong_kiem', 'Thanh Phong Kiếm',
     'Phàm kiếm luyện từ thép lạnh, cộng dương lực tấn công.', 'weapon', 1, 0, 0, 0, 120),
    ('item_huyen_thiet_kiem', 'Huyền Thiết Kiếm',
     'Bảo kiếm rèn từ huyền thiết, sắc bén phi phàm.', 'weapon', 1, 0, 0, 0, 480),
    ('item_linh_thao', 'Linh Thảo',
     'Dược thảo sơ cấp hái trong rừng.', 'material', 99, 0, 0, 0, 5),
    ('item_huyet_bich_dan', 'Huyết Bích Đan',
     'Đan dược trung phẩm, hồi phục hai mươi lăm điểm sinh lực.', 'consumable', 20, 25, 0, 0, 45),
    ('item_ngung_than_dan', 'Ngưng Thần Đan',
     'Đan dược trung phẩm, ngưng tụ bốn mươi điểm linh khí.', 'consumable', 20, 0, 40, 0, 60),
    ('item_thanh_van_dao_bao', 'Thanh Vân Đạo Bào',
     'Đạo bào của tông môn, nhẹ mà bền, hợp kẻ mới nhập môn.', 'armor', 1, 0, 0, 0, 200),
    ('item_phi_kiem_phu', 'Phi Kiếm Phù',
     'Phù triện trấn phái, khi kích hoạt có thể ngự kiếm một lần.', 'artifact', 1, 0, 0, 0, 750),
    ('item_yeu_dan', 'Yêu Đan',
     'Nội đan của yêu thú, nguyên liệu luyện đan và bán cho thương hội.',
     'material', 99, 0, 0, 0, 12);

-- 2. Cửa hàng tại địa điểm người chơi đang đứng (chỉ áp dụng cho bản lưu đã có nhân vật).
--    `is_buy_offer = 1` ⇒ cửa hàng bán cho người chơi; `0` ⇒ cửa hàng thu mua.
INSERT OR IGNORE INTO shop_offers
    (offer_id, location_id, seller_id, item_def_id, unit_price, stock, is_buy_offer)
SELECT 'offer_market_hoi_linh_dan', c.location_id, 'entity_system_treasury',
       'item_hoi_linh_dan', 20, 20, 1
FROM characters c WHERE c.role = 'player';

INSERT OR IGNORE INTO shop_offers
    (offer_id, location_id, seller_id, item_def_id, unit_price, stock, is_buy_offer)
SELECT 'offer_market_tu_khi_dan', c.location_id, 'entity_system_treasury',
       'item_tu_khi_dan', 25, 20, 1
FROM characters c WHERE c.role = 'player';

INSERT OR IGNORE INTO shop_offers
    (offer_id, location_id, seller_id, item_def_id, unit_price, stock, is_buy_offer)
SELECT 'offer_market_huyet_bich_dan', c.location_id, 'entity_system_treasury',
       'item_huyet_bich_dan', 45, 10, 1
FROM characters c WHERE c.role = 'player';

INSERT OR IGNORE INTO shop_offers
    (offer_id, location_id, seller_id, item_def_id, unit_price, stock, is_buy_offer)
SELECT 'offer_market_ngung_than_dan', c.location_id, 'entity_system_treasury',
       'item_ngung_than_dan', 60, 10, 1
FROM characters c WHERE c.role = 'player';

INSERT OR IGNORE INTO shop_offers
    (offer_id, location_id, seller_id, item_def_id, unit_price, stock, is_buy_offer)
SELECT 'offer_market_thanh_phong_kiem', c.location_id, 'entity_system_treasury',
       'item_thanh_phong_kiem', 130, 3, 1
FROM characters c WHERE c.role = 'player';

INSERT OR IGNORE INTO shop_offers
    (offer_id, location_id, seller_id, item_def_id, unit_price, stock, is_buy_offer)
SELECT 'offer_market_thanh_van_dao_bao', c.location_id, 'entity_system_treasury',
       'item_thanh_van_dao_bao', 210, 3, 1
FROM characters c WHERE c.role = 'player';

INSERT OR IGNORE INTO shop_offers
    (offer_id, location_id, seller_id, item_def_id, unit_price, stock, is_buy_offer)
SELECT 'offer_market_thu_mua_linh_thao', c.location_id, 'entity_system_treasury',
       'item_linh_thao', 4, 999, 0
FROM characters c WHERE c.role = 'player';

INSERT OR IGNORE INTO shop_offers
    (offer_id, location_id, seller_id, item_def_id, unit_price, stock, is_buy_offer)
SELECT 'offer_market_thu_mua_yeu_dan', c.location_id, 'entity_system_treasury',
       'item_yeu_dan', 10, 999, 0
FROM characters c WHERE c.role = 'player';
