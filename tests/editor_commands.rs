use egui::{Context, Event, ImeEvent, Key, Modifiers, Pos2, RawInput, Rect, Vec2};
use your_truyen::domain::action::SegmentKind;
use your_truyen::domain::ids::EntityId;
use your_truyen::engine::view_models::AppViewModel;
use your_truyen::platform::appearance::FontSlotsConfig;
use your_truyen::ui::chat_transcript::TranscriptPaging;
use your_truyen::ui::composer::{
    COMPOSER_EDITOR_ID_STR, ComposerOutputAction, ComposerState, render_composer,
};
use your_truyen::ui::editor_history::{
    ComposerSnapshot, ComposerUndoStack, FocusedEditorKind, compute_edit_capabilities,
};
use your_truyen::ui::layout::{LayoutState, MIN_CHAT_WIDTH, render_workspace_layout};
use your_truyen::ui::progress_panel::ProgressPanelState;

fn run_composer_frame(
    ctx: &Context,
    events: Vec<Event>,
    state: &mut ComposerState,
    focus: &mut FocusedEditorKind,
) -> ComposerOutputAction {
    let mut action = ComposerOutputAction::None;
    let raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 600.0))),
        events,
        ..Default::default()
    };
    let mut output = ctx.run_ui(raw, |ui| {
        action = render_composer(ui, state, focus, 13.5);
    });
    output.textures_delta.clear();
    action
}

fn focus_composer(ctx: &Context, state: &mut ComposerState, focus: &mut FocusedEditorKind) {
    let editor_id = egui::Id::unique(COMPOSER_EDITOR_ID_STR);
    ctx.memory_mut(|mem| mem.request_focus(editor_id));
    let _ = run_composer_frame(ctx, Vec::new(), state, focus);
    assert_eq!(*focus, FocusedEditorKind::Composer);
}

#[test]
fn undo_redo_syncs_text_and_tags_together() {
    let mut state = ComposerState::default();
    let speaker = EntityId::new("player_1").unwrap();

    state.draft.text = "Bước vào".to_string();
    state.undo_stack.record(state.draft.clone());

    state.set_segment_kind(SegmentKind::Dialogue);
    state.set_speaker(Some(speaker.clone()));

    state.draft.text = "Bước vào đình viện".to_string();
    state.undo_stack.record(state.draft.clone());

    assert!(state.apply_undo());
    assert_eq!(state.draft.text, "Bước vào");
    assert_eq!(state.draft.selected_kind, SegmentKind::Dialogue);
    assert_eq!(state.draft.speaker_id, Some(speaker.clone()));

    assert!(state.apply_undo());
    assert_eq!(state.draft.speaker_id, None);
    assert_eq!(state.draft.selected_kind, SegmentKind::Dialogue);

    assert!(state.apply_undo());
    assert_eq!(state.draft.selected_kind, SegmentKind::AutoDetect);

    assert!(state.apply_redo());
    assert_eq!(state.draft.selected_kind, SegmentKind::Dialogue);
    assert!(state.apply_redo());
    assert_eq!(state.draft.speaker_id, Some(speaker));
    assert!(state.apply_redo());
    assert_eq!(state.draft.text, "Bước vào đình viện");
}

#[test]
fn readonly_focus_disables_undo_cut_paste_keeps_copy_find() {
    let mut stack = ComposerUndoStack::new(ComposerSnapshot::default(), 16);
    stack.record(ComposerSnapshot {
        text: "Nội dung".to_string(),
        ..Default::default()
    });

    for readonly_focus in [
        FocusedEditorKind::TranscriptReadOnly,
        FocusedEditorKind::ProgressLogReadOnly,
    ] {
        let caps = compute_edit_capabilities(readonly_focus, &stack, true);
        assert!(!caps.can_undo);
        assert!(!caps.can_redo);
        assert!(!caps.can_cut);
        assert!(!caps.can_paste);
        assert!(caps.can_copy);
        assert!(caps.can_select_all);
        assert!(caps.can_find);
    }

    let composer_caps = compute_edit_capabilities(FocusedEditorKind::Composer, &stack, true);
    assert!(composer_caps.can_undo);
    assert!(composer_caps.can_cut);
    assert!(composer_caps.can_paste);
}

#[test]
fn ime_preedit_blocks_primary_enter_submit() {
    let ctx = Context::default();
    let mut state = ComposerState::default();
    state.draft.text = "Tôi ".to_string();
    let mut focus = FocusedEditorKind::None;

    focus_composer(&ctx, &mut state, &mut focus);

    let action = run_composer_frame(
        &ctx,
        vec![
            Event::Ime(ImeEvent::Preedit {
                text: "ho".to_string(),
                active_range_chars: None,
            }),
            Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            },
        ],
        &mut state,
        &mut focus,
    );

    assert_eq!(action, ComposerOutputAction::None);
    assert!(state.ime.composing);
    assert_eq!(state.ime.preedit_text, "ho");
}

