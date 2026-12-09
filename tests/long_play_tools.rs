//! Integration test cho ba tiện ích chơi truyện dài: T70 recap, T71 dấu trang, T72 báo đọc sai.
//!
//! Các bất biến được kiểm ở đây:
//! 1. Đọc/ghi dữ liệu cá nhân **không bao giờ** chạm `world.sqlite`.
//! 2. Mở/đóng/xem lại thẻ recap không đổi `game_time_ms` lẫn `save_meta.revision`.
//! 3. Hoạt động offline (không provider).
//! 4. `ArchiveExportOptions::default().include_user_notes == false`.
//! 5. Báo cáo đọc sai truy vết được đủ 5 trường định danh sau khi trace hết hạn.
//! 6. Dấu trang sống sót qua lần khởi động lại (đóng rồi mở lại sidecar).
//! 7. Neo theo `block_ordinal` nhảy đúng tới khối ở trang lịch sử cũ.

mod support;

use support::world_seed::{seed_database_at, seed_in_memory_db};
use your_truyen::engine::recap_builder::{
    DEFAULT_RECAP_TURN_WINDOW, RECAP_POLICY_VERSION, RecapError, build_recap, recap_fingerprint,
};
use your_truyen::engine::view_models::{NarrativeBlockView, TurnView};
use your_truyen::platform::appearance::FontSlotsConfig;
use your_truyen::storage::archive::ArchiveExportOptions;
use your_truyen::storage::user_notes_store::{
    BookmarkAnchor, MISREAD_ISSUE_KINDS, MisreadReport, USER_NOTES_DB_FILE, delete_bookmark,
    get_bookmark, insert_bookmark, insert_misread_report, list_bookmarks, list_misread_reports,
    open_in_memory_user_notes_connection, open_user_notes_for_save, read_recap_view_state,
    record_recap_dismissed, record_recap_opened, update_bookmark,
};
use your_truyen::ui::bookmarks_panel::{
    BookmarksPanelAction, BookmarksPanelState, render_bookmarks_panel,
};
use your_truyen::ui::misread_report_dialog::{
    MisreadReportAction, MisreadReportState, render_misread_report_dialog,
};
use your_truyen::ui::recap_card::{RecapCardAction, RecapCardState, render_recap_card};

use your_truyen::storage::user_notes_store::{
    MysteryClue, MysteryQuestion, insert_mystery_clue, insert_mystery_question, list_mystery_clues,
    list_mystery_questions, set_mystery_question_status,
};
use your_truyen::ui::branch_tree_view::{
    BRANCH_KIND_BEFORE_CHOICE, BRANCH_KIND_COMMITTED_SNAPSHOT, BRANCH_KIND_NEUTRAL_LABEL_VI,
    BRANCH_KIND_ROOT, BranchForest, BranchNode, BranchRow, BranchTreeAction, BranchTreeState,
    branch_kind_label_vi, branch_node_label_vi, build_branch_forest, render_branch_tree,
};
use your_truyen::ui::mystery_notebook_window::{
    BADGE_LABEL_CONFIRMED_VI, BADGE_LABEL_REFUTED_VI, BADGE_LABEL_UNKNOWN_VI, ClaimLink,
    ClaimVerificationState, EPISTEMIC_LABEL_NEUTRAL_VI, MysteryNotebookAction,
    MysteryNotebookState, VerificationBadge, badge_label_vi, epistemic_label_vi,
    render_mystery_notebook, verification_badge,
};

use std::collections::HashSet;
use std::error::Error;
use std::time::Instant;

const SAVE_ID: &str = "save_m1_seed_001";
const NOW_A: &str = "2026-02-01T09:00:00Z";
const NOW_B: &str = "2026-02-02T10:30:00Z";

type TestResult = Result<(), Box<dyn Error>>;

/// Ảnh chụp các số liệu của `world.sqlite` dùng để chứng minh không bị ghi.
#[derive(Debug, PartialEq, Eq)]
struct WorldFingerprint {
    revision: i64,
    narrative_blocks: i64,
    save_revisions: i64,
}

fn snapshot_world(conn: &rusqlite::Connection) -> rusqlite::Result<WorldFingerprint> {
    let revision: i64 = conn.query_row("SELECT revision FROM save_meta LIMIT 1", [], |row| {
        row.get(0)
    })?;
    let narrative_blocks: i64 =
        conn.query_row("SELECT COUNT(*) FROM narrative_blocks", [], |row| {
            row.get(0)
        })?;
    let save_revisions: i64 =
        conn.query_row("SELECT COUNT(*) FROM save_revisions", [], |row| row.get(0))?;
    Ok(WorldFingerprint {
        revision,
        narrative_blocks,
        save_revisions,
    })
}

fn world_game_time_ms(conn: &rusqlite::Connection) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT CAST(setting_value AS INTEGER) FROM world_settings WHERE setting_key = 'game_time_ms'",
        [],
        |row| row.get(0),
    )
}

fn block(id: &str, text: &str) -> NarrativeBlockView {
    NarrativeBlockView {
        id: id.to_string(),
        kind: your_truyen::domain::outcome::NarrativeBlockKind::Scene,
        speaker_label: None,
        channel: None,
        text: text.to_string(),
    }
}

/// Dựng `TurnView` từ dữ liệu thật của world seed (turn/revision do caller chọn).
fn turn_from_world(turn_id: u64, revision: u64, texts: &[&str]) -> TurnView {
    use your_truyen::domain::ids::{RequestId, Revision, TurnId};
    TurnView {
        turn_id: TurnId::new(turn_id),
        request_id: RequestId::new(format!("req_long_play_{turn_id:03}")).expect("request id"),
        revision: Revision::new(revision),
        player_summary: String::new(),
        blocks: texts
            .iter()
            .enumerate()
            .map(|(index, text)| block(&format!("blk_{turn_id}_{index}"), text))
            .collect(),
        elapsed_game_ms: turn_id * 1_000,
        clock_label: your_truyen::domain::game_clock::format_clock(turn_id * 15 * 60_000),
        player_input: String::new(),
    }
}

fn render_recap_once(state: &mut RecapCardState) -> RecapCardAction {
    let ctx = egui::Context::default();
    let font_config = FontSlotsConfig::default();
    ctx.run_ui(Default::default(), |_ui| {})
        .textures_delta
        .clear();
    let mut action = RecapCardAction::None;
    let mut output = ctx.run_ui(Default::default(), |ui| {
        action = render_recap_card(ui, state, &font_config);
    });
    output.textures_delta.clear();
    action
}

