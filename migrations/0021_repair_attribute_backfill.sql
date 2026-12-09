-- 0021_repair_attribute_backfill.sql
-- Sửa hai khiếm khuyết dữ liệu do bước "suy ngược thuộc tính" của 0020 gây ra.
--
-- 1. Bản lưu cũ (schema <= 19) không có 4 thuộc tính gốc. 0020 suy ngược chúng từ
--    `attack`/`evasion`/`defense` cũ. Nhưng mô hình TRƯỚC v20 chỉ dùng
--    `physical_atk`/`spiritual_atk`/`physical_def`/`spiritual_def`/`speed`, nên
--    `attack`/`evasion`/`defense` của bản lưu cũ hoặc bằng 0 (→ cả 4 thuộc tính
--    thành 0, mọi chỉ số dẫn xuất sập về 0) hoặc mang giá trị cũ không liên quan
--    (→ thuộc tính rác kiểu 40/16/72/20, `max_hp` phồng lên 130).
--    Hệ quả người dùng thấy: "Sinh lực 100/100 · Linh khí 50/50" trong khi dòng
--    trạng thái ghi "Trọng thương", thuộc tính 0 và nút `+` không bao giờ bấm được.
--
-- 2. Bản lưu cũ có `unspent_points = 0`, nên dù có sửa thuộc tính thì người chơi
--    vẫn không có điểm để cộng.
--
-- 3. 0020 KHÔNG tính lại `max_hp`/`max_qi`/`max_stamina` sau khi đổi thuộc tính, nên
--    trần chỉ số vẫn là trần cũ. Phải tính lại toàn bộ từ công thức chốt với người dùng.
--
-- Nguyên tắc: sửa theo **nhân vật**, không theo từng dòng. Nếu dòng live của một nhân
-- vật đã hỏng thì mọi revision của nhân vật đó đều không đáng tin (rewind đọc từ
-- `*_by_revision`), nên đặt lại toàn bộ về khối thuộc tính gốc 10/10/10/10.
-- Nhân vật có khối 10/10/10/10 và đã tiêu điểm hợp lệ thì KHÔNG bị chạm.
--
-- Công thức là hợp đồng cứng với người dùng (xem `src/domain/attributes.rs`):
--   max_hp      = 20 + VIT*3/2 + cấp*2
--   max_qi      =  5 + ENE*4/5 + cấp
--   max_stamina = 10 + VIT     + cấp
--   attack      = (STR + ENE) / 3
--   defense     = VIT/4 + AGI/6
--   accuracy    = AGI*3/2 + cấp*5
--   evasion     = AGI*3/5

-- Bước 0: xác định nhân vật cần sửa. Dấu vân tay của dữ liệu hỏng là có ít nhất một
-- thuộc tính bằng 0, hoặc khối thuộc tính khác 10/10/10/10 trong khi chưa từng tiêu
-- điểm nào (`unspent_points = 0`). Nhân vật mới tạo ở v20 trở lên có đúng khối gốc
-- nên không lọt vào đây.
CREATE TEMP TABLE repair_targets AS
SELECT character_id
FROM character_stats
WHERE strength = 0
   OR agility = 0
   OR vitality = 0
   OR energy = 0
   OR (unspent_points = 0
       AND NOT (strength = 10 AND agility = 10 AND vitality = 10 AND energy = 10));

-- Bước 1: đặt lại 4 thuộc tính gốc cho cả bảng live và bảng theo revision.
UPDATE character_stats
SET strength = 10, agility = 10, vitality = 10, energy = 10
WHERE character_id IN (SELECT character_id FROM repair_targets);

UPDATE character_stats_by_revision
SET strength = 10, agility = 10, vitality = 10, energy = 10
WHERE character_id IN (SELECT character_id FROM repair_targets);

-- Bước 2a: tính lại 7 chỉ số dẫn xuất trên bảng live, dùng cấp MỚI NHẤT của nhân vật.
UPDATE character_stats
SET max_hp = 20 + vitality * 3 / 2 + (COALESCE((
        SELECT cs.stage FROM cultivation_state AS cs
        WHERE cs.character_id = character_stats.character_id
        ORDER BY cs.revision DESC LIMIT 1), 1)) * 2,
    max_qi = 5 + energy * 4 / 5 + (COALESCE((
        SELECT cs.stage FROM cultivation_state AS cs
        WHERE cs.character_id = character_stats.character_id
        ORDER BY cs.revision DESC LIMIT 1), 1)),
    max_stamina = 10 + vitality + (COALESCE((
        SELECT cs.stage FROM cultivation_state AS cs
        WHERE cs.character_id = character_stats.character_id
        ORDER BY cs.revision DESC LIMIT 1), 1)),
    attack = (strength + energy) / 3,
    defense = vitality / 4 + agility / 6,
    accuracy = agility * 3 / 2 + (COALESCE((
        SELECT cs.stage FROM cultivation_state AS cs
        WHERE cs.character_id = character_stats.character_id
        ORDER BY cs.revision DESC LIMIT 1), 1)) * 5,
    evasion = agility * 3 / 5
