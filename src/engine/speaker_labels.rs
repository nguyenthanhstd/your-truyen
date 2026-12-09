//! Dịch `speaker_id` thô sang tên hiển thị trong transcript (bug 6).
//!
//! Model trả `speaker_id` dưới dạng **entity id** (`npc_1`, `player_1`), không phải tên.
//! `narrative_blocks.speaker_id` lưu nguyên giá trị đó, và trước đây lớp view chép thẳng
//! vào `NarrativeBlockView::speaker_label`, nên transcript in ra `npc_1:` thay vì
//! `Lão Hắc:`. Bảng `entities` mới là nơi giữ tên thật, nên phải tra ở đó trước khi gán
//! nhãn hiển thị.
//!
//! Quy tắc: **có trong `entities` thì dùng tên**, không có thì giữ nguyên id thô. Giữ id
//! thô vẫn hơn bịa tên, và `narrative_renderer` còn có fallback "Nhân vật" cho trường hợp
//! nhãn rỗng.

use std::collections::BTreeMap;

use rusqlite::Connection;

/// Bảng tra `entity_id` → tên hiển thị của một bản lưu.
pub type EntityNames = BTreeMap<String, String>;

/// Nạp toàn bộ tên entity của bản lưu.
///
/// Trả bảng rỗng khi thiếu bảng/cột (bản lưu cũ, DB tối giản trong test) thay vì lỗi:
/// nhãn người nói chỉ là chi tiết hiển thị, không được phép làm hỏng việc nạp transcript.
pub fn entity_names(conn: &Connection) -> EntityNames {
    let mut names = EntityNames::new();
    let Ok(mut stmt) = conn.prepare("SELECT entity_id, name FROM entities;") else {
        return names;
    };
    let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
    else {
        return names;
    };
    for (entity_id, name) in rows.flatten() {
        let name = name.trim();
        // Tên rỗng không phải nhãn dùng được — bỏ qua để `resolve_speaker_label` rơi về id.
        if !name.is_empty() {
            names.insert(entity_id, name.to_string());
        }
    }
    names
}

/// Nhãn hiển thị cho một `speaker_id` đã lưu trong `narrative_blocks`.
///
/// `None` giữ nguyên `None` (block không có người nói); `Some(raw)` thành tên trong
/// `entities`, hoặc chính `raw` khi không tra được.
pub fn resolve_speaker_label(names: &EntityNames, raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    Some(names.get(raw).cloned().unwrap_or_else(|| raw.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let conn = Connection::open_in_memory().expect("mở DB trong bộ nhớ");
        conn.execute_batch(
            "CREATE TABLE entities (
                 entity_id TEXT PRIMARY KEY NOT NULL,
                 kind TEXT NOT NULL,
                 name TEXT NOT NULL,
                 description TEXT NOT NULL
             );
             INSERT INTO entities VALUES ('npc_1', 'character', 'Lão Hắc', '');
             INSERT INTO entities VALUES ('player_1', 'character', 'Lâm Phong', '');
             INSERT INTO entities VALUES ('npc_2', 'character', '   ', '');",
        )
        .expect("tạo bảng entities");
        conn
    }

    #[test]
    fn entity_id_is_replaced_by_the_character_name() {
        let conn = fixture();
        let names = entity_names(&conn);
        assert_eq!(
            resolve_speaker_label(&names, Some("npc_1")).as_deref(),
            Some("Lão Hắc"),
            "transcript không được in ra id thô `npc_1` (bug 6)"
        );
        assert_eq!(
            resolve_speaker_label(&names, Some("player_1")).as_deref(),
            Some("Lâm Phong")
        );
    }

    #[test]
    fn unknown_speaker_id_is_kept_verbatim_instead_of_inventing_a_name() {
        let conn = fixture();
        let names = entity_names(&conn);
        assert_eq!(
            resolve_speaker_label(&names, Some("npc_999")).as_deref(),
            Some("npc_999")
        );
        // Tên rỗng trong `entities` bị bỏ qua nên nhãn rơi về id thay vì chuỗi trắng.
        assert_eq!(
            resolve_speaker_label(&names, Some("npc_2")).as_deref(),
            Some("npc_2")
        );
    }

    #[test]
    fn missing_or_blank_speaker_yields_no_label() {
        let conn = fixture();
        let names = entity_names(&conn);
        assert_eq!(resolve_speaker_label(&names, None), None);
        assert_eq!(resolve_speaker_label(&names, Some("  ")), None);
    }

    #[test]
    fn missing_entities_table_does_not_break_transcript_loading() {
        let conn = Connection::open_in_memory().expect("mở DB trong bộ nhớ");
        let names = entity_names(&conn);
        assert!(names.is_empty());
        assert_eq!(
            resolve_speaker_label(&names, Some("npc_1")).as_deref(),
            Some("npc_1")
        );
    }
}
