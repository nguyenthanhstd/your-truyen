//! Thực thi một node của kế hoạch đã duyệt (`NHAT-KY 114`).
//!
//! `turn_runner` duyệt `execution_order` của kế hoạch và gọi module này cho từng node,
//! truyền vào **snapshot đang chạy** (đã tiến hoá bởi các node trước). Nhờ vậy node 2
//! thấy hệ quả của node 1: đã trừ vật phẩm, đã trừ tiền, đã đổi vị trí, đã tăng chỉ số.
//!
//! Trước bản này, `turn_runner` chỉ nhận `ActionIntent::Move`; mọi kế hoạch có
//! `attack/buy/use_item/interact/cultivate` đều trả
//! `Kế hoạch chứa hành động chưa hỗ trợ ở milestone hiện tại`.
//!
//! Bất biến:
//! - Mỗi `ResolvedEffect` trả ra đã được gán `EffectCause::PlanNode(node_id)` với
//!   `ordinal` 0-based duy nhất theo cause (yêu cầu của `CanonicalReceipt::validate`).
//! - Hành động chưa có resolver tất định (nói, nghỉ, ngắm, chờ…) trả về node **rỗng**
//!   (0 hiệu lực, 0 ms) thay vì làm hỏng cả kế hoạch hỗn hợp.
//! - Không đọc/ghi DB ngoài `load_catalog`/`load_offers` (nguồn dữ liệu tĩnh của rule pack).

use rusqlite::Connection;

use crate::domain::ability_resolver::{AbilityUseInput, resolve_use_ability};
use crate::domain::action::{ActionIntent, ActionResult, ActionStatus};
use crate::domain::combat_resolver::{
    CombatRules, ExchangeContext, resolve_exchange, resolve_retreat, seed_for_save,
};
use crate::domain::cultivation_resolver::{
    CultivationRules, resolve_breakthrough, resolve_practice_for,
};
use crate::domain::effect_resolver::resolve_apply_effect;
use crate::domain::ids::{DecisionSlotId, PlanNodeId, RequestId, Revision};
use crate::domain::item_resolver::{ResolveContext, resolve_buy, resolve_sell, resolve_use_item};
use crate::domain::movement_resolver::resolve_move;
use crate::domain::outcome::{CanonicalPatch, CanonicalReceipt, EffectCause, ResolvedEffect};
use crate::domain::plan::PlanNode;
use crate::domain::relationship::{RelationshipContext, RelationshipRules, resolve_interaction};
use crate::domain::timeline_scheduler::TimelinePhase;
use crate::domain::world::WorldSnapshot;

/// Thiện cảm/tin tưởng cộng thêm cho một lượt trò chuyện thân thiện có xác định.
pub const FRIENDLY_AFFINITY_DELTA: i32 = 5;
pub const FRIENDLY_TRUST_DELTA: i32 = 2;

/// Lỗi thực thi **một** node, phân biệt lỗi còn cứu được với lỗi phải huỷ lượt.
///
/// `turn_runner` không được đối xử như nhau với hai loại này (NHAT-KY 134):
/// - `Skippable`: người chơi/model yêu cầu một việc **bất khả** trong trạng thái hiện tại
///   (NPC không ở đây, đang bị bất động, hết hàng…). Ghi một block `System` giải thích rồi
///   chạy tiếp các node còn lại — bằng không, một bước vụn làm mất cả lượt truyện.
/// - `Fatal`: dữ liệu hỏng hoặc tràn số, không được đoán hộ; cả lượt phải dừng.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeFailure {
    Skippable(String),
    Fatal(String),
}

impl NodeFailure {
    /// Phân loại theo mã lỗi domain: `ACTION_BLOCKED` là ý định bất khả (bỏ qua được),
    /// mọi mã khác là bất biến/hỏng dữ liệu (không được bỏ qua).
    fn from_domain(prefix: &str, err: &crate::domain::errors::DomainError) -> Self {
        use crate::domain::errors::ErrorCode;
        let message = format!("{prefix}: {err}");
        match err.code() {
            ErrorCode::ActionBlocked | ErrorCode::UnsupportedInCurrentMilestone => {
                Self::Skippable(message)
            }
            _ => Self::Fatal(message),
        }
    }

    /// Thông điệp tiếng Việt để ghi vào block `System` hoặc báo lỗi lượt.
    pub fn message(&self) -> &str {
        match self {
            Self::Skippable(msg) | Self::Fatal(msg) => msg,
        }
    }
}

