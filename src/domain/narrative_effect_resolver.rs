//! Thẩm quyền tường thuật có trần: biến lời kể của AI thành thay đổi chỉ số **có giới hạn**
//! cho những lượt mà Rust không có resolver tất định nào.
//!
//! Trước module này, một lượt kể chuyện (`RustAuthority::NeedsSimulation`) luôn commit
//! receipt 0 hiệu lực. Hệ quả: người chơi mô tả tự sát, AI kể "ngươi hộc máu, thân thể rã
//! rời" — và thanh máu **không nhúc nhích**, vì không có `EffectAtom::StatDelta` nào được
//! sinh ra. Đó là lỗi người dùng báo.
//!
//! Ở đây Rust vẫn là thẩm quyền duy nhất (bất biến #6 của dự án): model chỉ *đề xuất* một
//! con số thô, module này cắt trần, kẹp sàn, rồi mới phát ra `ResolvedEffect` chuẩn. Model
//! không bao giờ tự quyết định hệ quả.
//!
//! Ba luật cứng:
//!
//! 1. **Chỉ 3 chỉ số sinh mệnh** được model đụng vào: `hp`, `qi`, `stamina`. Mọi tên khác
//!    (`max_*`, `attack`, `defense`, `accuracy`, `evasion`, 4 thuộc tính gốc,
//!    `cultivation_progress`, `unspent_points`) bị **bỏ qua và ghi lại** trong
//!    [`NarrativeAuthority::ignored`] — không làm chết lượt, nhưng cũng không có hiệu lực.
//!    Lý do: `max_*` và các chỉ số dẫn xuất phải tính lại từ thuộc tính
//!    ([`crate::domain::attributes::derive`]), cho model sửa thẳng sẽ trôi số vĩnh viễn.
//! 2. **Thứ tự cắt trần trước, kẹp sàn sau.** Trần mỗi lượt là 60% của `max_*`; sàn là 0
//!    (NHAT-KY 169). `hp = 18`, `max_hp = 37`, model xin `-500` ⇒ trần 22 ⇒ không thể
//!    giảm quá 18 ⇒ `applied = -18`, máu về 0. Sàn **1** trước đây khiến người chơi kẹt
//!    vĩnh viễn ở 1 máu (lỗi F30): không chết, không hồi, mọi kế hoạch đều hỏng. Máy vào 0
//!    thì [`crate::domain::vital_recovery::settle`] chuyển sang bất tỉnh và hồi dần — chứ
//!    không phải chết, vì "chết" chỉ đến từ đòn tất định của combat.
//! 3. **`requested_delta` giữ nguyên con số model xin**, không ghi con số đã cắt. Đây không
//!    phải chi tiết vụn: `FinalVerifier` khớp đề xuất của model với hiệu lực chuẩn bằng
//!    `delta == requested_delta || delta == applied_delta`
//!    (`final_verifier.rs:88-90`). Model sẽ gửi `-500`; nếu ta ghi `requested_delta = -22`
//!    thì phép khớp trượt và lượt chết sau 6 vòng sửa.
//!
//! `MinZeroFloor` của [`ResolvedStatDelta::validate`] đòi `requested < 0 && applied <= 0 &&
//! applied >= requested`, nên `requested = -500, applied = -18` hợp lệ.

use crate::domain::action::{ActionResult, ActionStatus};
use crate::domain::ids::{EntityId, PlanNodeId, RequestId, Revision};
use crate::domain::outcome::{
    CanonicalPatch, CanonicalReceipt, ClampReason, EffectAtom, EffectCause, ResolvedEffect,
    ResolvedStatDelta,
};

/// Thời gian truyện trôi qua cho một lượt kể chuyện: 15 phút.
pub const NARRATIVE_TURN_ELAPSED_MS: u64 = 15 * 60_000;

/// Trần phần trăm của `max_*` mà một lượt kể chuyện được phép dịch chuyển.
pub const NARRATIVE_DELTA_CAP_PERCENT: u64 = 60;

/// Sàn sinh mệnh: một đòn kể chuyện có thể hạ người chơi xuống 0 máu (bất tỉnh), nhưng
/// **không** được ghi số âm. Chết thật chỉ đến từ combat tất định.
pub const NARRATIVE_FLOOR: u64 = 0;

/// Ba chỉ số sinh mệnh mà model được phép đề xuất thay đổi.
pub const NARRATIVE_STATS: [&str; 3] = ["hp", "qi", "stamina"];

