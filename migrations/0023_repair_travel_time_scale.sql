-- 0023_repair_travel_time_scale.sql
-- Sửa khiếm khuyết F35: `travel_time_ms` của cạnh đi lại bị seed ở đơn vị **giây**
-- nhưng được đọc như **mili-giây của thời gian trong truyện**.
--
-- 1. `src/domain/movement_resolver.rs::resolve_move` chép thẳng `edge.travel_time_ms`
--    vào `MoveCharacter.duration_ms`, `canonical_receipt.elapsed_game_ms` và
--    `canonical_patch.elapsed_game_ms`. Không có phép nhân, không có hệ số quy đổi.
--
-- 2. Bản nháp thế giới mặc định (`WorldDraft::new_minimal`, mẫu JSON của
--    `database_backend.rs`) seed cạnh `loc_sect_gate -> loc_outer_courtyard` với
--    `3000`/`60000`. Ba giây, một phút. Người chơi báo đúng: bỏ chạy khỏi trấn mà
--    đồng hồ nhích từ 06h00 sang 06h01, và lời kể vẫn tả đêm đen sương dày.
--
-- 3. `MS_PER_GAME_HOUR = 3 600 000` (`src/domain/game_clock.rs`). Vậy 3 000 ms là
--    **3 giây trong truyện**; một cung đường bộ trong trấn phải cỡ **10 phút**
--    (600 000 ms) tới **45 phút** (2 700 000 ms).
--
-- Hợp đồng:
--   * Chỉ nâng, không hạ: `MAX(travel_time_ms, ngưỡng)`. Một bản lưu đã được ai đó
--     cố ý đặt 30 phút thì giữ nguyên.
--   * Ngưỡng chọn theo bậc: dưới 1 phút ⇒ 10 phút; dưới 5 phút ⇒ 15 phút; dưới
--     10 phút ⇒ 20 phút; dưới 30 phút ⇒ 45 phút. Không đụng cạnh từ 30 phút trở lên.
--   * Cập nhật **cả hai** bảng: `location_edges` (trạng thái sống, mọi resolver đọc)
--     và `world_edges_by_revision` (bản chụp theo revision — `read_world_snapshot`
--     đọc bảng này, nên bỏ qua nó thì rewind vẫn thấy 3 giây).
--   * `0001_core_and_turn_commit.sql:50` giữ `DEFAULT 1000`: migration append-only,
--     không sửa tệp cũ (bất biến 8). Cạnh do người dùng tự thêm sau bản vá này vẫn
--     chịu `DEFAULT 1000`, nhưng trình soạn thế giới luôn ghi số cụ thể.

-- 1. Cạnh sống.
UPDATE location_edges
SET travel_time_ms = CASE
        WHEN travel_time_ms < 60_000 THEN 600_000
        WHEN travel_time_ms < 300_000 THEN 900_000
        WHEN travel_time_ms < 600_000 THEN 1_200_000
        WHEN travel_time_ms < 1_800_000 THEN 2_700_000
        ELSE travel_time_ms
    END
WHERE travel_time_ms < 1_800_000;

-- 2. Ảnh chụp theo revision (rewind đọc bảng này).
UPDATE world_edges_by_revision
SET travel_time_ms = CASE
        WHEN travel_time_ms < 60_000 THEN 600_000
        WHEN travel_time_ms < 300_000 THEN 900_000
        WHEN travel_time_ms < 600_000 THEN 1_200_000
        WHEN travel_time_ms < 1_800_000 THEN 2_700_000
        ELSE travel_time_ms
    END
WHERE travel_time_ms < 1_800_000;
