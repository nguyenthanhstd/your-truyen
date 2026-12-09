//! Một vòng chạy lượt hoàn chỉnh (`.plan/24 §3`).
//!
//! Thứ tự bắt buộc: `policy/input → idempotency (save_id, request_id) →
//! expected_base_revision → snapshot → intent router (thẩm quyền Rust) → AI chỉ để
//! diễn đạt → verifier → commit`.
//!
//! Điểm khác với bản cũ:
//! - Không còn đích di chuyển hardcode: `intent_router` quyết định thao tác tất định từ
//!   dữ liệu snapshot. Khi không xác định được thao tác tất định, AI có hai đường: trả
//!   `need_simulation` để Rust mô phỏng kế hoạch, hoặc trả `final_result` không đổi trạng
//!   thái thế giới (lượt kể chuyện thuần) — khi đó engine commit một biên nhận 0 hiệu lực
//!   thay vì huỷ lượt (NHAT-KY 141).
//! - `strict_json` là cửa duy nhất; normalizer chỉ chạy khi opt-in.
//! - Kiểm tra echo `request_id`/`loop_flag`/`plan` của AI với thẩm quyền.
//! - Block lưu DB giữ nguyên visibility/epistemic/known_by của AI (đã kiểm bởi verifier).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use rusqlite::Connection;
use tokio_util::sync::CancellationToken;

use crate::ai::errors::AiAdapterError;
use crate::ai::json_normalizer::normalize_narrow_json;
use crate::ai::loop_controller::{LoopController, LoopDirective, LoopMode};
use crate::ai::protocol::AgentWireMessage;
use crate::ai::provider::{AgentRequest, AiProvider, ChatMessage};
use crate::ai::strict_json::{StrictJsonError, parse_strict_json};
use crate::domain::action::{ActionResult, ActionStatus, RequestKind};
use crate::domain::combat_resolver::{
    CombatRules, ExchangeContext, resolve_exchange, seed_for_save,
};
use crate::domain::cultivation_resolver::{
    CultivationRules, resolve_breakthrough, resolve_practice,
};
use crate::domain::errors::DomainError;
use crate::domain::ids::DecisionSlotId;
use crate::domain::ids::{EntityId, PlanNodeId, TurnId};
use crate::domain::item::ItemCatalog;
use crate::domain::item::ShopOffer;
use crate::domain::item_resolver::{ResolveContext, resolve_buy, resolve_sell, resolve_use_item};
use crate::domain::level_curve;
use crate::domain::movement_resolver::resolve_move;
use crate::domain::narrative_effect_resolver::{
    NARRATIVE_TURN_ELAPSED_MS, NarrativeAuthority, NarrativeStatChange, VitalSnapshot, VitalStats,
    resolve_narrative_effects,
};
use crate::domain::outcome::{
    CanonicalPatch, CanonicalReceipt, EffectAtom, EffectCause, NarrativeBlockKind, ResolvedEffect,
};
use crate::domain::plan_approval_gate::{
    ApprovalCommand, ApprovalIdentity, ApprovalOutcome, PlanApprovalGate,
};
use crate::domain::quest::{QuestCatalog, QuestContext, QuestState, resolve_quest_action};
use crate::domain::realm_table;
use crate::domain::relationship::{RelationshipContext, RelationshipRules, resolve_interaction};
use crate::domain::simulation_request::{
    SimulationRequestError, prepare_simulation_gate_with_references, required_reserve,
    reserve_affordable,
};
use crate::domain::timeline_scheduler::{TimelineEvent, resolve_timeline};
use crate::engine::commands::deterministic_input_fingerprint;
use crate::engine::context_builder::{
    ContextBuilder, TokenBudgetCalculator, build_history_summary,
};
use crate::engine::coordinator::{TurnBackendOutcome, TurnExecutionContext};
use crate::engine::events::{PlanApprovalRequestView, TurnPhase, UiEvent, UserFacingError};
use crate::engine::final_verifier::{FinalVerifier, VerificationResult};
use crate::engine::idempotency::{IdempotencyError, IdempotencyStatus, evaluate_idempotency};
use crate::engine::intent_router::{RoutedIntent, RoutingTables, route_player_intent};
use crate::engine::view_models::{NarrativeBlockView, TurnView};
use crate::policy::input::{ValidatedPlayerInput, validate_and_normalize_input};
use crate::policy::output::{ContentPolicy, validate_output_policy};
use crate::storage::context_files::ContextFileStore;
use crate::storage::migrations::chrono_now_iso;
use crate::storage::recovery::{
    AttemptStatus, NormalizationStep, begin_attempt, finish_attempt, record_exchange,
};
use crate::storage::snapshot_reader::read_world_snapshot;
use crate::storage::turn_commit::{
    TranscriptSegment, TurnTranscriptInput, commit_turn_transaction_with_timeline,
};

/// Số vòng tối đa của agent loop (bảng 5 vòng ở quy tắc lõi: 1 khám phá, 2–4 trao đổi,
/// 5 chốt; 6 là dư một vòng hồi phục lỗi parse). Lấy thẳng từ `policy::limits` để cổng
/// ngân sách và vòng lặp không bao giờ nói hai con số khác nhau.
const MAX_ROUNDS: usize = crate::policy::limits::MAX_LOOP_ROUNDS;
/// Số vòng cuối được nhắc cứng phải chốt lượt (F27, NHAT-KY 170).
const FINAL_NOTICE_ROUNDS: usize = crate::policy::limits::FINAL_NOTICE_ROUNDS;

pub type ProgressEmitter = Arc<dyn Fn(TurnPhase, Option<String>, String) + Send + Sync>;

pub struct TurnRunner;

/// Thẩm quyền Rust cho lượt này: kết quả tất định (nếu có) hoặc yêu cầu AI mô phỏng.
enum RustAuthority {
    Resolved {
        receipt: CanonicalReceipt,
        patch: CanonicalPatch,
    },
    NeedsSimulation {
        reason: String,
    },
}

/// Tên `request_kind` ghi xuống DB (khớp `serde(rename_all = "snake_case")`).
fn request_kind_str(kind: RequestKind) -> &'static str {
    match kind {
        RequestKind::Gameplay => "gameplay",
        RequestKind::Hypothetical => "hypothetical",
        RequestKind::OutOfStory => "out_of_story",
    }
}

