//! Chuyển `ProposedPlan` (wire) thành `PlanGraph` đã chuẩn hóa và khóa `locked_plan_hash`
//! tại cổng duyệt `need_simulation` (T75, `.plan/26 §6`, `LP06`).
//!
//! Module thuần **domain**: không I/O, không GUI, không RNG. Nó chỉ trả lời hai câu hỏi
//! mà engine cần trước khi mở hộp thoại duyệt:
//!
//! 1. Bản đề xuất của model có phải một DAG hợp lệ và hash của nó là gì?
//! 2. Ngân sách token còn đủ cho `simulation_reserve + final_reserve` sau khi người chơi
//!    duyệt hay không?
//!
//! Nhờ vậy `turn_runner` không bao giờ mở hộp thoại cho một kế hoạch không thể chạy tiếp,
//! và người chơi không bị hỏi duyệt rồi nhận lỗi hết ngân sách.

use std::collections::BTreeSet;

use crate::domain::ids::{EntityId, PlanNodeId};
use crate::domain::plan::PlanGraph;
use crate::domain::plan_canonicalizer::{CanonicalPlan, PlanLockError, canonicalize_plan};

/// Mã lỗi khi bản đề xuất không dựng được thành `PlanGraph`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimulationRequestError {
    /// Một node có `intent` không deserialize được thành `ActionIntent`.
    InvalidIntent { node_id: String, reason: String },
    /// Node trỏ tới actor/địa điểm không có trong trạng thái hiện tại.
    ///
    /// Tách riêng để `turn_runner` nhận ra lỗi "sửa được" (model dùng tên hiển thị
    /// thay vì ID) và mở vòng sửa thay vì bỏ cả lượt.
    UnknownReference {
        node_id: String,
        kind: ReferenceKind,
        value: String,
    },
    /// Kế hoạch không hợp lệ về cấu trúc hoặc hash không tính được.
    PlanInvalid(String),
}

/// Loại chỉ danh mà model ghi sai trong một plan node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceKind {
    Actor,
    Location,
    /// Mục tiêu của `Interact`/`Attack` — phải là **nhân vật**, không phải địa điểm.
    ///
    /// Tách khỏi `Location` vì cách sửa khác nhau: model hay nhét id địa điểm vào
    /// `target_id` (test 2, lượt 2) và thông điệp sửa phải nêu đúng trường `target_id`.
    Target,
}

impl ReferenceKind {
    /// Tên trường tương ứng trong `ProposedPlanNode` mà model phải sửa.
    pub fn field_vi(self) -> &'static str {
        match self {
            Self::Actor => "actor_id",
            Self::Location => "to_location_id",
            Self::Target => "target_id",
        }
    }
}

/// Danh sách id có thật để cổng kiểm chỉ danh **trước khi khoá kế hoạch**.
///
/// Kiểm ở đây rẻ hơn nhiều so với phát hiện lúc thực thi: model nhận lại danh sách id đúng
/// trong một vòng sửa, thay vì đốt cả lượt rồi trả `ENGINE_ERROR` (NHAT-KY 134).
#[derive(Debug, Clone, Copy)]
pub struct ReferenceTables<'a> {
    pub actors: &'a BTreeSet<EntityId>,
    pub locations: &'a BTreeSet<crate::domain::ids::LocationId>,
}

impl<'a> ReferenceTables<'a> {
    /// `None` khi trường này chưa có bảng id để đối chiếu ⇒ bỏ qua kiểm.
    fn actor_known(&self, id: &EntityId) -> bool {
        self.actors.contains(id)
    }

    fn location_known(&self, id: &crate::domain::ids::LocationId) -> bool {
        self.locations.contains(id)
    }
}

