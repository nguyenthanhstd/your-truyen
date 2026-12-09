//! Hộp thoại xem và duyệt kế hoạch phối hợp tại cổng `need_simulation` (T75).
//!
//! Module này thuần **hiển thị + trạng thái**: không mở SQLite, không gọi mạng, không
//! chạy `TimelineScheduler` và không chạm RNG. Nó chỉ tiêu thụ một
//! [`PendingPlanPrompt`] đã được engine dựng từ hàng `pending_plans` rồi trả về
//! [`PendingPlanDecision`] để `app.rs` phát lệnh duyệt/từ chối tương ứng.
//!
//! Bất biến cốt tử nằm ngay trong [`can_approve`]: khi kế hoạch đã bị khóa bởi
//! `locked_plan_hash`, nút *Chấp nhận* **chỉ** bật nếu hash tính lại từ plan JSON hiện
//! tại khớp hash đã khóa. Nhờ vậy người chơi không thể duyệt một bản kế hoạch đã bị sửa
//! sau khi khóa, và mô phỏng không bao giờ chạy trên dữ liệu khác bản đã kiểm (`LP06`).

use eframe::egui;

/// Định danh ổn định cho `egui` memory và cho test UI.
pub const PLAN_APPROVAL_MODAL_ID: &str = "plan_approval_modal";

/// Tiêu đề cửa sổ duyệt kế hoạch.
pub const MODAL_TITLE: &str = "Duyệt kế hoạch phối hợp";

/// Lý do tạm dừng: kế hoạch tới một điểm cần người chơi quyết định.
pub const PAUSE_REASON_DECISION_POINT: &str = "decision_point";

/// Lý do tạm dừng: hai node cùng giữ chỗ một tài nguyên có hạn.
pub const PAUSE_REASON_RESOURCE_CONFLICT: &str = "resource_conflict";

/// Lý do tạm dừng: NPC độc lập từ chối phối hợp.
pub const PAUSE_REASON_NPC_REFUSAL: &str = "npc_refusal";

/// Nhãn nút chấp nhận kế hoạch.
pub const APPROVE_PLAN_LABEL: &str = "Chấp nhận kế hoạch";

/// Nhãn nút đổi cách tiếp cận (hủy bản nháp, trả nội dung về ô soạn).
pub const REJECT_PLAN_LABEL: &str = "Đổi cách tiếp cận";

/// Nhãn nút tự gõ lại chỉ đạo với kế hoạch đã sửa.
pub const EDIT_PLAN_LABEL: &str = "Tự gõ lại chỉ đạo";

/// Nhãn nút để sau (giữ nguyên kế hoạch đang chờ).
pub const DEFER_PLAN_LABEL: &str = "Để sau";

/// Câu cảnh báo khi hash tính lại không còn khớp `locked_plan_hash`.
pub const HASH_MISMATCH_NOTICE_VI: &str =
    "Kế hoạch đã thay đổi sau khi khóa nên không thể chấp nhận bản cũ. Hãy sửa lại chỉ đạo.";

/// Quyết định người chơi đưa ra trên hộp thoại duyệt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingPlanDecision {
    /// Chấp nhận đúng bản đã xem; engine khóa `locked_plan_hash` rồi mới chạy mô phỏng.
    Approve,
    /// Hủy bản nháp hiện tại kèm lý do (có thể rỗng) và trả nội dung về ô soạn.
    Reject { reason: String },
    /// Gửi lại kế hoạch đã sửa để engine kiểm và chạy như một lượt mới.
    EditAndResume { edited_plan_json: String },
    /// Để sau: giữ nguyên kế hoạch đang chờ, không chạm RNG hay world state.
    Defer,
}

/// Một kế hoạch đang chờ duyệt, dựng từ hàng `pending_plans` (migration `0014`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PendingPlanPrompt {
    pub plan_id: String,
    pub scene_id: String,
    pub paused_at_node_id: String,
    pub reason: String,
    pub plan_json: String,
    /// Tóm tắt từng node còn lại: `"<node id>: <mô tả>"`.
    pub remaining_node_summary: Vec<String>,
    /// Hash đã khóa; `None` khi đây là lần duyệt đầu (chưa có outcome nào).
    pub locked_plan_hash_hex: Option<String>,
}