impl TurnRunner {
    /// Chạy một lượt và **luôn** đóng attempt journal trước khi trả về.
    ///
    /// Thân lượt nằm trong một `async` block để mọi `return` sớm vẫn đi qua đúng một
    /// điểm hậu xử lý: ghi `finish_attempt` với trạng thái cuối (`committed` /
    /// `cancelled` / `failed`). Trường hợp app bị đóng giữa lượt không đi qua đây —
    /// `mark_interrupted_attempts` xử lý ở lần mở save kế tiếp.
    pub async fn execute_turn(
        conn: &mut Connection,
        ai_provider: Arc<dyn AiProvider>,
        ctx: TurnExecutionContext,
        staging_dir: &Path,
        progress: ProgressEmitter,
        cancel: CancellationToken,
        allow_narrow_normalizer: bool,
    ) -> TurnBackendOutcome {
        let mut attempt_id: Option<String> = None;

        let outcome = async {
        // [1] Policy validation.
        progress(
            TurnPhase::Preparing,
            None,
            "Đang kiểm tra dữ liệu nhập liệu".to_string(),
        );
        let validated = match validate_and_normalize_input(
            &ctx.text_original,
            &ctx.segments,
            Some(ctx.request_kind),
        ) {
            Ok(v) => v,
            Err(e) => {
                return TurnBackendOutcome::Failed {
                    error: UserFacingError::engine(format!("Lỗi kiểm tra nhập liệu: {}", e)),
                    recoverable_input: ctx.text_original,
                };
            }
        };
        let request_kind = validated.request_kind;

        // [1b] Làm rõ trước khi đoán (`.plan/21`: "mơ hồ thật-vs-giả định → hỏi lại,
        // không đoán"). Chỉ chặn khi input thật sự thiếu chủ thể/hành động; một câu đã
        // rõ scope thì không bao giờ bị hỏi lại.
        if let Some(detail) = validated.clarification_need.details() {
            return TurnBackendOutcome::Failed {
                error: UserFacingError::engine(format!(
                    "Cần làm rõ trước khi chạy lượt: {detail}. \
                     Bạn muốn thực hiện việc này thật, hay chỉ muốn mô phỏng thử?"
                )),
                recoverable_input: ctx.text_original,
            };
        }

        // [2] Idempotency — tra `(save_id, request_id)` trước khi kiểm revision.
        progress(
            TurnPhase::Preparing,
            None,
            "Đang kiểm tra idempotency".to_string(),
        );
        let fingerprint = deterministic_input_fingerprint(
            &ctx.save_id,
            &ctx.request_id,
            request_kind,
            ctx.expected_base_revision,
            &validated.text_original,
            &validated.segments,
        );

        match evaluate_idempotency(
            conn,
            &ctx.save_id,
            &ctx.request_id,
            &fingerprint,
            ctx.expected_base_revision,
        ) {
            Ok(IdempotencyStatus::Committed(rev)) => {
                return replay_committed_turn(conn, &ctx, rev);
            }
            Ok(IdempotencyStatus::Conflict(reason)) => {
                return TurnBackendOutcome::Failed {
                    error: UserFacingError::engine(reason.to_string()),
                    recoverable_input: ctx.text_original,
                };
            }
            Ok(IdempotencyStatus::InFlight) => {
                return TurnBackendOutcome::Failed {
                    error: UserFacingError::engine("Lượt chơi đang được xử lý".to_string()),
                    recoverable_input: ctx.text_original,
                };
            }
            Ok(IdempotencyStatus::Retryable) | Ok(IdempotencyStatus::NewRequest) => {}
            Err(IdempotencyError::SaveMismatch(_)) => {
                return TurnBackendOutcome::Failed {
                    error: UserFacingError::engine(
                        "request_id đã được dùng ở save khác".to_string(),
                    ),
                    recoverable_input: ctx.text_original,
                };
            }
            Err(e) => {
                return TurnBackendOutcome::Failed {
                    error: UserFacingError::storage(format!("Lỗi kiểm tra idempotency: {}", e)),
                    recoverable_input: ctx.text_original,
                };
            }
        }

        // [2b] Mở attempt journal — từ đây lượt này có dấu vết trong DB kể cả khi
        // app bị đóng giữa chừng (lần mở sau sẽ thấy `interrupted`).
        let next_turn_id: u64 = conn
            .query_row("SELECT turn_counter FROM save_meta LIMIT 1;", [], |r| {
                r.get::<_, i64>(0)
            })
            .map(|c| (c + 1).max(1) as u64)
            .unwrap_or(1);
        match begin_attempt(
            conn,
            &ctx.save_id,
            &ctx.request_id,
            request_kind_str(request_kind),
            next_turn_id,
            &fingerprint,
            ctx.expected_base_revision.as_u64(),
            &chrono_now_iso(),
        ) {
            Ok(id) => attempt_id = Some(id),
            Err(e) => {
                return TurnBackendOutcome::Failed {
                    error: UserFacingError::storage(format!(
                        "Không thể mở attempt journal: {}",
                        e
                    )),
                    recoverable_input: ctx.text_original,
                };
            }
        }

        // [3] Snapshot tại revision nền.
        progress(
            TurnPhase::Preparing,
            None,
            "Đang nạp snapshot thế giới".to_string(),
        );
        let snapshot = match read_world_snapshot(conn, ctx.expected_base_revision) {
            Ok(s) => s,
            Err(e) => {
                return TurnBackendOutcome::Failed {
                    error: UserFacingError::storage(format!(
                        "Không thể đọc snapshot tại revision {}: {}",
                        ctx.expected_base_revision, e
                    )),
                    recoverable_input: ctx.text_original,
                };
            }
        };
        if snapshot
            .get_character(&snapshot.player_character_id)
            .is_none()
        {
            return TurnBackendOutcome::Failed {
                error: UserFacingError::engine(
                    "Không tìm thấy nhân vật người chơi trong thế giới".to_string(),
                ),
                recoverable_input: ctx.text_original,
            };
        }

        // [4] Intent router + resolver (thẩm quyền Rust).
        let item_names = load_item_names(conn);
        let owned_items: Vec<crate::domain::ids::ItemDefId> =
            snapshot.inventory.keys().cloned().collect();
        let mut offers_here: Vec<ShopOffer> = Vec::new();
        let (buy_offers_here, sell_offers_here) =
            match load_offers(conn, snapshot.requested_revision) {
                Ok(offers) => {
                    let player_loc = snapshot
                        .get_character(&snapshot.player_character_id)
                        .map(|p| p.location_id.clone());
                    let mut buy = Vec::new();
                    let mut sell = Vec::new();
                    // Giữ lại offer đầy đủ (không chỉ `(offer_id, item_def_id)`) để prompt có
                    // khối "Túi đồ / Cửa hàng" bằng tên thật và đúng giá (F3).
                    for offer in offers {
                        if Some(&offer.location_id) != player_loc.as_ref() {
                            continue;
                        }
                        if offer.is_sell_to_player {
                            buy.push((offer.offer_id.clone(), offer.item_def_id.clone()));
                        } else {
                            sell.push((offer.offer_id.clone(), offer.item_def_id.clone()));
                        }
                        offers_here.push(offer);
                    }
                    (buy, sell)
                }
                Err(_) => (Vec::new(), Vec::new()),
            };
        // Quest khả dụng: định nghĩa tĩnh + tiến trình tại revision nền của snapshot.
        // Lore mẫu trỏ `npc_002`/`loc_sect_gate`; bản lưu người chơi tạo có thể dùng ID
        // khác nên phải gắn lại vào thế giới thật trước khi resolve.
        let quest_catalog =
            crate::domain::quest::QuestCatalog::tu_tien_default().bind_to_world(&snapshot);
        let quests_here: Vec<(String, String, QuestState)> = quest_catalog
            .definitions
            .values()
            .map(|d| {
                let state = snapshot
                    .quest_progress(&d.quest_id)
                    .map_or(QuestState::NotStarted, |p| p.state);
                (d.quest_id.clone(), d.title.clone(), state)
            })
            .collect();
        let tables = RoutingTables {
            item_names: &item_names,
            items_in_inventory: &owned_items,
            buy_offers_here: &buy_offers_here,
            sell_offers_here: &sell_offers_here,
            quests_here: &quests_here,
        };
        let routed = route_player_intent(
            &snapshot,
            &tables,
            &validated.segments,
            &validated.text_original,
        );
        let authority = match resolve_authority(conn, &snapshot, &routed, &ctx, &quest_catalog) {
            Ok(a) => a,
            Err(msg) => {
                return TurnBackendOutcome::Failed {
                    error: UserFacingError::engine(msg),
                    recoverable_input: ctx.text_original,
                };
            }
        };

        // Need-simulation: AI phải thừa nhận chứ không bịa kết quả (M1).
        let simulation_reason = match &authority {
            RustAuthority::NeedsSimulation { reason } => Some(reason.clone()),
            RustAuthority::Resolved { .. } => None,
        };

        // Mốc thời gian mà `proposed_outcomes.elapsed_game_ms` **bắt buộc** phải bằng
        // trong lượt này. Rust chốt con số, model chỉ chép lại — nhưng mẫu schema từng
        // ghi cứng `60000` và model chép đúng con số đó kể cả khi lượt này 0 ms, nên lượt
        // kể chuyện nào cũng bị `FinalVerifier` từ chối ("elapsed_game_ms lệch: đề xuất
        // 600000, thẩm quyền 0") rồi chết hết 6 vòng sửa (NHAT-KY 147).
        // Kế hoạch đã duyệt ghi đè con số này bằng tổng thời gian Rust vừa mô phỏng.
        //
        // Lượt kể chuyện cũng trôi thời gian: 15 phút. Trước đây nó trả 0 ms nên đồng hồ
        // truyện đứng yên vĩnh viễn ở lượt đầu, và người chơi không có mốc "Ngày N lúc Hh".
        let mut authority_elapsed_ms: u64 = match &authority {
            RustAuthority::Resolved { receipt, .. } => receipt.elapsed_game_ms,
            RustAuthority::NeedsSimulation { .. } => {
                NARRATIVE_TURN_ELAPSED_MS
            }
        };

        // [5] Materialize context files.
        let context_store = match ContextFileStore::new(staging_dir, &ctx.request_id) {
            Ok(cs) => cs,
            Err(e) => {
                return TurnBackendOutcome::Failed {
                    error: UserFacingError::storage(format!(
                        "Không thể tạo context file store: {}",
                        e
                    )),
                    recoverable_input: ctx.text_original,
                };
            }
        };
        if let Err(e) = context_store.materialize_snapshot_documents(&snapshot) {
            return TurnBackendOutcome::Failed {
                error: UserFacingError::storage(format!(
                    "Không thể materialize context files: {}",
                    e
                )),
                recoverable_input: ctx.text_original,
            };
        }

        // [6] Context khởi tạo cho model.
        // Summary hành trình dài có nguồn: dựng lại từ dữ liệu bất biến theo
        // revision. Lỗi khi dựng summary không được làm hỏng lượt — chỉ bỏ qua.
        let history_summary = match build_history_summary(conn, snapshot.revision) {
            Ok(summary) => summary,
            Err(e) => {
                tracing::warn!(error = %e, "Không dựng được summary hành trình, bỏ qua");
                None
            }
        };
        // Kỹ năng đã học: đọc từ bảng năng lực tại revision hiện tại để model biết nhân
        // vật biết pháp môn nào. Lỗi đọc không được làm hỏng lượt.
        let player_skills = match crate::storage::snapshot_reader::read_ability_loadout(
            conn,
            snapshot.revision,
            &snapshot.player_character_id,
        ) {
            Ok(rows) => rows
                .into_iter()
                .filter(|r| r.state == "learned" || r.state == "sealed")
                .map(|r| r.name)
                .collect(),
            Err(e) => {
                tracing::warn!(error = %e, "Không đọc được danh sách kỹ năng, bỏ qua");
                Vec::new()
            }
        };
        let initial_context =
            match ContextBuilder::new(&snapshot, &ctx.request_id, snapshot.revision)
                .with_input(&validated)
                .with_history_summary(history_summary)
                .with_skills(player_skills)
                .with_elapsed_hint(authority_elapsed_ms)
                // Dải thời gian cho prompt **khởi tạo**. Ở thời điểm dựng ngữ cảnh, kế
                // hoạch chưa được duyệt nên chưa biết dải hẹp của nó; lượt nào không có
                // resolver tất định thì dùng dải tường thuật chung. Nhánh
                // `AgentWireMessage::FinalResult` tính lại chính xác hơn (kế hoạch đã
                // duyệt ⇒ dải của kế hoạch) và luôn thắng vì nó ghi đè con số cuối cùng.
                .with_elapsed_band((!matches!(authority, RustAuthority::Resolved { .. }))
                    .then_some(crate::domain::turn_elapsed_band::NARRATIVE_BAND))
                .with_knowledge_hits(retrieve_knowledge_hits(conn, &snapshot, &validated))
                .with_catalog_and_offers(
                    load_catalog(conn).unwrap_or_else(|e| {
                        tracing::warn!(error = %e, "Không đọc được danh mục vật phẩm, bỏ qua");
                        ItemCatalog::default()
                    }),
                    offers_here,
                )
                .build(conn)
            {
                Ok(c) => c,
                Err(e) => {
                    return TurnBackendOutcome::Failed {
                        error: UserFacingError::engine(format!("Lỗi khởi tạo ngữ cảnh: {}", e)),
                        recoverable_input: ctx.text_original,
                    };
                }
            };
        let mut messages = initial_context.messages;
        // Mô tả thẩm quyền đã resolve (Rust chốt loại thao tác; model chỉ diễn đạt).
        let authority_hint = match &authority {
            RustAuthority::Resolved { receipt, .. } => describe_authority(&receipt.effects),
            RustAuthority::NeedsSimulation { .. } => String::new(),
        };
        let suggested_intent = routed.suggested_plan_intent();

        let mut loop_ctrl = LoopController::new(simulation_reason.is_some());
        // Trần output lấy từ **hồ sơ provider thật** thay vì số viết tay: cổng ngân sách
        // và lời gọi model phải cùng một con số, nếu không cổng chặn đúng lúc model sắp
        // kể đủ chương (hoặc cho qua một call thực tế đã vượt trần).
        let output_cap_tokens = ai_provider.capabilities().max_output_tokens;
        loop_ctrl.budget_mut().set_output_cap(output_cap_tokens);
        // Receipt tất định đã có sẵn ⇒ không còn nợ call mô phỏng nào.
        if matches!(authority, RustAuthority::Resolved { .. }) {
            loop_ctrl.mark_receipt_ready();
        }
        // Sau khi có `loop_ctrl` mới biết `loop_flag` thật của lượt này, nên chỉ dẫn
        // (kèm mẫu JSON điền sẵn `request_id`/`loop_flag`) phải đứng sau bước này.
        if let Some(reason) = &simulation_reason {
            messages.push(need_simulation_instruction(
                reason,
                ctx.request_id.as_str(),
                &loop_ctrl.current_loop_flag(),
            ));
        }
        // Revision mà lượt này đọc thế giới — truy vấn phụ ghi kèm để trace đúng gốc.
        let source_revision = snapshot.revision;
        // Thẩm quyền đã tất định sẵn (router tự resolve) — dùng để quyết định có cần
        // lượt duyệt lại toàn cảnh cuối hay không: lượt **kể chuyện thuần** (không thao
        // tác tất định, không có receipt người chơi duyệt) thì không duyệt lại.
        let deterministic_authority = matches!(authority, RustAuthority::Resolved { .. });
        // Thẩm quyền đã được người chơi duyệt ở cổng `need_simulation` (T75). Khi có,
        // `final_result` phải kiểm chứng với receipt này thay vì `authority` tất định.
        let mut approved_authority: Option<(CanonicalReceipt, CanonicalPatch)> = None;
        // Dải thời gian của kế hoạch vừa dựng (hợp dải mọi node). `sim_gate` sống trong
        // nhánh `NeedSimulation` nên phải hoist ra đây mới dùng được lúc đọc
        // `final_result`. `None` = kế hoạch không mô phỏng được phút nào.
        let mut approved_band: Option<crate::domain::turn_elapsed_band::ElapsedBand> = None;
        // Kế hoạch đã duyệt có sinh hiệu lực nhưng **không** mô phỏng được phút nào
        // (`total_elapsed_ms == 0`). Khi đó mốc thời gian của receipt là số bịa
        // (`NARRATIVE_TURN_ELAPSED_MS`), nên quyền đề xuất vẫn thuộc model.
        let mut approved_plan_froze_clock = false;
        // Lịch sự kiện của lượt, đã sắp thứ tự pha và khử trùng. Trước bản này vector
        // dựng ra chỉ để log số lượng rồi bị bỏ, nên bảng `timeline_events` không bao giờ
        // có dòng do đường chạy thật sinh (F14). Nay mang thẳng tới `commit_turn`.
        let mut turn_timeline_events: Vec<TimelineEvent> = Vec::new();
        // Dải thời gian dùng cho mọi thông điệp sửa `final_result` của lượt này. Khởi tạo
        // bằng dải của prompt khởi tạo; nhánh `FinalResult` siết lại theo kế hoạch đã
        // duyệt khi biết dải hẹp hơn. Nhắc model "chép đúng một con số" trong khi Rust
        // đang chờ nó **chọn** một số khác là tự tạo vòng sửa chết (NHAT-KY 181).
        let mut turn_band: Option<crate::domain::turn_elapsed_band::ElapsedBand> =
            (!matches!(authority, RustAuthority::Resolved { .. }))
                .then_some(crate::domain::turn_elapsed_band::NARRATIVE_BAND);

        // [7] Agent loop.
        while loop_ctrl.current_round() <= MAX_ROUNDS {
            if cancel.is_cancelled() {
                return TurnBackendOutcome::Cancelled;
            }
            let loop_flag = loop_ctrl.current_loop_flag();
            // Nhắc cờ ở vòng 1 và ở vòng sửa lỗi: câu nhắc của vòng 1 nằm lại trong lịch sử
            // và sai cho cờ hiện tại ở vòng sau (model từng echo cờ cũ và mất lượt — NHAT-KY 112).
            if loop_ctrl.current_round() == 1 || loop_ctrl.mode() == LoopMode::Repair {
                let mut hint = format!(
                    "[HỆ THỐNG] loop_flag của lượt này là \"{loop_flag}\" (không đổi trong lượt này, \
                     kể cả khi được yêu cầu gửi lại)."
                );
                if loop_ctrl.current_round() != 1 {
                    hint.push_str(&format!(
                        " Câu nhắc `loop_flag` ở các tin nhắn trước (\"loop_{}\") là lịch sử, \
                         KHÔNG còn hiệu lực.",
                        loop_ctrl.current_round() - 1
                    ));
                }
                if let Some(intent) = &suggested_intent {
                    hint.push_str(&format!(
                        " Rust đã resolve thao tác tất định của lượt này; mọi plan node hành động phải dùng đúng intent sau (copy nguyên văn): {intent}"
                    ));
                }
                hint.push_str(&authority_hint);
                if request_kind != RequestKind::Gameplay {
                    hint.push_str(&format!(
                        " ĐÂY LÀ TRUY VẤN PHỤ ({}): người chơi chỉ muốn hỏi/mô phỏng, \
                         KHÔNG thực hiện hành động. `final_result` bắt buộc có \
                         `action_result.status` = \"informational\", `elapsed_game_ms` = 0, \
                         và `plan.nodes`, `proposed_outcomes.nodes`, `state_updates`, \
                         `entities`, `scene_updates`, `memory_updates` đều rỗng. Chỉ trả \
                         block giải thích/giả định; không bịa bí mật nhân vật chưa biết.",
                        request_kind_str(request_kind)
                    ));
                } else if simulation_reason.is_some() && loop_ctrl.current_round() == 1 {
                    // NHAT-KY 141: lượt kể chuyện thuần. Router không thấy thao tác tất
                    // định nào trong câu người chơi ("xin chào", "ta nhìn quanh"…). Model
                    // phải biết rằng nó có quyền commit ngay thay vì huỷ lượt — nhưng CHỈ
                    // khi lượt không đổi trạng thái thế giới. Nếu có hệ quả cơ học thật
                    // (mất máu, mất vật phẩm, đổi vị trí, chết) thì vẫn phải `need_simulation`
                    // để Rust mô phỏng.
                    hint.push_str(&format!(
                        " LƯU Ý VỀ LƯỢT NÀY: câu của người chơi không khớp thao tác tất định \
                         nào mà Rust xử lý được. Bạn có HAI lựa chọn.\n\
                         (a) Nếu lượt chỉ để kể/kể tiếp/hỏi đáp và KHÔNG đổi trạng thái thế \
                         giới: trả `final_result` với `action_result.status` = \
                         \"informational\", `state_updates` = [], `plan.nodes` = [], \
                         `proposed_outcomes.nodes` = [], `entities` = [], \
                         `scene_updates` = {{}}, `memory_updates` = {{}} rỗng. Về mốc thời \
                         gian: chọn `elapsed_game_ms` trong dải {} theo độ dài lời kể (Rust \
                         sẽ kẹp biên); không chắc thì để {} — đừng bịa số ngoài dải.\n\
                         (b) Nếu lượt có hệ quả cơ học thật (bị thương, mất/được vật phẩm, \
                         tiền, đổi vị trí, ai đó chết, thời gian trôi): trả `need_simulation` \
                         với kế hoạch để Rust mô phỏng — không được tự bịa hiệu ứng.\n\
                         Đừng từ chối lượt và đừng đòi người chơi viết lại.",
                        crate::domain::turn_elapsed_band::NARRATIVE_BAND.describe_vi(),
                        crate::domain::narrative_effect_resolver::NARRATIVE_TURN_ELAPSED_MS,
                    ));
                }
                // NHAT-KY 115: lệnh `need_simulation` chỉ đúng ở vòng 1. Từ vòng 2 trở đi
                // nó nằm lại trong history kèm mẫu `loop_1` + chữ "PHẢI", kéo model về cờ
                // cũ và gợi gửi lặp `need_simulation` dù không còn gì để mô phỏng.
                if simulation_reason.is_some() && loop_ctrl.current_round() > 1 {
                    hint.push_str(
                        " Chỉ dẫn `need_simulation` ở tin nhắn đầu tiên chỉ đúng cho vòng 1 và \
                         là lịch sử. Kế hoạch đã được duyệt — KHÔNG gửi lại `need_simulation`. \
                         Ở vòng hiện tại chỉ được trả `final_result`.",
                    );
                }
                messages.push(ChatMessage::user(hint));
            }

            // F27 (NHAT-KY 170): trước đây model không hề biết mình đang ở vòng cuối nên
            // cứ xin thêm tệp / gửi JSON hỏng cho tới khi bị cắt, rồi người chơi nhận
            // "Maximum loop rounds (6) exceeded" mà không có truyện nào. Hai vòng cuối
            // phải nói thẳng: chốt ngay, không xin thêm tệp.
            let rounds_left = MAX_ROUNDS.saturating_sub(loop_ctrl.current_round());
            if rounds_left < FINAL_NOTICE_ROUNDS {
                messages.push(ChatMessage::user(format!(
                    "[HỆ THỐNG] Chỉ còn {} vòng gọi model trong lượt này (vòng {} / {}). \
                     Vòng này BẮT BUỘC chốt lượt: trả `final_result` nếu việc kể chuyện là đủ, \
                     hoặc `need_simulation` nếu có hệ quả cơ học thật. KHÔNG xin thêm tệp, \
                     KHÔNG giải thích ngoài JSON. Hết vòng lặp mà chưa có kết quả thì lượt mất \
                     trắng và người chơi không nhận được truyện nào.",
                    rounds_left + 1,
                    loop_ctrl.current_round(),
                    MAX_ROUNDS
                )));
            }

            // Preflight budget: không bao giờ dispatch một call vượt trần token của lượt.
            let input_estimate = estimate_messages_tokens(&messages);
            let budget_check = match loop_ctrl.mode() {
                LoopMode::CollectContext => loop_ctrl.check_collect_budget(input_estimate),
                LoopMode::Finalize | LoopMode::Repair => {
                    loop_ctrl.check_final_budget(input_estimate)
                }
            };
            if let Err(budget_err) = budget_check {
                return TurnBackendOutcome::Failed {
                    error: UserFacingError::engine(format!(
                        "API_LUOT_CHOI [TOKEN_BUDGET_EXCEEDED]: {budget_err}. \
                         Chưa có thay đổi nào được commit."
                    )),
                    recoverable_input: ctx.text_original,
                };
            }
            loop_ctrl
                .budget_mut()
                .set_next_input_estimate(input_estimate);

            progress(
                TurnPhase::CallingProvider,
                Some(loop_flag.clone()),
                format!("Đang gọi AI Model (vòng {})", loop_ctrl.current_round()),
            );

            let raw_resp = match ai_provider
                .generate(
                    AgentRequest {
                        messages: messages.clone(),
                        temperature: Some(0.7),
                        max_tokens: Some(output_cap_tokens),
                        model: None,
                        response_format: None,
                    },
                    None,
                    cancel.clone(),
                )
                .await
            {
                Ok(r) => r,
                Err(AiAdapterError::Cancelled) => return TurnBackendOutcome::Cancelled,
                Err(e) => {
                    return TurnBackendOutcome::Failed {
                        // Dùng mô tả đã lọc: body lỗi của provider có thể chứa khoá API.
                        error: UserFacingError::network(format!(
                            "Lỗi kết nối AI: {}",
                            e.user_facing_reason()
                        )),
                        recoverable_input: ctx.text_original,
                    };
                }
            };

            // Ghi nhận token đã tiêu cho lượt gọi vừa rồi (usage thật, fallback ước lượng).
            let spent = raw_resp.total_tokens.unwrap_or_else(|| {
                input_estimate.saturating_add(TokenBudgetCalculator::estimate_tokens_vietnamese(
                    &raw_resp.content,
                ))
            });
            loop_ctrl.budget_mut().record_spend(spent);

            // Strict JSON là cửa duy nhất; normalizer chỉ khi opt-in.
            // `normalized_body`/`steps` được giữ lại để ghi vào attempt journal.
            // Lỗi được giữ dạng `(mô tả, gợi ý sửa)` để phản hồi sửa chỉ đúng chỗ sai
            // (NHAT-KY 116: model lặp lại `Duplicate object key 'type'` suốt 6 vòng vì
            // phản hồi chỉ nói chung chung "không phải JSON đúng schema").
            let mut normalized_body: Option<String> = None;
            let mut norm_steps: Vec<NormalizationStep> = Vec::new();
            let parse_err: Result<AgentWireMessage, ParseDefect> =
                match parse_strict_json(&raw_resp.content) {
                    Ok(msg) => Ok(msg),
                    Err(e) if allow_narrow_normalizer => {
                        let attempt = normalize_narrow_json(&raw_resp.content);
                        match attempt {
                            Ok(norm) => {
                                norm_steps.push(NormalizationStep::new(
                                    "JN01_JN02_NARROW",
                                    0,
                                    &raw_resp.content,
                                ));
                                match parse_strict_json(&norm) {
                                    Ok(msg) => {
                                        normalized_body = Some(norm);
                                        Ok(msg)
                                    }
                                    Err(e2) => Err(ParseDefect::new(
                                        format!("{} (sau normalizer: {})", e, e2),
                                        &e2,
                                    )),
                                }
                            }
                            Err(ne) => {
                                Err(ParseDefect::new(format!("{} (sau normalizer: {})", e, ne), &e))
                            }
                        }
                    }
                    Err(e) => Err(ParseDefect::new(e.to_string(), &e)),
                };

            // Ghi exchange vào journal: raw body + normalized + hash + bước chuẩn hoá.
            // Không bao giờ ghi API key (payload chỉ chứa messages + tham số model).
            if let Some(aid) = attempt_id.as_deref() {
                // Cùng một `AgentRequest` với lời gọi thật: journal phải ghi đúng trần
                // đã xin, nếu không không thể chứng minh vì sao lượt bị cắt.
                let request_payload = serde_json::to_string(&AgentRequest {
                    messages: messages.clone(),
                    temperature: Some(0.7),
                    max_tokens: Some(output_cap_tokens),
                    model: None,
                    response_format: None,
                })
                .unwrap_or_default();
                let _ = record_exchange(
                    conn,
                    aid,
                    loop_ctrl.current_round() as u32,
                    &request_payload,
                    &raw_resp.content,
                    normalized_body.as_deref(),
                    &norm_steps,
                    raw_resp.total_tokens,
                    &chrono_now_iso(),
                );
            }

            let wire_msg: AgentWireMessage = match parse_err {
                Ok(msg) => {
                    loop_ctrl.exit_repair();
                    msg
                }
                Err(defect) => {
                    let ParseDefect {
                        describe: msg,
                        hint,
                        signature,
                    } = defect;
                    // Sai JSON là lỗi mô hình — cho thêm vòng với phản hồi sửa, có giới hạn.
                    if loop_ctrl.current_round() >= MAX_ROUNDS {
                        return TurnBackendOutcome::Failed {
                            error: UserFacingError::engine(format!("Lỗi JSON: {}", msg)),
                            recoverable_input: ctx.text_original,
                        };
                    }
                    // Lặp **cùng một** lỗi thì dừng cứng: mỗi vòng sửa còn cộng dồn cả
                    // phản hồi cũ vào request, nên một lỗi lặp đốt ngân sách theo cấp số
                    // nhân (đo thật: 26 149 → 77 285 ký tự, 103 397 token — NHAT-KY 136).
                    if !loop_ctrl.record_repair_defect(&signature) {
                        return TurnBackendOutcome::Failed {
                            error: UserFacingError::engine(format!(
                                "Mô hình lặp lại cùng một lỗi JSON {} lần liên tiếp ({}), \
                                 đã dừng theo giới hạn sửa lỗi để không đốt thêm ngân sách \
                                 token. Lỗi cuối: {}. Chưa có thay đổi nào được commit.",
                                loop_ctrl.repair_defect_hits(&signature),
                                signature,
                                msg
                            )),
                            recoverable_input: ctx.text_original,
                        };
                    }
                    loop_ctrl.enter_repair();
                    messages.push(ChatMessage::assistant(raw_resp.content));
                    // Kèm mẫu `final_result` đầy đủ: chỉ nêu tên một trường thiếu thì
                    // model sửa dần từng trường và hết 6 vòng (NHAT-KY 109).
                    messages.push(final_result_repair_message(
                        &format!("Phản hồi không phải JSON đúng schema: {msg}. {hint}"),
                        ctx.request_id.as_str(),
                        &loop_flag,
                        snapshot.revision.as_u64(),
                        authority_elapsed_ms,
                        turn_band,
                    ));
                    if let Err(e) = loop_ctrl.advance_round() {
                        return loop_failure(e.to_string(), &ctx);
                    }
                    continue;
                }
            };

            // Echo-check request_id — model không được trả lời cho request khác.
            if let Some(echoed) = wire_request_id(&wire_msg)
                && echoed != ctx.request_id.as_str()
            {
                if loop_ctrl.current_round() >= MAX_ROUNDS {
                    return TurnBackendOutcome::Failed {
                        error: UserFacingError::engine(format!(
                            "request_id trong phản hồi ('{}') không khớp yêu cầu '{}'",
                            echoed,
                            ctx.request_id.as_str()
                        )),
                        recoverable_input: ctx.text_original,
                    };
                }
                messages.push(ChatMessage::assistant(raw_resp.content));
                messages.push(ChatMessage::user(format!(
                    "request_id trong phản hồi phải là '{}'. Hãy gửi lại.",
                    ctx.request_id.as_str()
                )));
                if let Err(e) = loop_ctrl.advance_round() {
                    return loop_failure(e.to_string(), &ctx);
                }
                continue;
            }

            // Echo-check loop_flag (`.plan/22 §11.3`): cờ cũ/tương lai/khác lượt không được
            // đọc tệp hay commit. Kiểm tra **trước** khi thực thi request file/final.
            // `request_id` đã khớp ngay trên ⇒ cờ chỉ cần thuộc đúng lượt này; model từng
            // bị buộc nhảy `loop_3 → loop_4 → loop_5` rồi mất lượt (NHAT-KY 112).
            let echoed_flag = wire_loop_flag(&wire_msg);
            let same_turn_flag =
                echoed_flag != loop_flag && earlier_flag_of_this_turn(echoed_flag, &loop_flag);
            if echoed_flag != loop_flag && !same_turn_flag {
                let detail = loop_flag_mismatch_reason(echoed_flag, &loop_flag);
                // Cờ sai chỉ là lỗi echo: gửi lại **trong cùng vòng**, để cờ đích không trôi.
                // Vẫn bị giới hạn bằng lần gọi thật (mỗi lần trừ ngân sách token).
                // Đếm riêng theo từng cờ đích: script test thật gửi hai cờ rác khác nhau
                // ở cùng vòng vẫn phải được thử lại đủ số lần.
                if !loop_ctrl.record_echo_retry(&loop_flag) {
                    return TurnBackendOutcome::Failed {
                        error: UserFacingError::engine(format!(
                            "loop_flag trong phản hồi ('{echoed_flag}') không khớp vòng hiện tại \
                             '{loop_flag}': {detail}"
                        )),
                        recoverable_input: ctx.text_original,
                    };
                }
                messages.push(ChatMessage::assistant(raw_resp.content));
                messages.push(ChatMessage::user(format!(
                    "loop_flag trong phản hồi không hợp lệ — phải là '{loop_flag}' (bạn gửi \
                     '{echoed_flag}'): \
                     {detail}. Lượt này BẮT BUỘC giữ nguyên `loop_flag` = '{loop_flag}' kể cả khi \
                     được yêu cầu gửi lại lần nữa. Control-plane đã bỏ phản hồi vừa rồi: hãy gửi \
                     lại nguyên phản hồi đó (đầy đủ `final_result`), chỉ sửa mỗi `loop_flag`."
                )));
                continue;
            }

            match wire_msg {
                AgentWireMessage::NeedFiles { files, .. } => {
                    let file_ids: Vec<String> =
                        files.iter().map(|f| f.file_id().to_string()).collect();
                    match loop_ctrl.on_need_files(&file_ids) {
                        LoopDirective::Fail(loop_err) => {
                            return loop_failure(loop_err.to_string(), &ctx);
                        }
                        LoopDirective::Finalize => {
                            messages.push(ChatMessage::user(
                                "Không còn tệp mới. Hãy xuất final_result ngay lập tức.",
                            ));
                        }
                        LoopDirective::Continue => {
                            progress(
                                TurnPhase::ReadingFiles,
                                Some(loop_flag),
                                format!("Đang đọc {} tệp ngữ cảnh", files.len()),
                            );
                            let mut results_content = String::new();
                            for f in &files {
                                match context_store.read_file(f.file_id(), f.cursor()) {
                                    Ok(res) => results_content.push_str(&format!(
                                        "--- FILE: {} (sha256: {}) ---\n{}\n\n",
                                        res.file_id, res.sha256, res.content
                                    )),
                                    Err(e) => results_content.push_str(&format!(
                                        "--- FILE: {} (ERROR: {}) ---\n\n",
                                        f.file_id(),
                                        e
                                    )),
                                }
                            }
                            messages.push(ChatMessage::assistant(raw_resp.content));
                            messages.push(ChatMessage::user(results_content));
                        }
                    }
                    if let Err(e) = loop_ctrl.advance_round() {
                        return loop_failure(e.to_string(), &ctx);
                    }
                }
                AgentWireMessage::NeedSimulation {
                    plan: proposed_plan, ..
                } => {
                    // Bảng 4 trạng thái vòng 5: `need_simulation` chỉ được phép khi
                    // `requires_simulation && !receipt_ready`; ở chế độ tất định thuần
                    // (hoặc khi đã có receipt) nó bị chặn ngay tại controller.
                    if let Err(loop_err) = loop_ctrl.on_need_simulation() {
                        return loop_failure(loop_err.to_string(), &ctx);
                    }
                    let Some(mut receiver) = ctx.plan_approval.clone() else {
                        // Backend không có cổng duyệt (mock, test tất định): không có kênh
                        // nào để hỏi người chơi, nên lượt không thể mô phỏng. Thông điệp
                        // hướng người chơi viết lại câu ngắn hơn thay vì nói về milestone.
                        return match &simulation_reason {
                            Some(reason) => TurnBackendOutcome::Failed {
                                error: UserFacingError::engine(format!(
                                    "Lượt này cần mô phỏng ({reason}) nhưng phiên hiện tại không \
                                     mở được cổng duyệt kế hoạch. Chưa có thay đổi nào được \
                                     commit — hãy thử diễn đạt lại hành động cụ thể hơn (đi tới \
                                     đâu, dùng vật phẩm nào, đánh ai)."
                                )),
                                recoverable_input: ctx.text_original,
                            },
                            None => TurnBackendOutcome::Failed {
                                error: UserFacingError::engine(
                                    "AI đề nghị mô phỏng trong khi thao tác của lượt đã có kết \
                                     quả tất định từ Rust — lượt không được commit. Hãy thử lại."
                                        .to_string(),
                                ),
                                recoverable_input: ctx.text_original,
                            },
                        };
                    };

                    // Cổng duyệt chỉ được mở khi ngân sách còn đủ dự trữ bắt buộc:
                    // người chơi không bao giờ bị hỏi duyệt rồi nhận lỗi hết token.
                    let budget = *loop_ctrl.budget();
                    let required = required_reserve(
                        budget.simulation_reserve_tokens,
                        budget.final_reserve_tokens,
                        budget.requires_simulation,
                        budget.receipt_ready,
                    );
                    if !reserve_affordable(
                        budget.turn_limit_tokens,
                        budget.spent_or_reserved_tokens,
                        required,
                    ) {
                        return TurnBackendOutcome::Failed {
                            error: UserFacingError::engine(format!(
                                "API_LUOT_CHOI [TOKEN_BUDGET_EXCEEDED]: không đủ ngân sách token \
                                 để mô phỏng và chốt lượt (cần dự trữ {required} token, còn {}). \
                                 Chưa có thay đổi nào được commit.",
                                u64::from(budget.turn_limit_tokens)
                                    .saturating_sub(u64::from(budget.spent_or_reserved_tokens))
                            )),
                            recoverable_input: ctx.text_original,
                        };
                    }

                    let sim_nodes: Vec<(PlanNodeId, EntityId, String, Vec<PlanNodeId>)> =
                        proposed_plan
                            .nodes
                            .iter()
                            .map(|n| {
                                (
                                    n.id.clone(),
                                    n.actor_id.clone(),
                                    serde_json::to_string(&n.intent).unwrap_or_default(),
                                    n.depends_on.clone(),
                                )
                            })
                            .collect();
                    let known_actors: BTreeSet<EntityId> =
                        snapshot.characters.keys().cloned().collect();
                    let known_locations: BTreeSet<crate::domain::ids::LocationId> =
                        snapshot.locations.keys().cloned().collect();
                    let reference_tables = crate::domain::simulation_request::ReferenceTables {
                        actors: &known_actors,
                        locations: &known_locations,
                    };
                    let sim_gate = match prepare_simulation_gate_with_references(
                        &proposed_plan.goal,
                        sim_nodes,
                        Some(&known_actors),
                        reference_tables,
                    )
                        {
                            Ok(g) => g,
                            Err(e) if e.is_reference_error()
                                && loop_ctrl.current_round() < MAX_ROUNDS =>
                            {
                                // Model dùng tên hiển thị thay vì ID: gửi lại danh sách
                                // ID hợp lệ và cho một vòng sửa, giống nhánh lỗi JSON.
                                loop_ctrl.enter_repair();
                                messages.push(ChatMessage::assistant(raw_resp.content));
                                // Cờ của vòng **sắp** gửi (sau `advance_round`), để mẫu
                                // JSON sửa dùng đúng giá trị và không hỏng tiếp vì cờ cũ.
                                let next_flag = format!("loop_{}", loop_ctrl.current_round() + 1);
                                messages.push(ChatMessage::user(plan_reference_repair_message(
                                    &e,
                                    &snapshot,
                                    ctx.request_id.as_str(),
                                    &next_flag,
                                )));
                                if let Err(loop_err) = loop_ctrl.advance_round() {
                                    return loop_failure(loop_err.to_string(), &ctx);
                                }
                                continue;
                            }
                            Err(e)
                                if e.is_intent_error()
                                    && loop_ctrl.current_round() < MAX_ROUNDS
                                    && loop_ctrl.record_repair_defect(&format!("intent:{e}")) =>
                            {
                                // NHAT-KY 136: model gửi intent không tồn tại (`practice`).
                                // Trước bản sửa, nhánh này không tồn tại nên lượt chết ngay
                                // với `ENGINE_ERROR` dù chỉ cần đổi một nhãn. Gửi lại danh
                                // sách nhãn hợp lệ và cho **một** vòng sửa — đếm theo vân
                                // tay lỗi để không lặp vô hạn.
                                loop_ctrl.enter_repair();
                                messages.push(ChatMessage::assistant(raw_resp.content));
                                let next_flag = format!("loop_{}", loop_ctrl.current_round() + 1);
                                messages.push(ChatMessage::user(plan_intent_repair_message(
                                    &e,
                                    ctx.request_id.as_str(),
                                    &next_flag,
                                )));
                                if let Err(loop_err) = loop_ctrl.advance_round() {
                                    return loop_failure(loop_err.to_string(), &ctx);
                                }
                                continue;
                            }
                            Err(e) => {
                                return TurnBackendOutcome::Failed {
                                    error: UserFacingError::engine(format!(
                                        "Kế hoạch AI đề xuất không dựng được thành đồ thị hợp lệ: \
                                         {e}. Chưa có thay đổi nào được commit."
                                    )),
                                    recoverable_input: ctx.text_original,
                                };
                            }
                        };

                    let candidate_hash = sim_gate.locked_plan_hash_hex();
                    // Dải thời gian của lượt = **hợp** dải mọi node trong kế hoạch đã dựng.
                    // Không đọc từ `proposed_plan.nodes` vì `intent` ở đó còn là JSON thô
                    // (`serde_json::Value`); `PlanGraph` mới là bản đã parse và kiểm intent.
                    approved_band = Some(crate::domain::turn_elapsed_band::band_for_plan(
                        sim_gate.plan.nodes.iter().map(|node| &node.intent),
                    ));
                    let plan_id = format!("plan_{}", ctx.request_id.as_str());
                    let gate_start = std::time::Instant::now();
                    let now_ms =
                        || u64::try_from(gate_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                    let identity = ApprovalIdentity {
                        save_id: ctx.save_id.clone(),
                        request_id: ctx.request_id.clone(),
                        expected_base_revision: ctx.expected_base_revision,
                        generation: receiver.generation(),
                    };
                    let mut gate = PlanApprovalGate::open(
                        identity.clone(),
                        candidate_hash.clone(),
                        0,
                        now_ms(),
                    );

                    // T75 (`.plan/26` mục 6) chỉ hỏi duyệt khi kế hoạch **phối hợp nhiều
                    // actor**. Kế hoạch đơn actor (`player_1: Cultivate`) đi thẳng: hỏi
                    // duyệt ở đây chỉ chặn luồng đọc mà người chơi không có gì để quyết
                    // (NHAT-KY 120). Vẫn đi qua cổng để giữ đúng một đường thực thi.
                    let command = if sim_gate.requires_player_approval() {
                        let paused_at_node_id = sim_gate
                            .canonical
                            .execution_order
                            .first()
                            .map(|id| id.as_str().to_string())
                            .unwrap_or_default();
                        let scene_id = snapshot
                            .get_character(&snapshot.player_character_id)
                            .map(|c| c.location_id.as_str().to_string())
                            .unwrap_or_default();

                        receiver.emit(UiEvent::PlanApprovalRequested(Box::new(
                            PlanApprovalRequestView {
                                plan_id: plan_id.clone(),
                                scene_id,
                                paused_at_node_id,
                                pause_reason: "decision_point".to_string(),
                                candidate_plan_hash: candidate_hash.clone(),
                                plan_json: sim_gate.canonical.canonical_json.clone(),
                                summary_rows: sim_gate.summary_rows(),
                                goal: proposed_plan.goal.clone(),
                            },
                        )));
                        progress(
                            TurnPhase::AwaitingPlanApproval,
                            Some(loop_flag.clone()),
                            "Chờ bạn duyệt kế hoạch phối hợp".to_string(),
                        );

                        // Chờ quyết định; hủy lượt từ bên ngoài cũng đóng cổng sạch.
                        let received = tokio::select! {
                            biased;
                            () = cancel.cancelled() => {
                                gate.withdraw(now_ms());
                                return TurnBackendOutcome::Cancelled;
                            }
                            received = receiver.recv() => received,
                        };
                        let Some(command) = received else {
                            gate.withdraw(now_ms());
                            return TurnBackendOutcome::Cancelled;
                        };
                        command
                    } else {
                        ApprovalCommand::Approve {
                            identity,
                            approved_plan_hash: candidate_hash.clone(),
                        }
                    };

                    match gate.apply_outcome(&command, now_ms()) {
                        Ok(ApprovalOutcome::Approved { locked_plan_hash }) => {
                            // Chỉ chạy TimelineScheduler đúng một lần sau khi khóa hash.
                            if !gate.record_scheduler_run() {
                                return TurnBackendOutcome::Failed {
                                    error: UserFacingError::engine(
                                        "Bộ lập lịch sự kiện đã chạy cho kế hoạch này rồi — lượt \
                                         không được commit lần hai"
                                            .to_string(),
                                    ),
                                    recoverable_input: ctx.text_original,
                                };
                            }
                            let locked_hash = match hex32(&locked_plan_hash) {
                                Some(h) => h,
                                None => {
                                    return TurnBackendOutcome::Failed {
                                        error: UserFacingError::engine(format!(
                                            "Hash kế hoạch đã khóa không phải SHA-256 hex hợp lệ: \
                                             {locked_plan_hash}"
                                        )),
                                        recoverable_input: ctx.text_original,
                                    };
                                }
                            };

                            let order = sim_gate.canonical.execution_order.clone();
                            let mut merged_effects: Vec<ResolvedEffect> = Vec::new();
                            let mut total_elapsed_ms: u64 = 0;
                            let mut timeline_events: Vec<TimelineEvent> =
                                Vec::with_capacity(order.len());
                            // Node sau phải nhìn thấy hệ quả của node trước, nên chạy trên
                            // snapshot tiến hoá dần thay vì snapshot nền bất biến.
                            let mut running_snapshot = snapshot.clone();
                            // Node bị bỏ qua (ý định bất khả) không huỷ lượt; lý do được ghi
                            // thành block `System` để người chơi hiểu bước nào không xảy ra
                            // (NHAT-KY 134).
                            let mut skipped_notes: Vec<String> = Vec::new();
                            // Tóm tắt riêng của từng node, theo đúng thứ tự thi hành. Dùng để
                            // dựng `action_result.summary` — bản cũ chỉ ghi "Thực thi kế hoạch đã
                            // duyệt gồm N bước", người chơi lẫn model đều không biết đã làm gì
                            // (NHAT-KY 135). Verifier không đối chiếu trường này nên đổi an toàn.
                            let mut node_summaries: Vec<String> = Vec::new();
                            for node_id in order.iter() {
                                let Some(node) = sim_gate.plan.node(node_id) else {
                                    return TurnBackendOutcome::Failed {
                                        error: UserFacingError::engine(format!(
                                            "Kế hoạch đã duyệt thiếu node '{node_id}'. Chưa có \
                                             thay đổi nào được commit."
                                        )),
                                        recoverable_input: ctx.text_original,
                                    };
                                };
                                let execution = match crate::engine::plan_node_executor::execute_node(
                                    conn,
                                    &running_snapshot,
                                    node,
                                    &ctx.request_id,
                                    ctx.expected_base_revision,
                                ) {
                                    Ok(exec) => exec,
                                    Err(fatal) => {
                                        return TurnBackendOutcome::Failed {
                                            error: UserFacingError::engine(format!(
                                                "Không thể thực thi node '{node_id}' trong kế hoạch \
                                                 đã duyệt: {}. Chưa có thay đổi nào được commit.",
                                                fatal.message()
                                            )),
                                            recoverable_input: ctx.text_original,
                                        };
                                    }
                                };
                                if let Some(reason) = &execution.skipped_reason {
                                    skipped_notes.push(format!(
                                        "Kế hoạch có một bước không thực hiện được ở node \
                                         '{node_id}': {reason}. Các bước còn lại vẫn tiếp tục."
                                    ));
                                } else {
                                    let node_summary =
                                        execution.receipt.action_result.summary.trim();
                                    if !node_summary.is_empty() {
                                        node_summaries.push(node_summary.to_string());
                                    }
                                }
                                merged_effects.extend(execution.receipt.effects.iter().cloned());
                                total_elapsed_ms = total_elapsed_ms
                                    .saturating_add(execution.receipt.elapsed_game_ms);

                                // Tiến hoá snapshot để node kế tiếp thấy hệ quả của node này.
                                running_snapshot = match crate::domain::snapshot_advance::advance_snapshot(
                                    &running_snapshot,
                                    &execution.patch,
                                ) {
                                    Ok(next) => next,
                                    Err(e) => {
                                        return TurnBackendOutcome::Failed {
                                            error: UserFacingError::engine(format!(
                                                "Không thể tiến hoá trạng thái sau node \
                                                 '{node_id}': {e}. Chưa có thay đổi nào được commit."
                                            )),
                                            recoverable_input: ctx.text_original,
                                        };
                                    }
                                };

                                let offset_ms = total_elapsed_ms;
                                timeline_events.push(TimelineEvent {
                                    event_uid: format!("{plan_id}:{node_id}"),
                                    game_time_ms: i64::try_from(
                                        snapshot.game_time_ms.saturating_add(offset_ms),
                                    )
                                    .unwrap_or(i64::MAX),
                                    phase: execution.phase,
                                    actor_id: node.actor_id.as_str().to_string(),
                                    kind: execution.phase.as_str().to_string(),
                                    payload: execution.payload,
                                    causality_id: Some(ctx.request_id.as_str().to_string()),
                                    policy_version: "rules_m1_v1".to_string(),
                                });
                            }
                            if timeline_events.is_empty() {
                                return TurnBackendOutcome::Failed {
                                    error: UserFacingError::engine(
                                        "Kế hoạch đã duyệt không có node nào để chạy. Chưa có \
                                         thay đổi nào được commit."
                                            .to_string(),
                                    ),
                                    recoverable_input: ctx.text_original,
                                };
                            }
                            // Scheduler thuần: sắp thứ tự pha rồi khử trùng theo `event_uid`.
                            let ordered_events = resolve_timeline(&timeline_events);
                            if ordered_events.len() != timeline_events.len() {
                                tracing::warn!(
                                    planned = timeline_events.len(),
                                    ordered = ordered_events.len(),
                                    "Timeline đã khử sự kiện trùng uid"
                                );
                            }
                            // Giữ lại cho `commit_turn` — lịch này được ghi vào
                            // `timeline_events` trong cùng transaction với phần còn lại.
                            turn_timeline_events = ordered_events;

                            let base_revision = ctx.expected_base_revision;
                            let new_revision = match base_revision.checked_next() {
                                Ok(r) => r,
                                Err(e) => {
                                    return TurnBackendOutcome::Failed {
                                        error: UserFacingError::engine(format!(
                                            "Không tăng được revision khi commit kế hoạch: {e}"
                                        )),
                                        recoverable_input: ctx.text_original,
                                    };
                                }
                            };
                            // Tóm tắt **nội dung đã làm**, không phải số bước: bản cũ chỉ ghi
                            // "Thực thi kế hoạch đã duyệt gồm N bước", nên cả người chơi lẫn
                            // model không biết lượt này vừa xảy ra chuyện gì (NHAT-KY 135).
                            // Nối tóm tắt từng node; khi không node nào có tóm tắt thì lùi về
                            // câu đếm bước.
                            let summary = {
                                let detail = node_summaries.join(" · ");
                                let mut text = if detail.is_empty() {
                                    format!("Thực thi kế hoạch đã duyệt gồm {} bước", order.len())
                                } else {
                                    detail
                                };
                                if !skipped_notes.is_empty() {
                                    text.push_str(&format!(
                                        " (bỏ qua {} bước không thực hiện được)",
                                        skipped_notes.len()
                                    ));
                                }
                                text
                            };
                            // Kế hoạch chỉ gồm node **không có resolver tất định** (`wait`,
                            // `speak`, `inspect`, `delegate`) thì `NodeExecution::empty()` trả
                            // 0 ms và 0 hiệu lực. Chốt receipt rỗng đó là chặn đứng thẩm quyền
                            // tường thuật: `approved_authority` khác `None` nên nhánh
                            // `NeedsSimulation` không bao giờ chạy, `state_updates` của model bị
                            // vứt bỏ, và đồng hồ truyện đứng yên. Đo thật ở NHAT-KY 162: người
                            // chơi tự đâm vào ngực, Thiên Đạo kể "máu đã ngừng trào", rev 13
                            // commit `elapsed 0` + `effects []` ⇒ `Sinh lực` vẫn 18/37.
                            //
                            // Bỏ receipt rỗng để nhánh `NeedsSimulation` dựng thẩm quyền tường
                            // thuật: luôn +15 phút và kẹp mọi `stat_delta` hợp lệ vào
                            // `hp`/`qi`/`stamina`. `mark_receipt_ready()` vẫn gọi — kế hoạch đã
                            // duyệt xong, lượt này chỉ còn `final_result`.
                            let plan_produced_substance =
                                !merged_effects.is_empty() || total_elapsed_ms > 0;
                            // Mốc thời gian là chuyện **riêng** với hiệu lực. Bản trước gộp
                            // hai thứ vào một cờ nên kế hoạch chỉ có `relationship_change`
                            // (thời gian 0) vẫn được coi là "có thực chất": đồng hồ truyện
                            // đứng yên và `state_updates` của model bị vứt. Đo thật ở
                            // NHAT-KY 163: rev 14 commit `elapsed 0` dù model đề xuất
                            // `900000`, `Sinh lực` vẫn 18/37, panel vẫn "06h16".
                            let plan_froze_clock = total_elapsed_ms == 0;
                            // Một kế hoạch sinh hiệu lực nhưng **không mô phỏng được phút nào**
                            // (ví dụ `cultivate` 0 ms) rơi vào cả hai cờ ở trên. Bản trước vì
                            // thế ghi `elapsed 0` lên receipt trong khi lời nhắc `plan_froze_clock`
                            // lại đòi `proposed_outcomes.elapsed_game_ms` bằng 0, còn luật 5 của
                            // system prompt bắt buộc 900000 — model dao động rồi trả JSON hỏng ba
                            // lần (NHAT-KY 164, `missing field type at line 1 column 2`). Chốt
                            // **một** con số duy nhất cho cả ba chỗ (receipt, patch, thẩm quyền):
                            // đồng hồ đóng băng thì lượt này trôi đúng một nhịp tường thuật —
                            // cũng chính là giá trị `authority_elapsed_ms` khởi tạo cho lượt
                            // `NeedsSimulation`, và là giá trị `narrative_authority_for` dùng.
                            let plan_elapsed_ms = if plan_froze_clock {
                                NARRATIVE_TURN_ELAPSED_MS
                            } else {
                                total_elapsed_ms
                            };
                            let receipt = CanonicalReceipt {
                                request_id: ctx.request_id.clone(),
                                base_revision,
                                new_revision,
                                elapsed_game_ms: plan_elapsed_ms,
                                action_result: ActionResult {
                                    // Bỏ bước là kết quả **một phần**, không phải thất bại:
                                    // model phải phản ánh đúng trong `action_result.status`
                                    // thì verifier mới chấp nhận mô tả.
                                    status: if skipped_notes.is_empty() {
                                        ActionStatus::Success
                                    } else {
                                        ActionStatus::Partial
                                    },
                                    summary: summary.chars().take(280).collect(),
                                },
                                effects: merged_effects.clone(),
                                locked_plan_hash: Some(locked_hash),
                                rules_version: "rules_m1_v1".to_string(),
                            };
                            if let Err(e) = receipt.validate() {
                                return TurnBackendOutcome::Failed {
                                    error: UserFacingError::engine(format!(
                                        "Biên nhận kế hoạch đã duyệt không hợp lệ: {e}. Chưa có \
                                         thay đổi nào được commit."
                                    )),
                                    recoverable_input: ctx.text_original,
                                };
                            }
                            // Mỗi bước bị bỏ qua ⇒ một block `System` để người chơi thấy ngay
                            // bước nào không xảy ra và vì sao (NHAT-KY 134).
                            let skip_blocks: Vec<crate::domain::outcome::NarrativeBlock> =
                                skipped_notes
                                    .iter()
                                    .enumerate()
                                    .map(|(index, note)| crate::domain::outcome::NarrativeBlock {
                                        id: format!("plan_skip_{index}"),
                                        kind: crate::domain::outcome::NarrativeBlockKind::System,
                                        speaker_id: None,
                                        channel: None,
                                        text: note.clone(),
                                        reader_visibility:
                                            crate::domain::outcome::ReaderVisibility::PlayerScene,
                                        epistemic_status:
                                            crate::domain::outcome::EpistemicStatus::Fact,
                                        known_by_entity_ids: std::collections::BTreeSet::new(),
                                    })
                                    .collect();
                            let patch = CanonicalPatch {
                                effects: merged_effects,
                                elapsed_game_ms: plan_elapsed_ms,
                                system_blocks: skip_blocks,
                            };

                            receiver.emit(UiEvent::PlanApproved {
                                plan_id: plan_id.clone(),
                                locked_plan_hash: locked_plan_hash.clone(),
                            });
                            let authority_hint_for_model =
                                describe_approved_authority(&receipt.effects);
                            // Sự kiện đột phá phải tới model bằng **lời kể**, nằm ngoài mảng
                            // `state_updates` (xem `describe_promotions`). Không có câu này,
                            // model chỉ thấy tiến độ bị trừ 100 và kể cú đột phá như chuyện
                            // còn ở tương lai (NHAT-KY 135).
                            let promotion_hint = describe_promotions(&receipt.effects);
                            // Từ đây thẩm quyền thời gian là con số Rust vừa mô phỏng, không
                            // còn là con số của lượt kể chuyện thuần. `plan_elapsed_ms` đã hợp
                            // nhất hai trường hợp: có mốc thời gian thật thì giữ, đồng hồ đóng
                            // băng thì trôi một nhịp tường thuật — khớp receipt và patch ở trên
                            // nên ba nguồn không còn mâu thuẫn. Giá trị này cũng đúng bằng con
                            // số `narrative_authority_for` sẽ dùng khi model trả `final_result`.
                            authority_elapsed_ms = plan_elapsed_ms;
                            approved_plan_froze_clock = plan_froze_clock;
                            if plan_produced_substance {
                                approved_authority = Some((receipt, patch));
                            }
                            loop_ctrl.mark_receipt_ready();

                            let skipped_hint = if skipped_notes.is_empty() {
                                String::new()
                            } else {
                                format!(
                                    " {} bước KHÔNG thực hiện được và đã bị bỏ qua (hệ thống đã \
                                     ghi chú cho người chơi): {}. Kể lại các bước đó như điều \
                                     không xảy ra, không bịa kết quả cho chúng; đặt \
                                     `action_result.status` = \"partial\".",
                                    skipped_notes.len(),
                                    skipped_notes.join(" | ")
                                )
                            };
                            messages.push(ChatMessage::assistant(raw_resp.content));
                            // Hai chế độ thẩm quyền khác nhau nên lời nhắc cũng phải khác:
                            // - Có hiệu lực tất định: model chỉ được chép lại đúng danh sách đó.
                            // - Kế hoạch rỗng (toàn node không có resolver): Rust không nắm hiệu
                            //   lực nào, nên quyền tường thuật về chỉ số vẫn thuộc model — đúng
                            //   luật 7 của system prompt.
                            let approved_hint = if plan_froze_clock {
                                // Kế hoạch có thể đã đổi được thứ khác (quan hệ, vật phẩm…)
                                // nhưng không mô phỏng được **một phút nào**. Thời gian và
                                // chỉ số vì thế vẫn thuộc quyền tường thuật, đúng luật 7.
                                let verbatim = if plan_produced_substance {
                                    format!(
                                        "Rust đã thực thi {} bước và sẽ ghi đúng các mục sau \
                                         (không thêm, không bớt): {authority_hint_for_model}. \
                                         `plan.nodes` phải phủ đủ các `source_plan_node_id` \
                                         trên, mỗi hiệu lực đúng một lần. ",
                                        order.len(),
                                    )
                                } else {
                                    "Kế hoạch không có bước nào để Rust mô phỏng, nên lượt này \
                                     KHÔNG có hiệu lực tất định nào. "
                                        .to_string()
                                };
                                let band = approved_band.unwrap_or(
                                    crate::domain::turn_elapsed_band::NARRATIVE_BAND,
                                );
                                format!(
                                    "{verbatim}Kế hoạch không sinh ra mốc thời gian nào, nên giờ \
                                     truyện do ngươi quyết: theo luật 7, ngươi tự khai \
                                     `state_updates` cho mọi thay đổi `hp`/`qi`/`stamina` mà lời \
                                     kể thể hiện (mỗi chỉ số một `stat_delta`, Rust sẽ kẹp biên), \
                                     bỏ trống nếu truyện không đổi chỉ số. \
                                     `proposed_outcomes.elapsed_game_ms` do ngươi chọn trong dải \
                                     {} theo độ dài lời kể (không chắc thì để {} ms); Rust sẽ kẹp \
                                     biên chứ không từ chối.",
                                    band.describe_vi(),
                                    band.default_ms,
                                )
                            } else {
                                format!(
                                    "Rust đã thực thi {} bước và sẽ ghi đúng các mục trong \
                                     `state_updates` sau (không thêm, không bớt): \
                                     {authority_hint_for_model}. `plan.nodes` phải phủ đủ các \
                                     `source_plan_node_id` trên, mỗi hiệu lực đúng một lần, và \
                                     `proposed_outcomes.elapsed_game_ms` phải bằng \
                                     {total_elapsed_ms}. \
                                     Ngoài các mục đó, ngươi VẪN được khai thêm `stat_delta` cho \
                                     `hp`/`qi`/`stamina` của chính người chơi khi lời kể thể hiện \
                                     thương tích hay mất sức (luật 7, mỗi chỉ số một mục, Rust \
                                     kẹp biên); bỏ trống nếu truyện không đổi ba chỉ số này.",
                                    order.len(),
                                )
                            };
                            messages.push(ChatMessage::user(format!(
                                "[HỆ THỐNG] Người chơi đã duyệt kế hoạch, `locked_plan_hash = \
                                 {locked_plan_hash}`. {approved_hint}{promotion_hint}{skipped_hint} \
                                 Hãy xuất `final_result` ngay.",
                            )));
                            if let Err(e) = loop_ctrl.advance_round() {
                                return loop_failure(e.to_string(), &ctx);
                            }
                            continue;
                        }
                        Ok(ApprovalOutcome::Withdrawn { edited_plan_json }) => {
                            receiver.emit(UiEvent::PlanApprovalWithdrawn {
                                plan_id,
                                edited_plan_json,
                            });
                            return TurnBackendOutcome::Cancelled;
                        }
                        Err(err) => {
                            gate.withdraw(now_ms());
                            return TurnBackendOutcome::Failed {
                                error: UserFacingError::engine(format!(
                                    "{} [{}]",
                                    err,
                                    err.code()
                                )),
                                recoverable_input: ctx.text_original,
                            };
                        }
                    }
                }
                AgentWireMessage::Clarification {
                    question, options, ..
                } => {
                    // Không có kênh hội thoại 2 chiều trong UI, nên lượt vẫn không commit;
                    // nhưng câu hỏi của AI phải hiện nguyên văn để người chơi viết lại ý
                    // định, thay vì một thông điệp lỗi kỹ thuật.
                    let options_note = if options.is_empty() {
                        String::new()
                    } else {
                        format!(" Gợi ý trả lời: {}.", options.join(" / "))
                    };
                    return TurnBackendOutcome::Failed {
                        error: UserFacingError::engine(format!(
                            "{question}{options_note} Hãy viết lại hành động cụ thể hơn — chưa có \
                             thay đổi nào được commit."
                        )),
                        recoverable_input: ctx.text_original,
                    };
                }
                AgentWireMessage::FinalResult(mut proposal) => {
                    // [9d] Truy vấn phụ (`.plan/24:533-537`): giả định/ngoài truyện KHÔNG
                    // bao giờ thành plan, không commit, không bump revision. Rẽ nhánh ngay
                    // tại đây — trước `approved_authority.take()` — vì lượt này không có
                    // receipt để `FinalVerifier` kiểm chứng.
                    if request_kind != RequestKind::Gameplay {
                        match crate::engine::query_runner::validate_auxiliary_proposal(
                            request_kind, &proposal,
                        ) {
                            Ok(()) => {
                                let blocks =
                                    crate::engine::query_runner::blocks_from_proposal(&proposal);
                                return match crate::engine::query_runner::execute_auxiliary_query(
                                    conn,
                                    &ctx.request_id,
                                    source_revision,
                                    &blocks,
                                    &chrono_now_iso(),
                                ) {
                                    // Dịch `entity_id` → tên hiển thị ngay tại đây: đây là
                                    // chỗ duy nhất còn giữ `&mut Connection`, UI không có DB.
                                    Ok(()) => TurnBackendOutcome::Auxiliary {
                                        request_id: ctx.request_id.clone(),
                                        blocks: crate::engine::query_runner::views_from_blocks(
                                            &blocks,
                                            &crate::engine::speaker_labels::entity_names(conn),
                                        ),
                                    },
                                    Err(e) => TurnBackendOutcome::Failed {
                                        error: UserFacingError::storage(format!(
                                            "Không ghi được kết quả truy vấn phụ: {e}"
                                        )),
                                        recoverable_input: ctx.text_original,
                                    },
                                };
                            }
                            Err(feedback) => {
                                if loop_ctrl.current_round() >= MAX_ROUNDS {
                                    return TurnBackendOutcome::Failed {
                                        error: UserFacingError::engine(format!(
                                            "Truy vấn phụ bị từ chối: {feedback}"
                                        )),
                                        recoverable_input: ctx.text_original,
                                    };
                                }
                                messages.push(ChatMessage::assistant(raw_resp.content));
                                messages.push(ChatMessage::user(format!(
                                    "Kết quả bị từ chối vì lượt này là truy vấn phụ \
                                     (không ghi vào truyện):\n{feedback}\n\
                                     Hãy sửa và gửi lại final_result với \
                                     action_result.status = \"informational\", \
                                     `proposed_outcomes.elapsed_game_ms` = 0, và không có \
                                     thay đổi state nào."
                                )));
                                if let Err(e) = loop_ctrl.advance_round() {
                                    return loop_failure(e.to_string(), &ctx);
                                }
                                continue;
                            }
                        }
                    }
                    let mut narrative_authority = None;
                    // Chốt lại **trước** `take()`: `take()` làm rỗng `Option`, nên cổng
                    // `reviewable` phía dưới luôn thấy `false` dù lượt này có receipt do
                    // người chơi duyệt. Giữ một cờ riêng để cổng đọc đúng sự thật.
                    let had_approved_authority = approved_authority.is_some();
                    let (mut receipt, mut patch) = match approved_authority.take() {
                        Some(pair) => pair,
                        None => match &authority {
                            RustAuthority::Resolved { receipt, patch } => {
                                (receipt.clone(), patch.clone())
                            }
                            // Router không thấy thao tác tất định, nhưng model lại trả
                            // `final_result` thay vì `need_simulation`. Đây là lượt kể
                            // chuyện thuần: người chơi nói/hỏi/ra lệnh mà Rust không có
                            // resolver. Trước bản này engine huỷ cả lượt, nên câu đầu tiên
                            // của người chơi ("xin chào") luôn mất (NHAT-KY 141).
                            //
                            // Từ Batch 6, lượt kể chuyện **có** thẩm quyền chỉ số: model
                            // đề xuất `hp`/`qi`/`stamina`, Rust cắt trần 60% + kẹp sàn 1
                            // rồi mới phát `ResolvedEffect`. Trước đây receipt rỗng nên
                            // người chơi tự sát mà thanh máu không nhúc nhích.
                            RustAuthority::NeedsSimulation { reason } => {
                                let narrative = narrative_authority_for(
                                    &snapshot,
                                    &proposal,
                                    reason,
                                    &ctx.request_id,
                                    source_revision,
                                    Some(authority_elapsed_ms),
                                );
                                let has_changes = narrative.has_changes();
                                let pair = (narrative.receipt, narrative.patch);
                                if has_changes {
                                    narrative_authority = Some(pair.0.clone());
                                }
                                pair
                            }
                        },
                    };

                    // [9e] Kẹp mốc thời gian của lượt (NHAT-KY 181).
                    //
                    // Người chơi báo đồng hồ đứng im: chạy trốn cả một đêm mà 06h00 →
                    // 06h01. Ba nguyên nhân, và cả ba đều là "một con số bịa được coi là sự
                    // thật":
                    //   1. `travel_time_ms` của cạnh bản đồ là 1 phút (seed sai đơn vị);
                    //   2. lượt tường thuật cộng phẳng 15 phút bất kể lời kể dài hay ngắn;
                    //   3. trước bản này prompt **không hề** cho model biết giờ hiện tại.
                    // Con số (1) là seed, (2) là phép cộng cứng — không sửa được bằng cách
                    // "cho model tự do đặt số" (NHAT-KY 147 cấm đúng điều đó). Sửa bằng
                    // **model đề xuất trong một dải, Rust kẹp về dải**, đúng nguyên tắc đã
                    // dùng cho `stat_delta` và `breakthrough_timing`.
                    //
                    // Chỉ kẹp khi Rust KHÔNG mô phỏng được mốc thời gian thật. Khi resolver
                    // tất định hoặc kế hoạch đã duyệt sinh ra phút thật thì con số của Rust
                    // đúng và được giữ nguyên.
                    //
                    // Ghi **một** con số vào cả ba nơi (proposal, receipt, patch): bước 7
                    // của `FinalVerifier` đòi bằng nhau tuyệt đối khi receipt có hiệu lực, và
                    // `settle_vitals_for_turn` dùng chính `patch.elapsed_game_ms` để hồi
                    // máu — lệch một nơi là hỏng cả hai.
                    let elapsed_band = elapsed_band_for_turn(
                        had_approved_authority,
                        approved_plan_froze_clock,
                        approved_band,
                        deterministic_authority,
                    );
                    turn_band = elapsed_band;
                    if let Some(band) = elapsed_band {
                        let (clamped_ms, was_clamped) =
                            band.clamp(proposal.proposed_outcomes.elapsed_game_ms);
                        if was_clamped {
                            tracing::debug!(
                                proposed_ms = proposal.proposed_outcomes.elapsed_game_ms,
                                clamped_ms,
                                band = %band.describe_vi(),
                                "Kẹp mốc thời gian của lượt về dải hợp lý"
                            );
                        }
                        proposal.proposed_outcomes.elapsed_game_ms = clamped_ms;
                        authority_elapsed_ms = clamped_ms;
                        receipt.elapsed_game_ms = clamped_ms;
                        patch.elapsed_game_ms = clamped_ms;
                    }

                    progress(
                        TurnPhase::ValidatingFinal,
                        Some(loop_flag.clone()),
                        "Đang kiểm chứng kết quả đề xuất với thẩm quyền Rust".to_string(),
                    );

                    if let Some(feedback) = pre_verify_check(&proposal, &receipt) {
                        if loop_ctrl.current_round() >= MAX_ROUNDS {
                            return TurnBackendOutcome::Failed {
                                error: UserFacingError::engine(format!(
                                    "Kiểm chứng thất bại: {}",
                                    feedback
                                )),
                                recoverable_input: ctx.text_original,
                            };
                        }
                        messages.push(ChatMessage::assistant(raw_resp.content));
                        messages.push(final_result_repair_message(
                            &format!("Kết quả bị từ chối:\n{feedback}"),
                            ctx.request_id.as_str(),
                            &loop_flag,
                            snapshot.revision.as_u64(),
                            authority_elapsed_ms,
                            turn_band,
                        ));
                        if let Err(e) = loop_ctrl.advance_round() {
                            return loop_failure(e.to_string(), &ctx);
                        }
                        continue;
                    }

                    // Vòng xác minh cuối **luôn** hỏi lại "lượt này có đổi chỉ số
                    // không?". `review_pass_message` đã hỏi (mục 9) nhưng đó là lượt
                    // best-effort, không từ chối được. Đo thật ở NHAT-KY 162: lời kể
                    // nói "máu đã ngừng trào", "vết thương" mà `state_updates` rỗng,
                    // nên thanh Sinh lực đứng im dù người chơi vừa tự đâm vào ngực.
                    // Chốt cứng ở đây: lời kể mô tả thương tích mà không có hiệu lực
                    // nào ⇒ bắt model khai lại `stat_delta`, tối đa
                    // `MAX_SAME_DEFECT_RETRIES` lần để không đốt hết ngân sách.
                    if request_kind == RequestKind::Gameplay
                        && receipt.effects.is_empty()
                        && narrative_authority.is_none()
                        && let Some(feedback) = missing_vitals_feedback(&proposal, &snapshot.player_character_id)
                    {
                        let signature = "narrative_vitals_missing";
                        if loop_ctrl.record_repair_defect(signature)
                            && loop_ctrl.current_round() < MAX_ROUNDS
                        {
                            messages.push(ChatMessage::assistant(raw_resp.content));
                            messages.push(final_result_repair_message(
                                &feedback,
                                ctx.request_id.as_str(),
                                &loop_flag,
                                snapshot.revision.as_u64(),
                                authority_elapsed_ms,
                                turn_band,
                            ));
                            loop_ctrl.enter_repair();
                            if let Err(e) = loop_ctrl.advance_round() {
                                return loop_failure(e.to_string(), &ctx);
                            }
                            continue;
                        }
                    }

                    // Kế hoạch không mô phỏng được phút nào ⇒ thời gian truyện vẫn trống, nên
                    // phần chỉ số do model tự khai theo luật 7 phải được nối vào đây. Không
                    // làm vậy, một `relationship_change` vô hại cũng đủ để chặn đứng thanh
                    // máu (NHAT-KY 163). Đặt **sau** các cổng sửa lỗi để `receipt.effects`
                    // vẫn là sự thật của Rust khi chúng phán "lời kể có mâu thuẫn không".
                    //
                    // Điều kiện cũ (`!had_approved_authority || approved_plan_froze_clock`)
                    // chỉ nối khi kế hoạch **không** mô phỏng được phút nào. Nó sai theo cả
                    // hai chiều:
                    //
                    // * Vế đầu đã nối cho mọi lượt tất định (di chuyển, dùng vật phẩm…), nên
                    //   việc chặn riêng kế hoạch đã duyệt là tuỳ tiện — cùng một câu kể "máu
                    //   trào ra" mà lúc được ghi, lúc bị vứt.
                    // * Vế sau dựa vào một con số trùng hợp: kế hoạch `cultivate` (1 buổi = 15
                    //   phút) trôi đúng `NARRATIVE_TURN_ELAPSED_MS` nên bị coi là "đóng băng".
                    //
                    // Nay nối **vô điều kiện** cho lượt chơi: `merge_narrative_vitals` đã tự
                    // bỏ qua mọi cặp `(target, stat)` mà Rust đã mô phỏng, nên hiệu lực tất
                    // định không bao giờ bị ghi đè — nó chỉ bổ sung phần mô phỏng không sinh
                    // ra. Không có gì để nối thì hàm trả `None` và lượt đi đường cũ.
                    if request_kind == RequestKind::Gameplay {
                        let narrative = narrative_authority_for(
                            &snapshot,
                            &proposal,
                            "Lượt kể chuyện nối tiếp kế hoạch không sinh ra mốc thời gian",
                            &ctx.request_id,
                            source_revision,
                            Some(authority_elapsed_ms),
                        );
                        if let Some((merged_receipt, merged_patch)) =
                            merge_narrative_vitals(&receipt, &patch, &narrative)
                        {
                            receipt = merged_receipt;
                            patch = merged_patch;
                        }
                    }

                    let content_policy = ContentPolicy::default();
                    if let Err(policy_err) =
                        validate_output_policy(&proposal, &content_policy, Some(&receipt))
                    {
                        let feedback = format!(
                            "Chính sách đầu ra (output policy) không hợp lệ: {}",
                            policy_err
                        );
                        if loop_ctrl.current_round() >= MAX_ROUNDS {
                            return TurnBackendOutcome::Failed {
                                error: UserFacingError::engine(format!(
                                    "Kiểm chứng output policy thất bại: {}",
                                    feedback
                                )),
                                recoverable_input: ctx.text_original,
                            };
                        }
                        messages.push(ChatMessage::assistant(raw_resp.content));
                        messages.push(final_result_repair_message(
                            &format!("Kết quả bị từ chối do vi phạm output policy:\n{feedback}"),
                            ctx.request_id.as_str(),
                            &loop_flag,
                            snapshot.revision.as_u64(),
                            authority_elapsed_ms,
                            turn_band,
                        ));
                        if let Err(e) = loop_ctrl.advance_round() {
                            return loop_failure(e.to_string(), &ctx);
                        }
                        continue;
                    }

                    match FinalVerifier::verify(receipt.clone(), patch.clone(), &proposal) {
                        VerificationResult::Accepted {
                            receipt: accepted_receipt,
                            patch: accepted_patch,
                        } => {
                            // Duyệt lại toàn cảnh một lần cuối (S3b): model vừa ra kết quả
                            // đã kiểm chứng, nay được xem lại **cả lượt** (ngữ cảnh, tri
                            // thức truy hồi, phản hồi của Thiên Đạo) để tự soát liền mạch.
                            //
                            // Best-effort tuyệt đối: lời gọi này không bao giờ được làm hỏng
                            // một lượt đã hợp lệ. Mọi lỗi (mạng, parse, kiểm chứng lại) đều
                            // bỏ qua và commit đúng bản `FinalVerifier` vừa chấp nhận.
                            // Có thẩm quyền cơ học thật để đối chiếu lại (router tất định
                            // hoặc receipt người chơi đã duyệt). Lượt không có gì để kiểm
                            // chứng lại thì duyệt cũng không nói lên điều gì.
                            let reviewable = request_kind == RequestKind::Gameplay
                                && ai_provider.supports_self_review()
                                && (deterministic_authority
                                    || had_approved_authority
                                    || narrative_authority.is_some())
                                && !matches!(
                                    proposal.action_result.status.as_str(),
                                    "informational"
                                );
                            if reviewable
                                && let Some((rev_receipt, rev_patch, rev_proposal)) =
                                    self_review_pass(
                                        ai_provider.clone(),
                                        &messages,
                                        &raw_resp.content,
                                        &accepted_receipt,
                                        &accepted_patch,
                                        &proposal,
                                        snapshot.revision.as_u64(),
                                        &loop_flag,
                                        output_cap_tokens,
                                        cancel.clone(),
                                    )
                                    .await
                            {
                                let (rev_receipt, rev_patch) = settle_vitals_for_turn(
                                    &snapshot,
                                    &rev_receipt,
                                    &rev_patch,
                                )
                                .unwrap_or((rev_receipt, rev_patch));
                                return commit_turn(
                                    conn,
                                    &ctx,
                                    &fingerprint,
                                    &validated,
                                    &rev_receipt,
                                    &rev_patch,
                                    &rev_proposal,
                                    &turn_timeline_events,
                                    progress.as_ref(),
                                );
                            }
                            // Chốt sổ sinh mệnh ngay trước khi ghi: hồi phục theo thời gian
                            // truyện và chuyển sang bất tỉnh khi máu cạn (NHAT-KY 169). Đặt
                            // ở đây, không trong `commit_turn`, vì cần `snapshot` để tiến hoá.
                            let (accepted_receipt, accepted_patch) =
                                settle_vitals_for_turn(&snapshot, &accepted_receipt, &accepted_patch)
                                    .unwrap_or((accepted_receipt, accepted_patch));
                            return commit_turn(
                                conn,
                                &ctx,
                                &fingerprint,
                                &validated,
                                &accepted_receipt,
                                &accepted_patch,
                                &proposal,
                                &turn_timeline_events,
                                progress.as_ref(),
                            );
                        }
                        VerificationResult::RejectedWithFeedback(feedback) => {
                            if loop_ctrl.current_round() >= MAX_ROUNDS {
                                return TurnBackendOutcome::Failed {
                                    error: UserFacingError::engine(format!(
                                        "Kiểm chứng thất bại: {}",
                                        feedback
                                    )),
                                    recoverable_input: ctx.text_original,
                                };
                            }
                            messages.push(ChatMessage::assistant(raw_resp.content));
                            messages.push(final_result_repair_message(
                                &format!("Kết quả bị từ chối do vi phạm quy tắc:\n{feedback}"),
                                ctx.request_id.as_str(),
                                &loop_flag,
                                snapshot.revision.as_u64(),
                                authority_elapsed_ms,
                                turn_band,
                            ));
                            if let Err(e) = loop_ctrl.advance_round() {
                                return loop_failure(e.to_string(), &ctx);
                            }
                        }
                    }
                }
            }
        }

        TurnBackendOutcome::Failed {
            error: UserFacingError::engine(format!(
                "AI đã dùng hết {MAX_ROUNDS} vòng của lượt này mà chưa chốt được kết quả, nên \
                 lượt không được commit (chưa có gì thay đổi trong truyện). Hãy gửi lại hành \
                 động ngắn hơn và cụ thể hơn — ví dụ nêu rõ đi tới đâu, đánh ai, dùng vật phẩm \
                 nào — hoặc thử lại sau một chút."
            )),
            recoverable_input: ctx.text_original,
        }
        }
        .await;

        // Đóng attempt journal đúng một lần cho mọi nhánh thoát.
        if let Some(aid) = attempt_id.as_deref() {
            let now = chrono_now_iso();
            let (status, code, message, revision) = match &outcome {
                TurnBackendOutcome::Committed(view) => (
                    AttemptStatus::Committed,
                    None,
                    None,
                    Some(view.revision.as_u64()),
                ),
                TurnBackendOutcome::Auxiliary { .. } => {
                    (AttemptStatus::Completed, None, None, None)
                }
                TurnBackendOutcome::Cancelled => (AttemptStatus::Cancelled, None, None, None),
                TurnBackendOutcome::Failed { error, .. } => (
                    AttemptStatus::Failed,
                    Some(error.code.as_str()),
                    Some(error.message.as_str()),
                    None,
                ),
            };
            let _ = finish_attempt(conn, aid, status, code, message, revision, &now);
        }

        outcome
    }
}

/// Mẫu `final_result` **đầy đủ mọi trường bắt buộc**, dựng bằng `serde_json`.
///
/// Model thật từng lược mất `blocks`, `action_result.status`, và đặt
/// `elapsed_game_ms` (vốn thuộc `proposed_outcomes`) vào `action_result` — mỗi vòng sửa
/// chỉ được báo **một** trường thiếu nên đốt hết 6 vòng mà không tới đích (NHAT-KY 109).
/// Mẫu này đi kèm mọi thông điệp sửa và luật 5 của system prompt.
///
/// Số block và số ký tự mỗi block **lấy từ chính sách**, không viết tay: model bám vào
/// con số nó thấy trong mẫu, không bám vào câu "hãy viết 12 block" (NHAT-KY 114/119).
/// Vì mặc định đã hạ về [`crate::policy::NarrativeLength::Short`] (NHAT-KY 142), mẫu
/// mặc định là **một lượt nối tiếp 5 block**: phản ứng → thoại → cái giá → điều suy ra →
/// móc nối lượt sau. Trước đây mẫu 12 block khiến model coi mỗi lượt là một chương và
/// kể lại từ đầu — đúng lỗi người chơi phàn nàn. Mẫu cũng **không** có block `scene`
/// đứng đầu: đó là thứ khiến lượt nào cũng mở bằng một bản tin thời tiết tả lại đúng cái
/// sân cũ (NHAT-KY 145).
///
/// `elapsed_game_ms` là **số của lượt này do Rust chốt**, không phải ví dụ minh hoạ. Mẫu
/// từng ghi cứng `60000` và model chép đúng con số đó ở mọi lượt, kể cả lượt thuần kể
/// chuyện có thẩm quyền 0 ms — `FinalVerifier` bước 7 từ chối, model sửa mù ba vòng
/// (600000 → 300000 → 60000) rồi chết cả lượt (NHAT-KY 147).
pub(crate) fn final_result_schema_example(
    request_id: &str,
    loop_flag: &str,
    base_revision: u64,
    elapsed_game_ms: u64,
) -> serde_json::Value {
    let length = crate::policy::NarrativeLength::default();
    let bc = length.block_target_chars();
    serde_json::json!({
        "protocol_version": 2,
        "type": "final_result",
        "request_id": request_id,
        "loop_flag": loop_flag,
        "base_revision": base_revision,
        "blocks": schema_blocks(bc, length.min_blocks()),
        "action_result": {"status": "success", "summary": "<MỘT câu cho cả lượt: kết quả cụ thể là gì VÀ cái giá đã trả là gì — không phải tóm tắt từng block, không phải nhận xét chung chung>"},
        "plan": {
            "goal": "<mục tiêu một câu>",
            "nodes": [{
                "id": "n1",
                "actor_id": "<actor_id>",
                "intent": {"type": "move", "to_location_id": "<location_id>"},
                "depends_on": []
            }]
        },
        "proposed_outcomes": {
            "elapsed_game_ms": elapsed_game_ms,
            "nodes": [{"plan_node_id": "n1", "status": "success"}]
        },
        "state_updates": [],
        "entities": [],
        "scene_updates": {},
        "memory_updates": {"facts": [], "claims": [], "beliefs": []},
        "cited_files": [],
        "simulation_receipt_id": null,
        "suggested_actions": []
    })
}

/// Sinh danh sách block mẫu, cắt về đúng `take` block và đánh số lại `b1..bN`.
///
/// Mười hai mảnh mẫu xếp theo mạch truyện dài; lượt nối tiếp chỉ giữ những mảnh cần
/// cho một hơi ngắn — phản ứng với hành động vừa gõ, thoại, **cái giá**, điều suy ra, và
/// móc nối lượt sau — để mẫu ngắn không mất thoại hoặc mất chỗ mở cho lượt kế.
///
/// Mẫu **cố ý không mở bằng `scene`**: xem ghi chú ở `SHORT_PICKS`.
fn schema_blocks(bc: usize, take: usize) -> Vec<serde_json::Value> {
    // Dải độ dài **khác nhau** cho từng loại block.
    //
    // Bản trước in `~{bs} câu, ~{bc} ký tự` giống hệt nhau ở cả 5 block mẫu. Mẫu là thứ
    // model chép nhiều nhất, nên lượt thật ra 5 block đều ~400 ký tự: câu nào cũng dài
    // bằng nhau, đọc thành văn bản hành chính. Hai bên QA độc lập cùng đo được tỉ lệ câu
    // dài/ngắn chỉ 1,5–1,8× ở 17/30 lượt. Chia dải theo **chức năng** của block — thoại
    // và nội tâm ngắn, hành động có hậu quả dài — thì nhịp câu so le ngay từ mẫu.
    let band = |num: usize, den: usize| -> (usize, usize) {
        let chars = (bc * num / den).max(1);
        (
            chars,
            (chars / crate::policy::narrative_length::AVG_SENTENCE_CHARS).max(2),
        )
    };
    const SHORT_BAND: (usize, usize) = (1, 2);
    const MID_BAND: (usize, usize) = (1, 1);
    const LONG_BAND: (usize, usize) = (3, 2);
    let block = |kind: &str, speaker: bool, (num, den): (usize, usize), text: String| {
        let (bc_band, bs_band) = band(num, den);
        let mut m = serde_json::Map::new();
        m.insert("kind".into(), kind.into());
        if speaker {
            m.insert("speaker_id".into(), "<actor_id của người nói>".into());
        }
        m.insert(
            "text".into(),
            format!("<~{bs_band} câu, ~{bc_band} ký tự{text}>").into(),
        );
        m.insert("reader_visibility".into(), "player_scene".into());
        m.insert(
            "known_by_entity_ids".into(),
            if speaker {
                serde_json::json!(["<actor_id>", "<actor_id của người nói nếu khác>"])
            } else {
                serde_json::json!(["<actor_id>"])
            },
        );
        serde_json::Value::Object(m)
    };
    let all = vec![
        block(
            "action",
            false,
            LONG_BAND,
            ": hành động người chơi vừa gõ diễn ra NGAY, phản ứng đầu tiên của người xung quanh — cục diện phải khác đi so với trước lượt này".to_string(),
        ),
        block(
            "dialogue",
            true,
            SHORT_BAND,
            " thoại có nội dung: điều người nói muốn đạt được, thái độ, cách xưng hô hợp bối cảnh".to_string(),
        ),
        block(
            "thought",
            false,
            SHORT_BAND,
            " nội tâm nhân vật chính ngay sau lời thoại: điều họ nhận ra, cân nhắc, lo lắng — chỉ điều họ thật sự biết".to_string(),
        ),
        block(
            "action",
            false,
            LONG_BAND,
            ": CÁI GIÁ hoặc hậu quả cụ thể của hành động — máu, đau, mất mát, nghi ngờ, kẻ thù mới. Không có hành động nào miễn phí".to_string(),
        ),
        block(
            "inference",
            false,
            MID_BAND,
            ": điều nhân vật suy ra được từ những gì vừa chứng kiến, mở ra hướng đi kế tiếp".to_string(),
        ),
        block(
            "scene",
            false,
            MID_BAND,
            " chuyển cảnh — CẢNH 2: thời gian trôi hoặc địa điểm đổi; câu đầu phải là chuyển động, âm thanh hoặc lời nói, không phải cảnh vật đứng yên".to_string(),
        ),
        block(
            "action",
            false,
            LONG_BAND,
            ": diễn biến ở cảnh mới — nhân vật chính làm gì, ai xuất hiện hoặc điều gì thay đổi".to_string(),
        ),
        block(
            "dialogue",
            true,
            SHORT_BAND,
            " thoại tiếp: đẩy xung đột hoặc hé lộ thông tin mà nhân vật chính được nghe".to_string(),
        ),
        block(
            "action",
            false,
            LONG_BAND,
            ": phản ứng của nhân vật chính và kết quả cụ thể của cảnh này".to_string(),
        ),
        block(
            "thought",
            false,
            MID_BAND,
            " nội tâm: điều nhân vật chính quyết định hoặc e ngại trước bước tiếp theo".to_string(),
        ),
        block(
            "inference",
            false,
            MID_BAND,
            " móc nối sang lượt sau: manh mối, mối nguy, hoặc lựa chọn đang mở ra — kết ở một tình huống đang mở, KHÔNG tự quyết định thay người chơi".to_string(),
        ),
    ];
    // Lượt nối tiếp: phản ứng với hành động vừa gõ → thoại → (chuyển cảnh nếu có) → điều
    // nhân vật quyết → móc nối lượt sau.
    //
    // Mẫu **không mở bằng `scene`**: mẫu là thứ model chép nhiều nhất, mà mỗi lượt đều mở
    // bằng `scene` thì lượt nào cũng thành một bản tin thời tiết tả lại đúng cái sân, cái
    // lu, vệt nắng cũ — người chơi đọc thành "copy của nhau". `scene` vẫn còn trong mẫu
    // nhưng ở vị trí thứ ba và mang nhãn `CẢNH 2`, tức chỉ dùng khi thời gian hoặc địa
    // điểm THẬT SỰ đổi (xem luật trong `narrative_length::instruction_vi`). Bỏ hẳn
    // `scene` khỏi mẫu thì model không còn biết block đó tồn tại và chuyển cảnh biến mất.
    const SHORT_PICKS: [usize; 5] = [0, 1, 3, 5, 10];
    let picked: Vec<serde_json::Value> = if take >= all.len() {
        all
    } else if take == SHORT_PICKS.len() {
        SHORT_PICKS.iter().map(|&i| all[i].clone()).collect()
    } else {
        all.into_iter().take(take.max(1)).collect()
    };
    picked
        .into_iter()
        .enumerate()
        .map(|(i, mut v)| {
            if let Some(m) = v.as_object_mut() {
                let mut ordered = serde_json::Map::new();
                ordered.insert("id".into(), format!("b{}", i + 1).into());
                ordered.extend(std::mem::take(m));
                *m = ordered;
            }
            v
        })
        .collect()
}

/// Ghi chú độ dài dán kèm **mọi** thông điệp nhắc tới `final_result`.
///
/// Mẫu JSON là thứ model chép nhiều nhất; nếu một thông điệp sửa chỉ đưa mẫu một block
/// thì model quay lại đúng một block (cùng cơ chế đã gây NHAT-KY 114). Vì vậy câu nhắc
/// độ dài phải đi cùng mẫu, không chỉ nằm trong system prompt.
///
/// Nhắc thêm luật nối tiếp: mẫu chỉ cho thấy **hình dạng**, còn điều dễ hỏng nhất là
/// model kể lại từ đầu để đủ số ký tự (NHAT-KY 142).
fn narrative_length_note() -> String {
    let length = crate::policy::NarrativeLength::default();
    format!(
        "\n\n{} Mẫu trên chỉ là hình dạng; lượt thật là {}+ block và phải kể phần xảy ra \
         NGAY SAU câu vừa rồi — không kể lại bối cảnh, không tóm tắt các lượt trước.",
        length.instruction_vi(),
        length.min_blocks()
    )
}

/// Dựng thông điệp sửa `final_result`: nêu lỗi **và** trao mẫu đầy đủ để model không
/// phải đoán từng trường qua nhiều vòng.
///
/// `elapsed_game_ms` là mốc Rust đang giữ cho lượt này. Câu chữ quanh nó **phải** khớp
/// chế độ đang chạy, nếu không model bị dặn hai điều trái nhau:
///
/// - `band = None`: Rust đã mô phỏng ra mốc thật ⇒ model chỉ được chép đúng số đó
///   (NHAT-KY 147).
/// - `band = Some(_)`: Rust không mô phỏng được ⇒ model **chọn** số trong dải và Rust kẹp
///   biên. Nếu vẫn bắt "chép đúng con số này" thì mọi lượt kể chuyện đều bị bước 7 của
///   `FinalVerifier` từ chối và lượt chết sau 6 vòng sửa (NHAT-KY 181).
fn final_result_repair_message(
    feedback: &str,
    request_id: &str,
    loop_flag: &str,
    base_revision: u64,
    elapsed_game_ms: u64,
    band: Option<crate::domain::turn_elapsed_band::ElapsedBand>,
) -> ChatMessage {
    let example =
        final_result_schema_example(request_id, loop_flag, base_revision, elapsed_game_ms);
    let elapsed_clause = match band {
        None => format!(
            "`proposed_outcomes.elapsed_game_ms` BẮT BUỘC bằng {elapsed_game_ms} cho lượt \
             này (Rust đã chốt thời gian game; chép đúng con số này, không tự nghĩ ra số \
             khác).\n"
        ),
        Some(band) => format!(
            "`proposed_outcomes.elapsed_game_ms` do ngươi TỰ CHỌN theo độ dài lời kể trong \
             dải {}; không chắc thì để {elapsed_game_ms} (mốc mặc định của dải). Rust kẹp \
             biên chứ KHÔNG từ chối vì con số này, nên đừng sửa lời kể chỉ để khớp số.\n",
            band.describe_vi()
        ),
    };
    ChatMessage::user(format!(
        "{feedback}\n\
         BẮT BUỘC có đủ các khoá sau ở cấp gốc: protocol_version, type, request_id, \
         loop_flag, base_revision, blocks, action_result, plan, proposed_outcomes, \
         state_updates, entities, scene_updates, memory_updates, \
         cited_files, simulation_receipt_id, suggested_actions. \
         Mỗi khoá xuất hiện ĐÚNG MỘT LẦN trong object — `type` và `loop_flag` chỉ đứng \
         ngay sau `protocol_version` ở ĐẦU object, KHÔNG viết lại chúng ở cuối.\n\
         `action_result` chỉ có đúng hai khoá `status` và `summary` — mốc thời gian \
         `elapsed_game_ms` thuộc `proposed_outcomes`, KHÔNG thuộc `action_result`.\n\
         {elapsed_clause}\
         Mẫu đầy đủ (chỉ thay nội dung trong `<...>` và số liệu cho đúng lượt này):\n{example}{note}",
        note = narrative_length_note()
    ))
}

/// Chọn dải thời gian cho lượt đang chốt.
///
/// Thứ tự xét phản ánh **nguồn đáng tin giảm dần**: resolver tất định > kế hoạch đã duyệt
/// có mô phỏng thật > kế hoạch đã duyệt nhưng đóng băng đồng hồ > tường thuật thuần.
/// `None` nghĩa là con số đã đúng và không được kẹp — kẹp một mốc thật sẽ bóp méo mô
/// phỏng (ví dụ `cultivate` 10 ngày bị hạ còn 8 giờ).
fn elapsed_band_for_turn(
    had_approved_authority: bool,
    approved_plan_froze_clock: bool,
    approved_band: Option<crate::domain::turn_elapsed_band::ElapsedBand>,
    deterministic_authority: bool,
) -> Option<crate::domain::turn_elapsed_band::ElapsedBand> {
    if had_approved_authority && !approved_plan_froze_clock {
        // Kế hoạch đã duyệt sinh ra mốc thời gian thật.
        return None;
    }
    if had_approved_authority {
        // Đồng hồ đóng băng: receipt/patch đang giữ mốc mặc định của tường thuật, nên dải
        // của kế hoạch là biên đúng.
        return Some(approved_band.unwrap_or(crate::domain::turn_elapsed_band::NARRATIVE_BAND));
    }
    if deterministic_authority {
        // Router đã resolve tất định: receipt là sự thật cơ học.
        return None;
    }
    Some(crate::domain::turn_elapsed_band::NARRATIVE_BAND)
}

/// Dựng thông điệp yêu cầu `need_simulation` kèm một mẫu JSON **điền sẵn**
/// `request_id`, `loop_flag` và `reason` thật của lượt này.
///
/// Mẫu được dựng bằng `serde_json` chứ không nối chuỗi tay: `reason` do router sinh
/// có thể chứa dấu ngoặc kép; nối tay sẽ tạo ra JSON hỏng ngay trong chỉ dẫn.
/// `plan.nodes` cố ý có một node mẫu vì `PlanGraph::validate` từ chối kế hoạch rỗng.
fn need_simulation_instruction(reason: &str, request_id: &str, loop_flag: &str) -> ChatMessage {
    let example = serde_json::json!({
        "protocol_version": 2,
        "type": "need_simulation",
        "request_id": request_id,
        "loop_flag": loop_flag,
        "plan": {
            "goal": "<mục tiêu một câu>",
            "nodes": [{
                "id": "n1",
                "actor_id": "<id nhân vật hành động>",
                "intent": {"type": "move", "to_location_id": "<một địa điểm trong LỐI ĐI KẾT NỐI>"},
                "depends_on": []
            }]
        },
        "reason": reason,
    });
    ChatMessage::user(format!(
        "[HỆ THỐNG] Lượt này KHÔNG có hiệu ứng tất định nào được Rust cho phép. \
         Nhân vật không di chuyển, không tiêu hao vật phẩm, không đổi chỉ số.\n\
         Bạn PHẢI trả đúng một JSON `need_simulation` với lý do: {reason}\n\
         Giữ nguyên `request_id` và `loop_flag` như mẫu — `loop_flag` không đổi trong \
         lượt này; `plan.nodes` KHÔNG được rỗng \
         và mỗi node phải mang một intent cụ thể trong danh sách này (đúng chữ, đúng \
         trường của biến thể) mà Rust mô phỏng được: {tags}. \
         Model từng gửi `practice` — intent đó KHÔNG tồn tại; tịnh khí dùng `cultivate`, \
         đột phá dùng `attempt_breakthrough`. Mẫu đầy đủ:\n{example}",
        tags = crate::domain::action::action_intent_wire_tags_vi(),
    ))
}

/// Thông điệp sửa kế hoạch khi model dùng tên hiển thị thay vì ID.
///
/// Kèm danh sách ID thật của **toàn bộ** actor và địa điểm trong snapshot (không chỉ
/// lối đi kề) để model có đủ dữ kiện gửi lại một kế hoạch dựng được.
fn plan_reference_repair_message(
    err: &SimulationRequestError,
    snapshot: &crate::domain::world::WorldSnapshot,
    request_id: &str,
    loop_flag: &str,
) -> String {
    let actors: Vec<String> = snapshot
        .characters
        .values()
        .map(|c| format!("{} = {}", c.id.as_str(), c.name))
        .collect();
    let locations: Vec<String> = snapshot
        .locations
        .values()
        .map(|l| format!("{} = {}", l.id.as_str(), l.name))
        .collect();
    // Mẫu điền sẵn cờ vòng mới: model từng gửi lại đúng kế hoạch nhưng lược mất
    // `type`/envelope, biến lỗi ID thành lỗi JSON vô ích.
    // NHAT-KY 115: mẫu cũ có thêm `"detail"` cho node `move`, nhưng `ActionIntent::Move`
    // chỉ có `to_location_id`. `detail` bị `serde` bỏ qua im lặng nên model tưởng đã
    // đúng mà vẫn sai — mẫu phải khớp **chính xác** biến thể sẽ được deserialize.
    //
    // Mẫu phải cùng **loại intent** với trường sai: sửa `target_id` bằng một node `move`
    // thì model lại gửi thiếu `target_id` (NHAT-KY 134).
    let wrong_field = err_reference_field(err);
    let intent = match wrong_field {
        "target_id" => {
            serde_json::json!({"type": "interact", "target_id": "<ACTOR_ID của nhân vật cùng địa điểm>"})
        }
        _ => serde_json::json!({"type": "move", "to_location_id": "<LOCATION_ID trong lối đi kề>"}),
    };
    let example = serde_json::json!({
        "protocol_version": 2,
        "type": "need_simulation",
        "request_id": request_id,
        "loop_flag": loop_flag,
        "plan": {
            "goal": "<giữ nguyên mục tiêu>",
            "nodes": [{
                "id": "n1",
                "actor_id": snapshot.player_character_id.as_str(),
                "intent": intent,
                "depends_on": []
            }]
        },
        "reason": "<giữ nguyên lý do>"
    });
    // `target_id` chỉ nhận id **nhân vật**: model hay nhét id địa điểm vào đó
    // (`interact` với `loc_1`) nên phải nói rõ, nếu không vòng sửa sẽ lặp lại y lỗi cũ.
    format!(
        "Kế hoạch vừa gửi không dựng được: {err}.\n\
         `{field}` phải là một ID trong danh sách dưới đây, KHÔNG phải tên hiển thị.\n\
         ACTOR_ID hợp lệ (dùng cho `actor_id` và `interact`/`attack`.`target_id`): {actors}\n\
         LOCATION_ID hợp lệ (chỉ dùng cho `to_location_id`): {locations}\n\
         Hãy gửi lại đúng một JSON `need_simulation` đầy đủ theo mẫu này, chỉ thay \
         `{field}` sai bằng ID ở trên và giữ nguyên `plan.goal`, `reason`:\n{example}",
        field = err_reference_field(err),
        actors = actors.join("; "),
        locations = locations.join("; "),
    )
}

/// Thông điệp sửa khi node mang `intent` không deserialize được thành [`ActionIntent`].
///
/// Model thật gửi `{"type":"practice"}` — một biến thể **không tồn tại** — vì hai câu
/// prompt cũ tự gợi ý nó (NHAT-KY 136). Prompt đã được sửa để đọc danh sách nhãn từ
/// `ACTION_INTENT_WIRE_TAGS`; thông điệp này là lưới thứ hai: nêu đúng node, liệt kê
/// nhãn hợp lệ sinh từ enum, và trao mẫu `need_simulation` đầy đủ với cờ của vòng sau.
fn plan_intent_repair_message(
    err: &SimulationRequestError,
    request_id: &str,
    loop_flag: &str,
) -> String {
    let node = err.invalid_intent_node().unwrap_or("n1");
    // Mẫu dùng `cultivate` (có `duration_ms`) — đúng biến thể model hay nhắm tới khi nói
    // "tu luyện", và khớp **chính xác** hình dạng sẽ được deserialize.
    let example = serde_json::json!({
        "protocol_version": 2,
        "type": "need_simulation",
        "request_id": request_id,
        "loop_flag": loop_flag,
        "plan": {
            "goal": "<giữ nguyên mục tiêu>",
            "nodes": [{
                "id": node,
                "actor_id": "<ACTOR_ID của nhân vật hành động>",
                "intent": {"type": "cultivate", "duration_ms": 3600000},
                "depends_on": []
            }]
        },
        "reason": "<giữ nguyên lý do>"
    });
    format!(
        "Kế hoạch vừa gửi không dựng được: {err}.\n\
         Trường `intent.type` của node `{node}` phải là MỘT trong các nhãn sau (đúng chữ): \
         {tags}.\n\
         KHÔNG có intent `practice`: tịnh khí dùng `cultivate` (bắt buộc kèm `duration_ms` \
         tính bằng mili giây), đột phá dùng `attempt_breakthrough` (không kèm trường nào), \
         nghỉ ngơi dùng `rest` (kèm `duration_ms`).\n\
         Hãy gửi lại đúng một JSON `need_simulation` đầy đủ theo mẫu này, chỉ thay \
         `intent` hỏng bằng một biến thể ở trên và giữ nguyên `plan.goal`, `reason`:\n{example}",
        tags = crate::domain::action::action_intent_wire_tags_vi(),
    )
}

/// Tên trường cần sửa, dùng cho thông điệp sửa kế hoạch.
fn err_reference_field(err: &SimulationRequestError) -> &'static str {
    match err {
        SimulationRequestError::UnknownReference { kind, .. } => kind.field_vi(),
        _ => "ID",
    }
}