impl std::fmt::Display for SimulationRequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidIntent { node_id, reason } => {
                write!(f, "node '{node_id}' có intent không hợp lệ: {reason}")
            }
            Self::UnknownReference {
                node_id,
                kind,
                value,
            } => write!(
                f,
                "node '{node_id}' dùng {} không tồn tại '{}'",
                kind.field_vi(),
                value
            ),
            Self::PlanInvalid(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for SimulationRequestError {}

impl SimulationRequestError {
    /// Lỗi do model ghi **chỉ danh** (actor/địa điểm là tên hiển thị hoặc ID lạ)
    /// thay vì ID hợp lệ. Những lỗi này sửa được nếu gửi lại danh sách ID, nên
    /// `turn_runner` mở vòng sửa thay vì bỏ cả lượt.
    pub fn is_reference_error(&self) -> bool {
        match self {
            Self::UnknownReference { .. } => true,
            Self::InvalidIntent { .. } | Self::PlanInvalid(_) => false,
        }
    }

    /// Lỗi do model ghi **sai hình dạng intent** (`{"type":"practice"}` — biến thể không
    /// tồn tại, hoặc thiếu trường bắt buộc). Gửi lại danh sách nhãn hợp lệ là sửa được,
    /// nên `turn_runner` mở **một** vòng sửa thay vì bỏ lượt (NHAT-KY 136).
    ///
    /// Tách khỏi [`Self::is_reference_error`] để thông điệp sửa vẫn nêu đúng thứ cần
    /// sửa: ID sai thì đưa bảng ID, intent sai thì đưa danh sách biến thể.
    pub fn is_intent_error(&self) -> bool {
        matches!(self, Self::InvalidIntent { .. })
    }

    /// Node mang intent hỏng, nếu lỗi là `InvalidIntent`.
    pub fn invalid_intent_node(&self) -> Option<&str> {
        match self {
            Self::InvalidIntent { node_id, .. } => Some(node_id.as_str()),
            _ => None,
        }
    }
}

impl From<PlanLockError> for SimulationRequestError {
    fn from(err: PlanLockError) -> Self {
        match err {
            PlanLockError::InvalidPlan(plan_err) => match plan_err {
                crate::domain::plan::PlanError::UnknownActor { node, actor } => {
                    Self::UnknownReference {
                        node_id: node.as_str().to_string(),
                        kind: ReferenceKind::Actor,
                        value: actor.as_str().to_string(),
                    }
                }
                other => Self::PlanInvalid(format!("Kế hoạch không hợp lệ: {other}")),
            },
            other => Self::PlanInvalid(other.to_string()),
        }
    }
}

/// Một node của bản đề xuất sau khi đã đổi `intent` JSON thành `ActionIntent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposedNode {
    pub id: PlanNodeId,
    pub actor_id: EntityId,
    pub intent: crate::domain::action::ActionIntent,
    pub depends_on: Vec<PlanNodeId>,
}

/// Kết quả dựng cổng: kế hoạch đã chuẩn hóa kèm hash khóa và thứ tự thực thi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimulationGate {
    pub plan: PlanGraph,
    pub canonical: CanonicalPlan,
}

impl SimulationGate {
    /// Hash SHA-256 hex của bản kế hoạch đã khóa — giá trị gửi lên UI và so lại khi duyệt.
    pub fn locked_plan_hash_hex(&self) -> String {
        self.canonical.locked_plan_hash_hex()
    }

    /// Kế hoạch này có cần **người chơi duyệt** không (T75, `.plan/26` mục 6).
    ///
    /// Đặc tả chỉ đòi hỏi duyệt khi "ý định **phối hợp nhiều actor**/điều kiện quan
    /// trọng": một kế hoạch một actor, một node (`player_1: Cultivate`) không phối hợp
    /// gì nên hỏi duyệt chỉ chặn luồng đọc — lượt thật `bbdfdcdd` phải bấm *Chấp nhận*
    /// cho đúng một lệnh tu luyện của chính người chơi (NHAT-KY 120). Giữ điều kiện ở
    /// tầng domain (thuần, 0 I/O) để UI/engine/test dùng chung một luật.
    pub fn requires_player_approval(&self) -> bool {
        self.coordination_summary().is_some()
    }

