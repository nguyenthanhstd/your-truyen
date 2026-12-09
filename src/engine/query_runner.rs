//! Tuyến truy vấn phụ cho `Mô phỏng thử` và `Ngoài truyện` (`.plan/21 §6`, T65/T66).
//!
//! Hợp đồng (`.plan/21:141-153`, `.plan/24:122,290,533-537`):
//! - Coordinator quyết định `request_kind` từ command/tag; model **không** được tự đổi
//!   scope để ghi state.
//! - Trong scope query: `action_result.status = "informational"`, mọi
//!   nodes/outcomes/mutations/entities/scene/memory **bắt buộc rỗng**, `elapsed_game_ms = 0`,
//!   không có `simulation_receipt_id`.
//! - Xong thì ghi `auxiliary_outputs` **theo request ID**, phát `AuxiliaryCompleted` và
//!   **không** tạo `turn_commits`, **không** tăng world revision, **không** tick timer,
//!   **không** cập nhật tri thức actor.
//!
//! Module này cố ý tách khỏi `turn_runner`: nhánh commit thật đi qua
//! `commit_turn_transaction` (BEGIN IMMEDIATE + revision +1 + events + snapshot), còn
//! nhánh này chỉ ghi một bảng phụ rồi dọn trace. Không có receipt, không có patch — nên
//! mọi kiểm chứng của `FinalVerifier` đều không áp dụng.

use rusqlite::{Connection, TransactionBehavior};
use thiserror::Error;

use crate::ai::protocol::FinalResultProposal;
use crate::domain::action::RequestKind;
use crate::domain::ids::{RequestId, Revision};
use crate::domain::outcome::{NarrativeBlock, NarrativeBlockKind};
use crate::storage::trace_retention::enforce_retention;
use crate::storage::unicode_lower;

/// Loại block được phép xuất hiện trong kết quả của một truy vấn phụ.
///
/// `.plan/21:151`: "Chỉ blocks hypothetical hoặc lời giải thích được quyền đọc được chấp
/// nhận". `System` bị loại vì block hệ thống là kênh của engine (thông báo lỗi/tiến trình),
/// không phải kênh của model — và CHECK của `auxiliary_outputs` (0018) cũng không có
/// `'system'`.
const fn is_auxiliary_kind(kind: NarrativeBlockKind) -> bool {
    !matches!(kind, NarrativeBlockKind::System)
}

/// Lỗi ghi `auxiliary_outputs`.
#[derive(Debug, Error)]
pub enum AuxiliaryQueryError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("Không có block nào để ghi cho request '{0}'")]
    NoBlocks(String),
}

/// Trạng thái `informational` theo `.plan/21:149`, không phân biệt hoa/thường.
///
/// Model có thể trả `"informational"`, `"Informational"` hoặc `"INFORMATIONAL"`; đây là
/// so sánh chuỗi tự do của wire protocol (`ActionResultProposal.status: String`), không
/// phải enum, nên phải chuẩn hoá trước khi so.
fn is_informational(status: &str) -> bool {
    status.trim().eq_ignore_ascii_case("informational")
}

/// `true` nếu giá trị JSON "rỗng" theo nghĩa không mang thay đổi nào.
fn is_empty_json(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => true,
        serde_json::Value::Array(items) => items.is_empty(),
        serde_json::Value::Object(map) => map.is_empty(),
        serde_json::Value::String(s) => s.trim().is_empty(),
        serde_json::Value::Bool(_) | serde_json::Value::Number(_) => false,
    }
}