/// Mô tả mọi hiệu lực Rust sẽ ghi, dưới dạng JSON `state_updates` mẫu, để model
/// đề xuất khớp 1-1 với thẩm quyền (verifier từ chối khi thiếu/thừa). Chỉ dữ kiện,
/// không hé lời văn.
/// Duyệt lại **toàn cảnh** một lượt đã được `FinalVerifier` chấp nhận (S3b).
///
/// Vì sao cần: `FinalVerifier` chỉ đối chiếu phần **cơ học** (hiệu lực khớp thẩm quyền,
/// phủ kín `plan.nodes`, echo `elapsed_game_ms`). Nó không — và không thể — nói gì về
/// **mạch truyện**: model vẫn có thể mở lại bối cảnh đã kể, tự tóm tắt cả chương thay vì
/// kể tiếp, hoặc bỏ qua rào cản mà Thiên Đạo vừa dựng. Đọc lại cả lượt bằng chính ngữ
/// cảnh đã dựng là cách duy nhất phát hiện lỗi đó trước khi người chơi thấy.
///
/// Trả `None` khi **bất kỳ** bước nào không đạt — mạng, parse, hay kiểm chứng lại. Lượt đã
/// hợp lệ không bao giờ mất vì một lời gọi tối ưu.
#[allow(clippy::too_many_arguments)]
async fn self_review_pass(
    ai_provider: Arc<dyn AiProvider>,
    messages: &[ChatMessage],
    accepted_raw: &str,
    accepted_receipt: &CanonicalReceipt,
    accepted_patch: &CanonicalPatch,
    accepted_proposal: &crate::ai::protocol::FinalResultProposal,
    base_revision: u64,
    loop_flag: &str,
    output_cap_tokens: u32,
    cancel: CancellationToken,
) -> Option<(
    CanonicalReceipt,
    CanonicalPatch,
    crate::ai::protocol::FinalResultProposal,
)> {
    let mut working_messages: Vec<ChatMessage> = messages.to_vec();
    let mut current_raw = accepted_raw.to_string();
    let mut current_receipt = accepted_receipt.clone();
    let mut current_patch = accepted_patch.clone();
    let mut current_proposal = accepted_proposal.clone();
    let mut improved = false;

    for _ in 0..crate::policy::limits::MAX_REVIEW_ROUNDS {
        let mut review_messages = working_messages.clone();
        review_messages.push(ChatMessage::assistant(current_raw.clone()));
        review_messages.push(review_pass_message(
            &current_proposal,
            &current_receipt,
            base_revision,
            loop_flag,
        ));

        let raw = ai_provider
            .generate(
                AgentRequest {
                    messages: review_messages.clone(),
                    temperature: Some(0.7),
                    max_tokens: Some(output_cap_tokens),
                    model: None,
                    response_format: None,
                },
                None,
                cancel.clone(),
            )
            .await
            .ok()?;

        let revised = match parse_strict_json(&raw.content) {
            Ok(AgentWireMessage::FinalResult(p)) => p,
            // Lượt duyệt không trả `final_result` ⇒ coi như nó không có ý kiến gì.
            Ok(_) => break,
            Err(_) => break,
        };

        // Model phải giữ nguyên định danh lượt — nếu không đây là phản hồi lệch lượt.
        if revised.request_id != current_proposal.request_id
            || revised.base_revision != current_proposal.base_revision
        {
            break;
        }

        if pre_verify_check(&revised, &current_receipt).is_some() {
            break;
        }

        // Kiểm chứng lại **cùng** thẩm quyền: bản duyệt lại không được đổi sự thật cơ
        // học, chỉ được kể khác đi. Vi phạm ⇒ giữ bản gốc.
        match FinalVerifier::verify(current_receipt.clone(), current_patch.clone(), &revised) {
            VerificationResult::Accepted { receipt, patch } => {
                improved = true;
                working_messages = review_messages.clone();
                current_raw = raw.content;
                current_receipt = receipt;
                current_patch = patch;
                current_proposal = *revised;
            }
            VerificationResult::RejectedWithFeedback(_) => break,
        }
    }

    if improved {
        Some((current_receipt, current_patch, current_proposal))
    } else {
        None
    }
}

