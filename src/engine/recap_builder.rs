//! Bộ dựng bản nhắc (recap) cho T70 — **hàm thuần, không I/O**.
//!
//! Bất biến của mô-đun này:
//! * Không mở kết nối SQLite nào, không đọc/ghi `world.sqlite` hay `user_notes.sqlite`;
//!   đầu vào duy nhất là cửa sổ `TurnView` đã có trong bộ nhớ.
//! * Không gọi provider (không `reqwest`, không `async_openai`) ⇒ chạy được offline.
//! * Cắt chuỗi theo **ranh giới `char`**, không bao giờ cắt giữa một ký tự UTF-8,
//!   nên tiếng Việt có dấu không bị vỡ.
//! * `turn_fingerprint` là FNV-1a 64-bit tự cài đặt (không phụ thuộc `RandomState`)
//!   để hai lần dựng trên cùng cửa sổ luôn cho cùng dấu vân tay.

use crate::engine::view_models::TurnView;

/// Phiên bản chính sách dựng recap; đổi hành vi thì phải đổi hằng này.
pub const RECAP_POLICY_VERSION: &str = "recap_policy_v1";

/// Số lượt gần nhất mặc định được đưa vào một bản nhắc.
pub const DEFAULT_RECAP_TURN_WINDOW: usize = 3;

/// Lý do một lượt được đưa vào bản nhắc.
const REASON_RECENT_TURN: &str = "lượt gần nhất";

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Lỗi dựng bản nhắc.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecapError {
    /// Cửa sổ lượt rỗng — không có gì để nhắc.
    #[error("Cửa sổ recap rỗng: cần ít nhất một lượt")]
    EmptyWindow,
    /// `max_chars == 0` — không thể cắt ra bản nhắc có nghĩa.
    #[error("Giới hạn ký tự recap phải lớn hơn 0")]
    InvalidWindowSize,
}

/// Một lượt đóng góp nội dung cho bản nhắc, kèm lý do để người chơi truy ngược.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecapSource {
    /// Turn nguồn.
    pub turn_id: u64,
    /// Revision của turn nguồn.
    pub revision: u64,
    /// Lý do lượt này có mặt trong bản nhắc.
    pub reason: String,
}

/// Bản nháp bản nhắc đã dựng xong, sẵn sàng cho `recap_card`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecapDraft {
    /// Nội dung tóm tắt đã cắt theo `max_chars`.
    pub summary: String,
    /// Mọi lượt có nội dung được dùng trong `summary`.
    pub sources: Vec<RecapSource>,
    /// Phiên bản chính sách đã dùng.
    pub policy_version: String,
    /// Dấu vân tay của toàn bộ cửa sổ đầu vào.
    pub turn_fingerprint: u64,
}

/// Lấy `size` lượt cuối của `turns` (dùng `DEFAULT_RECAP_TURN_WINDOW` khi cần).
pub fn recap_tail_window(turns: &[TurnView], size: usize) -> &[TurnView] {
    let start = turns.len().saturating_sub(size);
    &turns[start..]
}

/// Dựng bản nhắc từ `window`, cắt `summary` còn tối đa `max_chars` ký tự.
///
/// * `window` rỗng ⇒ [`RecapError::EmptyWindow`].
/// * `max_chars == 0` ⇒ [`RecapError::InvalidWindowSize`].
/// * `sources` phủ **mọi** lượt mà nội dung của nó thực sự xuất hiện trong `summary`.
pub fn build_recap(window: &[TurnView], max_chars: usize) -> Result<RecapDraft, RecapError> {
    if window.is_empty() {
        return Err(RecapError::EmptyWindow);
    }
    if max_chars == 0 {
        return Err(RecapError::InvalidWindowSize);
    }

    let mut summary = String::new();
    let mut sources = Vec::new();

    for turn in window {
        let remaining = max_chars.saturating_sub(summary.chars().count());
        if remaining == 0 {
            break;
        }
        let body = turn_body(turn);
        if body.is_empty() {
            continue;
        }
        let separator = if summary.is_empty() { "" } else { "\n" };
        let budget = remaining.saturating_sub(separator.chars().count());
        if budget == 0 {
            break;
        }
        let piece = take_chars(&body, budget);
        if piece.is_empty() {
            break;
        }

        summary.push_str(separator);
        summary.push_str(piece);
        sources.push(RecapSource {
            turn_id: turn.turn_id.as_u64(),
            revision: turn.revision.as_u64(),
            reason: REASON_RECENT_TURN.to_string(),
        });

        if piece.len() < body.len() {
            break;
        }
    }

    Ok(RecapDraft {
        summary,
        sources,
        policy_version: RECAP_POLICY_VERSION.to_string(),
        turn_fingerprint: recap_fingerprint(window),
    })
}

/// Dấu vân tay ổn định của cửa sổ lượt (FNV-1a 64-bit, không I/O).
pub fn recap_fingerprint(window: &[TurnView]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    hash = fnv1a(&(window.len() as u64).to_le_bytes(), hash);
    for turn in window {
        hash = fnv1a(&turn.turn_id.as_u64().to_le_bytes(), hash);
        hash = fnv1a(turn.request_id.as_str().as_bytes(), hash);
        hash = fnv1a(&turn.revision.as_u64().to_le_bytes(), hash);
        hash = fnv1a(&turn.elapsed_game_ms.to_le_bytes(), hash);
        for block in &turn.blocks {
            hash = fnv1a(block.id.as_bytes(), hash);
            hash = fnv1a(block.text.as_bytes(), hash);
        }
    }
    hash
}