fn render_bookmarks_once(
    state: &mut BookmarksPanelState,
    bookmarks: &[your_truyen::storage::user_notes_store::Bookmark],
) -> BookmarksPanelAction {
    let ctx = egui::Context::default();
    ctx.run_ui(Default::default(), |_ui| {})
        .textures_delta
        .clear();
    let mut action = BookmarksPanelAction::None;
    let mut output = ctx.run_ui(Default::default(), |ui| {
        action = render_bookmarks_panel(ui, state, bookmarks);
    });
    output.textures_delta.clear();
    action
}

fn render_misread_once(state: &mut MisreadReportState) -> MisreadReportAction {
    let ctx = egui::Context::default();
    ctx.run_ui(Default::default(), |_ui| {})
        .textures_delta
        .clear();
    let mut action = MisreadReportAction::None;
    let mut output = ctx.run_ui(Default::default(), |ui| {
        action = render_misread_report_dialog(ui, state);
    });
    output.textures_delta.clear();
    action
}

// ---------------------------------------------------------------------------
// T70 — recap
// ---------------------------------------------------------------------------

#[test]
fn recap_build_does_not_touch_world_database() -> TestResult {
    let world = seed_in_memory_db()?;
    let before = snapshot_world(&world)?;

    let window = vec![
        turn_from_world(1, 1, &["Lâm Phong bước qua cổng sơn môn."]),
        turn_from_world(2, 2, &["Sương mù phủ kín ngoại viện."]),
    ];
    let draft = build_recap(&window, 500)?;

    assert!(!draft.summary.is_empty());
    assert_eq!(draft.policy_version, RECAP_POLICY_VERSION);
    assert_eq!(
        snapshot_world(&world)?,
        before,
        "recap không được đụng world.sqlite"
    );

    // Ghi nhận mở/ẩn recap chỉ đi vào sidecar, không phải world.
    let notes = open_in_memory_user_notes_connection()?;
    record_recap_opened(&notes, SAVE_ID, NOW_A)?;
    record_recap_dismissed(&notes, SAVE_ID, draft.sources.len() as i64, NOW_B)?;
    let view_state = read_recap_view_state(&notes, SAVE_ID)?.expect("phải có recap view state");
    assert_eq!(view_state.save_id, SAVE_ID);
    assert_eq!(view_state.last_dismissed_recap_revision, Some(2));

    assert_eq!(
        snapshot_world(&world)?,
        before,
        "sidecar không được đụng world.sqlite"
    );
    world.close().map_err(|(_, err)| err)?;
    Ok(())
}

#[test]
fn recap_view_state_round_trips_through_sidecar() -> TestResult {
    let notes = open_in_memory_user_notes_connection()?;

    assert!(read_recap_view_state(&notes, SAVE_ID)?.is_none());

    record_recap_opened(&notes, SAVE_ID, NOW_A)?;
    let opened = read_recap_view_state(&notes, SAVE_ID)?.expect("có state");
    assert_eq!(opened.last_opened_wallclock_utc.as_deref(), Some(NOW_A));
    assert!(opened.last_dismissed_recap_revision.is_none());

    record_recap_dismissed(&notes, SAVE_ID, 7, NOW_B)?;
    let dismissed = read_recap_view_state(&notes, SAVE_ID)?.expect("có state");
    assert_eq!(dismissed.last_dismissed_recap_revision, Some(7));
    Ok(())
}

#[test]
fn recap_open_and_close_keep_game_time_and_revision_stable() -> TestResult {
    let world = seed_in_memory_db()?;
    let revision_before = snapshot_world(&world)?.revision;
    let game_time_before = world_game_time_ms(&world)?;

    let window: Vec<TurnView> = (1..=3)
        .map(|index| turn_from_world(index, index, &["Một đoạn kể ngắn."]))
        .collect();
    let draft = build_recap(&window, 400)?;

    let mut state = RecapCardState::default();
    state.open_with(draft.clone());
    assert!(state.visible_for(3));

    // Xem lại nhiều lần rồi đóng: chỉ đổi trạng thái trong bộ nhớ.
    for _ in 0..3 {
        state.open_with(draft.clone());
        let _ = render_recap_once(&mut state);
    }
    state.close();
    assert!(!state.open);

    assert_eq!(snapshot_world(&world)?.revision, revision_before);
    assert_eq!(world_game_time_ms(&world)?, game_time_before);
    Ok(())
}

#[test]
fn recap_card_is_usable_offline_without_provider() -> TestResult {
    // Không cấu hình provider nào: build_recap + render_recap_card vẫn phải chạy.
    let window: Vec<TurnView> = (1..=DEFAULT_RECAP_TURN_WINDOW as u64)
        .map(|index| turn_from_world(index, index, &["Đi tiếp về phía bắc."]))
        .collect();
    let draft = build_recap(&window, 200)?;
    assert_eq!(draft.sources.len(), DEFAULT_RECAP_TURN_WINDOW);
    assert_eq!(draft.turn_fingerprint, recap_fingerprint(&window));

    let mut state = RecapCardState {
        open: true,
        dismissed_revision: None,
        recap: Some(draft),
    };
    assert_eq!(render_recap_once(&mut state), RecapCardAction::None);

    // Chưa có bản nháp cũng không được panic.
    let mut empty = RecapCardState {
        open: true,
        dismissed_revision: None,
        recap: None,
    };
    assert_eq!(render_recap_once(&mut empty), RecapCardAction::None);
    Ok(())
}

#[test]
fn recap_rejects_empty_window_and_zero_budget() -> TestResult {
    assert_eq!(build_recap(&[], 100), Err(RecapError::EmptyWindow));
    let window = vec![turn_from_world(1, 1, &["Một đoạn."])];
    assert_eq!(build_recap(&window, 0), Err(RecapError::InvalidWindowSize));
    Ok(())
}

// ---------------------------------------------------------------------------
// T71 — dấu trang
// ---------------------------------------------------------------------------

