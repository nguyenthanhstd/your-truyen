//! Cổng "kiểm quyền trước, xem sau" cho stream có khối tường thuật (T67).
//!
//! `.plan/21` §7 chốt: *"preview sau full candidate parse/schema/quyền ở bản đầu"* và
//! *"Nếu chưa xác nhận quyền thì không render chữ trước rồi mới che sau."* Module này là
//! chốt chặn duy nhất giữa [`StreamAssembler`] (nơi chữ thô còn nằm trong buffer) và
//! tầng UI (nơi chữ thành `NarrativeBlockView`).
//!
//! Trình tự bắt buộc, đúng thứ tự:
//! 1. Chờ `finish_reason` thành công và mọi tool call trọn args → [`StreamAssembler::assembled_final`].
//! 2. `parse_strict_json::<AgentWireMessage>` — chặn khóa trùng, JSON cụt, rác sau object.
//! 3. Kiểm schema từng khối (`NarrativeBlock::validate`) — id/channel không chứa ký tự điều khiển.
//! 4. Kiểm **quyền đọc** của từng khối theo [`PerspectiveScope`] hiện tại.
//! 5. Chỉ khi cả 4 bước trên đều qua mới nhả [`BlockPreview`].
//!
//! Hủy/lỗi ở bất kỳ bước nào ⇒ [`StreamEnd::Failed`] và draft bị bỏ hoàn toàn: không có
//! đường nào để chữ chưa được kiểm lọt ra UI, vì `preview()` là hàm duy nhất trả nội dung
//! và nó trả `Result`.
//!
//! Module thuần: 0 I/O, 0 GUI, 0 mạng. Nó chỉ đọc kết quả đã có trong bộ nhớ.

use std::collections::BTreeSet;
use std::time::Instant;

use crate::ai::protocol::{AgentWireMessage, FinalResultProposal};
use crate::ai::streaming::{StreamAssembler, StreamEnd, StreamError};
use crate::ai::strict_json::{StrictJsonError, parse_strict_json};
use crate::domain::ids::{EntityId, RequestId};
use crate::domain::outcome::{
    EpistemicStatus, NarrativeBlock, NarrativeBlockKind, ReaderVisibility,
};
use crate::engine::knowledge::{PerspectiveScope, ReaderVisibility as ScopeVisibility};

/// Lý do một stream không được phép preview.
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum BlockStreamError {
    /// Stream chưa xong: còn chờ `finish_reason`, tool call chưa trọn args, hoặc EOF cụt.
    #[error("Stream chưa hoàn tất nên chưa có candidate để kiểm quyền")]
    NotComplete,

    /// `[DONE]`/`finish_reason` đã tới nhưng model bị cắt (`length`, `content_filter`).
    #[error("Stream bị cắt bởi finish_reason '{0}' nên không có final hợp lệ")]
    Truncated(String),

    /// Transport/hủy: draft phải bị bỏ.
    #[error("Stream lỗi: {0}")]
    Transport(String),

    /// JSON không qua được strict parse (khóa trùng, rác sau object, cụt).
    #[error("JSON final không hợp lệ: {0}")]
    StrictJson(String),

    /// JSON hợp lệ nhưng không phải `final_result` (ví dụ `need_files`).
    #[error("Wire message '{0}' không chứa khối tường thuật để preview")]
    NotFinalResult(String),

    /// `request_id` trong final khác lượt đang chạy — response muộn của lượt cũ.
    #[error("Final mang request_id '{found}' không khớp lượt đang chạy '{expected}'")]
    RequestMismatch { expected: String, found: String },

    /// Một khối vi phạm schema domain (id rỗng, ký tự điều khiển...).
    #[error("Khối '{block_id}' không hợp lệ: {reason}")]
    InvalidBlock { block_id: String, reason: String },

    /// Khối có nội dung mà góc nhìn hiện tại không được phép đọc.
    #[error("Khối '{block_id}' không thuộc quyền đọc của góc nhìn hiện tại")]
    NotVisible { block_id: String },

    /// Khối mang `known_by` không giao với góc nhìn ⇒ tuyệt đối không lộ.
    #[error("Khối '{block_id}' chỉ dành cho nhân vật khác nên bị loại")]
    UnknownToPerspective { block_id: String },
}