impl From<String> for NodeFailure {
    /// Lỗi hạ tầng (đọc catalog/offer, cấp slot) không phải ý định bất khả ⇒ luôn `Fatal`.
    fn from(message: String) -> Self {
        Self::Fatal(message)
    }
}

/// Kết quả thực thi một node: biên nhận cục bộ + patch để tiến hoá snapshot.
pub struct NodeExecution {
    pub receipt: CanonicalReceipt,
    pub patch: CanonicalPatch,
    /// Pha dùng cho `timeline_events` (scheduler sắp thứ tự theo pha).
    pub phase: TimelinePhase,
    /// Payload JSON ghi vào `timeline_events.payload_json`.
    pub payload: serde_json::Value,
    /// `Some(lý do)` khi node bị **bỏ qua** vì ý định bất khả (không phải lỗi lượt).
    ///
    /// `turn_runner` dùng giá trị này để ghi một block `System` cho người chơi và đánh
    /// dấu lượt là `Partial` thay vì huỷ cả lượt (NHAT-KY 134).
    pub skipped_reason: Option<String>,
}

impl NodeExecution {
    /// Node bị bỏ qua: 0 hiệu lực, 0 ms, kèm lý do để `turn_runner` giải thích cho người chơi.
    fn skipped(
        node_id: &PlanNodeId,
        request_id: &RequestId,
        base_revision: Revision,
        reason: String,
    ) -> Self {
        let mut execution = Self::empty(node_id, request_id, base_revision);
        execution.receipt.action_result.summary = format!("Bỏ qua bước: {reason}");
        execution.payload = serde_json::json!({
            "node_id": node_id.as_str(),
            "skipped": true,
            "reason": reason,
        });
        execution.skipped_reason = Some(reason);
        execution
    }

    /// Node không có resolver tất định: giữ chỗ để kế hoạch hỗn hợp vẫn commit được.
    fn empty(node_id: &PlanNodeId, request_id: &RequestId, base_revision: Revision) -> Self {
        Self {
            receipt: CanonicalReceipt {
                request_id: request_id.clone(),
                base_revision,
                new_revision: base_revision,
                elapsed_game_ms: 0,
                action_result: ActionResult {
                    status: ActionStatus::Informational,
                    summary: "Bước không làm thay đổi trạng thái thế giới".to_string(),
                },
                effects: Vec::new(),
                locked_plan_hash: None,
                rules_version: "rules_m1_v1".to_string(),
            },
            patch: CanonicalPatch {
                effects: Vec::new(),
                elapsed_game_ms: 0,
                system_blocks: Vec::new(),
            },
            phase: TimelinePhase::Effect,
            payload: serde_json::json!({ "node_id": node_id.as_str(), "no_effect": true }),
            skipped_reason: None,
        }
    }
}

/// Pha của node theo loại hành động (dùng cho `TimelineEvent`).
pub fn phase_for_intent(intent: &ActionIntent) -> TimelinePhase {
    match intent {
        ActionIntent::Move { .. } | ActionIntent::Retreat { .. } => TimelinePhase::Move,
        ActionIntent::Attack { .. } | ActionIntent::UseAbility { .. } => TimelinePhase::Attack,
        ActionIntent::Speak { .. }
        | ActionIntent::Interact { .. }
        | ActionIntent::Delegate { .. } => TimelinePhase::Cast,
        _ => TimelinePhase::Effect,
    }
}

