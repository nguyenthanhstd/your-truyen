use serde::{Deserialize, Serialize};

use crate::domain::errors::DomainError;
use crate::domain::ids::{AbilityId, EntityId, ItemDefId, LocationId, validate_control_field};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    Gameplay,
    Hypothetical,
    OutOfStory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentKind {
    AutoDetect,
    Action,
    Dialogue,
    Thought,
    Inference,
    Hypothetical,
    OutOfStory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentOrigin {
    UserTagged,
    AutoDetected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSegment {
    pub id: String,
    pub kind: SegmentKind,
    pub actor_id: Option<EntityId>,
    pub target_ids: Vec<EntityId>,
    pub channel: Option<String>,
    pub text: String,
    pub origin: SegmentOrigin,
}

impl InputSegment {
    pub fn validate(&self) -> Result<(), DomainError> {
        validate_control_field("input_segment.id", &self.id)?;
        if self.id.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "input_segment.id",
                reason: "id đoạn nhập không được rỗng".to_string(),
            });
        }
        if let Some(channel) = &self.channel {
            validate_control_field("input_segment.channel", channel)?;
        }
        if self.text.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "input_segment.text",
                reason: "nội dung đoạn nhập không được rỗng".to_string(),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerIntent {
    pub request_kind: RequestKind,
    pub text_original: String,
    pub segments: Vec<InputSegment>,
}

impl PlayerIntent {
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.text_original.trim().is_empty() {
            return Err(DomainError::ValidationFailed {
                field: "player_intent.text_original",
                reason: "nội dung người chơi nhập không được rỗng".to_string(),
            });
        }
        for segment in &self.segments {
            segment.validate()?;
        }
        Ok(())
    }
}

