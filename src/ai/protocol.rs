use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use crate::domain::ids::{EntityId, LocationId, PlanNodeId, RequestId};
use crate::domain::outcome::{EpistemicStatus, NarrativeBlockKind, ReaderVisibility};
use crate::domain::world::NarrationPerspective;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeedFileRequest {
    pub file_id: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub cursor: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NeedFileItem {
    Object(NeedFileRequest),
    Path(String),
}

impl NeedFileItem {
    pub fn file_id(&self) -> &str {
        match self {
            Self::Object(req) => &req.file_id,
            Self::Path(s) => s.as_str(),
        }
    }

    pub fn cursor(&self) -> Option<usize> {
        match self {
            Self::Object(req) => req.cursor,
            Self::Path(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NarrativeBlockProposal {
    pub id: String,
    pub kind: NarrativeBlockKind,
    pub text: String,
    #[serde(default)]
    pub speaker_id: Option<EntityId>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default = "default_reader_visibility")]
    pub reader_visibility: ReaderVisibility,
    #[serde(default = "default_epistemic_status")]
    pub epistemic_status: EpistemicStatus,
    #[serde(default)]
    pub known_by_entity_ids: BTreeSet<EntityId>,
}

fn default_reader_visibility() -> ReaderVisibility {
    ReaderVisibility::PlayerScene
}

fn default_epistemic_status() -> EpistemicStatus {
    EpistemicStatus::Fact
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionResultProposal {
    pub status: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedPlanNode {
    pub id: PlanNodeId,
    pub actor_id: EntityId,
    pub intent: serde_json::Value,
    #[serde(default)]
    pub depends_on: Vec<PlanNodeId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedPlan {
    pub nodes: Vec<ProposedPlanNode>,
    #[serde(default)]
    pub goal: String,
}

/// Kết quả đề xuất cho một node kế hoạch.
///
/// Model thật gửi `{"id": "n1", "result": "success"}` (và cả `{"plan_node_id": …}` ở lượt
/// khác) dù mẫu trong prompt là `plan_node_id`/`status`; lượt `d8202560` chết sau 6 vòng
/// sửa vì mỗi vòng chỉ báo thiếu **một** khoá (NHAT-KY 118). Hai khoá này chỉ là cách gọi
/// khác của cùng một dữ liệu nên nhận cả hai thay vì đốt cả lượt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeOutcome {
    #[serde(alias = "id")]
    pub plan_node_id: PlanNodeId,
    #[serde(alias = "result")]
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedOutcomes {
    pub elapsed_game_ms: u64,
    #[serde(default)]
    pub nodes: Vec<NodeOutcome>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProposedStateUpdate {
    MoveCharacter {
        source_plan_node_id: PlanNodeId,
        character_id: EntityId,
        /// Vị trí xuất phát, chỉ để tường thuật. **Không** bắt buộc trên wire: bản án
        /// chuẩn (`CanonicalReceipt`) đã chốt cặp `actor ⇄ to_location`, nên verifier
        /// khớp theo `source_plan_node_id + character_id + to_location_id`. Model thật
        /// từng bị giết ở vòng 1 vì thiếu khoá này dù mọi khoá có nghĩa đều đúng
        /// (NHAT-KY 113) — thiếu nó làm hỏng lượt mà không thêm bảo đảm nào.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_location_id: Option<LocationId>,
        to_location_id: LocationId,
    },
    StatDelta {
        source_plan_node_id: PlanNodeId,
        character_id: EntityId,
        stat: String,
        delta: i64,
    },
    ConsumeItem {
        source_plan_node_id: PlanNodeId,
        owner_id: EntityId,
        item_definition_id: String,
        quantity: u32,
    },
    GrantItem {
        source_plan_node_id: PlanNodeId,
        owner_id: EntityId,
        item_definition_id: String,
        quantity: u32,
    },
    /// Chuyển tiền giữa hai chủ thể (mua/bán, thưởng nhiệm vụ). Verifier khớp theo
    /// `from_id + to_id + currency + amount`; các giao dịch với quỹ hệ thống đã bị
    /// `is_writer_internal` lọc trước khi đối chiếu nên **không** xuất hiện ở đây.
    TransferCurrency {
        source_plan_node_id: PlanNodeId,
        from_id: EntityId,
        to_id: EntityId,
        currency: String,
        amount: i64,
    },
    /// Tiến trình quest do Rust resolve (T25).
    QuestProgress {
        source_plan_node_id: PlanNodeId,
        quest_id: String,
        state: String,
        step: u16,
    },
    /// Thay đổi quan hệ do Rust resolve (T26). Model chỉ diễn đạt, không đặt phân loại.
    RelationshipChange {
        source_plan_node_id: PlanNodeId,
        owner_id: EntityId,
        target_id: EntityId,
        affinity_delta: i32,
        trust_delta: i32,
    },
    /// NPC mới do Rust sinh (T24). `character_id` và `temp_ref` phải là temp ref (`$...`)
    /// mà Rust đã cấp từ quy tắc; model không được tự đặt ID thật.
    ActorCreate {
        source_plan_node_id: PlanNodeId,
        character_id: EntityId,
        temp_ref: String,
        #[serde(default)]
        name: String,
    },
    /// Hiệu ứng trạng thái do Rust resolve (T22/B2). Model chỉ nêu mã hiệu ứng + tag;
    /// Rust quyết định `effect_id` và mốc bắt đầu.
    ///
    /// `tags` và `expires_at_ms` cho phép `#[serde(default)]` vì verifier khớp theo
    /// `character_id + effect_def_id` (xem `final_verifier`), nên một model chỉ nêu đúng
    /// hai khoá có nghĩa vẫn qua được thay vì bị giết vì thiếu khoá tường thuật.
    ApplyEffect {
        source_plan_node_id: PlanNodeId,
        character_id: EntityId,
        effect_def_id: String,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at_ms: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProposedMemoryUpdates {
    #[serde(default)]
    pub facts: Vec<serde_json::Value>,
    #[serde(default)]
    pub claims: Vec<serde_json::Value>,
    #[serde(default)]
    pub beliefs: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalResultProposal {
    pub protocol_version: u32,
    pub request_id: RequestId,
    pub loop_flag: String,
    pub base_revision: u64,
    pub blocks: Vec<NarrativeBlockProposal>,
    pub action_result: ActionResultProposal,
    pub plan: ProposedPlan,
    pub proposed_outcomes: ProposedOutcomes,
    #[serde(default)]
    pub state_updates: Vec<ProposedStateUpdate>,
    #[serde(default)]
    pub entities: Vec<serde_json::Value>,
    #[serde(default)]
    pub scene_updates: serde_json::Value,
    #[serde(default)]
    pub memory_updates: ProposedMemoryUpdates,
    #[serde(default)]
    pub cited_files: Vec<String>,
    #[serde(default)]
    pub simulation_receipt_id: Option<String>,
    #[serde(default)]
    pub suggested_actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentWireMessage {
    NeedFiles {
        protocol_version: u32,
        request_id: RequestId,
        loop_flag: String,
        files: Vec<NeedFileItem>,
    },
    NeedSimulation {
        protocol_version: u32,
        request_id: RequestId,
        loop_flag: String,
        plan: ProposedPlan,
        #[serde(default)]
        reason: Option<String>,
    },
    FinalResult(Box<FinalResultProposal>),
    Clarification {
        protocol_version: u32,
        request_id: RequestId,
        loop_flag: String,
        question: String,
        options: Vec<String>,
    },
}

fn default_proposal_tone() -> String {
    "xianxia".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedLocationDraft {
    pub location_id: LocationId,
    pub name: String,
    pub description: String,
    pub danger_level: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedEdgeDraft {
    pub from: LocationId,
    pub to: LocationId,
    pub travel_time_ms: u64,
    pub is_bidirectional: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedPlayerDraft {
    pub name: String,
    pub start_location_id: LocationId,
    pub initial_hp: u64,
    pub initial_max_hp: u64,
    pub initial_qi: u64,
    pub initial_max_qi: u64,
    /// Tuổi khởi đầu; AI có thể bỏ trống, bootstrap sẽ dùng mặc định.
    #[serde(default)]
    pub age: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedNpcDraft {
    pub npc_id: EntityId,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub start_location_id: LocationId,
    pub initial_hp: u64,
    pub initial_max_hp: u64,
    pub initial_qi: u64,
    pub initial_max_qi: u64,
    #[serde(default)]
    pub age: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldDraftProposal {
    pub protocol_version: u32,
    pub world_name: String,
    pub lore_summary: String,
    #[serde(default = "default_proposal_tone")]
    pub tone: String,
    #[serde(default)]
    pub narration_perspective: NarrationPerspective,
    #[serde(default)]
    pub difficulty_preset: Option<String>,
    pub rule_pack: String,
    #[serde(default)]
    pub world_seed: Option<u64>,
    pub player: ProposedPlayerDraft,
    pub locations: Vec<ProposedLocationDraft>,
    #[serde(default)]
    pub edges: Vec<ProposedEdgeDraft>,
    #[serde(default)]
    pub npcs: Vec<ProposedNpcDraft>,
    #[serde(default)]
    pub documents: BTreeMap<String, String>,
    #[serde(default)]
    pub requested_mechanisms: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Model thật gửi `{"id", "result"}` (lượt `d8202560`) và `{"plan_node_id", "status"}`
    /// (lượt khác) cho cùng một dữ liệu. Cả hai phải đọc được — trước đây chỉ một dạng
    /// hợp lệ nên lượt chết sau 6 vòng sửa (NHAT-KY 118).
    #[test]
    fn node_outcome_accepts_both_wire_spellings() {
        let canonical: NodeOutcome =
            serde_json::from_str(r#"{"plan_node_id":"n1","status":"success"}"#).unwrap();
        let model_spelling: NodeOutcome =
            serde_json::from_str(r#"{"id":"n1","result":"success"}"#).unwrap();
        assert_eq!(canonical, model_spelling);
        assert_eq!(canonical.plan_node_id.as_str(), "n1");
        assert_eq!(canonical.status, "success");
    }

    /// Ghi ra vẫn dùng đúng một dạng chuẩn để mẫu trong prompt và payload journal khớp nhau.
    #[test]
    fn node_outcome_serializes_with_canonical_keys() {
        let outcome = NodeOutcome {
            plan_node_id: PlanNodeId::new("n1").unwrap(),
            status: "success".to_string(),
        };
        let json = serde_json::to_value(&outcome).unwrap();
        assert_eq!(json["plan_node_id"], "n1");
        assert_eq!(json["status"], "success");
        assert!(json.get("id").is_none());
        assert!(json.get("result").is_none());
    }
}
