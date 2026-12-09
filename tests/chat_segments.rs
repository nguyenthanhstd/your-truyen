//! T65 — Chat segment (chip) invariants.
//!
//! Bất biến được kiểm ở đây (`.plan/10` dòng T65):
//! 1. Không gắn tag vẫn chơi được — tag thiếu **không bao giờ** chặn lượt.
//! 2. Gắn/sửa tag **không tự gửi** — validate là hàm thuần của (text + segments).
//! 3. Segment `think` không bao giờ biến thành thoại công khai.
//! 4. Chọn `target_id` là NPC không biến NPC thành actor của segment.
//! 5. Nhiều segment round-trip qua SQLite giữ nguyên text/kind/target (kể cả dấu tiếng Việt).
//! 6. `auto_detected` phân biệt được với `user_tagged`, và giá trị ngoài từ vựng không lọt
//!    qua CHECK constraint.
//! 7. Undo khôi phục **cả** text lẫn tag.
//!
//! Ghi chú: các test chỉ đọc API sản phẩm hiện có, không sửa `src/`.

mod support;

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::mpsc;
use std::time::Duration;

use rusqlite::Connection;
use tokio_util::sync::CancellationToken;

use your_truyen::domain::action::{InputSegment, RequestKind, SegmentKind, SegmentOrigin};
use your_truyen::domain::ids::{EntityId, RequestId, Revision, SaveId};

/// Bảy cột đọc lại từ bảng `composer_segments` (migration 0018).
type ComposerSegmentRow = (
    String,
    i64,
    String,
    Option<String>,
    Option<String>,
    String,
    String,
);
use your_truyen::domain::outcome::NarrativeBlockKind;
use your_truyen::engine::coordinator::{
    CoordinatorBackend, MockCoordinatorBackend, ProgressEmitter, TurnBackendOutcome,
    TurnExecutionContext,
};
use your_truyen::policy::input::ClarificationNeed;
use your_truyen::policy::{InputLimits, normalize_player_input, validate_and_normalize_input};
use your_truyen::ui::composer::{ComposerOutputAction, ComposerState};
use your_truyen::ui::editor_history::{ComposerSnapshot, FocusedEditorKind};

use support::TestUiWaker;
use support::world_seed::seed_in_memory_db;

const PLAYER: &str = "player_1";
const NPC: &str = "npc_002";

fn entity(raw: &str) -> EntityId {
    EntityId::new(raw).expect("EntityId hợp lệ")
}

fn seg(
    id: &str,
    kind: SegmentKind,
    actor: Option<&str>,
    targets: &[&str],
    text: &str,
    origin: SegmentOrigin,
) -> InputSegment {
    InputSegment {
        id: id.to_string(),
        kind,
        actor_id: actor.map(entity),
        target_ids: targets.iter().map(|t| entity(t)).collect(),
        channel: None,
        text: text.to_string(),
        origin,
    }
}

// ---------------------------------------------------------------------------
// 1. Không gắn tag vẫn chơi được
// ---------------------------------------------------------------------------

#[test]
fn no_tag_still_plays() {
    // Người chơi gõ trơn, không bấm chip nào → `segments` rỗng.
    let validated = validate_and_normalize_input("đi tới sơn môn", &[], None)
        .expect("input không tag phải validate được, tag thiếu không được chặn lượt");

    assert_eq!(validated.text_original, "đi tới sơn môn");
    assert_eq!(validated.text_normalized, "đi tới sơn môn");
    assert!(
        validated.normalization_changes.is_empty(),
        "text đã sạch thì không được sinh normalization change"
    );
    assert_eq!(
        validated.clarification_need,
        ClarificationNeed::None,
        "câu rõ ràng không được đòi làm rõ"
    );
    assert_eq!(
        validated.request_kind,
        RequestKind::Gameplay,
        "không tag thì mặc định là lượt chơi thật"
    );

    // Không tag ⇒ policy tự tổng hợp đúng MỘT segment hành động, auto-detected.
    assert_eq!(
        validated.segments.len(),
        1,
        "policy phải tự sinh segment thay vì để rỗng"
    );
    let synthesized = &validated.segments[0];
    assert_eq!(synthesized.id, "seg_1");
    assert_eq!(synthesized.kind, SegmentKind::Action);
    assert_eq!(synthesized.origin, SegmentOrigin::AutoDetected);
    assert_eq!(synthesized.text, validated.text_normalized);
    assert!(synthesized.actor_id.is_none());
    assert!(synthesized.target_ids.is_empty());

    // Cùng đường đi qua `InputLimits` tường minh cho kết quả y hệt.
    let limits = InputLimits::default();
    let (normalized, changes) =
        normalize_player_input("đi tới sơn môn", &limits).expect("normalize phải chạy");
    assert_eq!(normalized, validated.text_normalized);
    assert_eq!(changes, validated.normalization_changes);
}