    /// `Some(lý do)` khi kế hoạch thật sự phối hợp nhiều actor; `None` khi đơn actor.
    ///
    /// Có phối hợp khi kế hoạch có **từ hai actor khác nhau** trở lên. Số node **không**
    /// phải tiêu chí: người chơi tự làm hai bước liên tiếp ("giết hắn rồi đi ra") vẫn là
    /// ý định của **một** người, không có ai để phối hợp, nên hỏi duyệt chỉ chặn luồng
    /// đọc (lỗi F27 — QA vòng 7, NHAT-KY 170). Đặc tả `.plan/26` §6 nói đúng như vậy:
    /// hộp thoại dành cho "ý định **phối hợp nhiều actor**/điều kiện quan trọng".
    ///
    /// Luật thuần, không cần biết ai là người chơi.
    pub fn coordination_summary(&self) -> Option<String> {
        let nodes = &self.plan.nodes;
        let mut actors: BTreeSet<&str> = BTreeSet::new();
        for node in nodes {
            actors.insert(node.actor_id.as_str());
        }
        if actors.len() >= 2 {
            return Some(format!(
                "kế hoạch phối hợp {} actor qua {} bước",
                actors.len(),
                nodes.len()
            ));
        }
        None
    }

    /// Tóm tắt từng node theo thứ tự thực thi, dùng cho `PendingPlanPrompt`.
    ///
    /// Nhãn phải là tiếng Việt dễ đọc (`action_intent_label_vi`); trước bản sửa chỗ này
    /// in `{:?}` nên hộp thoại duyệt lộ nguyên văn enum Rust
    /// (`Cultivate { duration_ms: 900000 }`) — lỗi F28 (NHAT-KY 170).
    pub fn summary_rows(&self) -> Vec<String> {
        self.canonical
            .execution_order
            .iter()
            .map(|node_id| match self.plan.node(node_id) {
                Some(node) => format!(
                    "{node_id}: {} — {}",
                    node.actor_id,
                    crate::domain::action::action_intent_label_vi(&node.intent)
                ),
                None => format!("{node_id}: (thiếu node)"),
            })
            .collect()
    }
}

/// Dựng `PlanGraph` từ các node đã tách khỏi wire, giữ nguyên `goal` nếu có.
///
/// `intent_json` được deserialize thủ công để lỗi trả về nêu đúng node — model hay gửi
/// intent sai hình dạng và người chơi cần biết node nào hỏng.
pub fn build_plan_graph(
    goal: &str,
    nodes: Vec<(PlanNodeId, EntityId, String, Vec<PlanNodeId>)>,
) -> Result<PlanGraph, SimulationRequestError> {
    let mut plan_nodes = Vec::with_capacity(nodes.len());
    for (id, actor_id, intent_json, depends_on) in nodes {
        let intent: crate::domain::action::ActionIntent = serde_json::from_str(&intent_json)
            .map_err(|err| SimulationRequestError::InvalidIntent {
                node_id: id.as_str().to_string(),
                reason: err.to_string(),
            })?;
        plan_nodes.push(crate::domain::plan::PlanNode {
            id,
            actor_id,
            intent,
            depends_on,
            state: crate::domain::plan::PlanNodeState::Pending,
        });
    }
    let mut graph = PlanGraph::new(plan_nodes);
    graph.goal = goal.to_string();
    Ok(graph)
}

/// Chuẩn hóa kế hoạch và trả `SimulationGate` sẵn sàng cho cổng duyệt.
pub fn prepare_simulation_gate(
    goal: &str,
    nodes: Vec<(PlanNodeId, EntityId, String, Vec<PlanNodeId>)>,
    known_actors: Option<&BTreeSet<EntityId>>,
) -> Result<SimulationGate, SimulationRequestError> {
    let plan = build_plan_graph(goal, nodes)?;
    let canonical = canonicalize_plan(&plan, known_actors)?;
    Ok(SimulationGate { plan, canonical })
}

/// Như [`prepare_simulation_gate`] nhưng kiểm **mọi** chỉ danh trong node, không chỉ actor.
///
/// Thứ tự kiểm cố ý: dựng DAG trước (lỗi cấu trúc là lỗi thật, không sửa bằng danh sách
/// id), rồi mới đối chiếu `to_location_id` / `target_id`. Nhờ vậy model nhận đúng một
/// thông điệp sửa cho đúng trường sai, thay vì phát hiện lúc thực thi (NHAT-KY 134).
pub fn prepare_simulation_gate_with_references(
    goal: &str,
    nodes: Vec<(PlanNodeId, EntityId, String, Vec<PlanNodeId>)>,
    known_actors: Option<&BTreeSet<EntityId>>,
    tables: ReferenceTables<'_>,
) -> Result<SimulationGate, SimulationRequestError> {
    let plan = build_plan_graph(goal, nodes)?;
    for node in &plan.nodes {
        check_node_references(node, &tables)?;
    }
    let canonical = canonicalize_plan(&plan, known_actors)?;
    Ok(SimulationGate { plan, canonical })
}