/// Thông điệp yêu cầu model tự soát lại cả lượt.
///
/// Cố ý **không** kèm mẫu `final_result` điền sẵn: model sẽ chép nguyên mẫu và trả về
/// một kết quả y hệt bản cũ, biến lượt duyệt thành lời gọi vô ích (đúng lỗi
/// `elapsed_game_ms` ở NHAT-KY 147). Chỉ nêu ràng buộc bất biến và danh sách tự soát.
fn review_pass_message(
    proposal: &crate::ai::protocol::FinalResultProposal,
    receipt: &CanonicalReceipt,
    base_revision: u64,
    loop_flag: &str,
) -> ChatMessage {
    let effects = describe_authority(&receipt.effects);
    ChatMessage::user(format!(
        "DUYỆT LẠI TOÀN CẢNH — bản `final_result` vừa rồi đã qua kiểm chứng cơ học và \
         sẽ được ghi vào sổ. Trước khi ghi, đọc lại **toàn bộ** lượt và tự soát.\n\
         \n\
         BẤT BIẾN (không được đổi): `request_id` = `{}`, `base_revision` = {}, `loop_flag` \
         = `{}`. Sự thật cơ học của lượt này Rust đã chốt:\n\
         - `action_result.status` = `{}`\n\
         - `action_result.summary` = `{}`\n\
         - `proposed_outcomes.elapsed_game_ms` = {}\n\
         - hiệu lực: {}\n\
         Những con số và hiệu lực trên KHÔNG phải ý kiến — chép lại y nguyên. Nếu kể khác \
         đi thì phải vẫn khớp đúng chúng; lệch là mất cả lượt.\n\
         \n\
         TỰ SOÁT (nếu sai, sửa ngay trong lần trả này):\n\
         1. LIỀN MẠCH: mở đầu phải tiếp đúng câu cuối của lượt trước — không nhắc lại bối \
         cảnh đã kể, không tóm tắt các lượt trước, không kể lại từ đầu.\n\
         2. DUY NHẤT: chỉ kể phần xảy ra NGAY SAU hành động của người chơi ở lượt này.\n\
         3. HẬU QUẢ: mỗi hành động phải để lại dấu vết cụ thể — Thiên Đạo không dung túng. \
         Làm điều liều lĩnh thì phải trả giá ngay trong lượt này, không hứa hẹn ở lượt sau.\n\
         4. KHÔNG BỊA: không thêm sự kiện, nhân vật, vật phẩm hay con số không suy ra được \
         từ ngữ cảnh.\n\
         5. PHỦ KÍN: mỗi node trong `plan.nodes` phải có đúng một mục tương ứng trong \
         `proposed_outcomes.nodes` và `state_updates`; không thừa, không thiếu.\n\
         6. TRI THỨC: chỉ dùng cái nhân vật biết được theo phạm vi tri thức đã truy hồi; \
         không để nhân vật biết chuyện người chơi chưa từng chứng kiến.\n\
         7. NHỊP: độ dài và số block đúng như yêu cầu độ dài chương; không rút ngắn thành \
         tóm tắt.\n\
         8. KHÔNG LẶP: nếu câu chữ trùng ý với đoạn mở đầu lượt trước, viết lại cho khác.\n\
          9. CHỈ SỐ: lượt này có làm thay đổi `hp`/`qi`/`stamina` của nhân vật không? Nếu \
          CÓ, phần lời kể phải nói rõ mất/được bao nhiêu và vì sao, khớp đúng con số ở \
          `state_updates` — không mô tả mất máu mà `state_updates` không có, và ngược lại. \
          Nếu KHÔNG, đừng viết câu nào ngụ ý chỉ số vừa đổi.\n\
         \n\
          Nếu bản vừa rồi đã đúng cả 9 điểm, trả lại nó **nguyên vẹn** (cùng \
         `request_id`/`base_revision`/`loop_flag`). Nếu sai, trả bản đã sửa — vẫn đủ mọi \
         khoá của `final_result`, vẫn khớp đúng các sự thật cơ học ở trên.{}",
        proposal.request_id.as_str(),
        base_revision,
        loop_flag,
        proposal.action_result.status,
        proposal.action_result.summary,
        proposal.proposed_outcomes.elapsed_game_ms,
        if effects.is_empty() {
            "không có (lượt kể chuyện thuần)".to_string()
        } else {
            effects.trim_start().to_string()
        },
        narrative_length_note()
    ))
}