/// Tách biệt hoàn toàn với ActualLifeState và KnownLifeStatus (.plan/10 T02, .plan/21 §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionStatus {
    Success,
    Blocked,
    Failed,
    Partial,
    Informational,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionResult {
    pub status: ActionStatus,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionIntent {
    Move {
        to_location_id: LocationId,
    },
    Speak {
        channel: Option<String>,
        target_ids: Vec<EntityId>,
        text: String,
    },
    Attack {
        target_id: EntityId,
    },
    Retreat {
        to_location_id: Option<LocationId>,
    },
    UseItem {
        item_definition_id: ItemDefId,
    },
    Buy {
        offer_id: String,
        quantity: u32,
    },
    Sell {
        item_definition_id: ItemDefId,
        quantity: u32,
    },
    Rest {
        duration_ms: u64,
    },
    Cultivate {
        duration_ms: u64,
    },
    AttemptBreakthrough,
    Inspect {
        target_id: Option<EntityId>,
    },
    Wait {
        duration_ms: u64,
    },
    UseAbility {
        ability_id: AbilityId,
        target_ids: Vec<EntityId>,
    },
    Interact {
        target_id: EntityId,
        /// Mô tả ngắn cách tương tác ("trò chuyện thân thiện", "hỏi đường"…).
        ///
        /// Không bắt buộc trên wire: model thường chỉ gửi `target_id`, và resolver
        /// (`resolve_interaction`) không dùng tới trường này. Thiếu khoá mà vẫn bắt
        /// buộc thì `serde` báo `missing field \`detail\`` và **cả kế hoạch** bị loại
        /// (NHAT-KY 117).
        #[serde(default)]
        detail: String,
    },
    Delegate {
        actor_id: EntityId,
        instruction: String,
    },
    Research {
        topic: String,
    },
    ProposeContract {
        target_ids: Vec<EntityId>,
        summary: String,
    },
    /// Gán một hiệu ứng trạng thái lên một nhân vật (thiên đạo giáng độc, trọng thương,
    /// phong ấn…). Model khai báo tag; Rust quyết định `effect_id`/thời điểm bắt đầu và
    /// kiểm chứng lại toàn bộ trước khi ghi.
    ApplyEffect {
        target_id: EntityId,
        effect_def_id: String,
        /// Tag do model khai báo. Từ vựng tự do: tag chuẩn (`injured`, `poisoned`, …)
        /// có nhãn tiếng Việt cố định, tag lạ hiển thị nguyên văn.
        #[serde(default)]
        tags: Vec<String>,
        /// Thời gian tồn tại tính từ lúc áp dụng; `None` = vĩnh viễn.
        #[serde(default)]
        expires_in_ms: Option<u64>,
    },
}

impl ActionIntent {
    /// Có resolver tất định trong Rust hay không (`engine::plan_node_executor`).
    ///
    /// Hành động `false` vẫn được phép nằm trong kế hoạch đã duyệt: node không có
    /// resolver trả về bước rỗng (0 hiệu lực) để kế hoạch hỗn hợp vẫn commit được.
    pub const fn has_deterministic_resolver(&self) -> bool {
        matches!(
            self,
            Self::Move { .. }
                | Self::Attack { .. }
                | Self::Buy { .. }
                | Self::Sell { .. }
                | Self::UseItem { .. }
                | Self::Interact { .. }
                | Self::Cultivate { .. }
                | Self::ApplyEffect { .. }
                | Self::UseAbility { .. }
                | Self::AttemptBreakthrough
                | Self::Retreat {
                    to_location_id: Some(_)
                }
        )
    }

    pub fn validate(&self) -> Result<(), DomainError> {
        match self {
            Self::Speak { channel, text, .. } => {
                if let Some(ch) = channel {
                    validate_control_field("action_intent.channel", ch)?;
                }
                if text.trim().is_empty() {
                    return Err(DomainError::ValidationFailed {
                        field: "action_intent.text",
                        reason: "lời thoại không được rỗng".to_string(),
                    });
                }
                Ok(())
            }
            Self::Buy { offer_id, quantity } => {
                validate_control_field("action_intent.offer_id", offer_id)?;
                if offer_id.trim().is_empty() || *quantity == 0 {
                    return Err(DomainError::ValidationFailed {
                        field: "action_intent.buy",
                        reason: "offer_id phải khác rỗng và quantity > 0".to_string(),
                    });
                }
                Ok(())
            }
            Self::Sell { quantity, .. } => {
                if *quantity == 0 {
                    return Err(DomainError::ValidationFailed {
                        field: "action_intent.sell.quantity",
                        reason: "quantity phải lớn hơn 0".to_string(),
                    });
                }
                Ok(())
            }
            Self::Interact { detail, .. } => {
                // `detail` là mô tả tuỳ chọn cho UI, không phải điều kiện để mô phỏng
                // được hành động (NHAT-KY 117).
                if !detail.is_empty() {
                    validate_control_field("action_intent.detail", detail)?;
                }
                Ok(())
            }
            Self::Delegate { instruction, .. } => {
                if instruction.trim().is_empty() {
                    return Err(DomainError::ValidationFailed {
                        field: "action_intent.instruction",
                        reason: "instruction không được rỗng".to_string(),
                    });
                }
                Ok(())
            }
            Self::Research { topic } => {
                if topic.trim().is_empty() {
                    return Err(DomainError::ValidationFailed {
                        field: "action_intent.topic",
                        reason: "topic không được rỗng".to_string(),
                    });
                }
                Ok(())
            }
            Self::ProposeContract { summary, .. } => {
                if summary.trim().is_empty() {
                    return Err(DomainError::ValidationFailed {
                        field: "action_intent.summary",
                        reason: "summary không được rỗng".to_string(),
                    });
                }
                Ok(())
            }
            Self::ApplyEffect {
                effect_def_id,
                tags,
                ..
            } => {
                validate_control_field("action_intent.effect_def_id", effect_def_id)?;
                if effect_def_id.trim().is_empty() {
                    return Err(DomainError::ValidationFailed {
                        field: "action_intent.effect_def_id",
                        reason: "mã hiệu ứng không được rỗng".to_string(),
                    });
                }
                for tag in tags {
                    validate_control_field("action_intent.tags", tag)?;
                    if tag.trim().is_empty() {
                        return Err(DomainError::ValidationFailed {
                            field: "action_intent.tags",
                            reason: "tag trạng thái không được rỗng".to_string(),
                        });
                    }
                }
                Ok(())
            }
            Self::Move { .. }
            | Self::Attack { .. }
            | Self::Retreat { .. }
            | Self::UseItem { .. }
            | Self::Rest { .. }
            | Self::Cultivate { .. }
            | Self::AttemptBreakthrough
            | Self::Inspect { .. }
            | Self::Wait { .. }
            | Self::UseAbility { .. } => Ok(()),
        }
    }
}

/// Danh sách **đúng** nhãn wire (trường `type`) của mọi biến thể [`ActionIntent`].
///
/// Một nguồn duy nhất cho mọi câu prompt nhắc tới intent. Trước bản sửa, hai câu
/// prompt tự viết tay `(move/attack/interact/practice)` trong khi enum **không** có
/// biến thể `practice`: kế hoạch của model chết ngay ở `build_plan_graph` với
/// `unknown variant 'practice'` và cả lượt bị bỏ (NHAT-KY 136). Viết tay lại danh
/// sách ở chỗ thứ hai là tái diễn đúng lỗi này, nên mọi prompt phải đọc từ đây.
///
/// Test `wire_tags_match_serde_variants` giữ const này khớp enum: mỗi nhãn phải được
/// `serde` nhận (lỗi còn lại, nếu có, chỉ được là *missing field*).
pub const ACTION_INTENT_WIRE_TAGS: [&str; 18] = [
    "move",
    "speak",
    "attack",
    "retreat",
    "use_item",
    "buy",
    "sell",
    "rest",
    "cultivate",
    "attempt_breakthrough",
    "inspect",
    "wait",
    "use_ability",
    "interact",
    "delegate",
    "research",
    "apply_effect",
    "propose_contract",
];

/// Chuỗi `a/b/c…` của mọi nhãn intent, để chèn vào prompt.
///
/// Sinh từ [`ACTION_INTENT_WIRE_TAGS`] chứ không viết tay: prompt và enum không thể
/// lệch nhau nếu chỉ có một nguồn.
pub fn action_intent_wire_tags_vi() -> String {
    ACTION_INTENT_WIRE_TAGS.join("/")
}

/// Số ký tự tối đa của phần văn bản tự do được chèn vào nhãn tiếng Việt.
const LABEL_TEXT_MAX_CHARS: usize = 60;

/// Cắt `text` còn tối đa [`LABEL_TEXT_MAX_CHARS`] ký tự, thêm `…` nếu bị cắt.
fn clip(text: &str) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(LABEL_TEXT_MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Nhãn tiếng Việt dễ đọc cho một [`ActionIntent`] — **dùng cho giao diện**, không
/// dùng cho prompt hay so khớp.
///
/// Trước bản sửa, hộp thoại duyệt kế hoạch in `format!("… — {:?}", node.intent)`, nên
/// người chơi đọc thấy nguyên văn enum Rust (`Cultivate { duration_ms: 900000 }`) —
/// lỗi F28 trong báo cáo QA vòng 7. Mọi chỗ hiển thị intent phải đi qua hàm này để
/// giao diện không bao giờ lộ chi tiết cài đặt.
///
/// Thuần: 0 I/O, 0 ngẫu nhiên, và **không** bao giờ panic — mọi trường đều thuỷ chung
/// với `String`/`u64` nên chỉ cần `format!`.
pub fn action_intent_label_vi(intent: &ActionIntent) -> String {
    match intent {
        ActionIntent::Move { to_location_id } => {
            format!("đi tới {}", to_location_id.as_str())
        }
        ActionIntent::Speak { text, .. } => format!("nói «{}»", clip(text)),
        ActionIntent::Attack { target_id } => format!("tấn công {}", target_id.as_str()),
        ActionIntent::Retreat { to_location_id } => match to_location_id {
            Some(loc) => format!("rút lui về {}", loc.as_str()),
            None => "rút lui".to_string(),
        },
        ActionIntent::UseItem { item_definition_id } => {
            format!("dùng {}", item_definition_id.as_str())
        }
        ActionIntent::Buy { offer_id, quantity } => {
            format!("mua {} (mã {})", quantity, offer_id)
        }
        ActionIntent::Sell {
            item_definition_id,
            quantity,
        } => format!("bán {} × {}", item_definition_id.as_str(), quantity),
        ActionIntent::Rest { duration_ms } => format!("nghỉ {}", duration_label_vi(*duration_ms)),
        ActionIntent::Cultivate { duration_ms } => {
            format!("tu luyện {}", duration_label_vi(*duration_ms))
        }
        ActionIntent::AttemptBreakthrough => "đột phá cảnh giới".to_string(),
        ActionIntent::Inspect { target_id } => match target_id {
            Some(id) => format!("quan sát {}", id.as_str()),
            None => "quan sát xung quanh".to_string(),
        },
        ActionIntent::Wait { duration_ms } => format!("chờ {}", duration_label_vi(*duration_ms)),
        ActionIntent::UseAbility {
            ability_id,
            target_ids,
        } => {
            let head = format!("thi triển {}", ability_id.as_str());
            if target_ids.is_empty() {
                head
            } else {
                let names: Vec<&str> = target_ids.iter().map(|id| id.as_str()).collect();
                format!("{head} lên {}", names.join(", "))
            }
        }
        ActionIntent::Interact { target_id, detail } => {
            if detail.trim().is_empty() {
                format!("tương tác với {}", target_id.as_str())
            } else {
                format!("{} {}", clip(detail), target_id.as_str())
            }
        }
        ActionIntent::Delegate {
            actor_id,
            instruction,
        } => format!("giao {} làm: «{}»", actor_id.as_str(), clip(instruction)),
        ActionIntent::Research { topic } => format!("tìm hiểu «{}»", clip(topic)),
        ActionIntent::ProposeContract {
            target_ids,
            summary,
        } => {
            let names: Vec<&str> = target_ids.iter().map(|id| id.as_str()).collect();
            format!(
                "đề nghị giao kèo với {}: «{}»",
                names.join(", "),
                clip(summary)
            )
        }
        ActionIntent::ApplyEffect {
            target_id,
            effect_def_id,
            tags,
            expires_in_ms,
        } => {
            let mut label = format!("giáng {} lên {}", clip(effect_def_id), target_id.as_str());
            if !tags.is_empty() {
                label.push_str(&format!(" (dấu: {})", tags.join(", ")));
            }
            if let Some(ms) = expires_in_ms {
                label.push_str(&format!(", kéo dài {}", duration_label_vi(*ms)));
            }
            label
        }
    }
}

/// Đổi mili-giây thành cụm thời lượng dễ đọc: `1,5 giờ`, `15 phút`, `30 giây`.
///
/// Số lẻ được làm tròn **xuống** vì đây là nhãn hiển thị; giá trị 0 hoặc dưới một giây
/// vẫn phải đọc được nên trả "tức thì".
pub fn duration_label_vi(ms: u64) -> String {
    const SEC: u64 = 1_000;
    const MIN: u64 = 60 * SEC;
    const HOUR: u64 = 60 * MIN;
    if ms == 0 {
        return "tức thì".to_string();
    }
    if ms < SEC {
        return "dưới 1 giây".to_string();
    }
    if ms < MIN {
        return format!("{} giây", ms / SEC);
    }
    if ms < HOUR {
        let mins = ms / MIN;
        let secs = (ms % MIN) / SEC;
        return if secs == 0 {
            format!("{mins} phút")
        } else {
            format!("{mins} phút {secs} giây")
        };
    }
    let hours = ms / HOUR;
    let mins = (ms % HOUR) / MIN;
    if mins == 0 {
        format!("{hours} giờ")
    } else {
        format!("{hours} giờ {mins} phút")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::errors::ErrorCode;

    /// Mỗi nhãn trong [`ACTION_INTENT_WIRE_TAGS`] phải được `serde` nhận là một biến thể
    /// **thật** — lỗi còn lại chỉ được là *missing field* (biến thể có trường bắt buộc),
    /// không bao giờ là *unknown variant*. Đây là cái chốt để prompt không gợi ý một
    /// intent không tồn tại như `practice` (NHAT-KY 136).
    #[test]
    fn wire_tags_match_serde_variants() {
        for tag in ACTION_INTENT_WIRE_TAGS {
            let probe = format!(r#"{{"type":"{tag}"}}"#);
            match serde_json::from_str::<ActionIntent>(&probe) {
                Ok(_) => {}
                Err(err) => {
                    let msg = err.to_string();
                    assert!(
                        msg.contains("missing field"),
                        "nhãn '{tag}' không phải biến thể của ActionIntent: {msg}"
                    );
                }
            }
        }
        // Mọi nhãn là duy nhất: một nhãn lặp sẽ làm prompt liệt kê trùng.
        let unique: std::collections::BTreeSet<&str> =
            ACTION_INTENT_WIRE_TAGS.iter().copied().collect();
        assert_eq!(unique.len(), ACTION_INTENT_WIRE_TAGS.len());
        // Nhãn sai mà model thật đã dùng **không** được lọt vào danh sách.
        assert!(!ACTION_INTENT_WIRE_TAGS.contains(&"practice"));
        // Chuỗi prompt sinh từ chính danh sách, không viết tay.
        let joined = action_intent_wire_tags_vi();
        assert!(joined.starts_with("move/speak/attack"));
        assert!(joined.ends_with("propose_contract"));
        assert!(!joined.contains("practice"));
    }

    #[test]
    fn action_intent_move_serde_matches_plan_05_contract_and_m1_gate() {
        let intent = ActionIntent::Move {
            to_location_id: LocationId::new("loc_outer_courtyard").unwrap(),
        };
        let json = serde_json::to_string(&intent).unwrap();
        assert_eq!(
            json,
            r#"{"type":"move","to_location_id":"loc_outer_courtyard"}"#
        );
        let roundtrip: ActionIntent = serde_json::from_str(&json).unwrap();
        assert_eq!(roundtrip, intent);
        assert!(intent.has_deterministic_resolver());

        let attack = ActionIntent::Attack {
            target_id: EntityId::new("npc_1").unwrap(),
        };
        assert!(attack.has_deterministic_resolver());

        // Nói chuyện chưa có resolver tất định: node rỗng trong kế hoạch đã duyệt.
        let speak = ActionIntent::Speak {
            channel: None,
            target_ids: vec![],
            text: "Xin chào".to_string(),
        };
        assert!(!speak.has_deterministic_resolver());
        // Lùi không có đích cũng chưa xác định được.
        let retreat = ActionIntent::Retreat {
            to_location_id: None,
        };
        assert!(!retreat.has_deterministic_resolver());
    }

    #[test]
    fn interact_intent_accepts_missing_detail_from_the_model() {
        // Bản ghi thật từ `ai_exchanges` (turn 8): model tự nhiên bỏ `detail`, và trước
        // NHAT-KY 117 lỗi này làm **cả kế hoạch** bị loại với
        // "node 'n1' có intent không hợp lệ: missing field `detail`".
        let raw = r#"{"type":"interact","target_id":"npc_1"}"#;
        let intent: ActionIntent = serde_json::from_str(raw).expect("thiếu detail vẫn hợp lệ");
        assert!(intent.has_deterministic_resolver());
        intent
            .validate()
            .expect("không cần detail để mô phỏng được");
        assert!(matches!(intent, ActionIntent::Interact { ref detail, .. } if detail.is_empty()));

        // Có `detail` thì vẫn round-trip và vẫn được kiểm soát ký tự điều khiển.
        let with_detail = ActionIntent::Interact {
            target_id: EntityId::new("npc_1").unwrap(),
            detail: "trò chuyện thân thiện".to_string(),
        };
        let json = serde_json::to_string(&with_detail).unwrap();
        let back: ActionIntent = serde_json::from_str(&json).unwrap();
        assert_eq!(back, with_detail);
        with_detail.validate().unwrap();

        let hostile = ActionIntent::Interact {
            target_id: EntityId::new("npc_1").unwrap(),
            detail: "hỏi\u{0007}".to_string(),
        };
        assert!(hostile.validate().is_err(), "ký tự điều khiển phải bị chặn");
    }

    #[test]
    fn player_intent_and_segments_validate_inputs() {
        let seg = InputSegment {
            id: "seg_1".to_string(),
            kind: SegmentKind::Inference,
            actor_id: Some(EntityId::new("player_1").unwrap()),
            target_ids: vec![],
            channel: Some("inner".to_string()),
            text: "Sư huynh hẳn đang giấu điều gì.".to_string(),
            origin: SegmentOrigin::UserTagged,
        };
        let intent = PlayerIntent {
            request_kind: RequestKind::Gameplay,
            text_original: seg.text.clone(),
            segments: vec![seg.clone()],
        };
        assert!(intent.validate().is_ok());

        let json = serde_json::to_string(&seg).unwrap();
        let parsed: InputSegment = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, seg);

        let bad_empty = PlayerIntent {
            request_kind: RequestKind::Gameplay,
            text_original: "   ".to_string(),
            segments: vec![],
        };
        assert_eq!(
            bad_empty.validate().unwrap_err().code(),
            ErrorCode::ValidationFailed
        );

        let bad_seg_ctrl = InputSegment {
            id: "seg\0bad".to_string(),
            ..seg
        };
        assert_eq!(
            bad_seg_ctrl.validate().unwrap_err().code(),
            ErrorCode::InvalidControlCharInControlField
        );
    }

    /// Mọi biến thể phải có nhãn tiếng Việt **không lộ chi tiết cài đặt** — đây là chốt
    /// cho lỗi F28: hộp thoại duyệt kế hoạch từng in `{:?}` của enum (NHAT-KY 170).
    #[test]
    fn action_intent_label_vi_never_leaks_rust_debug() {
        let intents = vec![
            ActionIntent::Move {
                to_location_id: LocationId::new("loc_a").unwrap(),
            },
            ActionIntent::Speak {
                channel: None,
                target_ids: vec![EntityId::new("npc_1").unwrap()],
                text: "Chào lão".to_string(),
            },
            ActionIntent::Attack {
                target_id: EntityId::new("npc_1").unwrap(),
            },
            ActionIntent::Retreat {
                to_location_id: Some(LocationId::new("loc_b").unwrap()),
            },
            ActionIntent::Retreat {
                to_location_id: None,
            },
            ActionIntent::UseItem {
                item_definition_id: ItemDefId::new("item_hoi_linh_dan").unwrap(),
            },
            ActionIntent::Buy {
                offer_id: "offer_1".to_string(),
                quantity: 2,
            },
            ActionIntent::Sell {
                item_definition_id: ItemDefId::new("item_hoi_linh_dan").unwrap(),
                quantity: 1,
            },
            ActionIntent::Rest {
                duration_ms: 900_000,
            },
            ActionIntent::Cultivate {
                duration_ms: 900_000,
            },
            ActionIntent::AttemptBreakthrough,
            ActionIntent::Inspect { target_id: None },
            ActionIntent::Wait { duration_ms: 5_000 },
            ActionIntent::UseAbility {
                ability_id: AbilityId::new("ability_1").unwrap(),
                target_ids: vec![EntityId::new("npc_1").unwrap()],
            },
            ActionIntent::Interact {
                target_id: EntityId::new("npc_1").unwrap(),
                detail: "hỏi đường".to_string(),
            },
            ActionIntent::Delegate {
                actor_id: EntityId::new("npc_1").unwrap(),
                instruction: "đi mua đan".to_string(),
            },
            ActionIntent::Research {
                topic: "linh khí".to_string(),
            },
            ActionIntent::ProposeContract {
                target_ids: vec![EntityId::new("npc_1").unwrap()],
                summary: "cùng săn yêu thú".to_string(),
            },
            ActionIntent::ApplyEffect {
                target_id: EntityId::new("npc_1").unwrap(),
                effect_def_id: "poisoned".to_string(),
                tags: vec!["poisoned".to_string()],
                expires_in_ms: Some(43_200_000),
            },
        ];
        // Phủ đủ 18 biến thể (Retreat có 2 dạng nên danh sách dài hơn 1): thêm biến
        // thể mới mà quên nhãn thì test này phải đỏ.
        assert_eq!(intents.len(), ACTION_INTENT_WIRE_TAGS.len() + 1);
        for intent in &intents {
            let label = action_intent_label_vi(intent);
            assert!(!label.trim().is_empty(), "nhãn rỗng cho {intent:?}");
            // Không lộ cú pháp Rust: `{`, `}`, `_ms`, tên biến thể.
            for needle in ["{", "}", "duration_ms", "target_id:", "Some("] {
                assert!(
                    !label.contains(needle),
                    "nhãn lộ chi tiết cài đặt `{needle}`: {label}"
                );
            }
            // Mã snake_case nội bộ không được xuất hiện dưới dạng tên biến thể.
            for tag in ["Move", "Speak", "Cultivate", "ApplyEffect"] {
                assert!(
                    !label.contains(tag),
                    "nhãn lộ tên biến thể `{tag}`: {label}"
                );
            }
        }
        assert_eq!(
            action_intent_label_vi(&ActionIntent::Cultivate {
                duration_ms: 900_000
            }),
            "tu luyện 15 phút"
        );
        assert_eq!(
            action_intent_label_vi(&ActionIntent::AttemptBreakthrough),
            "đột phá cảnh giới"
        );
    }

    #[test]
    fn duration_label_vi_reads_like_vietnamese() {
        assert_eq!(duration_label_vi(0), "tức thì");
        assert_eq!(duration_label_vi(500), "dưới 1 giây");
        assert_eq!(duration_label_vi(30_000), "30 giây");
        assert_eq!(duration_label_vi(900_000), "15 phút");
        assert_eq!(duration_label_vi(1_500_000), "25 phút");
        assert_eq!(duration_label_vi(3_600_000), "1 giờ");
        assert_eq!(duration_label_vi(43_200_000), "12 giờ");
        assert_eq!(duration_label_vi(5_400_000), "1 giờ 30 phút");
    }

    /// Nhãn cắt bớt văn bản dài để hộp thoại không bị tràn dòng.
    #[test]
    fn long_free_text_is_clipped_in_labels() {
        let long = "a".repeat(LABEL_TEXT_MAX_CHARS + 25);
        let label = action_intent_label_vi(&ActionIntent::Research { topic: long });
        assert!(label.contains('…'), "phải có dấu cắt: {label}");
        // "tìm hiểu «" + 60 ký tự + "…»"
        assert!(label.chars().count() <= LABEL_TEXT_MAX_CHARS + 20);
    }
}
