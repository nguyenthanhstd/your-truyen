//! Quy tắc tu luyện và đột phá (`T23`, `.plan/10`).
//!
//! **Một trục tiến hoá duy nhất: cấp** (`CultivationStage::stage`). Cảnh giới và tầng chỉ
//! là cách *hiển thị* cấp đó — xem [`crate::domain::realm_table`]. Ngưỡng tiến độ theo
//! [`crate::domain::level_curve::need`], và chỉ số dẫn xuất tính lại từ thuộc tính gốc
//! qua [`crate::domain::attributes`].
//!
//! Thuần logic, không I/O: tiến độ chỉ tăng khi có hành động luyện tập trong lượt chơi,
//! không bao giờ tự cộng theo đồng hồ hệ thống (app đóng thì không có tiến độ).
use crate::domain::action::{ActionResult, ActionStatus};
use crate::domain::attributes::{self, AttributeKind, POINTS_PER_LEVEL};
use crate::domain::breakthrough_timing;
use crate::domain::character::{ActualLifeState, CultivationStage, StatKind, StatusConditionTag};
use crate::domain::errors::DomainError;
use crate::domain::ids::{EntityId, PlanNodeId, RequestId, Revision};
use crate::domain::level_curve;
use crate::domain::outcome::{
    CanonicalPatch, CanonicalReceipt, EffectAtom, EffectCause, ResolvedEffect,
};
use crate::domain::realm_table;
use crate::domain::world::WorldSnapshot;

/// Rule pack tu luyện có version; đổi số phải tăng `rules_version`.
///
/// Bảng cảnh giới và đường cong cấp **không** nằm trong rule pack nữa: chúng là luật cứng
/// của trò chơi (`realm_table` + `level_curve`) để AI không thể tự sửa ngưỡng.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CultivationRules {
    pub rules_version: String,
}

impl Default for CultivationRules {
    fn default() -> Self {
        Self {
            rules_version: "cultivation_v4".to_string(),
        }
    }
}

impl CultivationRules {
    /// Số điểm tiến độ cần để đi từ `stage` lên `stage + 1`.
    pub fn progress_required(&self, stage: u32) -> u64 {
        level_curve::need(stage)
    }

    /// Tiến độ cộng cho một lượt luyện tập ở `stage`.
    ///
    /// Lấy từ đường cong ([`level_curve::practice_gain`]) chứ không phải hằng số: hằng số
    /// `10` cũ khiến mọi ngưỡng từ cấp 2 trở đi (100 → 784 000 ở cấp 40) đều cần hàng nghìn
    /// lượt giống nhau, nên người chơi không bao giờ thấy cấp tăng (lỗi F25).
    pub fn practice_gain(&self, stage: u32) -> u64 {
        level_curve::practice_gain(stage)
    }

    /// Cảnh giới + tầng hiển thị của một cấp.
    pub fn realm_label(&self, stage: u32, heaven_enemy: bool) -> String {
        realm_table::label(stage, heaven_enemy)
    }
}

/// Độ dài một "buổi" luyện tập, tính bằng mili-giây đồng hồ truyện: 15 phút.
///
/// Đây là đơn vị quy đổi giữa thời lượng người chơi/model khai (`duration_ms`) và số
/// buổi được cộng tiến độ. Một lượt gõ "tu luyện" không kèm thời lượng = đúng 1 buổi.
pub const PRACTICE_SESSION_MS: u64 = 15 * 60_000;

/// Trần số buổi cộng tiến độ trong **một** lượt: 96 buổi = 24 giờ truyện.
///
/// Không có trần này, một câu "Ta bế quan mười năm" biến thành 350 400 buổi và nhân vật
/// nhảy thẳng lên đỉnh bảng cảnh giới trong một lượt — phá vỡ mọi đường cong lên cấp.
/// Trần 24 giờ vẫn cho phép bế quan nhiều ngày bằng nhiều lượt liên tiếp, đúng nhịp
/// tiến trình mà `.plan/20` muốn.
pub const MAX_PRACTICE_SESSIONS_PER_TURN: u64 = 96;

/// Số buổi luyện tập của một lượt theo thời lượng khai báo.
///
/// `duration_ms == 0` (đường tất định của router, và mọi fixture cũ) ⇒ **đúng 1 buổi**,
/// giữ nguyên hành vi trước đây. Thời lượng dương ⇒ `duration / 15 phút`, kẹp vào
/// `[1, MAX_PRACTICE_SESSIONS_PER_TURN]`.
fn practice_sessions(duration_ms: u64) -> u64 {
    if duration_ms == 0 {
        return 1;
    }
    (duration_ms / PRACTICE_SESSION_MS).clamp(1, MAX_PRACTICE_SESSIONS_PER_TURN)
}

/// Một lượt luyện tập: cộng `practice_gain` tiến độ; đủ ngưỡng thì đột phá lên cấp kế.
///
/// Bị phong ấn (`Sealed`) hoặc đã chết thì bị chặn. Không cộng tiến độ vượt ngưỡng:
/// phần dư được giữ lại và ghi bằng delta đúng phần áp dụng.
///
/// Thời lượng của lượt là **0 ms** — dùng cho đường tất định ngắn (`intent_router` gửi
/// `duration_ms: 0`). Khi kế hoạch có thời lượng thật, dùng [`resolve_practice_for`].
pub fn resolve_practice(
    world: &WorldSnapshot,
    rules: &CultivationRules,
    actor: &EntityId,
    node_id: &PlanNodeId,
    request_id: &RequestId,
    base_revision: Revision,
) -> Result<(CanonicalReceipt, CanonicalPatch, CultivationOutcome), DomainError> {
    resolve_practice_for(world, rules, actor, node_id, request_id, base_revision, 0)
}

