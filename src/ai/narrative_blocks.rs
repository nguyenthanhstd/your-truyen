//! Khối tường thuật có cấu trúc (T66): đoạn văn, hội thoại, gợi ý hành động.
//!
//! Provider trả về văn bản tự do; module này biến nó thành danh sách khối có `kind` ổn
//! định để UI vẽ đúng kiểu (cảnh / thoại / gợi ý / manh mối / kết quả) và để export
//! không phải đoán lại. Toàn bộ là tầng thuần: 0 I/O, 0 phụ thuộc mạng.
//!
//! Cú pháp nhận diện trong `raw`:
//! - `## <tên>` — mở khối mới; `<tên>` khớp [`BlockKind::parse`] thì lấy đúng loại đó,
//!   không khớp thì là [`BlockKind::Scene`] và `title_vi` giữ nguyên văn.
//! - `[Gợi ý]` — mở khối [`BlockKind::Choice`], phần còn lại của dòng là `body`.
//! - `- ` — một gạch đầu dòng; mỗi dòng là một [`BlockKind::Choice`] riêng.
//! - Dòng còn lại — nối vào `body` của khối đang mở; nếu chưa có khối nào thì mở một
//!   khối [`BlockKind::Scene`].

use serde_json::{Value, json};

/// Tiêu đề tiếng Việt mặc định của một khối cảnh.
pub const SCENE_TITLE_VI: &str = "Cảnh";

/// Loại khối tường thuật.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    /// Đoạn kể cảnh vật, hành động dẫn truyện.
    Scene,
    /// Lời thoại của nhân vật.
    Dialogue,
    /// Gợi ý hành động cho người chơi.
    Choice,
    /// Manh mối / chi tiết hé lộ.
    Clue,
    /// Kết quả của lượt vừa rồi.
    Outcome,
}

impl BlockKind {
    /// Toàn bộ loại khối, theo đúng thứ tự hiển thị.
    pub const ALL: [Self; 5] = [
        Self::Scene,
        Self::Dialogue,
        Self::Choice,
        Self::Clue,
        Self::Outcome,
    ];

    /// Mã ổn định dùng cho export và test.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scene => "scene",
            Self::Dialogue => "dialogue",
            Self::Choice => "choice",
            Self::Clue => "clue",
            Self::Outcome => "outcome",
        }
    }

    /// Tiêu đề tiếng Việt mặc định.
    pub fn title_vi(self) -> &'static str {
        match self {
            Self::Scene => "Cảnh",
            Self::Dialogue => "Thoại",
            Self::Choice => "Gợi ý hành động",
            Self::Clue => "Manh mối",
            Self::Outcome => "Kết quả",
        }
    }

    /// Phân giải từ mã ascii (`"scene"`), tiêu đề tiếng Việt (`"Cảnh"`) hoặc tiêu đề
    /// tiếng Việt không phân biệt hoa thường.
    pub fn parse(raw: &str) -> Option<Self> {
        let needle = raw.trim();
        if needle.is_empty() {
            return None;
        }
        let lower = needle.to_lowercase();
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == lower || kind.title_vi().to_lowercase() == lower)
    }
}

/// Một khối tường thuật đã tách.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NarrativeBlock {
    /// Loại khối.
    pub kind: BlockKind,
    /// Tiêu đề hiển thị tiếng Việt.
    pub title_vi: String,
    /// Nội dung khối, chưa kèm tiêu đề.
    pub body: String,
}

impl NarrativeBlock {
    fn new(kind: BlockKind, title_vi: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            kind,
            title_vi: title_vi.into(),
            body: body.into(),
        }
    }
}

/// Tách `raw` thành các khối có cấu trúc. Dòng rỗng bị bỏ qua.
pub fn parse_blocks(raw: &str) -> Vec<NarrativeBlock> {
    let mut blocks: Vec<NarrativeBlock> = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some(heading) = trimmed.strip_prefix("## ") {
            let heading = heading.trim();
            let kind = BlockKind::parse(heading).unwrap_or(BlockKind::Scene);
            let title = if heading.is_empty() {
                kind.title_vi().to_string()
            } else {
                heading.to_string()
            };
            blocks.push(NarrativeBlock::new(kind, title, String::new()));
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("[Gợi ý]") {
            blocks.push(NarrativeBlock::new(
                BlockKind::Choice,
                BlockKind::Choice.title_vi(),
                rest.trim(),
            ));
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("- ") {
            blocks.push(NarrativeBlock::new(
                BlockKind::Choice,
                BlockKind::Choice.title_vi(),
                rest.trim(),
            ));
            continue;
        }

        match blocks.last_mut() {
            Some(current) => {
                if !current.body.is_empty() {
                    current.body.push('\n');
                }
                current.body.push_str(trimmed);
            }
            None => blocks.push(NarrativeBlock::new(
                BlockKind::Scene,
                SCENE_TITLE_VI,
                trimmed,
            )),
        }
    }

    blocks
}

/// Kết xuất lại thành văn bản thuần theo đúng cú pháp [`parse_blocks`] đọc được.
pub fn render_blocks_plain_text(blocks: &[NarrativeBlock]) -> String {
    let mut out = String::new();
    for (idx, block) in blocks.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str("## ");
        if block.title_vi.is_empty() {
            out.push_str(block.kind.title_vi());
        } else {
            out.push_str(&block.title_vi);
        }
        out.push('\n');
        if !block.body.is_empty() {
            out.push_str(&block.body);
            out.push('\n');
        }
    }
    out
}