/// Payload mô tả node để ghi vào `timeline_events` (không chứa dữ liệu người chơi gõ).
pub fn payload_for_node(
    node_id: &PlanNodeId,
    actor: &str,
    intent: &ActionIntent,
) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("node_id".to_string(), serde_json::json!(node_id.as_str()));
    map.insert("actor_id".to_string(), serde_json::json!(actor));
    match intent {
        ActionIntent::Move { to_location_id } => {
            map.insert(
                "to_location_id".to_string(),
                serde_json::json!(to_location_id.as_str()),
            );
        }
        ActionIntent::Attack { target_id } => {
            map.insert(
                "target_id".to_string(),
                serde_json::json!(target_id.as_str()),
            );
        }
        ActionIntent::Buy { offer_id, quantity } => {
            map.insert("offer_id".to_string(), serde_json::json!(offer_id));
            map.insert("quantity".to_string(), serde_json::json!(quantity));
        }
        ActionIntent::Sell {
            item_definition_id,
            quantity,
        } => {
            map.insert(
                "item_definition_id".to_string(),
                serde_json::json!(item_definition_id.as_str()),
            );
            map.insert("quantity".to_string(), serde_json::json!(quantity));
        }
        ActionIntent::UseItem { item_definition_id } => {
            map.insert(
                "item_definition_id".to_string(),
                serde_json::json!(item_definition_id.as_str()),
            );
        }
        ActionIntent::Interact { target_id, .. } => {
            map.insert(
                "target_id".to_string(),
                serde_json::json!(target_id.as_str()),
            );
        }
        ActionIntent::ApplyEffect {
            target_id,
            effect_def_id,
            ..
        } => {
            map.insert(
                "target_id".to_string(),
                serde_json::json!(target_id.as_str()),
            );
            map.insert(
                "effect_def_id".to_string(),
                serde_json::json!(effect_def_id),
            );
        }
        ActionIntent::UseAbility {
            ability_id,
            target_ids,
        } => {
            map.insert(
                "ability_id".to_string(),
                serde_json::json!(ability_id.as_str()),
            );
            map.insert(
                "target_ids".to_string(),
                serde_json::json!(
                    target_ids
                        .iter()
                        .map(|t| t.as_str().to_string())
                        .collect::<Vec<_>>()
                ),
            );
        }
        _ => {}
    }
    serde_json::Value::Object(map)
}

/// Thực thi một node trên `world` (snapshot đang chạy).
///
/// Trả `Err(NodeFailure::Skippable)` khi hành động **bất khả trong trạng thái hiện tại**
/// (`ACTION_BLOCKED`): người gọi phải chạy tiếp các node còn lại và giải thích bằng một
/// block `System`. `Err(NodeFailure::Fatal)` là dữ liệu hỏng — dừng lượt (NHAT-KY 134).
pub fn execute_node(
    conn: &Connection,
    world: &WorldSnapshot,
    node: &PlanNode,
    request_id: &RequestId,
    base_revision: Revision,
) -> Result<NodeExecution, NodeFailure> {
    match execute_node_inner(conn, world, node, request_id, base_revision) {
        Ok(execution) => Ok(execution),
        Err(NodeFailure::Skippable(reason)) => Ok(NodeExecution::skipped(
            &node.id,
            request_id,
            base_revision,
            reason,
        )),
        Err(fatal) => Err(fatal),
    }
}

