use crate::domain::action::{InputSegment, SegmentKind, SegmentOrigin};
use crate::domain::ids::EntityId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusedEditorKind {
    None,
    Composer,
    TranscriptReadOnly,
    ProgressLogReadOnly,
    OtherTextInput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerSnapshot {
    pub text: String,
    pub selected_kind: SegmentKind,
    pub speaker_id: Option<EntityId>,
    pub target_id: Option<EntityId>,
    pub segments: Vec<InputSegment>,
    pub cursor_char_idx: Option<usize>,
}

impl Default for ComposerSnapshot {
    fn default() -> Self {
        Self {
            text: String::new(),
            selected_kind: SegmentKind::AutoDetect,
            speaker_id: None,
            target_id: None,
            segments: Vec::new(),
            cursor_char_idx: None,
        }
    }
}

impl ComposerSnapshot {
    pub fn build_segments_for_submit(&self) -> Vec<InputSegment> {
        if !self.segments.is_empty() {
            return self.segments.clone();
        }
        if self.text.trim().is_empty() {
            return Vec::new();
        }
        // Thẻ `Nhãn:` trong khung nhập ⇒ nhiều đoạn khác loại trong một lượt.
        let fallback_kind = if self.selected_kind == SegmentKind::AutoDetect {
            SegmentKind::Action
        } else {
            self.selected_kind
        };
        let tagged = crate::policy::input::parse_inline_tags(&self.text, fallback_kind);
        if !tagged.is_empty() {
            // Giữ người nói/người nghe mà người chơi đã chọn cho mọi đoạn tách ra.
            return tagged
                .into_iter()
                .enumerate()
                .map(|(idx, mut seg)| {
                    seg.id = format!("seg_{idx}");
                    seg.actor_id = self.speaker_id.clone();
                    seg.target_ids = self.target_id.iter().cloned().collect();
                    seg.origin = SegmentOrigin::UserTagged;
                    seg
                })
                .collect();
        }
        let origin = if self.selected_kind == SegmentKind::AutoDetect {
            SegmentOrigin::AutoDetected
        } else {
            SegmentOrigin::UserTagged
        };
        let target_ids = self.target_id.iter().cloned().collect();
        vec![InputSegment {
            id: "seg_0".to_string(),
            kind: self.selected_kind,
            actor_id: self.speaker_id.clone(),
            target_ids,
            channel: None,
            text: self.text.clone(),
            origin,
        }]
    }
}

#[derive(Debug, Clone)]
pub struct ComposerUndoStack {
    entries: Vec<ComposerSnapshot>,
    cursor: usize,
    max_depth: usize,
}

impl ComposerUndoStack {
    pub fn new(initial: ComposerSnapshot, max_depth: usize) -> Self {
        Self {
            entries: vec![initial],
            cursor: 0,
            max_depth: max_depth.max(2),
        }
    }

    pub fn current(&self) -> &ComposerSnapshot {
        &self.entries[self.cursor]
    }

    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_redo(&self) -> bool {
        self.cursor + 1 < self.entries.len()
    }

    pub fn record(&mut self, next: ComposerSnapshot) -> bool {
        if self.entries[self.cursor] == next {
            return false;
        }
        self.entries.truncate(self.cursor + 1);
        self.entries.push(next);
        if self.entries.len() > self.max_depth {
            let overflow = self.entries.len() - self.max_depth;
            self.entries.drain(0..overflow);
        }
        self.cursor = self.entries.len() - 1;
        true
    }

    pub fn undo(&mut self) -> Option<&ComposerSnapshot> {
        if !self.can_undo() {
            return None;
        }
        self.cursor -= 1;
        Some(&self.entries[self.cursor])
    }

    pub fn redo(&mut self) -> Option<&ComposerSnapshot> {
        if !self.can_redo() {
            return None;
        }
        self.cursor += 1;
        Some(&self.entries[self.cursor])
    }

    pub fn reset(&mut self, snapshot: ComposerSnapshot) {
        self.entries.clear();
        self.entries.push(snapshot);
        self.cursor = 0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EditCapabilities {
    pub can_undo: bool,
    pub can_redo: bool,
    pub can_cut: bool,
    pub can_copy: bool,
    pub can_paste: bool,
    pub can_select_all: bool,
    pub can_find: bool,
}

pub fn compute_edit_capabilities(
    focus: FocusedEditorKind,
    stack: &ComposerUndoStack,
    has_selection: bool,
) -> EditCapabilities {
    match focus {
        FocusedEditorKind::None => EditCapabilities::default(),
        FocusedEditorKind::Composer => EditCapabilities {
            can_undo: stack.can_undo(),
            can_redo: stack.can_redo(),
            can_cut: has_selection,
            can_copy: has_selection,
            can_paste: true,
            can_select_all: !stack.current().text.is_empty(),
            can_find: true,
        },
        FocusedEditorKind::TranscriptReadOnly | FocusedEditorKind::ProgressLogReadOnly => {
            EditCapabilities {
                can_undo: false,
                can_redo: false,
                can_cut: false,
                can_copy: has_selection,
                can_paste: false,
                can_select_all: true,
                can_find: true,
            }
        }
        FocusedEditorKind::OtherTextInput => EditCapabilities {
            can_undo: false,
            can_redo: false,
            can_cut: has_selection,
            can_copy: has_selection,
            can_paste: true,
            can_select_all: true,
            can_find: false,
        },
    }
}
