//! Nghiệm thu T67: round-trip khối tường thuật qua văn bản thuần và qua JSON.
//!
//! Bất biến được kiểm:
//! 1. `parse_blocks(render_blocks_plain_text(parse_blocks(x)))` phải ra **đúng cùng**
//!    `Vec<NarrativeBlock>`. Nếu không, bản export/recap sẽ méo dần sau mỗi vòng lưu–đọc.
//! 2. Khối domain có `reader_visibility` phải round-trip qua JSON mà **không** mất hay
//!    đổi quyền đọc, không mất `speaker_id`/`channel`/`known_by_entity_ids`.

use std::collections::BTreeSet;

use your_truyen::ai::block_stream::kind_label_vi;
use your_truyen::ai::narrative_blocks::{
    BlockKind, NarrativeBlock, SCENE_TITLE_VI, blocks_to_json, choice_lines, count_by_kind,
    parse_blocks, render_blocks_plain_text,
};
use your_truyen::domain::ids::EntityId;
use your_truyen::domain::outcome::{
    EpistemicStatus, NarrativeBlock as DomainBlock, NarrativeBlockKind, ReaderVisibility,
};

const SAMPLE: &str = concat!(
    "## Cảnh\n",
    "Gió thổi qua sân ngoại môn.\n",
    "Sương còn chưa tan.\n",
    "\n",
    "## Thoại\n",
    "Lâm Phong chắp tay.\n",
    "\n",
    "## Gợi ý hành động\n",
    "- Đi tới sơn môn\n",
    "- Quan sát cổng\n",
    "\n",
    "[Gợi ý] Hỏi sư huynh về lệnh bài\n",
    "\n",
    "## Manh mối\n",
    "Lệnh bài khắc hình mây.\n",
    "\n",
    "## Kết quả\n",
    "Đã tới sơn môn.\n",
);

fn entity(raw: &str) -> EntityId {
    EntityId::new(raw).expect("entity id hợp lệ")
}

fn domain_block(
    id: &str,
    kind: NarrativeBlockKind,
    text: &str,
    visibility: ReaderVisibility,
    epistemic: EpistemicStatus,
    known_by: &[&str],
) -> DomainBlock {
    DomainBlock {
        id: id.to_string(),
        kind,
        speaker_id: Some(entity("player_1")),
        channel: Some("truyện".to_string()),
        text: text.to_string(),
        reader_visibility: visibility,
        epistemic_status: epistemic,
        known_by_entity_ids: known_by
            .iter()
            .map(|raw| entity(raw))
            .collect::<BTreeSet<_>>(),
    }
}

// ============================================================================
// Vòng 1: văn bản thuần (markdown 5 loại khối)
// ============================================================================

#[test]
fn round_trip_plain_text_is_a_fixed_point() {
    let first = parse_blocks(SAMPLE);
    assert!(
        !first.is_empty(),
        "SAMPLE phải tách ra được ít nhất một khối"
    );

    let rendered = render_blocks_plain_text(&first);
    let second = parse_blocks(&rendered);

    assert_eq!(
        second, first,
        "đọc lại bản render phải ra đúng cùng danh sách khối\n--- rendered ---\n{rendered}"
    );

    let third = parse_blocks(&render_blocks_plain_text(&second));
    assert_eq!(third, second, "render/parse phải idempotent sau vòng đầu");
}

#[test]
fn round_trip_plain_text_preserves_every_kind_count() {
    let blocks = parse_blocks(SAMPLE);
    let rendered = render_blocks_plain_text(&blocks);
    let reparsed = parse_blocks(&rendered);

    for kind in BlockKind::ALL {
        assert_eq!(
            count_by_kind(&reparsed, kind),
            count_by_kind(&blocks, kind),
            "số khối loại {} phải giữ nguyên sau round-trip",
            kind.as_str()
        );
    }
    assert_eq!(count_by_kind(&blocks, BlockKind::Scene), 1);
    assert_eq!(count_by_kind(&blocks, BlockKind::Dialogue), 1);
    assert_eq!(count_by_kind(&blocks, BlockKind::Clue), 1);
    assert_eq!(count_by_kind(&blocks, BlockKind::Outcome), 1);
}