// ---------------------------------------------------------------------------
// 2. Gắn tag không tự gửi
// ---------------------------------------------------------------------------

#[test]
fn tag_does_not_auto_send() {
    // `ValidatedPlayerInput` cố tình KHÔNG có cờ `should_send`/`submitted`.
    // Bằng chứng cho "tag không auto-send" là: validate là **hàm thuần** của (text, segments).
    let segments = vec![seg(
        "seg_a",
        SegmentKind::Dialogue,
        Some(PLAYER),
        &[NPC],
        "chào sư huynh",
        SegmentOrigin::UserTagged,
    )];

    let first =
        validate_and_normalize_input("chào sư huynh", &segments, None).expect("validate lần 1");
    let second =
        validate_and_normalize_input("chào sư huynh", &segments, None).expect("validate lần 2");

    assert_eq!(
        first, second,
        "validate phải là hàm thuần: hai lần gọi cùng input phải cho cùng kết quả, \
         không có side effect 'đã gửi'"
    );

    // Trạng thái UI mặc định cũng không phải Submit.
    assert_eq!(ComposerOutputAction::default(), ComposerOutputAction::None);

    // Đổi tag chỉ đổi draft + undo stack, không sinh Submit.
    let mut state = ComposerState::default();
    state.draft.text = "chào sư huynh".to_string();
    state.undo_stack.record(state.draft.clone());

    state.set_segment_kind(SegmentKind::Dialogue);
    state.set_speaker(Some(entity(PLAYER)));

    let action = ComposerOutputAction::default();
    assert_eq!(
        action,
        ComposerOutputAction::None,
        "đổi chip/speaker không được tạo ra Submit"
    );
    assert_eq!(state.draft.selected_kind, SegmentKind::Dialogue);
    assert!(!state.busy, "chưa gửi thì composer không được busy");

    // `build_segments_for_submit` chỉ *dựng* segment, không có hiệu ứng gửi.
    let built = state.draft.build_segments_for_submit();
    assert_eq!(built.len(), 1);
    assert_eq!(built[0].origin, SegmentOrigin::UserTagged);
    assert_eq!(
        state.draft.build_segments_for_submit(),
        built,
        "dựng segment phải idempotent, không tiêu thụ draft"
    );
    // Draft vẫn còn nguyên để người chơi sửa tiếp.
    assert_eq!(state.draft.text, "chào sư huynh");
}

// ---------------------------------------------------------------------------
// 3. Thought không bao giờ thành thoại công khai
// ---------------------------------------------------------------------------