fn execute_node_inner(
    conn: &Connection,
    world: &WorldSnapshot,
    node: &PlanNode,
    request_id: &RequestId,
    base_revision: Revision,
) -> Result<NodeExecution, NodeFailure> {
    let node_id = &node.id;
    let actor = &node.actor_id;
    let node_err = |prefix: &str| {
        let prefix = prefix.to_string();
        move |e: crate::domain::errors::DomainError| NodeFailure::from_domain(&prefix, &e)
    };

    // Hành động chưa có resolver tất định: giữ chỗ, không làm hỏng kế hoạch hỗn hợp.
    let (receipt, patch) = match &node.intent {
        ActionIntent::Move { to_location_id } => resolve_move(
            world,
            actor,
            to_location_id,
            node_id.clone(),
            request_id,
            base_revision,
            world.game_time_ms,
        )
        .map_err(node_err("Hành động di chuyển bị chặn"))?,
        ActionIntent::Retreat {
            to_location_id: Some(to_location_id),
        } => {
            let effect = resolve_retreat(world, actor, to_location_id, node_id, 0)
                .map_err(node_err("Hành động lùi bị chặn"))?;
            let effects = vec![effect];
            (
                simple_receipt(
                    request_id,
                    base_revision,
                    0,
                    effects.clone(),
                    "Lùi về vị trí an toàn",
                ),
                CanonicalPatch {
                    effects,
                    elapsed_game_ms: 0,
                    system_blocks: Vec::new(),
                },
            )
        }
        ActionIntent::UseItem { item_definition_id } => {
            let catalog = load_catalog(conn)?;
            let resolve_ctx = ResolveContext {
                actor,
                node_id: node_id.clone(),
                request_id,
                base_revision,
            };
            let (receipt, patch, _) =
                resolve_use_item(world, &catalog, &resolve_ctx, item_definition_id)
                    .map_err(node_err("Không thể dùng vật phẩm"))?;
            (receipt, patch)
        }
        ActionIntent::Buy { offer_id, quantity } => {
            let catalog = load_catalog(conn)?;
            let offers = load_offers(conn, world.requested_revision)?;
            let resolve_ctx = ResolveContext {
                actor,
                node_id: node_id.clone(),
                request_id,
                base_revision,
            };
            let (receipt, patch, _) = resolve_buy(
                world,
                &catalog,
                &offers,
                &resolve_ctx,
                offer_id,
                *quantity,
                crate::domain::item::DEFAULT_CURRENCY,
            )
            .map_err(node_err("Không thể mua"))?;
            (receipt, patch)
        }
        ActionIntent::Sell {
            item_definition_id,
            quantity,
        } => {
            let catalog = load_catalog(conn)?;
            let offers = load_offers(conn, world.requested_revision)?;
            let resolve_ctx = ResolveContext {
                actor,
                node_id: node_id.clone(),
                request_id,
                base_revision,
            };
            let (receipt, patch, _) = resolve_sell(
                world,
                &catalog,
                &offers,
                &resolve_ctx,
                item_definition_id,
                *quantity,
                crate::domain::item::DEFAULT_CURRENCY,
            )
            .map_err(node_err("Không thể bán"))?;
            (receipt, patch)
        }
        ActionIntent::Interact { target_id, .. } => {
            let rules = RelationshipRules::default();
            let rel_ctx = RelationshipContext {
                node_id,
                request_id,
                base_revision,
            };
            let (receipt, patch, _) = resolve_interaction(
                world,
                &rules,
                actor,
                target_id,
                FRIENDLY_AFFINITY_DELTA,
                FRIENDLY_TRUST_DELTA,
                &rel_ctx,
            )
            .map_err(node_err("Không thể tương tác"))?;
            (receipt, patch)
        }
        ActionIntent::Attack { target_id } => {
            let rules = CombatRules::default();
            let seed = seed_for_save(world);
            // Slot theo (seed, request, node): hai node tấn công trong cùng request không
            // được dùng chung slot quyết định.
            let slot = |name: &str| {
                DecisionSlotId::new(format!(
                    "{seed:016x}:{}:{}:{name}",
                    request_id.as_str(),
                    node_id.as_str()
                ))
                .map_err(|e| format!("Không thể cấp slot {name}: {e}"))
            };
            let hit_slot = slot("combat_hit")?;
            let counter_slot = slot("combat_counter")?;
            let exchange_ctx = ExchangeContext {
                node_id,
                request_id,
                base_revision,
                hit_slot: &hit_slot,
                counter_slot: &counter_slot,
            };
            let outcome = resolve_exchange(world, &rules, actor, target_id, &exchange_ctx)
                .map_err(node_err("Không thể tấn công"))?;
            (outcome.receipt, outcome.patch)
        }
        ActionIntent::Cultivate { duration_ms } => {
            let (receipt, patch, _) = resolve_practice_for(
                world,
                &CultivationRules::default(),
                actor,
                node_id,
                request_id,
                base_revision,
                *duration_ms,
            )
            .map_err(node_err("Không thể tu luyện"))?;
            (receipt, patch)
        }
        ActionIntent::ApplyEffect {
            target_id,
            effect_def_id,
            tags,
            expires_in_ms,
        } => {
            let (receipt, patch) = resolve_apply_effect(
                world,
                target_id,
                effect_def_id,
                tags,
                *expires_in_ms,
                node_id.clone(),
                request_id,
                base_revision,
            )
            .map_err(node_err("Không thể gán hiệu ứng trạng thái"))?;
            (receipt, patch)
        }
        ActionIntent::UseAbility {
            ability_id,
            target_ids,
        } => {
            // Nguồn dữ liệu pháp môn là bản lưu, không phải model: đọc `ability_definitions`
            // + `character_abilities` ở revision đang đọc rồi tra đúng một dòng.
            let rows = crate::storage::snapshot_reader::read_ability_loadout(
                conn,
                world.requested_revision,
                actor,
            )
            .map_err(|e| format!("Không đọc được danh sách pháp môn: {e}"))?;
            let row = rows
                .iter()
                .find(|r| r.ability_id == ability_id.as_str())
                .ok_or_else(|| {
                    NodeFailure::Skippable(format!(
                        "Không có pháp môn '{}' trong người để thi triển",
                        ability_id.as_str()
                    ))
                })?;
            let input = AbilityUseInput {
                ability_id: row.ability_id.as_str(),
                name: row.name.as_str(),
                state: row.state.as_str(),
                requires_realm: row.requires_realm.as_deref(),
                requires_level: row.requires_level,
                cost_qi: row.cost_qi,
                cost_stamina: row.cost_stamina,
                cooldown_until_ms: row.cooldown_until_ms,
            };
            let (receipt, patch) = resolve_use_ability(
                world,
                actor,
                &input,
                target_ids,
                node_id.clone(),
                request_id,
                base_revision,
            )
            .map_err(node_err("Không thể thi triển pháp môn"))?;
            (receipt, patch)
        }
        ActionIntent::AttemptBreakthrough => {
            let (receipt, patch, _) = resolve_breakthrough(
                world,
                &CultivationRules::default(),
                actor,
                node_id,
                request_id,
                base_revision,
            )
            .map_err(node_err("Không thể đột phá"))?;
            (receipt, patch)
        }
        // Nghỉ ngơi là hành động **trôi thời gian**: không có hiệu lực tức thời nào, nhưng
        // phần hồi phục `hp/qi/stamina` do `vital_recovery` quyết định **theo elapsed của
        // lượt**. Trước bản này `Rest` rơi vào nhánh `_ =>` trả node rỗng 0 ms, nên câu
        // "Ta nằm nghỉ một canh giờ" không trôi phút nào và cũng chẳng hồi máu (F16).
        ActionIntent::Rest { duration_ms } => {
            let cap = crate::domain::cultivation_resolver::MAX_PRACTICE_SESSIONS_PER_TURN
                .saturating_mul(crate::domain::cultivation_resolver::PRACTICE_SESSION_MS);
            let elapsed = if *duration_ms == 0 {
                crate::domain::narrative_effect_resolver::NARRATIVE_TURN_ELAPSED_MS
            } else {
                (*duration_ms).min(cap)
            };
            (
                simple_receipt(
                    request_id,
                    base_revision,
                    elapsed,
                    Vec::new(),
                    "Nghỉ ngơi hồi sức",
                ),
                CanonicalPatch {
                    effects: Vec::new(),
                    elapsed_game_ms: elapsed,
                    system_blocks: Vec::new(),
                },
            )
        }
        // Chưa có resolver tất định cho các hành động tự sự; node rỗng vẫn hợp lệ.
        _ => {
            return Ok(NodeExecution::empty(node_id, request_id, base_revision));
        }
    };

    let effects = renumber(receipt.effects.clone(), node_id);
    Ok(NodeExecution {
        phase: phase_for_intent(&node.intent),
        payload: payload_for_node(node_id, actor.as_str(), &node.intent),
        receipt: CanonicalReceipt { effects, ..receipt },
        patch: CanonicalPatch {
            effects: renumber(patch.effects, node_id),
            ..patch
        },
        skipped_reason: None,
    })
}

