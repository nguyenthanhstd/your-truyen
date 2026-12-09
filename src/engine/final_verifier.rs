use crate::ai::protocol::{FinalResultProposal, ProposedStateUpdate};
use crate::domain::action::ActionStatus;
use crate::domain::character::StatusConditionTag;
use crate::domain::ids::ItemDefId;
use crate::domain::outcome::{
    CanonicalPatch, CanonicalReceipt, ClampReason, EffectAtom, EffectCause, ResolvedEffect,
    effects_match_multiset,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationResult {
    Accepted {
        receipt: CanonicalReceipt,
        patch: CanonicalPatch,
    },
    RejectedWithFeedback(String),
}

pub struct FinalVerifier;

impl FinalVerifier {
    pub fn verify(
        canonical_receipt: CanonicalReceipt,
        canonical_patch: CanonicalPatch,
        proposal: &FinalResultProposal,
    ) -> VerificationResult {
        // 1. Verify base revision matches
        if proposal.base_revision != canonical_receipt.base_revision.as_u64() {
            return VerificationResult::RejectedWithFeedback(format!(
                "base_revision mismatch: expected {}, got {}",
                canonical_receipt.base_revision.as_u64(),
                proposal.base_revision
            ));
        }

        // 2. Translate proposal.state_updates into ResolvedEffect list
        // Align proposals with canonical receipt effects so wire proposals (which lack server-side clamp_reason
        // and may propose either requested_delta or applied_delta) can match 1-to-1.
        let mut used_canonical = vec![false; canonical_receipt.effects.len()];
        let mut proposed_effects = Vec::with_capacity(proposal.state_updates.len());

        for (idx, update) in proposal.state_updates.iter().enumerate() {
            let mut matched_effect = None;
            for (c_idx, c_eff) in canonical_receipt.effects.iter().enumerate() {
                if used_canonical[c_idx] {
                    continue;
                }
                match (update, &c_eff.atom) {
                    (
                        ProposedStateUpdate::MoveCharacter {
                            source_plan_node_id,
                            character_id,
                            to_location_id,
                            ..
                        },
                        EffectAtom::MoveCharacter {
                            actor, to_location, ..
                        },
                    ) if c_eff.cause == EffectCause::PlanNode(source_plan_node_id.clone())
                        && actor == character_id
                        && to_location == to_location_id =>
                    {
                        used_canonical[c_idx] = true;
                        matched_effect = Some(c_eff.clone());
                        break;
                    }
                    (
                        ProposedStateUpdate::StatDelta {
                            source_plan_node_id,
                            character_id,
                            stat,
                            delta,
                        },
                        EffectAtom::StatDelta(canonical_delta),
                    ) if c_eff.cause == EffectCause::PlanNode(source_plan_node_id.clone())
                        && canonical_delta.target == *character_id
                        && canonical_delta.stat == *stat
                        && (*delta == canonical_delta.requested_delta
                            || *delta == canonical_delta.applied_delta) =>
                    {
                        used_canonical[c_idx] = true;
                        matched_effect = Some(c_eff.clone());
                        break;
                    }
                    (
                        ProposedStateUpdate::ConsumeItem {
                            source_plan_node_id,
                            owner_id,
                            item_definition_id,
                            quantity,
                        },
                        EffectAtom::ConsumeItem {
                            owner,
                            item_def,
                            qty,
                        },
                    ) if c_eff.cause == EffectCause::PlanNode(source_plan_node_id.clone())
                        && owner == owner_id
                        && item_def.as_str() == item_definition_id.as_str()
                        && qty == quantity =>
                    {
                        used_canonical[c_idx] = true;
                        matched_effect = Some(c_eff.clone());
                        break;
                    }
                    (
                        ProposedStateUpdate::GrantItem {
                            source_plan_node_id,
                            owner_id,
                            item_definition_id,
                            quantity,
                        },
                        EffectAtom::GrantItem {
                            owner,
                            item_def,
                            qty,
                        },
                    ) if c_eff.cause == EffectCause::PlanNode(source_plan_node_id.clone())
                        && owner == owner_id
                        && item_def.as_str() == item_definition_id.as_str()
                        && qty == quantity =>
                    {
                        used_canonical[c_idx] = true;
                        matched_effect = Some(c_eff.clone());
                        break;
                    }
                    (
                        ProposedStateUpdate::TransferCurrency {
                            source_plan_node_id,
                            from_id,
                            to_id,
                            currency,
                            amount,
                        },
                        EffectAtom::TransferCurrency {
                            from,
                            to,
                            currency: c_currency,
                            amount: c_amount,
                        },
                    ) if c_eff.cause == EffectCause::PlanNode(source_plan_node_id.clone())
                        && from == from_id
                        && to == to_id
                        && c_currency == currency
                        && c_amount == amount =>
                    {
                        used_canonical[c_idx] = true;
                        matched_effect = Some(c_eff.clone());
                        break;
                    }
                    (
                        ProposedStateUpdate::QuestProgress {
                            source_plan_node_id,
                            quest_id,
                            state,
                            step,
                        },
                        EffectAtom::QuestProgress {
                            quest_id: canonical_quest,
                            state: canonical_state,
                            step: canonical_step,
                        },
                    ) if c_eff.cause == EffectCause::PlanNode(source_plan_node_id.clone())
                        && canonical_quest == quest_id
                        && canonical_state.as_str() == state
                        && canonical_step == step =>
                    {
                        used_canonical[c_idx] = true;
                        matched_effect = Some(c_eff.clone());
                        break;
                    }
                    (
                        ProposedStateUpdate::RelationshipChange {
                            source_plan_node_id,
                            owner_id,
                            target_id,
                            affinity_delta,
                            trust_delta,
                        },
                        EffectAtom::RelationshipChange {
                            owner,
                            target,
                            affinity_applied,
                            trust_applied,
                            ..
                        },
                    ) if c_eff.cause == EffectCause::PlanNode(source_plan_node_id.clone())
                        && owner == owner_id
                        && target == target_id
                        && (*affinity_delta == 0 || *affinity_delta == *affinity_applied)
                        && (*trust_delta == 0 || *trust_delta == *trust_applied) =>
                    {
                        used_canonical[c_idx] = true;
                        matched_effect = Some(c_eff.clone());
                        break;
                    }
                    (
                        ProposedStateUpdate::ApplyEffect {
                            source_plan_node_id,
                            character_id,
                            effect_def_id,
                            ..
                        },
                        EffectAtom::ApplyEffect {
                            target,
                            effect_def_id: canonical_def,
                            ..
                        },
                    ) if c_eff.cause == EffectCause::PlanNode(source_plan_node_id.clone())
                        && target == character_id
                        && canonical_def == effect_def_id =>
                    {
                        used_canonical[c_idx] = true;
                        matched_effect = Some(c_eff.clone());
                        break;
                    }
                    _ => {}
                }
            }

            if let Some(eff) = matched_effect {
                proposed_effects.push(eff);
            } else {
                // If not matched, translate as unaligned effect to fail multiset comparison
                match update {
                    ProposedStateUpdate::MoveCharacter {
                        source_plan_node_id,
                        character_id,
                        to_location_id,
                        ..
                    } => {
                        proposed_effects.push(ResolvedEffect {
                            cause: EffectCause::PlanNode(source_plan_node_id.clone()),
                            ordinal: idx as u32,
                            atom: EffectAtom::MoveCharacter {
                                actor: character_id.clone(),
                                to_location: to_location_id.clone(),
                                duration_ms: canonical_receipt.elapsed_game_ms,
                            },
                        });
                    }
                    ProposedStateUpdate::StatDelta {
                        source_plan_node_id,
                        character_id,
                        stat,
                        delta,
                    } => {
                        proposed_effects.push(ResolvedEffect {
                            cause: EffectCause::PlanNode(source_plan_node_id.clone()),
                            ordinal: idx as u32,
                            atom: EffectAtom::StatDelta(
                                crate::domain::outcome::ResolvedStatDelta {
                                    target: character_id.clone(),
                                    stat: stat.clone(),
                                    requested_delta: *delta,
                                    applied_delta: *delta,
                                    clamp_reason: None,
                                },
                            ),
                        });
                    }
                    ProposedStateUpdate::ConsumeItem {
                        source_plan_node_id,
                        owner_id,
                        item_definition_id,
                        quantity,
                    } => {
                        let item_def = ItemDefId::new(item_definition_id)
                            .unwrap_or_else(|_| ItemDefId::new("item_unknown").unwrap());
                        proposed_effects.push(ResolvedEffect {
                            cause: EffectCause::PlanNode(source_plan_node_id.clone()),
                            ordinal: idx as u32,
                            atom: EffectAtom::ConsumeItem {
                                owner: owner_id.clone(),
                                item_def,
                                qty: *quantity,
                            },
                        });
                    }
                    ProposedStateUpdate::GrantItem {
                        source_plan_node_id,
                        owner_id,
                        item_definition_id,
                        quantity,
                    } => {
                        let item_def = ItemDefId::new(item_definition_id)
                            .unwrap_or_else(|_| ItemDefId::new("item_unknown").unwrap());
                        proposed_effects.push(ResolvedEffect {
                            cause: EffectCause::PlanNode(source_plan_node_id.clone()),
                            ordinal: idx as u32,
                            atom: EffectAtom::GrantItem {
                                owner: owner_id.clone(),
                                item_def,
                                qty: *quantity,
                            },
                        });
                    }
                    ProposedStateUpdate::TransferCurrency {
                        source_plan_node_id,
                        from_id,
                        to_id,
                        currency,
                        amount,
                    } => {
                        proposed_effects.push(ResolvedEffect {
                            cause: EffectCause::PlanNode(source_plan_node_id.clone()),
                            ordinal: idx as u32,
                            atom: EffectAtom::TransferCurrency {
                                from: from_id.clone(),
                                to: to_id.clone(),
                                currency: currency.clone(),
                                amount: *amount,
                            },
                        });
                    }
                    ProposedStateUpdate::QuestProgress {
                        source_plan_node_id,
                        quest_id,
                        state,
                        step,
                    } => {
                        proposed_effects.push(ResolvedEffect {
                            cause: EffectCause::PlanNode(source_plan_node_id.clone()),
                            ordinal: idx as u32,
                            atom: EffectAtom::QuestProgress {
                                quest_id: quest_id.clone(),
                                state: crate::domain::quest::QuestState::parse(state)
                                    .unwrap_or(crate::domain::quest::QuestState::NotStarted),
                                step: *step,
                            },
                        });
                    }
                    ProposedStateUpdate::RelationshipChange {
                        source_plan_node_id,
                        owner_id,
                        target_id,
                        affinity_delta,
                        trust_delta,
                    } => {
                        proposed_effects.push(ResolvedEffect {
                            cause: EffectCause::PlanNode(source_plan_node_id.clone()),
                            ordinal: idx as u32,
                            atom: EffectAtom::RelationshipChange {
                                owner: owner_id.clone(),
                                target: target_id.clone(),
                                affinity_applied: *affinity_delta,
                                trust_applied: *trust_delta,
                                category:
                                    crate::domain::relationship::RelationshipCategory::Acquaintance,
                            },
                        });
                    }
                    // Đề xuất một hiệu ứng mà canonical không có: dựng atom từ đề xuất để
                    // multiset lệch và lượt bị từ chối như mọi sai lệch khác.
                    ProposedStateUpdate::ApplyEffect {
                        source_plan_node_id,
                        character_id,
                        effect_def_id,
                        tags,
                        expires_at_ms,
                    } => {
                        proposed_effects.push(ResolvedEffect {
                            cause: EffectCause::PlanNode(source_plan_node_id.clone()),
                            ordinal: idx as u32,
                            atom: EffectAtom::ApplyEffect {
                                target: character_id.clone(),
                                effect_def_id: effect_def_id.clone(),
                                tags: tags
                                    .iter()
                                    .filter_map(|t| StatusConditionTag::parse(t))
                                    .collect(),
                                expires_at_ms: expires_at_ms.unwrap_or(0),
                            },
                        });
                    }
                    // Đề xuất temp ref đã được kiểm riêng ở bước actor_create phía dưới
                    // (không bao giờ tới đây vì không so khớp atom nào).
                    ProposedStateUpdate::ActorCreate { .. } => {}
                }
            }
        }

        // 3. Multiset 1-to-1 comparison of resolved effects.
        // Chỉ hiệu lực **người chơi thấy được** mới buộc model đề xuất. Chuyển tiền từ
        // quỹ hệ thống là hạch toán nội bộ của writer (writer tự áp từ receipt), không phải
        // đề xuất — yêu cầu model lặp lại chỉ đẩy giao dịch vào sổ sách hư cấu.
        // `actor_create` (T24): model chỉ được đề xuất NPC bằng **temp ref** (`$...`); ID thật
        // do Rust cấp. Đề xuất có temp ref ứng với NPC vừa sinh thì bị bỏ khỏi đối chiếu
        // (writer tự ghi từ receipt); đề xuất đặt ID thật/khác temp ref là sai thẩm quyền.
        let canonical_temp_refs: std::collections::BTreeSet<&str> = canonical_receipt
            .effects
            .iter()
            .filter_map(|eff| match &eff.atom {
                EffectAtom::ActorCreate { actor } => Some(actor.temp_ref.as_str()),
                _ => None,
            })
            .collect();
        for update in &proposal.state_updates {
            let ProposedStateUpdate::ActorCreate {
                character_id,
                temp_ref,
                ..
            } = update
            else {
                continue;
            };
            if !character_id.as_str().starts_with('$')
                || !canonical_temp_refs.contains(temp_ref.as_str())
            {
                return VerificationResult::RejectedWithFeedback(format!(
                    "NPC mới phải được đề xuất bằng temp ref Rust đã cấp từ quy tắc (nhận character_id='{}', temp_ref='{}')",
                    character_id.as_str(),
                    temp_ref
                ));
            }
        }
        // Normalize ordinals to 0 so ordering in proposal does not cause mismatch.
        let mut norm_canonical: Vec<ResolvedEffect> = canonical_receipt
            .effects
            .iter()
            .filter(|eff| !crate::domain::outcome::is_writer_internal(&eff.atom))
            .cloned()
            .collect();
        for eff in &mut norm_canonical {
            eff.ordinal = 0;
        }
        let mut norm_proposed: Vec<ResolvedEffect> = proposed_effects
            .iter()
            .filter(|eff| !matches!(eff.atom, EffectAtom::ActorCreate { .. }))
            .cloned()
            .collect();
        // Phần canonical cũng phải tương ứng: NPC đã được kiểm riêng ở trên.
        norm_canonical.retain(|eff| !matches!(eff.atom, EffectAtom::ActorCreate { .. }));
        for eff in &mut norm_proposed {
            eff.ordinal = 0;
        }

        if !effects_match_multiset(&norm_canonical, &norm_proposed) {
            return VerificationResult::RejectedWithFeedback(format!(
                "Hiệu lực đề xuất (ResolvedEffect) không khớp 1-1 với thẩm quyền quy tắc của Rust.\nĐề xuất: {:?}\nChuẩn tắc: {:?}",
                proposed_effects, canonical_receipt.effects
            ));
        }

        // 4. Verify prose numeric clamps
        for effect in &canonical_receipt.effects {
            if let EffectAtom::StatDelta(delta) = &effect.atom
                && delta.clamp_reason.is_some()
                && delta.applied_delta != delta.requested_delta
            {
                for b in &proposal.blocks {
                    // Check for over-cap ratio (e.g. 115/100)
                    if delta.clamp_reason == Some(ClampReason::MaxCap)
                        && let Some((claimed_val, cap_val)) = contains_over_cap_ratio(&b.text)
                    {
                        return VerificationResult::RejectedWithFeedback(format!(
                            "Văn bản khẳng định sai mức biến động chỉ số bị clamp: ghi nhận vượt trần ({}/{}) nhưng thực tế chỉ nhận {}",
                            claimed_val, cap_val, delta.applied_delta
                        ));
                    }

                    if delta.clamp_reason == Some(ClampReason::MinZeroFloor)
                        && b.text
                            .contains(&format!("{}/", delta.requested_delta - delta.applied_delta))
                    {
                        return VerificationResult::RejectedWithFeedback(format!(
                            "Văn bản khẳng định sai mức biến động chỉ số bị clamp dưới sàn 0: thực tế chỉ nhận {}",
                            delta.applied_delta
                        ));
                    }

                    // Check if prose wrongly claims the un-clamped delta without mentioning applied delta
                    let has_unclamped_claim =
                        b.text.contains(&format!("+{}", delta.requested_delta))
                            || (contains_number_token(&b.text, delta.requested_delta)
                                && (b.text.to_lowercase().contains(&delta.stat.to_lowercase())
                                    || b.text.contains(&format!("+{}", delta.requested_delta))));

                    let has_applied_claim = contains_number_token(&b.text, delta.applied_delta)
                        || (delta.applied_delta < 0
                            && contains_number_token(&b.text, delta.applied_delta.abs()));

                    if has_unclamped_claim && !has_applied_claim {
                        return VerificationResult::RejectedWithFeedback(format!(
                            "Văn bản khẳng định sai mức biến động chỉ số bị clamp: ghi nhận {} nhưng thực tế chỉ nhận {}",
                            delta.requested_delta, delta.applied_delta
                        ));
                    }
                }
            }
        }

        // 5. Kiểm tra từng block ngữ nghĩa: id không trùng, nội dung hợp lệ, visibility
        //    nhất quán với epistemic (block `restricted` phải có danh sách người biết).
        let mut seen_block_ids = std::collections::BTreeSet::new();
        for b in &proposal.blocks {
            let block = crate::domain::outcome::NarrativeBlock {
                id: b.id.clone(),
                kind: b.kind,
                speaker_id: b.speaker_id.clone(),
                channel: b.channel.clone(),
                text: b.text.clone(),
                reader_visibility: b.reader_visibility,
                epistemic_status: b.epistemic_status,
                known_by_entity_ids: b.known_by_entity_ids.clone(),
            };
            if let Err(e) = block.validate() {
                return VerificationResult::RejectedWithFeedback(format!(
                    "Block '{}' không hợp lệ: {}",
                    b.id, e
                ));
            }
            if !seen_block_ids.insert(b.id.clone()) {
                return VerificationResult::RejectedWithFeedback(format!(
                    "ID block '{}' bị trùng trong cùng lượt",
                    b.id
                ));
            }
            if b.reader_visibility == crate::domain::outcome::ReaderVisibility::Restricted
                && b.known_by_entity_ids.is_empty()
            {
                return VerificationResult::RejectedWithFeedback(format!(
                    "Block '{}' có visibility `restricted` nhưng không liệt kê người được biết (known_by_entity_ids)",
                    b.id
                ));
            }
        }

        // 6. Plan: mọi `source_plan_node_id` phải tồn tại trong plan, và outcome node
        //    không được tham chiếu node không có.
        let plan_ids: std::collections::BTreeSet<_> =
            proposal.plan.nodes.iter().map(|n| n.id.clone()).collect();
        for update in &proposal.state_updates {
            let node = match update {
                ProposedStateUpdate::MoveCharacter {
                    source_plan_node_id,
                    ..
                }
                | ProposedStateUpdate::StatDelta {
                    source_plan_node_id,
                    ..
                }
                | ProposedStateUpdate::ConsumeItem {
                    source_plan_node_id,
                    ..
                }
                | ProposedStateUpdate::GrantItem {
                    source_plan_node_id,
                    ..
                }
                | ProposedStateUpdate::TransferCurrency {
                    source_plan_node_id,
                    ..
                }
                | ProposedStateUpdate::RelationshipChange {
                    source_plan_node_id,
                    ..
                }
                | ProposedStateUpdate::QuestProgress {
                    source_plan_node_id,
                    ..
                }
                | ProposedStateUpdate::ActorCreate {
                    source_plan_node_id,
                    ..
                }
                | ProposedStateUpdate::ApplyEffect {
                    source_plan_node_id,
                    ..
                } => source_plan_node_id,
            };
            if !plan_ids.contains(node) {
                return VerificationResult::RejectedWithFeedback(format!(
                    "state_update tham chiếu plan node '{}' không có trong plan",
                    node
                ));
            }
        }

        // 7. Thời gian trôi phải khớp thẩm quyền Rust.
        //
        // Lượt có thẩm quyền **rỗng và 0 ms** (0 hiệu lực, biên nhận do Rust dựng): model
        // không có cách nào suy ra số 0 đó — nó từng được cho xem mẫu ghi cứng 60000 nên
        // đề xuất 600000 → 300000 → 60000 và bị từ chối cả 6 vòng, chết lượt (NHAT-KY 147).
        // Với đúng loại lượt này, thời gian game **không đổi** dù model ghi gì, nên chốt
        // về 0 thay vì từ chối: biên nhận vẫn là bản Rust dựng, `world_state_revisions`
        // cộng 0 ms nên không có chỗ nào lệch.
        //
        // Lượt **không có hiệu lực cơ học nào** thì model không có cách nào suy ra thời
        // gian trôi: lượt kể chuyện được Rust tự cộng 15 phút, còn resolver tất định
        // dựng 0 ms — cả hai đều không hiện ra trong bất kỳ khoá nào model nhìn thấy.
        // Con số model ghi vì thế **không kiểm được**, nên bỏ qua thay vì từ chối; biên
        // nhận vẫn là bản Rust dựng và `world_state_revisions` cộng đúng số của Rust.
        //
        // Lượt có hiệu lực thật thì vẫn từ chối như cũ — đó là chỗ thời gian game thật
        // sự trôi và phải khớp tuyệt đối. Riêng `Failed` bị loại khỏi ngoại lệ: lượt
        // thất bại/mô phỏng hỏng không bao giờ được nuốt thời gian model đề xuất.
        let model_cannot_derive_elapsed = canonical_receipt.effects.is_empty()
            && canonical_receipt.action_result.status != ActionStatus::Failed;
        if !model_cannot_derive_elapsed
            && proposal.proposed_outcomes.elapsed_game_ms != canonical_receipt.elapsed_game_ms
        {
            return VerificationResult::RejectedWithFeedback(format!(
                "elapsed_game_ms lệch: đề xuất {}, thẩm quyền {}",
                proposal.proposed_outcomes.elapsed_game_ms, canonical_receipt.elapsed_game_ms
            ));
        }

        VerificationResult::Accepted {
            receipt: canonical_receipt,
            patch: canonical_patch,
        }
    }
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
                    && !(next == b':'
                        && start + nlen + 1 < len
                        && bytes[start + nlen + 1].is_ascii_digit())
            };

            if valid_before && valid_after {
                return true;
            }
        }
        start += 1;
    }
    false
}