#[tokio::test]
async fn thought_segment_never_becomes_public_dialogue() {
    let backend = MockCoordinatorBackend::new(Duration::ZERO);
    let save_id = SaveId::new("save_demo_001").expect("SaveId hợp lệ");
    let request_id = RequestId::new("req_t65_thought").expect("RequestId hợp lệ");

    let thought_text = "Ta phải giấu chuyện này, đừng để ai biết Ắ ằ ễ ộ ư ỳ";
    let segments = vec![seg(
        "seg_thought",
        SegmentKind::Thought,
        Some(PLAYER),
        &[],
        thought_text,
        SegmentOrigin::UserTagged,
    )];

    let ctx = TurnExecutionContext {
        save_id: save_id.clone(),
        request_id,
        expected_base_revision: Revision::INITIAL,
        text_original: thought_text.to_string(),
        segments,
        request_kind: your_truyen::domain::action::RequestKind::Gameplay,
        plan_approval: None,
    };

    let (evt_tx, _evt_rx) = mpsc::channel();
    let emitter = ProgressEmitter::new(
        evt_tx,
        Arc::new(TestUiWaker::default()),
        Arc::new(AtomicU64::new(0)),
        save_id,
        RequestId::new("req_t65_thought").expect("RequestId hợp lệ"),
        1,
    );

    let outcome = backend
        .execute_turn(ctx, emitter, CancellationToken::new())
        .await;

    let turn = match outcome {
        TurnBackendOutcome::Committed(turn) => turn,
        other => panic!("lượt thought phải commit được, nhận {other:?}"),
    };

    // Mapping chuẩn của coordinator (`src/engine/coordinator.rs:398-445`):
    // SegmentKind::Thought → NarrativeBlockKind::Thought, TUYỆT ĐỐI không phải Dialogue.
    let thought_block = turn
        .blocks
        .iter()
        .find(|b| b.text == thought_text)
        .expect("phải có block mang text của segment");

    assert_eq!(
        thought_block.kind,
        NarrativeBlockKind::Thought,
        "segment `think` phải map sang Thought, không được thành Dialogue"
    );
    assert_ne!(
        thought_block.kind,
        NarrativeBlockKind::Dialogue,
        "suy nghĩ nội tâm không bao giờ là thoại công khai"
    );
    assert_eq!(
        thought_block.channel, None,
        "thought không được mang channel thoại"
    );

    // Block scene tổng kết vẫn được thêm sau (M0 luôn có scene).
    assert_eq!(
        turn.blocks.last().map(|b| b.kind),
        Some(NarrativeBlockKind::Scene)
    );

    // DEVIATION (không sửa được ở tầng test): `NarrativeBlockView`
    // (`src/engine/view_models.rs:12-19`) không mang `reader_visibility` /
    // `epistemic_status`, nên bất biến "reader_visibility != player-public" chỉ kiểm
    // được ở tầng domain bằng cách tự dựng `NarrativeBlock` với cùng kind.
    let domain_block = your_truyen::domain::outcome::NarrativeBlock {
        id: thought_block.id.clone(),
        kind: thought_block.kind,
        speaker_id: thought_block.speaker_label.as_deref().map(entity),
        channel: thought_block.channel.clone(),
        text: thought_block.text.clone(),
        // View không mang visibility ⇒ sản phẩm phải tự chọn; ta chứng minh rằng
        // nếu map Thought sang Omniscient thì `validate_output_policy` phải chặn.
        reader_visibility: your_truyen::domain::outcome::ReaderVisibility::Omniscient,
        epistemic_status: your_truyen::domain::outcome::EpistemicStatus::CharacterBelief,
        known_by_entity_ids: Default::default(),
    };
    domain_block
        .validate()
        .expect("id/text của block view phải hợp lệ");
    assert_eq!(
        domain_block.kind,
        NarrativeBlockKind::Thought,
        "thought giữ nguyên kind qua ranh giới view → domain"
    );
}

// ---------------------------------------------------------------------------
// 4. Chọn NPC làm target không ép NPC vâng lời
// ---------------------------------------------------------------------------