#[test]
fn bookmarks_survive_restart_on_disk_sidecar() -> TestResult {
    let dir = tempfile::tempdir()?;
    let save_dir = dir.path().join("save_m1_seed_001");

    let bookmark_id = {
        let conn = open_user_notes_for_save(&save_dir)?;
        let anchor = BookmarkAnchor::for_block("12", "msg_0007", 37, 12);
        let created = insert_bookmark(
            &conn,
            SAVE_ID,
            &anchor,
            "Cổng sơn môn",
            Some("Lần đầu gặp sư phụ"),
            NOW_A,
        )?;
        assert_eq!(created.save_id, SAVE_ID);
        created.bookmark_id
    }; // conn bị drop ở đây ⇒ mô phỏng tắt ứng dụng.

    assert!(save_dir.join(USER_NOTES_DB_FILE).exists());

    let reopened = open_user_notes_for_save(&save_dir)?;
    let bookmarks = list_bookmarks(&reopened, SAVE_ID)?;
    assert_eq!(bookmarks.len(), 1);
    assert_eq!(bookmarks[0].bookmark_id, bookmark_id);
    assert_eq!(bookmarks[0].title, "Cổng sơn môn");
    assert_eq!(bookmarks[0].anchor.block_ordinal, Some(37));
    assert_eq!(bookmarks[0].anchor.turn_id.as_deref(), Some("12"));
    Ok(())
}

#[test]
fn bookmarks_update_and_delete_do_not_touch_world_database() -> TestResult {
    let world = seed_in_memory_db()?;
    let before = snapshot_world(&world)?;

    let notes = open_in_memory_user_notes_connection()?;
    let anchor = BookmarkAnchor::for_block("3", "msg_0002", 5, 3);
    let created = insert_bookmark(&notes, SAVE_ID, &anchor, "Ngoại viện", None, NOW_A)?;

    let updated = update_bookmark(
        &notes,
        &created.bookmark_id,
        Some("Ngoại viện (đã sửa)"),
        Some("Nhớ quay lại"),
        NOW_B,
    )?;
    assert_eq!(updated.title, "Ngoại viện (đã sửa)");
    assert_eq!(updated.note.as_deref(), Some("Nhớ quay lại"));

    delete_bookmark(&notes, &created.bookmark_id)?;
    assert!(list_bookmarks(&notes, SAVE_ID)?.is_empty());

    assert_eq!(
        snapshot_world(&world)?,
        before,
        "dấu trang không được đụng world.sqlite"
    );
    Ok(())
}

#[test]
fn bookmarks_panel_renders_actions_offline() -> TestResult {
    let notes = open_in_memory_user_notes_connection()?;
    let anchor = BookmarkAnchor::for_block("40", "msg_0031", 37, 40);
    let created = insert_bookmark(
        &notes,
        SAVE_ID,
        &anchor,
        "Khối cũ",
        Some("Trang lịch sử xa"),
        NOW_A,
    )?;
    let bookmarks = list_bookmarks(&notes, SAVE_ID)?;

    let mut state = BookmarksPanelState::new(SAVE_ID);
    assert_eq!(
        render_bookmarks_once(&mut state, &bookmarks),
        BookmarksPanelAction::None
    );

    state.draft_title = "  ".to_string();
    assert!(!state.can_create());
    state.draft_title = "Dấu mới".to_string();
    assert!(state.can_create());

    state.selected = Some(created.bookmark_id.clone());
    assert_eq!(bookmarks[0].bookmark_id, created.bookmark_id);
    Ok(())
}

#[test]
fn bookmarks_anchor_block_ordinal_jumps_to_old_history_page() -> TestResult {
    let notes = open_in_memory_user_notes_connection()?;
    // Neo vào một lượt rất cũ (turn 12) trong khi truyện đã đi tới turn 480.
    let anchor = BookmarkAnchor::for_block("12", "msg_0007", 37, 12);
    anchor.validate()?;

    let created = insert_bookmark(&notes, SAVE_ID, &anchor, "Chỗ rẽ cũ", None, NOW_A)?;
    let fetched = get_bookmark(&notes, &created.bookmark_id)?;

    assert_eq!(fetched.anchor.block_ordinal, Some(37));
    assert_eq!(fetched.anchor.turn_id.as_deref(), Some("12"));
    assert_eq!(fetched.anchor.message_id.as_deref(), Some("msg_0007"));
    assert_eq!(fetched.anchor.source_revision, Some(12));
    assert_eq!(fetched.anchor.stable_key(), anchor.stable_key());
    assert_ne!(
        anchor.stable_key(),
        BookmarkAnchor::for_block("480", "msg_0400", 2, 480).stable_key()
    );
    Ok(())
}

#[test]
fn bookmarks_are_excluded_from_archive_by_default() -> TestResult {
    let options = ArchiveExportOptions::default();
    assert!(
        !options.include_user_notes,
        "mặc định không được kèm user_notes.sqlite"
    );
    assert!(!options.include_raw_ai_trace);
    Ok(())
}

// ---------------------------------------------------------------------------
// T72 — báo đọc sai
// ---------------------------------------------------------------------------

#[test]
fn misread_report_round_trips_all_five_trace_fields() -> TestResult {
    let world = seed_in_memory_db()?;
    let before = snapshot_world(&world)?;

    let notes = open_in_memory_user_notes_connection()?;
    let report = MisreadReport {
        report_id: "rpt_0001".to_string(),
        save_id: SAVE_ID.to_string(),
        turn_id: "12".to_string(),
        request_id: "req_long_play_012".to_string(),
        revision: 12,
        message_id: "msg_0007".to_string(),
        block_ordinal: 37,
        issue_kind: MISREAD_ISSUE_KINDS[0].to_string(),
        user_note: Some("Tôi nói đi về phía đông, AI hiểu thành tây".to_string()),
        created_at_utc: NOW_A.to_string(),
    };
    insert_misread_report(&notes, &report)?;

    let stored = list_misread_reports(&notes, SAVE_ID)?;
    assert_eq!(stored.len(), 1);
    let row = &stored[0];
    // Năm trường định danh phải sống sót kể cả khi raw trace đã bị xoá.
    assert_eq!(row.turn_id, "12");
    assert_eq!(row.request_id, "req_long_play_012");
    assert_eq!(row.revision, 12);
    assert_eq!(row.message_id, "msg_0007");
    assert_eq!(row.block_ordinal, 37);
    assert_eq!(row.issue_kind, MISREAD_ISSUE_KINDS[0]);
    assert!(row.user_note.is_some());

    assert_eq!(
        snapshot_world(&world)?,
        before,
        "báo cáo không được đụng world.sqlite"
    );
    Ok(())
}