/// Gán lại cause/ordinal để mỗi hiệu lực thuộc đúng node với ordinal 0-based duy nhất.
fn renumber(effects: Vec<ResolvedEffect>, node_id: &PlanNodeId) -> Vec<ResolvedEffect> {
    effects
        .into_iter()
        .enumerate()
        .map(|(ordinal, effect)| ResolvedEffect {
            cause: EffectCause::PlanNode(node_id.clone()),
            ordinal: u32::try_from(ordinal).unwrap_or(u32::MAX),
            atom: effect.atom,
        })
        .collect()
}

fn simple_receipt(
    request_id: &RequestId,
    base_revision: Revision,
    elapsed_game_ms: u64,
    effects: Vec<ResolvedEffect>,
    summary: &str,
) -> CanonicalReceipt {
    CanonicalReceipt {
        request_id: request_id.clone(),
        base_revision,
        new_revision: base_revision,
        elapsed_game_ms,
        action_result: ActionResult {
            status: ActionStatus::Success,
            summary: summary.to_string(),
        },
        effects,
        locked_plan_hash: None,
        rules_version: "rules_m1_v1".to_string(),
    }
}

fn load_catalog(conn: &Connection) -> Result<crate::domain::item::ItemCatalog, String> {
    crate::engine::turn_runner::load_catalog(conn)
}

fn load_offers(
    conn: &Connection,
    revision: Revision,
) -> Result<Vec<crate::domain::item::ShopOffer>, String> {
    crate::engine::turn_runner::load_offers(conn, revision)
}