fn fnv1a(bytes: &[u8], mut hash: u64) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Gom nội dung một lượt: text các khối theo đúng thứ tự; lượt không có khối
/// thì dùng `player_summary` để không bị mất dấu.
fn turn_body(turn: &TurnView) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for block in &turn.blocks {
        let text = block.text.trim();
        if !text.is_empty() {
            parts.push(text);
        }
    }
    if parts.is_empty() {
        let summary = turn.player_summary.trim();
        if !summary.is_empty() {
            parts.push(summary);
        }
    }
    parts.join(" ")
}

/// Lấy tối đa `budget` ký tự đầu của `text` mà không cắt giữa ký tự UTF-8.
fn take_chars(text: &str, budget: usize) -> &str {
    if budget == 0 {
        return "";
    }
    match text.char_indices().nth(budget) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ids::{RequestId, Revision, TurnId};
    use crate::domain::outcome::NarrativeBlockKind;
    use crate::engine::view_models::NarrativeBlockView;

    fn block(id: &str, text: &str) -> NarrativeBlockView {
        NarrativeBlockView {
            id: id.to_string(),
            kind: NarrativeBlockKind::Scene,
            speaker_label: None,
            channel: None,
            text: text.to_string(),
        }
    }

    fn turn(turn_id: u64, revision: u64, texts: &[&str]) -> TurnView {
        TurnView {
            turn_id: TurnId::new(turn_id),
            request_id: RequestId::new(format!("req_{turn_id:03}")).expect("request id"),
            revision: Revision::new(revision),
            player_summary: String::new(),
            blocks: texts
                .iter()
                .enumerate()
                .map(|(index, text)| block(&format!("blk_{turn_id}_{index}"), text))
                .collect(),
            elapsed_game_ms: turn_id * 1_000,
            clock_label: crate::domain::game_clock::format_clock(turn_id * 15 * 60_000),
            player_input: String::new(),
        }
    }

    #[test]
    fn recap_empty_window_and_zero_budget_are_rejected() {
        assert_eq!(build_recap(&[], 100), Err(RecapError::EmptyWindow));

        let window = vec![turn(1, 1, &["Lâm Phong bước vào sơn môn."])];
        assert_eq!(build_recap(&window, 0), Err(RecapError::InvalidWindowSize));
    }

    #[test]
    fn recap_truncates_on_char_boundary_not_byte() {
        // Mỗi ký tự tiếng Việt dưới đây chiếm nhiều byte: cắt theo byte sẽ vỡ chuỗi.
        let window = vec![turn(1, 1, &["Nguyễn Thị Hồng Nhung ngồi thiền"])];
        let draft = build_recap(&window, 7).expect("draft");

        assert_eq!(draft.summary.chars().count(), 7);
        assert_eq!(draft.summary, "Nguyễn ");
        assert!(draft.summary.chars().all(|c| c != '\u{FFFD}'));
    }

    #[test]
    fn recap_sources_cover_every_used_turn_only() {
        let window = vec![
            turn(1, 1, &["Lượt một"]),
            turn(2, 2, &["Lượt hai"]),
            turn(3, 3, &["Lượt ba"]),
        ];
        let full = build_recap(&window, 200).expect("draft");
        assert_eq!(
            full.sources
                .iter()
                .map(|source| source.turn_id)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(
            full.sources
                .iter()
                .map(|source| source.revision)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(full.sources[0].reason, REASON_RECENT_TURN);

        // Ngân sách chỉ đủ lượt đầu ⇒ chỉ lượt đó xuất hiện trong sources.
        let tight = build_recap(&window, 9).expect("draft");
        assert_eq!(tight.summary, "Lượt một");
        assert_eq!(tight.sources.len(), 1);
        assert_eq!(tight.sources[0].turn_id, 1);
    }

    #[test]
    fn recap_fingerprint_is_stable_and_matches_draft() {
        let window = vec![turn(1, 1, &["Một"]), turn(2, 2, &["Hai"])];

        let first = recap_fingerprint(&window);
        let second = recap_fingerprint(&window);
        assert_eq!(first, second);

        let draft = build_recap(&window, 100).expect("draft");
        assert_eq!(draft.turn_fingerprint, first);
        assert_eq!(draft.policy_version, RECAP_POLICY_VERSION);

        let mut changed = window.clone();
        changed[1].blocks[0].text = "Hai (sửa)".to_string();
        assert_ne!(recap_fingerprint(&changed), first);
    }

    #[test]
    fn recap_tail_window_keeps_only_last_turns() {
        let window = vec![
            turn(1, 1, &["Một"]),
            turn(2, 2, &["Hai"]),
            turn(3, 3, &["Ba"]),
        ];
        let tail = recap_tail_window(&window, DEFAULT_RECAP_TURN_WINDOW);
        assert_eq!(tail.len(), DEFAULT_RECAP_TURN_WINDOW);
        assert_eq!(tail[2].turn_id.as_u64(), 3);

        let short = recap_tail_window(&window, 10);
        assert_eq!(short.len(), 3);
    }

    #[test]
    fn recap_falls_back_to_player_summary_when_turn_has_no_blocks() {
        let mut window = vec![turn(7, 9, &[])];
        window[0].player_summary = "Đi về phía đông".to_string();

        let draft = build_recap(&window, 100).expect("draft");
        assert_eq!(draft.summary, "Đi về phía đông");
        assert_eq!(draft.sources.len(), 1);
    }
}
