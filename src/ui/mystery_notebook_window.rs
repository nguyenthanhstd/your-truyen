//! Sổ tay bí ẩn (T73) — câu hỏi, manh mối, giả thuyết và niềm tin.
//!
//! **Chỉ đọc/ghi `user_notes.sqlite` (sidecar).** Không hàm nào trong module này mở hay
//! ghi `world.sqlite`: nội dung sổ tay không phải trạng thái thế giới, nên không được
//! làm bẩn canonical revision và không bao giờ đi vào `final_result`. `app.rs` đọc dữ
//! liệu qua [`crate::storage::user_notes_store`] rồi truyền vào đây; mọi thao tác người
//! chơi chỉ phát ra [`MysteryNotebookAction`].
//!
//! Bất biến quan trọng nhất là **không rò rỉ tri thức**: một claim đã được event xác
//! minh vẫn hiện "Chưa rõ" nếu event đó không thuộc quyền biết của góc nhìn hiện tại
//! (`event_known_by_perspective == false`). Nhờ vậy chuyển sang nhánh không có event
//! luôn hạ badge về [`VerificationBadge::Unknown`] thay vì để lộ sự thật của nhánh khác.
//!
//! Mỗi claim có hai nhãn **tách biệt** và không được trộn: `epistemic_status` cho biết
//! người ta *tin* điều đó ở mức nào (sự thật / suy luận / lời đồn / giả thuyết), còn
//! [`VerificationBadge`] cho biết thế giới đã *xác minh* điều đó chưa.

use egui::{Color32, RichText, ScrollArea, Ui};

use crate::platform::theme_palette::ThemePalette;

use crate::storage::user_notes_store::{MysteryClue, MysteryQuestion};

/// Id egui của cửa sổ sổ tay.
pub const MYSTERY_NOTEBOOK_ID: &str = "mystery_notebook";

/// Claim chưa có event nào xác minh hay bác bỏ.
pub const CLAIM_VERIFICATION_UNVERIFIED: &str = "unverified";

/// Claim đã được một event xác minh.
pub const CLAIM_VERIFICATION_CONFIRMED: &str = "confirmed_by_event";

/// Claim đã bị một event bác bỏ.
pub const CLAIM_VERIFICATION_REFUTED: &str = "refuted_by_event";

/// Nhãn tiếng Việt khi chưa được phép biết kết quả xác minh.
pub const BADGE_LABEL_UNKNOWN_VI: &str = "Chưa rõ";

/// Nhãn tiếng Việt của claim đã được xác minh.
pub const BADGE_LABEL_CONFIRMED_VI: &str = "Đã xác minh";

/// Nhãn tiếng Việt của claim đã bị bác bỏ.
pub const BADGE_LABEL_REFUTED_VI: &str = "Bị bác bỏ";

/// Nhãn trung tính cho `epistemic_status` lạ.
pub const EPISTEMIC_LABEL_NEUTRAL_VI: &str = "Chưa phân loại";

/// Trạng thái xác minh của một claim theo dữ liệu đã lưu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClaimVerificationState {
    #[default]
    Unverified,
    ConfirmedByEvent,
    RefutedByEvent,
}

impl ClaimVerificationState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unverified => CLAIM_VERIFICATION_UNVERIFIED,
            Self::ConfirmedByEvent => CLAIM_VERIFICATION_CONFIRMED,
            Self::RefutedByEvent => CLAIM_VERIFICATION_REFUTED,
        }
    }

    /// Chuỗi lạ rơi về [`ClaimVerificationState::Unverified`] — không bao giờ suy diễn
    /// thành "đã xác minh" chỉ vì dữ liệu không đọc được.
    pub fn parse(raw: &str) -> Self {
        match raw {
            CLAIM_VERIFICATION_CONFIRMED => Self::ConfirmedByEvent,
            CLAIM_VERIFICATION_REFUTED => Self::RefutedByEvent,
            _ => Self::Unverified,
        }
    }
}