/// Kiểm chứng `final_result` của một truy vấn phụ. Trả `Err(feedback)` để `turn_runner`
/// đẩy lại cho model sửa trong loop.
///
/// Mọi điều kiện ở đây là hệ quả trực tiếp của `.plan/21:149-153`. Kiểm tra này **thay
/// thế** `pre_verify_check` (vốn đòi plan phủ hết `EffectCause::PlanNode` của một receipt
/// thật) vì truy vấn phụ không có receipt.
pub fn validate_auxiliary_proposal(
    request_kind: RequestKind,
    proposal: &FinalResultProposal,
) -> Result<(), String> {
    if request_kind == RequestKind::Gameplay {
        return Err(
            "validate_auxiliary_proposal chỉ áp dụng cho hypothetical/out_of_story".to_string(),
        );
    }

    if !is_informational(&proposal.action_result.status) {
        return Err(format!(
            "trong scope query, action_result.status phải là \"informational\" \
             (nhận '{}'); không được dùng success/blocked/failed/partial để lách kiểm tra patch",
            proposal.action_result.status
        ));
    }

    if proposal.proposed_outcomes.elapsed_game_ms != 0 {
        return Err(format!(
            "truy vấn phụ không được tăng giờ game: elapsed_game_ms phải bằng 0 (nhận {})",
            proposal.proposed_outcomes.elapsed_game_ms
        ));
    }

    if !proposal.plan.nodes.is_empty() {
        return Err(format!(
            "truy vấn phụ không được đề xuất plan node (nhận {})",
            proposal.plan.nodes.len()
        ));
    }

    if !proposal.proposed_outcomes.nodes.is_empty() {
        return Err(format!(
            "truy vấn phụ không được đề xuất outcome node (nhận {})",
            proposal.proposed_outcomes.nodes.len()
        ));
    }

    if !proposal.state_updates.is_empty() {
        return Err(format!(
            "truy vấn phụ không được thay đổi state (nhận {} state_update); \
             muốn thực hiện thì gửi như lượt chơi thật",
            proposal.state_updates.len()
        ));
    }

    if !proposal.entities.is_empty() {
        return Err(format!(
            "truy vấn phụ không được tạo hay sửa entity (nhận {})",
            proposal.entities.len()
        ));
    }

    if !is_empty_json(&proposal.scene_updates) {
        return Err(
            "truy vấn phụ không được cập nhật khung cảnh (scene_updates phải rỗng)".to_string(),
        );
    }

    let memory = &proposal.memory_updates;
    if !memory.facts.is_empty() || !memory.claims.is_empty() || !memory.beliefs.is_empty() {
        return Err(format!(
            "truy vấn phụ không được ghi tri thức (nhận {} fact / {} claim / {} belief); \
             giả định không được thành fact",
            memory.facts.len(),
            memory.claims.len(),
            memory.beliefs.len()
        ));
    }

    if proposal.simulation_receipt_id.is_some() {
        return Err(
            "truy vấn phụ không được chạy need_simulation của trận thật \
             (simulation_receipt_id phải null)"
                .to_string(),
        );
    }

    if proposal.blocks.is_empty() {
        return Err("truy vấn phụ phải trả ít nhất một block nội dung".to_string());
    }

    let mut seen_ids: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for (idx, block) in proposal.blocks.iter().enumerate() {
        if block.id.trim().is_empty() {
            return Err(format!("block thứ {idx} có id rỗng"));
        }
        if !seen_ids.insert(block.id.as_str()) {
            return Err(format!("block id '{}' bị lặp lại", block.id));
        }
        if block.text.trim().is_empty() {
            return Err(format!("block thứ {idx} ('{}') có text rỗng", block.id));
        }
        if !is_auxiliary_kind(block.kind) {
            return Err(format!(
                "block thứ {idx} ('{}') là block hệ thống; truy vấn phụ chỉ trả \
                 hypothetical hoặc lời giải thích",
                block.id
            ));
        }
    }

    Ok(())
}

/// Chuyển block đề xuất sang block domain (cùng 8 trường, đúng như
/// `turn_runner::commit_turn` làm cho lượt thật).
pub fn blocks_from_proposal(proposal: &FinalResultProposal) -> Vec<NarrativeBlock> {
    proposal
        .blocks
        .iter()
        .map(|b| NarrativeBlock {
            id: b.id.clone(),
            kind: b.kind,
            speaker_id: b.speaker_id.clone(),
            channel: b.channel.clone(),
            text: b.text.clone(),
            reader_visibility: b.reader_visibility,
            epistemic_status: b.epistemic_status,
            known_by_entity_ids: b.known_by_entity_ids.clone(),
        })
        .collect()
}

/// Dựng `NarrativeBlockView` cho kết quả truy vấn phụ, dịch `speaker_id` → tên hiển thị
/// bằng `entities` (bug 6). Tách khỏi `TurnBackendOutcome::Auxiliary` để engine giữ toàn
/// bộ việc I/O: `src/ui` không có `Connection` nên không thể tự tra bảng.
pub fn views_from_blocks(
    blocks: &[NarrativeBlock],
    names: &crate::engine::speaker_labels::EntityNames,
) -> Vec<crate::engine::view_models::NarrativeBlockView> {
    blocks
        .iter()
        .map(|b| crate::engine::view_models::NarrativeBlockView {
            id: b.id.clone(),
            kind: b.kind,
            speaker_label: crate::engine::speaker_labels::resolve_speaker_label(
                names,
                b.speaker_id.as_ref().map(|s| s.as_str()),
            ),
            channel: b.channel.clone(),
            text: b.text.clone(),
        })
        .collect()
}

