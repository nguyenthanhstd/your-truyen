//! Sinh **một dòng** mô tả trạng thái hiện tại của nhân vật để panel trạng thái và
//! prompt hiển thị: "Bình thường", "Trúng độc (còn 11 giờ)", "Trọng thương · Trúng độc".
//!
//! Vì sao cần module riêng: trạng thái là `BTreeMap<String, StatusEffect>` thô trong
//! snapshot, còn người chơi chỉ đọc được một câu. Nếu panel và prompt mỗi bên tự ghép
//! chuỗi thì hai nơi sẽ nói hai kiểu khác nhau về cùng một nhân vật, và khi thêm tag mới
//! sẽ phải sửa hai chỗ (dễ sót một chỗ). Ở đây là nguồn sự thật duy nhất.

use crate::domain::character::{Character, StatusConditionTag, StatusEffect};

/// Thứ tự hiển thị cố định của các tag.
///
/// **Không** sắp theo chuỗi: so sánh byte UTF-8 xếp "Trúng" trước "Trọng" (vì `ú` =
/// `C3 BA` < `ọ` = `E1 BB 8D`), đọc trái với thứ tự tiếng Việt (`o` < `u`). Dùng hạng
/// tường minh thì thứ tự ổn định, đọc tự nhiên và không phụ thuộc locale.
fn tag_rank(tag: &StatusConditionTag) -> u8 {
    match tag {
        StatusConditionTag::Sealed => 0,
        StatusConditionTag::Immobilized => 1,
        StatusConditionTag::Injured => 2,
        StatusConditionTag::Missing => 3,
        StatusConditionTag::Shielded => 4,
        StatusConditionTag::Poisoned => 5,
        StatusConditionTag::Custom(_) => 6,
    }
}

/// Nhãn tiếng Việt của một tag trạng thái.
///
/// `Custom` trả `None` vì nội dung do nội dung kịch bản đặt ra, không phải từ vựng hệ
/// thống — caller tự quyết định hiển thị nó thế nào.
pub fn tag_label_vi(tag: &StatusConditionTag) -> Option<String> {
    Some(match tag {
        StatusConditionTag::Sealed => "Bị phong ấn".to_string(),
        StatusConditionTag::Immobilized => "Bị trói buộc".to_string(),
        StatusConditionTag::Injured => "Trọng thương".to_string(),
        StatusConditionTag::Missing => "Mất tích".to_string(),
        StatusConditionTag::Shielded => "Có hộ thân".to_string(),
        StatusConditionTag::Poisoned => "Trúng độc".to_string(),
        StatusConditionTag::Custom(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            // Tag tự do đã được model viết bằng tiếng Việt; chỉ viết hoa chữ đầu cho đẹp.
            let mut chars = trimmed.chars();
            let first = chars.next()?;
            let mut out = String::new();
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
            out
        }
    })
}

/// Mô tả **một** hiệu ứng, kèm thời gian còn lại (nếu có hạn).
///
/// Trả kèm hạng nhỏ nhất trong các tag để `describe_player` sắp xếp được cả cụm.
fn describe_effect(effect: &StatusEffect, now_ms: u64) -> Option<(u8, String)> {
    let mut tagged: Vec<(u8, String)> = effect
        .tags
        .iter()
        .filter_map(|tag| tag_label_vi(tag).map(|label| (tag_rank(tag), label)))
        .collect();
    tagged.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let rank = tagged.first().map_or(u8::MAX, |(rank, _)| *rank);
    let mut parts: Vec<String> = tagged.into_iter().map(|(_, label)| label).collect();
    if parts.is_empty() {
        // Không có tag nào đọc được thì rơi về mã hiệu ứng, để người chơi vẫn thấy có gì
        // đó đang bám lên nhân vật thay vì im lặng.
        let id = effect.effect_def_id.trim();
        if id.is_empty() {
            return None;
        }
        parts.push(id.to_string());
    }
    let mut text = parts.join(" + ");
    if let Some(end) = effect.expires_at_game_time_ms {
        let remaining = end.saturating_sub(now_ms);
        text.push_str(&format!(" (còn {})", humanize_ms(remaining)));
    }
    Some((rank, text))
}

/// Rút gọn khoảng thời gian game thành chuỗi ngắn: "45 phút", "11 giờ", "3 ngày".
#[must_use]
pub fn humanize_ms(ms: u64) -> String {
    const MINUTE: u64 = 60_000;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    if ms >= DAY {
        format!("{} ngày", ms / DAY)
    } else if ms >= HOUR {
        format!("{} giờ", ms / HOUR)
    } else if ms >= MINUTE {
        format!("{} phút", ms / MINUTE)
    } else {
        "dưới 1 phút".to_string()
    }
}

