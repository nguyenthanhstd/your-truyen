use egui::{Key, Modifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutAction {
    SubmitTurn,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Find,
    CancelTurn,
}

/// Giải mã phím tắt trong composer. Khi `ime_composing == true`, chặn mọi phím tắt
/// (bao gồm `Primary+Enter`) để không cắt ngang bộ gõ tiếng Việt.
pub fn resolve_composer_shortcut(
    key: Key,
    modifiers: Modifiers,
    ime_composing: bool,
) -> Option<ShortcutAction> {
    if ime_composing {
        return None;
    }

    if modifiers.command && !modifiers.shift && !modifiers.alt && matches!(key, Key::Enter) {
        return Some(ShortcutAction::SubmitTurn);
    }

    if modifiers.command && !modifiers.alt {
        if matches!(key, Key::Z) && !modifiers.shift {
            return Some(ShortcutAction::Undo);
        }
        if matches!(key, Key::Y) && !modifiers.shift {
            return Some(ShortcutAction::Redo);
        }
        if matches!(key, Key::Z) && modifiers.shift {
            return Some(ShortcutAction::Redo);
        }
        if matches!(key, Key::X) && !modifiers.shift {
            return Some(ShortcutAction::Cut);
        }
        if matches!(key, Key::C) && !modifiers.shift {
            return Some(ShortcutAction::Copy);
        }
        if matches!(key, Key::V) && !modifiers.shift {
            return Some(ShortcutAction::Paste);
        }
        if matches!(key, Key::A) && !modifiers.shift {
            return Some(ShortcutAction::SelectAll);
        }
        if matches!(key, Key::F) && !modifiers.shift {
            return Some(ShortcutAction::Find);
        }
    }

    if !modifiers.any() && matches!(key, Key::Escape) {
        return Some(ShortcutAction::CancelTurn);
    }

    None
}

/// Nhãn phím Command trên macOS.
pub const MACOS_LABEL_CMD: &str = "⌘";

/// Nhãn phím Ctrl trên Windows/Linux và mọi nền tảng khác.
pub const OTHER_LABEL_CTRL: &str = "Ctrl";

/// Bố cục bàn phím ảnh hưởng tới khả năng gõ phím tắt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardLayout {
    /// Bố cục chuẩn Mỹ/Anh.
    Qwerty,
    /// Bố cục Pháp/Bỉ: các hàng phím đổi chỗ nhưng phím chữ vẫn đủ.
    Azerty,
    /// Bố cục lạ (kana, dvorak biến thể…) chưa được kiểm chứng.
    Other,
}

/// Nhãn phím bổ trợ theo hệ điều hành: `"macos"` dùng `⌘`, còn lại dùng `Ctrl`.
pub fn modifier_label_vi(target_os: &str) -> &'static str {
    if target_os.eq_ignore_ascii_case("macos") || target_os.eq_ignore_ascii_case("mac") {
        MACOS_LABEL_CMD
    } else {
        OTHER_LABEL_CTRL
    }
}

/// Gợi ý phím tắt dạng người đọc được, ví dụ `"⌘+Enter"` hoặc `"Ctrl+Enter"`.
pub fn shortcut_hint(action: ShortcutAction, target_os: &str) -> &'static str {
    let macos = matches!(modifier_label_vi(target_os), MACOS_LABEL_CMD);
    match (action, macos) {
        (ShortcutAction::SubmitTurn, true) => "⌘+Enter",
        (ShortcutAction::SubmitTurn, false) => "Ctrl+Enter",
        (ShortcutAction::Undo, true) => "⌘+Z",
        (ShortcutAction::Undo, false) => "Ctrl+Z",
        (ShortcutAction::Redo, true) => "⌘+Shift+Z",
        (ShortcutAction::Redo, false) => "Ctrl+Shift+Z",
        (ShortcutAction::Cut, true) => "⌘+X",
        (ShortcutAction::Cut, false) => "Ctrl+X",
        (ShortcutAction::Copy, true) => "⌘+C",
        (ShortcutAction::Copy, false) => "Ctrl+C",
        (ShortcutAction::Paste, true) => "⌘+V",
        (ShortcutAction::Paste, false) => "Ctrl+V",
        (ShortcutAction::SelectAll, true) => "⌘+A",
        (ShortcutAction::SelectAll, false) => "Ctrl+A",
        (ShortcutAction::Find, true) => "⌘+F",
        (ShortcutAction::Find, false) => "Ctrl+F",
        (ShortcutAction::CancelTurn, true) => "Esc",
        (ShortcutAction::CancelTurn, false) => "Esc",
    }
}

/// Toàn bộ hành động phím tắt, dùng để kiểm tra tính đầy đủ.
pub const ALL_SHORTCUT_ACTIONS: [ShortcutAction; 9] = [
    ShortcutAction::SubmitTurn,
    ShortcutAction::Undo,
    ShortcutAction::Redo,
    ShortcutAction::Cut,
    ShortcutAction::Copy,
    ShortcutAction::Paste,
    ShortcutAction::SelectAll,
    ShortcutAction::Find,
    ShortcutAction::CancelTurn,
];