/// Cổng chặn: chỉ nhả chữ **sau khi** candidate đã parse + kiểm schema + kiểm quyền.
#[derive(Debug, Clone)]
pub struct BlockStreamGate {
    expected_request_id: String,
    scope: PerspectiveScope,
    /// Có áp bộ lọc `known_by_entity_ids` hay không. Người đọc toàn tri thì không.
    entity_scoped: bool,
    released: bool,
}

/// Nội dung đã được kiểm quyền, sẵn sàng cho UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockPreview {
    /// Request id của lượt đã sinh ra nội dung này.
    pub request_id: String,
    /// Khối được phép hiển thị, giữ nguyên thứ tự model gửi.
    pub blocks: Vec<NarrativeBlock>,
    /// Số khối bị loại vì ngoài quyền đọc (không kèm nội dung — chỉ để log/kiểm thử).
    pub withheld: usize,
}

impl BlockPreview {
    /// Số khối hiển thị được.
    pub fn visible_count(&self) -> usize {
        self.blocks.len()
    }

    /// Gộp văn bản các khối hiển thị, mỗi khối một đoạn — dùng cho export thuần.
    pub fn plain_text(&self) -> String {
        self.blocks
            .iter()
            .map(|block| block.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// Góc nhìn mặc định của người chơi: thấy cảnh của mình, không thấy suy nghĩ kẻ khác.
pub fn player_perspective(allowed_entity_ids: &[&str]) -> PerspectiveScope {
    PerspectiveScope {
        reader_visibility_allowlist: vec![
            ScopeVisibility::PlayerVisible,
            ScopeVisibility::CharacterVisible,
        ],
        allowed_entity_ids: allowed_entity_ids
            .iter()
            .map(|id| (*id).to_string())
            .collect(),
        allow_rumors: false,
    }
}

/// Góc nhìn người đọc toàn tri: thấy mọi lớp, kể cả lời đồn và nội dung hệ thống.
pub fn omniscient_perspective() -> PerspectiveScope {
    PerspectiveScope {
        reader_visibility_allowlist: vec![
            ScopeVisibility::PlayerVisible,
            ScopeVisibility::CharacterVisible,
            ScopeVisibility::SystemOnly,
            ScopeVisibility::Private,
        ],
        allowed_entity_ids: Vec::new(),
        allow_rumors: true,
    }
}

/// Ánh xạ `ReaderVisibility` của domain sang từ vựng của `engine::knowledge`.
///
/// Hai enum này **khác nhau có chủ đích** (xem ghi chú trong `outcome.rs` và
/// `knowledge.rs`), nên phép ánh xạ phải tường minh chứ không thể `as`/`transmute`.
pub const fn scope_visibility(visibility: ReaderVisibility) -> ScopeVisibility {
    match visibility {
        ReaderVisibility::PlayerScene => ScopeVisibility::PlayerVisible,
        ReaderVisibility::Omniscient => ScopeVisibility::CharacterVisible,
        ReaderVisibility::Restricted => ScopeVisibility::Private,
    }
}

impl BlockStreamGate {
    /// Tạo cổng mức thấp. Danh sách `allowed_entity_ids` rỗng nghĩa là góc nhìn này
    /// **không** bị giới hạn theo nhân vật; có phần tử thì `known_by` phải giao.
    pub fn new(expected_request_id: &RequestId, scope: PerspectiveScope) -> Self {
        let entity_scoped = !scope.allowed_entity_ids.is_empty();
        Self {
            expected_request_id: expected_request_id.as_str().to_string(),
            scope,
            entity_scoped,
            released: false,
        }
    }

    /// Cổng cho người chơi: chỉ thấy cảnh của chính mình và khối `known_by` có người chơi.
    pub fn player(expected_request_id: &RequestId, known_entity_ids: &[&str]) -> Self {
        Self::new(expected_request_id, player_perspective(known_entity_ids))
    }

    /// Cổng cho người đọc toàn tri: thấy mọi lớp, không lọc theo entity.
    pub fn omniscient(expected_request_id: &RequestId) -> Self {
        Self::new(expected_request_id, omniscient_perspective())
    }

    pub fn scope(&self) -> &PerspectiveScope {
        &self.scope
    }

    pub fn expected_request_id(&self) -> &str {
        &self.expected_request_id
    }

    /// Đã nhả preview chưa. Cổng chỉ nhả **một lần** cho mỗi lượt.
    pub fn released(&self) -> bool {
        self.released
    }

    /// Nạp buffer mạng vào assembler. Sau khi hủy/lỗi, assembler từ chối mọi byte tiếp theo.
    pub fn push_sse(
        &self,
        assembler: &mut StreamAssembler,
        raw: &str,
        now: Instant,
    ) -> Result<usize, BlockStreamError> {
        if self.released {
            return Err(BlockStreamError::Transport(
                "cổng đã nhả preview nên không nhận thêm byte".to_string(),
            ));
        }
        assembler
            .push_sse_buffer(raw, now)
            .map_err(|err| BlockStreamError::Transport(err.to_string()))
    }

    /// Hủy lượt: draft trong assembler không bao giờ được nhả.
    pub fn cancel(&mut self, assembler: &mut StreamAssembler) {
        assembler.cancel();
    }

    /// Bước 1–5: lấy candidate từ assembler, parse, kiểm schema, kiểm quyền.
    pub fn preview(
        &mut self,
        assembler: &mut StreamAssembler,
    ) -> Result<BlockPreview, BlockStreamError> {
        if self.released {
            return Err(BlockStreamError::Transport(
                "cổng chỉ nhả preview một lần cho mỗi lượt".to_string(),
            ));
        }

        let assembled = match assembler.finish_eof() {
            StreamEnd::Complete(assembled) => assembled,
            StreamEnd::Incomplete => return Err(BlockStreamError::NotComplete),
            StreamEnd::Truncated(reason) => {
                return Err(BlockStreamError::Truncated(reason.as_str().to_string()));
            }
            StreamEnd::Failed(err) => return Err(self.transport_error(&err)),
        };

        // Bước 2: strict parse trên **toàn bộ** text đã ghép, không parse từng chunk.
        let wire: AgentWireMessage = parse_strict_json(&assembled.text)
            .map_err(|err| BlockStreamError::StrictJson(describe_strict(&err)))?;

        let proposal = match wire {
            AgentWireMessage::FinalResult(proposal) => *proposal,
            other => {
                return Err(BlockStreamError::NotFinalResult(
                    wire_kind(&other).to_string(),
                ));
            }
        };

        // Chặn response muộn của lượt cũ lọt vào lượt mới.
        if proposal.request_id.as_str() != self.expected_request_id {
            return Err(BlockStreamError::RequestMismatch {
                expected: self.expected_request_id.clone(),
                found: proposal.request_id.as_str().to_string(),
            });
        }

        let preview = self.build_preview(&proposal)?;
        self.released = true;
        Ok(preview)
    }

    fn transport_error(&self, err: &StreamError) -> BlockStreamError {
        BlockStreamError::Transport(err.to_string())
    }

    fn build_preview(
        &self,
        proposal: &FinalResultProposal,
    ) -> Result<BlockPreview, BlockStreamError> {
        let mut blocks = Vec::with_capacity(proposal.blocks.len());
        let mut withheld = 0usize;

        for raw in &proposal.blocks {
            let block = NarrativeBlock {
                id: raw.id.clone(),
                kind: raw.kind,
                speaker_id: raw.speaker_id.clone(),
                channel: raw.channel.clone(),
                text: raw.text.clone(),
                reader_visibility: raw.reader_visibility,
                epistemic_status: raw.epistemic_status,
                known_by_entity_ids: raw.known_by_entity_ids.clone(),
            };

            // Bước 3: schema domain.
            block
                .validate()
                .map_err(|err| BlockStreamError::InvalidBlock {
                    block_id: block.id.clone(),
                    reason: err.to_string(),
                })?;

            // Bước 4: quyền đọc.
            match self.visibility_of(&block) {
                Ok(true) => blocks.push(block),
                Ok(false) => withheld += 1,
                Err(err) => return Err(err),
            }
        }

        Ok(BlockPreview {
            request_id: proposal.request_id.as_str().to_string(),
            blocks,
            withheld,
        })
    }

    /// `Ok(true)` = được xem; `Ok(false)` = bị che; `Err` = khối khai báo quyền mâu thuẫn.
    fn visibility_of(&self, block: &NarrativeBlock) -> Result<bool, BlockStreamError> {
        let scope_vis = scope_visibility(block.reader_visibility);
        if !self.scope.reader_visibility_allowlist.contains(&scope_vis) {
            return Ok(false);
        }
        if !self.reader_allows_rumors() && block.epistemic_status == EpistemicStatus::Rumor {
            return Ok(false);
        }
        if block.known_by_entity_ids.is_empty() {
            // Rỗng = chỉ hệ thống biết → cần quyền SystemOnly, trừ khi là cảnh người chơi
            // vốn không cần `known_by` (`.plan/05` cho phép bỏ trống ở PlayerScene).
            if block.reader_visibility == ReaderVisibility::PlayerScene {
                return Ok(true);
            }
            return Ok(self
                .scope
                .reader_visibility_allowlist
                .contains(&ScopeVisibility::SystemOnly));
        }
        if !self.entity_scoped {
            return Ok(true);
        }
        let known_to_scope = block.known_by_entity_ids.iter().any(|id| {
            self.scope
                .allowed_entity_ids
                .iter()
                .any(|allowed| allowed == id.as_str())
        });
        if !known_to_scope {
            return Err(BlockStreamError::UnknownToPerspective {
                block_id: block.id.clone(),
            });
        }
        Ok(true)
    }

    fn reader_allows_rumors(&self) -> bool {
        self.scope.allow_rumors
    }
}

/// Nhãn tiếng Việt cho `NarrativeBlockKind`, dùng ở export và test.
pub fn kind_label_vi(kind: NarrativeBlockKind) -> &'static str {
    kind.label_vi()
}

/// Nhãn tiếng Việt cho `ReaderVisibility`, dùng trong bản export toàn tri.
pub fn visibility_label_vi(visibility: ReaderVisibility) -> &'static str {
    visibility.label_vi()
}

/// Nhãn tiếng Việt cho `EpistemicStatus`, dùng trong bản export toàn tri.
pub fn epistemic_label_vi(status: EpistemicStatus) -> &'static str {
    status.label_vi()
}