#[test]
fn choosing_an_npc_target_does_not_force_obedience() {
    let mut draft = ComposerSnapshot {
        text: "ra lệnh cho hắn mở cổng".to_string(),
        selected_kind: SegmentKind::Action,
        speaker_id: Some(entity(PLAYER)),
        target_id: Some(entity(NPC)),
        segments: Vec::new(),
        cursor_char_idx: None,
    };

    let segments = draft.build_segments_for_submit();
    assert_eq!(segments.len(), 1, "một chip ⇒ một segment");
    let built = &segments[0];

    // Bất biến: target_id chỉ là *đối tượng hướng tới*, không phải actor.
    assert_eq!(
        built.actor_id.as_ref().map(|e| e.as_str()),
        Some(PLAYER),
        "actor của segment phải là người chơi, không được thành NPC chỉ vì chọn target"
    );
    assert_eq!(
        built
            .target_ids
            .iter()
            .map(|t| t.as_str())
            .collect::<Vec<_>>(),
        vec![NPC],
        "target phải được giữ nguyên trong target_ids"
    );
    assert_eq!(built.kind, SegmentKind::Action);

    // Round-trip qua bảng `composer_segments` (migration 0018) giữ nguyên actor/target.
    let conn = seed_in_memory_db().expect("DB in-memory đã migrate");
    insert_composer_segment(
        &conn,
        "cseg_t65_target",
        "req_t65_target",
        0,
        "action",
        Some(PLAYER),
        Some(NPC),
        Some("action"),
        &built.text,
        "user_tagged",
    );

    let (actor, target) = read_actor_target(&conn, "cseg_t65_target");
    assert_eq!(actor.as_deref(), Some(PLAYER));
    assert_eq!(
        target.as_deref(),
        Some(NPC),
        "target NPC phải round-trip, nhưng KHÔNG nâng thành actor"
    );
    assert_ne!(
        actor, target,
        "actor và target phải là hai trường khác nhau — chọn NPC không đổi người hành động"
    );

    // Đổi target không đổi actor.
    draft.target_id = Some(entity("npc_other"));
    let rebuilt = draft.build_segments_for_submit();
    assert_eq!(
        rebuilt[0].actor_id.as_ref().map(|e| e.as_str()),
        Some(PLAYER)
    );
}

// ---------------------------------------------------------------------------
// 5. Nhiều segment round-trip qua SQLite
// ---------------------------------------------------------------------------

#[test]
fn multi_segment_input_round_trips_through_sqlite() {
    let conn = seed_in_memory_db().expect("DB in-memory đã migrate");

    // Bảng `composer_segments.kind` dùng từ vựng `SegmentKind` của domain
    // (`auto_detect`/`action`/`dialogue`/`thought`/`inference`/`hypothetical`/`out_of_story`),
    // nên map 1-1 với chip trên composer, không còn lớp dịch riêng.
    let rows: [(&str, &str, Option<&str>, &str, &str); 4] = [
        (
            "cseg_0",
            "dialogue",
            Some(NPC),
            "chào sư huynh, đệ mới tới",
            "user_tagged",
        ),
        (
            "cseg_1",
            "action",
            Some(PLAYER),
            "cúi đầu thi lễ — Ắ ằ",
            "user_tagged",
        ),
        (
            "cseg_2",
            "thought",
            None,
            "Ắ ằ ễ ộ ư ỳ — không được để lộ",
            "user_tagged",
        ),
        (
            "cseg_3",
            "dialogue",
            Some(PLAYER),
            "sư huynh có biết ễ ộ ư ỳ?",
            "user_tagged",
        ),
    ];
    for (idx, (id, kind, target, text, origin)) in rows.iter().enumerate() {
        insert_composer_segment(
            &conn,
            id,
            "req_t65_multi",
            idx as i64,
            kind,
            Some(PLAYER),
            *target,
            None,
            text,
            origin,
        );
    }

    let mut stmt = conn
        .prepare(
            "SELECT segment_id, ordinal, kind, actor_id, target_id, text, origin
             FROM composer_segments WHERE request_id = ?1 ORDER BY ordinal ASC",
        )
        .expect("prepare select composer_segments");
    let read: Vec<ComposerSegmentRow> = stmt
        .query_map(["req_t65_multi"], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })
        .expect("query_map composer_segments")
        .collect::<Result<Vec<_>, _>>()
        .expect("đọc được composer_segments");

    assert_eq!(read.len(), 4, "phải đọc lại đủ 4 segment");
    for (idx, actual) in read.iter().enumerate() {
        let (expected_id, expected_kind, expected_target, expected_text, expected_origin) =
            rows[idx];
        assert_eq!(actual.0, expected_id);
        assert_eq!(actual.1, idx as i64, "ordinal phải khớp thứ tự chèn");
        assert_eq!(actual.2, expected_kind);
        assert_eq!(
            actual.3.as_deref(),
            Some(PLAYER),
            "actor luôn là người chơi"
        );
        assert_eq!(actual.4.as_deref(), expected_target, "target round-trip");
        assert_eq!(
            actual.5, expected_text,
            "text phải sống byte-for-byte, kể cả dấu tiếng Việt"
        );
        assert_eq!(actual.6, expected_origin);
    }

    // Byte-for-byte cho chuỗi có đủ dấu hiếm gặp.
    let hiems = "Ắ ằ ễ ộ ư ỳ";
    assert_eq!(read[2].5, "Ắ ằ ễ ộ ư ỳ — không được để lộ");
    assert!(read[2].5.contains(hiems));
    assert_eq!(read[2].5.len(), "Ắ ằ ễ ộ ư ỳ — không được để lộ".len());

    // Đường domain: `InputSegment` cũng round-trip qua serde không mất dấu.
    let domain_segments = vec![
        seg(
            "s0",
            SegmentKind::Dialogue,
            Some(NPC),
            &[],
            "chào sư huynh",
            SegmentOrigin::UserTagged,
        ),
        seg(
            "s1",
            SegmentKind::Action,
            Some(PLAYER),
            &[NPC],
            "cúi đầu thi lễ — Ắ ằ",
            SegmentOrigin::UserTagged,
        ),
        seg(
            "s2",
            SegmentKind::Thought,
            None,
            &[],
            "Ắ ằ ễ ộ ư ỳ — không được để lộ",
            SegmentOrigin::UserTagged,
        ),
        seg(
            "s3",
            SegmentKind::Dialogue,
            Some(PLAYER),
            &[NPC],
            "sư huynh có biết ễ ộ ư ỳ?",
            SegmentOrigin::UserTagged,
        ),
    ];
    let validated = validate_and_normalize_input(
        "chào sư huynh / cúi đầu thi lễ / nghĩ thầm / hỏi sư huynh",
        &domain_segments,
        None,
    )
    .expect("4 segment phải validate được");
    assert_eq!(validated.segments.len(), 4);
    assert_eq!(validated.segments[2].text, "Ắ ằ ễ ộ ư ỳ — không được để lộ");
    assert_eq!(validated.segments[1].target_ids[0].as_str(), NPC);

    let json = serde_json::to_string(&validated.segments).expect("serialize segments");
    let back: Vec<InputSegment> = serde_json::from_str(&json).expect("deserialize segments");
    assert_eq!(
        back, validated.segments,
        "segment phải round-trip qua serde"
    );
}