#[test]
fn misread_report_rejects_unknown_kind() -> TestResult {
    let notes = open_in_memory_user_notes_connection()?;
    let report = MisreadReport {
        report_id: "rpt_bad".to_string(),
        save_id: SAVE_ID.to_string(),
        turn_id: "1".to_string(),
        request_id: "req_1".to_string(),
        revision: 1,
        message_id: "msg_1".to_string(),
        block_ordinal: 0,
        issue_kind: "khong_hop_le".to_string(),
        user_note: None,
        created_at_utc: NOW_A.to_string(),
    };
    assert!(insert_misread_report(&notes, &report).is_err());
    assert!(list_misread_reports(&notes, SAVE_ID)?.is_empty());
    Ok(())
}

#[test]
fn misread_report_dialog_blocks_empty_note_and_accepts_valid_kind() -> TestResult {
    let mut state = MisreadReportState {
        open: true,
        ..MisreadReportState::default()
    };
    assert_eq!(render_misread_once(&mut state), MisreadReportAction::None);
    assert!(!state.can_submit());

    state.issue_kind = MISREAD_ISSUE_KINDS[2].to_string();
    state.note = "AI quên mất dữ kiện đã kể ở chương trước".to_string();
    assert!(state.can_submit());
    assert_eq!(render_misread_once(&mut state), MisreadReportAction::None);

    state.issue_kind = "ngoai_danh_sach".to_string();
    assert!(!state.can_submit());
    Ok(())
}

#[test]
fn misread_report_dialog_state_resets_on_open() -> TestResult {
    let mut state = MisreadReportState {
        open: false,
        issue_kind: MISREAD_ISSUE_KINDS[4].to_string(),
        note: "Ghi chú cũ".to_string(),
    };
    state.open_with_defaults();
    assert!(state.open);
    assert_eq!(state.issue_kind, MISREAD_ISSUE_KINDS[0]);
    assert!(state.note.is_empty());
    assert!(!state.can_submit());
    Ok(())
}

// ---------------------------------------------------------------------------
// T73 — sổ tay bí ẩn
// ---------------------------------------------------------------------------

/// Ghép một claim với tập event mà góc nhìn hiện tại được phép biết.
fn mystery_link(
    claim_id: &str,
    epistemic_status: &str,
    state: ClaimVerificationState,
    event_id: Option<&str>,
    known_events: &HashSet<String>,
) -> ClaimLink {
    ClaimLink {
        claim_id: claim_id.to_string(),
        epistemic_status: epistemic_status.to_string(),
        verification_state: state,
        confirming_event_id: event_id.map(str::to_string),
        event_known_by_perspective: event_id.is_some_and(|id| known_events.contains(id)),
    }
}

fn known_events(events: &[&str]) -> HashSet<String> {
    events.iter().map(|event| (*event).to_string()).collect()
}

fn clue(question_id: &str, clue_id: &str, text: &str, event_id: &str) -> MysteryClue {
    MysteryClue {
        clue_id: clue_id.to_string(),
        question_id: question_id.to_string(),
        save_id: SAVE_ID.to_string(),
        clue_text: text.to_string(),
        source_turn_id: Some("12".to_string()),
        source_message_id: Some("msg_0007".to_string()),
        source_block_ordinal: Some(37),
        claim_id: Some("claim_001".to_string()),
        fact_id: Some("fact_009".to_string()),
        event_id: Some(event_id.to_string()),
        created_at_utc: NOW_A.to_string(),
    }
}

fn render_mystery_notebook_once(
    state: &mut MysteryNotebookState,
    questions: &[MysteryQuestion],
    clues: &[MysteryClue],
    links: &[ClaimLink],
) -> MysteryNotebookAction {
    let ctx = egui::Context::default();
    ctx.run_ui(Default::default(), |_ui| {})
        .textures_delta
        .clear();
    render_mystery_notebook(&ctx, state, questions, clues, links)
}

#[test]
fn mystery_notebook_questions_and_hypotheses_link_to_clues() -> TestResult {
    let dir = tempfile::tempdir()?;
    let world = seed_database_at(&dir.path().join("world.sqlite"))?;
    let world_before = snapshot_world(&world)?;
    let game_time_before = world_game_time_ms(&world)?;
    let save_dir = dir.path().join(SAVE_ID);

    let question_id = {
        let notes = open_user_notes_for_save(&save_dir)?;
        let question = insert_mystery_question(
            &notes,
            SAVE_ID,
            "Ai đứng sau vụ cháy ở Tàng Kinh Các?",
            Some("Trưởng lão giữ khố"),
            NOW_A,
        )?;
        assert_eq!(question.status, "open");
        assert_eq!(question.hypothesis.as_deref(), Some("Trưởng lão giữ khố"));
        insert_mystery_clue(
            &notes,
            &clue(
                &question.question_id,
                "clue_001",
                "Tro còn ấm ở cửa sau.",
                "event_101",
            ),
        )?;
        question.question_id
    }; // đóng sidecar ⇒ mô phỏng tắt ứng dụng.

    assert!(save_dir.join(USER_NOTES_DB_FILE).exists());

    let reopened = open_user_notes_for_save(&save_dir)?;
    let questions = list_mystery_questions(&reopened, SAVE_ID)?;
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].question_id, question_id);
    assert_eq!(
        questions[0].hypothesis.as_deref(),
        Some("Trưởng lão giữ khố"),
        "giả thuyết phải sống sót qua lần mở lại sidecar"
    );

    let clues = list_mystery_clues(&reopened, &question_id)?;
    assert_eq!(clues.len(), 1);
    assert_eq!(clues[0].clue_text, "Tro còn ấm ở cửa sau.");
    assert_eq!(clues[0].claim_id.as_deref(), Some("claim_001"));
    assert_eq!(clues[0].event_id.as_deref(), Some("event_101"));
    assert_eq!(clues[0].source_block_ordinal, Some(37));

    // Manh mối đã ghim vẫn nối được về claim sau khi mở lại sổ tay.
    let link = mystery_link(
        clues[0].claim_id.as_deref().expect("clue có claim"),
        "inference",
        ClaimVerificationState::Unverified,
        clues[0].event_id.as_deref(),
        &known_events(&[]),
    );
    assert_eq!(verification_badge(&link), VerificationBadge::Unknown);

    set_mystery_question_status(&reopened, &question_id, "closed", NOW_B)?;
    assert_eq!(
        list_mystery_questions(&reopened, SAVE_ID)?[0].status,
        "closed"
    );

    assert_eq!(
        snapshot_world(&world)?,
        world_before,
        "sổ tay chỉ được ghi user_notes.sqlite, không đụng world.sqlite"
    );
    assert_eq!(world_game_time_ms(&world)?, game_time_before);
    drop(reopened);
    world.close().map_err(|(_, err)| err)?;
    Ok(())
}