/// Đếm số khối thuộc `kind`.
pub fn count_by_kind(blocks: &[NarrativeBlock], kind: BlockKind) -> usize {
    blocks.iter().filter(|block| block.kind == kind).count()
}

/// Câu gợi ý hành động, theo đúng thứ tự xuất hiện và bỏ dòng rỗng.
pub fn choice_lines(blocks: &[NarrativeBlock]) -> Vec<String> {
    blocks
        .iter()
        .filter(|block| block.kind == BlockKind::Choice)
        .flat_map(|block| block.body.lines())
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Chuyển sang JSON ổn định cho export / lưu trữ.
pub fn blocks_to_json(blocks: &[NarrativeBlock]) -> Value {
    Value::Array(
        blocks
            .iter()
            .map(|block| {
                json!({
                    "kind": block.kind.as_str(),
                    "title_vi": block.title_vi,
                    "body": block.body,
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "## Cảnh\nGió thổi qua sân ngoại môn.\nSương còn chưa tan.\n\n## Thoại\nLâm Phong chắp tay.\n\n## Gợi ý hành động\n- Đi tới sơn môn\n- Quan sát cổng\n\n[Gợi ý] Hỏi sư huynh về lệnh bài\n\n## Manh mối\nLệnh bài khắc hình mây.\n\n## Kết quả\nĐã tới sơn môn.\n";

    #[test]
    fn narrative_blocks_kind_all_is_complete_and_unique() {
        assert_eq!(BlockKind::ALL.len(), 5);

        let mut codes: Vec<&str> = BlockKind::ALL.iter().map(|k| k.as_str()).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), 5, "mỗi kind phải có mã riêng");

        let mut titles: Vec<&str> = BlockKind::ALL.iter().map(|k| k.title_vi()).collect();
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), 5, "mỗi kind phải có tiêu đề riêng");
    }

    #[test]
    fn narrative_blocks_kind_parse_accepts_code_and_vietnamese() {
        for kind in BlockKind::ALL {
            assert_eq!(
                BlockKind::parse(kind.as_str()),
                Some(kind),
                "parse phải nhận mã ascii {}",
                kind.as_str()
            );
            assert_eq!(
                BlockKind::parse(kind.title_vi()),
                Some(kind),
                "parse phải nhận tiêu đề tiếng Việt {}",
                kind.title_vi()
            );
            assert_eq!(
                BlockKind::parse(&kind.title_vi().to_uppercase()),
                Some(kind),
                "parse không phân biệt hoa thường"
            );
        }

        assert_eq!(BlockKind::parse(""), None);
        assert_eq!(BlockKind::parse("   "), None);
        assert_eq!(BlockKind::parse("không tồn tại"), None);

        assert_eq!(BlockKind::Scene.title_vi(), "Cảnh");
        assert_eq!(BlockKind::Dialogue.title_vi(), "Thoại");
        assert_eq!(BlockKind::Choice.title_vi(), "Gợi ý hành động");
        assert_eq!(BlockKind::Clue.title_vi(), "Manh mối");
        assert_eq!(BlockKind::Outcome.title_vi(), "Kết quả");
    }

    #[test]
    fn narrative_blocks_parse_blocks_recognises_all_markers() {
        let blocks = parse_blocks(SAMPLE);

        assert_eq!(count_by_kind(&blocks, BlockKind::Scene), 1);
        assert_eq!(count_by_kind(&blocks, BlockKind::Dialogue), 1);
        assert_eq!(
            count_by_kind(&blocks, BlockKind::Choice),
            4,
            "heading 'Gợi ý hành động' + hai bullet + một [Gợi ý] = bốn khối gợi ý"
        );
        assert_eq!(count_by_kind(&blocks, BlockKind::Clue), 1);
        assert_eq!(count_by_kind(&blocks, BlockKind::Outcome), 1);
        assert_eq!(blocks.len(), 8);

        assert_eq!(blocks[0].kind, BlockKind::Scene);
        assert_eq!(blocks[0].title_vi, "Cảnh");
        assert_eq!(
            blocks[0].body, "Gió thổi qua sân ngoại môn.\nSương còn chưa tan.",
            "các dòng liên tiếp nối vào cùng một khối, dòng rỗng bị bỏ"
        );

        assert_eq!(blocks[1].kind, BlockKind::Dialogue);
        assert_eq!(blocks[1].title_vi, "Thoại");

        assert_eq!(blocks[2].kind, BlockKind::Choice);
        assert_eq!(blocks[2].title_vi, "Gợi ý hành động");
        assert_eq!(
            blocks[2].body, "",
            "heading gợi ý không nuốt bullet phía sau"
        );
        assert_eq!(blocks[3].kind, BlockKind::Choice);
        assert_eq!(blocks[3].body, "Đi tới sơn môn");
        assert_eq!(blocks[4].body, "Quan sát cổng");
        assert_eq!(blocks[5].kind, BlockKind::Choice);
        assert_eq!(blocks[5].title_vi, "Gợi ý hành động");
        assert_eq!(blocks[5].body, "Hỏi sư huynh về lệnh bài");
        assert_eq!(blocks[6].kind, BlockKind::Clue);
        assert_eq!(blocks[7].kind, BlockKind::Outcome);

        // Dòng đầu không có heading vẫn thành khối cảnh mặc định.
        let orphan = parse_blocks("Chỉ một dòng trần.\n");
        assert_eq!(orphan.len(), 1);
        assert_eq!(orphan[0].kind, BlockKind::Scene);
        assert_eq!(orphan[0].title_vi, SCENE_TITLE_VI);
        assert_eq!(orphan[0].body, "Chỉ một dòng trần.");

        // Văn bản rỗng / toàn khoảng trắng → không khối.
        assert!(parse_blocks("").is_empty());
        assert!(parse_blocks("  \n\n\t\n").is_empty());

        // Heading lạ vẫn giữ nguyên văn tiêu đề nhưng rơi về Scene.
        let custom = parse_blocks("## Hồi ức\nMột chuyện cũ.\n");
        assert_eq!(custom[0].kind, BlockKind::Scene);
        assert_eq!(custom[0].title_vi, "Hồi ức");
    }

    #[test]
    fn narrative_blocks_choice_lines_and_counts() {
        let blocks = parse_blocks(SAMPLE);
        assert_eq!(
            choice_lines(&blocks),
            vec![
                "Đi tới sơn môn".to_string(),
                "Quan sát cổng".to_string(),
                "Hỏi sư huynh về lệnh bài".to_string(),
            ]
        );

        // Không có khối gợi ý → danh sách rỗng.
        assert!(choice_lines(&parse_blocks("## Cảnh\nMưa.\n")).is_empty());
        assert!(choice_lines(&[]).is_empty());

        // Hằng số đếm khớp tổng số khối.
        let total: usize = BlockKind::ALL
            .into_iter()
            .map(|kind| count_by_kind(&blocks, kind))
            .sum();
        assert_eq!(total, blocks.len());
    }

    #[test]
    fn narrative_blocks_render_and_json_round_trip() {
        let blocks = parse_blocks(SAMPLE);
        let rendered = render_blocks_plain_text(&blocks);

        // Kết xuất ra đúng cú pháp đọc lại được và giữ nguyên cấu trúc.
        let reparsed = parse_blocks(&rendered);
        assert_eq!(
            reparsed, blocks,
            "render rồi parse lại phải cho cùng danh sách khối"
        );

        let json = blocks_to_json(&blocks);
        let array = json.as_array().expect("blocks_to_json phải trả array");
        assert_eq!(array.len(), blocks.len());
        assert_eq!(array[0]["kind"], json!("scene"));
        assert_eq!(array[0]["title_vi"], json!("Cảnh"));
        assert_eq!(
            array[0]["body"],
            json!("Gió thổi qua sân ngoại môn.\nSương còn chưa tan.")
        );
        assert_eq!(array[2]["kind"], json!("choice"));

        // Mọi phần tử đều có đủ ba khoá và kind hợp lệ.
        for (idx, entry) in array.iter().enumerate() {
            assert_eq!(entry["kind"], json!(blocks[idx].kind.as_str()));
            assert_eq!(entry["title_vi"], json!(blocks[idx].title_vi));
            assert_eq!(entry["body"], json!(blocks[idx].body));
            assert!(
                BlockKind::parse(entry["kind"].as_str().expect("kind là chuỗi")).is_some(),
                "kind trong JSON phải parse ngược được"
            );
        }

        // Danh sách rỗng → array rỗng, không phải null.
        assert_eq!(blocks_to_json(&[]), json!([]));
        assert_eq!(render_blocks_plain_text(&[]), "");
    }
}
