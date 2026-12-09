use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ai::protocol::FinalResultProposal;
use crate::domain::outcome::{
    CanonicalReceipt, ClampReason, EffectAtom, NarrativeBlockKind, ReaderVisibility,
};
pub use crate::policy::limits::OutputLimits;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ViolenceLevel {
    Mild,
    #[default]
    Standard,
    Graphic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RomancePolicy {
    #[default]
    FadeToBlack,
    FamilyFriendly,
    DiscreetTransition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentPolicy {
    pub version: u32,
    pub limits: OutputLimits,
    pub violence_level: ViolenceLevel,
    pub romance_rules: RomancePolicy,
    pub sanitize_control_characters: bool,
    pub minor_protection: bool,
    pub require_receipt_consistency: bool,
}

impl Default for ContentPolicy {
    fn default() -> Self {
        Self {
            version: 1,
            limits: OutputLimits::default(),
            violence_level: ViolenceLevel::Standard,
            romance_rules: RomancePolicy::FadeToBlack,
            sanitize_control_characters: true,
            minor_protection: true,
            require_receipt_consistency: true,
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum OutputPolicyError {
    #[error("Truyện quá dài: {chars} ký tự (tối đa {max_chars})")]
    StoryTooLong { chars: usize, max_chars: usize },

    #[error("Tóm tắt quá dài: {chars} ký tự (tối đa {max_chars})")]
    SummaryTooLong { chars: usize, max_chars: usize },

    #[error("Quá nhiều hành động gợi ý: {count} (tối đa {max_suggestions})")]
    TooManySuggestions {
        count: usize,
        max_suggestions: usize,
    },

    #[error("Quá nhiều khối narrative: {count} (tối đa {max_blocks})")]
    TooManyBlocks { count: usize, max_blocks: usize },

    #[error("Ký tự điều khiển cấm trong khối '{block_id}' ({field}): mã byte 0x{char_code:02x}")]
    ForbiddenControlChar {
        block_id: String,
        field: String,
        char_code: u8,
    },

    #[error("Khối narrative đề xuất bị rỗng")]
    EmptyBlocks,

    #[error("Vi phạm chuẩn mực nội dung: {reason}")]
    ContentViolation { reason: String },

    #[error("Nội dung văn xuôi mâu thuẫn với thẩm quyền số liệu của Rust: {reason}")]
    ContradictsCanonicalReceipt { reason: String },

    #[error("Quyền hiển thị không hợp lệ trong khối '{block_id}': {reason}")]
    InvalidVisibility { block_id: String, reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedOutput {
    pub total_story_chars: usize,
    pub block_count: usize,
    pub policy_version: u32,
}

/// Validates AI output proposals against length limits, control character safety,
/// narrative block rules, and canonical receipt consistency (GL08).
pub fn validate_output_policy(
    proposal: &FinalResultProposal,
    policy: &ContentPolicy,
    canonical_receipt: Option<&CanonicalReceipt>,
) -> Result<ValidatedOutput, OutputPolicyError> {
    if proposal.blocks.is_empty() {
        return Err(OutputPolicyError::EmptyBlocks);
    }

    if proposal.blocks.len() > policy.limits.max_blocks {
        return Err(OutputPolicyError::TooManyBlocks {
            count: proposal.blocks.len(),
            max_blocks: policy.limits.max_blocks,
        });
    }

    if proposal.suggested_actions.len() > policy.limits.max_suggestions {
        return Err(OutputPolicyError::TooManySuggestions {
            count: proposal.suggested_actions.len(),
            max_suggestions: policy.limits.max_suggestions,
        });
    }

    let summary_chars = proposal.action_result.summary.chars().count();
    if summary_chars > policy.limits.max_summary_chars {
        return Err(OutputPolicyError::SummaryTooLong {
            chars: summary_chars,
            max_chars: policy.limits.max_summary_chars,
        });
    }

    let mut total_story_chars = 0;

    for block in &proposal.blocks {
        total_story_chars += block.text.chars().count();

        // Control characters in block.id
        for ch in block.id.chars() {
            if ch == '\0' || ch < ' ' {
                return Err(OutputPolicyError::ForbiddenControlChar {
                    block_id: block.id.clone(),
                    field: "id".to_string(),
                    char_code: ch as u8,
                });
            }
        }

        // Control characters in block.channel
        if let Some(ch_str) = &block.channel {
            for ch in ch_str.chars() {
                if ch == '\0' || ch < ' ' {
                    return Err(OutputPolicyError::ForbiddenControlChar {
                        block_id: block.id.clone(),
                        field: "channel".to_string(),
                        char_code: ch as u8,
                    });
                }
            }
        }

        // Control characters in block.text: allow \n, \r, \t; forbid \0 and other < 0x20
        for ch in block.text.chars() {
            if ch == '\0' || (ch < ' ' && ch != '\n' && ch != '\r' && ch != '\t') {
                return Err(OutputPolicyError::ForbiddenControlChar {
                    block_id: block.id.clone(),
                    field: "text".to_string(),
                    char_code: ch as u8,
                });
            }
        }

        // Thought block visibility check
        if block.kind == NarrativeBlockKind::Thought
            && block.reader_visibility == ReaderVisibility::Omniscient
            && block.speaker_id.is_none()
        {
            return Err(OutputPolicyError::InvalidVisibility {
                block_id: block.id.clone(),
                reason: "Khối suy nghĩ nội tâm (Thought) không được để Omniscient mà không có chủ thể cụ thể".to_string(),
            });
        }
    }

    if total_story_chars > policy.limits.max_story_chars {
        return Err(OutputPolicyError::StoryTooLong {
            chars: total_story_chars,
            max_chars: policy.limits.max_story_chars,
        });
    }

    // Receipt consistency check (GL08 Boundary Clamp)
    if policy.require_receipt_consistency
        && let Some(receipt) = canonical_receipt
    {
        for effect in &receipt.effects {
            if let EffectAtom::StatDelta(delta) = &effect.atom
                && delta.clamp_reason.is_some()
                && delta.applied_delta != delta.requested_delta
            {
                for b in &proposal.blocks {
                    // Check for over-cap ratio (e.g. 115/100)
                    if delta.clamp_reason == Some(ClampReason::MaxCap)
                        && let Some((claimed_val, cap_val)) = contains_over_cap_ratio(&b.text)
                    {
                        return Err(OutputPolicyError::ContradictsCanonicalReceipt {
                            reason: format!(
                                "Văn bản khẳng định sai mức biến động chỉ số bị clamp: ghi nhận vượt trần ({}/{}) nhưng thực tế chỉ nhận {}",
                                claimed_val, cap_val, delta.applied_delta
                            ),
                        });
                    }

                    // Check if prose claims un-clamped delta without mentioning applied delta
                    let has_unclamped_claim =
                        b.text.contains(&format!("+{}", delta.requested_delta))
                            || (contains_number_token(&b.text, delta.requested_delta)
                                && (b.text.to_lowercase().contains(&delta.stat.to_lowercase())
                                    || b.text.contains(&format!("+{}", delta.requested_delta))));

                    let has_applied_claim = contains_number_token(&b.text, delta.applied_delta)
                        || (delta.applied_delta < 0
                            && contains_number_token(&b.text, delta.applied_delta.abs()));

                    if has_unclamped_claim && !has_applied_claim {
                        return Err(OutputPolicyError::ContradictsCanonicalReceipt {
                            reason: format!(
                                "Văn bản khẳng định sai mức biến động chỉ số bị clamp: ghi nhận {} nhưng thực tế chỉ nhận {}",
                                delta.requested_delta, delta.applied_delta
                            ),
                        });
                    }
                }
            }
        }
    }

    Ok(ValidatedOutput {
        total_story_chars,
        block_count: proposal.blocks.len(),
        policy_version: policy.version,
    })
}

fn contains_number_token(text: &str, number: i64) -> bool {
    let num_str = format!("{}", number);
    let bytes = text.as_bytes();
    let num_bytes = num_str.as_bytes();
    let len = bytes.len();
    let nlen = num_bytes.len();

    if len < nlen {
        return false;
    }

    let mut start = 0;
    while start + nlen <= len {
        if &bytes[start..start + nlen] == num_bytes {
            let valid_before = if start == 0 {
                true
            } else {
                let prev = bytes[start - 1];
                !prev.is_ascii_digit() && (number < 0 || prev != b'-')
            };

            let valid_after = if start + nlen == len {
                true
            } else {
                let next = bytes[start + nlen];
                !next.is_ascii_digit()
            };

            if valid_before && valid_after {
                return true;
            }
        }
        start += 1;
    }

    false
}

fn contains_over_cap_ratio(text: &str) -> Option<(i64, i64)> {
    for part in text.split(|c: char| c.is_whitespace() || c == '(' || c == ')' || c == ',') {
        if let Some((lhs, rhs)) = part.split_once('/')
            && let Ok(v1) = lhs.trim_start_matches('+').parse::<i64>()
            && let Ok(v2) = rhs.parse::<i64>()
            && v1 > v2
        {
            return Some((v1, v2));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::protocol::{
        ActionResultProposal, FinalResultProposal, NarrativeBlockProposal, ProposedOutcomes,
        ProposedPlan,
    };
    use crate::domain::action::{ActionResult, ActionStatus};
    use crate::domain::ids::{EntityId, PlanNodeId, RequestId, Revision};
    use crate::domain::outcome::{
        ClampReason, EffectCause, EpistemicStatus, NarrativeBlockKind, ResolvedEffect,
        ResolvedStatDelta,
    };
    use std::collections::BTreeSet;

    fn sample_proposal(text: &str) -> FinalResultProposal {
        FinalResultProposal {
            protocol_version: 2,
            request_id: RequestId::new("req_test").unwrap(),
            loop_flag: "loop_1".to_string(),
            base_revision: 1,
            action_result: ActionResultProposal {
                status: "success".to_string(),
                summary: "Tóm tắt hành động".to_string(),
            },
            blocks: vec![NarrativeBlockProposal {
                id: "b1".to_string(),
                kind: NarrativeBlockKind::Scene,
                speaker_id: None,
                channel: None,
                text: text.to_string(),
                reader_visibility: ReaderVisibility::PlayerScene,
                epistemic_status: EpistemicStatus::Fact,
                known_by_entity_ids: BTreeSet::new(),
            }],
            plan: ProposedPlan {
                nodes: vec![],
                goal: "Hành động thử nghiệm".to_string(),
            },
            proposed_outcomes: ProposedOutcomes {
                elapsed_game_ms: 1000,
                nodes: vec![],
            },
            state_updates: vec![],
            entities: vec![],
            scene_updates: serde_json::Value::Null,
            memory_updates: Default::default(),
            cited_files: vec![],
            simulation_receipt_id: None,
            suggested_actions: vec!["Tiếp tục".to_string()],
        }
    }

    #[test]
    fn test_output_policy_story_length_within_limits() {
        let proposal = sample_proposal("Hàn Lập tiến bước vào Sơn Môn.");
        let policy = ContentPolicy::default();
        let res = validate_output_policy(&proposal, &policy, None);
        assert!(res.is_ok());
    }

    #[test]
    fn test_output_policy_story_too_long_rejected() {
        let long_text = "a".repeat(crate::policy::limits::MAX_STORY_CHARS_PER_TURN + 1);
        let proposal = sample_proposal(&long_text);
        let policy = ContentPolicy::default();
        let res = validate_output_policy(&proposal, &policy, None);
        assert!(matches!(res, Err(OutputPolicyError::StoryTooLong { .. })));
    }

    #[test]
    fn test_output_policy_summary_too_long_rejected() {
        let mut proposal = sample_proposal("Bình thường");
        proposal.action_result.summary = "a".repeat(501);
        let policy = ContentPolicy::default();
        let res = validate_output_policy(&proposal, &policy, None);
        assert!(matches!(res, Err(OutputPolicyError::SummaryTooLong { .. })));
    }

    #[test]
    fn test_output_policy_too_many_suggestions_rejected() {
        let mut proposal = sample_proposal("Bình thường");
        proposal.suggested_actions = (0..11).map(|i| format!("Action {}", i)).collect();
        let policy = ContentPolicy::default();
        let res = validate_output_policy(&proposal, &policy, None);
        assert!(matches!(
            res,
            Err(OutputPolicyError::TooManySuggestions { .. })
        ));
    }

    #[test]
    fn test_output_policy_control_chars_in_blocks_rejected() {
        let proposal = sample_proposal("Có ký tự NUL \0 ở đây");
        let policy = ContentPolicy::default();
        let res = validate_output_policy(&proposal, &policy, None);
        assert!(matches!(
            res,
            Err(OutputPolicyError::ForbiddenControlChar { .. })
        ));

        let proposal2 = sample_proposal("Có ký tự chuông \x07 ở đây");
        let res2 = validate_output_policy(&proposal2, &policy, None);
        assert!(matches!(
            res2,
            Err(OutputPolicyError::ForbiddenControlChar { .. })
        ));
    }

    #[test]
    fn test_output_policy_thought_omniscient_rejected() {
        let mut proposal = sample_proposal("Suy nghĩ thầm kín");
        proposal.blocks[0].kind = NarrativeBlockKind::Thought;
        proposal.blocks[0].reader_visibility = ReaderVisibility::Omniscient;
        proposal.blocks[0].speaker_id = None;

        let policy = ContentPolicy::default();
        let res = validate_output_policy(&proposal, &policy, None);
        assert!(matches!(
            res,
            Err(OutputPolicyError::InvalidVisibility { .. })
        ));
    }

    #[test]
    fn test_output_policy_boundary_clamp_prose_verification() {
        let proposal = sample_proposal("Ngươi uống đan dược, hồi phục 25 điểm hp đạt 115/100!");
        let policy = ContentPolicy::default();

        let receipt = CanonicalReceipt {
            request_id: RequestId::new("req_test").unwrap(),
            base_revision: Revision::new(1),
            new_revision: Revision::new(2),
            elapsed_game_ms: 1000,
            action_result: ActionResult {
                status: ActionStatus::Success,
                summary: "Uống thuốc".to_string(),
            },
            effects: vec![ResolvedEffect {
                cause: EffectCause::PlanNode(PlanNodeId::new("p1").unwrap()),
                ordinal: 0,
                atom: EffectAtom::StatDelta(ResolvedStatDelta {
                    target: EntityId::new("player_1").unwrap(),
                    stat: "hp".to_string(),
                    requested_delta: 25,
                    applied_delta: 10,
                    clamp_reason: Some(ClampReason::MaxCap),
                }),
            }],
            locked_plan_hash: None,
            rules_version: "rules_m1_v1".to_string(),
        };

        let res = validate_output_policy(&proposal, &policy, Some(&receipt));
        assert!(matches!(
            res,
            Err(OutputPolicyError::ContradictsCanonicalReceipt { .. })
        ));
    }
}
