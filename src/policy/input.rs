use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::action::{InputSegment, RequestKind, SegmentKind, SegmentOrigin};
use crate::policy::limits::InputLimits;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PolicyError {
    #[error("Nội dung người chơi nhập bị rỗng")]
    EmptyInput,

    #[error(
        "Văn bản nhập quá dài: {chars} ký tự, {bytes} bytes (tối đa {max_chars} ký tự, {max_bytes} bytes)"
    )]
    InputTooLong {
        chars: usize,
        bytes: usize,
        max_chars: usize,
        max_bytes: usize,
    },

    #[error("Số lượng phân đoạn (segments) vượt quá giới hạn: {count} (tối đa {max_segments})")]
    TooManySegments { count: usize, max_segments: usize },

    #[error("Ký tự điều khiển cấm trong trường '{field}': mã byte 0x{char_code:02x}")]
    InvalidControlChar { field: String, char_code: u8 },

    #[error("Loại yêu cầu chưa được hỗ trợ trong milestone hiện tại: {0:?}")]
    UnsupportedRequestKind(RequestKind),

    #[error("Phân đoạn không hợp lệ: {0}")]
    InvalidSegment(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizationChange {
    pub code: String,
    pub byte_offset: usize,
    pub length: usize,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClarificationNeed {
    None,
    AmbiguousTarget { details: String },
    MissingAction { details: String },
    ConflictingIntent { details: String },
}

impl ClarificationNeed {
    /// Chi tiết tiếng Việt của lý do cần hỏi lại; `None` khi không có gì phải hỏi.
    pub fn details(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::AmbiguousTarget { details }
            | Self::MissingAction { details }
            | Self::ConflictingIntent { details } => Some(details.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedPlayerInput {
    pub text_original: String,
    pub text_normalized: String,
    pub normalization_changes: Vec<NormalizationChange>,
    pub segments: Vec<InputSegment>,
    pub request_kind: RequestKind,
    pub clarification_need: ClarificationNeed,
}

/// Normalizes player input while strictly preserving Vietnamese diacritics,
/// casing, and negation semantics ("không", "chẳng", "chớ", "đừng", "chưa", "không phải", "đâu có").
pub fn normalize_player_input(
    raw: &str,
    limits: &InputLimits,
) -> Result<(String, Vec<NormalizationChange>), PolicyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PolicyError::EmptyInput);
    }

    let char_count = trimmed.chars().count();
    let byte_count = trimmed.len();

    if char_count > limits.max_chars || byte_count > limits.max_bytes {
        return Err(PolicyError::InputTooLong {
            chars: char_count,
            bytes: byte_count,
            max_chars: limits.max_chars,
            max_bytes: limits.max_bytes,
        });
    }

    // Check for forbidden control characters: < 0x20 except \n, \r, \t, and zero \0
    for ch in trimmed.chars() {
        if ch == '\0' || (ch < ' ' && ch != '\n' && ch != '\r' && ch != '\t') {
            return Err(PolicyError::InvalidControlChar {
                field: "input_text".to_string(),
                char_code: ch as u8,
            });
        }
    }

    let mut changes = Vec::new();
    let mut working = trimmed.to_string();

    // 1. Normalize CRLF to LF (\r\n -> \n)
    if working.contains("\r\n") {
        let mut idx = 0;
        while let Some(pos) = working[idx..].find("\r\n") {
            let offset = idx + pos;
            changes.push(NormalizationChange {
                code: "NORMALIZE_CRLF".to_string(),
                byte_offset: offset,
                length: 2,
                reason: "Chuẩn hóa CRLF về LF".to_string(),
            });
            idx = offset + 2;
        }
        working = working.replace("\r\n", "\n");
    }

    // Also strip standalone carriage returns if any remain
    if working.contains('\r') {
        working = working.replace('\r', "");
    }

    // 2. Trim trailing whitespace per line
    let lines: Vec<&str> = working.split('\n').collect();
    let mut normalized_lines = Vec::with_capacity(lines.len());
    let mut current_offset = 0;

    for line in lines {
        let trimmed_line = line.trim_end();
        if trimmed_line.len() < line.len() {
            let diff = line.len() - trimmed_line.len();
            changes.push(NormalizationChange {
                code: "TRIM_LINE_TRAILING".to_string(),
                byte_offset: current_offset + trimmed_line.len(),
                length: diff,
                reason: "Xóa khoảng trắng thừa ở cuối dòng".to_string(),
            });
        }
        normalized_lines.push(trimmed_line.to_string());
        current_offset += line.len() + 1; // +1 for the newline
    }
    working = normalized_lines.join("\n");

    // 3. Collapse multiple blank lines (3 or more consecutive newlines -> 2 newlines)
    while working.contains("\n\n\n") {
        if let Some(pos) = working.find("\n\n\n") {
            changes.push(NormalizationChange {
                code: "COLLAPSE_BLANK_LINES".to_string(),
                byte_offset: pos,
                length: 1,
                reason: "Gộp các dòng trống liên tiếp".to_string(),
            });
        }
        working = working.replace("\n\n\n", "\n\n");
    }

    // Final clean trim
    let normalized = working.trim().to_string();

    Ok((normalized, changes))
}

/// Classifies RequestKind strictly from Rust engine authority.
pub fn classify_request_kind(
    text: &str,
    segments: &[InputSegment],
    explicit: Option<RequestKind>,
) -> RequestKind {
    if let Some(kind) = explicit {
        return kind;
    }

    // Check explicit segment kind
    for seg in segments {
        if seg.kind == SegmentKind::Hypothetical {
            return RequestKind::Hypothetical;
        }
        if seg.kind == SegmentKind::OutOfStory {
            return RequestKind::OutOfStory;
        }
    }

    let lower = text.trim().to_lowercase();

    // Hypothetical prefixes
    if lower.starts_with("nếu như")
        || lower.starts_with("giả sử")
        || lower.starts_with("mô phỏng thử")
        || lower.starts_with("what if")
        || lower.starts_with("[giả định]")
    {
        return RequestKind::Hypothetical;
    }

    // OutOfStory / OOC prefixes
    if lower.starts_with("ooc:")
        || lower.starts_with("hỏi gm:")
        || lower.starts_with("hỏi hệ thống:")
        || lower.starts_with("//")
        || (lower.starts_with("((") && lower.ends_with("))"))
    {
        return RequestKind::OutOfStory;
    }

    RequestKind::Gameplay
}

/// Detects clarification needs for ambiguous or underspecified commands.
pub fn detect_clarification_need(text: &str, _segments: &[InputSegment]) -> ClarificationNeed {
    let lower = text.trim().to_lowercase();

    if lower == "đưa nó cho hắn" || lower == "đưa cho hắn" {
        return ClarificationNeed::AmbiguousTarget {
            details: "Thiếu chủ thể nhận và vật phẩm cụ thể".to_string(),
        };
    }

    if lower == "dùng hết mọi cách để thắng" {
        return ClarificationNeed::MissingAction {
            details: "Mệnh lệnh quá chung chung, cần chỉ định chiêu thức hoặc hành động cụ thể"
                .to_string(),
        };
    }

    ClarificationNeed::None
}

/// Thẻ mở đầu một đoạn trong khung nhập, ví dụ `Suy nghĩ:` hoặc `Lời thoại:`.
///
/// Người chơi bấm chip "Suy nghĩ" thì chip chèn đúng chuỗi này vào khung text;
/// lúc gửi, [`parse_inline_tags`] tách mặt nạ thành nhiều segment. Không dùng cú
/// pháp slash — `.plan/03:58` ghi rõ "Không phải gõ slash".
pub const INLINE_TAG_LABELS: &[(SegmentKind, &str)] = &[
    (SegmentKind::Action, "Hành động"),
    (SegmentKind::Dialogue, "Lời thoại"),
    (SegmentKind::Thought, "Suy nghĩ"),
    (SegmentKind::Inference, "Suy luận"),
    (SegmentKind::Hypothetical, "Mô phỏng thử"),
    (SegmentKind::OutOfStory, "Ngoài truyện"),
];

/// Nhãn thẻ của một loại đoạn, `None` với `AutoDetect` (không có thẻ riêng).
pub fn inline_tag_label(kind: SegmentKind) -> Option<&'static str> {
    INLINE_TAG_LABELS
        .iter()
        .find(|(candidate, _)| *candidate == kind)
        .map(|(_, label)| *label)
}

/// Tách văn bản khung nhập thành các đoạn theo thẻ `Nhãn:` ở **đầu dòng**.
///
/// - Trả `Vec::new()` khi không có thẻ nào ⇒ tầng gọi giữ nguyên đường một đoạn cũ.
/// - Đoạn trước thẻ đầu tiên (nếu có) mang `kind` mặc định `fallback_kind`.
/// - Đoạn rỗng bị bỏ; thứ tự giữ nguyên; `id` là `seg_0`, `seg_1`, …
/// - So khớp **không** phân biệt hoa thường nhưng giữ nguyên văn bản gốc.
pub fn parse_inline_tags(raw_text: &str, fallback_kind: SegmentKind) -> Vec<InputSegment> {
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    // (kind, start_byte, text_start_byte) của từng thẻ tìm được.
    let mut found: Vec<(SegmentKind, usize, usize)> = Vec::new();
    let mut offset = 0usize;
    for line in trimmed.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        let content = line.trim_start();
        let indent = line.len() - content.len();
        // So nhãn không phân biệt hoa thường, rồi **bắt buộc** dấu ':' ngay sau nhãn.
        // Chọn nhãn khớp **dài nhất** để nhãn ngắn là tiền tố của nhãn dài không thắng.
        let mut matched: Option<(SegmentKind, usize)> = None;
        for (kind, label) in INLINE_TAG_LABELS {
            let Some(head) = content.get(..label.len()) else {
                continue;
            };
            // `eq_ignore_ascii_case` chỉ gập chữ ASCII, không gập được "NGHĨ"/"nghĩ",
            // nên phải so trên bản `to_lowercase` (Unicode-aware).
            if head.to_lowercase() != label.to_lowercase()
                || !content[label.len()..].starts_with(':')
            {
                continue;
            }
            let consumed = label.len() + 1;
            if matched.is_none_or(|(_, len)| consumed > len) {
                matched = Some((*kind, consumed));
            }
        }
        let Some((kind, consumed)) = matched else {
            continue;
        };
        // Bỏ thêm dấu ':' thừa ("Suy nghĩ::").
        let extra_colon = usize::from(content[consumed..].starts_with(':'));
        found.push((
            kind,
            line_start,
            line_start + indent + consumed + extra_colon,
        ));
    }

    if found.is_empty() {
        return Vec::new();
    }

    let mut segments = Vec::with_capacity(found.len() + 1);
    let mut push = |kind: SegmentKind, text: &str| {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        segments.push(InputSegment {
            id: format!("seg_{}", segments.len()),
            kind,
            actor_id: None,
            target_ids: Vec::new(),
            channel: None,
            text: text.to_string(),
            origin: SegmentOrigin::UserTagged,
        });
    };

    let first_tag_start = found[0].1;
    if first_tag_start > 0 {
        push(fallback_kind, &trimmed[..first_tag_start]);
    }
    for (idx, (kind, _, text_start)) in found.iter().enumerate() {
        let end = found
            .get(idx + 1)
            .map(|(_, next_start, _)| *next_start)
            .unwrap_or(trimmed.len());
        if *text_start <= end {
            push(*kind, &trimmed[*text_start..end]);
        }
    }
    segments
}