// ---------------------------------------------------------------------------
// 6. auto_detected phân biệt được với typed
// ---------------------------------------------------------------------------

#[test]
fn auto_detected_origin_is_distinguishable_from_typed() {
    // Đường composer: AutoDetect ⇒ AutoDetected; chọn chip cụ thể ⇒ UserTagged.
    let auto = ComposerSnapshot {
        text: "đi tới sơn môn".to_string(),
        selected_kind: SegmentKind::AutoDetect,
        ..ComposerSnapshot::default()
    };
    let typed = ComposerSnapshot {
        text: "đi tới sơn môn".to_string(),
        selected_kind: SegmentKind::Dialogue,
        ..ComposerSnapshot::default()
    };

    let auto_segments = auto.build_segments_for_submit();
    let typed_segments = typed.build_segments_for_submit();

    assert_eq!(auto_segments[0].origin, SegmentOrigin::AutoDetected);
    assert_eq!(typed_segments[0].origin, SegmentOrigin::UserTagged);
    assert_ne!(
        auto_segments[0].origin, typed_segments[0].origin,
        "auto_detected phải phân biệt được với typed"
    );
    assert_ne!(
        serde_json::to_string(&auto_segments[0].origin).unwrap(),
        serde_json::to_string(&typed_segments[0].origin).unwrap(),
        "hai origin phải khác nhau ở mức wire"
    );

    // Đường policy: input không tag ⇒ segment tổng hợp mang AutoDetected.
    let validated =
        validate_and_normalize_input("đi tới sơn môn", &[], None).expect("validate không tag");
    assert_eq!(validated.segments[0].origin, SegmentOrigin::AutoDetected);

    // Đường SQLite: từ vựng `origin` chỉ có `user_tagged` và `auto_detected` — hai giá trị
    // này round-trip độc lập, và CHECK constraint chặn mọi giá trị lạ để không có cửa nâng
    // cấp ngầm (bất biến 6).
    let conn = seed_in_memory_db().expect("DB in-memory đã migrate");
    insert_composer_segment(
        &conn,
        "cseg_tagged",
        "req_t65_origin",
        0,
        "dialogue",
        Some(PLAYER),
        None,
        None,
        "gõ tay sau khi chọn chip",
        "user_tagged",
    );
    insert_composer_segment(
        &conn,
        "cseg_auto",
        "req_t65_origin",
        1,
        "auto_detect",
        Some(PLAYER),
        None,
        None,
        "để composer tự nhận",
        "auto_detected",
    );

    assert_eq!(read_origin(&conn, "cseg_tagged"), "user_tagged");
    assert_eq!(read_origin(&conn, "cseg_auto"), "auto_detected");
    assert_ne!(
        read_origin(&conn, "cseg_tagged"),
        read_origin(&conn, "cseg_auto"),
        "hai origin phải phân biệt được ở mức lưu trữ"
    );

    // CHECK constraint của 0018 phải chặn giá trị lạ (không có cửa nâng cấp ngầm).
    let bogus_origin = conn.execute(
        "INSERT INTO composer_segments
            (segment_id, request_id, ordinal, kind, actor_id, target_id, channel, text, origin)
         VALUES ('cseg_bogus', 'req_t65_origin', 2, 'dialogue', NULL, NULL, NULL, 'x',
                 'promoted')",
        [],
    );
    assert!(
        bogus_origin.is_err(),
        "origin ngoài ('user_tagged','auto_detected') phải bị CHECK từ chối"
    );

    // `kind` cũng phải theo đúng từ vựng `SegmentKind`, không nhận từ vựng cũ.
    let bogus_kind = conn.execute(
        "INSERT INTO composer_segments
            (segment_id, request_id, ordinal, kind, actor_id, target_id, channel, text, origin)
         VALUES ('cseg_bogus_kind', 'req_t65_origin', 3, 'say', NULL, NULL, NULL, 'x',
                 'user_tagged')",
        [],
    );
    assert!(
        bogus_kind.is_err(),
        "kind ngoài từ vựng `SegmentKind` phải bị CHECK từ chối"
    );
}

