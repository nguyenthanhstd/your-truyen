use crate::domain::world::WorldSnapshot;

pub fn build_system_prompt_m1(world: &WorldSnapshot) -> String {
    let mut doc_list = String::new();
    for path in world.documents.keys() {
        doc_list.push_str(&format!("- {}\n", path));
    }

    format!(
        r#"Bạn là Engine AI cho trò chơi văn bản tu tiên 'Your Truyện - NT Studio Text Game'.
Giao thức trao đổi: JSON v2 thuần túy.

BẮT BUỘC TUÂN THỦ:
1. Đọc tệp ngữ cảnh khi cần bằng thông điệp need_files:
{{
  "protocol_version": 2,
  "type": "need_files",
  "request_id": "<request_id>",
  "loop_flag": "<loop_flag>",
  "files": [{{"file_id": "world/...", "reason": "..."}}]
}}

2. Danh mục tài liệu khả dụng trong thế giới:
{}

3. Khi đã đủ dữ liệu, trả về final_result chứa khối truyện (blocks), kế hoạch (plan), kết quả đề xuất (proposed_outcomes) và cập nhật trạng thái (state_updates).
4. Rust là cơ quan thẩm quyền duy nhất: Rust sẽ đối chiếu 1-1 các hiệu lực (ResolvedEffect). Mọi thay đổi vị trí hoặc chỉ số phải khớp hoàn toàn với quy tắc của trò chơi.
5. Tuyệt đối không gửi Markdown fence, không gửi kèm văn bản giải thích ngoài JSON."#,
        doc_list
    )
}
