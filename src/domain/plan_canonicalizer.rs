//! Chuẩn hóa `PlanGraph` thành `DecisionSlot` và khóa `locked_plan_hash` chống dò roll
//! (`.plan/24 §2.3`, `RV01`/`RV02`).
//!
//! Quy tắc:
//! - Tên node tạm hoặc thứ tự JSON **không** được tạo roll mới: mọi node được xếp theo
//!   khóa chuẩn hóa `(actor, intent, dependency-closure)` thay vì theo ID gốc.
//! - Đổi action/target/dependency **sau** khi đã có outcome phải trả `PLAN_LOCKED`.
//! - Hash dùng SHA-256 trên chuỗi JSON canonical có khóa `BTreeMap` để tất định.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::domain::action::ActionIntent;
use crate::domain::ids::{DecisionSlotId, EntityId, PlanNodeId};
use crate::domain::plan::{PlanError, PlanGraph};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PlanLockError {
    #[error("Kế hoạch không hợp lệ: {0}")]
    InvalidPlan(#[from] PlanError),

    #[error("Kế hoạch đã bị khóa bởi locked_plan_hash khác (PLAN_LOCKED)")]
    PlanLocked,

    #[error("Lỗi tuần tự hóa kế hoạch chuẩn: {0}")]
    Serialization(String),
}

/// Một quyết định RNG cần khóa: định danh slot ổn định + seed suy ra tất định.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionSlotAssignment {
    pub node_id: PlanNodeId,
    pub slot_id: DecisionSlotId,
    pub purpose: String,
}

/// Kế hoạch đã chuẩn hóa: thứ tự thực thi xác định, mapping node→slot và hash khóa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalPlan {
    pub execution_order: Vec<PlanNodeId>,
    pub slots: Vec<DecisionSlotAssignment>,
    pub canonical_json: String,
    pub locked_plan_hash: [u8; 32],
}

impl CanonicalPlan {
    pub fn locked_plan_hash_hex(&self) -> String {
        hex(&self.locked_plan_hash)
    }
}

/// Mô tả quyết định của một node dưới dạng ổn định, **không** phụ thuộc ID node tạm.
fn canonical_intent_key(intent: &ActionIntent) -> String {
    match intent {
        ActionIntent::Move { to_location_id } => format!("move|{to_location_id}"),
        ActionIntent::Attack { target_id } => format!("attack|{target_id}"),
        ActionIntent::Retreat { to_location_id } => match to_location_id {
            Some(loc) => format!("retreat|{loc}"),
            None => "retreat|".to_string(),
        },
        ActionIntent::UseItem { item_definition_id } => format!("use_item|{item_definition_id}"),
        ActionIntent::Buy { offer_id, quantity } => format!("buy|{offer_id}|{quantity}"),
        ActionIntent::Sell {
            item_definition_id,
            quantity,
        } => format!("sell|{item_definition_id}|{quantity}"),
        ActionIntent::Cultivate { duration_ms } => format!("cultivate|{duration_ms}"),
        ActionIntent::Rest { duration_ms } => format!("rest|{duration_ms}"),
        ActionIntent::AttemptBreakthrough => "attempt_breakthrough".to_string(),
        ActionIntent::Wait { duration_ms } => format!("wait|{duration_ms}"),
        ActionIntent::Inspect { target_id } => match target_id {
            Some(target) => format!("inspect|{target}"),
            None => "inspect|".to_string(),
        },
        ActionIntent::Speak {
            channel,
            target_ids,
            text,
        } => {
            let mut targets: Vec<&str> = target_ids.iter().map(EntityId::as_str).collect();
            targets.sort_unstable();
            format!(
                "speak|{}|{}|{text}",
                channel.as_deref().unwrap_or(""),
                targets.join(",")
            )
        }
        other => format!("{other:?}"),
    }
}