WHERE character_id IN (SELECT character_id FROM repair_targets);

-- Bước 2b: tính lại trên bảng theo revision, dùng cấp của CHÍNH dòng đó để rewind
-- trả về đúng trần chỉ số tại thời điểm lịch sử.
UPDATE character_stats_by_revision
SET max_hp = 20 + vitality * 3 / 2 + (COALESCE((
        SELECT cs.stage FROM cultivation_state AS cs
        WHERE cs.character_id = character_stats_by_revision.character_id
          AND cs.revision = character_stats_by_revision.revision), 1)) * 2,
    max_qi = 5 + energy * 4 / 5 + (COALESCE((
        SELECT cs.stage FROM cultivation_state AS cs
        WHERE cs.character_id = character_stats_by_revision.character_id
          AND cs.revision = character_stats_by_revision.revision), 1)),
    max_stamina = 10 + vitality + (COALESCE((
        SELECT cs.stage FROM cultivation_state AS cs
        WHERE cs.character_id = character_stats_by_revision.character_id
          AND cs.revision = character_stats_by_revision.revision), 1)),
    attack = (strength + energy) / 3,
    defense = vitality / 4 + agility / 6,
    accuracy = agility * 3 / 2 + (COALESCE((
        SELECT cs.stage FROM cultivation_state AS cs
        WHERE cs.character_id = character_stats_by_revision.character_id
          AND cs.revision = character_stats_by_revision.revision), 1)) * 5,
    evasion = agility * 3 / 5
WHERE character_id IN (SELECT character_id FROM repair_targets);

-- Bước 2c: kẹp lại lượng hiện tại theo trần vừa tính (trần mới thấp hơn trần cũ).
UPDATE character_stats
SET hp = MIN(hp, max_hp), qi = MIN(qi, max_qi), stamina = MIN(stamina, max_stamina)
WHERE character_id IN (SELECT character_id FROM repair_targets);

UPDATE character_stats_by_revision
SET hp = MIN(hp, max_hp), qi = MIN(qi, max_qi), stamina = MIN(stamina, max_stamina)
WHERE character_id IN (SELECT character_id FROM repair_targets);

-- Bước 3: người chơi đang mang hiệu ứng mở đầu `opening_injured` phải vào game với
-- đúng nửa trần chỉ số — khớp với `OPENING_VITAL_FRACTION_BP` ở `engine/bootstrap.rs`
-- cho thế giới mới. "Vừa tỉnh lại, đầu óc choáng váng" mà đầy 100% máu là sai.
UPDATE character_stats
SET hp = hp * 5000 / 10000,
    qi = qi * 5000 / 10000,
    stamina = stamina * 5000 / 10000
WHERE character_id IN (SELECT character_id FROM repair_targets)
  AND character_id IN (SELECT character_id FROM characters WHERE role = 'player')
  AND EXISTS (
      SELECT 1 FROM status_effects AS se
      WHERE se.character_id = character_stats.character_id
        AND se.effect_def_id = 'opening_injured');

UPDATE character_stats_by_revision
SET hp = hp * 5000 / 10000,
    qi = qi * 5000 / 10000,
    stamina = stamina * 5000 / 10000
WHERE character_id IN (SELECT character_id FROM repair_targets)
  AND character_id IN (
      SELECT cbr.character_id FROM characters_by_revision AS cbr
      WHERE cbr.role = 'player' AND cbr.revision = character_stats_by_revision.revision)
  AND EXISTS (
      SELECT 1 FROM status_effects AS se
      WHERE se.character_id = character_stats_by_revision.character_id
        AND se.revision = character_stats_by_revision.revision
        AND se.effect_def_id = 'opening_injured');

-- Bước 4: cấp lại điểm thuộc tính còn dư. Điểm của một nhân vật = điểm khởi đầu
-- (5) + 5 mỗi cấp đã lên, trừ số điểm đã cộng vào 4 thuộc tính.
UPDATE character_stats
SET unspent_points = MAX(unspent_points, MAX(0,
        5 + (COALESCE((
            SELECT cs.stage FROM cultivation_state AS cs
            WHERE cs.character_id = character_stats.character_id
            ORDER BY cs.revision DESC LIMIT 1), 1) - 1) * 5
        - ((strength - 10) + (agility - 10) + (vitality - 10) + (energy - 10))))
WHERE character_id IN (SELECT character_id FROM characters WHERE role = 'player')
  AND character_id IN (SELECT character_id FROM repair_targets);

DROP TABLE repair_targets;