/// Nhãn tiếng Việt cho lý do tạm dừng. Lý do ngoài ba nhóm đã biết hiển thị "Khác".
pub fn reason_label_vi(reason: &str) -> &'static str {
    match reason {
        PAUSE_REASON_DECISION_POINT => "Điểm quyết định",
        PAUSE_REASON_RESOURCE_CONFLICT => "Xung đột tài nguyên",
        PAUSE_REASON_NPC_REFUSAL => "NPC từ chối",
        _ => "Khác",
    }
}

/// `true` khi được phép chấp nhận kế hoạch.
///
/// Không có hash khóa (lần duyệt đầu) thì luôn cho duyệt. Đã khóa thì hash tính lại từ
/// plan JSON hiện tại **phải** khớp, nếu không nút duyệt bị tắt.
pub fn can_approve(prompt: &PendingPlanPrompt, recomputed_hash_hex: &str) -> bool {
    let Some(locked) = prompt.locked_plan_hash_hex.as_deref() else {
        return true;
    };
    locked
        .trim()
        .eq_ignore_ascii_case(recomputed_hash_hex.trim())
}

/// Trạng thái hộp thoại duyệt kế hoạch.
#[derive(Debug, Clone, Default)]
pub struct PlanApprovalModalState {
    pub open: bool,
    pub prompt: Option<PendingPlanPrompt>,
    /// Lý do người chơi gõ khi chọn *Đổi cách tiếp cận*.
    pub reject_reason_draft: String,
    /// Bản kế hoạch JSON người chơi sửa trước khi gửi lại.
    pub edit_draft: String,
}

impl PlanApprovalModalState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mở hộp thoại với kế hoạch đang chờ; bản sửa tay được nạp từ `plan_json`.
    pub fn open_with(&mut self, prompt: PendingPlanPrompt) {
        self.open = true;
        self.edit_draft = prompt.plan_json.clone();
        self.reject_reason_draft.clear();
        self.prompt = Some(prompt);
    }

    /// Đóng hộp thoại và bỏ kế hoạch đang giữ (không ghi gì xuống đĩa).
    pub fn close(&mut self) {
        self.open = false;
        self.prompt = None;
        self.reject_reason_draft.clear();
        self.edit_draft.clear();
    }

    /// Ẩn hộp thoại nhưng **giữ** kế hoạch đang chờ để mở lại.
    ///
    /// Trước đây "Để sau" gọi [`Self::close`] ⇒ xoá luôn `prompt`, còn engine vẫn đứng
    /// chờ quyết định trong `receiver.recv()` (không có timeout): lượt treo vô hạn mà
    /// người chơi không còn cách nào duyệt lại (NHAT-KY 118).
    pub fn defer(&mut self) {
        self.open = false;
        self.reject_reason_draft.clear();
    }

    /// Mở lại hộp thoại cho kế hoạch đang chờ (không có gì để mở thì không làm gì).
    pub fn reopen(&mut self) -> bool {
        if self.prompt.is_some() {
            self.open = true;
            true
        } else {
            false
        }
    }

    /// `true` khi có kế hoạch đang chờ nhưng hộp thoại đang ẩn — UI phải hiện nút mở lại.
    pub fn has_hidden_prompt(&self) -> bool {
        self.prompt.is_some() && !self.open
    }
}

/// Cổng duyệt: trả về `(được_duyệt, ghi_chú_hiển_thị)`.
fn approval_gate(prompt: &PendingPlanPrompt, recomputed: Option<&str>) -> (bool, String) {
    match (prompt.locked_plan_hash_hex.as_deref(), recomputed) {
        (Some(locked), Some(hash)) => {
            let allowed = can_approve(prompt, hash);
            let note = if allowed {
                format!("Khớp hash đã khóa: {locked}")
            } else {
                HASH_MISMATCH_NOTICE_VI.to_string()
            };
            (allowed, note)
        }
        (Some(locked), None) => (
            false,
            format!("Chưa tính lại được hash của bản đang khóa ({locked}); không thể chấp nhận."),
        ),
        (None, _) => (
            true,
            "Bản đề xuất chưa bị khóa — duyệt sẽ khóa hash tại đây.".to_string(),
        ),
    }
}