/// `rules_version` ghi vào receipt, khớp với các receipt khác của engine.
const RULES_VERSION: &str = "rules_m1_v1";

/// Độ dài tối đa của summary (giới hạn bởi `policy/output`).
const MAX_SUMMARY_CHARS: usize = 460;

/// Một đề xuất thô từ model: nút kế hoạch + tên chỉ số + độ lệch mong muốn.
///
/// `node_id` **phải** là nút model tự khai trong `source_plan_node_id` của nó — không
/// phải nút ta tự chọn. `FinalVerifier` khớp hiệu lực chuẩn với đề xuất theo
/// `EffectCause::PlanNode(source_plan_node_id)`, nên ghi sai nút là trượt khớp và lượt
/// chết sau 6 vòng sửa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NarrativeStatChange {
    pub node_id: PlanNodeId,
    pub stat: String,
    pub requested_delta: i64,
}

impl NarrativeStatChange {
    pub fn new(
        node_id: impl Into<String>,
        stat: impl Into<String>,
        requested_delta: i64,
    ) -> Result<Self, String> {
        let node_id = PlanNodeId::new(node_id.into())
            .map_err(|e| format!("source_plan_node_id không hợp lệ: {e}"))?;
        Ok(Self {
            node_id,
            stat: stat.into(),
            requested_delta,
        })
    }
}

/// Kết quả của một lượt tường thuật: receipt/patch để commit, cộng danh sách hiệu lực đã áp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NarrativeAuthority {
    pub receipt: CanonicalReceipt,
    pub patch: CanonicalPatch,
    pub applied: Vec<ResolvedStatDelta>,
    /// Tên chỉ số bị từ chối (ngoài [`NARRATIVE_STATS`]) để W4 kể lại cho model.
    pub ignored: Vec<String>,
}

impl NarrativeAuthority {
    /// `true` khi lượt này thực sự đổi chỉ số — dùng để chọn câu mô tả trong prompt.
    pub fn has_changes(&self) -> bool {
        !self.applied.is_empty()
    }

    /// Mô tả tiếng Việt các thay đổi đã áp, chèn vào prompt/self-review.
    pub fn describe_applied(&self) -> String {
        if self.applied.is_empty() {
            return String::new();
        }
        let mut parts = Vec::with_capacity(self.applied.len());
        for delta in &self.applied {
            let mut text = format!("{} {:+#}", delta.stat, delta.applied_delta);
            match delta.clamp_reason {
                Some(ClampReason::MaxCap) => {
                    text.push_str(&format!(" (chạm trần, xin {:+#})", delta.requested_delta));
                }
                Some(ClampReason::MinZeroFloor) => {
                    text.push_str(&format!(" (chạm sàn, xin {:+#})", delta.requested_delta));
                }
                None => {}
            }
            parts.push(text);
        }
        parts.join(", ")
    }
}

/// Giá trị hiện tại và trần của một chỉ số sinh mệnh.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VitalSnapshot {
    pub current: u64,
    pub max: u64,
}

/// Trạng thái sinh mệnh của người chơi tại thời điểm bắt đầu lượt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VitalStats {
    pub hp: VitalSnapshot,
    pub qi: VitalSnapshot,
    pub stamina: VitalSnapshot,
}

/// Trần dịch chuyển của một lượt cho một chỉ số: 60% của `max`, tối thiểu 1.
///
/// Tối thiểu 1 để một nhân vật `max_hp = 1` vẫn có thể bị thương, thay vì trần bằng 0
/// khiến mọi lượt thành no-op.
pub fn delta_cap(max: u64) -> u64 {
    (max.saturating_mul(NARRATIVE_DELTA_CAP_PERCENT) / 100).max(1)
}

/// `true` nếu model được phép đề xuất thay đổi chỉ số này.
pub fn is_narrative_stat(stat: &str) -> bool {
    NARRATIVE_STATS.contains(&stat)
}

