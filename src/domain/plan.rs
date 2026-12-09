//! Đồ thị kế hoạch nhiều actor (`.plan/24 §1.1`): kiểm tra chu trình DAG, giữ chỗ
//! tài nguyên và xác định các node nằm trên đường phụ thuộc của ý định người chơi.
//!
//! Tệp này là logic thuần: 0 I/O, 0 GUI, không phụ thuộc tầng trên.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::action::ActionIntent;
use crate::domain::ids::{EntityId, PlanNodeId};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PlanError {
    #[error("Kế hoạch rỗng: cần ít nhất một node")]
    EmptyPlan,

    #[error("Node '{0}' xuất hiện trùng lặp trong kế hoạch")]
    DuplicateNode(PlanNodeId),

    #[error("Node '{node}' phụ thuộc node không tồn tại '{dependency}'")]
    UnknownDependency {
        node: PlanNodeId,
        dependency: PlanNodeId,
    },

    #[error("Node '{0}' không được phụ thuộc chính nó")]
    SelfDependency(PlanNodeId),

    #[error("Kế hoạch có chu trình phụ thuộc tại node '{0}'")]
    CycleDetected(PlanNodeId),

    #[error("Node '{node}' thuộc actor không tồn tại '{actor}'")]
    UnknownActor { node: PlanNodeId, actor: EntityId },

    #[error("Giữ chỗ tài nguyên '{resource}' bị âm ({amount})")]
    NegativeReservation { resource: String, amount: i64 },

    #[error("Cộng dồn giữ chỗ tài nguyên '{resource}' bị tràn số i64")]
    ArithmeticOverflow { resource: String },
}

/// Trạng thái thực thi của một node trong đồ thị kế hoạch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanNodeState {
    Pending,
    InProgress,
    Completed,
    Skipped,
    Failed,
}

/// Một node hành động của một actor kèm phụ thuộc lên các node khác.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanNode {
    pub id: PlanNodeId,
    pub actor_id: EntityId,
    pub intent: ActionIntent,
    #[serde(default)]
    pub depends_on: Vec<PlanNodeId>,
    #[serde(default = "default_node_state")]
    pub state: PlanNodeState,
}

fn default_node_state() -> PlanNodeState {
    PlanNodeState::Pending
}

/// Giữ chỗ tài nguyên có giới hạn (linh lực, vật phẩm, thời gian) cho từng node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceReservation {
    #[serde(default)]
    pub resources: BTreeMap<String, i64>,
}