fn describe_authority(effects: &[ResolvedEffect]) -> String {
    if effects.is_empty() {
        return String::new();
    }
    let items: Vec<serde_json::Value> = effects
        .iter()
        .filter_map(|eff| describe_effect_for_model(&eff.atom))
        .map(|mut v| {
            if let Some(obj) = v.as_object_mut() {
                obj.insert("source_plan_node_id".to_string(), serde_json::json!("n1"));
            }
            v
        })
        .collect();
    format!(
        " Lượt này Rust sẽ ghi đúng các mục trong `state_updates` sau (không thêm, không bớt): {}{}",
        serde_json::Value::Array(items),
        describe_promotions(effects)
    )
}

/// Câu **tường thuật** sự kiện đột phá, tách hẳn khỏi mảng `state_updates`.
///
/// Vì sao phải tách: `CultivationAdvance` là `is_writer_internal`, nên
/// `describe_effect_for_model` trả `None` và nó không có mặt trong mảng mẫu — đúng cho
/// phần **đối chiếu** (model không được nhắc lại), nhưng sai cho phần **lời kể**: model
/// chỉ thấy `cultivation_progress` bị trừ và trần máu tăng, không biết mình vừa lên
/// tầng, nên kể cú đột phá như chuyện còn ở tương lai — "chỉ vài đêm nữa là chạm tới
/// ngưỡng đột phá tầng hai" trong khi state đã `stage 2` (NHAT-KY 135). Nối câu này
/// **sau** mảng mới an toàn: mọi mục thêm vào mảng đều bị `final_verifier` khớp 1-1 và
/// mục thừa làm trượt multiset ⇒ hỏng lượt.
fn describe_promotions(effects: &[ResolvedEffect]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for eff in effects {
        let EffectAtom::CultivationAdvance {
            character,
            realm_id,
            stage,
            progress_after,
            ..
        } = &eff.atom
        else {
            continue;
        };
        // Bậc thang không có trần: luôn có cấp kế, nên ngưỡng chính là yêu cầu của cấp
        // vừa đạt.
        let threshold = level_curve::need(*stage);
        // Cảnh giới + tầng phải suy từ bảng, không in `realm_name` trần: atom chỉ mang tên
        // cảnh giới ("Luyện Khí"), thiếu tầng thì model kể "lên Luyện Khí" trong khi
        // người chơi thấy "Luyện Khí tầng 5" và mất mạch truyện.
        let label = realm_table::label_for_realm_id(realm_id, *stage);
        lines.push(format!(
            "ĐỘT PHÁ ĐÃ XẢY RA trong lượt này: {} lên {label} (cấp tu luyện {stage}), tiến \
             độ sau đột phá {progress_after} (ngưỡng cấp kế: {threshold}). Kể nó như chuyện \
             **đã xong** — không được viết rằng nhân vật còn phải chờ thêm đêm/tháng nữa mới \
             chạm ngưỡng, cũng không mô tả việc lên cấp như còn ở tương lai.",
            character.as_str()
        ));
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!(" {}", lines.join(" "))
    }
}

/// Giải mã hash SHA-256 dạng hex (64 ký tự) thành 32 byte. Không có helper dùng chung
/// trong crate nên engine tự giải mã tại chỗ khi khóa `locked_plan_hash`.
fn hex32(hex_str: &str) -> Option<[u8; 32]> {
    if hex_str.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let bytes = hex_str.as_bytes();
    for (index, slot) in out.iter_mut().enumerate() {
        let hi = (bytes[index * 2] as char).to_digit(16)?;
        let lo = (bytes[index * 2 + 1] as char).to_digit(16)?;
        *slot = u8::try_from(hi * 16 + lo).ok()?;
    }
    Some(out)
}

/// Mô tả thẩm quyền đã được người chơi duyệt, giữ nguyên `source_plan_node_id` thật của
/// từng node (khác `describe_authority` vốn chỉ có một node `n1`).
fn describe_approved_authority(effects: &[ResolvedEffect]) -> String {
    if effects.is_empty() {
        return "[]".to_string();
    }
    let items: Vec<serde_json::Value> = effects
        .iter()
        .filter_map(|eff| {
            let mut value = describe_effect_for_model(&eff.atom)?;
            if let (Some(obj), EffectCause::PlanNode(node_id)) = (value.as_object_mut(), &eff.cause)
            {
                obj.insert(
                    "source_plan_node_id".to_string(),
                    serde_json::json!(node_id.as_str()),
                );
            }
            Some(value)
        })
        .collect();
    serde_json::Value::Array(items).to_string()
}

/// Dựng một `state_update` **đúng schema wire** (`ProposedStateUpdate`) từ effect atom.
///
/// Bất biến: hình dạng phát ra đây phải deserialize được thành `ProposedStateUpdate`.
/// Trước NHAT-KY 113 hàm này phát `move_character` **thiếu** `from_location_id` (khoá
/// bắt buộc khi đó) và phát các khoá `*_id` không tồn tại trong wire type, nên prompt
/// "dạy" model một schema không tồn tại: mọi lượt đều bị verifier/minh hoạ prompt bác
/// bỏ. Model chỉ được nhìn thấy đúng thứ nó phải gửi lại.
///
/// Trả `None` cho atom do Rust tự sinh (`is_writer_internal`): model không đề xuất
/// chúng, nên không được đưa vào mẫu `state_updates`.
fn describe_effect_for_model(atom: &EffectAtom) -> Option<serde_json::Value> {
    use serde_json::json;
    Some(match atom {
        EffectAtom::MoveCharacter {
            actor, to_location, ..
        } => json!({
            "type": "move_character",
            "character_id": actor.as_str(),
            "to_location_id": to_location.as_str(),
            "from_location_id": null,
        }),
        EffectAtom::GrantItem {
            owner,
            item_def,
            qty,
        } => json!({
            "type": "grant_item",
            "owner_id": owner.as_str(),
            "item_definition_id": item_def.as_str(),
            "quantity": qty,
        }),
        EffectAtom::ConsumeItem {
            owner,
            item_def,
            qty,
        } => json!({
            "type": "consume_item",
            "owner_id": owner.as_str(),
            "item_definition_id": item_def.as_str(),
            "quantity": qty,
        }),
        // Chuyển tiền với quỹ hệ thống là hạch toán nội bộ (writer tự ghi) — không phải
        // đề xuất. Chỉ giao dịch giữa hai chủ thể thật mới buộc model lặp lại.
        EffectAtom::TransferCurrency { .. } if crate::domain::outcome::is_writer_internal(atom) => {
            return None;
        }
        EffectAtom::TransferCurrency {
            from,
            to,
            currency,
            amount,
        } => json!({
            "type": "transfer_currency",
            "from_id": from.as_str(),
            "to_id": to.as_str(),
            "currency": currency,
            "amount": amount,
        }),
        EffectAtom::QuestProgress {
            quest_id,
            state,
            step,
        } => json!({
            "type": "quest_progress",
            "quest_id": quest_id,
            "state": state.as_str(),
            "step": step,
        }),
        EffectAtom::RelationshipChange {
            owner,
            target,
            affinity_applied,
            trust_applied,
            ..
        } => json!({
            "type": "relationship_change",
            "owner_id": owner.as_str(),
            "target_id": target.as_str(),
            "affinity_delta": affinity_applied,
            "trust_delta": trust_applied,
        }),
        EffectAtom::StatDelta(d) => json!({
            "type": "stat_delta",
            "character_id": d.target.as_str(),
            "stat": d.stat,
            "delta": d.applied_delta,
        }),
        EffectAtom::ApplyEffect {
            target,
            effect_def_id,
            tags,
            expires_at_ms,
        } => json!({
            "type": "apply_effect",
            "character_id": target.as_str(),
            "effect_def_id": effect_def_id,
            "tags": tags.iter().map(|t| t.as_wire()).collect::<Vec<_>>(),
            "expires_at_ms": expires_at_ms,
        }),
        // Các loại dưới đây do Rust tự sinh, model không đề xuất; `is_writer_internal`
        // cũng đã loại chúng khỏi đối chiếu multiset. `LifeStateChange`/`VitalRecovery` là
        // chuyện của đồng hồ và của sàn máu — model không được khai (NHAT-KY 169).
        EffectAtom::ActorCreate { .. }
        | EffectAtom::ShopStockDelta { .. }
        | EffectAtom::CultivationAdvance { .. }
        | EffectAtom::LifeStateChange { .. }
        | EffectAtom::VitalRecovery { .. } => return None,
    })
}

/// Lỗi parse JSON kèm **vân tay** để engine đếm được "model lặp lại cùng một lỗi".
///
/// Tách thành struct thay vì bộ ba `(String, String, String)` để chỗ dựng và chỗ dùng
/// không thể lệch thứ tự tham số — một lần hoán vị hai chuỗi là thông điệp sửa sai.
struct ParseDefect {
    /// Mô tả đầy đủ cho người dùng và cho model (kèm phần "sau normalizer" nếu có).
    describe: String,
    /// Gợi ý sửa của lỗi **cuối cùng** — lỗi mà model phải sửa ở vòng sau.
    hint: String,
    /// Vân tay loại lỗi (`duplicate_key:type`, `syntax_error`…), chỉ dùng để đếm.
    signature: String,
}