#[test]
fn ime_same_frame_commit_and_primary_enter_preserves_vietnamese_text() {
    let ctx = Context::default();
    let mut state = ComposerState::default();
    state.draft.text = "Thái ".to_string();
    let mut focus = FocusedEditorKind::None;

    focus_composer(&ctx, &mut state, &mut focus);

    // Frame 1: active IME preedit
    let action_1 = run_composer_frame(
        &ctx,
        vec![Event::Ime(ImeEvent::Preedit {
            text: "ho".to_string(),
            active_range_chars: None,
        })],
        &mut state,
        &mut focus,
    );
    assert_eq!(action_1, ComposerOutputAction::None);
    assert!(state.ime.composing);

    // Frame 2: ImeEvent::Commit("hòa") + Primary+Enter in the exact same frame
    let action_2 = run_composer_frame(
        &ctx,
        vec![
            Event::Ime(ImeEvent::Commit("hòa".to_string())),
            Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            },
        ],
        &mut state,
        &mut focus,
    );

    assert!(!state.ime.composing);
    match action_2 {
        ComposerOutputAction::Submit(snapshot) => {
            assert!(
                snapshot.text.contains("hòa"),
                "final committed syllable lost: {:?}",
                snapshot.text
            );
            assert_eq!(snapshot.text, "Thái hòa");
        }
        other => panic!("expected Submit with full Vietnamese text, got {other:?}"),
    }
}

#[test]
fn ime_lost_focus_resets_composing_state() {
    let ctx = Context::default();
    let mut state = ComposerState::default();
    let mut focus = FocusedEditorKind::None;

    focus_composer(&ctx, &mut state, &mut focus);

    let _ = run_composer_frame(
        &ctx,
        vec![Event::Ime(ImeEvent::Preedit {
            text: "tiê".to_string(),
            active_range_chars: None,
        })],
        &mut state,
        &mut focus,
    );
    assert!(state.ime.composing);

    ctx.memory_mut(|mem| mem.surrender_focus(egui::Id::unique(COMPOSER_EDITOR_ID_STR)));
    let _ = run_composer_frame(&ctx, Vec::new(), &mut state, &mut focus);
    assert!(!state.ime.composing);
    assert_eq!(focus, FocusedEditorKind::None);
}

#[test]
fn vietnamese_combining_and_emoji_round_trip() {
    let sample = "Đường tu tiên — Ắ ằ ễ ộ ư ỳ 🔥🗡️";
    let mut state = ComposerState::default();
    state.draft.text = sample.to_string();
    state.undo_stack.record(state.draft.clone());

    let ctx = Context::default();
    let mut focus = FocusedEditorKind::None;
    let _ = run_composer_frame(&ctx, Vec::new(), &mut state, &mut focus);
    assert_eq!(state.draft.text, sample);

    state.draft.text.push_str(" thêm");
    state.undo_stack.record(state.draft.clone());
    assert!(state.apply_undo());
    assert_eq!(state.draft.text, sample);
}

#[test]
fn wide_and_narrow_layouts_render_without_panic_and_respect_chat_width() {
    let ctx = Context::default();
    let vm = AppViewModel::default();
    let font_config = FontSlotsConfig::default();

    for width in [1440.0_f32, 1200.0_f32, 960.0_f32] {
        let mut composer = ComposerState::default();
        let mut layout = LayoutState::default();
        let mut focus = FocusedEditorKind::None;
        let mut chat_width = 0.0_f32;

        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 900.0))),
            ..Default::default()
        };
        let mut output = ctx.run_ui(raw, |ui| {
            let _ = render_workspace_layout(
                ui,
                &vm,
                &mut composer,
                &mut layout,
                &mut focus,
                &font_config,
                &mut None,
                &mut ProgressPanelState::default(),
                TranscriptPaging::default(),
            );
            chat_width = ui.ctx().content_rect().width();
        });
        output.textures_delta.clear();
        assert!(chat_width >= MIN_CHAT_WIDTH);
    }
}

fn run_composer_frame_at_time(
    ctx: &Context,
    time_secs: f64,
    events: Vec<Event>,
    state: &mut ComposerState,
    focus: &mut FocusedEditorKind,
) -> ComposerOutputAction {
    let mut action = ComposerOutputAction::None;
    let raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 600.0))),
        time: Some(time_secs),
        events,
        ..Default::default()
    };
    let mut output = ctx.run_ui(raw, |ui| {
        action = render_composer(ui, state, focus, 13.5);
    });
    output.textures_delta.clear();
    action
}