/// `true` khi phím tắt của `action` còn bấm được trên bố cục `layout`.
///
/// Lựa chọn đã ghim: mọi phím tắt trong app đều dùng phím **chữ** (Z/Y/X/C/V/A/F)
/// hoặc phím điều hướng không phụ thuộc hàng phím (Enter, Escape), không dùng
/// `+`/`-`/`(` nên AZERTY hoạt động y hệt QWERTY. Chỉ `Other` bị coi là không
/// dùng được cho hai hành động phụ thuộc phím không phải chữ là `SubmitTurn`
/// (Enter) và `CancelTurn` (Escape) vì chưa kiểm chứng vị trí hai phím đó.
pub fn resolve_with_layout(action: ShortcutAction, layout: KeyboardLayout) -> bool {
    match layout {
        KeyboardLayout::Qwerty | KeyboardLayout::Azerty => true,
        KeyboardLayout::Other => !matches!(
            action,
            ShortcutAction::SubmitTurn | ShortcutAction::CancelTurn
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ime_composing_blocks_primary_enter_and_undo_shortcuts() {
        assert_eq!(
            resolve_composer_shortcut(Key::Enter, Modifiers::COMMAND, true),
            None
        );
        assert_eq!(
            resolve_composer_shortcut(Key::Z, Modifiers::COMMAND, true),
            None
        );
        assert_eq!(
            resolve_composer_shortcut(Key::Enter, Modifiers::COMMAND, false),
            Some(ShortcutAction::SubmitTurn)
        );
        assert_eq!(
            resolve_composer_shortcut(Key::Z, Modifiers::COMMAND, false),
            Some(ShortcutAction::Undo)
        );
        assert_eq!(
            resolve_composer_shortcut(Key::Y, Modifiers::COMMAND, false),
            Some(ShortcutAction::Redo)
        );
        assert_eq!(
            resolve_composer_shortcut(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT, false),
            Some(ShortcutAction::Redo)
        );
    }

    #[test]
    fn modifier_label_follows_target_os() {
        assert_eq!(modifier_label_vi("macos"), MACOS_LABEL_CMD);
        assert_eq!(modifier_label_vi("MacOS"), MACOS_LABEL_CMD);
        assert_eq!(modifier_label_vi("windows"), OTHER_LABEL_CTRL);
        assert_eq!(modifier_label_vi("linux"), OTHER_LABEL_CTRL);
        assert_eq!(modifier_label_vi(""), OTHER_LABEL_CTRL);
    }

    #[test]
    fn shortcut_hint_is_total_for_all_actions_and_os_families() {
        for action in ALL_SHORTCUT_ACTIONS {
            assert!(!shortcut_hint(action, "macos").is_empty());
            assert!(!shortcut_hint(action, "windows").is_empty());
            assert!(!shortcut_hint(action, "linux").is_empty());
        }
    }

    #[test]
    fn shortcut_hint_is_distinct_per_action_within_os_family() {
        for target_os in ["macos", "windows", "linux"] {
            let hints: Vec<_> = ALL_SHORTCUT_ACTIONS
                .iter()
                .map(|action| shortcut_hint(*action, target_os))
                .collect();
            for (index, hint) in hints.iter().enumerate() {
                assert!(
                    !hints[..index].contains(hint),
                    "gợi ý trùng trên {target_os}: {hint}"
                );
            }
        }
    }

    #[test]
    fn shortcut_hint_uses_platform_modifier_label() {
        assert_eq!(
            shortcut_hint(ShortcutAction::SubmitTurn, "macos"),
            "⌘+Enter"
        );
        assert_eq!(
            shortcut_hint(ShortcutAction::SubmitTurn, "windows"),
            "Ctrl+Enter"
        );
        assert!(shortcut_hint(ShortcutAction::Copy, "macos").starts_with("⌘"));
        assert!(shortcut_hint(ShortcutAction::Copy, "linux").starts_with("Ctrl"));
        assert_eq!(shortcut_hint(ShortcutAction::CancelTurn, "macos"), "Esc");
    }

    #[test]
    fn azerty_resolves_every_ctrl_based_shortcut() {
        for action in ALL_SHORTCUT_ACTIONS {
            assert!(
                resolve_with_layout(action, KeyboardLayout::Azerty),
                "AZERTY phải bấm được {}",
                shortcut_hint(action, "windows")
            );
        }
        for action in ALL_SHORTCUT_ACTIONS {
            assert!(resolve_with_layout(action, KeyboardLayout::Qwerty));
        }
    }

    #[test]
    fn other_layout_only_drops_non_letter_keys() {
        // Đã ghim: `Other` chỉ mất Enter và Escape, các phím chữ vẫn bấm được.
        assert!(!resolve_with_layout(
            ShortcutAction::SubmitTurn,
            KeyboardLayout::Other
        ));
        assert!(!resolve_with_layout(
            ShortcutAction::CancelTurn,
            KeyboardLayout::Other
        ));
        assert!(resolve_with_layout(
            ShortcutAction::Undo,
            KeyboardLayout::Other
        ));
        assert!(resolve_with_layout(
            ShortcutAction::Copy,
            KeyboardLayout::Other
        ));
        assert!(resolve_with_layout(
            ShortcutAction::Find,
            KeyboardLayout::Other
        ));
    }

    #[test]
    fn layout_resolution_agrees_with_composer_resolver() {
        // Mọi hành động mà bộ giải mã composer trả về đều phải resolve được trên AZERTY.
        let parsed = resolve_composer_shortcut(Key::F, Modifiers::COMMAND, false);
        assert_eq!(parsed, Some(ShortcutAction::Find));
        assert!(resolve_with_layout(
            ShortcutAction::Find,
            KeyboardLayout::Azerty
        ));
    }
}