/// Vẽ hộp thoại duyệt kế hoạch và trả về quyết định của người chơi (nếu có).
///
/// `recomputed_hash_hex` là hash tính lại từ plan JSON hiện tại; `None` khi engine chưa
/// tính được — trường hợp đó **chặn** duyệt nếu kế hoạch đã có hash khóa.
pub fn render_plan_approval_modal(
    ctx: &egui::Context,
    state: &mut PlanApprovalModalState,
    recomputed_hash_hex: Option<&str>,
) -> Option<PendingPlanDecision> {
    if !state.open {
        return None;
    }
    let Some(prompt) = state.prompt.as_ref() else {
        // Không có kế hoạch nào để duyệt: đóng lại thay vì vẽ cửa sổ rỗng.
        state.open = false;
        return None;
    };

    let plan_id = prompt.plan_id.clone();
    let scene_id = prompt.scene_id.clone();
    let paused_at = prompt.paused_at_node_id.clone();
    let reason = reason_label_vi(&prompt.reason).to_string();
    let summary = prompt.remaining_node_summary.clone();
    let (approval_allowed, gate_note) = approval_gate(prompt, recomputed_hash_hex);

    let reject_draft = &mut state.reject_reason_draft;
    let edit_draft = &mut state.edit_draft;
    let mut open = state.open;
    let mut decision: Option<PendingPlanDecision> = None;

    egui::Window::new(MODAL_TITLE)
        .id(egui::Id::unique(PLAN_APPROVAL_MODAL_ID))
        .open(&mut open)
        .resizable(true)
        .collapsible(false)
        .default_width(520.0)
        .show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("Kế hoạch:").strong());
                ui.monospace(&plan_id);
                ui.weak(format!("Cảnh: {scene_id}"));
                ui.weak(format!("Dừng tại node: {paused_at}"));
            });
            ui.label(format!("Lý do tạm dừng: {reason}"));
            ui.separator();

            ui.label(egui::RichText::new("Các bước còn lại").strong());
            if summary.is_empty() {
                ui.weak("Kế hoạch không còn node nào chờ thực hiện.");
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("plan_approval_summary")
                    .max_height(160.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for line in &summary {
                            ui.label(format!("• {line}"));
                        }
                    });
            }
            ui.separator();

            ui.horizontal_wrapped(|ui| {
                let approve = ui
                    .add_enabled(approval_allowed, egui::Button::new(APPROVE_PLAN_LABEL))
                    .on_hover_text("Khóa locked_plan_hash và chạy mô phỏng đúng bản đã xem.");
                if approve.clicked() {
                    decision = Some(PendingPlanDecision::Approve);
                }
                if ui
                    .add(egui::Button::new(REJECT_PLAN_LABEL))
                    .on_hover_text("Hủy bản nháp, không chạm RNG hay world state.")
                    .clicked()
                {
                    decision = Some(PendingPlanDecision::Reject {
                        reason: reject_draft.trim().to_string(),
                    });
                }
                if ui
                    .add(egui::Button::new(DEFER_PLAN_LABEL))
                    .on_hover_text("Giữ kế hoạch đang chờ để quyết định sau.")
                    .clicked()
                {
                    decision = Some(PendingPlanDecision::Defer);
                }
            });
            ui.weak(gate_note.as_str());
            ui.separator();

            ui.label("Lý do đổi cách tiếp cận (không bắt buộc):");
            ui.add(
                egui::TextEdit::singleline(reject_draft)
                    .hint_text("Ví dụ: đừng kéo NPC vào trận")
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(6.0);
            ui.label("Bản kế hoạch gửi lại (JSON):");
            ui.add(
                egui::TextEdit::multiline(edit_draft)
                    .desired_rows(6)
                    .desired_width(f32::INFINITY)
                    .code_editor(),
            );
            if ui
                .add_enabled(
                    !edit_draft.trim().is_empty(),
                    egui::Button::new(EDIT_PLAN_LABEL),
                )
                .on_hover_text("Gửi lại kế hoạch đã sửa như một lượt mới.")
                .clicked()
            {
                decision = Some(PendingPlanDecision::EditAndResume {
                    edited_plan_json: edit_draft.clone(),
                });
            }
        });

    // Nút X chỉ "để sau": kế hoạch còn trong `prompt` để mở lại, không bị hủy ngầm.
    state.open = open;
    if matches!(
        decision,
        Some(PendingPlanDecision::Approve)
            | Some(PendingPlanDecision::Reject { .. })
            | Some(PendingPlanDecision::EditAndResume { .. })
    ) {
        state.close();
    }
    decision
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(reason: &str, locked: Option<&str>) -> PendingPlanPrompt {
        PendingPlanPrompt {
            plan_id: "plan_001".to_string(),
            scene_id: "scene_courtyard".to_string(),
            paused_at_node_id: "node_03".to_string(),
            reason: reason.to_string(),
            plan_json: r#"{"nodes":[]}"#.to_string(),
            remaining_node_summary: vec!["node_03: đợi tín hiệu".to_string()],
            locked_plan_hash_hex: locked.map(str::to_string),
        }
    }

    #[test]
    fn plan_approval_can_approve_requires_matching_locked_hash() {
        let locked = prompt(PAUSE_REASON_DECISION_POINT, Some("aabbcc"));
        assert!(
            !can_approve(&locked, "ddeeff"),
            "hash khác hash đã khóa thì không được duyệt"
        );
        assert!(can_approve(&locked, "aabbcc"), "hash khớp phải duyệt được");

        let unlocked = prompt(PAUSE_REASON_DECISION_POINT, None);
        assert!(
            can_approve(&unlocked, ""),
            "lần duyệt đầu chưa khóa hash thì luôn cho duyệt"
        );
    }

    #[test]
    fn plan_approval_open_with_seeds_edit_draft_from_plan_json() {
        let mut state = PlanApprovalModalState::new();
        let mut pending = prompt(PAUSE_REASON_RESOURCE_CONFLICT, None);
        pending.plan_json = r#"{"nodes":[{"id":"node_03"}]}"#.to_string();

        state.open_with(pending.clone());

        assert!(state.open, "open_with phải mở hộp thoại");
        assert_eq!(state.prompt.as_ref(), Some(&pending));
        assert_eq!(state.edit_draft, pending.plan_json);
    }

    #[test]
    fn plan_approval_reason_labels_are_distinct_and_fallback_to_khac() {
        let decision_point = reason_label_vi(PAUSE_REASON_DECISION_POINT);
        let resource_conflict = reason_label_vi(PAUSE_REASON_RESOURCE_CONFLICT);
        let npc_refusal = reason_label_vi(PAUSE_REASON_NPC_REFUSAL);

        assert_eq!(decision_point, "Điểm quyết định");
        assert_eq!(resource_conflict, "Xung đột tài nguyên");
        assert_eq!(npc_refusal, "NPC từ chối");
        assert_ne!(decision_point, resource_conflict);
        assert_ne!(decision_point, npc_refusal);
        assert_ne!(resource_conflict, npc_refusal);
        assert_eq!(reason_label_vi("waiting_for_player"), "Khác");
        assert_eq!(reason_label_vi(""), "Khác");
    }

    #[test]
    fn plan_approval_close_clears_prompt_and_open_flag() {
        let mut state = PlanApprovalModalState::new();
        state.open_with(prompt(PAUSE_REASON_NPC_REFUSAL, None));
        assert!(state.open);

        state.close();

        assert!(!state.open);
        assert!(state.prompt.is_none());
        assert!(state.edit_draft.is_empty());
    }

    /// "Để sau" phải **giữ** kế hoạch: engine vẫn đứng chờ quyết định, nên xoá prompt là
    /// biến lượt thành treo vĩnh viễn không đường duyệt lại (NHAT-KY 118).
    #[test]
    fn plan_approval_defer_keeps_prompt_and_can_reopen() {
        let mut state = PlanApprovalModalState::new();
        state.open_with(prompt(PAUSE_REASON_NPC_REFUSAL, Some("aabb")));
        assert!(!state.has_hidden_prompt());

        state.defer();

        assert!(!state.open);
        assert!(state.prompt.is_some(), "Để sau không được xoá kế hoạch");
        assert!(state.has_hidden_prompt());
        assert!(state.reopen());
        assert!(state.open);
        assert!(!state.has_hidden_prompt());
    }

    #[test]
    fn plan_approval_reopen_without_prompt_does_nothing() {
        let mut state = PlanApprovalModalState::new();
        assert!(!state.reopen());
        assert!(!state.open);
    }

    #[test]
    fn plan_approval_closed_modal_renders_nothing() {
        let ctx = egui::Context::default();
        let mut state = PlanApprovalModalState::new();
        assert_eq!(
            render_plan_approval_modal(&ctx, &mut state, Some("aabb")),
            None
        );
        assert!(!state.open);
    }
}