impl ParseDefect {
    /// `err` là lỗi quyết định gợi ý sửa (sau normalizer, nếu normalizer có chạy).
    fn new(describe: String, err: &StrictJsonError) -> Self {
        Self {
            describe,
            hint: err.repair_hint(),
            signature: err.defect_signature(),
        }
    }
}

fn loop_failure(msg: String, ctx: &TurnExecutionContext) -> TurnBackendOutcome {
    TurnBackendOutcome::Failed {
        error: UserFacingError::engine(format!("Vòng lặp bị dừng: {}", msg)),
        recoverable_input: ctx.text_original.clone(),
    }
}

/// Ước lượng token của toàn bộ transcript sẽ gửi cho model ở vòng kế tiếp.
fn estimate_messages_tokens(messages: &[ChatMessage]) -> u32 {
    messages.iter().fold(0u32, |acc, m| {
        acc.saturating_add(TokenBudgetCalculator::estimate_tokens_vietnamese(
            m.content.as_str(),
        ))
        .saturating_add(4) // overhead role/separator mỗi message
    })
}

fn wire_request_id(msg: &AgentWireMessage) -> Option<&str> {
    match msg {
        AgentWireMessage::NeedFiles { request_id, .. }
        | AgentWireMessage::NeedSimulation { request_id, .. }
        | AgentWireMessage::Clarification { request_id, .. } => Some(request_id.as_str()),
        AgentWireMessage::FinalResult(p) => Some(p.request_id.as_str()),
    }
}

/// Cờ vòng mà model echo lại trong phản hồi (`.plan/22 §11.3`).
fn wire_loop_flag(msg: &AgentWireMessage) -> &str {
    match msg {
        AgentWireMessage::NeedFiles { loop_flag, .. }
        | AgentWireMessage::NeedSimulation { loop_flag, .. }
        | AgentWireMessage::Clarification { loop_flag, .. } => loop_flag,
        AgentWireMessage::FinalResult(p) => p.loop_flag.as_str(),
    }
}

/// Số vòng suy ra từ một `loop_<n>`; `None` nếu không đúng dạng.
fn loop_round_of(flag: &str) -> Option<u32> {
    flag.strip_prefix("loop_")?.parse::<u32>().ok()
}

/// Cờ có **nhỏ hơn hoặc bằng** vòng hiện tại của cùng lượt không.
///
/// Mọi cờ trong khoảng `loop_1..=loop_hiện_tại` đều thuộc lượt này; `request_id` đã
/// được kiểm riêng nên không thể là lượt khác. Model thật từng gửi lại đúng nội dung
/// với cờ của một vòng trước khi bị bắt sửa JSON — đó không phải cờ của lượt khác.
fn earlier_flag_of_this_turn(echoed: &str, current: &str) -> bool {
    matches!(
        (loop_round_of(echoed), loop_round_of(current)),
        (Some(have), Some(now)) if have < now
    )
}

/// Diễn giải vì sao cờ không thuộc lượt này: cờ tương lai hay sai định dạng. Cờ ở
/// vòng trước của **cùng** lượt không còn là lỗi (xem `earlier_flag_of_this_turn`).
fn loop_flag_mismatch_reason(echoed: &str, expected: &str) -> String {
    match (loop_round_of(echoed), loop_round_of(expected)) {
        (Some(have), Some(want)) if have > want => {
            format!("đó là cờ tương lai (vòng {have} > vòng hiện tại {want})")
        }
        _ => "cờ không đúng định dạng loop_<n> của lượt này".to_string(),
    }
}

/// Từ vựng thương tích/tổn hao trong lời kể — dùng để phát hiện lượt "kể là mất máu
/// nhưng `state_updates` không khai gì".
///
/// Chỉ để **nhắc** model khai lại chỉ số; không bao giờ tự bịa delta. Cố ý hẹp: chỉ
/// những từ mà tiếng Việt gần như không dùng cho trạng thái bình thường.
const VITAL_LOSS_CUES: [&str; 12] = [
    "máu",
    "thương",
    "vết thương",
    "trào",
    "đau nhói",
    "choáng",
    "kiệt sức",
    "hộc máu",
    "tổn thương",
    "gục",
    "ngất",
    "cạn kiệt",
];

/// Lượt này có mô tả tổn hao sinh mệnh nhưng Rust không nắm hiệu lực nào ⇒ trả về lời
/// nhắc sửa kèm **mẫu wire thật** của `stat_delta`.
///
/// Đây là câu trả lời cho yêu cầu "round xác minh cuối luôn hỏi có gì thay đổi trạng thái
/// không?": `review_pass_message` mục 9 đã hỏi nhưng không từ chối được, nên lời kể mất
/// máu vẫn commit với `effects: []` và thanh Sinh lực đứng im. Guard này bắt đúng ca đó
/// **một lần** rồi thôi (xem `MAX_SAME_DEFECT_RETRIES`) để không biến lượt kể chuyện
/// bình thường thành vòng lặp sửa vô tận.
fn missing_vitals_feedback(
    proposal: &crate::ai::protocol::FinalResultProposal,
    player: &crate::domain::ids::EntityId,
) -> Option<String> {
    let claims_harm = proposal.blocks.iter().any(|block| {
        // Chỉ xét lời kể thật; `system`/`hypothetical` không phải chuyện vừa xảy ra.
        !matches!(
            block.kind,
            NarrativeBlockKind::System | NarrativeBlockKind::Hypothetical
        ) && block_text_claims_harm(&block.text)
    });
    if !claims_harm {
        return None;
    }
    Some(format!(
        "Lời kể mô tả tổn hao sinh mệnh (máu/thương tích/choáng/kiệt sức) nhưng \
         `state_updates` để trống, nên Rust không có hiệu lực nào để ghi và thanh Sinh lực \
         của người chơi sẽ đứng im — trong khi truyện vừa nói họ bị thương. Hãy khai lại \
         ĐÚNG những gì lời kể thể hiện, mỗi chỉ số một `stat_delta`:\n\
         {{\"type\":\"stat_delta\",\"source_plan_node_id\":\"n1\",\"character_id\":\"{}\",\
         \"stat\":\"hp\",\"delta\":-12}}\n\
         Quy ước: `delta` âm là mất, dương là hồi; chỉ dùng `hp`/`qi`/`stamina`; chỉ khai \
         chỉ số thật sự đổi trong lượt này (Rust tự kẹp trần 60% và sàn 1, nên cứ khai \
         đúng ý định). Nếu lời kể **không** thật sự làm đổi chỉ số nào, hãy sửa lời kể cho \
         khớp — không mô tả mất máu khi không có tổn thất.",
        player.as_str(),
    ))
}

fn block_text_claims_harm(text: &str) -> bool {
    let lowered = text.to_lowercase();
    VITAL_LOSS_CUES.iter().any(|cue| lowered.contains(cue))
}

/// Kiểm tra rẻ trước verifier đầy đủ: plan của AI phải chứa đúng node mà Rust dùng để
/// resolve, và block không được rỗng.
fn pre_verify_check(
    proposal: &crate::ai::protocol::FinalResultProposal,
    receipt: &CanonicalReceipt,
) -> Option<String> {
    if proposal.blocks.is_empty() {
        return Some("final_result không có block tường thuật nào".to_string());
    }
    for block in &proposal.blocks {
        if block.text.trim().is_empty() {
            return Some(format!("Block '{}' có nội dung rỗng", block.id));
        }
    }
    let required_nodes: std::collections::BTreeSet<&PlanNodeId> = receipt
        .effects
        .iter()
        .filter_map(|e| match &e.cause {
            crate::domain::outcome::EffectCause::PlanNode(id) => Some(id),
            _ => None,
        })
        .collect();
    let plan_nodes: std::collections::BTreeSet<&PlanNodeId> =
        proposal.plan.nodes.iter().map(|n| &n.id).collect();
    for node in required_nodes {
        if !plan_nodes.contains(node) {
            return Some(format!(
                "plan của AI thiếu node '{}' mà Rust đã resolve",
                node
            ));
        }
    }
    None
}

/// Biên nhận 0 hiệu lực cho lượt kể chuyện thuần: router không thấy thao tác tất định
/// (`NeedsSimulation`) nhưng AI lại trả `final_result`. Thay vì huỷ lượt, engine commit
/// một bước không đổi trạng thái thế giới — đúng khuôn `resolve_move`'s already-at-
/// destination no-op (`NHAT-KY 134`): 0 hiệu lực, 0 ms, `Informational`.
///
/// `new_revision` phải là `checked_next()` vì `commit_turn_transaction` ghi thẳng
/// `receipt.new_revision` vào `save_meta.revision`; receipt của node dùng
/// `new_revision == base_revision` (không bump), receipt của **lượt** thì phải bump đúng 1.
/// Truy hồi tri thức liên quan tới câu người chơi vừa gõ và trả về danh sách hit.
///
/// Ba bất biến được giữ ở đây:
///
/// * **Không rò rỉ**: dùng [`PerspectiveScope::for_player`] với đúng danh tính người
///   chơi + những NPC đã gặp (có trong snapshot), `allow_rumors = false`.
/// * **Không chặn lượt**: mọi lỗi truy hồi chỉ ghi `warn` và trả rỗng — thiếu RAG thì
///   model kể chuyện kém chính xác hơn, nhưng lượt vẫn phải chạy.
/// * **Rỗng thì im lặng**: trả `Vec::new()` khi câu nhập không có token dùng được, để
///   `describe_hits_for_prompt(&[])` không chèn khối nào vào prompt.
#[allow(clippy::too_many_arguments)]
fn retrieve_knowledge_hits(
    conn: &Connection,
    snapshot: &crate::domain::world::WorldSnapshot,
    validated: &crate::policy::input::ValidatedPlayerInput,
) -> Vec<crate::engine::knowledge::KnowledgeHit> {
    use crate::engine::knowledge::{
        DEFAULT_RETRIEVAL_BUDGET_CHARS, DEFAULT_RETRIEVAL_MAX_HITS, PerspectiveScope,
        RetrievalBudget, retrieve,
    };

    // Câu hỏi/tường thuật của người chơi + nội dung các segment: người chơi có thể gõ
    // hành động ở segment thứ hai, nên chỉ dùng `text_normalized` là thiếu.
    let mut query = validated.text_normalized.clone();
    for segment in &validated.segments {
        if !segment.text.trim().is_empty() {
            query.push(' ');
            query.push_str(&segment.text);
        }
    }

    // Góc nhìn: chính người chơi và mọi nhân vật đang có trong snapshot (đã gặp hoặc
    // đã biết tới). Không thêm entity lạ để tránh mở rộng quyền đọc.
    let mut allowed: Vec<String> = Vec::with_capacity(snapshot.characters.len() + 1);
    allowed.push(snapshot.player_character_id.as_str().to_string());
    for id in snapshot.characters.keys() {
        allowed.push(id.as_str().to_string());
    }
    let scope = PerspectiveScope::for_player(allowed);
    let budget = RetrievalBudget::new(DEFAULT_RETRIEVAL_BUDGET_CHARS, DEFAULT_RETRIEVAL_MAX_HITS);

    match retrieve(conn, &query, &scope, &budget) {
        Ok(hits) => {
            if !hits.is_empty() {
                tracing::debug!(count = hits.len(), "RAG: đã truy hồi tri thức liên quan");
            }
            hits
        }
        Err(e) => {
            tracing::warn!(error = %e, "RAG: không truy hồi được tri thức, bỏ qua");
            Vec::new()
        }
    }
}

/// Gộp các `stat_delta` mà model khai qua đường tường thuật vào receipt đã có hiệu lực.
///
/// Kế hoạch có thể thay đổi được thứ khác (quan hệ, vật phẩm…) mà vẫn không mô phỏng nổi một
/// phút nào — `total_elapsed_ms == 0`. Khi đó `narrative_authority_for` vẫn được gọi (từ lượt
/// tường thuật), nhưng nếu gộp thẳng vào đây thì `hp`/`qi`/`stamina` do model khai sẽ bị vứt và
/// thanh máu đứng im (NHAT-KY 163). Hàm này giữ nguyên hiệu lực tất định và **chỉ nối thêm**
/// các `stat_delta` chưa có trên chính người chơi, đánh số `ordinal` tiếp nối.
///
/// Trả `None` khi không có gì để nối, để lượt đi đúng đường cũ.
fn merge_narrative_vitals(
    receipt: &CanonicalReceipt,
    patch: &CanonicalPatch,
    narrative: &NarrativeAuthority,
) -> Option<(CanonicalReceipt, CanonicalPatch)> {
    let extra: Vec<ResolvedEffect> = narrative
        .patch
        .effects
        .iter()
        .filter(|effect| {
            let EffectAtom::StatDelta(delta) = &effect.atom else {
                return false;
            };
            !patch.effects.iter().any(|existing| match &existing.atom {
                EffectAtom::StatDelta(had) => had.target == delta.target && had.stat == delta.stat,
                _ => false,
            })
        })
        .cloned()
        .collect();
    if extra.is_empty() {
        return None;
    }
    let base = patch.effects.len() as u32;
    let mut effects = patch.effects.clone();
    effects.extend(extra.into_iter().enumerate().map(|(i, mut effect)| {
        effect.ordinal = base + i as u32;
        effect
    }));
    let merged_patch = CanonicalPatch {
        effects: effects.clone(),
        elapsed_game_ms: patch.elapsed_game_ms,
        system_blocks: patch.system_blocks.clone(),
    };
    let merged_receipt = CanonicalReceipt {
        effects,
        ..receipt.clone()
    };
    Some((merged_receipt, merged_patch))
}

/// Nối hiệu lực **hồi phục theo thời gian** and **đổi trạng thái sinh mệnh** vào lượt sắp
/// commit (NHAT-KY 169).
///
/// Vì sao phải nằm ở writer: ba bể sinh mệnh trước đây chỉ biết giảm. Model bị cắt trần
/// 60%/lượt và kẹp sàn, nên người chơi bị thương vài lần là kẹt vĩnh viễn ở sàn 1 máu
/// (F30), còn thời gian truyện trôi mà không hồi gì (F6). Hồi bao nhiêu là chuyện của
/// **đồng hồ**, không phải của lời kể — nên nó được tính ở đây rồi ghi thẳng, và model
/// không có quyền khai hai atom này (`is_writer_internal`).
///
/// Đầu vào là snapshot **trước** lượt; hàm tự tiến hoá nó bằng chính patch sắp ghi để
/// đọc đúng chỉ số sau lượt (máu vừa về 0 vì cú đánh của lượt này thì gục ngay trong
/// lượt này, không chờ lượt sau).
///
/// Trả `None` khi không có gì đổi, để lượt đi đúng đường cũ.
fn settle_vitals_for_turn(
    snapshot: &crate::domain::world::WorldSnapshot,
    receipt: &CanonicalReceipt,
    patch: &CanonicalPatch,
) -> Option<(CanonicalReceipt, CanonicalPatch)> {
    let post = crate::domain::snapshot_advance::advance_snapshot(snapshot, patch).ok()?;
    let player_id = post.player_character_id.clone();
    let character = post.characters.get(&player_id)?;
    // `Dead` là chấm hết (`.plan/12` Q04: không tự hồi sinh) — chỉ khôi phục bằng bản lưu.
    if character.actual_life_state.is_dead() {
        return None;
    }
    let settle = crate::domain::vital_recovery::settle(
        &character.stats,
        character.actual_life_state,
        patch.elapsed_game_ms,
    );
    let life_changed = settle.next_life != character.actual_life_state;
    if settle.is_empty() && !life_changed {
        return None;
    }

    let base = patch.effects.len() as u32;
    let cause = EffectCause::RuleTrigger("vital_recovery_v1".to_string());
    let mut extra: Vec<ResolvedEffect> = Vec::new();
    if life_changed {
        extra.push(ResolvedEffect {
            cause: cause.clone(),
            ordinal: base,
            atom: EffectAtom::LifeStateChange {
                character: character.id.clone(),
                state: settle.next_life,
            },
        });
    }
    if !settle.is_empty() {
        extra.push(ResolvedEffect {
            cause,
            ordinal: base + extra.len() as u32,
            atom: EffectAtom::VitalRecovery {
                character: character.id.clone(),
                hp: settle.gain.hp,
                qi: settle.gain.qi,
                stamina: settle.gain.stamina,
            },
        });
    }

    let mut effects = patch.effects.clone();
    effects.extend(extra);
    let mut system_blocks = patch.system_blocks.clone();
    // Chỉ kể khi trạng thái sinh mệnh **đổi**: hồi máu thì thanh chỉ số đã nói rồi, thêm
    // một block mỗi lượt sẽ làm nghẽn `Tiến trình`.
    if life_changed {
        let (block_id, text) = match settle.next_life {
            crate::domain::character::ActualLifeState::Unconscious => (
                "vital_collapse",
                format!(
                    "Ngươi gục xuống, mọi thứ tối sầm lại. Sinh lực cạn về 0 — ngươi bất tỉnh, \
                     nhưng vẫn còn sống. Nằm yên sẽ hồi dần: hiện {} / {}.",
                    character.stats.hp + settle.gain.hp,
                    character.stats.max_hp
                ),
            ),
            _ => (
                "vital_wake",
                format!(
                    "Ngươi mở mắt. Hơi thở đã đều lại, tay chân dần có sức — ngươi tỉnh dậy với \
                     {} / {} sinh lực.",
                    (character.stats.hp + settle.gain.hp).min(character.stats.max_hp),
                    character.stats.max_hp
                ),
            ),
        };
        system_blocks.push(crate::domain::outcome::NarrativeBlock {
            id: block_id.to_string(),
            kind: NarrativeBlockKind::System,
            speaker_id: None,
            channel: None,
            text,
            reader_visibility: crate::domain::outcome::ReaderVisibility::PlayerScene,
            epistemic_status: crate::domain::outcome::EpistemicStatus::Fact,
            known_by_entity_ids: BTreeSet::new(),
        });
    }

    let merged_patch = CanonicalPatch {
        effects: effects.clone(),
        elapsed_game_ms: patch.elapsed_game_ms,
        system_blocks,
    };
    let merged_receipt = CanonicalReceipt {
        effects,
        ..receipt.clone()
    };
    Some((merged_receipt, merged_patch))
}

/// Dựng thẩm quyền tường thuật cho một lượt `NeedsSimulation`.
///
/// Model được phép đề xuất thay đổi `hp`/`qi`/`stamina` trong `state_updates`; hàm này
/// lọc lại theo đúng người chơi, cắt trần 60% và kẹp sàn 1 rồi mới trả receipt. Nhờ vậy
/// một câu "ta tự đâm vào ngực" thật sự làm thanh máu tụt, thay vì commit 0 hiệu lực.
///
/// Nếu không có đề xuất nào hợp lệ, receipt ra 0 hiệu lực **nhưng vẫn trôi thời gian**
/// theo `elapsed_override` (đồng hồ truyện phải chạy).
///
/// `elapsed_override = None` giữ mặc định 15 phút; engine truyền số **đã kẹp** trong
/// [`crate::domain::turn_elapsed_band`] để đồng hồ khớp với `proposed_outcomes`.
fn narrative_authority_for(
    snapshot: &crate::domain::world::WorldSnapshot,
    proposal: &crate::ai::protocol::FinalResultProposal,
    reason: &str,
    request_id: &crate::domain::ids::RequestId,
    base_revision: crate::domain::ids::Revision,
    elapsed_override: Option<u64>,
) -> NarrativeAuthority {
    let elapsed_ms = elapsed_override.unwrap_or(NARRATIVE_TURN_ELAPSED_MS);
    let player = snapshot.player_character_id.clone();
    let vital = |current: u64, max: u64| VitalSnapshot { current, max };

    let stats = match snapshot.characters.get(&player) {
        Some(character) => VitalStats {
            hp: vital(character.stats.hp, character.stats.max_hp),
            qi: vital(character.stats.qi, character.stats.max_qi),
            stamina: vital(character.stats.stamina, character.stats.max_stamina),
        },
        None => VitalStats::default(),
    };

    let mut proposed: Vec<NarrativeStatChange> = Vec::new();
    for update in &proposal.state_updates {
        // Chỉ nhận thay đổi nhắm vào chính người chơi. Model không có quyền sửa máu NPC
        // qua đường tường thuật: NPC chỉ đổi qua resolver chiến đấu tất định.
        if let crate::ai::protocol::ProposedStateUpdate::StatDelta {
            source_plan_node_id,
            character_id,
            stat,
            delta,
        } = update
            && character_id == &player
            && let Ok(change) =
                NarrativeStatChange::new(source_plan_node_id.as_str(), stat.clone(), *delta)
        {
            proposed.push(change);
        }
    }

    // Lỗi tăng revision là bất khả thi trên thực tế (u64), nhưng vẫn phải trả về một
    // receipt hợp lệ: rơi về biên nhận 0 hiệu lực thay vì giết lượt.
    resolve_narrative_effects(
        request_id,
        base_revision,
        &player,
        &stats,
        &proposed,
        reason,
        elapsed_ms,
    )
    .unwrap_or_else(|_| {
        let new_revision = base_revision.checked_next().unwrap_or(base_revision);
        let mut summary = String::from("Lượt kể chuyện: ");
        summary.extend(reason.chars().take(460));
        let receipt = CanonicalReceipt {
            request_id: request_id.clone(),
            base_revision,
            new_revision,
            elapsed_game_ms: elapsed_ms,
            action_result: ActionResult {
                status: ActionStatus::Informational,
                summary,
            },
            effects: Vec::new(),
            locked_plan_hash: None,
            rules_version: "rules_m1_v1".to_string(),
        };
        let patch = CanonicalPatch {
            effects: Vec::new(),
            elapsed_game_ms: elapsed_ms,
            system_blocks: Vec::new(),
        };
        NarrativeAuthority {
            receipt,
            patch,
            applied: Vec::new(),
            ignored: Vec::new(),
        }
    })
}

fn resolve_authority(
    conn: &Connection,
    snapshot: &crate::domain::world::WorldSnapshot,
    routed: &RoutedIntent,
    ctx: &TurnExecutionContext,
    quest_catalog: &QuestCatalog,
) -> Result<RustAuthority, String> {
    let player = snapshot.player_character_id.clone();
    let node_id = PlanNodeId::new("n1").expect("static node id");
    let now_ms = snapshot.game_time_ms;
    let receipt_id = ctx.request_id.clone();
    let base_rev = ctx.expected_base_revision;

    let resolved = match routed {
        RoutedIntent::Move { to_location } => resolve_move(
            snapshot,
            &player,
            to_location,
            node_id.clone(),
            &receipt_id,
            base_rev,
            now_ms,
        )
        .map_err(|e| format!("Hành động di chuyển bị chặn: {}", e))?,
        RoutedIntent::UseItem { item } => {
            let catalog = load_catalog(conn)?;
            let ctx = ResolveContext {
                actor: &player,
                node_id: node_id.clone(),
                request_id: &receipt_id,
                base_revision: base_rev,
            };
            let (receipt, patch, _) = resolve_use_item(snapshot, &catalog, &ctx, item)
                .map_err(|e| format!("Không thể dùng vật phẩm: {}", e))?;
            (receipt, patch)
        }
        RoutedIntent::Buy { offer, quantity } => {
            let catalog = load_catalog(conn)?;
            let offers = load_offers(conn, snapshot.requested_revision)?;
            let ctx = ResolveContext {
                actor: &player,
                node_id: node_id.clone(),
                request_id: &receipt_id,
                base_revision: base_rev,
            };
            let (receipt, patch, _) = resolve_buy(
                snapshot,
                &catalog,
                &offers,
                &ctx,
                offer,
                *quantity,
                crate::domain::item::DEFAULT_CURRENCY,
            )
            .map_err(|e| format!("Không thể mua: {}", e))?;
            (receipt, patch)
        }
        RoutedIntent::Sell { item, quantity } => {
            let catalog = load_catalog(conn)?;
            let offers = load_offers(conn, snapshot.requested_revision)?;
            let ctx = ResolveContext {
                actor: &player,
                node_id: node_id.clone(),
                request_id: &receipt_id,
                base_revision: base_rev,
            };
            let (receipt, patch, _) = resolve_sell(
                snapshot,
                &catalog,
                &offers,
                &ctx,
                item,
                *quantity,
                crate::domain::item::DEFAULT_CURRENCY,
            )
            .map_err(|e| format!("Không thể bán: {}", e))?;
            (receipt, patch)
        }
        RoutedIntent::Interact { target } => {
            let rel_rules = RelationshipRules::default();
            let rel_ctx = RelationshipContext {
                node_id: &node_id,
                request_id: &receipt_id,
                base_revision: base_rev,
            };
            // Mức thay đổi do luật Rust quyết định (không lấy số từ model).
            let (receipt, patch, _) = resolve_interaction(
                snapshot,
                &rel_rules,
                &player,
                target,
                FRIENDLY_AFFINITY_DELTA,
                FRIENDLY_TRUST_DELTA,
                &rel_ctx,
            )
            .map_err(|e| format!("Không thể tương tác: {}", e))?;
            (receipt, patch)
        }
        RoutedIntent::Attack { target } => {
            let combat_rules = CombatRules::default();
            let seed = seed_for_save(snapshot);
            // Slot theo (save seed, request id): replay cùng request cho cùng kết quả.
            let slot = |name: &str| {
                DecisionSlotId::new(format!("{seed:016x}:{}:{name}", receipt_id.as_str()))
                    .map_err(|e| format!("Không thể cấp slot {name}: {e}"))
            };
            let hit_slot = slot("combat_hit")?;
            let counter_slot = slot("combat_counter")?;
            let exchange_ctx = ExchangeContext {
                node_id: &node_id,
                request_id: &receipt_id,
                base_revision: base_rev,
                hit_slot: &hit_slot,
                counter_slot: &counter_slot,
            };
            let outcome = resolve_exchange(snapshot, &combat_rules, &player, target, &exchange_ctx)
                .map_err(|e| format!("Không thể tấn công: {}", e))?;
            (outcome.receipt, outcome.patch)
        }
        RoutedIntent::Practice => {
            let (receipt, patch, _) = resolve_practice(
                snapshot,
                &CultivationRules::default(),
                &player,
                &node_id,
                &receipt_id,
                base_rev,
            )
            .map_err(|e| format!("Không thể tu luyện: {}", e))?;
            (receipt, patch)
        }
        RoutedIntent::Breakthrough => {
            // F33: đột phá không đủ tiến độ là **thất bại có kể chuyện**, không phải lỗi
            // chốt lượt. `ActionBlocked` được hạ xuống `NeedsSimulation` để thiên đạo
            // thuật lại cú trượt bình cảnh thay vì nuốt mất lượt của người chơi.
            match resolve_breakthrough(
                snapshot,
                &CultivationRules::default(),
                &player,
                &node_id,
                &receipt_id,
                base_rev,
            ) {
                Ok((receipt, patch, _)) => (receipt, patch),
                Err(DomainError::ActionBlocked { reason }) => {
                    return Ok(RustAuthority::NeedsSimulation { reason });
                }
                Err(e) => return Err(format!("Không thể đột phá: {e}")),
            }
        }
        RoutedIntent::Quest(action) => {
            let quest_ctx = QuestContext {
                node_id: &node_id,
                request_id: &receipt_id,
                base_revision: base_rev,
            };
            let (receipt, patch, _) =
                resolve_quest_action(snapshot, quest_catalog, &player, action, &quest_ctx)
                    .map_err(|e| format!("Không thể làm nhiệm vụ: {}", e))?;
            (receipt, patch)
        }
        RoutedIntent::NeedsSimulation { reason } => {
            return Ok(RustAuthority::NeedsSimulation {
                reason: reason.clone(),
            });
        }
    };

    Ok(RustAuthority::Resolved {
        receipt: resolved.0,
        patch: resolved.1,
    })
}