/// Áp trần và kẹp sàn cho **một** chỉ số, trả về `None` khi không có gì để ghi.
///
/// `requested_delta` là con số model xin, **giữ nguyên** trong [`ResolvedStatDelta`].
pub fn resolve_one(
    target: &EntityId,
    stat: &str,
    requested_delta: i64,
    snapshot: VitalSnapshot,
) -> Option<ResolvedStatDelta> {
    if requested_delta == 0 {
        return None;
    }
    let cap = delta_cap(snapshot.max) as i64;
    let current = snapshot.current as i64;

    let (applied_delta, clamp_reason) = if requested_delta > 0 {
        let room = (snapshot.max as i64 - current).max(0);
        let applied = requested_delta.min(cap).min(room);
        let reason = if applied < requested_delta {
            Some(ClampReason::MaxCap)
        } else {
            None
        };
        (applied, reason)
    } else {
        let floor = NARRATIVE_FLOOR as i64;
        let room = (current - floor).max(0);
        let applied = requested_delta.max(-cap).max(-room);
        let reason = if applied > requested_delta {
            Some(ClampReason::MinZeroFloor)
        } else {
            None
        };
        (applied, reason)
    };

    Some(ResolvedStatDelta {
        target: target.clone(),
        stat: stat.to_string(),
        requested_delta,
        applied_delta,
        clamp_reason,
    })
}

fn snapshot_for(stats: &VitalStats, stat: &str) -> Option<VitalSnapshot> {
    match stat {
        "hp" => Some(stats.hp),
        "qi" => Some(stats.qi),
        "stamina" => Some(stats.stamina),
        _ => None,
    }
}