/// Như [`resolve_practice`], nhưng **tôn trọng `duration_ms`** của node kế hoạch.
///
/// Trước bản này, `ActionIntent::Cultivate { duration_ms }` bị bỏ qua hoàn toàn: mọi lượt
/// tu luyện đều trả `elapsed_game_ms: 0`, nên câu "Ta bế quan ba ngày" chỉ trôi 15 phút
/// (nhịp tường thuật dự phòng ở `turn_runner`) và `vital_recovery` không bao giờ thấy thời
/// gian của chính node. Đó là lỗi F16.
pub fn resolve_practice_for(
    world: &WorldSnapshot,
    rules: &CultivationRules,
    actor: &EntityId,
    node_id: &PlanNodeId,
    request_id: &RequestId,
    base_revision: Revision,
    duration_ms: u64,
) -> Result<(CanonicalReceipt, CanonicalPatch, CultivationOutcome), DomainError> {
    let who = world
        .get_character(actor)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: "Không tìm thấy nhân vật".to_string(),
        })?;
    if who.actual_life_state != ActualLifeState::Alive {
        return Err(DomainError::ActionBlocked {
            reason: "Nhân vật không còn sống, không thể tu luyện".to_string(),
        });
    }
    if who.has_active_tag_at(&StatusConditionTag::Sealed, world.game_time_ms) {
        return Err(DomainError::ActionBlocked {
            reason: "Tu vi bị phong ấn, không thể tu luyện".to_string(),
        });
    }
    let current = who.cultivation.stage.max(1);
    let threshold = rules.progress_required(current);
    let progress_before = who.stats.cultivation_progress;
    // Một lượt có thể gồm nhiều buổi (`duration_ms` lớn), nhưng luôn ít nhất 1 buổi để
    // câu "tu luyện" không kèm thời lượng vẫn có tác dụng như trước.
    let sessions = practice_sessions(duration_ms);
    let elapsed_game_ms = sessions.saturating_mul(PRACTICE_SESSION_MS);
    let per_turn = rules.practice_gain(current).saturating_mul(sessions);
    // Không vượt ngưỡng trong một lượt: phần dư không được cộng dồn ngầm.
    let gain = if progress_before < threshold {
        per_turn.min(threshold.saturating_sub(progress_before))
    } else {
        per_turn
    };
    let progress = progress_before.saturating_add(gain);
    let promoted = progress >= threshold;
    let stage = if promoted { current + 1 } else { current };
    let progress_after = if promoted {
        progress - threshold
    } else {
        progress
    };
    // Mọi delta đi qua `apply_bounded_delta` để clamp đúng và không tràn số.
    let mut stats = who.stats.clone();
    let mut effects: Vec<ResolvedEffect> = Vec::new();
    let push = |atom: EffectAtom, effects: &mut Vec<ResolvedEffect>| {
        let ordinal = effects.len() as u32;
        effects.push(ResolvedEffect {
            cause: EffectCause::PlanNode(node_id.clone()),
            ordinal,
            atom,
        });
    };
    let gain_i64 = i64::try_from(gain).map_err(|_| DomainError::ArithmeticOverflow {
        context: "cultivation_progress",
    })?;
    let gain_delta =
        stats.apply_bounded_delta(actor.clone(), StatKind::CultivationProgress, gain_i64)?;
    push(EffectAtom::StatDelta(gain_delta), &mut effects);
    let mut realm_name = who.cultivation.realm_name.clone();
    if promoted {
        // Đột phá tiêu hết tiến độ đã tích lũy; chỉ giữ lại phần dư.
        let consumed = progress.saturating_sub(progress_after);
        if consumed > 0 {
            let consumed_i64 =
                i64::try_from(consumed).map_err(|_| DomainError::ArithmeticOverflow {
                    context: "cultivation_progress",
                })?;
            let consumed_delta = stats.apply_bounded_delta(
                actor.clone(),
                StatKind::CultivationProgress,
                -consumed_i64,
            )?;
            push(EffectAtom::StatDelta(consumed_delta), &mut effects);
        }
        realm_name = push_promotion_effects(
            &mut stats,
            who,
            actor,
            node_id,
            stage,
            progress_after,
            &mut effects,
        )?;
    }
    // In `gain` đã **clamp**, không phải `per_turn` của cả lượt: khi gần ngưỡng, phần áp
    // dụng thật nhỏ hơn (ví dụ còn 3 điểm là đột phá thì chỉ cộng 3, không phải 50), nên
    // in hằng số khiến người chơi thấy thanh tiến độ nhảy ít hơn con số báo (NHAT-KY 133).
    let mut summary = format!("Luyện khí thêm {gain} điểm tiến độ");
    if sessions > 1 {
        summary = format!(
            "Bế quan {} buổi ({} giờ), luyện khí thêm {gain} điểm tiến độ",
            sessions,
            elapsed_game_ms / 3_600_000
        );
    }
    if promoted {
        summary = format!(
            "Đột phá thành công lên {}",
            realm_table::label(stage, who.is_heaven_enemy)
        );
    }
    for effect in &effects {
        effect.validate()?;
    }
    let new_revision = base_revision.checked_next()?;
    let receipt = CanonicalReceipt {
        request_id: request_id.clone(),
        base_revision,
        new_revision,
        elapsed_game_ms,
        action_result: ActionResult {
            status: ActionStatus::Success,
            summary,
        },
        effects: effects.clone(),
        locked_plan_hash: None,
        rules_version: rules.rules_version.clone(),
    };
    let patch = CanonicalPatch {
        effects,
        elapsed_game_ms,
        system_blocks: Vec::new(),
    };
    Ok((
        receipt,
        patch,
        CultivationOutcome {
            stage_before: current,
            stage_after: stage,
            progress_after,
            promoted_to: promoted.then(|| CultivationStage {
                realm_id: realm_table::realm_at(stage, who.is_heaven_enemy)
                    .id()
                    .to_string(),
                realm_name,
                stage,
            }),
        },
    ))
}