fn describe_strict(err: &StrictJsonError) -> String {
    err.to_string()
}

fn wire_kind(msg: &AgentWireMessage) -> &'static str {
    match msg {
        AgentWireMessage::NeedFiles { .. } => "need_files",
        AgentWireMessage::NeedSimulation { .. } => "need_simulation",
        AgentWireMessage::FinalResult(_) => "final_result",
        AgentWireMessage::Clarification { .. } => "clarification",
    }
}

/// Tập entity mà góc nhìn người chơi biết — trợ giúp cho tầng gọi dựng [`PerspectiveScope`].
pub fn known_entities<'a, I>(ids: I) -> BTreeSet<EntityId>
where
    I: IntoIterator<Item = &'a EntityId>,
{
    ids.into_iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::ai::streaming::StreamEvent;
    const REQUEST: &str = "turn_t67_001";

    fn final_json(blocks: &str) -> String {
        format!(
            r#"{{"protocol_version":2,"type":"final_result","request_id":"{REQUEST}","loop_flag":"loop_1","base_revision":1,"blocks":[{blocks}],"action_result":{{"status":"success","summary":"Đi tới Ngoại Viện"}},"plan":{{"nodes":[{{"id":"n1","actor_id":"player_1","intent":{{"type":"move","to_location_id":"loc_outer_courtyard"}},"depends_on":[]}}],"goal":"Di chuyển"}},"proposed_outcomes":{{"elapsed_game_ms":3000,"nodes":[{{"plan_node_id":"n1","status":"success"}}]}}}}"#
        )
    }

    fn push_text(assembler: &mut StreamAssembler, text: &str) {
        assembler
            .push(
                StreamEvent::Delta {
                    text: text.to_string(),
                },
                Instant::now(),
            )
            .expect("delta");
    }

    fn finish(assembler: &mut StreamAssembler) {
        assembler
            .push(
                StreamEvent::Finish {
                    reason: crate::ai::streaming::FinishReason::Stop,
                },
                Instant::now(),
            )
            .expect("finish");
    }

    fn complete_stream(text: &str) -> StreamAssembler {
        let mut assembler = StreamAssembler::new();
        push_text(&mut assembler, text);
        finish(&mut assembler);
        assembler
    }

    fn gate() -> BlockStreamGate {
        BlockStreamGate::new(
            &RequestId::new(REQUEST).unwrap(),
            player_perspective(&["player_1"]),
        )
    }

    #[test]
    fn block_stream_preview_waits_for_complete_candidate() {
        let mut gate = gate();
        let mut assembler = StreamAssembler::new();
        // Chữ đã về nhưng chưa có finish_reason: tuyệt đối chưa được preview.
        push_text(&mut assembler, &final_json(""));
        assert_eq!(
            gate.preview(&mut assembler),
            Err(BlockStreamError::NotComplete)
        );
        assert!(!gate.released(), "cổng phải còn đóng");
    }

    #[test]
    fn block_stream_preview_applies_visibility_before_releasing_text() {
        let mut gate = gate();
        let blocks = concat!(
            r#"{"id":"b1","kind":"scene","text":"Sương tan trên bậc đá.","reader_visibility":"player_scene","known_by_entity_ids":["player_1"]},"#,
            r#"{"id":"b2","kind":"thought","text":"Hắn giấu lệnh bài dưới áo.","reader_visibility":"restricted","epistemic_status":"fact","known_by_entity_ids":["npc_002"]}"#
        );
        let mut assembler = complete_stream(&final_json(blocks));
        let preview = gate.preview(&mut assembler).expect("preview hợp lệ");

        assert_eq!(preview.visible_count(), 1);
        assert_eq!(preview.blocks[0].id, "b1");
        assert_eq!(preview.withheld, 1, "khối restricted phải bị che");
        assert!(
            !preview.plain_text().contains("lệnh bài"),
            "chữ chưa được phép không lọt vào preview: {}",
            preview.plain_text()
        );
        assert!(gate.released());
    }

    #[test]
    fn block_stream_preview_omniscient_sees_every_layer() {
        let mut gate =
            BlockStreamGate::new(&RequestId::new(REQUEST).unwrap(), omniscient_perspective());
        let blocks = concat!(
            r#"{"id":"b1","kind":"scene","text":"Sương tan.","reader_visibility":"player_scene"},"#,
            r#"{"id":"b2","kind":"thought","text":"Hắn giấu lệnh bài.","reader_visibility":"omniscient","known_by_entity_ids":["npc_002"]},"#,
            r#"{"id":"b3","kind":"system","text":"Điểm chạm kết thúc chương.","reader_visibility":"omniscient","epistemic_status":"rumor"}"#
        );
        let mut assembler = complete_stream(&final_json(blocks));
        let preview = gate.preview(&mut assembler).expect("preview toàn tri");
        assert_eq!(preview.visible_count(), 3);
        assert_eq!(preview.withheld, 0);
    }

    #[test]
    fn block_stream_discards_draft_on_cancel() {
        let mut gate = gate();
        let mut assembler = StreamAssembler::new();
        push_text(&mut assembler, &final_json(""));
        gate.cancel(&mut assembler);
        assert_eq!(
            gate.preview(&mut assembler),
            Err(BlockStreamError::Transport(
                StreamError::Cancelled.to_string()
            ))
        );
        assert!(!gate.released());
        assert!(assembler.assembled_final().is_none());
    }

    #[test]
    fn block_stream_discards_draft_on_truncated_finish() {
        let mut gate = gate();
        let mut assembler = StreamAssembler::new();
        push_text(&mut assembler, &final_json(""));
        assembler
            .push(
                StreamEvent::Finish {
                    reason: crate::ai::streaming::FinishReason::Length,
                },
                Instant::now(),
            )
            .expect("finish length");
        match gate.preview(&mut assembler) {
            Err(BlockStreamError::Truncated(reason)) => assert_eq!(reason, "length"),
            other => panic!("mong Truncated, nhận {other:?}"),
        }
        assert!(!gate.released());
    }

    #[test]
    fn block_stream_rejects_duplicate_json_keys_before_preview() {
        let mut gate = gate();
        let text = final_json("").replace(
            r#""loop_flag":"loop_1""#,
            r#""loop_flag":"loop_1","loop_flag":"loop_2""#,
        );
        let mut assembler = complete_stream(&text);
        match gate.preview(&mut assembler) {
            Err(BlockStreamError::StrictJson(msg)) => {
                assert!(msg.contains("lặp"), "phải là lỗi khoá trùng: {msg}");
                assert!(msg.contains("loop_flag"), "phải nêu đúng tên khoá: {msg}");
            }
            other => panic!("mong StrictJson, nhận {other:?}"),
        }
        assert!(!gate.released());
    }

    #[test]
    fn block_stream_rejects_mismatched_request_id() {
        let mut gate = BlockStreamGate::new(
            &RequestId::new("turn_khac").unwrap(),
            player_perspective(&["player_1"]),
        );
        let mut assembler = complete_stream(&final_json(""));
        match gate.preview(&mut assembler) {
            Err(BlockStreamError::RequestMismatch { expected, found }) => {
                assert_eq!(expected, "turn_khac");
                assert_eq!(found, REQUEST);
            }
            other => panic!("mong RequestMismatch, nhận {other:?}"),
        }
        assert!(!gate.released());
    }

    #[test]
    fn block_stream_releases_only_once() {
        let mut gate = gate();
        let mut assembler = complete_stream(&final_json(""));
        assert!(gate.preview(&mut assembler).is_ok());
        assert_eq!(
            gate.preview(&mut assembler),
            Err(BlockStreamError::Transport(
                "cổng chỉ nhả preview một lần cho mỗi lượt".to_string()
            ))
        );
    }

    #[test]
    fn block_stream_kind_and_visibility_labels_are_vietnamese() {
        for kind in [
            NarrativeBlockKind::Scene,
            NarrativeBlockKind::Action,
            NarrativeBlockKind::Dialogue,
            NarrativeBlockKind::Thought,
            NarrativeBlockKind::Inference,
            NarrativeBlockKind::Hypothetical,
            NarrativeBlockKind::System,
        ] {
            assert!(!kind_label_vi(kind).is_empty());
        }
        assert_eq!(
            visibility_label_vi(ReaderVisibility::PlayerScene),
            "cảnh người chơi"
        );
        assert_eq!(epistemic_label_vi(EpistemicStatus::Rumor), "lời đồn");
    }
}