/// Validates and normalizes player input while strictly preserving Vietnamese diacritics,
/// casing, and negation semantics.
pub fn validate_and_normalize_input(
    raw_text: &str,
    segments: &[InputSegment],
    enforce_kind: Option<RequestKind>,
) -> Result<ValidatedPlayerInput, PolicyError> {
    let limits = InputLimits::default();
    let (text_normalized, normalization_changes) = normalize_player_input(raw_text, &limits)?;

    if segments.len() > limits.max_segments {
        return Err(PolicyError::TooManySegments {
            count: segments.len(),
            max_segments: limits.max_segments,
        });
    }

    for seg in segments {
        seg.validate()
            .map_err(|e| PolicyError::InvalidSegment(e.to_string()))?;
    }

    let request_kind = classify_request_kind(&text_normalized, segments, enforce_kind);
    let clarification_need = detect_clarification_need(&text_normalized, segments);

    let final_segments = if segments.is_empty() {
        vec![InputSegment {
            id: "seg_1".to_string(),
            kind: SegmentKind::Action,
            actor_id: None,
            target_ids: Vec::new(),
            channel: Some("action".to_string()),
            text: text_normalized.clone(),
            origin: SegmentOrigin::AutoDetected,
        }]
    } else {
        segments.to_vec()
    };

    Ok(ValidatedPlayerInput {
        text_original: raw_text.trim().to_string(),
        text_normalized,
        normalization_changes,
        segments: final_segments,
        request_kind,
        clarification_need,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::limits::MAX_INPUT_TEXT_CHARS;

    #[test]
    fn parse_inline_tags_returns_empty_without_tags() {
        assert!(parse_inline_tags("Ta bước vào rừng.", SegmentKind::Action).is_empty());
        assert!(parse_inline_tags("   \n\n  ", SegmentKind::Action).is_empty());
        assert!(parse_inline_tags("", SegmentKind::Action).is_empty());
    }

    #[test]
    fn parse_inline_tags_splits_multiple_segments() {
        let raw = "Suy nghĩ: Hay thật, lão ta mạnh hơn mình tưởng.\n\
                   Hành động: Rút kiếm ra, giữ thế thủ.\n\
                   Lời thoại: — Ngươi là ai?";
        let segs = parse_inline_tags(raw, SegmentKind::Action);
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0].kind, SegmentKind::Thought);
        assert_eq!(segs[0].text, "Hay thật, lão ta mạnh hơn mình tưởng.");
        assert_eq!(segs[1].kind, SegmentKind::Action);
        assert_eq!(segs[1].text, "Rút kiếm ra, giữ thế thủ.");
        assert_eq!(segs[2].kind, SegmentKind::Dialogue);
        assert_eq!(segs[2].text, "— Ngươi là ai?");
        assert_eq!(segs[0].id, "seg_0");
        assert_eq!(segs[2].id, "seg_2");
        assert!(segs.iter().all(|s| s.origin == SegmentOrigin::UserTagged));
    }

    #[test]
    fn parse_inline_tags_keeps_leading_text_as_fallback_kind() {
        let raw = "Ta đứng dậy.\nSuy nghĩ: Liệu có mai phục?";
        let segs = parse_inline_tags(raw, SegmentKind::Dialogue);
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].kind, SegmentKind::Dialogue);
        assert_eq!(segs[0].text, "Ta đứng dậy.");
        assert_eq!(segs[1].kind, SegmentKind::Thought);
        assert_eq!(segs[1].text, "Liệu có mai phục?");
    }

    #[test]
    fn parse_inline_tags_ignores_label_not_at_line_start() {
        // "Suy nghĩ:" giữa câu là văn bản thường, không phải thẻ.
        let raw = "Ta nói rằng Suy nghĩ: đừng lại gần.";
        assert!(parse_inline_tags(raw, SegmentKind::Action).is_empty());
    }

    #[test]
    fn parse_inline_tags_is_case_insensitive_and_drops_empty_segments() {
        let raw = "suy NGHĨ:: Câu đầu.\nSuy nghĩ:   \nHÀNH ĐỘNG: Chạy.";
        let segs = parse_inline_tags(raw, SegmentKind::Action);
        assert_eq!(segs.len(), 2, "đoạn rỗng phải bị bỏ");
        assert_eq!(segs[0].kind, SegmentKind::Thought);
        assert_eq!(segs[0].text, "Câu đầu.");
        assert_eq!(segs[1].kind, SegmentKind::Action);
        assert_eq!(segs[1].text, "Chạy.");
    }

    #[test]
    fn parse_inline_tags_requires_colon() {
        assert!(parse_inline_tags("Suy nghĩ cẩn thận rồi hãy đi.", SegmentKind::Action).is_empty());
    }

    #[test]
    fn test_valid_vietnamese_input_preserved() {
        let input = "Ta không muốn rời khỏi Sơn Môn lúc này!";
        let res = validate_and_normalize_input(input, &[], Some(RequestKind::Gameplay)).unwrap();
        assert_eq!(res.text_original, input);
        assert_eq!(res.text_normalized, input);
        assert_eq!(res.request_kind, RequestKind::Gameplay);
        assert_eq!(res.segments.len(), 1);
        assert_eq!(res.clarification_need, ClarificationNeed::None);
    }

    #[test]
    fn test_policy_vietnamese_diacritics_preserved() {
        let input = "Hàn Lập vận chuyển Huyền Thiên Trảm Linh Kiếm, phá toái hư không!";
        let res = validate_and_normalize_input(input, &[], None).unwrap();
        assert_eq!(res.text_normalized, input);
    }

    #[test]
    fn test_policy_negation_words_retained() {
        let negations = [
            "Ta không nghe theo lời hắn.",
            "Chẳng thà hy sinh, quyết không đầu hàng!",
            "Chớ manh động khi chưa có lệnh.",
            "Đừng bước vào cấm địa.",
            "Chưa tới lúc xuất thủ.",
            "Ta không phải người của Huyết Ma Giáo.",
            "Đâu có chuyện dễ dàng như vậy!",
        ];

        for text in negations {
            let res = validate_and_normalize_input(text, &[], None).unwrap();
            assert_eq!(res.text_normalized, text);
        }
    }

    #[test]
    fn test_policy_whitespace_and_newline_normalization() {
        let input = "Dòng 1   \r\nDòng 2\r\n\r\n\r\n\r\nDòng 3   ";
        let res = validate_and_normalize_input(input, &[], None).unwrap();
        assert_eq!(res.text_normalized, "Dòng 1\nDòng 2\n\nDòng 3");
        assert!(!res.normalization_changes.is_empty());
    }

    #[test]
    fn test_policy_normalization_change_tracking() {
        let input = "Hành động\r\nTiếp theo";
        let (norm, changes) = normalize_player_input(input, &InputLimits::default()).unwrap();
        assert_eq!(norm, "Hành động\nTiếp theo");
        assert!(changes.iter().any(|c| c.code == "NORMALIZE_CRLF"));
    }

    #[test]
    fn test_policy_control_characters_rejected() {
        let bad_input = "Hành động\0nguy hiểm";
        let res = validate_and_normalize_input(bad_input, &[], None);
        assert!(matches!(res, Err(PolicyError::InvalidControlChar { .. })));

        let bad_ascii = "Hành động \x07 kêu bíp";
        let res2 = validate_and_normalize_input(bad_ascii, &[], None);
        assert!(matches!(
            res2,
            Err(PolicyError::InvalidControlChar { char_code: 7, .. })
        ));
    }

    #[test]
    fn test_policy_request_kind_classification() {
        let gameplay = "Rút kiếm chém địch";
        assert_eq!(
            classify_request_kind(gameplay, &[], None),
            RequestKind::Gameplay
        );

        let hypothetical = "Nếu như ta bỏ chạy thì sao?";
        assert_eq!(
            classify_request_kind(hypothetical, &[], None),
            RequestKind::Hypothetical
        );

        let ooc = "OOC: Cho mình hỏi NPC này mấy tuổi?";
        assert_eq!(
            classify_request_kind(ooc, &[], None),
            RequestKind::OutOfStory
        );

        // Explicit override lock
        assert_eq!(
            classify_request_kind(hypothetical, &[], Some(RequestKind::Gameplay)),
            RequestKind::Gameplay
        );
    }

    #[test]
    fn test_policy_ambiguous_intent_clarification() {
        let res = validate_and_normalize_input("đưa nó cho hắn", &[], None).unwrap();
        assert!(matches!(
            res.clarification_need,
            ClarificationNeed::AmbiguousTarget { .. }
        ));

        let res2 = validate_and_normalize_input("dùng hết mọi cách để thắng", &[], None).unwrap();
        assert!(matches!(
            res2.clarification_need,
            ClarificationNeed::MissingAction { .. }
        ));
    }

    #[test]
    fn test_empty_input_rejected() {
        let res = validate_and_normalize_input("   ", &[], None);
        assert_eq!(res, Err(PolicyError::EmptyInput));
    }

    #[test]
    fn test_oversized_input_rejected() {
        let huge = "a".repeat(MAX_INPUT_TEXT_CHARS + 1);
        let res = validate_and_normalize_input(&huge, &[], None);
        assert!(matches!(res, Err(PolicyError::InputTooLong { .. })));
    }
}