#[test]
fn ctrl_shift_z_triggers_redo_not_undo() {
    let ctx = Context::default();
    let mut state = ComposerState::default();
    let mut focus = FocusedEditorKind::None;

    focus_composer(&ctx, &mut state, &mut focus);

    state.draft.text = "Kiếm khí".to_string();
    state.undo_stack.record(state.draft.clone());

    state.set_segment_kind(SegmentKind::Dialogue);
    let target = EntityId::new("target_1").unwrap();
    state.draft.target_id = Some(target.clone());
    state.undo_stack.record(state.draft.clone());

    state.set_segment_kind(SegmentKind::Thought);
    assert_eq!(state.draft.selected_kind, SegmentKind::Thought);

    // Ctrl+Z -> Undo back to Dialogue (keeping target_1)
    let _ = run_composer_frame(
        &ctx,
        vec![Event::Key {
            key: Key::Z,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        }],
        &mut state,
        &mut focus,
    );
    assert_eq!(state.draft.selected_kind, SegmentKind::Dialogue);
    assert_eq!(state.draft.target_id, Some(target.clone()));
    assert!(state.undo_stack.can_redo());

    // Ctrl+Shift+Z -> must execute Redo back to Thought, NOT Undo!
    let _ = run_composer_frame(
        &ctx,
        vec![Event::Key {
            key: Key::Z,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND | Modifiers::SHIFT,
        }],
        &mut state,
        &mut focus,
    );
    assert_eq!(state.draft.selected_kind, SegmentKind::Thought);
    assert_eq!(state.draft.target_id, Some(target));
}

#[test]
fn ctrl_z_during_active_ime_preedit_does_not_mutate_draft_or_stack() {
    let ctx = Context::default();
    let mut state = ComposerState::default();
    let mut focus = FocusedEditorKind::None;

    focus_composer(&ctx, &mut state, &mut focus);

    // Two separate TextEdit undo epochs across >2s interval
    let _ = run_composer_frame_at_time(
        &ctx,
        0.1,
        vec![Event::Text("Xin ".to_string())],
        &mut state,
        &mut focus,
    );
    let _ = run_composer_frame_at_time(
        &ctx,
        2.1,
        vec![Event::Text("chào".to_string())],
        &mut state,
        &mut focus,
    );
    assert_eq!(state.draft.text, "Xin chào");

    // Enter active IME Preedit
    let _ = run_composer_frame_at_time(
        &ctx,
        2.2,
        vec![Event::Ime(ImeEvent::Preedit {
            text: "nh".to_string(),
            active_range_chars: None,
        })],
        &mut state,
        &mut focus,
    );
    assert!(state.ime.composing);
    let text_during_preedit = state.draft.text.clone();
    let stack_snapshot_before = state.undo_stack.current().clone();

    // Send Ctrl+Z on the next frame while Preedit is still active
    let action = run_composer_frame_at_time(
        &ctx,
        2.3,
        vec![Event::Key {
            key: Key::Z,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        }],
        &mut state,
        &mut focus,
    );

    assert_eq!(action, ComposerOutputAction::None);
    assert!(state.ime.composing);
    assert_eq!(state.draft.text, text_during_preedit);
    assert_eq!(state.undo_stack.current(), &stack_snapshot_before);
}

#[test]
#[allow(deprecated)]
fn ime_disabled_event_resets_composing_state() {
    let ctx = Context::default();
    let mut state = ComposerState::default();
    let mut focus = FocusedEditorKind::None;

    focus_composer(&ctx, &mut state, &mut focus);

    let _ = run_composer_frame(
        &ctx,
        vec![Event::Ime(ImeEvent::Preedit {
            text: "th".to_string(),
            active_range_chars: None,
        })],
        &mut state,
        &mut focus,
    );
    assert!(state.ime.composing);

    let _ = run_composer_frame(
        &ctx,
        vec![Event::Ime(ImeEvent::Disabled)],
        &mut state,
        &mut focus,
    );
    assert!(!state.ime.composing);
    assert!(state.ime.preedit_text.is_empty());
}

#[test]
fn restore_last_submitted_backup_restores_draft_when_empty() {
    let mut state = ComposerState::default();
    let speaker = EntityId::new("player_1").unwrap();
    state.draft.text = "Mở cổng".to_string();
    state.set_segment_kind(SegmentKind::Dialogue);
    state.set_speaker(Some(speaker.clone()));

    state.clear_after_submit();
    assert!(state.draft.text.is_empty());
    assert!(state.restore_last_submitted_backup());
    assert_eq!(state.draft.text, "Mở cổng");
    assert_eq!(state.draft.selected_kind, SegmentKind::Dialogue);
    assert_eq!(state.draft.speaker_id, Some(speaker));
}