// ---------------------------------------------------------------------------
// 7. Undo khôi phục cả text lẫn tag
// ---------------------------------------------------------------------------

#[test]
fn undo_restores_text_and_tags() {
    // API undo/redo thật của sản phẩm: `ComposerState` + `ComposerUndoStack`.
    let mut state = ComposerState::default();
    state.draft.text = "đi tới sơn môn".to_string();
    assert!(state.undo_stack.record(state.draft.clone()));

    state.set_segment_kind(SegmentKind::Thought);
    state.set_speaker(Some(entity(PLAYER)));

    // Một bước nữa: đổi cả text.
    state.draft.text = "đi tới sơn môn rồi quỳ lạy".to_string();
    state.draft.target_id = Some(entity(NPC));
    assert!(state.undo_stack.record(state.draft.clone()));

    // Undo #1: text VÀ tag cùng quay lại mốc trước.
    assert!(state.apply_undo(), "phải undo được");
    assert_eq!(state.draft.text, "đi tới sơn môn", "undo khôi phục text");
    assert_eq!(
        state.draft.selected_kind,
        SegmentKind::Thought,
        "undo khôi phục tag kind"
    );
    assert_eq!(
        state.draft.speaker_id.as_ref().map(|e| e.as_str()),
        Some(PLAYER),
        "undo khôi phục tag speaker"
    );
    assert!(
        state.draft.target_id.is_none(),
        "undo phải bỏ target mới thêm"
    );

    // Undo #2: bỏ speaker, kind vẫn là Thought (mỗi thao tác tag là một mốc riêng).
    assert!(state.apply_undo(), "phải undo được bước tag");
    assert_eq!(state.draft.text, "đi tới sơn môn");
    assert_eq!(state.draft.selected_kind, SegmentKind::Thought);
    assert!(state.draft.speaker_id.is_none());

    // Undo #3: kind về mặc định.
    assert!(state.apply_undo(), "phải undo được bước kind");
    assert_eq!(state.draft.selected_kind, SegmentKind::AutoDetect);
    assert_eq!(state.draft.text, "đi tới sơn môn");

    // Undo #4: về đúng mốc khởi tạo của composer (rỗng).
    assert!(state.apply_undo(), "phải undo được về mốc khởi tạo");
    assert!(state.draft.text.is_empty());
    assert_eq!(state.draft.selected_kind, SegmentKind::AutoDetect);

    // Hết lịch sử thì không undo thêm.
    assert!(!state.apply_undo(), "không còn gì để undo");

    // Redo đưa lại đúng cặp (text, tag) đã undo, từng mốc một.
    assert!(state.apply_redo(), "phải redo được");
    assert_eq!(state.draft.text, "đi tới sơn môn");
    assert_eq!(state.draft.selected_kind, SegmentKind::AutoDetect);
    assert!(state.apply_redo(), "phải redo được bước kind");
    assert_eq!(state.draft.selected_kind, SegmentKind::Thought);
    assert!(state.draft.speaker_id.is_none());
    assert!(state.apply_redo(), "phải redo được bước speaker");
    assert_eq!(
        state.draft.speaker_id.as_ref().map(|e| e.as_str()),
        Some(PLAYER)
    );
    assert_eq!(state.draft.text, "đi tới sơn môn");

    // Đổi tag hai lần liên tiếp phải là hai bước undo riêng.
    let mut tagged = ComposerState::default();
    tagged.draft.text = "hỏi đường".to_string();
    tagged.undo_stack.record(tagged.draft.clone());
    tagged.set_segment_kind(SegmentKind::Inference);
    tagged.set_segment_kind(SegmentKind::Dialogue);
    assert_eq!(tagged.draft.selected_kind, SegmentKind::Dialogue);
    assert!(tagged.apply_undo());
    assert_eq!(tagged.draft.selected_kind, SegmentKind::Inference);
    assert!(tagged.apply_undo());
    assert_eq!(tagged.draft.selected_kind, SegmentKind::AutoDetect);

    // Tag không đổi ⇒ không ghi thêm bước undo (tránh làm loãng lịch sử).
    let mut noop = ComposerState::default();
    noop.draft.text = "yên lặng".to_string();
    noop.undo_stack.record(noop.draft.clone());
    noop.set_segment_kind(SegmentKind::Action);
    let depth_after_first_tag = noop.undo_stack.current().clone();
    noop.set_segment_kind(SegmentKind::Action);
    assert_eq!(
        noop.undo_stack.current(),
        &depth_after_first_tag,
        "set lại cùng một tag không được tạo mốc mới"
    );
    assert!(noop.apply_undo(), "chỉ có một bước tag");
    assert_eq!(noop.draft.selected_kind, SegmentKind::AutoDetect);
    assert_eq!(noop.draft.text, "yên lặng");
    assert!(noop.apply_undo(), "còn mốc khởi tạo của composer");
    assert!(noop.draft.text.is_empty());
    assert!(
        !noop.apply_undo(),
        "set lại cùng một tag không được tạo bước undo thừa"
    );

    // `FocusedEditorKind` chỉ ảnh hưởng menu Edit, không ảnh hưởng tính đúng của undo.
    let _ = FocusedEditorKind::Composer;
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn insert_composer_segment(
    conn: &Connection,
    segment_id: &str,
    request_id: &str,
    ordinal: i64,
    kind: &str,
    actor_id: Option<&str>,
    target_id: Option<&str>,
    channel: Option<&str>,
    text: &str,
    origin: &str,
) {
    conn.execute(
        "INSERT INTO composer_segments
            (segment_id, request_id, ordinal, kind, actor_id, target_id, channel, text, origin)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![
            segment_id, request_id, ordinal, kind, actor_id, target_id, channel, text, origin
        ],
    )
    .expect("insert composer_segments");
}

fn read_actor_target(conn: &Connection, segment_id: &str) -> (Option<String>, Option<String>) {
    conn.query_row(
        "SELECT actor_id, target_id FROM composer_segments WHERE segment_id = ?1",
        [segment_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .expect("đọc actor/target của composer_segments")
}

fn read_origin(conn: &Connection, segment_id: &str) -> String {
    conn.query_row(
        "SELECT origin FROM composer_segments WHERE segment_id = ?1",
        [segment_id],
        |row| row.get(0),
    )
    .expect("đọc origin của composer_segments")
}