/// Thiện cảm/tin tưởng cộng thêm cho một lượt trò chuyện thân thiện có xác định.
const FRIENDLY_AFFINITY_DELTA: i32 = 5;
const FRIENDLY_TRUST_DELTA: i32 = 2;

pub(crate) fn load_catalog(conn: &Connection) -> Result<ItemCatalog, String> {
    let mut catalog = ItemCatalog::default();
    let mut stmt = conn
        .prepare(
            "SELECT item_def_id, name, description, category, max_stack, heal_hp, heal_qi, qi_cost, base_price FROM item_definitions;",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, i64>(8)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    for row in rows {
        let (id, name, description, category, max_stack, heal_hp, heal_qi, qi_cost, price) =
            row.map_err(|e| e.to_string())?;
        let def_id = crate::domain::ids::ItemDefId::new(id).map_err(|e| e.to_string())?;
        let category = serde_json::from_value(serde_json::Value::String(category))
            .unwrap_or(crate::domain::item::ItemCategory::Consumable);
        catalog.definitions.insert(
            def_id.clone(),
            crate::domain::item::ItemDefinition {
                id: def_id,
                name,
                description,
                category,
                max_stack: max_stack.max(1) as u32,
                heal_hp: heal_hp.max(0) as u64,
                heal_qi: heal_qi.max(0) as u64,
                qi_cost: qi_cost.max(0) as u64,
                base_price: price,
            },
        );
    }
    Ok(catalog)
}

/// Tên hiển thị của vật phẩm để router so khớp văn bản người chơi. Không đổi định
/// dạng nào khi schema sai; chỉ trả danh sách rỗng.
fn load_item_names(conn: &Connection) -> Vec<(crate::domain::ids::ItemDefId, String)> {
    load_catalog(conn)
        .map(|c| {
            c.definitions
                .into_iter()
                .map(|(id, def)| (id, def.name))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn load_offers(
    conn: &Connection,
    revision: crate::domain::ids::Revision,
) -> Result<Vec<crate::domain::item::ShopOffer>, String> {
    // Tồn kho là trạng thái theo revision (T21): ưu tiên `shop_stock_by_revision` tại
    // revision của snapshot, chưa có thì lấy tồn kho gốc trong `shop_offers`.
    let mut stmt = conn
        .prepare(
            "SELECT o.offer_id, o.location_id, o.seller_id, o.item_def_id, o.unit_price,
                    COALESCE(s.stock, o.stock), o.is_buy_offer
             FROM shop_offers o
             LEFT JOIN shop_stock_by_revision s
                    ON s.offer_id = o.offer_id AND s.revision = ?1;",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([revision.as_u64() as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        let (offer_id, loc, seller, item, price, stock, is_buy) = row.map_err(|e| e.to_string())?;
        let offer = crate::domain::item::ShopOffer {
            offer_id,
            location_id: crate::domain::ids::LocationId::new(loc).map_err(|e| e.to_string())?,
            seller_id: crate::domain::ids::EntityId::new(seller).map_err(|e| e.to_string())?,
            item_def_id: crate::domain::ids::ItemDefId::new(item).map_err(|e| e.to_string())?,
            unit_price: price,
            stock: stock.max(0) as u32,
            is_sell_to_player: is_buy != 0,
        };
        out.push(offer);
    }
    Ok(out)
}

/// Trả `TurnView` cất sẵn từ một lượt đã commit trước đó (idempotent replay). Chỉ đọc
/// dữ liệu thật từ DB — không bịa summary/block.
fn replay_committed_turn(
    conn: &Connection,
    ctx: &TurnExecutionContext,
    rev: crate::domain::ids::Revision,
) -> TurnBackendOutcome {
    let row: Option<(i64, Option<String>, String)> = conn
        .query_row(
            "SELECT tc.turn_id, sr.summary, tc.canonical_receipt_json
             FROM turn_commits tc
             LEFT JOIN save_revisions sr ON sr.turn_id = tc.turn_id
             WHERE tc.request_id = ?1 AND tc.revision_after = ?2;",
            rusqlite::params![ctx.request_id.as_str(), rev.as_u64() as i64],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    let Some((turn_id, summary, receipt_json)) = row else {
        return TurnBackendOutcome::Failed {
            error: UserFacingError::storage(
                "Request đã commit nhưng không tìm thấy bản ghi turn_commits".to_string(),
            ),
            recoverable_input: ctx.text_original.clone(),
        };
    };
    let elapsed_game_ms = serde_json::from_str::<CanonicalReceipt>(&receipt_json)
        .map(|r| r.elapsed_game_ms)
        .unwrap_or(0);
    // Đồng hồ của lượt đã commit: đọc mốc tích luỹ tại `rev`, cùng nguồn với
    // `DatabaseCoordinatorBackend::read_turn_view`.
    let clock_label = conn
        .query_row(
            "SELECT COALESCE(game_time_ms, 0) FROM world_state_revisions WHERE revision = ?1;",
            [rev.as_u64() as i64],
            |r| r.get::<_, i64>(0),
        )
        .map(|ms| crate::domain::game_clock::format_clock(ms.max(0) as u64))
        .unwrap_or_else(|_| crate::domain::game_clock::format_clock(0));

    let mut blocks = Vec::new();
    let names = crate::engine::speaker_labels::entity_names(conn);
    if let Ok(mut stmt) = conn.prepare(
        "SELECT block_id, kind, text, reader_visibility, speaker_id, channel
         FROM narrative_blocks
         WHERE turn_id = ?1 ORDER BY ordinal ASC;",
    ) && let Ok(rows) = stmt.query_map([turn_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    }) {
        for (id, kind, text, visibility, speaker_id, channel) in rows.flatten() {
            let kind: NarrativeBlockKind =
                serde_json::from_value(serde_json::Value::String(kind.clone()))
                    .unwrap_or(NarrativeBlockKind::Scene);
            // Block riêng tư (restricted) không được render nếu không phải người chơi.
            if visibility == "restricted" {
                continue;
            }
            blocks.push(NarrativeBlockView {
                id,
                kind,
                speaker_label: crate::engine::speaker_labels::resolve_speaker_label(
                    &names,
                    speaker_id.as_deref(),
                ),
                channel,
                text,
            });
        }
    }
    if blocks.is_empty() {
        return TurnBackendOutcome::Failed {
            error: UserFacingError::storage(format!(
                "Lượt {} đã commit nhưng không có block tường thuật nào được lưu",
                turn_id
            )),
            recoverable_input: ctx.text_original.clone(),
        };
    }

    TurnBackendOutcome::Committed(TurnView {
        turn_id: TurnId::new(turn_id as u64),
        request_id: ctx.request_id.clone(),
        revision: rev,
        player_summary: summary.unwrap_or_else(|| "Lượt đã được cam kết trước đó".to_string()),
        blocks,
        elapsed_game_ms,
        clock_label,
        player_input: ctx.text_original.clone(),
    })
}

#[allow(clippy::too_many_arguments)]
fn commit_turn(
    conn: &mut Connection,
    ctx: &TurnExecutionContext,
    fingerprint: &[u8; 32],
    validated: &ValidatedPlayerInput,
    receipt: &CanonicalReceipt,
    patch: &CanonicalPatch,
    proposal: &crate::ai::protocol::FinalResultProposal,
    timeline: &[TimelineEvent],
    progress: &(dyn Fn(TurnPhase, Option<String>, String) + Send + Sync),
) -> TurnBackendOutcome {
    let names = crate::engine::speaker_labels::entity_names(conn);
    let mut blocks_view: Vec<NarrativeBlockView> = proposal
        .blocks
        .iter()
        .map(|b| NarrativeBlockView {
            id: b.id.clone(),
            kind: b.kind,
            // `speaker_id` là entity id (`npc_1`) — phải dịch sang tên trong `entities`,
            // nếu không transcript in ra id thô (bug 6).
            speaker_label: crate::engine::speaker_labels::resolve_speaker_label(
                &names,
                b.speaker_id.as_ref().map(|s| s.as_str()),
            ),
            channel: b.channel.clone(),
            text: b.text.clone(),
        })
        .collect();

    let mut narrative_blocks: Vec<crate::domain::outcome::NarrativeBlock> = proposal
        .blocks
        .iter()
        .map(|b| crate::domain::outcome::NarrativeBlock {
            id: b.id.clone(),
            kind: b.kind,
            speaker_id: b.speaker_id.clone(),
            channel: b.channel.clone(),
            text: b.text.clone(),
            reader_visibility: b.reader_visibility,
            epistemic_status: b.epistemic_status,
            known_by_entity_ids: b.known_by_entity_ids.clone(),
        })
        .collect();

    // Block hệ thống do engine sinh (ví dụ bước kế hoạch bị bỏ qua, NHAT-KY 134) phải hiện
    // ngay trong lượt này chứ không chỉ nằm trong DB: người chơi cần biết bước nào không
    // xảy ra. Transaction khử trùng theo `block.id` nên không bị ghi hai lần.
    for block in &patch.system_blocks {
        if !narrative_blocks.iter().any(|b| b.id == block.id) {
            narrative_blocks.push(block.clone());
            blocks_view.push(NarrativeBlockView {
                id: block.id.clone(),
                kind: block.kind,
                speaker_label: None,
                channel: block.channel.clone(),
                text: block.text.clone(),
            });
        }
    }

    let transcript = TurnTranscriptInput {
        text_original: ctx.text_original.clone(),
        segments: validated
            .segments
            .iter()
            .enumerate()
            .map(|(idx, s)| TranscriptSegment {
                ordinal: idx as u32,
                kind: serde_json::to_value(s.kind)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_else(|| "action".to_string()),
                actor_id: s.actor_id.as_ref().map(|a| a.as_str().to_string()),
                target_ids: s
                    .target_ids
                    .iter()
                    .map(|t| t.as_str().to_string())
                    .collect(),
                channel: s.channel.clone(),
                text: s.text.clone(),
                origin: serde_json::to_value(s.origin)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_else(|| "auto_detected".to_string()),
            })
            .collect(),
    };

    let current_turn_counter: i64 = conn
        .query_row("SELECT turn_counter FROM save_meta LIMIT 1;", [], |r| {
            r.get(0)
        })
        .unwrap_or(0);
    // `turn_id` tạm để dựng view; giá trị thật do transaction cấp và được ghi đè bên dưới.
    // Đồng hồ lấy mốc tích luỹ trước lượt + elapsed của lượt, đúng bằng giá trị mà
    // `advance_save_revision` ghi vào `world_state_revisions`.
    let clock_before_ms: u64 = conn
        .query_row(
            "SELECT COALESCE((SELECT setting_value FROM world_settings WHERE setting_key = 'game_time_ms'), '0');",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let mut turn_view = TurnView {
        turn_id: TurnId::new((current_turn_counter + 1) as u64),
        request_id: ctx.request_id.clone(),
        revision: receipt.new_revision,
        player_summary: proposal.action_result.summary.clone(),
        blocks: blocks_view,
        elapsed_game_ms: receipt.elapsed_game_ms,
        clock_label: crate::domain::game_clock::format_clock(
            clock_before_ms.saturating_add(receipt.elapsed_game_ms),
        ),
        player_input: ctx.text_original.clone(),
    };

    progress(
        TurnPhase::Committing,
        None,
        "Đang commit transaction vào SQLite".to_string(),
    );

    match commit_turn_transaction_with_timeline(
        conn,
        &ctx.request_id,
        fingerprint,
        receipt,
        patch,
        &turn_view,
        &narrative_blocks,
        &transcript,
        timeline,
    ) {
        Ok(outcome) => {
            // Dùng `turn_id` do transaction cấp để view khớp bản ghi đã commit.
            turn_view.turn_id = outcome.turn_id;
            turn_view.revision = outcome.revision;
            TurnBackendOutcome::Committed(turn_view)
        }
        Err(e) => TurnBackendOutcome::Failed {
            error: UserFacingError::storage(format!("Lỗi commit transaction: {}", e)),
            recoverable_input: ctx.text_original.clone(),
        },
    }
}

/// Bản đồ item id → tên để router/UI dùng chung.
pub fn item_display_names(conn: &Connection) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT item_def_id, name FROM item_definitions;")
        && let Ok(rows) =
            stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
    {
        for (id, name) in rows.flatten() {
            out.insert(id, name);
        }
    }
    out
}

#[cfg(test)]
mod need_simulation_instruction_tests {
    use super::need_simulation_instruction;
    use crate::ai::protocol::AgentWireMessage;
    use crate::ai::strict_json::parse_strict_json;

    /// NHAT-KY 107: mẫu trong chỉ dẫn phải parse được **ngay**, kể cả khi lý do
    /// chứa dấu ngoặc kép (nối chuỗi tay sẽ làm mẫu hỏng).
    #[test]
    fn example_in_instruction_parses_even_with_quoted_reason() {
        let reason = "Không rõ ý \"đi đâu\", cần mô phỏng";
        let msg = need_simulation_instruction(reason, "req-42", "loop_1");
        let start = msg.content.find('{').expect("phải có mẫu JSON");
        let example = &msg.content[start..];

        let parsed = parse_strict_json(example);
        match parsed {
            Ok(AgentWireMessage::NeedSimulation {
                request_id,
                loop_flag,
                plan,
                reason: r,
                ..
            }) => {
                assert_eq!(request_id.as_str(), "req-42");
                assert_eq!(loop_flag, "loop_1");
                assert!(!plan.nodes.is_empty(), "mẫu không được rỗng plan.nodes");
                assert_eq!(r.as_deref(), Some(reason));
            }
            other => panic!("mẫu need_simulation không parse được: {other:?}\n{example}"),
        }
    }
}

#[cfg(test)]
mod final_result_repair_tests {
    use super::{final_result_schema_example, need_simulation_instruction};
    use crate::ai::protocol::AgentWireMessage;
    use crate::ai::strict_json::parse_strict_json;

    /// Bất biến chống tái phát NHAT-KY 109: mẫu `final_result` trao cho model **phải**
    /// parse được, kèm mọi trường bắt buộc (`blocks`, `action_result.status`).
    #[test]
    fn final_result_example_parses_and_has_required_fields() {
        let example = final_result_schema_example("req-7", "loop_3", 4, 0);
        let text = serde_json::to_string(&example).unwrap();
        let parsed = parse_strict_json(&text);
        match parsed {
            Ok(AgentWireMessage::FinalResult(p)) => {
                assert_eq!(p.request_id.as_str(), "req-7");
                assert_eq!(p.loop_flag, "loop_3");
                assert_eq!(p.base_revision, 4);
                assert!(!p.blocks.is_empty(), "mẫu phải có ít nhất một block");
                assert_eq!(p.action_result.status, "success");
                assert!(!p.action_result.summary.is_empty());
                // Mẫu từng ghi `"nodes": []` ⇒ model chưa bao giờ thấy hình dạng đúng của
                // phần tử và gửi `{"id","result"}` suốt 6 vòng (NHAT-KY 118).
                assert!(
                    !p.proposed_outcomes.nodes.is_empty(),
                    "mẫu phải có ít nhất một outcome để model biết khoá `plan_node_id`/`status`"
                );
                assert_eq!(p.proposed_outcomes.nodes[0].plan_node_id.as_str(), "n1");
                assert_eq!(p.proposed_outcomes.nodes[0].status, "success");
            }
            other => panic!("mẫu final_result không parse được: {other:?}\n{text}"),
        }
    }

    /// Mẫu `final_result` không được "chiếm" chỗ của `need_simulation`: mỗi mẫu phải
    /// trỏ đúng một biến thể, để model đọc không bị lẫn.
    #[test]
    fn two_examples_target_different_variants() {
        let need = need_simulation_instruction("vì cần mô phỏng", "r", "loop_1");
        let need_json = &need.content[need.content.find('{').unwrap()..];
        assert!(matches!(
            parse_strict_json(need_json),
            Ok(AgentWireMessage::NeedSimulation { .. })
        ));
        let fin = final_result_schema_example("r", "loop_2", 1, 0);
        assert!(matches!(
            parse_strict_json(&fin.to_string()),
            Ok(AgentWireMessage::FinalResult(_))
        ));
    }

    /// Bất biến chống tái phát NHAT-KY 119: số ký tự mẫu ghi cho **mỗi** block, nhân với
    /// sàn số block, phải chạm đích của mức dài đang dùng. Lượt thật `20334a4b` ra
    /// 3 954 ký tự vì mẫu ghi "2–4 câu" (≈300) chứ không phải vì model kém — mẫu là thứ
    /// model cộng lại.
    #[test]
    fn example_block_size_multiplies_to_turn_target() {
        use crate::policy::narrative_length::AVG_SENTENCE_CHARS;
        let length = crate::policy::NarrativeLength::default();
        let projected = length.block_target_chars() * length.min_blocks();
        assert!(
            projected >= length.target_chars().0,
            "mẫu {} ký tự × {} block = {projected}, chưa chạm đích {}",
            length.block_target_chars(),
            length.min_blocks(),
            length.target_chars().0
        );
        const {
            assert!(AVG_SENTENCE_CHARS > 0, "không chia được số ký tự ra số câu");
        }

        let example = final_result_schema_example("r", "loop_1", 1, 0);
        let blocks = example["blocks"].as_array().unwrap();
        assert_eq!(blocks.len(), length.min_blocks());
        // Mỗi gợi ý phải mang **một con số ký tự** đọc được, không còn "2–4 câu" cũ.
        // Số ký tự không còn giống hệt nhau giữa các block: dải độ dài chia theo chức
        // năng block (thoại/nội tâm ngắn, hành động có hậu quả dài) để nhịp câu so le.
        let mut seen_chars: Vec<usize> = Vec::new();
        for block in blocks {
            let text = block["text"].as_str().unwrap();
            // Mẫu có dạng "<~6 câu, ~600 ký tự…>". Phải đọc số **ký tự** (số thứ hai),
            // không phải số câu đứng trước nó.
            let end = text
                .find(" ký tự")
                .unwrap_or_else(|| panic!("block {:?} thiếu gợi ý ký tự: {text}", block["id"]));
            let start = text[..end]
                .rfind(|c: char| !c.is_ascii_digit())
                .map(|i| i + 1)
                .unwrap_or(0);
            let chars: usize = text[start..end].parse().unwrap_or_else(|_| {
                panic!("block {:?} có số ký tự không đọc được: {text}", block["id"])
            });
            assert!(chars > 0, "block {:?} ghi 0 ký tự: {text}", block["id"]);
            seen_chars.push(chars);
        }
        // Nhịp so le: phải có ít nhất hai độ dài khác nhau, và dài nhất ≥ 1,5× ngắn nhất.
        let min = *seen_chars.iter().min().unwrap();
        let max = *seen_chars.iter().max().unwrap();
        assert!(
            max > min,
            "mọi block mẫu cùng một độ dài {min} — nhịp câu sẽ phẳng: {seen_chars:?}"
        );
        assert!(
            max * 2 >= min * 3,
            "dải độ dài quá hẹp ({min}..{max}) — cần dài nhất ≥ 1,5× ngắn nhất: {seen_chars:?}"
        );
        // Chính bất biến của NHAT-KY 119: model cộng lại đúng những con số trong mẫu.
        // Nếu tổng các dải nhỏ hơn đích, lượt thật sẽ ngắn hơn đích dù model nghe lời.
        let total: usize = seen_chars.iter().sum();
        assert!(
            total >= length.target_chars().0,
            "tổng dải mẫu {total} < đích {}, model sẽ viết thiếu: {seen_chars:?}",
            length.target_chars().0
        );
        // Block id phải liên tục `b1..bN` sau khi cắt, nếu không model chép lại id nhảy cóc.
        for (i, block) in blocks.iter().enumerate() {
            assert_eq!(block["id"].as_str().unwrap(), format!("b{}", i + 1));
        }
    }

    /// Bất biến chống tái phát NHAT-KY 147: mẫu `final_result` phải in **đúng** mốc thời
    /// gian của lượt này, không phải một con số minh hoạ.
    ///
    /// Bản cũ ghi cứng `60000`. Lượt kể chuyện thuần có thẩm quyền 0 ms, model chép
    /// `60000` từ mẫu, `FinalVerifier` bước 7 từ chối, và mỗi vòng sửa lại đưa lại đúng
    /// mẫu đó — model đoán mù 600000 → 300000 → 60000 rồi chết cả lượt sau 6 vòng.
    #[test]
    fn example_echoes_the_authoritative_elapsed_ms() {
        for elapsed in [0u64, 1, 60_000, 3_600_000] {
            let example = final_result_schema_example("r", "loop_1", 1, elapsed);
            assert_eq!(
                example["proposed_outcomes"]["elapsed_game_ms"],
                serde_json::json!(elapsed),
                "mẫu phải in đúng thẩm quyền {elapsed} ms"
            );
            // Và mẫu vẫn phải parse thành `final_result` sau khi thay số.
            assert!(matches!(
                parse_strict_json(&example.to_string()),
                Ok(AgentWireMessage::FinalResult(p)) if p.proposed_outcomes.elapsed_game_ms == elapsed
            ));
        }
    }

    /// Thông điệp sửa phải **nói ra con số** cho model, không chỉ đặt nó trong mẫu JSON:
    /// model chép mẫu nhưng vẫn tự nghĩ ra số khi câu chữ không ràng buộc, và bộ sửa
    /// lỗi cũ chỉ đưa mẫu nên ba vòng liền không có gì chỉnh đúng hướng.
    ///
    /// Chỉ đúng khi Rust **đã** mô phỏng ra mốc thật (`band = None`).
    #[test]
    fn repair_message_states_the_authoritative_elapsed_ms_in_words() {
        let msg = super::final_result_repair_message(
            "Kết quả bị từ chối do vi phạm quy tắc:\nví dụ",
            "req-9",
            "loop_2",
            5,
            0,
            None,
        );
        assert!(
            msg.content
                .contains("`proposed_outcomes.elapsed_game_ms` BẮT BUỘC bằng 0"),
            "thông điệp sửa phải nêu số thật của lượt này: {}",
            msg.content
        );
        let msg = super::final_result_repair_message("lỗi", "req-9", "loop_2", 5, 2500, None);
        assert!(
            msg.content
                .contains("`proposed_outcomes.elapsed_game_ms` BẮT BUỘC bằng 2500"),
            "thông điệp sửa phải nêu số thật của lượt này: {}",
            msg.content
        );
    }

    /// Có dải thì thông điệp sửa **không được** đòi model chép một con số cố định: đó là
    /// hợp đồng trái với `elapsed_band`, và là vòng lặp chết thật sự ngoài đời (model
    /// chọn 2 giờ, thông điệp bảo phải bằng 900000, model sửa thành 900000, verifier lại
    /// từ chối vì con số của lượt đã kẹp khác) — NHAT-KY 181.
    #[test]
    fn repair_message_with_band_asks_for_a_choice_not_an_echo() {
        let band = crate::domain::turn_elapsed_band::NARRATIVE_BAND;
        let msg =
            super::final_result_repair_message("lỗi", "req-9", "loop_2", 5, 900_000, Some(band));
        assert!(
            msg.content.contains("TỰ CHỌN"),
            "phải cho model chọn trong dải: {}",
            msg.content
        );
        assert!(
            msg.content.contains(&band.describe_vi()),
            "phải nêu dải cụ thể ({}) để model biết biên: {}",
            band.describe_vi(),
            msg.content
        );
        assert!(
            !msg.content.contains("BẮT BUỘC bằng"),
            "không được đòi chép đúng một con số khi đang có dải: {}",
            msg.content
        );
    }

    /// Mẫu lượt ngắn **phải giữ thoại và móc nối lượt sau**, và **không** được mở bằng
    /// `scene`: mẫu có `scene` đứng đầu dạy model mở lượt nào cũng bằng một bản tin thời
    /// tiết tả lại đúng cái sân cũ, người chơi đọc thành "copy của nhau" (NHAT-KY 145).
    /// `scene` vẫn phải **có mặt** trong mẫu (với nhãn `CẢNH 2`) để model biết block đó
    /// tồn tại — nếu bỏ hẳn, chuyển cảnh biến mất khỏi truyện.
    #[test]
    fn short_turn_example_keeps_dialogue_and_hook() {
        let example = final_result_schema_example("r", "loop_1", 1, 0);
        let blocks = example["blocks"].as_array().unwrap();
        let kinds: Vec<&str> = blocks.iter().map(|b| b["kind"].as_str().unwrap()).collect();
        assert!(
            kinds.contains(&"dialogue"),
            "mẫu lượt ngắn mất thoại: {kinds:?}"
        );
        assert_eq!(
            kinds.first(),
            Some(&"action"),
            "mẫu lượt ngắn phải mở bằng phản ứng với hành động vừa gõ, không phải `scene`: {kinds:?}"
        );
        let scene_pos = kinds.iter().position(|k| *k == "scene");
        assert!(
            scene_pos.is_some(),
            "mẫu lượt ngắn phải còn `scene` để model biết chuyển cảnh tồn tại: {kinds:?}"
        );
        assert_ne!(scene_pos, Some(0), "`scene` không được đứng đầu mẫu");
        let scene_text = blocks[scene_pos.unwrap()]["text"].as_str().unwrap();
        assert!(
            scene_text.contains("CẢNH 2"),
            "`scene` trong mẫu phải nêu rõ chuyển cảnh: {scene_text}"
        );
        let last = blocks.last().unwrap()["text"].as_str().unwrap();
        assert!(
            last.contains("lượt sau"),
            "block cuối phải móc nối sang lượt sau: {last}"
        );
        // Và phải có chỗ cho cái giá, nếu không hành động của người chơi thành miễn phí.
        assert!(
            blocks
                .iter()
                .any(|b| b["text"].as_str().unwrap().contains("CÁI GIÁ")),
            "mẫu lượt ngắn không nhắc cái giá"
        );
    }
}

/// Echo `loop_flag` không được biến thành "cua vong" (NHAT-KY 112).
///
/// Model thật từng gửi `need_simulation` vòng 1 rồi `final_result` đúng nội dung nhưng
/// echo cờ cũ; mỗi lần sửa lại tăng vòng nên cờ đích nhảy `loop_3 → loop_4 → loop_5`
/// và lượt chết hết 6 vòng.
#[cfg(test)]
mod plan_reference_repair_tests {
    use crate::domain::action::ActionIntent;

    /// NHAT-KY 115: mẫu `plan.nodes[].intent` trong thông điệp sửa lỗi **phải** deserialize
    /// được thành `ActionIntent`. Mẫu cũ gắn thêm `"detail"` cho node `move`; vì
    /// `ActionIntent` không bật `deny_unknown_fields`, khoá đó bị bỏ qua im lặng nên model
    /// tưởng đã đúng chuẩn.
    #[test]
    fn move_node_template_deserializes_as_action_intent() {
        let template = serde_json::json!({"type": "move", "to_location_id": "loc_2"});
        let parsed: ActionIntent = serde_json::from_value(template.clone())
            .unwrap_or_else(|e| panic!("mẫu move không parse được: {e}\n{template}"));
        assert_eq!(
            parsed,
            ActionIntent::Move {
                to_location_id: crate::domain::ids::LocationId::new("loc_2").unwrap()
            }
        );
        // Mẫu đã bỏ `detail`; nếu ai thêm lại khoá lạ thì test này nhắc ngay.
        assert_eq!(
            template.as_object().unwrap().len(),
            2,
            "mẫu move chỉ được có type + to_location_id"
        );
    }
}

#[cfg(test)]
mod describe_authority_tests {
    use super::describe_effect_for_model;
    use crate::ai::strict_json::parse_strict_json;
    use crate::domain::ids::{EntityId, LocationId};
    use crate::domain::outcome::{EffectAtom, ResolvedStatDelta};
    use crate::domain::quest::QuestState;

    /// Mọi mẫu `state_updates` gửi cho model **phải** parse được thành
    /// `ProposedStateUpdate` đúng schema. Đây là bất biến chống tái phát NHAT-KY 113:
    /// prompt từng mô tả một schema không tồn tại nên model a dua theo và bị giết ở
    /// vòng 1 dù văn phong hoàn toàn đúng.
    fn assert_parses(atom: &EffectAtom) -> serde_json::Value {
        let mut value = describe_effect_for_model(atom).expect("atom phải có mẫu tường minh");
        // `describe_authority` / `describe_approved_authority` gắn khoá này sau; mẫu chỉ
        // parse được khi có nó, nên test phải mô phỏng đúng đường đi thật.
        value
            .as_object_mut()
            .expect("mẫu phải là object")
            .insert("source_plan_node_id".to_string(), serde_json::json!("n1"));
        let text = serde_json::to_string(&value).unwrap();
        parse_strict_json::<crate::ai::protocol::ProposedStateUpdate>(&text)
            .unwrap_or_else(|e| panic!("mẫu không parse được: {e}\n{text}"));
        value
    }

    #[test]
    fn every_proposable_atom_round_trips_through_wire_type() {
        let actor = EntityId::new("player_1").unwrap();
        let npc = EntityId::new("npc_1").unwrap();
        let loc = LocationId::new("loc_2").unwrap();

        let move_v = assert_parses(&EffectAtom::MoveCharacter {
            actor: actor.clone(),
            to_location: loc,
            duration_ms: 60_000,
        });
        assert_eq!(move_v["type"], "move_character");
        assert_eq!(move_v["character_id"], "player_1");
        assert_eq!(move_v["to_location_id"], "loc_2");

        assert_parses(&EffectAtom::GrantItem {
            owner: actor.clone(),
            item_def: crate::domain::ids::ItemDefId::new("item_dan").unwrap(),
            qty: 2,
        });
        assert_parses(&EffectAtom::ConsumeItem {
            owner: actor.clone(),
            item_def: crate::domain::ids::ItemDefId::new("item_dan").unwrap(),
            qty: 1,
        });
        assert_parses(&EffectAtom::StatDelta(ResolvedStatDelta {
            target: actor.clone(),
            stat: "hp".to_string(),
            requested_delta: -10,
            applied_delta: -10,
            clamp_reason: None,
        }));
        assert_parses(&EffectAtom::QuestProgress {
            quest_id: "quest_1".to_string(),
            state: QuestState::Active,
            step: 2,
        });
        assert_parses(&EffectAtom::RelationshipChange {
            owner: actor,
            target: npc,
            affinity_applied: 5,
            trust_applied: 2,
            category: crate::domain::relationship::RelationshipCategory::Acquaintance,
        });
    }

    /// Ba atom hạch toán nội bộ **không** được xuất hiện trong mẫu: model không có
    /// quyền đề xuất và verifier cũng lọc chúng khỏi đối chiếu (`is_writer_internal`).
    #[test]
    fn writer_internal_atoms_are_not_published() {
        let actor = EntityId::new("player_1").unwrap();
        assert!(
            describe_effect_for_model(&EffectAtom::ShopStockDelta {
                offer_id: "offer_1".to_string(),
                delta: -1,
            })
            .is_none(),
            "tồn kho cửa hàng do writer tự ghi"
        );
        assert!(
            describe_effect_for_model(&EffectAtom::CultivationAdvance {
                character: actor.clone(),
                realm_id: "realm_1".to_string(),
                realm_name: "Luyện Khí".to_string(),
                stage: 2,
                progress_after: 0,
            })
            .is_none(),
            "đột phá cảnh giới do writer tự ghi"
        );
    }

    /// Hiệu ứng trạng thái do **resolver Rust** sinh từ intent `apply_effect` của model,
    /// nên model phải thấy nó trong mẫu `state_updates` để lặp lại đúng.
    #[test]
    fn apply_effect_is_published_with_tags() {
        let actor = EntityId::new("player_1").unwrap();
        let described = describe_effect_for_model(&EffectAtom::ApplyEffect {
            target: actor,
            effect_def_id: "poison_venom".to_string(),
            tags: [
                crate::domain::character::StatusConditionTag::Poisoned,
                crate::domain::character::StatusConditionTag::Custom("cổ độc".to_string()),
            ]
            .into_iter()
            .collect(),
            expires_at_ms: 1_000,
        })
        .expect("hiệu ứng trạng thái phải được mô tả cho model");

        assert_eq!(described["type"], "apply_effect");
        assert_eq!(described["character_id"], "player_1");
        assert_eq!(described["effect_def_id"], "poison_venom");
        assert_eq!(described["expires_at_ms"], 1_000);
        let tags = described["tags"].as_array().expect("tags phải là mảng");
        assert!(tags.iter().any(|t| t == "poisoned"));
        assert!(tags.iter().any(|t| t == "cổ độc"));
    }

    /// Cắt mảng JSON đầu tiên trong chuỗi mô tả thẩm quyền (đếm ngoặc vuông cân bằng).
    fn first_json_array(text: &str) -> &str {
        let start = text.find('[').expect("phải có mảng state_updates");
        let mut depth = 0i32;
        for (offset, ch) in text[start..].char_indices() {
            match ch {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        return &text[start..start + offset + 1];
                    }
                }
                _ => {}
            }
        }
        panic!("mảng JSON không đóng: {text}");
    }

    /// Đột phá phải được **kể** cho model, nhưng nằm **ngoài** mảng `state_updates`.
    ///
    /// Ca thật (NHAT-KY 135): lượt rev 25 commit `cultivation_advance stage=2`, nhưng
    /// `describe_effect_for_model` trả `None` cho atom này (đúng — writer-internal), nên
    /// prompt chỉ còn bốn mục `stat_delta` (tiến độ +10, −100, max_hp +50, max_qi −20)
    /// và model diễn giải cú −100 thành "tụt tiến độ", kể đột phá như chuyện còn ở
    /// tương lai. Hai bất biến khoá lại ở đây:
    /// 1. mảng `state_updates` vẫn khớp 1-1 với atom model được đề xuất (không thêm
    ///    `cultivation_advance` — thêm là verifier khớp thừa và giết lượt);
    /// 2. câu tường thuật đột phá có mặt, và **sau** mảng.
    #[test]
    fn promotion_is_told_to_model_outside_the_state_updates_array() {
        use super::{describe_authority, describe_promotions};
        use crate::domain::ids::PlanNodeId;
        use crate::domain::outcome::{EffectCause, ResolvedEffect, ResolvedStatDelta};

        let actor = EntityId::new("player_1").unwrap();
        let node = PlanNodeId::new("n1").unwrap();
        let effects = vec![
            ResolvedEffect {
                cause: EffectCause::PlanNode(node.clone()),
                ordinal: 0,
                atom: EffectAtom::StatDelta(ResolvedStatDelta {
                    target: actor.clone(),
                    stat: "cultivation_progress".to_string(),
                    requested_delta: 10,
                    applied_delta: 10,
                    clamp_reason: None,
                }),
            },
            ResolvedEffect {
                cause: EffectCause::PlanNode(node.clone()),
                ordinal: 1,
                atom: EffectAtom::StatDelta(ResolvedStatDelta {
                    target: actor.clone(),
                    stat: "max_qi".to_string(),
                    requested_delta: 0,
                    applied_delta: 0,
                    clamp_reason: None,
                }),
            },
            ResolvedEffect {
                cause: EffectCause::PlanNode(node),
                ordinal: 2,
                atom: EffectAtom::CultivationAdvance {
                    character: actor,
                    realm_id: "qi_refinement".to_string(),
                    realm_name: "Luyện Khí".to_string(),
                    stage: 2,
                    progress_after: 0,
                },
            },
        ];

        let text = describe_authority(&effects);
        let array = first_json_array(&text);
        let parsed: Vec<serde_json::Value> =
            serde_json::from_str(array).expect("mảng phải là JSON");
        assert_eq!(
            parsed.len(),
            2,
            "mảng state_updates phải đúng 1-1 với atom model được đề xuất: {array}"
        );
        for entry in &parsed {
            parse_strict_json::<crate::ai::protocol::ProposedStateUpdate>(
                &serde_json::to_string(entry).unwrap(),
            )
            .unwrap_or_else(|e| panic!("mục không parse được thành wire type: {e}"));
            assert_ne!(
                entry["type"], "cultivation_advance",
                "cultivation_advance KHÔNG được nằm trong state_updates"
            );
        }

        let promo_at = text
            .find("ĐỘT PHÁ ĐÃ XẢY RA")
            .unwrap_or_else(|| panic!("thiếu câu tường thuật đột phá trong prompt: {text}"));
        let array_at = text.find(array).unwrap();
        assert!(
            promo_at > array_at + array.len(),
            "câu đột phá phải nằm SAU mảng state_updates, không chen vào trong: {text}"
        );
        assert!(
            text.contains("player_1 lên Luyện Khí tầng 1"),
            "câu tường thuật phải nói rõ ai lên cảnh giới + tầng nào: {text}"
        );
        assert!(
            text.contains("ngưỡng cấp kế: 440"),
            "phải nêu ngưỡng của cấp kế (need(2) = 440): {text}"
        );

        // Không có đột phá ⇒ không có câu nào, prompt giữ nguyên hình dạng cũ.
        assert_eq!(describe_promotions(&effects[..2]), "");
        assert!(!describe_authority(&effects[..2]).contains("ĐỘT PHÁ"));
    }
}

#[cfg(test)]
mod narrative_vitals_guard_tests {
    use super::{block_text_claims_harm, merge_narrative_vitals, missing_vitals_feedback};
    use crate::ai::protocol::{AgentWireMessage, FinalResultProposal};
    use crate::ai::strict_json::parse_strict_json;
    use crate::domain::action::{ActionResult, ActionStatus};
    use crate::domain::ids::{EntityId, PlanNodeId, RequestId, Revision};
    use crate::domain::narrative_effect_resolver::{NARRATIVE_TURN_ELAPSED_MS, NarrativeAuthority};
    use crate::domain::outcome::{
        CanonicalPatch, CanonicalReceipt, EffectAtom, EffectCause, ResolvedEffect,
        ResolvedStatDelta,
    };

    fn proposal_with_block(kind: &str, text: &str) -> FinalResultProposal {
        let raw = format!(
            r#"{{"protocol_version":2,"type":"final_result","request_id":"turn_v_001",
              "loop_flag":"loop_1","base_revision":1,
              "blocks":[{{"id":"b1","kind":"{kind}","text":"{text}"}}],
              "action_result":{{"status":"success","summary":"ok"}},
              "plan":{{"goal":"g","nodes":[]}},
              "proposed_outcomes":{{"elapsed_game_ms":900000,"nodes":[]}},
              "state_updates":[]}}"#
        );
        let AgentWireMessage::FinalResult(boxed) = parse_strict_json(&raw).expect("payload hợp lệ")
        else {
            panic!("phải là final_result")
        };
        *boxed
    }

    fn player() -> EntityId {
        EntityId::new("player_1").unwrap()
    }

    #[test]
    fn harm_cues_are_recognised() {
        assert!(block_text_claims_harm(
            "Máu trào ra, đất dưới chân nhuộm đỏ."
        ));
        assert!(block_text_claims_harm("MỘT VẾT THƯƠNG bên cổ áo"));
        assert!(!block_text_claims_harm("Gió lùa qua khe cửa."));
    }

    #[test]
    fn harm_narration_without_effects_opens_repair() {
        // Đúng dữ liệu thật NHAT-KY 162: lời kể mô tả "máu đã ngừng trào", "vết thương"
        // nhưng `state_updates` rỗng ⇒ thanh Sinh lực đứng im.
        let proposal = proposal_with_block(
            "action",
            "Ngươi rút dao găm đâm vào ngực. Máu trào ra, một vệt mảnh bên cổ áo.",
        );
        let feedback =
            missing_vitals_feedback(&proposal, &player()).expect("phải nhắc model khai chỉ số");
        assert!(
            feedback.contains("\"type\":\"stat_delta\"")
                && feedback.contains("\"character_id\":\"player_1\""),
            "lời nhắc phải kèm mẫu wire thật: {feedback}"
        );
    }

    #[test]
    fn clean_narration_needs_no_repair() {
        let proposal = proposal_with_block("scene", "Sương tan dần trên mái ngói.");
        assert!(missing_vitals_feedback(&proposal, &player()).is_none());
    }

    #[test]
    fn non_narrative_kinds_never_open_repair() {
        // `system`/`hypothetical` không phải chuyện vừa xảy ra ⇒ không được đòi chỉ số.
        for kind in ["system", "hypothetical"] {
            let proposal = proposal_with_block(kind, "Nếu ngươi hộc máu ở đây thì sao?");
            assert!(
                missing_vitals_feedback(&proposal, &player()).is_none(),
                "kind='{kind}' không được kích hoạt vòng sửa"
            );
        }
    }

    fn delta(target: &str, stat: &str, requested: i64, applied: i64) -> ResolvedStatDelta {
        ResolvedStatDelta {
            target: EntityId::new(target).unwrap(),
            stat: stat.to_string(),
            requested_delta: requested,
            applied_delta: applied,
            clamp_reason: None,
        }
    }

    fn effect(node: &str, ordinal: u32, delta: ResolvedStatDelta) -> ResolvedEffect {
        ResolvedEffect {
            cause: EffectCause::PlanNode(PlanNodeId::new(node).unwrap()),
            ordinal,
            atom: EffectAtom::StatDelta(delta),
        }
    }

    fn authority(effects: Vec<ResolvedEffect>) -> NarrativeAuthority {
        let receipt = CanonicalReceipt {
            request_id: RequestId::new("turn_merge_001").unwrap(),
            base_revision: Revision::new(11),
            new_revision: Revision::new(12),
            elapsed_game_ms: NARRATIVE_TURN_ELAPSED_MS,
            action_result: ActionResult {
                status: ActionStatus::Success,
                summary: "Lượt kể chuyện".to_string(),
            },
            effects: effects.clone(),
            locked_plan_hash: None,
            rules_version: "rules_m1_v1".to_string(),
        };
        let patch = CanonicalPatch {
            effects,
            elapsed_game_ms: NARRATIVE_TURN_ELAPSED_MS,
            system_blocks: Vec::new(),
        };
        NarrativeAuthority {
            receipt,
            patch,
            applied: Vec::new(),
            ignored: Vec::new(),
        }
    }

    #[test]
    fn narrative_vitals_join_receipt_that_has_other_effects() {
        // Đúng dữ liệu thật NHAT-KY 163: kế hoạch chỉ sinh `relationship_change`,
        // `total_elapsed_ms == 0`, nên model tự khai `hp -500`. Trước bản này phần khai
        // đó bị vứt và `Sinh lực` vẫn 18/37.
        let receipt = CanonicalReceipt {
            request_id: RequestId::new("turn_merge_001").unwrap(),
            base_revision: Revision::new(11),
            new_revision: Revision::new(12),
            elapsed_game_ms: 0,
            action_result: ActionResult {
                status: ActionStatus::Success,
                summary: "ok".to_string(),
            },
            effects: vec![ResolvedEffect {
                cause: EffectCause::PlanNode(PlanNodeId::new("n1").unwrap()),
                ordinal: 0,
                atom: EffectAtom::RelationshipChange {
                    owner: EntityId::new("player_1").unwrap(),
                    target: EntityId::new("npc_2").unwrap(),
                    affinity_applied: 5,
                    trust_applied: 2,
                    category: crate::domain::relationship::RelationshipCategory::Acquaintance,
                },
            }],
            locked_plan_hash: None,
            rules_version: "rules_m1_v1".to_string(),
        };
        let patch = CanonicalPatch {
            effects: receipt.effects.clone(),
            elapsed_game_ms: 0,
            system_blocks: Vec::new(),
        };
        let narrative = authority(vec![effect("n1", 0, delta("player_1", "hp", -500, -17))]);

        let (merged_receipt, merged_patch) =
            merge_narrative_vitals(&receipt, &patch, &narrative).expect("phải nối được hp");
        assert_eq!(merged_receipt.effects.len(), 2, "quan hệ + sinh lực");
        assert_eq!(merged_patch.effects.len(), 2);
        let added = &merged_receipt.effects[1];
        assert_eq!(added.ordinal, 1, "ordinal phải nối tiếp, không đè");
        assert!(
            matches!(&added.atom, EffectAtom::StatDelta(d) if d.stat == "hp" && d.applied_delta == -17)
        );
    }

    #[test]
    fn duplicate_stat_delta_is_not_added_twice() {
        let receipt = CanonicalReceipt {
            request_id: RequestId::new("turn_merge_002").unwrap(),
            base_revision: Revision::new(11),
            new_revision: Revision::new(12),
            elapsed_game_ms: 0,
            action_result: ActionResult {
                status: ActionStatus::Success,
                summary: "ok".to_string(),
            },
            effects: vec![effect("n1", 0, delta("player_1", "hp", -5, -5))],
            locked_plan_hash: None,
            rules_version: "rules_m1_v1".to_string(),
        };
        let patch = CanonicalPatch {
            effects: receipt.effects.clone(),
            elapsed_game_ms: 0,
            system_blocks: Vec::new(),
        };
        let narrative = authority(vec![effect("n1", 0, delta("player_1", "hp", -5, -5))]);
        assert!(
            merge_narrative_vitals(&receipt, &patch, &narrative).is_none(),
            "chỉ số đã có sẵn thì không được nhân đôi"
        );
    }
}

#[cfg(test)]
mod loop_flag_echo_tests {
    use super::{earlier_flag_of_this_turn, loop_flag_mismatch_reason, wire_loop_flag};
    use crate::ai::loop_controller::{LoopController, MAX_ECHO_RETRIES};
    use crate::ai::protocol::AgentWireMessage;
    use crate::ai::strict_json::parse_strict_json;

    fn flag_of(payload: &str) -> String {
        let msg: AgentWireMessage = parse_strict_json(payload).expect("payload hợp lệ");
        wire_loop_flag(&msg).to_string()
    }

    const FINAL: &str = r#"{"protocol_version":2,"type":"final_result",
      "request_id":"turn_x","loop_flag":"LOOP","base_revision":1,"blocks":[],
      "action_result":{"status":"success","summary":"ok"},
      "plan":{"goal":"g","nodes":[]},"proposed_outcomes":{"elapsed_game_ms":1,"nodes":[]}}"#;

    #[test]
    fn older_flag_of_same_turn_is_accepted() {
        // Đúng chuỗi thật: loop_1 (sau lỗi JSON) rồi loop_3/loop_4/loop_5.
        for (echoed, current) in [
            ("loop_1", "loop_3"),
            ("loop_1", "loop_2"),
            ("loop_3", "loop_4"),
            ("loop_5", "loop_6"),
        ] {
            assert!(
                earlier_flag_of_this_turn(echoed, current),
                "{echoed} phải thuộc lượt đang ở {current}"
            );
        }
    }

    #[test]
    fn future_or_malformed_flag_is_rejected() {
        assert!(!earlier_flag_of_this_turn("loop_7", "loop_6"));
        assert!(!earlier_flag_of_this_turn("loop_2", "loop_2"));
        assert!(!earlier_flag_of_this_turn("garbage", "loop_6"));
        assert!(loop_flag_mismatch_reason("loop_7", "loop_6").contains("tương lai"));
        assert!(loop_flag_mismatch_reason("nope", "loop_6").contains("định dạng"));
    }

    #[test]
    fn wire_flag_is_read_from_each_variant() {
        assert_eq!(
            flag_of(&FINAL.replace("LOOP", "loop_1")),
            "loop_1",
            "final_result phải echo cờ trong mẫu"
        );
    }

    #[test]
    fn echo_retry_keeps_round_and_is_bounded() {
        let mut ctrl = LoopController::new(true);
        ctrl.advance_round().unwrap();
        ctrl.advance_round().unwrap();
        let before = ctrl.current_loop_flag();
        for _ in 0..MAX_ECHO_RETRIES {
            assert!(ctrl.record_echo_retry(&before));
            // Sửa cờ không được kéo vòng đi.
            assert_eq!(ctrl.current_loop_flag(), before);
        }
        assert!(!ctrl.record_echo_retry(&before), "phải chặn sau trần");
        // Cờ đích khác (vòng kế) có bộ đếm riêng.
        let _ = ctrl.advance_round();
        assert!(ctrl.record_echo_retry(&ctrl.current_loop_flag()));
    }
}