impl ResourceReservation {
    /// Cộng dồn giữ chỗ của mọi node theo thứ tự xác định (`BTreeMap`) để kết quả
    /// tất định bất kể thứ tự JSON đầu vào.
    ///
    /// Trả lỗi thay vì bão hòa/tràn số: một tổng bị tràn nghĩa là dữ liệu kế hoạch
    /// không đáng tin, phải hủy cả batch trước khi commit.
    pub fn aggregate<'a>(
        reservations: impl IntoIterator<Item = &'a ResourceReservation>,
    ) -> Result<Self, PlanError> {
        let mut totals: BTreeMap<String, i64> = BTreeMap::new();
        for reservation in reservations {
            for (name, amount) in &reservation.resources {
                let slot = totals.entry(name.clone()).or_insert(0);
                *slot = slot
                    .checked_add(*amount)
                    .ok_or_else(|| PlanError::ArithmeticOverflow {
                        resource: name.clone(),
                    })?;
            }
        }
        Ok(Self { resources: totals })
    }

    pub fn validate(&self) -> Result<(), PlanError> {
        for (resource, amount) in &self.resources {
            if *amount < 0 {
                return Err(PlanError::NegativeReservation {
                    resource: resource.clone(),
                    amount: *amount,
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanGraph {
    pub nodes: Vec<PlanNode>,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub reservations: BTreeMap<PlanNodeId, ResourceReservation>,
}

impl PlanGraph {
    pub fn new(nodes: Vec<PlanNode>) -> Self {
        Self {
            nodes,
            goal: String::new(),
            reservations: BTreeMap::new(),
        }
    }

    /// Kiểm tra cấu trúc DAG: node không trùng, phụ thuộc tồn tại, không tự phụ thuộc,
    /// không có chu trình (topological sort) và actor tồn tại khi truyền allowlist.
    ///
    /// Trả về thứ tự topological xác định (tie-break theo `PlanNodeId`) để mọi bước
    /// mô phỏng/xác minh chạy cùng một thứ tự.
    pub fn validate(
        &self,
        known_actors: Option<&BTreeSet<EntityId>>,
    ) -> Result<Vec<PlanNodeId>, PlanError> {
        if self.nodes.is_empty() {
            return Err(PlanError::EmptyPlan);
        }

        let mut by_id: BTreeMap<&PlanNodeId, &PlanNode> = BTreeMap::new();
        for node in &self.nodes {
            if by_id.insert(&node.id, node).is_some() {
                return Err(PlanError::DuplicateNode(node.id.clone()));
            }
        }

        for node in &self.nodes {
            if let Some(actors) = known_actors
                && !actors.contains(&node.actor_id)
            {
                return Err(PlanError::UnknownActor {
                    node: node.id.clone(),
                    actor: node.actor_id.clone(),
                });
            }
            for dep in &node.depends_on {
                if dep == &node.id {
                    return Err(PlanError::SelfDependency(node.id.clone()));
                }
                if !by_id.contains_key(dep) {
                    return Err(PlanError::UnknownDependency {
                        node: node.id.clone(),
                        dependency: dep.clone(),
                    });
                }
            }
        }

        for reservation in self.reservations.values() {
            reservation.validate()?;
        }

        // Kahn topological sort, tie-break theo ID để tất định.
        let mut indegree: BTreeMap<&PlanNodeId, usize> = BTreeMap::new();
        let mut dependents: BTreeMap<&PlanNodeId, BTreeSet<&PlanNodeId>> = BTreeMap::new();
        for node in &self.nodes {
            indegree.entry(&node.id).or_insert(0);
            for dep in &node.depends_on {
                *indegree.entry(&node.id).or_insert(0) += 1;
                dependents.entry(dep).or_default().insert(&node.id);
            }
        }

        let mut ready: BTreeSet<&PlanNodeId> = indegree
            .iter()
            .filter(|(_, degree)| **degree == 0)
            .map(|(id, _)| *id)
            .collect();
        let mut order: Vec<PlanNodeId> = Vec::with_capacity(self.nodes.len());
        let mut emitted: BTreeSet<&PlanNodeId> = BTreeSet::new();

        while let Some(next) = ready.iter().next().copied() {
            ready.remove(next);
            order.push(next.clone());
            emitted.insert(next);
            if let Some(children) = dependents.get(next) {
                for child in children {
                    let degree = indegree.get_mut(child).expect("child must be a node");
                    *degree -= 1;
                    if *degree == 0 {
                        ready.insert(child);
                    }
                }
            }
        }

        if order.len() != self.nodes.len() {
            let stuck = self
                .nodes
                .iter()
                .map(|n| &n.id)
                .find(|id| !emitted.contains(*id))
                .cloned()
                .expect("cycle implies a node that was not emitted");
            return Err(PlanError::CycleDetected(stuck));
        }

        Ok(order)
    }

    pub fn node(&self, id: &PlanNodeId) -> Option<&PlanNode> {
        self.nodes.iter().find(|node| &node.id == id)
    }

    /// Tập node cùng các tổ tiên phụ thuộc của node gốc (bao gồm chính nó).
    pub fn dependency_closure(&self, roots: &[PlanNodeId]) -> BTreeSet<PlanNodeId> {
        let mut closure: BTreeSet<PlanNodeId> = BTreeSet::new();
        let mut stack: Vec<PlanNodeId> = roots.to_vec();
        while let Some(id) = stack.pop() {
            if !closure.insert(id.clone()) {
                continue;
            }
            if let Some(node) = self.node(&id) {
                for dep in &node.depends_on {
                    stack.push(dep.clone());
                }
            }
        }
        closure
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ids::LocationId;

    fn node(id: &str, actor: &str, deps: &[&str]) -> PlanNode {
        PlanNode {
            id: PlanNodeId::new(id).unwrap(),
            actor_id: EntityId::new(actor).unwrap(),
            intent: ActionIntent::Move {
                to_location_id: LocationId::new("loc_outer_courtyard").unwrap(),
            },
            depends_on: deps.iter().map(|d| PlanNodeId::new(*d).unwrap()).collect(),
            state: PlanNodeState::Pending,
        }
    }

    #[test]
    fn validates_linear_dag_and_returns_topological_order() {
        let graph = PlanGraph::new(vec![
            node("n2", "player_1", &["n1"]),
            node("n1", "player_1", &[]),
            node("n3", "npc_2", &["n2"]),
        ]);
        let order: Vec<String> = graph
            .validate(None)
            .unwrap()
            .iter()
            .map(|id| id.as_str().to_string())
            .collect();
        assert_eq!(order, vec!["n1", "n2", "n3"]);
    }

    #[test]
    fn detects_cycles_unknown_deps_and_duplicates() {
        let cyclic = PlanGraph::new(vec![node("a", "p", &["b"]), node("b", "p", &["a"])]);
        assert!(matches!(
            cyclic.validate(None),
            Err(PlanError::CycleDetected(_))
        ));

        let dangling = PlanGraph::new(vec![node("a", "p", &["missing"])]);
        assert!(matches!(
            dangling.validate(None),
            Err(PlanError::UnknownDependency { .. })
        ));

        let duplicate = PlanGraph::new(vec![node("a", "p", &[]), node("a", "p", &[])]);
        assert!(matches!(
            duplicate.validate(None),
            Err(PlanError::DuplicateNode(_))
        ));

        let self_dep = PlanGraph::new(vec![node("a", "p", &["a"])]);
        assert!(matches!(
            self_dep.validate(None),
            Err(PlanError::SelfDependency(_))
        ));

        assert!(matches!(
            PlanGraph::new(vec![]).validate(None),
            Err(PlanError::EmptyPlan)
        ));
    }

    #[test]
    fn rejects_unknown_actor_and_negative_reservation() {
        let mut actors = BTreeSet::new();
        actors.insert(EntityId::new("player_1").unwrap());
        let graph = PlanGraph::new(vec![node("n1", "npc_unknown", &[])]);
        assert!(matches!(
            graph.validate(Some(&actors)),
            Err(PlanError::UnknownActor { .. })
        ));

        let mut graph = PlanGraph::new(vec![node("n1", "player_1", &[])]);
        let mut reservation = ResourceReservation::default();
        reservation.resources.insert("qi".to_string(), -5);
        graph
            .reservations
            .insert(PlanNodeId::new("n1").unwrap(), reservation);
        assert!(matches!(
            graph.validate(None),
            Err(PlanError::NegativeReservation { .. })
        ));
    }

    #[test]
    fn dependency_closure_is_transitive_and_deterministic() {
        let graph = PlanGraph::new(vec![
            node("a", "p", &[]),
            node("b", "p", &["a"]),
            node("c", "p", &["b"]),
            node("d", "p", &[]),
        ]);
        let closure: Vec<String> = graph
            .dependency_closure(&[PlanNodeId::new("c").unwrap()])
            .iter()
            .map(|id| id.as_str().to_string())
            .collect();
        assert_eq!(closure, vec!["a", "b", "c"]);

        let mut r1 = ResourceReservation::default();
        r1.resources.insert("qi".to_string(), 10);
        let mut r2 = ResourceReservation::default();
        r2.resources.insert("qi".to_string(), 5);
        r2.resources.insert("hp".to_string(), 3);
        let aggregate = ResourceReservation::aggregate([&r1, &r2]).expect("no overflow");
        assert_eq!(aggregate.resources.get("qi"), Some(&15));
        assert_eq!(aggregate.resources.get("hp"), Some(&3));
    }

    #[test]
    fn aggregate_reports_overflow_instead_of_wrapping() {
        let mut r1 = ResourceReservation::default();
        r1.resources.insert("qi".to_string(), i64::MAX);
        let mut r2 = ResourceReservation::default();
        r2.resources.insert("qi".to_string(), 1);
        assert_eq!(
            ResourceReservation::aggregate([&r1, &r2]),
            Err(PlanError::ArithmeticOverflow {
                resource: "qi".to_string()
            })
        );
    }
}