/// Badge hiển thị cho người chơi ở góc nhìn hiện tại.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerificationBadge {
    /// Chưa được phép biết — hoặc claim chưa được xác minh.
    #[default]
    Unknown,
    Confirmed,
    Refuted,
}

/// Liên kết giữa một claim và event xác minh nó.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimLink {
    pub claim_id: String,
    /// `claims.epistemic_status`: `fact` / `inference` / `rumor` / `hypothetical`.
    pub epistemic_status: String,
    pub verification_state: ClaimVerificationState,
    /// Event đã xác minh/bác bỏ; `None` khi chưa có.
    pub confirming_event_id: Option<String>,
    /// Event đó có thuộc tập `known_by_json` của góc nhìn hiện tại không.
    pub event_known_by_perspective: bool,
}

/// Badge cho góc nhìn hiện tại: **chỉ** lộ Đã xác minh / Bị bác bỏ khi event xác minh
/// nằm trong quyền biết của góc nhìn.
pub fn verification_badge(link: &ClaimLink) -> VerificationBadge {
    if !link.event_known_by_perspective {
        return VerificationBadge::Unknown;
    }
    match link.verification_state {
        ClaimVerificationState::ConfirmedByEvent => VerificationBadge::Confirmed,
        ClaimVerificationState::RefutedByEvent => VerificationBadge::Refuted,
        ClaimVerificationState::Unverified => VerificationBadge::Unknown,
    }
}

/// Nhãn tiếng Việt của badge.
pub fn badge_label_vi(badge: VerificationBadge) -> &'static str {
    match badge {
        VerificationBadge::Unknown => BADGE_LABEL_UNKNOWN_VI,
        VerificationBadge::Confirmed => BADGE_LABEL_CONFIRMED_VI,
        VerificationBadge::Refuted => BADGE_LABEL_REFUTED_VI,
    }
}

/// Nhãn tiếng Việt của `claims.epistemic_status`.
///
/// Nhãn này **không** thay cho badge: lời đồn vẫn có thể đã được xác minh, và một sự
/// thật vẫn có thể chưa có event nào chứng minh.
pub fn epistemic_label_vi(status: &str) -> &'static str {
    match status {
        "fact" => "Sự thật",
        "inference" => "Suy luận",
        "rumor" => "Lời đồn",
        "hypothetical" => "Giả thuyết",
        _ => EPISTEMIC_LABEL_NEUTRAL_VI,
    }
}

/// Hành động người chơi phát ra từ sổ tay.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MysteryNotebookAction {
    AddQuestion {
        question: String,
    },
    PinClue {
        question_id: String,
        clue_id: String,
    },
    SetHypothesis {
        question_id: String,
        hypothesis: String,
    },
    CloseQuestion {
        question_id: String,
    },
    OpenClaim {
        claim_id: String,
    },
    #[default]
    None,
}

/// Trạng thái cục bộ của cửa sổ sổ tay.
#[derive(Debug, Clone, Default)]
pub struct MysteryNotebookState {
    pub open: bool,
    pub selected_question: Option<String>,
    pub new_question_draft: String,
}

impl MysteryNotebookState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mở sổ tay và chọn sẵn một câu hỏi (ví dụ khi bấm vào từ transcript).
    pub fn open_at(&mut self, question_id: impl Into<String>) {
        self.open = true;
        self.selected_question = Some(question_id.into());
    }
}

/// Màu badge xác minh, lấy từ bảng ngữ nghĩa rẽ nhánh theme (test 2).
fn badge_color(palette: &ThemePalette, badge: VerificationBadge) -> Color32 {
    match badge {
        VerificationBadge::Unknown => palette.neutral,
        VerificationBadge::Confirmed => palette.success,
        VerificationBadge::Refuted => palette.danger,
    }
}