#[cfg(test)]
mod elapsed_band_for_turn_tests {
    use super::elapsed_band_for_turn;
    use crate::domain::turn_elapsed_band::{COMBAT_BAND, NARRATIVE_BAND};

    /// Lượt có resolver tất định ⇒ **không** kẹp: con số của resolver là sự thật cơ học
    /// (đi 45 phút, luyện 10 ngày). Kẹp nó sẽ bóp méo mô phỏng.
    #[test]
    fn deterministic_authority_is_never_clamped() {
        assert!(elapsed_band_for_turn(false, false, None, true).is_none());
        assert!(elapsed_band_for_turn(true, false, Some(COMBAT_BAND), true).is_none());
    }

    /// Kế hoạch đã duyệt nhưng mọi node trả 0 ms (đánh nhau, nói chuyện) ⇒ đồng hồ đang
    /// đóng băng ở mốc tường thuật, phải kẹp vào dải của **kế hoạch**, không phải dải mặc
    /// định. Đây đúng là lỗi người chơi báo: "đồng hồ chỉ nhích 1 phút".
    #[test]
    fn frozen_plan_uses_the_plan_band_not_the_default_one() {
        let band = elapsed_band_for_turn(true, true, Some(COMBAT_BAND), true)
            .expect("đồng hồ đóng băng thì phải có dải để kẹp");
        assert_eq!(band, COMBAT_BAND);
    }

    /// Kế hoạch đóng băng mà mất dải (đường thoái hoá) ⇒ vẫn phải kẹp, dùng dải tường
    /// thuật làm lưới an toàn. Trả `None` ở đây sẽ để model tự do đặt 3 giây.
    #[test]
    fn frozen_plan_without_band_falls_back_to_the_narrative_band() {
        assert_eq!(
            elapsed_band_for_turn(true, true, None, false),
            Some(NARRATIVE_BAND)
        );
    }

    /// Lượt tường thuật thuần (`need_simulation` chưa có resolver nào) ⇒ dải tường thuật.
    #[test]
    fn pure_narration_turn_uses_the_narrative_band() {
        assert_eq!(
            elapsed_band_for_turn(false, false, None, false),
            Some(NARRATIVE_BAND)
        );
    }
}