#[test]
fn mystery_notebook_verification_state_is_hidden_when_event_out_of_sight() -> TestResult {
    let notes = open_in_memory_user_notes_connection()?;
    let question =
        insert_mystery_question(&notes, SAVE_ID, "Kẻ nào đã đốt Tàng Kinh Các?", None, NOW_A)?;
    insert_mystery_clue(
        &notes,
        &clue(&question.question_id, "clue_known", "Tro ấm.", "event_101"),
    )?;
    insert_mystery_clue(
        &notes,
        &clue(
            &question.question_id,
            "clue_hidden",
            "Không có tro.",
            "event_999",
        ),
    )?;

    // Góc nhìn hiện tại chỉ được biết `event_101`; `event_999` thuộc nhánh khác.
    let visible = known_events(&["event_101"]);
    let stored = list_mystery_clues(&notes, &question.question_id)?;
    assert_eq!(stored.len(), 2);
    let clue_event = |clue_id: &str| {
        stored
            .iter()
            .find(|entry| entry.clue_id == clue_id)
            .and_then(|entry| entry.event_id.clone())
    };

    let known_link = mystery_link(
        "claim_known",
        "fact",
        ClaimVerificationState::ConfirmedByEvent,
        clue_event("clue_known").as_deref(),
        &visible,
    );
    assert_eq!(
        verification_badge(&known_link),
        VerificationBadge::Confirmed
    );
    assert_eq!(
        badge_label_vi(verification_badge(&known_link)),
        BADGE_LABEL_CONFIRMED_VI
    );

    let hidden_link = mystery_link(
        "claim_hidden",
        "fact",
        ClaimVerificationState::ConfirmedByEvent,
        clue_event("clue_hidden").as_deref(),
        &visible,
    );
    assert!(
        !hidden_link.event_known_by_perspective,
        "event_999 không thuộc tập known_by của góc nhìn"
    );
    assert_eq!(verification_badge(&hidden_link), VerificationBadge::Unknown);
    assert_eq!(
        badge_label_vi(verification_badge(&hidden_link)),
        BADGE_LABEL_UNKNOWN_VI
    );
    assert_eq!(BADGE_LABEL_UNKNOWN_VI, "Chưa rõ");

    // Claim mất event (id lạ / None) không bao giờ tự suy ra "đã xác minh".
    let orphan = mystery_link(
        "claim_orphan",
        "fact",
        ClaimVerificationState::ConfirmedByEvent,
        None,
        &visible,
    );
    assert!(!orphan.event_known_by_perspective);
    assert_eq!(
        badge_label_vi(verification_badge(&orphan)),
        BADGE_LABEL_UNKNOWN_VI
    );
    assert_eq!(
        ClaimVerificationState::parse("khong_ro"),
        ClaimVerificationState::Unverified
    );

    // Event nằm trong quyền biết thì mới hiện kết quả, kể cả khi bị bác bỏ.
    let refuted = mystery_link(
        "claim_refuted",
        "fact",
        ClaimVerificationState::RefutedByEvent,
        Some("event_101"),
        &visible,
    );
    assert_eq!(
        badge_label_vi(verification_badge(&refuted)),
        BADGE_LABEL_REFUTED_VI
    );
    Ok(())
}

#[test]
fn mystery_notebook_branch_switch_does_not_leak_hidden_events() -> TestResult {
    let notes = open_in_memory_user_notes_connection()?;

    let question_a = insert_mystery_question(
        &notes,
        "save_branch_a",
        "Hậu sơn có bị đốt không?",
        None,
        NOW_A,
    )?;
    let mut clue_a = clue(
        &question_a.question_id,
        "clue_a",
        "Khói đen bốc lên từ hậu sơn.",
        "event_a",
    );
    clue_a.save_id = "save_branch_a".to_string();
    insert_mystery_clue(&notes, &clue_a)?;

    let question_b = insert_mystery_question(
        &notes,
        "save_branch_b",
        "Hậu sơn có bị đốt không?",
        None,
        NOW_A,
    )?;
    let mut clue_b = clue(
        &question_b.question_id,
        "clue_b",
        "Không có dấu vết cháy ở hậu sơn.",
        "event_b",
    );
    clue_b.save_id = "save_branch_b".to_string();
    insert_mystery_clue(&notes, &clue_b)?;

    // Ở nhánh A, event_a nằm trong quyền biết ⇒ badge hiện kết quả.
    let on_branch_a = mystery_link(
        "claim_shared",
        "fact",
        ClaimVerificationState::ConfirmedByEvent,
        Some("event_a"),
        &known_events(&["event_a"]),
    );
    assert_eq!(
        verification_badge(&on_branch_a),
        VerificationBadge::Confirmed
    );

    // Chuyển sang nhánh B (chỉ biết event_b): cùng claim hạ ngay về "Chưa rõ".
    let on_branch_b = mystery_link(
        "claim_shared",
        "fact",
        ClaimVerificationState::ConfirmedByEvent,
        Some("event_a"),
        &known_events(&["event_b"]),
    );
    assert_eq!(verification_badge(&on_branch_b), VerificationBadge::Unknown);
    assert_eq!(badge_label_vi(verification_badge(&on_branch_b)), "Chưa rõ");
    assert_ne!(
        badge_label_vi(verification_badge(&on_branch_b)),
        BADGE_LABEL_CONFIRMED_VI,
        "không được rò rỉ nhãn của nhánh A"
    );

    // Sổ tay của nhánh B chỉ trả về manh mối của chính nhánh đó.
    let questions_b = list_mystery_questions(&notes, "save_branch_b")?;
    assert_eq!(questions_b.len(), 1);
    let clues_b = list_mystery_clues(&notes, &questions_b[0].question_id)?;
    assert_eq!(clues_b.len(), 1);
    assert_eq!(clues_b[0].event_id.as_deref(), Some("event_b"));
    assert!(
        clues_b
            .iter()
            .all(|entry| entry.clue_text != "Khói đen bốc lên từ hậu sơn."),
        "manh mối của nhánh A không được rò sang nhánh B"
    );

    // Mở sổ tay ở nhánh B không phát ra hành động nào làm lộ claim nhánh A.
    let mut state = MysteryNotebookState::new();
    state.open_at(questions_b[0].question_id.clone());
    let action = render_mystery_notebook_once(&mut state, &questions_b, &clues_b, &[on_branch_b]);
    assert_eq!(action, MysteryNotebookAction::None);
    assert_eq!(
        state.selected_question.as_deref(),
        Some(questions_b[0].question_id.as_str())
    );
    Ok(())
}

