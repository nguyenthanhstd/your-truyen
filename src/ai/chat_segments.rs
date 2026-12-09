//! Tách phụ đề thoại thành segment ổn định để transcript cuộn mượt và export.
//!
//! Toàn bộ module là tầng thuần (0 I/O, 0 network): chỉ nhận `&str` / `&[Segment]` và trả
//! dữ liệu. Nhờ đó transcript cuộn theo segment ổn định, export giữ nguyên byte gốc, và
//! ngân sách ký tự được áp **trước** khi gửi provider.
//!
//! Quy tắc phân loại một dòng (đã `trim`):
//! 1. Bắt đầu bằng `"`, `“`, `”`, `‘` → [`SegmentKind::Dialogue`].
//! 2. Bắt đầu bằng `[` hoặc `(` → [`SegmentKind::SystemNote`].
//! 3. Có tiền tố `Tên:` với `Tên` dài 1..=[`MAX_SPEAKER_CHARS`] ký tự → [`SegmentKind::Dialogue`].
//! 4. Còn lại → [`SegmentKind::Narration`].
//!
//! Với dòng mở bằng dấu nháy, `speaker` lấy tiền tố trước dấu `:` đầu tiên nếu hợp lệ,
//! ngược lại là [`UNKNOWN_SPEAKER`] (`"?"`).

use serde::{Deserialize, Serialize};

/// Giới hạn ký tự tối đa của một tên người nói lấy từ tiền tố `Tên:`.
pub const MAX_SPEAKER_CHARS: usize = 32;

/// Tên người nói dùng khi dòng là thoại nhưng không suy ra được ai nói.
pub const UNKNOWN_SPEAKER: &str = "?";

/// Loại của một segment hiển thị.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum SegmentKind {
    /// Lời kể / dẫn truyện.
    Narration,
    /// Lời thoại của một nhân vật; `speaker` là tên hiển thị lấy từ tiền tố dòng.
    Dialogue { speaker: String },
    /// Ghi chú hệ thống, nằm trong `[...]` hoặc `(...)`.
    SystemNote,
}

/// Một segment đã tách, giữ nguyên byte gốc của dòng (kể cả `\n` cuối dòng).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// Số thứ tự, bắt đầu từ 0 và tăng dần theo dòng.
    pub sequence: u32,
    /// Loại segment.
    pub kind: SegmentKind,
    /// Nội dung gốc của dòng, bao gồm `\n` nếu dòng không phải dòng cuối.
    pub text: String,
}

/// Cắt `raw` thành các segment theo dòng. Dòng rỗng bị bỏ.
///
/// `text` của mỗi segment giữ nguyên `\n` cuối dòng, nên khi không có dòng rỗng thì
/// `join_segment_text(&split_into_segments(raw)) == raw`.
pub fn split_into_segments(raw: &str) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut sequence: u32 = 0;

    for piece in raw.split_inclusive('\n') {
        let trimmed = piece.trim();
        if trimmed.is_empty() {
            continue;
        }
        segments.push(Segment {
            sequence,
            kind: classify_line(trimmed),
            text: piece.to_string(),
        });
        sequence = sequence.saturating_add(1);
    }

    segments
}

/// Ghép lại text của mọi segment thành chuỗi liền mạch.
pub fn join_segment_text(segments: &[Segment]) -> String {
    let capacity: usize = segments.iter().map(|s| s.text.len()).sum();
    let mut joined = String::with_capacity(capacity);
    for segment in segments {
        joined.push_str(&segment.text);
    }
    joined
}

/// Trả `(sequence, byte_start, byte_end)` của từng segment trong chuỗi đã ghép.
pub fn segment_offsets(segments: &[Segment]) -> Vec<(u32, usize, usize)> {
    let mut offsets = Vec::with_capacity(segments.len());
    let mut cursor = 0usize;
    for segment in segments {
        let start = cursor;
        let end = start + segment.text.len();
        offsets.push((segment.sequence, start, end));
        cursor = end;
    }
    offsets
}

/// Số ký tự (không phải byte) của segment dài nhất; 0 khi rỗng.
pub fn max_segment_chars(segments: &[Segment]) -> usize {
    segments
        .iter()
        .map(|s| s.text.chars().count())
        .max()
        .unwrap_or(0)
}

/// Bỏ các segment ở cuối cho tới khi tổng số ký tự còn lại không vượt `budget_chars`.
///
/// Trả về **số segment đã bị bỏ**. Không bao giờ cắt nửa chừng một segment.
pub fn truncate_segments(segments: &mut Vec<Segment>, budget_chars: usize) -> usize {
    let mut used = 0usize;
    let mut keep = 0usize;

    for segment in segments.iter() {
        let len = segment.text.chars().count();
        if used + len > budget_chars {
            break;
        }
        used += len;
        keep += 1;
    }

    let removed = segments.len() - keep;
    segments.truncate(keep);
    removed
}