/// Dòng trạng thái của một nhân vật tại thời điểm game `now_ms`.
///
/// Chỉ tính các hiệu ứng **còn hiệu lực**; hiệu ứng đã hết hạn không còn ảnh hưởng gì nên
/// không được xuất hiện (nếu không người chơi sẽ thấy "Trúng độc" mãi sau khi khỏi).
/// Không có hiệu ứng nào thì trả "Bình thường" — panel luôn có dòng này, không bao giờ
/// rỗng, nhờ vậy chỗ hiển thị không bị nhảy layout.
#[must_use]
pub fn describe_player(character: &Character, now_ms: u64) -> String {
    let mut lines: Vec<(u8, String)> = character
        .status_effects
        .values()
        .filter(|effect| effect.is_active_at(now_ms))
        .filter_map(|effect| describe_effect(effect, now_ms))
        .collect();
    lines.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    lines.dedup();
    if lines.is_empty() {
        "Bình thường".to_string()
    } else {
        let joined: Vec<String> = lines.into_iter().map(|(_, text)| text).collect();
        joined.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::character::{
        ActualLifeState, CharacterRole, CharacterStats, CultivationStage, StatusEffect,
    };
    use crate::domain::ids::{EntityId, LocationId};

    fn effect(id: &str, tags: &[StatusConditionTag], expires: Option<u64>) -> StatusEffect {
        StatusEffect {
            id: id.to_string(),
            effect_def_id: id.to_string(),
            tags: tags.iter().cloned().collect(),
            starts_at_game_time_ms: 0,
            expires_at_game_time_ms: expires,
            source_event_id: None,
        }
    }

    fn character_with(effects: Vec<StatusEffect>) -> Character {
        Character {
            id: EntityId::new("player_1").unwrap(),
            name: "Lâm Phong".to_string(),
            role: CharacterRole::Player,
            age_at_creation: Some(18),
            birth_game_time_ms: Some(0),
            actual_life_state: ActualLifeState::Alive,
            location_id: LocationId::new("loc_1").unwrap(),
            level: 1,
            cultivation: CultivationStage {
                realm_id: "qi_refinement".to_string(),
                realm_name: "Luyện Khí".to_string(),
                stage: 1,
            },
            stats: CharacterStats {
                hp: 10,
                max_hp: 20,
                qi: 5,
                max_qi: 10,
                stamina: 10,
                max_stamina: 10,
                attack: 1,
                defense: 1,
                accuracy: 80,
                evasion: 0,
                cultivation_progress: 0,
                strength: 10,
                agility: 10,
                vitality: 10,
                energy: 10,
                unspent_points: 0,
            },
            status_effects: effects.into_iter().map(|e| (e.id.clone(), e)).collect(),
            is_heaven_enemy: false,
        }
    }

    #[test]
    fn no_effects_reads_as_normal() {
        assert_eq!(
            describe_player(&character_with(Vec::new()), 0),
            "Bình thường"
        );
    }

    #[test]
    fn expired_effect_disappears() {
        let char = character_with(vec![effect(
            "poison_1",
            &[StatusConditionTag::Poisoned],
            Some(60 * 60 * 1000),
        )]);
        assert_eq!(describe_player(&char, 0), "Trúng độc (còn 1 giờ)");
        // Đúng mốc hết hạn là đã hết hiệu lực (khoảng nửa mở).
        assert_eq!(describe_player(&char, 60 * 60 * 1000), "Bình thường");
    }

    #[test]
    fn remaining_time_is_humanized() {
        let char = character_with(vec![effect(
            "poison_1",
            &[StatusConditionTag::Poisoned],
            Some(12 * 60 * 60 * 1000),
        )]);
        assert_eq!(
            describe_player(&char, 60 * 60 * 1000),
            "Trúng độc (còn 11 giờ)"
        );
    }

    #[test]
    fn custom_tag_is_capitalized_verbatim() {
        let char = character_with(vec![effect(
            "amnesia",
            &[StatusConditionTag::Custom("mất trí nhớ".to_string())],
            None,
        )]);
        assert_eq!(describe_player(&char, 0), "Mất trí nhớ");
    }

    #[test]
    fn multiple_effects_join_with_dot() {
        let char = character_with(vec![
            effect("a", &[StatusConditionTag::Poisoned], None),
            effect("b", &[StatusConditionTag::Injured], None),
        ]);
        assert_eq!(describe_player(&char, 0), "Trọng thương · Trúng độc");
    }
}