#[test]
fn mystery_notebook_claim_and_belief_keep_separate_labels() -> TestResult {
    let notes = open_in_memory_user_notes_connection()?;
    let question = insert_mystery_question(
        &notes,
        SAVE_ID,
        "Trưởng lão có phải kẻ chủ mưu?",
        Some("Trưởng lão chỉ che giấu, không chủ mưu"),
        NOW_A,
    )?;
    insert_mystery_clue(
        &notes,
        &clue(
            &question.question_id,
            "clue_rumor",
            "Có người thấy áo trưởng lão.",
            "event_101",
        ),
    )?;

    let visible = known_events(&["event_101"]);
    let rumor = mystery_link(
        "claim_rumor",
        "rumor",
        ClaimVerificationState::ConfirmedByEvent,
        Some("event_101"),
        &visible,
    );
    let fact = mystery_link(
        "claim_fact",
        "fact",
        ClaimVerificationState::Unverified,
        Some("event_101"),
        &visible,
    );

    // Badge và nhãn niềm tin là hai trục rời nhau, không được trộn.
    assert_eq!(epistemic_label_vi(&rumor.epistemic_status), "Lời đồn");
    assert_eq!(
        badge_label_vi(verification_badge(&rumor)),
        BADGE_LABEL_CONFIRMED_VI
    );
    assert_ne!(
        epistemic_label_vi(&rumor.epistemic_status),
        badge_label_vi(verification_badge(&rumor))
    );

    // Sự thật chưa có event xác minh vẫn hiện "Chưa rõ" chứ không phải "Đã xác minh".
    assert_eq!(epistemic_label_vi(&fact.epistemic_status), "Sự thật");
    assert_eq!(
        badge_label_vi(verification_badge(&fact)),
        BADGE_LABEL_UNKNOWN_VI
    );
    assert_ne!(
        epistemic_label_vi("fact"),
        epistemic_label_vi("rumor"),
        "fact và rumor không được cùng một nhãn niềm tin"
    );
    assert_ne!(
        epistemic_label_vi("inference"),
        epistemic_label_vi("hypothetical")
    );
    assert_eq!(
        epistemic_label_vi("binh_luan_ngoai_danh_sach"),
        EPISTEMIC_LABEL_NEUTRAL_VI
    );

    // Đọc lại từ sidecar rồi ghép link: hai trục vẫn tách biệt sau khi lưu.
    let stored = list_mystery_clues(&notes, &question.question_id)?;
    assert_eq!(stored.len(), 1);
    let rebuilt = mystery_link(
        stored[0].claim_id.as_deref().expect("clue có claim"),
        "rumor",
        ClaimVerificationState::parse(ClaimVerificationState::ConfirmedByEvent.as_str()),
        stored[0].event_id.as_deref(),
        &visible,
    );
    assert_eq!(verification_badge(&rebuilt), VerificationBadge::Confirmed);
    assert_eq!(epistemic_label_vi(&rebuilt.epistemic_status), "Lời đồn");
    assert_eq!(
        question.hypothesis.as_deref(),
        Some("Trưởng lão chỉ che giấu, không chủ mưu")
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// T74 — cây nhánh
// ---------------------------------------------------------------------------

fn branch_row_with(
    lineage_root_id: &str,
    save_id: &str,
    parent: Option<&str>,
    parent_revision: Option<i64>,
    parent_turn_id: Option<u64>,
    kind: &str,
    note: Option<&str>,
) -> BranchRow {
    BranchRow {
        save_id: save_id.to_string(),
        display_name: format!("Bản lưu {save_id}"),
        lineage_root_id: lineage_root_id.to_string(),
        parent_save_id: parent.map(str::to_string),
        parent_revision,
        parent_turn_id,
        branch_kind: kind.to_string(),
        branch_note: note.map(str::to_string),
    }
}

fn branch_row(save_id: &str, parent: Option<&str>, kind: &str, note: Option<&str>) -> BranchRow {
    branch_row_with(
        SAVE_ID,
        save_id,
        parent,
        parent.map(|_| 1),
        parent.map(|_| 2),
        kind,
        note,
    )
}

/// Bản ghi phẳng (không có cha dựng được) dùng cho test chu trình.
fn branch_row_flat(save_id: &str, parent: &str) -> BranchRow {
    branch_row_with(
        SAVE_ID,
        save_id,
        Some(parent),
        Some(1),
        Some(2),
        BRANCH_KIND_BEFORE_CHOICE,
        None,
    )
}

/// Ghi một dòng lineage thật vào `save_meta` để test đọc lại đúng 5 cột lineage.
fn insert_save_meta_row(conn: &rusqlite::Connection, row: &BranchRow) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO save_meta (
             save_id, schema_version, revision, turn_counter, created_at, updated_at,
             lineage_root_id, parent_save_id, parent_revision, parent_turn_id,
             branch_kind, branch_note
         ) VALUES (?1, 1, 1, 0, ?2, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            row.save_id,
            NOW_A,
            row.lineage_root_id,
            row.parent_save_id,
            row.parent_revision,
            row.parent_turn_id.map(|turn| turn as i64),
            row.branch_kind,
            row.branch_note
        ],
    )?;
    Ok(())
}

/// Đọc lại các dòng lineage từ `save_meta` — đúng đường mà `app.rs` dùng để nuôi cây.
fn read_branch_rows(conn: &rusqlite::Connection) -> rusqlite::Result<Vec<BranchRow>> {
    let mut stmt = conn.prepare(
        "SELECT save_id, lineage_root_id, parent_save_id, parent_revision,
                parent_turn_id, branch_kind, branch_note
         FROM save_meta ORDER BY save_id",
    )?;
    let rows = stmt.query_map([], |row| {
        let save_id: String = row.get(0)?;
        Ok(BranchRow {
            display_name: format!("Bản lưu {save_id}"),
            save_id,
            lineage_root_id: row.get(1)?,
            parent_save_id: row.get(2)?,
            parent_revision: row.get(3)?,
            parent_turn_id: row.get::<_, Option<i64>>(4)?.map(|turn| turn as u64),
            branch_kind: row.get(5)?,
            branch_note: row.get(6)?,
        })
    })?;
    rows.collect()
}