/// Phát toàn bộ hiệu lực của một lần **đột phá lên `stage`**: nới trần theo bảng chỉ số
/// dẫn xuất, hồi đầy ba bể, cộng điểm thuộc tính, rồi ghi `CultivationAdvance`.
///
/// Dùng chung cho [`resolve_practice`] (đột phá tự nhiên khi đủ tiến độ) và
/// [`resolve_breakthrough`] (người chơi chủ động đột phá), để hai đường không bao giờ
/// lệch luật. Trả về tên cảnh giới mới.
fn push_promotion_effects(
    stats: &mut crate::domain::character::CharacterStats,
    who: &crate::domain::character::Character,
    actor: &EntityId,
    node_id: &PlanNodeId,
    stage: u32,
    progress_after: u64,
    effects: &mut Vec<ResolvedEffect>,
) -> Result<String, DomainError> {
    let push = |atom: EffectAtom, effects: &mut Vec<ResolvedEffect>| {
        let ordinal = effects.len() as u32;
        effects.push(ResolvedEffect {
            cause: EffectCause::PlanNode(node_id.clone()),
            ordinal,
            atom,
        });
    };
    // Chỉ số dẫn xuất tính lại **từ đầu** theo thuộc tính + cấp mới, rồi phát delta
    // bằng hiệu số. Không cộng dồn vào chỉ số cũ: rewind/khôi phục sẽ trôi số.
    let derived = attributes::derive(
        attributes::Attributes::new(stats.strength, stats.agility, stats.vitality, stats.energy),
        stage,
    );
    let ceilings = [
        (StatKind::MaxHp, derived.max_hp),
        (StatKind::MaxQi, derived.max_qi),
        (StatKind::MaxStamina, derived.max_stamina),
        (StatKind::Attack, derived.attack),
        (StatKind::Defense, derived.defense),
        (StatKind::Accuracy, derived.accuracy),
        (StatKind::Evasion, derived.evasion),
    ];
    for (kind, target) in ceilings {
        let delta = promotion_ceiling_delta(target, current_value(stats, kind), kind.as_str())?;
        if delta != 0 {
            let d = stats.apply_bounded_delta(actor.clone(), kind, delta)?;
            push(EffectAtom::StatDelta(d), effects);
        }
    }
    // Lên cấp hồi đầy ba bể (hành vi MU Online đã chốt với người dùng).
    let refills = [
        (StatKind::Hp, stats.max_hp),
        (StatKind::Qi, stats.max_qi),
        (StatKind::Stamina, stats.max_stamina),
    ];
    for (kind, target) in refills {
        let current = i64::try_from(current_value(stats, kind)).map_err(|_| {
            DomainError::ArithmeticOverflow {
                context: "level_up_refill",
            }
        })?;
        let delta = i64::try_from(target)
            .map_err(|_| DomainError::ArithmeticOverflow {
                context: "level_up_refill",
            })?
            .saturating_sub(current);
        if delta > 0 {
            let d = stats.apply_bounded_delta(actor.clone(), kind, delta)?;
            push(EffectAtom::StatDelta(d), effects);
        }
    }
    // 5 điểm thuộc tính mỗi cấp, chờ người chơi tự cộng.
    let points = i64::try_from(POINTS_PER_LEVEL).map_err(|_| DomainError::ArithmeticOverflow {
        context: "unspent_points",
    })?;
    let points_delta = stats.apply_bounded_delta(actor.clone(), StatKind::UnspentPoints, points)?;
    push(EffectAtom::StatDelta(points_delta), effects);
    let realm_name = realm_table::realm_at(stage, who.is_heaven_enemy)
        .name()
        .to_string();
    push(
        EffectAtom::CultivationAdvance {
            character: actor.clone(),
            realm_id: realm_table::realm_at(stage, who.is_heaven_enemy)
                .id()
                .to_string(),
            realm_name: realm_name.clone(),
            stage,
            progress_after,
        },
        effects,
    );
    Ok(realm_name)
}