#[test]
fn round_trip_plain_text_preserves_choice_lines_in_order() {
    let blocks = parse_blocks(SAMPLE);
    let expected = choice_lines(&blocks);
    assert_eq!(
        expected,
        vec![
            "Đi tới sơn môn".to_string(),
            "Quan sát cổng".to_string(),
            "Hỏi sư huynh về lệnh bài".to_string(),
        ],
        "thứ tự gợi ý phải đúng như văn bản gốc"
    );

    let reparsed = parse_blocks(&render_blocks_plain_text(&blocks));
    assert_eq!(
        choice_lines(&reparsed),
        expected,
        "gợi ý hành động phải giữ nguyên thứ tự và nội dung sau round-trip"
    );
}

#[test]
fn round_trip_plain_text_preserves_vietnamese_diacritics() {
    let blocks = parse_blocks(SAMPLE);
    let reparsed = parse_blocks(&render_blocks_plain_text(&blocks));
    let joined: String = reparsed.iter().map(|b| b.body.clone()).collect();

    for needle in [
        "Gió thổi",
        "Sương còn chưa tan",
        "Lâm Phong chắp tay",
        "Lệnh bài khắc hình mây",
    ] {
        assert!(
            joined.contains(needle),
            "mất nội dung tiếng Việt '{needle}' sau round-trip: {joined}"
        );
    }
}

#[test]
fn round_trip_plain_text_keeps_unknown_heading_as_scene() {
    let raw = "## Chương bí mật\nNội dung chương.\n";
    let blocks = parse_blocks(raw);
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].kind, BlockKind::Scene);
    assert_eq!(blocks[0].title_vi, "Chương bí mật");

    let reparsed = parse_blocks(&render_blocks_plain_text(&blocks));
    assert_eq!(
        reparsed, blocks,
        "tiêu đề lạ phải được giữ nguyên, không bị ghi đè"
    );
}

#[test]
fn round_trip_plain_text_of_empty_input_is_empty() {
    assert!(parse_blocks("").is_empty());
    assert_eq!(render_blocks_plain_text(&[]), "");
    assert!(parse_blocks(&render_blocks_plain_text(&[])).is_empty());
}

#[test]
fn round_trip_plain_text_fills_default_scene_title_when_missing() {
    let blocks = vec![NarrativeBlock {
        kind: BlockKind::Scene,
        title_vi: String::new(),
        body: "Sương tan.".to_string(),
    }];
    let rendered = render_blocks_plain_text(&blocks);
    assert!(
        rendered.starts_with(&format!("## {SCENE_TITLE_VI}\n")),
        "tiêu đề rỗng phải được thay bằng mặc định: {rendered}"
    );
    let reparsed = parse_blocks(&rendered);
    assert_eq!(reparsed[0].kind, BlockKind::Scene);
    assert_eq!(reparsed[0].body, "Sương tan.");
}

#[test]
fn round_trip_json_mirrors_plain_text_blocks() {
    let blocks = parse_blocks(SAMPLE);
    let json = blocks_to_json(&blocks);
    let array = json.as_array().expect("blocks_to_json phải trả mảng");
    assert_eq!(array.len(), blocks.len());

    for (idx, block) in blocks.iter().enumerate() {
        assert_eq!(array[idx]["kind"].as_str(), Some(block.kind.as_str()));
        assert_eq!(
            array[idx]["title_vi"].as_str(),
            Some(block.title_vi.as_str())
        );
        assert_eq!(array[idx]["body"].as_str(), Some(block.body.as_str()));
    }
}

// ============================================================================
// Vòng 2: khối domain có quyền đọc (typed save/export)
// ============================================================================

#[test]
fn round_trip_domain_block_json_preserves_visibility_and_speaker() {
    let original = domain_block(
        "b1",
        NarrativeBlockKind::Dialogue,
        "Ngươi tới muộn rồi.",
        ReaderVisibility::PlayerScene,
        EpistemicStatus::Fact,
        &["player_1", "npc_002"],
    );

    let json = serde_json::to_string(&original).expect("serialize");
    let back: DomainBlock = serde_json::from_str(&json).expect("deserialize");

    assert_eq!(back, original, "khối domain phải round-trip y hệt");
    assert_eq!(back.reader_visibility, ReaderVisibility::PlayerScene);
    assert_eq!(back.speaker_id, Some(entity("player_1")));
    assert_eq!(back.channel.as_deref(), Some("truyện"));
    assert_eq!(back.known_by_entity_ids.len(), 2);
}