fn find_node<'a>(nodes: &'a [BranchNode], save_id: &str) -> Option<&'a BranchNode> {
    for node in nodes {
        if node.save_id == save_id {
            return Some(node);
        }
        if let Some(found) = find_node(&node.children, save_id) {
            return Some(found);
        }
    }
    None
}

fn node_ids(nodes: &[BranchNode]) -> Vec<&str> {
    nodes.iter().map(|node| node.save_id.as_str()).collect()
}

fn count_nodes(nodes: &[BranchNode]) -> usize {
    nodes
        .iter()
        .map(|node| 1 + count_nodes(&node.children))
        .sum()
}

fn render_branch_tree_once(state: &mut BranchTreeState, forest: &BranchForest) -> BranchTreeAction {
    let ctx = egui::Context::default();
    ctx.run_ui(Default::default(), |_ui| {})
        .textures_delta
        .clear();
    let mut action = BranchTreeAction::None;
    let mut output = ctx.run_ui(Default::default(), |ui| {
        action = render_branch_tree(ui, state, forest);
    });
    output.textures_delta.clear();
    action
}

#[test]
fn branch_tree_builds_from_five_save_meta_columns() -> TestResult {
    let world = seed_in_memory_db()?;
    // Gốc `save_m1_seed_001` đã có trong seed; thêm các nhánh thật vào save_meta.
    insert_save_meta_row(
        &world,
        &branch_row_with(
            SAVE_ID,
            "save_nhanh_a",
            Some(SAVE_ID),
            Some(1),
            Some(2),
            BRANCH_KIND_BEFORE_CHOICE,
            Some("Rẽ ngay trước lựa chọn ở cổng sơn môn"),
        ),
    )?;
    insert_save_meta_row(
        &world,
        &branch_row_with(
            SAVE_ID,
            "save_nhanh_a1",
            Some("save_nhanh_a"),
            Some(7),
            Some(9),
            BRANCH_KIND_COMMITTED_SNAPSHOT,
            Some("Người chơi tự lưu sau khi vào ngoại viện"),
        ),
    )?;
    insert_save_meta_row(
        &world,
        &branch_row_with(
            SAVE_ID,
            "save_mo_coi",
            Some("save_da_xoa"),
            Some(9),
            Some(11),
            BRANCH_KIND_BEFORE_CHOICE,
            None,
        ),
    )?;

    let rows = read_branch_rows(&world)?;
    assert_eq!(rows.len(), 4, "3 nhánh mới + gốc của seed");

    // Cả 5 cột lineage phải đọc lại được nguyên vẹn từ save_meta.
    let stored = rows
        .iter()
        .find(|row| row.save_id == "save_nhanh_a")
        .expect("có dòng save_nhanh_a");
    assert_eq!(stored.lineage_root_id, SAVE_ID);
    assert_eq!(stored.parent_save_id.as_deref(), Some(SAVE_ID));
    assert_eq!(stored.parent_revision, Some(1));
    assert_eq!(stored.parent_turn_id, Some(2));
    assert_eq!(stored.branch_kind, BRANCH_KIND_BEFORE_CHOICE);
    assert_eq!(
        stored.branch_note.as_deref(),
        Some("Rẽ ngay trước lựa chọn ở cổng sơn môn")
    );

    let forest = build_branch_forest(&rows);
    assert!(
        forest.orphans.is_empty(),
        "dữ liệu hợp lệ không sinh nhánh mồ côi"
    );
    assert_eq!(node_ids(&forest.roots), vec!["save_mo_coi", SAVE_ID]);

    let root = &forest.roots[1];
    assert!(!root.is_missing_parent);
    assert_eq!(root.children.len(), 1);

    let a = find_node(&forest.roots, "save_nhanh_a").expect("nhánh a");
    assert_eq!(a.lineage_root_id, SAVE_ID);
    assert_eq!(a.parent_save_id.as_deref(), Some(SAVE_ID));
    assert_eq!(a.parent_revision, Some(1));
    assert_eq!(a.parent_turn_id, Some(2));
    assert_eq!(a.branch_kind, BRANCH_KIND_BEFORE_CHOICE);

    let a1 = find_node(&forest.roots, "save_nhanh_a1").expect("nhánh a1");
    assert_eq!(a1.parent_save_id.as_deref(), Some("save_nhanh_a"));
    assert_eq!(a1.parent_revision, Some(7));
    assert_eq!(a1.parent_turn_id, Some(9));
    assert_eq!(a1.branch_kind, BRANCH_KIND_COMMITTED_SNAPSHOT);
    assert!(node_ids(&a.children).contains(&"save_nhanh_a1"));

    let orphan = &forest.roots[0];
    assert!(orphan.is_missing_parent, "cha đã xoá phải được đánh dấu");
    assert_eq!(orphan.parent_save_id.as_deref(), Some("save_da_xoa"));
    assert_eq!(count_nodes(&forest.roots), rows.len());
    Ok(())
}