/// Người chơi **chủ động** đột phá (`ActionIntent::AttemptBreakthrough`).
///
/// Khác [`resolve_practice`] ở chỗ không cộng tiến độ: chỉ thành công khi tiến độ hiện
/// tại đã chạm ngưỡng của [`level_curve::need`]. Thiếu tiến độ ⇒ `ActionBlocked` kèm con
/// số còn thiếu, để lớp gọi biến thành block giải thích thay vì huỷ lượt.
///
/// Kẻ thù thiên đạo **không bị chặn đột phá**: họ vẫn lên tầng Luyện Khí vô hạn (tầng
/// bằng cấp), chỉ bị khoá cảnh giới — xem [`realm_table::realm_at`].
///
/// **Thời gian do Rust quyết, không do AI** (F31). Trước bản này cả receipt lẫn patch phát
/// `elapsed_game_ms: 0`, nên vượt một cảnh giới xong đồng hồ truyện vẫn đứng yên và lượt
/// bị hạ xuống nhịp kể chuyện 15 phút. Nay thời lượng lấy từ
/// [`breakthrough_timing::breakthrough_cost_ms`] — tính từ cấp trước và cấp sau, hai giá
/// trị Rust đã biết chắc, nên model không thể rút ngắn một lần bế quan trăm năm xuống một
/// giây.
pub fn resolve_breakthrough(
    world: &WorldSnapshot,
    rules: &CultivationRules,
    actor: &EntityId,
    node_id: &PlanNodeId,
    request_id: &RequestId,
    base_revision: Revision,
) -> Result<(CanonicalReceipt, CanonicalPatch, CultivationOutcome), DomainError> {
    let who = world
        .get_character(actor)
        .ok_or_else(|| DomainError::ActionBlocked {
            reason: "Không tìm thấy nhân vật".to_string(),
        })?;
    if who.actual_life_state != ActualLifeState::Alive {
        return Err(DomainError::ActionBlocked {
            reason: "Nhân vật không còn sống, không thể đột phá".to_string(),
        });
    }
    if who.has_active_tag_at(&StatusConditionTag::Sealed, world.game_time_ms) {
        return Err(DomainError::ActionBlocked {
            reason: "Tu vi bị phong ấn, không thể đột phá".to_string(),
        });
    }
    let current = who.cultivation.stage.max(1);
    let threshold = rules.progress_required(current);
    let progress_before = who.stats.cultivation_progress;
    if progress_before < threshold {
        return Err(DomainError::ActionBlocked {
            reason: format!(
                "Chưa đủ tiến độ để đột phá: cần {threshold}, đang có {progress_before} (còn thiếu {})",
                threshold - progress_before
            ),
        });
    }
    let stage = current
        .checked_add(1)
        .ok_or(DomainError::ArithmeticOverflow {
            context: "breakthrough_stage",
        })?;
    let progress_after = progress_before - threshold;
    let duration_ms =
        breakthrough_timing::breakthrough_cost_ms(current, stage, who.is_heaven_enemy);
    let mut stats = who.stats.clone();
    let mut effects: Vec<ResolvedEffect> = Vec::new();
    let push = |atom: EffectAtom, effects: &mut Vec<ResolvedEffect>| {
        let ordinal = effects.len() as u32;
        effects.push(ResolvedEffect {
            cause: EffectCause::PlanNode(node_id.clone()),
            ordinal,
            atom,
        });
    };
    if threshold > 0 {
        let consumed = i64::try_from(threshold).map_err(|_| DomainError::ArithmeticOverflow {
            context: "cultivation_progress",
        })?;
        let consumed_delta =
            stats.apply_bounded_delta(actor.clone(), StatKind::CultivationProgress, -consumed)?;
        push(EffectAtom::StatDelta(consumed_delta), &mut effects);
    }
    let realm_name = push_promotion_effects(
        &mut stats,
        who,
        actor,
        node_id,
        stage,
        progress_after,
        &mut effects,
    )?;
    for effect in &effects {
        effect.validate()?;
    }
    let new_revision = base_revision.checked_next()?;
    let receipt = CanonicalReceipt {
        request_id: request_id.clone(),
        base_revision,
        new_revision,
        elapsed_game_ms: duration_ms,
        action_result: ActionResult {
            status: ActionStatus::Success,
            summary: format!(
                "Đột phá thành công lên {} sau {}",
                realm_table::label(stage, who.is_heaven_enemy),
                breakthrough_timing::format_span_vi(duration_ms)
            ),
        },
        effects: effects.clone(),
        locked_plan_hash: None,
        rules_version: rules.rules_version.clone(),
    };
    receipt.validate()?;
    let patch = CanonicalPatch {
        effects,
        elapsed_game_ms: duration_ms,
        system_blocks: Vec::new(),
    };
    Ok((
        receipt,
        patch,
        CultivationOutcome {
            stage_before: current,
            stage_after: stage,
            progress_after,
            promoted_to: Some(CultivationStage {
                realm_id: realm_table::realm_at(stage, who.is_heaven_enemy)
                    .id()
                    .to_string(),
                realm_name,
                stage,
            }),
        },
    ))
}

/// Giá trị hiện tại của một chỉ số trong `stats` (dùng để tính delta tuyệt đối).
fn current_value(stats: &crate::domain::character::CharacterStats, kind: StatKind) -> u64 {
    match kind {
        StatKind::Hp => stats.hp,
        StatKind::MaxHp => stats.max_hp,
        StatKind::Qi => stats.qi,
        StatKind::MaxQi => stats.max_qi,
        StatKind::Stamina => stats.stamina,
        StatKind::MaxStamina => stats.max_stamina,
        StatKind::Attack => stats.attack,
        StatKind::Defense => stats.defense,
        StatKind::Accuracy => stats.accuracy,
        StatKind::Evasion => stats.evasion,
        StatKind::CultivationProgress => stats.cultivation_progress,
        StatKind::Strength => stats.strength,
        StatKind::Agility => stats.agility,
        StatKind::Vitality => stats.vitality,
        StatKind::Energy => stats.energy,
        StatKind::UnspentPoints => stats.unspent_points,
    }
}

/// Delta cần áp để trần chỉ số thành `max(trần hiện tại, trần theo luật)`.
///
/// Đột phá **chỉ nới** trần. Bằng bảng luật thuần thì `target - current` là đúng khi bản
/// lưu khởi tạo đúng luật, nhưng bản lưu cũ có thể mang chỉ số khởi đầu lệch bảng (mẫu
/// prompt cũ seed `initial_max_qi = 100` trong khi tầng 1 quy định 50) và khi đó hiệu
/// thuần cho ra delta **âm**: lên tầng lại thấy trần linh khí co lại (NHAT-KY 135).
fn promotion_ceiling_delta(
    rule_ceiling: u64,
    current_ceiling: u64,
    context: &'static str,
) -> Result<i64, DomainError> {
    let target = rule_ceiling.max(current_ceiling);
    i64::try_from(target)
        .map_err(|_| DomainError::ArithmeticOverflow { context })?
        .checked_sub(
            i64::try_from(current_ceiling)
                .map_err(|_| DomainError::ArithmeticOverflow { context })?,
        )
        .ok_or(DomainError::ArithmeticOverflow { context })
}

