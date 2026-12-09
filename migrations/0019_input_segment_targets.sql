-- 0019: Cột `targets` cho input_segments (`.plan/05:41`, T65).
--
-- Đặc tả yêu cầu input_segments lưu người/đối tượng bị nhắm tới (target_ids) để
-- Retry/Branch khôi phục đúng mặt nạ idempotency. Trước bản này cột không tồn tại,
-- nên `turn_rewind` luôn dựng `target_ids: Vec::new()` — mất im lặng NPC được nhắm tới.
--
-- Định dạng: JSON mảng chuỗi (`["char_01","loc_a"]`), mặc định `[]` cho dòng cũ.
-- Không thêm FOREIGN KEY vì target là tham chiếu mềm tới `entities` và có thể bị xóa.

ALTER TABLE input_segments ADD COLUMN targets TEXT NOT NULL DEFAULT '[]';