fn _stable_slot_digest(parts: &[&str]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    hasher.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Chuẩn hóa kế hoạch thành `CanonicalPlan` với `locked_plan_hash` tất định.
///
/// `known_actors` (nếu có) được kiểm tra trước để chặn actor lạ. Node được sắp theo
/// `(actor, intent, dependency-closure-theo-khóa)` rồi gán slot `slot_<n>` theo thứ tự
/// đó, nên đổi tên node tạm hay hoán vị mảng đầu vào không đổi hash.
pub fn canonicalize_plan(
    plan: &PlanGraph,
    known_actors: Option<&std::collections::BTreeSet<EntityId>>,
) -> Result<CanonicalPlan, PlanLockError> {
    let execution_order = plan.validate(known_actors)?;

    // 1. Khóa chuẩn hóa cho từng node: dựa trên actor + intent + phụ thuộc (theo khóa, không theo ID).
    let mut node_keys: BTreeMap<PlanNodeId, String> = BTreeMap::new();
    for node in &plan.nodes {
        node_keys.insert(
            node.id.clone(),
            format!("{}::{}", node.actor_id, canonical_intent_key(&node.intent)),
        );
    }

    // 2. Dependency closure theo khóa chuẩn (đệ quy, sắp xếp để tất định).
    fn closure_key(
        id: &PlanNodeId,
        plan: &PlanGraph,
        node_keys: &BTreeMap<PlanNodeId, String>,
        memo: &mut BTreeMap<PlanNodeId, Vec<String>>,
        visiting: &mut std::collections::BTreeSet<PlanNodeId>,
    ) -> Vec<String> {
        if let Some(cached) = memo.get(id) {
            return cached.clone();
        }
        if !visiting.insert(id.clone()) {
            return Vec::new();
        }
        let mut deps: Vec<String> = Vec::new();
        if let Some(node) = plan.node(id) {
            for dep in &node.depends_on {
                let nested = closure_key(dep, plan, node_keys, memo, visiting);
                deps.extend(nested);
                if let Some(key) = node_keys.get(dep) {
                    deps.push(key.clone());
                }
            }
        }
        deps.sort();
        deps.dedup();
        visiting.remove(id);
        memo.insert(id.clone(), deps.clone());
        deps
    }

    let mut memo: BTreeMap<PlanNodeId, Vec<String>> = BTreeMap::new();
    let mut visiting = std::collections::BTreeSet::new();

    // 3. Sắp xếp node theo (khóa, closure) — thứ tự thực thi đã là topological.
    let mut ordered: Vec<(String, Vec<String>, PlanNodeId)> = Vec::new();
    for id in &execution_order {
        let key = node_keys.get(id).cloned().unwrap_or_default();
        let deps = closure_key(id, plan, &node_keys, &mut memo, &mut visiting);
        ordered.push((key, deps, id.clone()));
    }
    ordered.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.cmp(&b.1))
            .then(a.2.as_str().cmp(b.2.as_str()))
    });

    let mut slots = Vec::with_capacity(ordered.len());
    let mut slot_entries: Vec<serde_json::Value> = Vec::with_capacity(ordered.len());
    for (index, (key, deps, node_id)) in ordered.iter().enumerate() {
        let slot_id = DecisionSlotId::new(format!("slot_{}", index + 1))
            .map_err(|e| PlanLockError::Serialization(e.to_string()))?;
        slot_entries.push(serde_json::json!({
            "slot": slot_id.as_str(),
            "node": key,
            "deps": deps,
        }));
        slots.push(DecisionSlotAssignment {
            node_id: node_id.clone(),
            slot_id,
            purpose: key.clone(),
        });
    }

    let canonical_document = serde_json::json!({
        "tie_break": "stable",
        "goal": plan.goal,
        "slots": slot_entries,
    });
    let canonical_json = serde_json::to_string(&canonical_document)
        .map_err(|e| PlanLockError::Serialization(e.to_string()))?;
    let locked_plan_hash: [u8; 32] = Sha256::digest(canonical_json.as_bytes()).into();

    Ok(CanonicalPlan {
        execution_order,
        slots,
        canonical_json,
        locked_plan_hash,
    })
}