/// Đối chiếu chỉ danh của một node với bảng id có thật.
///
/// Chỉ kiểm những trường **bắt buộc phải tồn tại**; `Inspect { target_id: None }` và các
/// intent không tham chiếu ai đều bỏ qua.
fn check_node_references(
    node: &crate::domain::plan::PlanNode,
    tables: &ReferenceTables<'_>,
) -> Result<(), SimulationRequestError> {
    use crate::domain::action::ActionIntent;
    let unknown = |kind: ReferenceKind, value: &str| SimulationRequestError::UnknownReference {
        node_id: node.id.as_str().to_string(),
        kind,
        value: value.to_string(),
    };
    match &node.intent {
        ActionIntent::Move { to_location_id } if !tables.location_known(to_location_id) => {
            Err(unknown(ReferenceKind::Location, to_location_id.as_str()))
        }
        ActionIntent::Retreat {
            to_location_id: Some(to_location_id),
        } if !tables.location_known(to_location_id) => {
            Err(unknown(ReferenceKind::Location, to_location_id.as_str()))
        }
        ActionIntent::Interact { target_id, .. } | ActionIntent::Attack { target_id }
            if !tables.actor_known(target_id) =>
        {
            Err(unknown(ReferenceKind::Target, target_id.as_str()))
        }
        _ => Ok(()),
    }
}

/// Số token bắt buộc phải còn dư trước khi mở hộp thoại duyệt.
///
/// Tách thành hàm thuần để `turn_runner` và test dùng chung một công thức:
/// `final_reserve + (requires_simulation && !receipt_ready ? simulation_reserve : 0)`.
pub fn required_reserve(
    simulation_reserve_tokens: u32,
    final_reserve_tokens: u32,
    requires_simulation: bool,
    receipt_ready: bool,
) -> u64 {
    let simulation_part = if requires_simulation && !receipt_ready {
        u64::from(simulation_reserve_tokens)
    } else {
        0
    };
    u64::from(final_reserve_tokens) + simulation_part
}