fn contains_over_cap_ratio(text: &str) -> Option<(u64, u64)> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if bytes[i] == b'/' {
            let token_start = text[..i]
                .rfind(|c: char| c.is_whitespace())
                .map(|idx| idx + 1)
                .unwrap_or(0);
            let token_end = text[i + 1..]
                .find(|c: char| c.is_whitespace())
                .map(|idx| i + 1 + idx)
                .unwrap_or(len);
            let token = &text[token_start..token_end];
            let is_date = token.chars().filter(|&c| c == '/').count() > 1;

            if !is_date {
                let mut before_end = i;
                while before_end > 0 && bytes[before_end - 1].is_ascii_whitespace() {
                    before_end -= 1;
                }
                let mut before_start = before_end;
                while before_start > 0 && bytes[before_start - 1].is_ascii_digit() {
                    before_start -= 1;
                }

                let mut after_start = i + 1;
                while after_start < len && bytes[after_start].is_ascii_whitespace() {
                    after_start += 1;
                }
                let mut after_end = after_start;
                while after_end < len && bytes[after_end].is_ascii_digit() {
                    after_end += 1;
                }

                if before_start < before_end
                    && after_start < after_end
                    && let (Ok(num1), Ok(num2)) = (
                        text[before_start..before_end].parse::<u64>(),
                        text[after_start..after_end].parse::<u64>(),
                    )
                    && num1 > num2
                {
                    return Some((num1, num2));
                }
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::ai::protocol::{
        ActionResultProposal, NarrativeBlockProposal, ProposedOutcomes, ProposedPlan,
        ProposedPlanNode,
    };
    use crate::domain::action::{ActionResult, ActionStatus};
    use crate::domain::ids::{EntityId, LocationId, PlanNodeId, RequestId, Revision};
    use crate::domain::outcome::{
        EpistemicStatus, NarrativeBlockKind, ReaderVisibility, ResolvedStatDelta,
    };

    fn make_test_receipt_and_patch_with_stat_delta(
        req_id: RequestId,
        stat_delta: ResolvedStatDelta,
    ) -> (CanonicalReceipt, CanonicalPatch) {
        let node_id = PlanNodeId::new("n1").unwrap();
        let effect = ResolvedEffect {
            cause: EffectCause::PlanNode(node_id),
            ordinal: 0,
            atom: EffectAtom::StatDelta(stat_delta),
        };
        let receipt = CanonicalReceipt {
            request_id: req_id,
            base_revision: Revision::new(1),
            new_revision: Revision::new(2),
            elapsed_game_ms: 3000,
            action_result: ActionResult {
                status: ActionStatus::Success,
                summary: "Stat delta".to_string(),
            },
            effects: vec![effect.clone()],
            locked_plan_hash: None,
            rules_version: "rules_m1_v1".to_string(),
        };
        let patch = CanonicalPatch {
            effects: vec![effect],
            elapsed_game_ms: 3000,
            system_blocks: vec![],
        };
        (receipt, patch)
    }

    fn make_test_proposal_with_stat_delta_and_blocks(
        req_id: RequestId,
        delta: i64,
        block_texts: Vec<&str>,
    ) -> FinalResultProposal {
        let node_id = PlanNodeId::new("n1").unwrap();
        let actor = EntityId::new("player_1").unwrap();
        let blocks = block_texts
            .into_iter()
            .enumerate()
            .map(|(i, text)| NarrativeBlockProposal {
                id: format!("b{}", i + 1),
                kind: NarrativeBlockKind::Action,
                speaker_id: None,
                channel: None,
                reader_visibility: ReaderVisibility::PlayerScene,
                epistemic_status: EpistemicStatus::Fact,
                known_by_entity_ids: BTreeSet::new(),
                text: text.to_string(),
            })
            .collect();

        FinalResultProposal {
            protocol_version: 2,
            request_id: req_id,
            loop_flag: "loop_1".to_string(),
            base_revision: 1,
            blocks,
            action_result: ActionResultProposal {
                status: "success".to_string(),
                summary: "Sử dụng đan dược".to_string(),
            },
            plan: ProposedPlan {
                nodes: vec![ProposedPlanNode {
                    id: node_id.clone(),
                    actor_id: EntityId::new("player_1").unwrap(),
                    intent: serde_json::json!({"type": "wait"}),
                    depends_on: vec![],
                }],
                goal: String::new(),
            },
            proposed_outcomes: ProposedOutcomes {
                elapsed_game_ms: 3000,
                nodes: vec![],
            },
            state_updates: vec![ProposedStateUpdate::StatDelta {
                source_plan_node_id: node_id,
                character_id: actor,
                stat: "hp".to_string(),
                delta,
            }],
            entities: vec![],
            scene_updates: serde_json::Value::Null,
            memory_updates: Default::default(),
            cited_files: vec![],
            simulation_receipt_id: None,
            suggested_actions: vec![],
        }
    }

    #[test]
    fn test_verifier_accepts_matching_move() {
        let req_id = RequestId::new("req_1").unwrap();
        let actor = EntityId::new("player_1").unwrap();
        let to_loc = LocationId::new("loc_outer_courtyard").unwrap();
        let node_id = PlanNodeId::new("n1").unwrap();

        let effect = ResolvedEffect {
            cause: EffectCause::PlanNode(node_id.clone()),
            ordinal: 0,
            atom: EffectAtom::MoveCharacter {
                actor: actor.clone(),
                to_location: to_loc.clone(),
                duration_ms: 3000,
            },
        };

        let receipt = CanonicalReceipt {
            request_id: req_id.clone(),
            base_revision: Revision::new(1),
            new_revision: Revision::new(2),
            elapsed_game_ms: 3000,
            action_result: ActionResult {
                status: ActionStatus::Success,
                summary: "Move".to_string(),
            },
            effects: vec![effect.clone()],
            locked_plan_hash: None,
            rules_version: "rules_m1_v1".to_string(),
        };

        let patch = CanonicalPatch {
            effects: vec![effect],
            elapsed_game_ms: 3000,
            system_blocks: vec![],
        };

        let proposal = FinalResultProposal {
            protocol_version: 2,
            request_id: req_id,
            loop_flag: "loop_1".to_string(),
            base_revision: 1,
            blocks: vec![],
            action_result: ActionResultProposal {
                status: "success".to_string(),
                summary: "Di chuyển".to_string(),
            },
            plan: ProposedPlan {
                nodes: vec![ProposedPlanNode {
                    id: node_id.clone(),
                    actor_id: EntityId::new("player_1").unwrap(),
                    intent: serde_json::json!({"type": "wait"}),
                    depends_on: vec![],
                }],
                goal: String::new(),
            },
            proposed_outcomes: ProposedOutcomes {
                elapsed_game_ms: 3000,
                nodes: vec![],
            },
            state_updates: vec![ProposedStateUpdate::MoveCharacter {
                source_plan_node_id: node_id,
                character_id: actor,
                from_location_id: Some(LocationId::new("loc_sect_gate").unwrap()),
                to_location_id: to_loc,
            }],
            entities: vec![],
            scene_updates: serde_json::Value::Null,
            memory_updates: Default::default(),
            cited_files: vec![],
            simulation_receipt_id: None,
            suggested_actions: vec![],
        };

        let res = FinalVerifier::verify(receipt, patch, &proposal);
        assert!(matches!(res, VerificationResult::Accepted { .. }));
    }

    /// Lượt kể chuyện thuần (không thao tác tất định) có thẩm quyền 0 ms, còn model chỉ
    /// có mẫu JSON trong prompt để đoán số — mẫu cũ ghi 60000 nên mọi lượt đều bị từ
    /// chối tới chết (NHAT-KY 147). Với đúng loại lượt này, thời gian game không đổi nên
    /// phải chốt về 0 thay vì đốt cả lượt.
    #[test]
    fn test_verifier_accepts_informational_turn_with_any_proposed_elapsed() {
        let req_id = RequestId::new("req_info").unwrap();
        let receipt = CanonicalReceipt {
            request_id: req_id.clone(),
            base_revision: Revision::new(1),
            new_revision: Revision::new(2),
            elapsed_game_ms: 0,
            action_result: ActionResult {
                status: ActionStatus::Informational,
                summary: "Chỉ quan sát".to_string(),
            },
            effects: vec![],
            locked_plan_hash: None,
            rules_version: "rules_m1_v1".to_string(),
        };
        let patch = CanonicalPatch {
            effects: vec![],
            elapsed_game_ms: 0,
            system_blocks: vec![],
        };
        let proposal = FinalResultProposal {
            protocol_version: 2,
            request_id: req_id,
            loop_flag: "loop_1".to_string(),
            base_revision: 1,
            blocks: vec![],
            action_result: ActionResultProposal {
                status: "success".to_string(),
                summary: "Nhìn quanh".to_string(),
            },
            plan: ProposedPlan {
                nodes: vec![],
                goal: String::new(),
            },
            proposed_outcomes: ProposedOutcomes {
                // Model đoán mò đúng như lượt thật đã đo được.
                elapsed_game_ms: 600_000,
                nodes: vec![],
            },
            state_updates: vec![],
            entities: vec![],
            scene_updates: serde_json::Value::Null,
            memory_updates: Default::default(),
            cited_files: vec![],
            simulation_receipt_id: None,
            suggested_actions: vec![],
        };

        let res = FinalVerifier::verify(receipt, patch, &proposal);
        match res {
            VerificationResult::Accepted { receipt, patch } => {
                // Commit phải dùng con số của Rust, không phải con số model đoán.
                assert_eq!(receipt.elapsed_game_ms, 0);
                assert_eq!(patch.elapsed_game_ms, 0);
            }
            other => panic!("lượt kể chuyện thuần phải được chấp nhận: {other:?}"),
        }
    }

    /// Ngoại lệ 0-hiệu-lực/0-ms **không** còn gắn với `Informational`: lượt do resolver
    /// tất định dựng với 0 hiệu lực và 0 ms cũng phải chấp nhận thời gian model đề xuất
    /// (thẩm quyền narrative chỉ kể chuyện, không trôi đồng hồ). Trước bản sửa, đúng
    /// cảnh này bị `RejectedWithFeedback` vì biên nhận mang `Success`.
    #[test]
    fn test_verifier_accepts_resolved_turn_with_zero_effects_and_any_elapsed() {
        let req_id = RequestId::new("req_res_zero").unwrap();
        let receipt = CanonicalReceipt {
            request_id: req_id.clone(),
            base_revision: Revision::new(1),
            new_revision: Revision::new(2),
            elapsed_game_ms: 0,
            action_result: ActionResult {
                // `ActionStatus` không có biến thể `Resolved`; resolver tất định dựng
                // biên nhận với `Success` khi mô phỏng thành công.
                status: ActionStatus::Success,
                summary: "Kể chuyện".to_string(),
            },
            effects: vec![],
            locked_plan_hash: None,
            rules_version: "rules_m1_v1".to_string(),
        };
        let patch = CanonicalPatch {
            effects: vec![],
            elapsed_game_ms: 0,
            system_blocks: vec![],
        };
        let proposal = FinalResultProposal {
            protocol_version: 2,
            request_id: req_id,
            loop_flag: "loop_1".to_string(),
            base_revision: 1,
            blocks: vec![],
            action_result: ActionResultProposal {
                status: "success".to_string(),
                summary: "Kể chuyện".to_string(),
            },
            plan: ProposedPlan {
                nodes: vec![],
                goal: String::new(),
            },
            proposed_outcomes: ProposedOutcomes {
                // 45 giây trong game (3 phần tư phút) — model đoán mò.
                elapsed_game_ms: 45_000,
                nodes: vec![],
            },
            state_updates: vec![],
            entities: vec![],
            scene_updates: serde_json::Value::Null,
            memory_updates: Default::default(),
            cited_files: vec![],
            simulation_receipt_id: None,
            suggested_actions: vec![],
        };

        let res = FinalVerifier::verify(receipt, patch, &proposal);
        match res {
            VerificationResult::Accepted { receipt, patch } => {
                assert_eq!(receipt.elapsed_game_ms, 0);
                assert_eq!(patch.elapsed_game_ms, 0);
            }
            other => panic!("lượt 0 hiệu lực/0 ms phải được chấp nhận: {other:?}"),
        }
    }

    /// Lượt `Failed` không được hưởng ngoại lệ: thất bại/mô phỏng hỏng mà model khai
    /// thời gian trôi thì phải từ chối, không được âm thầm nuốt con số đó.
    #[test]
    fn test_verifier_rejects_failed_turn_with_zero_effects_and_proposed_elapsed() {
        let req_id = RequestId::new("req_failed_zero").unwrap();
        let receipt = CanonicalReceipt {
            request_id: req_id.clone(),
            base_revision: Revision::new(1),
            new_revision: Revision::new(2),
            elapsed_game_ms: 0,
            action_result: ActionResult {
                status: ActionStatus::Failed,
                summary: "Mô phỏng hỏng".to_string(),
            },
            effects: vec![],
            locked_plan_hash: None,
            rules_version: "rules_m1_v1".to_string(),
        };
        let patch = CanonicalPatch {
            effects: vec![],
            elapsed_game_ms: 0,
            system_blocks: vec![],
        };
        let proposal = FinalResultProposal {
            protocol_version: 2,
            request_id: req_id,
            loop_flag: "loop_1".to_string(),
            base_revision: 1,
            blocks: vec![],
            action_result: ActionResultProposal {
                status: "failed".to_string(),
                summary: "Mô phỏng hỏng".to_string(),
            },
            plan: ProposedPlan {
                nodes: vec![],
                goal: String::new(),
            },
            proposed_outcomes: ProposedOutcomes {
                elapsed_game_ms: 45_000,
                nodes: vec![],
            },
            state_updates: vec![],
            entities: vec![],
            scene_updates: serde_json::Value::Null,
            memory_updates: Default::default(),
            cited_files: vec![],
            simulation_receipt_id: None,
            suggested_actions: vec![],
        };

        let res = FinalVerifier::verify(receipt, patch, &proposal);
        assert!(
            matches!(res, VerificationResult::RejectedWithFeedback(_)),
            "lượt Failed có thời gian đề xuất phải bị từ chối: {res:?}"
        );
    }

    /// Ngoại lệ trên **chỉ** dành cho lượt 0 hiệu lực: hễ Rust thật sự mô phỏng ra hiệu
    /// lực và thời gian thì con số phải khớp tuyệt đối, nếu không thời gian game trôi
    /// theo lời model kể.
    #[test]
    fn test_verifier_still_rejects_elapsed_mismatch_on_resolved_turn() {
        let req_id = RequestId::new("req_res").unwrap();
        let actor = EntityId::new("player_1").unwrap();
        let to_loc = LocationId::new("loc_outer_courtyard").unwrap();
        let node_id = PlanNodeId::new("n1").unwrap();
        let effect = ResolvedEffect {
            cause: EffectCause::PlanNode(node_id.clone()),
            ordinal: 0,
            atom: EffectAtom::MoveCharacter {
                actor: actor.clone(),
                to_location: to_loc.clone(),
                duration_ms: 3000,
            },
        };
        let receipt = CanonicalReceipt {
            request_id: req_id.clone(),
            base_revision: Revision::new(1),
            new_revision: Revision::new(2),
            elapsed_game_ms: 3000,
            action_result: ActionResult {
                status: ActionStatus::Success,
                summary: "Di chuyển".to_string(),
            },
            effects: vec![effect.clone()],
            locked_plan_hash: None,
            rules_version: "rules_m1_v1".to_string(),
        };
        let patch = CanonicalPatch {
            effects: vec![effect],
            elapsed_game_ms: 3000,
            system_blocks: vec![],
        };
        let proposal = FinalResultProposal {
            protocol_version: 2,
            request_id: req_id,
            loop_flag: "loop_1".to_string(),
            base_revision: 1,
            blocks: vec![],
            action_result: ActionResultProposal {
                status: "success".to_string(),
                summary: "Di chuyển".to_string(),
            },
            plan: ProposedPlan {
                nodes: vec![ProposedPlanNode {
                    id: node_id.clone(),
                    actor_id: EntityId::new("player_1").unwrap(),
                    intent: serde_json::json!({"type": "move"}),
                    depends_on: vec![],
                }],
                goal: String::new(),
            },
            proposed_outcomes: ProposedOutcomes {
                elapsed_game_ms: 60_000,
                nodes: vec![],
            },
            state_updates: vec![ProposedStateUpdate::MoveCharacter {
                source_plan_node_id: node_id,
                character_id: actor,
                from_location_id: Some(LocationId::new("loc_sect_gate").unwrap()),
                to_location_id: to_loc,
            }],
            entities: vec![],
            scene_updates: serde_json::Value::Null,
            memory_updates: Default::default(),
            cited_files: vec![],
            simulation_receipt_id: None,
            suggested_actions: vec![],
        };

        let res = FinalVerifier::verify(receipt, patch, &proposal);
        match res {
            VerificationResult::RejectedWithFeedback(msg) => assert!(
                msg.contains("elapsed_game_ms lệch"),
                "phản hồi phải nêu đúng lỗi lệch thời gian: {msg}"
            ),
            other => panic!("lượt có hiệu lực thật vẫn phải khớp thời gian: {other:?}"),
        }
    }

    #[test]
    fn test_verifier_rejects_extra_unauthorized_effects() {
        let req_id = RequestId::new("req_1").unwrap();
        let actor = EntityId::new("player_1").unwrap();
        let to_loc = LocationId::new("loc_outer_courtyard").unwrap();
        let node_id = PlanNodeId::new("n1").unwrap();

        let effect = ResolvedEffect {
            cause: EffectCause::PlanNode(node_id.clone()),
            ordinal: 0,
            atom: EffectAtom::MoveCharacter {
                actor: actor.clone(),
                to_location: to_loc.clone(),
                duration_ms: 3000,
            },
        };

        let receipt = CanonicalReceipt {
            request_id: req_id.clone(),
            base_revision: Revision::new(1),
            new_revision: Revision::new(2),
            elapsed_game_ms: 3000,
            action_result: ActionResult {
                status: ActionStatus::Success,
                summary: "Move".to_string(),
            },
            effects: vec![effect.clone()],
            locked_plan_hash: None,
            rules_version: "rules_m1_v1".to_string(),
        };

        let patch = CanonicalPatch {
            effects: vec![effect],
            elapsed_game_ms: 3000,
            system_blocks: vec![],
        };

        // Proposal adds extra unauthorized stat delta
        let proposal = FinalResultProposal {
            protocol_version: 2,
            request_id: req_id,
            loop_flag: "loop_1".to_string(),
            base_revision: 1,
            blocks: vec![],
            action_result: ActionResultProposal {
                status: "success".to_string(),
                summary: "Di chuyển".to_string(),
            },
            plan: ProposedPlan {
                nodes: vec![ProposedPlanNode {
                    id: node_id.clone(),
                    actor_id: EntityId::new("player_1").unwrap(),
                    intent: serde_json::json!({"type": "wait"}),
                    depends_on: vec![],
                }],
                goal: String::new(),
            },
            proposed_outcomes: ProposedOutcomes {
                elapsed_game_ms: 3000,
                nodes: vec![],
            },
            state_updates: vec![
                ProposedStateUpdate::MoveCharacter {
                    source_plan_node_id: node_id.clone(),
                    character_id: actor.clone(),
                    from_location_id: Some(LocationId::new("loc_sect_gate").unwrap()),
                    to_location_id: to_loc,
                },
                ProposedStateUpdate::StatDelta {
                    source_plan_node_id: node_id,
                    character_id: actor,
                    stat: "hp".to_string(),
                    delta: 100,
                },
            ],
            entities: vec![],
            scene_updates: serde_json::Value::Null,
            memory_updates: Default::default(),
            cited_files: vec![],
            simulation_receipt_id: None,
            suggested_actions: vec![],
        };

        let res = FinalVerifier::verify(receipt, patch, &proposal);
        assert!(matches!(res, VerificationResult::RejectedWithFeedback(_)));
    }

    #[test]
    fn test_verifier_rejects_narrative_over_cap_claim() {
        let req_id = RequestId::new("req_clamp_1").unwrap();
        let actor = EntityId::new("player_1").unwrap();
        let stat_delta = ResolvedStatDelta {
            target: actor,
            stat: "hp".to_string(),
            requested_delta: 25,
            applied_delta: 10,
            clamp_reason: Some(ClampReason::MaxCap),
        };
        let (receipt, patch) =
            make_test_receipt_and_patch_with_stat_delta(req_id.clone(), stat_delta);
        let proposal = make_test_proposal_with_stat_delta_and_blocks(
            req_id,
            10,
            vec!["Lâm Phong uống Linh Đan, sinh lực tràn trề đạt 115/100 HP."],
        );

        let res = FinalVerifier::verify(receipt, patch, &proposal);
        assert!(
            matches!(res, VerificationResult::RejectedWithFeedback(msg) if msg.contains("clamp") || msg.contains("115/100"))
        );
    }

    #[test]
    fn test_verifier_rejects_narrative_unclamped_delta_without_applied() {
        let req_id = RequestId::new("req_clamp_2").unwrap();
        let actor = EntityId::new("player_1").unwrap();
        let stat_delta = ResolvedStatDelta {
            target: actor,
            stat: "hp".to_string(),
            requested_delta: 25,
            applied_delta: 10,
            clamp_reason: Some(ClampReason::MaxCap),
        };
        let (receipt, patch) =
            make_test_receipt_and_patch_with_stat_delta(req_id.clone(), stat_delta);
        let proposal = make_test_proposal_with_stat_delta_and_blocks(
            req_id,
            25,
            vec!["Lâm Phong uống Linh Đan, sinh lực tăng +25 HP."],
        );

        let res = FinalVerifier::verify(receipt, patch, &proposal);
        assert!(matches!(res, VerificationResult::RejectedWithFeedback(_)));
    }

    #[test]
    fn test_verifier_rejects_substring_collision_10_in_100() {
        let req_id = RequestId::new("req_clamp_3").unwrap();
        let actor = EntityId::new("player_1").unwrap();
        let stat_delta = ResolvedStatDelta {
            target: actor,
            stat: "hp".to_string(),
            requested_delta: 25,
            applied_delta: 10,
            clamp_reason: Some(ClampReason::MaxCap),
        };
        let (receipt, patch) =
            make_test_receipt_and_patch_with_stat_delta(req_id.clone(), stat_delta);
        let proposal = make_test_proposal_with_stat_delta_and_blocks(
            req_id,
            25,
            vec!["HP tăng +25, đạt 115/100."],
        );

        let res = FinalVerifier::verify(receipt, patch, &proposal);
        assert!(matches!(res, VerificationResult::RejectedWithFeedback(_)));
    }

    #[test]
    fn test_verifier_accepts_clamped_stat_delta_with_requested_or_applied() {
        let req_id = RequestId::new("req_clamp_4").unwrap();
        let actor = EntityId::new("player_1").unwrap();
        let stat_delta = ResolvedStatDelta {
            target: actor,
            stat: "hp".to_string(),
            requested_delta: 25,
            applied_delta: 10,
            clamp_reason: Some(ClampReason::MaxCap),
        };

        // Subtest A: Proposal uses delta 10 (applied delta) and mentions 10 in narrative
        let (receipt_a, patch_a) =
            make_test_receipt_and_patch_with_stat_delta(req_id.clone(), stat_delta.clone());
        let proposal_a = make_test_proposal_with_stat_delta_and_blocks(
            req_id.clone(),
            10,
            vec!["Lâm Phong uống Linh Đan, hồi phục 10 HP đạt tối đa 100/100 HP."],
        );
        let res_a = FinalVerifier::verify(receipt_a, patch_a, &proposal_a);
        assert!(matches!(res_a, VerificationResult::Accepted { .. }));

        // Subtest B: Proposal uses delta 25 (requested delta) and narrative mentions nominal +25 and actual 10
        let (receipt_b, patch_b) =
            make_test_receipt_and_patch_with_stat_delta(req_id.clone(), stat_delta.clone());
        let proposal_b = make_test_proposal_with_stat_delta_and_blocks(
            req_id.clone(),
            25,
            vec![
                "Lâm Phong uống Linh Đan +25 HP danh định, thực tế nhận 10 HP do đạt trần 100/100 HP.",
            ],
        );
        let res_b = FinalVerifier::verify(receipt_b, patch_b, &proposal_b);
        assert!(matches!(res_b, VerificationResult::Accepted { .. }));

        // Subtest C: Proposal uses delta 50 (neither requested nor applied delta) -> must reject
        let (receipt_c, patch_c) =
            make_test_receipt_and_patch_with_stat_delta(req_id.clone(), stat_delta);
        let proposal_c = make_test_proposal_with_stat_delta_and_blocks(
            req_id,
            50,
            vec!["Lâm Phong hồi phục 10 HP đạt 100/100 HP."],
        );
        let res_c = FinalVerifier::verify(receipt_c, patch_c, &proposal_c);
        assert!(matches!(res_c, VerificationResult::RejectedWithFeedback(_)));
    }
}