fn classify_line(line: &str) -> SegmentKind {
    let first = line.chars().next();

    if matches!(first, Some('"') | Some('“') | Some('”') | Some('‘')) {
        let speaker = speaker_before_colon(line).unwrap_or_else(|| UNKNOWN_SPEAKER.to_string());
        return SegmentKind::Dialogue { speaker };
    }

    if matches!(first, Some('[') | Some('(')) {
        return SegmentKind::SystemNote;
    }

    match speaker_before_colon(line) {
        Some(speaker) => SegmentKind::Dialogue { speaker },
        None => SegmentKind::Narration,
    }
}

/// Suy ra tên người nói từ tiền tố trước dấu `:` đầu tiên.
///
/// Trả `None` khi không có `:`, khi tiền tố rỗng, hoặc khi tiền tố dài hơn
/// [`MAX_SPEAKER_CHARS`] (khi đó dòng không phải dạng `Tên: nội dung`).
fn speaker_before_colon(line: &str) -> Option<String> {
    let colon = line.find(':')?;
    let prefix = line[..colon]
        .trim_start_matches(['"', '“', '”', '‘', '\''])
        .trim();
    let chars = prefix.chars().count();
    if chars == 0 || chars > MAX_SPEAKER_CHARS {
        return None;
    }
    Some(prefix.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "Gió thổi qua sân ngoại môn.\n\"Lâm Phong: đệ tới rồi.\"\n[Hệ thống] Đã lưu.\nSư huynh gật đầu: ừ.\n";

    #[test]
    fn chat_segments_split_classifies_lines() {
        let segments = split_into_segments(SAMPLE);

        assert_eq!(segments.len(), 4, "phải tách đúng 4 dòng");

        assert_eq!(segments[0].kind, SegmentKind::Narration);
        assert_eq!(
            segments[1].kind,
            SegmentKind::Dialogue {
                speaker: "Lâm Phong".to_string()
            },
            "dòng mở bằng nháy kép lấy tên trước dấu ':'"
        );
        assert_eq!(
            segments[2].kind,
            SegmentKind::SystemNote,
            "dòng mở bằng '[' là ghi chú hệ thống"
        );
        assert_eq!(
            segments[3].kind,
            SegmentKind::Dialogue {
                speaker: "Sư huynh gật đầu".to_string()
            },
            "dạng `Tên: nội dung` cũng là thoại"
        );

        // sequence tăng dần từ 0, không có lỗ hổng.
        let sequences: Vec<u32> = segments.iter().map(|s| s.sequence).collect();
        assert_eq!(sequences, vec![0, 1, 2, 3]);
    }

    #[test]
    fn chat_segments_join_reproduces_raw() {
        let segments = split_into_segments(SAMPLE);
        assert_eq!(
            join_segment_text(&segments),
            SAMPLE,
            "join phải dựng lại đúng byte gốc khi không có dòng rỗng"
        );

        // Dòng rỗng bị bỏ: join không còn dòng trống nhưng vẫn giữ thứ tự nội dung.
        let with_blank = "Dòng một.\n\nDòng hai.\n";
        let segments = split_into_segments(with_blank);
        assert_eq!(segments.len(), 2, "dòng rỗng bị bỏ");
        assert_eq!(join_segment_text(&segments), "Dòng một.\nDòng hai.\n");

        // Rỗng và chỉ có khoảng trắng → không segment nào.
        assert!(split_into_segments("").is_empty());
        assert!(split_into_segments("   \n\n\t\n").is_empty());
    }

    #[test]
    fn chat_segments_offsets_match_joined_bytes() {
        let segments = split_into_segments(SAMPLE);
        let joined = join_segment_text(&segments);
        let offsets = segment_offsets(&segments);

        assert_eq!(offsets.len(), segments.len());
        assert_eq!(offsets[0].0, 0);
        assert_eq!(offsets[0].1, 0, "segment đầu bắt đầu ở byte 0");

        for (idx, (sequence, start, end)) in offsets.iter().enumerate() {
            assert_eq!(*sequence, segments[idx].sequence);
            assert_eq!(
                &joined[*start..*end],
                segments[idx].text.as_str(),
                "lát cắt byte phải khớp text của segment"
            );
            if idx > 0 {
                assert_eq!(
                    *start,
                    offsets[idx - 1].2,
                    "byte_start phải liền mạch với byte_end trước đó"
                );
            }
        }

        assert_eq!(
            offsets.last().map(|o| o.2),
            Some(joined.len()),
            "segment cuối kết thúc ở hết chuỗi"
        );

        // Byte offset phải đúng cả khi có dấu tiếng Việt nhiều byte.
        let vietnamese = "Ắ ằ ễ ộ ư ỳ\nNarration thuần.\n";
        let segments = split_into_segments(vietnamese);
        let joined = join_segment_text(&segments);
        let offsets = segment_offsets(&segments);
        assert_eq!(&joined[offsets[0].1..offsets[0].2], "Ắ ằ ễ ộ ư ỳ\n");
        assert_eq!(offsets[1].1, "Ắ ằ ễ ộ ư ỳ\n".len());
    }

    #[test]
    fn chat_segments_truncate_respects_budget() {
        let mut segments = split_into_segments(SAMPLE);
        let total: usize = segments.iter().map(|s| s.text.chars().count()).sum();

        // Ngân sách đủ lớn: không bỏ gì.
        assert_eq!(truncate_segments(&mut segments, total), 0);
        assert_eq!(segments.len(), 4);

        // Ngân sách 0: bỏ sạch, không cắt nửa segment.
        let mut all = split_into_segments(SAMPLE);
        assert_eq!(truncate_segments(&mut all, 0), 4);
        assert!(all.is_empty());

        // Ngân sách vừa đủ hai dòng đầu.
        let first_two: usize = segments
            .iter()
            .take(2)
            .map(|s| s.text.chars().count())
            .sum();
        let mut partial = split_into_segments(SAMPLE);
        assert_eq!(truncate_segments(&mut partial, first_two), 2);
        assert_eq!(partial.len(), 2);
        let kept_chars: usize = partial.iter().map(|s| s.text.chars().count()).sum();
        assert!(
            kept_chars <= first_two,
            "tổng ký tự còn lại không được vượt ngân sách"
        );
        assert_eq!(
            partial[1].text, segments[1].text,
            "segment được giữ phải nguyên vẹn"
        );

        // Ngân sách lẻ một ký tự so với dòng thứ ba: dòng ba bị loại nguyên khối.
        let just_under = first_two + segments[2].text.chars().count() - 1;
        let mut edge = split_into_segments(SAMPLE);
        assert_eq!(truncate_segments(&mut edge, just_under), 2);
        assert_eq!(edge.len(), 2);
    }

    #[test]
    fn chat_segments_max_chars_and_sequence_are_monotonic() {
        let segments = split_into_segments(SAMPLE);
        let expected = segments
            .iter()
            .map(|s| s.text.chars().count())
            .max()
            .unwrap_or(0);
        assert_eq!(max_segment_chars(&segments), expected);
        assert_eq!(max_segment_chars(&[]), 0);

        for window in segments.windows(2) {
            assert!(
                window[0].sequence < window[1].sequence,
                "sequence phải tăng nghiêm ngặt"
            );
        }
    }

    #[test]
    fn chat_segments_kind_round_trips_through_serde() {
        let kind = SegmentKind::Dialogue {
            speaker: "Lâm Phong".to_string(),
        };
        let json = serde_json::to_string(&kind).expect("serialize SegmentKind");
        assert_eq!(json, r#"{"kind":"dialogue","speaker":"Lâm Phong"}"#);
        let back: SegmentKind = serde_json::from_str(&json).expect("deserialize SegmentKind");
        assert_eq!(back, kind);

        for kind in [
            SegmentKind::Narration,
            SegmentKind::SystemNote,
            SegmentKind::Dialogue {
                speaker: UNKNOWN_SPEAKER.to_string(),
            },
        ] {
            let json = serde_json::to_string(&kind).expect("serialize SegmentKind");
            let back: SegmentKind = serde_json::from_str(&json).expect("deserialize SegmentKind");
            assert_eq!(back, kind, "kind phải round-trip qua serde: {json}");
        }

        // Dòng thoại không suy ra được tên → speaker là "?".
        let segments = split_into_segments("\"Chỉ là một câu nói vô danh.\"\n");
        assert_eq!(
            segments[0].kind,
            SegmentKind::Dialogue {
                speaker: UNKNOWN_SPEAKER.to_string()
            }
        );

        // Dòng mở bằng nháy nhưng tiền tố quá dài vẫn là thoại vô danh, không phải Narration.
        let long_prefix = format!("\"{}: nội dung\"\n", "a".repeat(MAX_SPEAKER_CHARS + 5));
        let segments = split_into_segments(&long_prefix);
        assert_eq!(
            segments[0].kind,
            SegmentKind::Dialogue {
                speaker: UNKNOWN_SPEAKER.to_string()
            },
            "tiền tố quá dài thì speaker là \"?\""
        );

        // Không có dấu ':' và không mở bằng nháy → Narration.
        let segments = split_into_segments("Trời mưa rất to.\n");
        assert_eq!(segments[0].kind, SegmentKind::Narration);
    }
}
