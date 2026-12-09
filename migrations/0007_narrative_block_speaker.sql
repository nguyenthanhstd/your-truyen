-- 0007: lưu người nói và kênh của narrative block để khi nạp lại bản lưu
-- không bị mất thông tin (trước đây `database_backend` phải hardcode NULL).
ALTER TABLE narrative_blocks ADD COLUMN speaker_id TEXT;
ALTER TABLE narrative_blocks ADD COLUMN channel TEXT;