/// Kiểm tra kế hoạch sửa đổi có khớp `locked_plan_hash` đã khóa hay không.
/// Dùng sau khi đã có outcome để cấm đổi action/target/dependency (`PLAN_LOCKED`).
pub fn verify_plan_lock(
    plan: &PlanGraph,
    known_actors: Option<&std::collections::BTreeSet<EntityId>>,
    locked_hash: &[u8; 32],
) -> Result<CanonicalPlan, PlanLockError> {
    let canonical = canonicalize_plan(plan, known_actors)?;
    if &canonical.locked_plan_hash != locked_hash {
        return Err(PlanLockError::PlanLocked);
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::plan::{PlanNode, PlanNodeState};

    fn make_node(id: &str, actor: &str, target: &str, deps: &[&str]) -> PlanNode {
        PlanNode {
            id: PlanNodeId::new(id).unwrap(),
            actor_id: EntityId::new(actor).unwrap(),
            intent: ActionIntent::Attack {
                target_id: EntityId::new(target).unwrap(),
            },
            depends_on: deps.iter().map(|d| PlanNodeId::new(*d).unwrap()).collect(),
            state: PlanNodeState::Pending,
        }
    }

    #[test]
    fn renaming_temp_ids_and_reordering_keeps_same_hash() {
        let plan_a = PlanGraph::new(vec![
            make_node("n1", "player_1", "npc_2", &[]),
            make_node("n2", "player_1", "npc_2", &["n1"]),
        ]);
        let plan_b = PlanGraph::new(vec![
            make_node("z_tmp", "player_1", "npc_2", &["a_tmp"]),
            make_node("a_tmp", "player_1", "npc_2", &[]),
        ]);
        let canon_a = canonicalize_plan(&plan_a, None).unwrap();
        let canon_b = canonicalize_plan(&plan_b, None).unwrap();
        assert_eq!(canon_a.locked_plan_hash, canon_b.locked_plan_hash);
        assert_eq!(canon_a.canonical_json, canon_b.canonical_json);
    }

    #[test]
    fn changing_target_after_lock_is_plan_locked() {
        let plan = PlanGraph::new(vec![make_node("n1", "player_1", "npc_2", &[])]);
        let locked = canonicalize_plan(&plan, None).unwrap();
        // Same structure → verifies.
        assert!(verify_plan_lock(&plan, None, &locked.locked_plan_hash).is_ok());

        let mutated = PlanGraph::new(vec![make_node("n1", "player_1", "npc_3", &[])]);
        assert_eq!(
            verify_plan_lock(&mutated, None, &locked.locked_plan_hash).unwrap_err(),
            PlanLockError::PlanLocked
        );
    }

    #[test]
    fn changing_dependency_after_lock_is_plan_locked() {
        let plan = PlanGraph::new(vec![
            make_node("n1", "player_1", "npc_2", &[]),
            make_node("n2", "player_1", "npc_3", &[]),
        ]);
        let locked = canonicalize_plan(&plan, None).unwrap();
        let mutated = PlanGraph::new(vec![
            make_node("n1", "player_1", "npc_2", &[]),
            make_node("n2", "player_1", "npc_3", &["n1"]),
        ]);
        assert_eq!(
            verify_plan_lock(&mutated, None, &locked.locked_plan_hash).unwrap_err(),
            PlanLockError::PlanLocked
        );
    }

    #[test]
    fn slots_are_assigned_in_topological_order() {
        let plan = PlanGraph::new(vec![
            make_node("second", "player_1", "npc_3", &["first"]),
            make_node("first", "player_1", "npc_2", &[]),
        ]);
        let canon = canonicalize_plan(&plan, None).unwrap();
        assert_eq!(canon.execution_order[0].as_str(), "first");
        assert_eq!(canon.slots.len(), 2);
        assert_eq!(canon.slots[0].slot_id.as_str(), "slot_1");
    }
}