#[test]
fn round_trip_domain_block_json_covers_every_visibility_and_epistemic() {
    let visibilities = [
        ReaderVisibility::PlayerScene,
        ReaderVisibility::Omniscient,
        ReaderVisibility::Restricted,
    ];
    let epistemics = [
        EpistemicStatus::Fact,
        EpistemicStatus::CharacterBelief,
        EpistemicStatus::Rumor,
        EpistemicStatus::Hypothetical,
        EpistemicStatus::Unknown,
    ];

    for visibility in visibilities {
        for epistemic in epistemics {
            let original = domain_block(
                "b_cross",
                NarrativeBlockKind::Thought,
                "Nội dung thử.",
                visibility,
                epistemic,
                &["npc_002"],
            );
            let json = serde_json::to_string(&original).unwrap();
            let back: DomainBlock = serde_json::from_str(&json).unwrap();
            assert_eq!(back.reader_visibility, visibility);
            assert_eq!(back.epistemic_status, epistemic);
            assert_eq!(back, original);
        }
    }
}

#[test]
fn round_trip_domain_block_json_covers_every_block_kind() {
    let kinds = [
        NarrativeBlockKind::Scene,
        NarrativeBlockKind::Action,
        NarrativeBlockKind::Dialogue,
        NarrativeBlockKind::Thought,
        NarrativeBlockKind::Inference,
        NarrativeBlockKind::Hypothetical,
        NarrativeBlockKind::System,
    ];
    for kind in kinds {
        let original = domain_block(
            "b_kind",
            kind,
            "Nội dung.",
            ReaderVisibility::PlayerScene,
            EpistemicStatus::Fact,
            &["player_1"],
        );
        let json = serde_json::to_string(&original).unwrap();
        let back: DomainBlock = serde_json::from_str(&json).unwrap();
        assert_eq!(back.kind, kind, "kind {kind:?} phải round-trip");
        assert_eq!(back, original);
    }
}

#[test]
fn round_trip_domain_block_detects_visibility_tampering() {
    let original = domain_block(
        "b_secret",
        NarrativeBlockKind::Thought,
        "Hắn giấu lệnh bài.",
        ReaderVisibility::Restricted,
        EpistemicStatus::CharacterBelief,
        &["npc_002"],
    );
    let json = serde_json::to_string(&original).unwrap();

    let tampered = json.replace(
        r#""reader_visibility":"restricted""#,
        r#""reader_visibility":"player_scene""#,
    );
    assert_ne!(tampered, json, "phép thay phải thực sự đổi JSON");

    let back: DomainBlock = serde_json::from_str(&tampered).unwrap();
    assert_ne!(
        back.reader_visibility, original.reader_visibility,
        "round-trip phải phát hiện được quyền đọc bị đổi, không im lặng chấp nhận"
    );
    assert!(
        back.known_by_entity_ids.contains(&entity("npc_002")),
        "danh sách người biết phải còn nguyên để tầng trên lọc lại"
    );
}

#[test]
fn round_trip_domain_block_survives_plain_text_bridge() {
    let blocks = [
        domain_block(
            "b1",
            NarrativeBlockKind::Scene,
            "Sương tan trên bậc đá.",
            ReaderVisibility::PlayerScene,
            EpistemicStatus::Fact,
            &["player_1"],
        ),
        domain_block(
            "b2",
            NarrativeBlockKind::Dialogue,
            "Ngươi tới muộn rồi.",
            ReaderVisibility::PlayerScene,
            EpistemicStatus::Fact,
            &["player_1"],
        ),
    ];

    let plain = blocks
        .iter()
        .map(|block| format!("## {}\n{}\n", kind_label_vi(block.kind), block.text))
        .collect::<String>();

    let parsed = parse_blocks(&plain);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].body, blocks[0].text);
    assert_eq!(parsed[1].body, blocks[1].text);

    let reparsed = parse_blocks(&render_blocks_plain_text(&parsed));
    assert_eq!(reparsed, parsed, "cầu nối sang markdown phải idempotent");
}