/// Dựng receipt + patch cho một lượt kể chuyện, đã cắt trần và kẹp sàn mọi đề xuất.
///
/// Trả `Err` chỉ khi không tăng được `revision` (tràn số) — mọi đầu vào khác đều được
/// xử lý mềm để không bao giờ giết lượt của người chơi.
///
/// `elapsed_ms` là thời gian truyện **đã được Rust kẹp** trong dải hợp lý
/// ([`crate::domain::turn_elapsed_band`]); module này không tự chọn con số vì đồng hồ
/// phải khớp với biên nhận và với `proposed_outcomes` mà verifier so sánh.
#[allow(clippy::too_many_arguments)]
pub fn resolve_narrative_effects(
    request_id: &RequestId,
    base_revision: Revision,
    player: &EntityId,
    stats: &VitalStats,
    proposed: &[NarrativeStatChange],
    reason: &str,
    elapsed_ms: u64,
) -> Result<NarrativeAuthority, String> {
    let new_revision = base_revision
        .checked_next()
        .map_err(|e| format!("Không tăng được revision cho lượt kể chuyện: {e}"))?;

    let mut applied: Vec<ResolvedStatDelta> = Vec::with_capacity(proposed.len());
    let mut ignored: Vec<String> = Vec::new();
    // Phải giữ nút gốc của từng delta: verifier khớp theo `PlanNode(source_plan_node_id)`.
    let mut causes: Vec<EffectCause> = Vec::with_capacity(proposed.len());

    for change in proposed {
        let Some(snapshot) = snapshot_for(stats, change.stat.as_str()) else {
            if !ignored.contains(&change.stat) {
                ignored.push(change.stat.clone());
            }
            continue;
        };
        if let Some(delta) = resolve_one(player, &change.stat, change.requested_delta, snapshot) {
            if applied.contains(&delta) {
                continue;
            }
            applied.push(delta);
            causes.push(EffectCause::PlanNode(change.node_id.clone()));
        }
    }

    // Sắp theo (tên chỉ số, nút) để receipt tất định giữa các lần chạy cùng đầu vào.
    let mut pairs: Vec<(ResolvedStatDelta, EffectCause, String)> = applied
        .into_iter()
        .zip(causes)
        .map(|(delta, cause)| {
            let node = match &cause {
                EffectCause::PlanNode(id) => id.as_str().to_string(),
                other => format!("{other:?}"),
            };
            (delta, cause, node)
        })
        .collect();
    pairs.sort_by(|(a, _, node_a), (b, _, node_b)| {
        a.stat.cmp(&b.stat).then_with(|| node_a.cmp(node_b))
    });
    let (applied, causes): (Vec<_>, Vec<_>) = pairs
        .into_iter()
        .map(|(delta, cause, _)| (delta, cause))
        .unzip();

    let mut effects = Vec::with_capacity(applied.len());
    for (ordinal, (delta, cause)) in applied.iter().zip(causes).enumerate() {
        effects.push(ResolvedEffect {
            cause,
            ordinal: ordinal as u32,
            atom: EffectAtom::StatDelta(delta.clone()),
        });
    }

    let mut summary = String::from("Lượt kể chuyện: ");
    summary.extend(reason.chars().take(MAX_SUMMARY_CHARS));
    if let Some(first) = ignored.first() {
        let tail = format!(" (bỏ qua chỉ số ngoài quyền: {first})");
        summary.extend(
            tail.chars()
                .take(MAX_SUMMARY_CHARS.saturating_sub(summary.len())),
        );
    }

    let receipt = CanonicalReceipt {
        request_id: request_id.clone(),
        base_revision,
        new_revision,
        elapsed_game_ms: elapsed_ms,
        action_result: ActionResult {
            status: ActionStatus::Success,
            summary,
        },
        effects: effects.clone(),
        locked_plan_hash: None,
        rules_version: RULES_VERSION.to_string(),
    };
    let patch = CanonicalPatch {
        effects,
        elapsed_game_ms: elapsed_ms,
        system_blocks: Vec::new(),
    };

    Ok(NarrativeAuthority {
        receipt,
        patch,
        applied,
        ignored,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player() -> EntityId {
        EntityId::new("player_1").unwrap()
    }

    fn request_id() -> RequestId {
        RequestId::new("req_test").unwrap()
    }

    fn base() -> Revision {
        Revision::new(1)
    }

    /// hp 18 / max 37 · qi 7 / max 14 · stamina 10 / max 21 — đúng bản lưu thật sau 0021.
    fn wounded() -> VitalStats {
        VitalStats {
            hp: VitalSnapshot {
                current: 18,
                max: 37,
            },
            qi: VitalSnapshot {
                current: 7,
                max: 14,
            },
            stamina: VitalSnapshot {
                current: 10,
                max: 21,
            },
        }
    }

    #[test]
    fn clock_is_exported_and_starts_at_six() {
        assert_eq!(
            crate::domain::game_clock::format_clock(0),
            "Ngày 1 lúc 06h00"
        );
    }

    #[test]
    fn cap_is_sixty_percent_rounded_down_with_a_floor_of_one() {
        assert_eq!(delta_cap(37), 22);
        assert_eq!(delta_cap(14), 8);
        assert_eq!(delta_cap(21), 12);
        // max = 1 ⇒ 0 theo phép chia, nhưng phải còn 1 để còn bị thương được.
        assert_eq!(delta_cap(1), 1);
        assert_eq!(delta_cap(0), 1);
    }

    #[test]
    fn lethal_request_is_clamped_to_zero_not_to_a_survival_floor() {
        let delta = resolve_one(
            &player(),
            "hp",
            -500,
            VitalSnapshot {
                current: 18,
                max: 37,
            },
        )
        .expect("phải sinh delta");
        // Trần 22 nhưng chỉ còn 18 máu ⇒ chạm sàn 0, tức là gục (NHAT-KY 169).
        assert_eq!(delta.requested_delta, -500, "phải giữ nguyên số model xin");
        assert_eq!(delta.applied_delta, -18);
        assert_eq!(delta.clamp_reason, Some(ClampReason::MinZeroFloor));
        delta.validate().expect("MinZeroFloor phải hợp lệ");
    }

    #[test]
    fn over_heal_is_clamped_to_the_missing_room() {
        let delta = resolve_one(
            &player(),
            "hp",
            500,
            VitalSnapshot {
                current: 18,
                max: 37,
            },
        )
        .expect("phải sinh delta");
        assert_eq!(delta.requested_delta, 500);
        assert_eq!(delta.applied_delta, 19, "37 - 18 = 19 chỗ trống");
        assert_eq!(delta.clamp_reason, Some(ClampReason::MaxCap));
        delta.validate().expect("MaxCap phải hợp lệ");
    }

    #[test]
    fn request_larger_than_the_cap_but_inside_room_stops_at_the_cap() {
        let delta = resolve_one(
            &player(),
            "hp",
            500,
            VitalSnapshot {
                current: 10,
                max: 100,
            },
        )
        .expect("phải sinh delta");
        // room = 90, cap = 60 ⇒ dừng ở trần 60.
        assert_eq!(delta.applied_delta, 60);
        assert_eq!(delta.clamp_reason, Some(ClampReason::MaxCap));
        delta.validate().unwrap();
    }

    #[test]
    fn damage_at_one_hp_drops_the_character_to_zero() {
        let delta = resolve_one(
            &player(),
            "hp",
            -500,
            VitalSnapshot {
                current: 1,
                max: 37,
            },
        )
        .expect("vẫn phải sinh delta để verifier khớp được đề xuất của model");
        assert_eq!(delta.applied_delta, -1, "1 máu còn lại vẫn mất được");
        assert_eq!(delta.clamp_reason, Some(ClampReason::MinZeroFloor));
        delta
            .validate()
            .expect("-1 tới sàn 0 là hợp lệ với MinZeroFloor");
    }

    #[test]
    fn a_zero_request_produces_no_delta() {
        assert!(
            resolve_one(
                &player(),
                "hp",
                0,
                VitalSnapshot {
                    current: 18,
                    max: 37
                }
            )
            .is_none()
        );
    }

    #[test]
    fn only_the_three_vital_stats_are_writable() {
        assert!(is_narrative_stat("hp"));
        assert!(is_narrative_stat("qi"));
        assert!(is_narrative_stat("stamina"));
        for forbidden in [
            "max_hp",
            "max_qi",
            "max_stamina",
            "attack",
            "defense",
            "accuracy",
            "evasion",
            "strength",
            "agility",
            "vitality",
            "energy",
            "cultivation_progress",
            "unspent_points",
        ] {
            assert!(
                !is_narrative_stat(forbidden),
                "{forbidden} không được cho model sửa"
            );
        }
    }

    #[test]
    fn forbidden_stats_are_ignored_not_fatal() {
        let authority = resolve_narrative_effects(
            &request_id(),
            base(),
            &player(),
            &wounded(),
            &[
                NarrativeStatChange::new("n1", "hp", -10).unwrap(),
                NarrativeStatChange::new("n1", "max_hp", 500).unwrap(),
                NarrativeStatChange::new("n1", "attack", 99).unwrap(),
            ],
            "người chơi tự đâm mình",
            NARRATIVE_TURN_ELAPSED_MS,
        )
        .unwrap();
        assert_eq!(authority.applied.len(), 1);
        assert_eq!(authority.applied[0].stat, "hp");
        assert_eq!(authority.ignored, vec!["max_hp", "attack"]);
        assert!(authority.has_changes());
    }

    #[test]
    fn narrative_turn_advances_the_clock_by_fifteen_minutes() {
        let authority = resolve_narrative_effects(
            &request_id(),
            base(),
            &player(),
            &wounded(),
            &[NarrativeStatChange::new("n1", "hp", -5).unwrap()],
            "bị thương",
            NARRATIVE_TURN_ELAPSED_MS,
        )
        .unwrap();
        assert_eq!(authority.receipt.elapsed_game_ms, 900_000);
        assert_eq!(authority.patch.elapsed_game_ms, 900_000);
        assert_eq!(
            crate::domain::game_clock::format_clock(authority.receipt.elapsed_game_ms),
            "Ngày 1 lúc 06h15"
        );
    }

    #[test]
    fn the_caller_supplied_elapsed_reaches_both_receipt_and_patch() {
        let authority = resolve_narrative_effects(
            &request_id(),
            base(),
            &player(),
            &wounded(),
            &[NarrativeStatChange::new("n1", "hp", -5).unwrap()],
            "bỏ chạy suốt đêm",
            7 * 60 * 60_000,
        )
        .unwrap();
        assert_eq!(authority.receipt.elapsed_game_ms, 7 * 60 * 60_000);
        assert_eq!(authority.patch.elapsed_game_ms, 7 * 60 * 60_000);
        assert_eq!(
            crate::domain::game_clock::format_clock(authority.receipt.elapsed_game_ms),
            "Ngày 1 lúc 13h00"
        );
        authority.receipt.validate().unwrap();
    }

    #[test]
    fn receipt_bumps_revision_and_is_self_consistent() {
        let authority = resolve_narrative_effects(
            &request_id(),
            base(),
            &player(),
            &wounded(),
            &[NarrativeStatChange::new("n1", "qi", -3).unwrap()],
            "thi triển pháp thuật",
            NARRATIVE_TURN_ELAPSED_MS,
        )
        .unwrap();
        assert_eq!(authority.receipt.base_revision, base());
        assert_eq!(
            authority.receipt.new_revision,
            base().checked_next().unwrap()
        );
        assert_eq!(authority.receipt.effects, authority.patch.effects);
        assert_eq!(
            authority.receipt.action_result.status,
            ActionStatus::Success
        );
        authority.receipt.validate().expect("receipt phải hợp lệ");
    }

    #[test]
    fn every_emitted_effect_is_a_stable_plan_node_stat_delta() {
        let authority = resolve_narrative_effects(
            &request_id(),
            base(),
            &player(),
            &wounded(),
            &[
                NarrativeStatChange::new("n1", "stamina", -5).unwrap(),
                NarrativeStatChange::new("n1", "hp", -5).unwrap(),
            ],
            "kiệt sức",
            NARRATIVE_TURN_ELAPSED_MS,
        )
        .unwrap();
        // Đã sắp theo tên chỉ số nên thứ tự là hp rồi stamina.
        assert_eq!(
            authority
                .applied
                .iter()
                .map(|d| d.stat.as_str())
                .collect::<Vec<_>>(),
            vec!["hp", "stamina"]
        );
        for (ordinal, effect) in authority.receipt.effects.iter().enumerate() {
            assert_eq!(effect.ordinal, ordinal as u32);
            assert_eq!(
                effect.cause,
                EffectCause::PlanNode(PlanNodeId::new("n1").unwrap())
            );
            assert!(matches!(effect.atom, EffectAtom::StatDelta(_)));
            effect.validate().expect("hiệu lực phải hợp lệ");
        }
    }

    #[test]
    fn describe_applied_mentions_the_clamp_so_the_model_can_narrate_it() {
        let authority = resolve_narrative_effects(
            &request_id(),
            base(),
            &player(),
            &wounded(),
            &[NarrativeStatChange::new("n1", "hp", -500).unwrap()],
            "tự sát",
            NARRATIVE_TURN_ELAPSED_MS,
        )
        .unwrap();
        let text = authority.describe_applied();
        assert!(text.contains("hp -18"), "thực tế: {text}");
        assert!(text.contains("chạm sàn"), "thực tế: {text}");
    }

    #[test]
    fn an_empty_proposal_still_produces_a_valid_fifteen_minute_receipt() {
        let authority = resolve_narrative_effects(
            &request_id(),
            base(),
            &player(),
            &wounded(),
            &[],
            "người chơi hỏi thăm đường",
            NARRATIVE_TURN_ELAPSED_MS,
        )
        .unwrap();
        assert!(!authority.has_changes());
        assert!(authority.receipt.effects.is_empty());
        assert_eq!(authority.receipt.elapsed_game_ms, 900_000);
        assert_eq!(authority.describe_applied(), "");
        authority.receipt.validate().unwrap();
    }

    #[test]
    fn ordering_of_the_input_does_not_change_the_receipt() {
        let a = resolve_narrative_effects(
            &request_id(),
            base(),
            &player(),
            &wounded(),
            &[
                NarrativeStatChange::new("n1", "hp", -5).unwrap(),
                NarrativeStatChange::new("n1", "qi", -2).unwrap(),
            ],
            "x",
            NARRATIVE_TURN_ELAPSED_MS,
        )
        .unwrap();
        let b = resolve_narrative_effects(
            &request_id(),
            base(),
            &player(),
            &wounded(),
            &[
                NarrativeStatChange::new("n1", "qi", -2).unwrap(),
                NarrativeStatChange::new("n1", "hp", -5).unwrap(),
            ],
            "x",
            NARRATIVE_TURN_ELAPSED_MS,
        )
        .unwrap();
        assert_eq!(a.receipt, b.receipt);
    }

    #[test]
    fn duplicate_proposals_are_collapsed() {
        let authority = resolve_narrative_effects(
            &request_id(),
            base(),
            &player(),
            &wounded(),
            &[
                NarrativeStatChange::new("n1", "hp", -5).unwrap(),
                NarrativeStatChange::new("n1", "hp", -5).unwrap(),
            ],
            "x",
            NARRATIVE_TURN_ELAPSED_MS,
        )
        .unwrap();
        assert_eq!(authority.applied.len(), 1);
    }

    #[test]
    fn qi_and_stamina_use_their_own_ceilings() {
        let qi = resolve_one(
            &player(),
            "qi",
            -100,
            VitalSnapshot {
                current: 7,
                max: 14,
            },
        )
        .unwrap();
        // cap = 8, room = 7 (sàn 0) ⇒ 7.
        assert_eq!(qi.applied_delta, -7);
        qi.validate().unwrap();

        let stamina = resolve_one(
            &player(),
            "stamina",
            -100,
            VitalSnapshot {
                current: 10,
                max: 21,
            },
        )
        .unwrap();
        // cap = 12, room = 10 (sàn 0) ⇒ 10.
        assert_eq!(stamina.applied_delta, -10);
        stamina.validate().unwrap();
    }
}