/// `true` khi ngân sách còn lại đủ cho dự trữ bắt buộc.
pub fn reserve_affordable(
    turn_limit_tokens: u32,
    spent_or_reserved_tokens: u32,
    required: u64,
) -> bool {
    u64::from(turn_limit_tokens).saturating_sub(u64::from(spent_or_reserved_tokens)) >= required
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ids::{EntityId, PlanNodeId};

    fn node(
        id: &str,
        actor: &str,
        intent_json: &str,
        deps: &[&str],
    ) -> (PlanNodeId, EntityId, String, Vec<PlanNodeId>) {
        (
            PlanNodeId::new(id).unwrap(),
            EntityId::new(actor).unwrap(),
            intent_json.to_string(),
            deps.iter().map(|d| PlanNodeId::new(*d).unwrap()).collect(),
        )
    }

    #[test]
    fn simulation_gate_builds_valid_plan_and_hash() {
        let nodes = vec![
            node(
                "n1",
                "player",
                r#"{"type":"move","to_location_id":"loc_a"}"#,
                &[],
            ),
            node(
                "n2",
                "npc_a",
                r#"{"type":"wait","duration_ms":1000}"#,
                &["n1"],
            ),
        ];
        let gate = prepare_simulation_gate("đi tới sân", nodes, None).unwrap();
        assert_eq!(gate.plan.nodes.len(), 2);
        assert_eq!(gate.plan.goal, "đi tới sân");
        assert_eq!(gate.canonical.execution_order.len(), 2);
        let hex = gate.locked_plan_hash_hex();
        assert_eq!(hex.len(), 64, "SHA-256 hex phải dài 64 ký tự");
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit()));
    }

    /// T75: kế hoạch **một actor, một node** (chính người chơi tự làm một việc) không
    /// phải là "phối hợp" nên **không** được mở hộp thoại duyệt. Lượt thật `bbdfdcdd`
    /// từng chặn người chơi ở modal cho đúng một lệnh `player_1: Cultivate` (NHAT-KY 120).
    #[test]
    fn single_actor_single_node_plan_needs_no_approval() {
        let nodes = vec![node(
            "n1",
            "player_1",
            r#"{"type":"cultivate","duration_ms":0}"#,
            &[],
        )];
        let gate = prepare_simulation_gate("tự tu luyện", nodes, None).unwrap();
        assert!(
            !gate.requires_player_approval(),
            "kế hoạch đơn actor không được hỏi duyệt: {:?}",
            gate.coordination_summary()
        );
        assert_eq!(gate.coordination_summary(), None);
    }

    /// Hai bước phối hợp → phải hỏi duyệt, và lý do nêu đúng số bước/số actor để modal
    /// giải thích được vì sao đang dừng.
    #[test]
    fn multi_node_plan_requires_approval() {
        let nodes = vec![
            node(
                "n1",
                "player_1",
                r#"{"type":"move","to_location_id":"loc_a"}"#,
                &[],
            ),
            node(
                "n2",
                "npc_a",
                r#"{"type":"wait","duration_ms":1000}"#,
                &["n1"],
            ),
        ];
        let gate = prepare_simulation_gate("phối hợp mở cổng", nodes, None).unwrap();
        assert!(gate.requires_player_approval());
        let reason = gate.coordination_summary().unwrap();
        assert!(reason.contains('2'), "lý do phải nêu số bước: {reason}");
    }

    /// F27 (NHAT-KY 170): người chơi tự làm **hai bước liên tiếp** vẫn là một actor nên
    /// **không** được mở hộp thoại duyệt. Lượt thật "giết hắn rồi đi ra" từng sinh
    /// `Attack` + `Move` của cùng `player_1` ⇒ modal hiện ra dù không có ai phối hợp.
    #[test]
    fn single_actor_multi_node_plan_needs_no_approval() {
        let nodes = vec![
            node(
                "n1",
                "player_1",
                r#"{"type":"attack","target_id":"npc_1"}"#,
                &[],
            ),
            node(
                "n2",
                "player_1",
                r#"{"type":"move","to_location_id":"loc_b"}"#,
                &["n1"],
            ),
        ];
        let gate = prepare_simulation_gate("giết hắn rồi đi ra", nodes, None).unwrap();
        assert_eq!(
            gate.coordination_summary(),
            None,
            "hai bước của cùng player_1 không phải phối hợp: {:?}",
            gate.coordination_summary()
        );
        assert!(!gate.requires_player_approval());
    }

    /// F28 (NHAT-KY 170): dòng tóm tắt phải đọc được như tiếng Việt, không lộ enum Rust.
    #[test]
    fn summary_rows_are_vietnamese_not_rust_debug() {
        let nodes = vec![
            node(
                "n1",
                "player_1",
                r#"{"type":"cultivate","duration_ms":900000}"#,
                &[],
            ),
            node(
                "n2",
                "npc_a",
                r#"{"type":"wait","duration_ms":1000}"#,
                &["n1"],
            ),
        ];
        let gate = prepare_simulation_gate("g", nodes, None).unwrap();
        let rows = gate.summary_rows();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], "n1: player_1 — tu luyện 15 phút");
        assert_eq!(rows[1], "n2: npc_a — chờ 1 giây");
        for row in &rows {
            assert!(!row.contains('{'), "dòng tóm tắt lộ enum: {row}");
            assert!(!row.contains("Cultivate"), "dòng tóm tắt lộ enum: {row}");
        }
    }

    #[test]
    fn simulation_gate_hash_is_order_independent() {
        let forward = vec![
            node(
                "n1",
                "player",
                r#"{"type":"move","to_location_id":"loc_a"}"#,
                &[],
            ),
            node("n2", "npc_a", r#"{"type":"wait","duration_ms":1000}"#, &[]),
        ];
        let mut reversed = forward.clone();
        reversed.reverse();
        let a = prepare_simulation_gate("g", forward, None).unwrap();
        let b = prepare_simulation_gate("g", reversed, None).unwrap();
        assert_eq!(
            a.locked_plan_hash_hex(),
            b.locked_plan_hash_hex(),
            "hoán vị mảng node không được đổi hash"
        );
    }

    #[test]
    fn simulation_gate_rejects_invalid_intent_shape() {
        let nodes = vec![node("n1", "player", r#"{"type":"khong_ton_tai"}"#, &[])];
        let err = prepare_simulation_gate("g", nodes, None).unwrap_err();
        assert!(
            matches!(err, SimulationRequestError::InvalidIntent { .. }),
            "intent lạ phải báo InvalidIntent, nhận {err:?}"
        );
    }

    #[test]
    fn simulation_gate_rejects_cycle() {
        let nodes = vec![
            node(
                "n1",
                "player",
                r#"{"type":"wait","duration_ms":1}"#,
                &["n2"],
            ),
            node(
                "n2",
                "player",
                r#"{"type":"wait","duration_ms":1}"#,
                &["n1"],
            ),
        ];
        let err = prepare_simulation_gate("g", nodes, None).unwrap_err();
        assert!(matches!(err, SimulationRequestError::PlanInvalid(_)));
    }

    #[test]
    fn simulation_gate_rejects_unknown_actor() {
        let nodes = vec![node(
            "n1",
            "ke_la",
            r#"{"type":"wait","duration_ms":1}"#,
            &[],
        )];
        let known: BTreeSet<EntityId> = BTreeSet::new();
        let err = prepare_simulation_gate("g", nodes, Some(&known)).unwrap_err();
        assert!(
            matches!(
                err,
                SimulationRequestError::UnknownReference {
                    ref node_id,
                    kind: ReferenceKind::Actor,
                    ref value,
                } if node_id == "n1" && value == "ke_la"
            ),
            "actor lạ phải báo UnknownReference(Actor), nhận {err:?}"
        );
        assert!(err.is_reference_error());
    }

    #[test]
    fn structural_errors_are_not_repairable_references() {
        let nodes = vec![node("n1", "player", r#"{"type":"khong_ton_tai"}"#, &[])];
        let err = prepare_simulation_gate("g", nodes, None).unwrap_err();
        assert!(!err.is_reference_error());
    }

    /// NHAT-KY 136: model gửi `{"type":"practice"}` (biến thể không tồn tại) thì lỗi phải
    /// được nhận là **sửa được theo hướng intent** — nhưng vẫn KHÔNG phải lỗi chỉ danh,
    /// để thông điệp sửa đưa danh sách biến thể chứ không đưa bảng ID.
    #[test]
    fn unknown_intent_variant_is_repairable_as_intent_error() {
        let nodes = vec![node("n1", "player", r#"{"type":"practice"}"#, &[])];
        let err = prepare_simulation_gate("g", nodes, None).unwrap_err();
        assert!(err.is_intent_error(), "phải là lỗi intent: {err:?}");
        assert!(
            !err.is_reference_error(),
            "không phải lỗi chỉ danh: {err:?}"
        );
        assert_eq!(err.invalid_intent_node(), Some("n1"));
        assert!(err.to_string().contains("practice"), "got {err}");
        // Lỗi chỉ danh không được nhận nhầm là lỗi intent.
        let nodes = vec![node(
            "n1",
            "ke_la",
            r#"{"type":"move","to_location_id":"loc_1"}"#,
            &[],
        )];
        let err = prepare_simulation_gate("g", nodes, Some(&BTreeSet::new())).unwrap_err();
        assert!(!err.is_intent_error());
        assert_eq!(err.invalid_intent_node(), None);
    }

    #[test]
    fn reserve_covers_simulation_and_final_when_not_ready() {
        assert_eq!(required_reserve(2_000, 1_000, true, false), 3_000);
    }

    #[test]
    fn reserve_skips_simulation_part_once_receipt_ready() {
        assert_eq!(required_reserve(2_000, 1_000, true, true), 1_000);
    }

    #[test]
    fn reserve_skips_simulation_part_when_not_required() {
        assert_eq!(required_reserve(2_000, 1_000, false, false), 1_000);
    }

    #[test]
    fn reserve_affordable_uses_saturating_sub() {
        assert!(reserve_affordable(10_000, 7_000, 3_000));
        assert!(!reserve_affordable(10_000, 7_001, 3_000));
        assert!(
            !reserve_affordable(100, 500, 1),
            "đã tiêu quá trần phải là không đủ"
        );
    }
}