fn render_claim_link(ui: &mut Ui, link: &ClaimLink, action: &mut MysteryNotebookAction) {
    let palette = ThemePalette::from_visuals(ui.visuals());
    ui.horizontal_wrapped(|ui| {
        let badge = verification_badge(link);
        ui.colored_label(badge_color(&palette, badge), badge_label_vi(badge));
        // Hai nhãn tách biệt: niềm tin (epistemic) không bị badge xác minh lấn át.
        ui.weak(epistemic_label_vi(&link.epistemic_status));
        if ui
            .add(egui::Link::new(RichText::new(&link.claim_id).monospace()))
            .on_hover_text("Mở claim")
            .clicked()
        {
            *action = MysteryNotebookAction::OpenClaim {
                claim_id: link.claim_id.clone(),
            };
        }
    });
}

/// Vẽ cửa sổ sổ tay bí ẩn; trả về **một** hành động cho `app.rs`.
pub fn render_mystery_notebook(
    ctx: &egui::Context,
    state: &mut MysteryNotebookState,
    questions: &[MysteryQuestion],
    clues: &[MysteryClue],
    links: &[ClaimLink],
) -> MysteryNotebookAction {
    if !state.open {
        return MysteryNotebookAction::None;
    }

    let mut open = state.open;
    let mut action = MysteryNotebookAction::None;

    egui::Window::new("Sổ tay bí ẩn")
        .id(egui::Id::unique(MYSTERY_NOTEBOOK_ID))
        .open(&mut open)
        .resizable(true)
        .default_width(420.0)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label("Câu hỏi mới:");
                ui.add(
                    egui::TextEdit::singleline(&mut state.new_question_draft)
                        .hint_text("Điều gì đang bị che giấu?"),
                );
                let submitted = ui.small_button("Thêm").clicked();
                if submitted {
                    let trimmed = state.new_question_draft.trim().to_string();
                    if !trimmed.is_empty() {
                        action = MysteryNotebookAction::AddQuestion { question: trimmed };
                        state.new_question_draft.clear();
                    }
                }
            });
            ui.separator();

            if questions.is_empty() {
                ui.weak("Chưa có câu hỏi nào. Ghi lại điều bạn muốn làm rõ.");
                return;
            }

            ScrollArea::vertical()
                .id_salt("mystery_notebook_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for question in questions {
                        let selected =
                            state.selected_question.as_deref() == Some(&question.question_id);
                        ui.group(|ui| {
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .selectable_label(
                                        selected,
                                        RichText::new(&question.question).strong(),
                                    )
                                    .clicked()
                                {
                                    state.selected_question = Some(question.question_id.clone());
                                }
                                let status_label = if question.status == "open" {
                                    "Đang mở"
                                } else {
                                    "Đã đóng"
                                };
                                ui.weak(status_label);
                            });

                            match question.hypothesis.as_deref() {
                                Some(hypothesis) if !hypothesis.is_empty() => {
                                    ui.label(format!("Giả thuyết: {hypothesis}"));
                                }
                                _ => {
                                    ui.weak("Chưa có giả thuyết.");
                                }
                            }

                            for clue in clues
                                .iter()
                                .filter(|clue| clue.question_id == question.question_id)
                            {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(format!("• {}", clue.clue_text));
                                    if ui.small_button("Ghim").clicked() {
                                        action = MysteryNotebookAction::PinClue {
                                            question_id: question.question_id.clone(),
                                            clue_id: clue.clue_id.clone(),
                                        };
                                    }
                                });
                            }

                            for link in links {
                                render_claim_link(ui, link, &mut action);
                            }

                            ui.horizontal(|ui| {
                                if question.status == "open"
                                    && ui.small_button("Đóng câu hỏi").clicked()
                                {
                                    action = MysteryNotebookAction::CloseQuestion {
                                        question_id: question.question_id.clone(),
                                    };
                                }
                                if ui.small_button("Đặt giả thuyết").clicked() {
                                    let hypothesis = question
                                        .hypothesis
                                        .clone()
                                        .unwrap_or_else(|| question.question.clone());
                                    action = MysteryNotebookAction::SetHypothesis {
                                        question_id: question.question_id.clone(),
                                        hypothesis,
                                    };
                                }
                            });
                        });
                        ui.add_space(4.0);
                    }
                });
        });

    state.open = open;
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::user_notes_store::{MysteryClue, MysteryQuestion};

    fn link(state: ClaimVerificationState, known: bool) -> ClaimLink {
        ClaimLink {
            claim_id: "claim_001".to_string(),
            epistemic_status: "fact".to_string(),
            verification_state: state,
            confirming_event_id: Some("event_001".to_string()),
            event_known_by_perspective: known,
        }
    }

    #[test]
    fn mystery_notebook_badge_is_unknown_whenever_event_is_out_of_sight() {
        for state in [
            ClaimVerificationState::Unverified,
            ClaimVerificationState::ConfirmedByEvent,
        ] {
            for known in [false, true] {
                let badge = verification_badge(&link(state, known));
                if !known {
                    assert_eq!(
                        badge,
                        VerificationBadge::Unknown,
                        "event ngoài quyền biết thì không được lộ kết quả ({state:?})"
                    );
                } else {
                    let expected = if state == ClaimVerificationState::ConfirmedByEvent {
                        VerificationBadge::Confirmed
                    } else {
                        VerificationBadge::Unknown
                    };
                    assert_eq!(badge, expected);
                }
            }
        }
    }

    #[test]
    fn mystery_notebook_rumor_keeps_its_own_label_next_to_confirmed_badge() {
        let mut rumor = link(ClaimVerificationState::ConfirmedByEvent, true);
        rumor.epistemic_status = "rumor".to_string();

        // Badge nói "đã xác minh", nhưng nhãn niềm tin vẫn là "Lời đồn" — không gộp.
        assert_eq!(verification_badge(&rumor), VerificationBadge::Confirmed);
        assert_eq!(
            badge_label_vi(verification_badge(&rumor)),
            BADGE_LABEL_CONFIRMED_VI
        );
        assert_eq!(epistemic_label_vi(&rumor.epistemic_status), "Lời đồn");
        assert_eq!(epistemic_label_vi("fact"), "Sự thật");
        assert_ne!(
            epistemic_label_vi("fact"),
            epistemic_label_vi("rumor"),
            "fact và rumor không được cùng một nhãn"
        );

        assert_eq!(epistemic_label_vi("inference"), "Suy luận");
        assert_eq!(epistemic_label_vi("hypothetical"), "Giả thuyết");
        assert_eq!(epistemic_label_vi("khong_ro"), EPISTEMIC_LABEL_NEUTRAL_VI);
    }

    #[test]
    fn mystery_notebook_branch_switch_downgrades_badge_to_unknown() {
        let mut claim = link(ClaimVerificationState::ConfirmedByEvent, true);
        assert_eq!(verification_badge(&claim), VerificationBadge::Confirmed);

        // Chuyển sang nhánh không có event xác minh: badge hạ về "Chưa rõ".
        claim.event_known_by_perspective = false;
        assert_eq!(verification_badge(&claim), VerificationBadge::Unknown);
        assert_eq!(badge_label_vi(VerificationBadge::Unknown), "Chưa rõ");

        // Trở lại nhánh có event: hiện lại kết quả.
        claim.event_known_by_perspective = true;
        assert_eq!(verification_badge(&claim), VerificationBadge::Confirmed);
    }

    #[test]
    fn mystery_notebook_open_at_sets_open_and_selects_question() {
        let mut state = MysteryNotebookState::new();
        assert!(!state.open);
        assert_eq!(state.selected_question, None);

        state.open_at("question_007");
        assert!(state.open);
        assert_eq!(state.selected_question.as_deref(), Some("question_007"));

        state.open = false;
        state.open_at(String::from("question_008"));
        assert!(state.open);
        assert_eq!(state.selected_question.as_deref(), Some("question_008"));
    }

    #[test]
    fn mystery_notebook_verification_helpers_are_pure_and_take_no_db() {
        // Chữ ký chỉ nhận dữ liệu thuần: không `Connection`, không đường dẫn, nên không
        // thể ghi `world.sqlite`. Sổ tay chỉ đọc/ghi `user_notes.sqlite` ở tầng storage.
        let badge: fn(&ClaimLink) -> VerificationBadge = verification_badge;
        let label: fn(VerificationBadge) -> &'static str = badge_label_vi;
        let epistemic: fn(&str) -> &'static str = epistemic_label_vi;

        assert_eq!(
            label(badge(&link(ClaimVerificationState::Unverified, false))),
            "Chưa rõ"
        );
        assert_eq!(epistemic("rumor"), "Lời đồn");

        // Cùng đầu vào cho cùng đầu ra (không phụ thuộc thời gian hay trạng thái ẩn).
        let sample = link(ClaimVerificationState::RefutedByEvent, true);
        assert_eq!(verification_badge(&sample), verification_badge(&sample));
        assert_eq!(
            verification_badge(&sample),
            VerificationBadge::Refuted,
            "refuted_by_event + event đã biết phải hiện Bị bác bỏ"
        );
    }

    #[test]
    fn mystery_notebook_state_parse_round_trips_and_defaults_to_unverified() {
        for state in [
            ClaimVerificationState::Unverified,
            ClaimVerificationState::ConfirmedByEvent,
            ClaimVerificationState::RefutedByEvent,
        ] {
            assert_eq!(ClaimVerificationState::parse(state.as_str()), state);
        }
        assert_eq!(
            ClaimVerificationState::parse("khong_ro"),
            ClaimVerificationState::Unverified
        );
        assert_eq!(
            ClaimVerificationState::default(),
            ClaimVerificationState::Unverified
        );
    }

    #[test]
    fn mystery_notebook_renders_closed_and_open_without_panic() {
        let mut closed = MysteryNotebookState::new();
        let ctx = egui::Context::default();
        // `egui::Window` cần font đã nạp, nên phải chạy context một lần trước.
        ctx.run_ui(Default::default(), |_ui| {})
            .textures_delta
            .clear();
        assert_eq!(
            render_mystery_notebook(&ctx, &mut closed, &[], &[], &[]),
            MysteryNotebookAction::None
        );

        let mut open = MysteryNotebookState::new();
        open.open_at("question_001");
        let questions = vec![MysteryQuestion {
            question_id: "question_001".to_string(),
            save_id: "save_001".to_string(),
            question: "Ai đứng sau vụ cháy?".to_string(),
            hypothesis: Some("Trưởng lão".to_string()),
            status: "open".to_string(),
            created_at_utc: "2026-01-01T00:00:00Z".to_string(),
            updated_at_utc: "2026-01-01T00:00:00Z".to_string(),
        }];
        let clues = vec![MysteryClue {
            clue_id: "clue_001".to_string(),
            question_id: "question_001".to_string(),
            save_id: "save_001".to_string(),
            clue_text: "Tro còn ấm.".to_string(),
            source_turn_id: None,
            source_message_id: None,
            source_block_ordinal: None,
            claim_id: None,
            fact_id: None,
            event_id: None,
            created_at_utc: "2026-01-01T00:00:00Z".to_string(),
        }];
        let links = vec![link(ClaimVerificationState::ConfirmedByEvent, false)];

        let action = render_mystery_notebook(&ctx, &mut open, &questions, &clues, &links);
        assert_eq!(action, MysteryNotebookAction::None);
        assert!(open.open);
        assert_eq!(open.selected_question.as_deref(), Some("question_001"));
    }
}