/// Ghi kết quả truy vấn phụ xuống `auxiliary_outputs` theo `request_id`.
///
/// **Không** chạm `turn_commits`, `narrative_blocks`, `events`, `save_meta.revision` hay
/// `requests.status`. Gọi lại cho cùng `request_id` là idempotent: các dòng cũ của request
/// đó bị xoá trước khi ghi bộ mới.
pub fn execute_auxiliary_query(
    conn: &mut Connection,
    request_id: &RequestId,
    source_revision: Revision,
    blocks: &[NarrativeBlock],
    now_iso: &str,
) -> Result<(), AuxiliaryQueryError> {
    if blocks.is_empty() {
        return Err(AuxiliaryQueryError::NoBlocks(request_id.to_string()));
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "DELETE FROM auxiliary_outputs WHERE request_id = ?1;",
        [request_id.as_str()],
    )?;
    for (ordinal, block) in blocks.iter().enumerate() {
        let kind = serde_json::to_value(block.kind)?
            .as_str()
            .unwrap_or("scene")
            .to_string();
        let visibility = serde_json::to_value(block.reader_visibility)?
            .as_str()
            .unwrap_or("player_scene")
            .to_string();
        let epistemic = serde_json::to_value(block.epistemic_status)?
            .as_str()
            .unwrap_or("fact")
            .to_string();
        let known_by_json = serde_json::to_string(&block.known_by_entity_ids)?;
        tx.execute(
            "INSERT INTO auxiliary_outputs
                (request_id, revision, output_id, turn_id, block_id, kind, ordinal, speaker_id,
                 text, reader_visibility, epistemic_status, known_by_json, body_lower, created_at)
             VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13);",
            rusqlite::params![
                request_id.as_str(),
                source_revision.as_u64() as i64,
                block.id,
                block.id,
                kind,
                ordinal as i64,
                block.speaker_id.as_ref().map(|s| s.as_str()),
                block.text,
                visibility,
                epistemic,
                known_by_json,
                unicode_lower(&block.text),
                now_iso,
            ],
        )?;
    }
    tx.commit()?;

    // Dọn trace của chính request vừa ghi (`request_kind` đã là hypothetical/out_of_story
    // nên `phase 2–3` trong `enforce_retention` áp đúng). Lỗi dọn dẹp không được làm hỏng
    // kết quả đã hiển thị cho người chơi.
    if let Err(e) = enforce_retention(conn) {
        tracing::warn!(error = %e, "Không dọn được trace của truy vấn phụ");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::protocol::{
        ActionResultProposal, NarrativeBlockProposal, ProposedMemoryUpdates, ProposedOutcomes,
        ProposedPlan,
    };
    use crate::domain::outcome::{EpistemicStatus, ReaderVisibility};
    use crate::storage::migrations::run_migrations;

    fn proposal() -> FinalResultProposal {
        FinalResultProposal {
            protocol_version: 1,
            request_id: RequestId::new("req_aux_1").unwrap(),
            loop_flag: "loop_5".to_string(),
            base_revision: 3,
            blocks: vec![NarrativeBlockProposal {
                id: "blk_1".to_string(),
                kind: NarrativeBlockKind::Hypothetical,
                text: "Nếu ngươi rút kiếm, hộ thể chân khí sẽ vỡ trong ba hơi thở.".to_string(),
                speaker_id: None,
                channel: None,
                reader_visibility: ReaderVisibility::PlayerScene,
                epistemic_status: EpistemicStatus::Hypothetical,
                known_by_entity_ids: Default::default(),
            }],
            action_result: ActionResultProposal {
                status: "informational".to_string(),
                summary: "Mô phỏng thử".to_string(),
            },
            plan: ProposedPlan {
                nodes: Vec::new(),
                goal: String::new(),
            },
            proposed_outcomes: ProposedOutcomes {
                elapsed_game_ms: 0,
                nodes: Vec::new(),
            },
            state_updates: Vec::new(),
            entities: Vec::new(),
            scene_updates: serde_json::Value::Null,
            memory_updates: ProposedMemoryUpdates::default(),
            cited_files: Vec::new(),
            simulation_receipt_id: None,
            suggested_actions: Vec::new(),
        }
    }

    fn db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        run_migrations(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO save_meta
                (save_id, schema_version, revision, turn_counter, created_at, updated_at,
                 lineage_root_id, branch_kind)
             VALUES ('save_a', 18, 3, 5, 't', 't', 'root', 'root');",
            [],
        )
        .unwrap();
        conn
    }

    fn count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table};"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn gameplay_scope_is_rejected() {
        assert!(validate_auxiliary_proposal(RequestKind::Gameplay, &proposal()).is_err());
    }

    #[test]
    fn well_formed_hypothetical_is_accepted() {
        for kind in [RequestKind::Hypothetical, RequestKind::OutOfStory] {
            assert!(
                validate_auxiliary_proposal(kind, &proposal()).is_ok(),
                "{kind:?} hợp lệ phải qua"
            );
        }
    }

    #[test]
    fn status_must_be_informational() {
        let mut p = proposal();
        p.action_result.status = "success".to_string();
        let err = validate_auxiliary_proposal(RequestKind::Hypothetical, &p).unwrap_err();
        assert!(err.contains("informational"), "nhận: {err}");

        p.action_result.status = "INFORMATIONAL".to_string();
        assert!(
            validate_auxiliary_proposal(RequestKind::Hypothetical, &p).is_ok(),
            "so sánh không phân biệt hoa/thường"
        );
    }

    #[test]
    fn no_mutations_or_elapsed_time_allowed() {
        let mut p = proposal();
        p.proposed_outcomes.elapsed_game_ms = 3_000;
        assert!(validate_auxiliary_proposal(RequestKind::Hypothetical, &p).is_err());

        let mut p = proposal();
        p.state_updates
            .push(crate::ai::protocol::ProposedStateUpdate::StatDelta {
                source_plan_node_id: crate::domain::ids::PlanNodeId::new("n1").unwrap(),
                character_id: crate::domain::ids::EntityId::new("player_1").unwrap(),
                stat: "hp".to_string(),
                delta: -1,
            });
        assert!(validate_auxiliary_proposal(RequestKind::Hypothetical, &p).is_err());

        let mut p = proposal();
        p.proposed_outcomes
            .nodes
            .push(crate::ai::protocol::NodeOutcome {
                plan_node_id: crate::domain::ids::PlanNodeId::new("n1").unwrap(),
                status: "success".to_string(),
            });
        assert!(validate_auxiliary_proposal(RequestKind::Hypothetical, &p).is_err());

        let mut p = proposal();
        p.entities.push(serde_json::json!({"id": "npc_9"}));
        assert!(validate_auxiliary_proposal(RequestKind::Hypothetical, &p).is_err());

        let mut p = proposal();
        p.scene_updates = serde_json::json!({"location": "loc_2"});
        assert!(validate_auxiliary_proposal(RequestKind::Hypothetical, &p).is_err());

        let mut p = proposal();
        p.memory_updates
            .facts
            .push(serde_json::json!({"text": "giả định thành fact"}));
        assert!(validate_auxiliary_proposal(RequestKind::Hypothetical, &p).is_err());

        let mut p = proposal();
        p.plan.nodes.push(crate::ai::protocol::ProposedPlanNode {
            id: crate::domain::ids::PlanNodeId::new("n1").unwrap(),
            actor_id: crate::domain::ids::EntityId::new("player_1").unwrap(),
            intent: serde_json::json!({"kind": "move"}),
            depends_on: Vec::new(),
        });
        assert!(validate_auxiliary_proposal(RequestKind::Hypothetical, &p).is_err());

        let mut p = proposal();
        p.simulation_receipt_id = Some("sim_1".to_string());
        assert!(validate_auxiliary_proposal(RequestKind::Hypothetical, &p).is_err());
    }

    #[test]
    fn blocks_must_be_present_non_blank_and_unique() {
        let mut p = proposal();
        p.blocks.clear();
        assert!(validate_auxiliary_proposal(RequestKind::Hypothetical, &p).is_err());

        let mut p = proposal();
        p.blocks[0].text = "   ".to_string();
        assert!(validate_auxiliary_proposal(RequestKind::Hypothetical, &p).is_err());

        let mut p = proposal();
        p.blocks.push(p.blocks[0].clone());
        assert!(validate_auxiliary_proposal(RequestKind::Hypothetical, &p).is_err());
    }

    #[test]
    fn system_block_is_rejected() {
        let mut p = proposal();
        p.blocks[0].kind = NarrativeBlockKind::System;
        let err = validate_auxiliary_proposal(RequestKind::Hypothetical, &p).unwrap_err();
        assert!(err.contains("hệ thống"), "nhận: {err}");
    }

    #[test]
    fn writes_only_auxiliary_outputs_and_never_touches_revision() {
        let mut conn = db();
        let p = proposal();
        let blocks = blocks_from_proposal(&p);
        execute_auxiliary_query(
            &mut conn,
            &p.request_id,
            Revision::new(3),
            &blocks,
            "2024-01-01T00:00:00Z",
        )
        .unwrap();

        assert_eq!(count(&conn, "auxiliary_outputs"), 1);
        assert_eq!(count(&conn, "turn_commits"), 0, "query không được tạo lượt");
        assert_eq!(
            count(&conn, "narrative_blocks"),
            0,
            "không ghi vào bảng thật"
        );
        assert_eq!(count(&conn, "events"), 0, "không sinh event");

        let (revision, turn_counter): (i64, i64) = conn
            .query_row(
                "SELECT revision, turn_counter FROM save_meta LIMIT 1;",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(revision, 3, "world revision không được bump");
        assert_eq!(turn_counter, 5, "turn_counter không được tăng");

        let (kind, ordinal, epistemic, visibility, body_lower): (
            String,
            i64,
            String,
            String,
            String,
        ) = conn
            .query_row(
                "SELECT kind, ordinal, epistemic_status, reader_visibility, body_lower
                 FROM auxiliary_outputs WHERE request_id = ?1;",
                [p.request_id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(kind, "hypothetical");
        assert_eq!(ordinal, 0);
        assert_eq!(epistemic, "hypothetical");
        assert_eq!(visibility, "player_scene");
        assert!(
            body_lower.contains("nếu ngươi rút kiếm"),
            "body_lower phải là bản chữ thường để tìm kiếm: {body_lower}"
        );

        // Không có request nào bị đánh dấu committed.
        let committed: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM requests WHERE status = 'committed';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(committed, 0);
    }

    #[test]
    fn rewriting_same_request_is_idempotent() {
        let mut conn = db();
        let p = proposal();
        let blocks = blocks_from_proposal(&p);
        execute_auxiliary_query(&mut conn, &p.request_id, Revision::new(3), &blocks, "t1").unwrap();

        let mut shorter = blocks.clone();
        shorter[0].id = "blk_r1".to_string();
        shorter[0].text = "Bản viết lại ngắn gọn.".to_string();
        execute_auxiliary_query(&mut conn, &p.request_id, Revision::new(3), &shorter, "t2")
            .unwrap();

        // Bộ 1 block ngắn hơn phải thay thế, không cộng dồn.
        let mut two = blocks.clone();
        two.push(NarrativeBlock {
            id: "blk_2".to_string(),
            kind: NarrativeBlockKind::Inference,
            speaker_id: None,
            channel: None,
            text: "Suy ra: hộ thể chân khí chỉ chịu được một đòn.".to_string(),
            reader_visibility: ReaderVisibility::PlayerScene,
            epistemic_status: EpistemicStatus::Hypothetical,
            known_by_entity_ids: Default::default(),
        });
        execute_auxiliary_query(&mut conn, &p.request_id, Revision::new(3), &two, "t3").unwrap();

        let rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM auxiliary_outputs WHERE request_id = ?1;",
                [p.request_id.as_str()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 2, "ghi lại phải thay thế bộ cũ của cùng request");

        let ordinals: Vec<i64> = conn
            .prepare(
                "SELECT ordinal FROM auxiliary_outputs WHERE request_id = ?1 ORDER BY ordinal;",
            )
            .unwrap()
            .query_map([p.request_id.as_str()], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(ordinals, vec![0, 1]);
    }

    #[test]
    fn empty_block_set_is_refused_before_writing() {
        let mut conn = db();
        let request_id = RequestId::new("req_aux_empty").unwrap();
        let err = execute_auxiliary_query(&mut conn, &request_id, Revision::new(3), &[], "t")
            .unwrap_err();
        assert!(matches!(err, AuxiliaryQueryError::NoBlocks(_)));
        assert_eq!(count(&conn, "auxiliary_outputs"), 0);
    }

    #[test]
    fn system_block_cannot_be_persisted_even_if_validator_is_bypassed() {
        // CHECK của 0018 không có 'system' — đây là lớp phòng thủ thứ hai ngoài validator.
        let mut conn = db();
        let request_id = RequestId::new("req_aux_sys").unwrap();
        let blocks = vec![NarrativeBlock {
            id: "blk_sys".to_string(),
            kind: NarrativeBlockKind::System,
            speaker_id: None,
            channel: None,
            text: "block hệ thống".to_string(),
            reader_visibility: ReaderVisibility::PlayerScene,
            epistemic_status: EpistemicStatus::Fact,
            known_by_entity_ids: Default::default(),
        }];
        let err = execute_auxiliary_query(&mut conn, &request_id, Revision::new(3), &blocks, "t")
            .unwrap_err();
        assert!(matches!(err, AuxiliaryQueryError::Sqlite(_)));
        assert_eq!(count(&conn, "auxiliary_outputs"), 0);
    }
}