/// Tổng hợp thay đổi tu luyện của một lượt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CultivationOutcome {
    pub stage_before: u32,
    pub stage_after: u32,
    pub progress_after: u64,
    pub promoted_to: Option<CultivationStage>,
}

/// Nhãn hiển thị "vì sao cộng thuộc tính này giúp gì" — dùng cho gợi ý trên UI.
pub fn attribute_hints() -> Vec<(&'static str, &'static str, &'static str)> {
    AttributeKind::ALL
        .into_iter()
        .map(|k| (k.as_str(), k.label_vi(), k.effect_hint_vi()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::character::{Character, CharacterRole, CharacterStats, StatusEffect};
    use crate::domain::ids::{LocationId, SaveId};
    use crate::domain::world::{Location, WorldSnapshot};
    use std::collections::{BTreeMap, BTreeSet};
    fn status(id: &str, tag: StatusConditionTag) -> StatusEffect {
        StatusEffect {
            id: id.to_string(),
            effect_def_id: id.to_string(),
            tags: BTreeSet::from([tag]),
            starts_at_game_time_ms: 0,
            expires_at_game_time_ms: None,
            source_event_id: None,
        }
    }
    fn world(progress: u64, stage: u32, effects: Vec<StatusEffect>) -> WorldSnapshot {
        let id = EntityId::new("player_1").unwrap();
        let mut status_effects = BTreeMap::new();
        for e in effects {
            status_effects.insert(e.id.clone(), e);
        }
        let loc = LocationId::new("loc_a").unwrap();
        // Bất biến `level == cultivation.stage` (xem `Character::validate`).
        let character = Character {
            id: id.clone(),
            name: "Hàn Lập".to_string(),
            role: CharacterRole::Player,
            age_at_creation: Some(16),
            birth_game_time_ms: Some(0),
            actual_life_state: ActualLifeState::Alive,
            location_id: loc.clone(),
            level: stage,
            cultivation: CultivationStage {
                realm_id: realm_table::realm_at(stage, false).id().to_string(),
                realm_name: realm_table::realm_at(stage, false).name().to_string(),
                stage,
            },
            stats: base_stats(progress),
            status_effects,
            is_heaven_enemy: false,
        };
        let mut characters = BTreeMap::new();
        characters.insert(id.clone(), character);
        let mut locations = BTreeMap::new();
        locations.insert(
            loc.clone(),
            Location {
                id: loc,
                name: "Động phủ".to_string(),
                description: String::new(),
                danger_level: 0,
            },
        );
        WorldSnapshot {
            save_id: SaveId::new("save_cult").unwrap(),
            revision: Revision::new(1),
            requested_revision: Revision::new(1),
            turn_counter: 0,
            game_time_ms: 0,
            world_seed: 0,
            player_character_id: id,
            characters,
            locations,
            edges: Vec::new(),
            documents: BTreeMap::new(),
            inventory: BTreeMap::new(),
            wallet: BTreeMap::new(),
            relationships: Vec::new(),
            quests: Vec::new(),
        }
    }

    /// Chỉ số đúng theo bảng dẫn xuất tại cấp 1 với 4 thuộc tính gốc bằng 10.
    fn base_stats(progress: u64) -> CharacterStats {
        let attrs = attributes::Attributes::new(10, 10, 10, 10);
        let d = attributes::derive(attrs, 1);
        CharacterStats {
            hp: d.max_hp,
            max_hp: d.max_hp,
            qi: d.max_qi,
            max_qi: d.max_qi,
            stamina: d.max_stamina,
            max_stamina: d.max_stamina,
            attack: d.attack,
            defense: d.defense,
            accuracy: d.accuracy,
            evasion: d.evasion,
            cultivation_progress: progress,
            strength: 10,
            agility: 10,
            vitality: 10,
            energy: 10,
            unspent_points: 0,
        }
    }
    fn practice(
        w: &WorldSnapshot,
    ) -> Result<(CanonicalReceipt, CanonicalPatch, CultivationOutcome), DomainError> {
        resolve_practice(
            w,
            &CultivationRules::default(),
            &EntityId::new("player_1").unwrap(),
            &PlanNodeId::new("node_1").unwrap(),
            &RequestId::new("req_1").unwrap(),
            Revision::new(1),
        )
    }

    /// Tiến độ một lượt luyện tập ở `stage` theo đúng đường cong — test so với giá trị
    /// này thay vì hằng số, để đổi luật không làm test giả đỏ.
    fn gain_at(stage: u32) -> u64 {
        CultivationRules::default().practice_gain(stage)
    }
    #[test]
    fn practice_adds_progress_only_on_action() {
        let expected = gain_at(1);
        let (_, patch, out) = practice(&world(0, 1, vec![])).unwrap();
        assert_eq!(out.progress_after, expected);
        assert_eq!(out.stage_after, 1);
        assert_eq!(patch.effects.len(), 1);
    }
    #[test]
    fn sealed_blocks_progress() {
        let err = practice(&world(
            0,
            1,
            vec![status("seal", StatusConditionTag::Sealed)],
        ));
        assert!(err.is_err());
    }
    #[test]
    fn insufficient_progress_does_not_promote() {
        // Luyện tập một lần không đủ ngưỡng cấp 1: chưa lên tầng.
        let expected = gain_at(1);
        let (_, _, out) = practice(&world(100 - expected - 1, 1, vec![])).unwrap();
        assert_eq!(out.stage_after, 1);
        assert_eq!(
            out.progress_after,
            100 - expected - 1 + expected,
            "phải cộng đúng một lượt ở cấp 1"
        );
        assert!(out.promoted_to.is_none());
    }
    #[test]
    fn reaching_threshold_promotes_and_carries_remainder() {
        let (receipt, patch, out) = practice(&world(100, 1, vec![])).unwrap();
        assert_eq!(out.stage_after, 2);
        assert_eq!(out.progress_after, gain_at(1), "phần dư đúng một lượt");
        assert_eq!(out.promoted_to.as_ref().unwrap().stage, 2);
        assert!(patch.effects.len() >= 3, "phải có prog/max_hp/max_qi");
        assert_eq!(receipt.action_result.status, ActionStatus::Success);
    }

    /// Tổng `CultivationProgress` thực sự áp vào nhân vật trong một patch.
    fn applied_progress(patch: &CanonicalPatch) -> i64 {
        patch
            .effects
            .iter()
            .filter_map(|e| match &e.atom {
                EffectAtom::StatDelta(d) if d.stat == StatKind::CultivationProgress.as_str() => {
                    Some(d.applied_delta)
                }
                _ => None,
            })
            .sum()
    }
    #[test]
    fn summary_never_states_a_gain_other_than_the_one_applied() {
        // Nhánh clamp chỉ xảy ra khi lượt luyện đủ chạm ngưỡng, và khi đó tóm tắt được
        // thay bằng thông báo đột phá — nên con số sai chưa bao giờ lộ ra cho người chơi.
        // Đây là lỗi **tiềm ẩn**: nếu sau này thêm ngưỡng/đột phá nhiều bậc hoặc đổi câu
        // chữ, in `practice_gain` thay cho `gain` sẽ báo thừa tiến độ. Test này khoá bất
        // biến đúng: phần áp dụng và câu tóm tắt luôn khớp với `CultivationOutcome`.
        let full_gain = gain_at(1);
        let remaining = 5u64;
        let (receipt, patch, out) = practice(&world(100 - remaining, 1, vec![])).unwrap();
        assert_eq!(out.stage_after, 2, "thiếu 5 điểm ⇒ phải đột phá");
        assert_eq!(out.progress_after, 0, "đột phá tiêu hết tiến độ, không dư");
        // Chỉ cộng phần còn thiếu: delta dương lớn nhất = `remaining`, không phải cả lượt.
        let max_gain = patch
            .effects
            .iter()
            .filter_map(|e| match &e.atom {
                EffectAtom::StatDelta(d) if d.stat == StatKind::CultivationProgress.as_str() => {
                    Some(d.applied_delta)
                }
                _ => None,
            })
            .max()
            .unwrap_or(0);
        assert_eq!(max_gain, remaining as i64, "chỉ được cộng phần còn thiếu");
        // Tiến độ ròng của cả lượt = sau trừ trước.
        assert_eq!(applied_progress(&patch), -((100 - remaining) as i64));
        assert!(
            !receipt
                .action_result
                .summary
                .contains(&format!("{full_gain} điểm")),
            "tóm tắt không được nêu mức chưa clamp: {}",
            receipt.action_result.summary
        );
        // Trường hợp không clamp: còn xa ngưỡng ⇒ cộng trọn một lượt và tóm tắt nêu đúng số đó.
        let (receipt, patch, out) = practice(&world(10, 1, vec![])).unwrap();
        assert_eq!(out.stage_after, 1, "10 + {full_gain} chưa chạm ngưỡng 100");
        assert_eq!(applied_progress(&patch), full_gain as i64);
        assert_eq!(out.progress_after, 10 + full_gain);
        assert!(
            receipt
                .action_result
                .summary
                .contains(&format!("{full_gain} điểm")),
            "tóm tắt phải nêu {full_gain} điểm: {}",
            receipt.action_result.summary
        );
    }
    #[test]
    fn ladder_has_no_top() {
        // Bậc thang không có trần: đủ ngưỡng là lên cấp, kể cả ở cấp rất cao.
        let level = 400;
        let threshold = level_curve::need(level);
        let (_, _, out) = practice(&world(threshold, level, vec![])).unwrap();
        assert_eq!(out.stage_after, level + 1);
        assert!(out.promoted_to.is_some());
    }

    /// Đột phá **không bao giờ hạ trần** — kể cả khi bản lưu mang trần khởi đầu vượt bảng luật.
    ///
    /// Ca thật (NHAT-KY 135): bản lưu khởi tạo `max_qi = 100` (mẫu prompt cũ seed 100
    /// trong khi luật cũ tầng 1 quy định 50). Lấy thẳng trần luật trừ trần hiện tại cho ra
    /// **âm**, nên lên cấp người chơi thấy trần linh khí co lại.
    #[test]
    fn promotion_never_lowers_a_ceiling() {
        let mut w = world(level_curve::need(1), 1, vec![]);
        let player = w.player_character_id.clone();
        let who = w.characters.get_mut(&player).unwrap();
        // Trần cao hơn hẳn luật cấp 1 và cấp 2 cộng lại.
        who.stats.max_qi = 10_000;
        who.stats.qi = 50;
        who.stats.hp = who.stats.max_hp;
        let (receipt, _, out) = practice(&w).unwrap();
        assert_eq!(out.stage_after, 2, "đủ ngưỡng phải lên cấp 2");
        for effect in &receipt.effects {
            if let EffectAtom::StatDelta(d) = &effect.atom
                && (d.stat == StatKind::MaxQi.as_str() || d.stat == StatKind::MaxHp.as_str())
            {
                assert!(
                    d.applied_delta >= 0,
                    "đột phá hạ trần {} {} điểm — trần phải chỉ nới, không siết",
                    d.stat,
                    d.applied_delta
                );
            }
        }
        let mut after = w.clone();
        for effect in &receipt.effects {
            after = crate::domain::snapshot_advance::advance_snapshot(
                &after,
                &CanonicalPatch {
                    effects: vec![effect.clone()],
                    elapsed_game_ms: 0,
                    system_blocks: Vec::new(),
                },
            )
            .unwrap();
        }
        let derived = attributes::derive(attributes::Attributes::new(10, 10, 10, 10), 2);
        let stats = &after.characters.get(&player).unwrap().stats;
        assert_eq!(stats.max_qi, 10_000, "trần qi không được co lại");
        assert_eq!(
            stats.max_hp, derived.max_hp,
            "trần máu phải theo bảng dẫn xuất cấp 2"
        );
        assert!(stats.qi <= stats.max_qi, "qi không được vượt trần mới");
    }
    #[test]
    fn level_up_grants_points_and_refills() {
        let mut w = world(level_curve::need(1), 1, vec![]);
        let player = w.player_character_id.clone();
        {
            let who = w.characters.get_mut(&player).unwrap();
            who.stats.hp = 1;
            who.stats.qi = 0;
            who.stats.stamina = 0;
        }
        let (receipt, _, out) = practice(&w).unwrap();
        assert_eq!(out.stage_after, 2);
        let mut after = w.clone();
        for effect in &receipt.effects {
            after = crate::domain::snapshot_advance::advance_snapshot(
                &after,
                &CanonicalPatch {
                    effects: vec![effect.clone()],
                    elapsed_game_ms: 0,
                    system_blocks: Vec::new(),
                },
            )
            .unwrap();
        }
        let stats = &after.characters.get(&player).unwrap().stats;
        assert_eq!(stats.hp, stats.max_hp, "lên cấp hồi đầy máu");
        assert_eq!(stats.qi, stats.max_qi, "lên cấp hồi đầy linh khí");
        assert_eq!(stats.stamina, stats.max_stamina, "lên cấp hồi đầy thể lực");
        assert_eq!(
            stats.unspent_points, POINTS_PER_LEVEL,
            "mỗi cấp phải được cộng điểm thuộc tính"
        );
    }
    #[test]
    fn heaven_enemy_stays_in_qi_refinement_forever() {
        let mut w = world(level_curve::need(1), 1, vec![]);
        let player = w.player_character_id.clone();
        w.characters.get_mut(&player).unwrap().is_heaven_enemy = true;
        let (_, _, out) = practice(&w).unwrap();
        assert_eq!(out.stage_after, 2);
        let promoted = out.promoted_to.as_ref().unwrap();
        assert_eq!(
            promoted.realm_id, "qi_refinement",
            "kẻ thù thiên đạo không bao giờ rời Luyện Khí"
        );
        assert_eq!(
            promoted.realm_name, "Luyện Khí",
            "cảnh giới bị khoá ở Luyện Khí"
        );
        // Cấp vẫn tăng bình thường, chỉ cảnh giới là khoá.
        assert_eq!(
            realm_table::label(out.stage_after, true),
            "Luyện Khí tầng 2"
        );
    }
    #[test]
    fn heaven_enemy_level_is_its_tier() {
        // Cấp 10 000 của kẻ thù thiên đạo = Luyện Khí tầng 10 000 (1:1, không trần).
        assert_eq!(realm_table::label(10_000, true), "Luyện Khí tầng 10000");
    }
    // ---- resolve_breakthrough ----
    fn breakthrough(
        w: &WorldSnapshot,
    ) -> Result<(CanonicalReceipt, CanonicalPatch, CultivationOutcome), DomainError> {
        resolve_breakthrough(
            w,
            &CultivationRules::default(),
            &EntityId::new("player_1").unwrap(),
            &PlanNodeId::new("node_1").unwrap(),
            &RequestId::new("req_1").unwrap(),
            Revision::new(1),
        )
    }

    /// Đột phá khi chưa đủ tiến độ phải bị chặn kèm số còn thiếu, không trừ gì.
    #[test]
    fn breakthrough_requires_the_full_threshold() {
        let w = world(50, 1, vec![]);
        let err = breakthrough(&w).unwrap_err();
        let DomainError::ActionBlocked { reason } = err else {
            panic!("phải là ActionBlocked");
        };
        assert!(reason.contains("còn thiếu"), "nhận: {reason}");
        assert!(reason.contains("50"), "nhận: {reason}");
    }

    /// Đủ tiến độ thì lên đúng một tầng, trừ đúng ngưỡng và giữ phần dư.
    #[test]
    fn breakthrough_promotes_exactly_one_stage_and_keeps_the_remainder() {
        let w = world(level_curve::need(1) + 20, 1, vec![]);
        let (receipt, patch, out) = breakthrough(&w).unwrap();
        assert_eq!(out.stage_after, 2);
        assert_eq!(out.progress_after, 20);
        assert_eq!(receipt.action_result.status, ActionStatus::Success);
        // Cùng một bộ hiệu lực ở receipt và patch (bất biến của mọi resolver).
        assert_eq!(receipt.effects, patch.effects);
        assert!(
            out.promoted_to.is_some(),
            "phải báo cáo cảnh giới mới để UI hiển thị"
        );
    }

    /// Kẻ thù thiên đạo **được** đột phá (tầng vô hạn), chỉ cảnh giới là khoá.
    #[test]
    fn heaven_enemy_can_break_through_within_qi_refinement() {
        let mut w = world(level_curve::need(1), 1, vec![]);
        let player = w.player_character_id.clone();
        w.characters.get_mut(&player).unwrap().is_heaven_enemy = true;
        let (_, _, out) = breakthrough(&w).unwrap();
        assert_eq!(out.stage_after, 2);
        assert_eq!(
            realm_table::label(out.stage_after, true),
            "Luyện Khí tầng 2"
        );
    }

    /// Nhân vật đã chết không đột phá được.
    #[test]
    fn dead_character_cannot_break_through() {
        let mut w = world(level_curve::need(1), 1, vec![]);
        let player = w.player_character_id.clone();
        w.characters.get_mut(&player).unwrap().actual_life_state = ActualLifeState::Dead;
        assert!(breakthrough(&w).is_err());
    }

    /// F31: đột phá **phải trôi thời gian trong truyện**, không còn là tức thời.
    ///
    /// Trước bản này `resolve_breakthrough` trả `elapsed_game_ms: 0`, nên "ta bế quan
    /// xung kích bình cảnh" xong trong 0 giây: đồng hồ 24h đứng im và `vital_recovery`
    /// không bao giờ thấy thời gian của lượt đột phá.
    #[test]
    fn breakthrough_elapses_game_time() {
        use crate::domain::breakthrough_timing;
        let w = world(level_curve::need(1), 1, vec![]);
        let (receipt, patch, _) = breakthrough(&w).unwrap();
        let expected = breakthrough_timing::breakthrough_cost_ms(1, 2, false);
        assert_eq!(expected, 30 * 60_000, "Luyện Khí tầng 1 → 2 là 30 phút");
        assert_eq!(receipt.elapsed_game_ms, expected);
        assert_eq!(patch.elapsed_game_ms, expected);
        assert_eq!(
            receipt.elapsed_game_ms, patch.elapsed_game_ms,
            "receipt và patch phải cùng một thời lượng"
        );
    }

    /// Vượt biên cảnh giới đắt gấp bốn lần cùng tầng, và nhãn thời lượng đọc được.
    #[test]
    fn crossing_a_realm_border_costs_four_times_a_plain_step() {
        use crate::domain::breakthrough_timing;
        let plain = breakthrough_timing::breakthrough_cost_ms(2, 3, false);
        let border = breakthrough_timing::breakthrough_cost_ms(40, 41, false);
        assert_eq!(border, plain * 4, "biên cảnh giới nhân bốn");
        assert!(!breakthrough_timing::crosses_realm_border(2, 3, false));
        assert!(breakthrough_timing::crosses_realm_border(40, 41, false));
        assert_eq!(breakthrough_timing::format_span_vi(border), "2 giờ");
    }

    /// Kẻ thù thiên đạo bị khoá ở Luyện Khí nên mỗi tầng luôn rẻ như tầng đầu.
    #[test]
    fn heaven_enemy_breakthrough_never_gets_more_expensive() {
        use crate::domain::breakthrough_timing;
        let first = breakthrough_timing::breakthrough_cost_ms(1, 2, true);
        let late = breakthrough_timing::breakthrough_cost_ms(9_999, 10_000, true);
        assert_eq!(first, late);
        assert_eq!(first, 30 * 60_000);
    }

    /// Đột phá nhiều ngày phải đẩy đồng hồ truyện đi đúng chừng ấy.
    #[test]
    fn summary_states_how_long_the_breakthrough_took() {
        use crate::domain::breakthrough_timing;
        let w = world(level_curve::need(100), 100, vec![]);
        let (receipt, _, out) = breakthrough(&w).unwrap();
        assert_eq!(out.stage_after, 101);
        let span = breakthrough_timing::format_span_vi(receipt.elapsed_game_ms);
        assert!(
            receipt.action_result.summary.contains(&span),
            "tóm tắt phải nêu thời lượng {span}, nhận: {}",
            receipt.action_result.summary
        );
    }
}

#[cfg(test)]
mod rule_pack_tests {
    use super::*;

    /// File rule pack mẫu phải khớp mặc định trong code (một nguồn sự thật khi chưa có loader).
    ///
    /// Bảng cảnh giới và đường cong cấp **không** còn nằm trong rule pack: chúng là luật
    /// cứng của trò chơi (`realm_table` + `level_curve`), nên file mẫu chỉ được khai báo
    /// `rules_version`. Tiến độ mỗi lượt lấy từ `level_curve::practice_gain(stage)`, không
    /// phải hằng số, nên **không** còn khoá `practice_gain` trong rule pack.
    #[test]
    fn template_rule_pack_matches_defaults() {
        let raw = include_str!("../../content/templates/tu_tien_co_ban/rules.toml");
        let doc: toml::Value = toml::from_str(raw).unwrap();
        let cult = &doc["cultivation"];
        let defaults = CultivationRules::default();
        assert_eq!(
            cult["rules_version"].as_str().unwrap(),
            defaults.rules_version
        );
        assert!(
            cult.get("practice_gain").is_none(),
            "rule pack không được mang `practice_gain`: mức cộng mỗi lượt do đường cong cấp quyết định"
        );
        assert!(
            cult.get("stages").is_none(),
            "rule pack không được mang bảng tầng: ngưỡng là luật cứng trong `level_curve`"
        );
    }
}