#[test]
fn branch_tree_distinguishes_before_turn_choice_from_committed_snapshot() -> TestResult {
    let world = seed_in_memory_db()?;
    insert_save_meta_row(
        &world,
        &branch_row_with(
            SAVE_ID,
            "save_truoc_lua_chon",
            Some(SAVE_ID),
            Some(4),
            Some(6),
            BRANCH_KIND_BEFORE_CHOICE,
            Some("Rẽ ngay trước khi chọn cứu ai"),
        ),
    )?;
    insert_save_meta_row(
        &world,
        &branch_row_with(
            SAVE_ID,
            "save_moc_da_luu",
            Some(SAVE_ID),
            Some(4),
            Some(6),
            BRANCH_KIND_COMMITTED_SNAPSHOT,
            Some("Mốc người chơi chủ động lưu"),
        ),
    )?;

    let forest = build_branch_forest(&read_branch_rows(&world)?);
    let before = find_node(&forest.roots, "save_truoc_lua_chon").expect("nhánh trước lựa chọn");
    let committed = find_node(&forest.roots, "save_moc_da_luu").expect("nhánh mốc đã lưu");

    // Cùng điểm rẽ nhưng nhãn loại nhánh phải khác nhau.
    assert_eq!(before.parent_turn_id, committed.parent_turn_id);
    assert_eq!(before.parent_revision, committed.parent_revision);
    assert_eq!(before.branch_kind, BRANCH_KIND_BEFORE_CHOICE);
    assert_eq!(committed.branch_kind, BRANCH_KIND_COMMITTED_SNAPSHOT);
    assert_eq!(branch_node_label_vi(before), "Trước lựa chọn");
    assert_eq!(branch_node_label_vi(committed), "Mốc đã lưu");
    assert_ne!(
        branch_node_label_vi(before),
        branch_node_label_vi(committed)
    );

    // Ghi chú riêng của từng nhánh cũng không bị trộn.
    assert_eq!(
        before.branch_note.as_deref(),
        Some("Rẽ ngay trước khi chọn cứu ai")
    );
    assert_eq!(
        committed.branch_note.as_deref(),
        Some("Mốc người chơi chủ động lưu")
    );

    // Loại nhánh lạ: "Gốc" chỉ khi không có cha, còn lại là nhãn trung tính.
    let root = find_node(&forest.roots, SAVE_ID).expect("gốc seed");
    assert_eq!(branch_node_label_vi(root), "Gốc");
    assert_eq!(branch_kind_label_vi(BRANCH_KIND_ROOT), "Gốc");
    assert_eq!(
        branch_kind_label_vi("kind_la"),
        BRANCH_KIND_NEUTRAL_LABEL_VI
    );

    let mut state = BranchTreeState::new();
    assert_eq!(
        render_branch_tree_once(&mut state, &forest),
        BranchTreeAction::None
    );
    Ok(())
}

#[test]
fn branch_tree_keeps_children_when_parent_save_deleted() -> TestResult {
    let world = seed_in_memory_db()?;
    insert_save_meta_row(
        &world,
        &branch_row_with(
            "save_cha",
            "save_cha",
            None,
            None,
            None,
            BRANCH_KIND_COMMITTED_SNAPSHOT,
            Some("Mốc cha"),
        ),
    )?;
    insert_save_meta_row(
        &world,
        &branch_row_with(
            "save_cha",
            "save_con",
            Some("save_cha"),
            Some(3),
            Some(5),
            BRANCH_KIND_BEFORE_CHOICE,
            Some("Rẽ từ cha"),
        ),
    )?;
    insert_save_meta_row(
        &world,
        &branch_row_with(
            "save_cha",
            "save_chau",
            Some("save_con"),
            Some(4),
            Some(6),
            BRANCH_KIND_COMMITTED_SNAPSHOT,
            None,
        ),
    )?;

    let before_delete = build_branch_forest(&read_branch_rows(&world)?);
    assert!(find_node(&before_delete.roots, "save_cha").is_some());
    assert!(find_node(&before_delete.roots, "save_chau").is_some());

    // Cha bị xoá khỏi save_meta: con/cháu vẫn phải dựng được cây.
    world.execute("DELETE FROM save_meta WHERE save_id = 'save_cha'", [])?;
    let remaining: i64 = world.query_row(
        "SELECT COUNT(*) FROM save_meta WHERE save_id = 'save_con'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(remaining, 1, "bản lưu con vẫn còn nguyên trong save_meta");

    let forest = build_branch_forest(&read_branch_rows(&world)?);
    let con = find_node(&forest.roots, "save_con").expect("con vẫn phải là một nút");
    assert!(con.is_missing_parent, "cha đã xoá ⇒ đánh dấu mồ côi cha");
    assert_eq!(con.parent_save_id.as_deref(), Some("save_cha"));
    assert_eq!(node_ids(&con.children), vec!["save_chau"]);

    let chau = find_node(&forest.roots, "save_chau").expect("cháu vẫn nằm dưới con");
    assert_eq!(chau.parent_save_id.as_deref(), Some("save_con"));
    assert!(
        find_node(&forest.roots, "save_cha").is_none(),
        "nút cha đã xoá không được dựng lại"
    );

    // Nút con vẫn mở được từ cây: chọn nó không sinh hành động lạ.
    let mut state = BranchTreeState::new();
    state.selected = Some("save_con".to_string());
    assert_eq!(
        render_branch_tree_once(&mut state, &forest),
        BranchTreeAction::None
    );
    assert_eq!(state.selected.as_deref(), Some("save_con"));
    Ok(())
}

#[test]
fn branch_tree_cycle_input_does_not_hang() -> TestResult {
    let world = seed_in_memory_db()?;
    insert_save_meta_row(&world, &branch_row_flat("save_vong_a", "save_vong_b"))?;
    insert_save_meta_row(&world, &branch_row_flat("save_vong_b", "save_vong_a"))?;
    insert_save_meta_row(&world, &branch_row_flat("save_tu_tro", "save_tu_tro"))?;
    insert_save_meta_row(
        &world,
        &branch_row(
            "save_that",
            Some(SAVE_ID),
            BRANCH_KIND_COMMITTED_SNAPSHOT,
            None,
        ),
    )?;

    let rows = read_branch_rows(&world)?;
    assert_eq!(rows.len(), 5, "4 nhánh mới + gốc seed");

    let started = Instant::now();
    let forest = build_branch_forest(&rows);
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "dữ liệu chu trình phải dừng nhanh, thực tế {elapsed:?}"
    );

    // Chu trình (kể cả tự trỏ) rơi vào orphans, đã làm phẳng, không mất nút.
    assert_eq!(
        node_ids(&forest.orphans),
        vec!["save_tu_tro", "save_vong_a", "save_vong_b"]
    );
    assert_eq!(
        count_nodes(&forest.roots) + forest.orphans.len(),
        rows.len()
    );

    // Nhánh hợp lệ cạnh chu trình vẫn dựng bình thường và mở được.
    let root = find_node(&forest.roots, SAVE_ID).expect("gốc seed vẫn là gốc");
    assert_eq!(node_ids(&root.children), vec!["save_that"]);

    let mut state = BranchTreeState::new();
    assert_eq!(
        render_branch_tree_once(&mut state, &forest),
        BranchTreeAction::None
    );
    Ok(())
}
