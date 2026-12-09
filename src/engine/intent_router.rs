//! Định tuyến ý định người chơi → hoạt động Rust được phép resolve (`T11`).
//!
//! Đây là điểm thay thế cho hành vi cũ của `turn_runner` (đích di chuyển hardcode
//! `loc_sect_gate ⇄ loc_outer_courtyard`). Router **không** tự quyết định kết quả:
//! - Văn bản nêu một thao tác Rust resolve được (đi tới địa điểm, dùng vật phẩm, mua/bán)
//!   → trả intent tương ứng; AI chỉ được diễn đạt kết quả đã resolve.
//! - Không nhận diện được → `NeedsSimulation`: engine **không** tự áp hiệu ứng nào.
//!   AI được tự do kể tiếp; nếu lượt có hệ quả cơ học thì AI đề xuất `need_simulation`
//!   để Rust mô phỏng, còn nếu lượt không đổi trạng thái thế giới thì vẫn commit được
//!   với `action_result.status = "informational"` và `elapsed_game_ms = 0`.
//!
//! Bất biến: việc "cần mô phỏng" suy ra từ **trạng thái thế giới + văn bản**, không từ nonce.

use std::collections::BTreeSet;

use crate::domain::action::InputSegment;
use crate::domain::character::{ActualLifeState, Character, CharacterRole};
use crate::domain::ids::{EntityId, ItemDefId, LocationId};
use crate::domain::quest::{QuestAction, QuestState};
use crate::domain::world::WorldSnapshot;

/// Hành động Rust có thể xử lý tất định trong lượt này.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutedIntent {
    /// Di chuyển tới một địa điểm có thật trong snapshot và kề với vị trí hiện tại.
    Move { to_location: LocationId },
    /// Dùng một vật phẩm đang có trong tồn kho.
    UseItem { item: ItemDefId },
    /// Mua tại một offer đang bán cho người chơi ở địa điểm hiện tại.
    Buy { offer: String, quantity: u32 },
    /// Bán một vật phẩm cho offer thu mua ở địa điểm hiện tại.
    Sell { item: ItemDefId, quantity: u32 },
    /// Trò chuyện/ứng xử thân thiện với một NPC cùng địa điểm (T26).
    Interact { target: EntityId },
    /// Tấn công một NPC cùng địa điểm (T22).
    Attack { target: EntityId },
    /// Tu luyện một lượt tại chỗ (T23).
    Practice,
    /// Cố đột phá lên một tầng cảnh giới kế tiếp (F33).
    Breakthrough,
    /// Nhận / làm bước / nộp nhiệm vụ (T25).
    Quest(QuestAction),
    /// Không có hành động tất định — AI phải trả `need_simulation`.
    NeedsSimulation { reason: String },
}

impl RoutedIntent {
    /// Mô tả intent cho model (JSON như `intent` của plan node). `None` khi cần mô phỏng
    /// (khi đó model phải trả `need_simulation`, không có plan node).
    ///
    /// Lý do: plan node/state_updates phải khớp thẩm quyền Rust 1-1; model không được tự
    /// đoán loại thao tác. Engine chèn mô tả này vào đầu hội thoại.
    pub fn suggested_plan_intent(&self) -> Option<serde_json::Value> {
        use serde_json::json;
        Some(match self {
            Self::Move { to_location } => {
                json!({"type": "move", "to_location_id": to_location.as_str()})
            }
            Self::UseItem { item } => {
                json!({"type": "use_item", "item_definition_id": item.as_str()})
            }
            Self::Buy { offer, quantity } => {
                json!({"type": "buy", "offer_id": offer, "quantity": quantity})
            }
            Self::Sell { item, quantity } => {
                json!({"type": "sell", "item_definition_id": item.as_str(), "quantity": quantity})
            }
            Self::Interact { target } => json!({
                "type": "interact",
                "target_id": target.as_str(),
                // `detail` chỉ là mô tả tuỳ chọn (NHAT-KY 117); mẫu này dùng dạng tối
                // thiểu mà model thật sự gửi.
            }),
            Self::Attack { target } => json!({"type": "attack", "target_id": target.as_str()}),
            // `ActionIntent` không có biến thể `practice`; tag hợp lệ là `cultivate`.
            // `resolve_practice` tự chốt thời lượng nên `duration_ms` chỉ để hợp schema.
            Self::Practice => json!({"type": "cultivate", "duration_ms": 0}),
            // F33: trước bản này router không có đường nào trả `attempt_breakthrough`,
            // nên gõ "đột phá" rơi vào `route_move` rồi `NeedsSimulation`. Người chơi
            // thấy AI kể một tràng mà cảnh giới không nhúc nhích.
            Self::Breakthrough => json!({"type": "attempt_breakthrough"}),
            Self::Quest(action) => {
                let (kind, quest_id) = match action {
                    QuestAction::Accept { quest_id } => ("accept", quest_id),
                    QuestAction::Advance { quest_id } => ("advance", quest_id),
                    QuestAction::TurnIn { quest_id } => ("turn_in", quest_id),
                };
                // ĐÃ BIẾT: `ActionIntent` không có biến thể nhận/tới bước/nộp nhiệm vụ, nên
                // tag này chỉ dùng để model chép vào `plan.nodes[].intent` (kiểu `Value`,
                // không parse). Nó KHÔNG bao giờ tới `build_plan_graph` vì nhiệm vụ do
                // `resolve_quest_action` chốt tất định và cổng `need_simulation` không chạy
                // cho lượt Resolved. Ghi ở báo cáo test như một giới hạn đã biết, không tự
                // bịa ngữ nghĩa mới cho `ActionIntent`.
                json!({"type": "quest", "quest_action": kind, "quest_id": quest_id})
            }
            Self::NeedsSimulation { .. } => return None,
        })
    }
}

/// Dữ liệu tra cứu tĩnh cần cho router.
pub struct RoutingTables<'a> {
    pub item_names: &'a [(ItemDefId, String)],
    pub items_in_inventory: &'a [ItemDefId],
    pub sell_offers_here: &'a [(String, ItemDefId)],
    pub buy_offers_here: &'a [(String, ItemDefId)],
    /// Nhiệm vụ đang có thể nhận/tới bước kế/nộp, kèm tiến trình hiện tại trong snapshot.
    pub quests_here: &'a [(String, String, QuestState)],
}

const ACCEPT_VERBS: &[&str] = &["nhận", "lãnh", "học"];
const TURN_IN_VERBS: &[&str] = &["nộp", "trả", "hoàn", "báo", "giao"];

/// Bỏ dấu tiếng Việt + hạ chữ thường để so khớp không phân biệt dấu.
///
/// Người chơi rất hay gõ không dấu ("Di toi Hac Lam"). Trước NHAT-KY 114 router chỉ
/// `to_lowercase()` nên mọi câu không dấu đều rơi vào `NeedsSimulation` một cách vô
/// vọng — không có cách nào người dùng biết là do thiếu dấu.
pub fn fold_for_match(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.to_lowercase().chars() {
        let mapped = match ch {
            'à' | 'á' | 'ạ' | 'ả' | 'ã' | 'â' | 'ầ' | 'ấ' | 'ậ' | 'ẩ' | 'ẫ' | 'ă' | 'ằ' | 'ắ'
            | 'ặ' | 'ẳ' | 'ẵ' => 'a',
            'è' | 'é' | 'ẹ' | 'ẻ' | 'ẽ' | 'ê' | 'ề' | 'ế' | 'ệ' | 'ể' | 'ễ' => {
                'e'
            }
            'ì' | 'í' | 'ị' | 'ỉ' | 'ĩ' => 'i',
            'ò' | 'ó' | 'ọ' | 'ỏ' | 'õ' | 'ô' | 'ồ' | 'ố' | 'ộ' | 'ổ' | 'ỗ' | 'ơ' | 'ờ' | 'ớ'
            | 'ợ' | 'ở' | 'ỡ' => 'o',
            'ù' | 'ú' | 'ụ' | 'ủ' | 'ũ' | 'ư' | 'ừ' | 'ứ' | 'ự' | 'ử' | 'ữ' => {
                'u'
            }
            'ỳ' | 'ý' | 'ỵ' | 'ỷ' | 'ỹ' => 'y',
            'đ' => 'd',
            other => other,
        };
        out.push(mapped);
    }
    out
}

/// So khớp văn bản với tên/ID địa điểm, vật phẩm và offer. Ưu tiên theo thứ tự:
/// mua/bán → dùng vật phẩm → di chuyển. Chỉ chọn khi khớp **duy nhất**.
pub fn route_player_intent(
    snapshot: &WorldSnapshot,
    tables: &RoutingTables<'_>,
    segments: &[InputSegment],
    text: &str,
) -> RoutedIntent {
    // Hai "ống" tách biệt, và đây là chỗ sửa gốc của NHAT-KY 165:
    //   · `haystacks`      — đã bỏ dấu, dùng để khớp **tên/mã** địa điểm, NPC, vật phẩm.
    //   · `verb_haystacks` — giữ nguyên dấu, dùng để khớp **động từ**.
    // Trước đây chỉ có một ống đã bỏ dấu nên tầng "khớp đúng cả dấu" của `verb_score`
    // không bao giờ chạy, và từ đồng âm `tự`/`tu` không thể phân biệt.
    let verb_haystacks: Vec<String> = std::iter::once(text.to_string())
        .chain(segments.iter().map(|s| s.text.clone()))
        .map(|s| s.to_lowercase())
        .collect();
    let haystacks: Vec<String> = verb_haystacks.iter().map(|s| fold_for_match(s)).collect();

    // Mua / bán: cần động từ + khớp vật phẩm có offer tại đây.
    let wants_buy = verb_haystacks.iter().any(|t| mentions_verb(t, &["mua"]));
    let wants_sell = verb_haystacks.iter().any(|t| mentions_verb(t, &["bán"]));
    if wants_buy || wants_sell {
        let candidate_offers = if wants_buy {
            tables.buy_offers_here
        } else {
            tables.sell_offers_here
        };
        let mut hit: Option<(String, ItemDefId)> = None;
        for (offer_id, item) in candidate_offers {
            let Some(name) = tables
                .item_names
                .iter()
                .find(|(id, _)| id == item)
                .map(|(_, n)| fold_for_match(n))
            else {
                continue;
            };
            if haystacks.iter().any(|t| {
                t.contains(&name) || contains_token(t, item.as_str()) || contains_token(t, offer_id)
            }) {
                if hit.is_some() {
                    return RoutedIntent::NeedsSimulation {
                        reason: "Văn bản khớp nhiều mặt hàng, cần làm rõ trước khi mua/bán"
                            .to_string(),
                    };
                }
                hit = Some((offer_id.clone(), item.clone()));
            }
        }
        if let Some((offer, item)) = hit {
            let quantity = parse_quantity(&haystacks);
            return if wants_buy {
                RoutedIntent::Buy { offer, quantity }
            } else {
                RoutedIntent::Sell { item, quantity }
            };
        }
    }

    // Nhiệm vụ: khớp tiêu đề/mã quest đang có + động từ nhận/nộp/làm (T25).
    if let Some(routed) = route_quest(&haystacks, &verb_haystacks, tables.quests_here) {
        return routed;
    }

    // Tương tác xã hội / chiến đấu với NPC cùng địa điểm (T22/T26).
    if let Some(routed) = route_npc_action(snapshot, &haystacks, &verb_haystacks) {
        return routed;
    }

    // Dùng vật phẩm: khớp một vật phẩm đang có trong tồn kho.
    //
    // **Phải đứng TRƯỚC nhánh tu luyện.** Động từ "tu" là một âm tiết rất ngắn và
    // `mentions_verb` so khớp theo **từ nguyên vẹn**, nên bất kỳ vật phẩm nào có âm tiết
    // "tu" trong tên đều bị nhánh tu luyện nuốt mất trước khi tới đây. Ví dụ thật:
    // "Dùng Tụ Khí Đan" → tách từ `dung · tu · khi · dan`, khớp verb "tu" ⇒ trả
    // `Practice`, người chơi tu luyện thay vì uống đan (NHAT-KY 133).
    //
    // Đảo thứ tự an toàn vì nhánh này chỉ khớp khi **tên đầy đủ** của một vật phẩm đang
    // sở hữu xuất hiện trong câu (hoặc mã `item_*`), chứ không khớp theo từ đơn.
    let mut owned_hits: BTreeSet<ItemDefId> = BTreeSet::new();
    for item in tables.items_in_inventory {
        let name_hit = tables
            .item_names
            .iter()
            .find(|(id, _)| id == item)
            .map(|(_, name)| {
                let folded = fold_for_match(name);
                !folded.trim().is_empty() && haystacks.iter().any(|t| t.contains(&folded))
            })
            .unwrap_or(false);
        if name_hit || haystacks.iter().any(|t| contains_token(t, item.as_str())) {
            owned_hits.insert(item.clone());
        }
    }
    if owned_hits.len() == 1 {
        return RoutedIntent::UseItem {
            item: owned_hits.into_iter().next().expect("one"),
        };
    }
    if owned_hits.len() > 1 {
        return RoutedIntent::NeedsSimulation {
            reason: "Văn bản khớp nhiều vật phẩm đang có".to_string(),
        };
    }

    // Tu luyện tại chỗ (T23).
    //
    // Nhận **hai** dạng: âm tiết đơn (`PRACTICE_VERBS`, so theo từ nguyên vẹn) và cụm
    // nhiều âm tiết (`PRACTICE_PHRASES`, so theo chuỗi đã bỏ dấu). Cần cả hai vì
    // `mentions_verb` tách câu theo ký tự không phải chữ, nên một cụm như `"nhập định"`
    // **không bao giờ** khớp nếu nhét vào danh sách động từ — đây chính là lý do trước
    // đây chỉ có đúng hai từ `tu`/`luyện` hoạt động (lỗi F26).
    // Đột phá phải xét **trước** tu luyện: câu "ta ngồi thiền để đột phá" chứa cả
    // "thiền" lẫn "đột phá", và điều người chơi muốn là đột phá (F33).
    if mentions_breakthrough(&haystacks) {
        return RoutedIntent::Breakthrough;
    }

    if mentions_practice(&verb_haystacks, &haystacks) {
        return RoutedIntent::Practice;
    }

    route_move(snapshot, &haystacks)
}

fn route_quest(
    haystacks: &[String],
    verb_haystacks: &[String],
    quests: &[(String, String, QuestState)],
) -> Option<RoutedIntent> {
    let mut matches: Vec<&(String, String, QuestState)> = Vec::new();
    for q in quests {
        let title = fold_for_match(&q.1);
        let hit = haystacks
            .iter()
            .any(|t| (!title.trim().is_empty() && t.contains(&title)) || contains_token(t, &q.0))
            || verb_haystacks
                .iter()
                .any(|t| mentions_verb(t, &["nhiệm", "quest"]));
        if hit {
            matches.push(q);
        }
    }
    if matches.is_empty() {
        return None;
    }
    if matches.len() > 1 {
        return Some(RoutedIntent::NeedsSimulation {
            reason: "Văn bản khớp nhiều nhiệm vụ, cần làm rõ".to_string(),
        });
    }
    let (quest_id, _title, state) = matches[0];
    let wants_turn_in = verb_haystacks
        .iter()
        .any(|t| mentions_verb(t, TURN_IN_VERBS));
    let wants_accept = verb_haystacks
        .iter()
        .any(|t| mentions_verb(t, ACCEPT_VERBS));
    let action = match state {
        QuestState::NotStarted | QuestState::Failed if wants_accept => QuestAction::Accept {
            quest_id: quest_id.clone(),
        },
        QuestState::NotStarted | QuestState::Failed => return None,
        QuestState::Active if wants_turn_in => return None,
        QuestState::Active => QuestAction::Advance {
            quest_id: quest_id.clone(),
        },
        QuestState::ReadyToTurnIn if wants_turn_in => QuestAction::TurnIn {
            quest_id: quest_id.clone(),
        },
        QuestState::ReadyToTurnIn => return None,
        QuestState::Completed => return None,
    };
    Some(RoutedIntent::Quest(action))
}

fn route_move(snapshot: &WorldSnapshot, haystacks: &[String]) -> RoutedIntent {
    let reachable: BTreeSet<LocationId> = snapshot
        .get_character(&snapshot.player_character_id)
        .map(|p| {
            snapshot
                .edges
                .iter()
                .filter(|e| {
                    e.from == p.location_id || (e.is_bidirectional && e.to == p.location_id)
                })
                .map(|e| {
                    if e.from == p.location_id {
                        e.to.clone()
                    } else {
                        e.from.clone()
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let mut matches: BTreeSet<LocationId> = BTreeSet::new();
    for location in snapshot.locations.values() {
        if !reachable.contains(&location.id) {
            continue;
        }
        let id_hit = haystacks
            .iter()
            .any(|t| contains_token(t, location.id.as_str()));
        let name_hit = haystacks.iter().any(|t| {
            !location.name.trim().is_empty() && t.contains(&fold_for_match(&location.name))
        });
        if id_hit || name_hit {
            matches.insert(location.id.clone());
        }
    }

    match matches.len() {
        1 => RoutedIntent::Move {
            to_location: matches.into_iter().next().expect("one match"),
        },
        0 => RoutedIntent::NeedsSimulation {
            reason: "văn bản người chơi không khớp thao tác tất định nào: không nêu địa điểm kề \
                     vị trí hiện tại, không khớp NPC/vật phẩm/nhiệm vụ đã biết, và không phải câu \
                     hỏi thông tin thuần tuý"
                .to_string(),
        },
        _ => RoutedIntent::NeedsSimulation {
            reason: format!(
                "Văn bản khớp nhiều địa điểm ({}), cần làm rõ",
                matches
                    .iter()
                    .map(|m| m.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        },
    }
}

const HOSTILE_VERBS: &[&str] = &["tấn", "công", "đánh", "chém", "giết", "chiến", "đấu"];
const FRIENDLY_VERBS: &[&str] = &[
    "nói", "trò", "chuyện", "hỏi", "chào", "thăm", "trêu", "cảm", "ơn", "bàn", "tâm",
];

/// Âm tiết đơn mang nghĩa "ngồi thiền / tu luyện" (lỗi F26).
///
/// Chỉ những từ mà nghĩa **chính** là tu luyện; `mentions_verb` so theo từ nguyên vẹn nên
/// mỗi mục phải là **một** âm tiết. Đã cân nhắc và **loại** các ứng viên sau vì chúng khớp
/// cả câu đời thường:
/// - `"định"` — "ta **định** đi…", `"khí"` — trùng tên vật phẩm/địa danh ("Tụ Khí Đan"),
/// - `"tĩnh"` — "nơi đây yên **tĩnh**", `"thở"` — "**thở** dài",
/// - `"quán"` — "**quán** rượu", `"nhập"` — "**nhập** thành".
///
/// Những cụm cần chúng đã có trong [`PRACTICE_PHRASES`] dưới dạng hai âm tiết, an toàn hơn.
const PRACTICE_VERBS: &[&str] = &["tu", "luyện", "thiền", "tọa"];

/// Cụm nhiều âm tiết của hành động tu luyện.
///
/// `mentions_verb` tách câu theo ký tự không phải chữ nên **không bao giờ** khớp được
/// mục nhiều âm tiết; vì vậy các cụm này được so riêng theo dãy từ trên câu đã bỏ dấu.
/// Nhờ vậy "nhập định", "đả tọa", "vận khí"… hoạt động mà không phải thêm âm tiết đơn
/// quá rộng nghĩa vào [`PRACTICE_VERBS`].
///
/// Mọi mục **phải là hai âm tiết** và **không** được trùng cụm mô tả cảnh giới: `"luyen
/// khi"` bị loại vì "ta đang ở Luyện Khí tầng 3" là câu kể, không phải hành động.
const PRACTICE_PHRASES: &[&str] = &[
    "nhap dinh",
    "da toa",
    "toa thien",
    "thien dinh",
    "be quan",
    "van khi",
    "dieu tuc",
    "quan tuong",
    "tinh toa",
    "kho tu",
    "luyen cong",
    "hit tho",
];

/// Cụm nhiều âm tiết của hành động đột phá cảnh giới (F33).
///
/// Cùng lý do với [`PRACTICE_PHRASES`]: `mentions_verb` tách câu theo ký tự không phải
/// chữ nên cụm nhiều âm tiết phải so riêng trên câu đã bỏ dấu. Mọi mục **phải là hai âm
/// tiết** và **không** trùng cụm mô tả cảnh giới, để "Luyện Khí tầng 3" (câu kể) không
/// bị hiểu thành hành động.
const BREAKTHROUGH_PHRASES: &[&str] = &[
    "dot pha",
    "pha canh",
    "xung kich",
    "binh canh",
    "pha canh gioi",
    "dot pha canh gioi",
];

/// Câu có nói tới việc **cố đột phá** không (xem [`BREAKTHROUGH_PHRASES`]).
///
/// Chỉ so trên câu đã bỏ dấu: người chơi hay gõ "dot pha" và "đột phá" như nhau, và mọi
/// mục ở đây đều hai âm tiết nên rủi ro khớp nhầm thấp.
fn mentions_breakthrough(haystacks: &[String]) -> bool {
    haystacks.iter().any(|t| {
        let words: Vec<&str> = t
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        BREAKTHROUGH_PHRASES.iter().any(|phrase| {
            let needles: Vec<&str> = phrase.split(' ').collect();
            needles.len() <= words.len()
                && words
                    .windows(needles.len())
                    .any(|w| w.iter().copied().eq(needles.iter().copied()))
        })
    })
}

/// Câu có nói tới hành động tu luyện không (xem [`PRACTICE_VERBS`] + [`PRACTICE_PHRASES`]).
///
/// `verb_haystacks` giữ dấu (dùng cho âm tiết đơn để `tự` ≠ `tu`), `haystacks` đã bỏ dấu
/// (dùng cho cụm, để "nhập định" và "nhap dinh" cùng khớp).
fn mentions_practice(verb_haystacks: &[String], haystacks: &[String]) -> bool {
    if verb_haystacks
        .iter()
        .any(|t| mentions_verb(t, PRACTICE_VERBS))
    {
        return true;
    }
    haystacks.iter().any(|t| {
        let words: Vec<&str> = t
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        PRACTICE_PHRASES.iter().any(|phrase| {
            let needles: Vec<&str> = phrase.split(' ').collect();
            needles.len() <= words.len()
                && words
                    .windows(needles.len())
                    .any(|w| w.iter().copied().eq(needles.iter().copied()))
        })
    })
}

/// Từ đã gõ có dấu tiếng Việt khác với dạng bỏ dấu của chính nó không.
///
/// Dùng để chặn tầng so khớp **bỏ dấu** nuốt những từ đồng âm khác nghĩa. Đây là bộ
/// lọc `FOLDED_HOMOPHONE_OK` mà chú thích cũ đã nhắc tới nhưng chưa từng được viết.
///
/// Lỗi thật đo được (NHAT-KY 165): câu *"Ta tự đâm con dao găm vào ngực mình"* có từ
/// **`tự`** ("bản thân") bỏ dấu thành `tu` — trùng động từ tu luyện. Router vì thế
/// định tuyến một lượt **tự sát** thành `RoutedIntent::Practice`, Rust chạy
/// `resolve_practice` (0 ms, +10 tiến độ) và nuốt luôn ý định của người chơi; thanh
/// Sinh lực không nhúc nhích suốt 3 lần thử liên tiếp.
fn has_own_diacritics(word: &str) -> bool {
    let lower = word.to_lowercase();
    fold_for_match(&lower) != lower
}

/// So khớp một từ với danh sách động từ, trả `Option<u8>` = độ mạnh.
///
/// Độ mạnh `2` = khớp đúng cả dấu; `1` = chỉ khớp **sau khi bỏ dấu**, và chỉ được
/// phép khi từ người chơi gõ **không có dấu** (gõ nhanh kiểu `tu luyen`) — lúc đó
/// không có cách nào phân biệt, chấp nhận khớp. Từ **có dấu** mà khác dạng bỏ dấu
/// (`tự`, `tử`, `tư`) không bao giờ khớp động từ khác dấu: đó là từ đồng âm, không
/// phải cách gõ tắt.
fn match_verb(word: &str, verbs: &[&str]) -> Option<u8> {
    let lower = word.to_lowercase();
    if verbs.iter().any(|v| v.to_lowercase() == lower) {
        return Some(2);
    }
    if has_own_diacritics(&lower) {
        return None;
    }
    let folded = fold_for_match(&lower);
    verbs
        .iter()
        .any(|v| fold_for_match(v) == folded)
        .then_some(1)
}

/// Điểm khớp động từ của **một** chuỗi: `(độ mạnh, số từ khớp)`.
///
/// Cần phân biệt hai tầng vì bỏ dấu tiếng Việt tạo ra rất nhiều từ đồng âm khác
/// nghĩa: "Lý lão **đầu**" và "**đấu**" đều thành `dau`. Tầng đúng-dấu thắng tầng
/// bỏ-dấu. Tầng bỏ-dấu chỉ xét từ **không có dấu** (xem `match_verb`).
fn verb_score(text: &str, verbs: &[&str]) -> (u8, usize) {
    let mut strength = 0u8;
    let mut hits = 0usize;
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        match match_verb(word, verbs) {
            Some(2) => {
                strength = 2;
                hits += 1;
            }
            Some(_) => {
                strength = strength.max(1);
                hits += 1;
            }
            None => {}
        }
    }
    (strength, hits)
}

fn best_verb_score(haystacks: &[String], verbs: &[&str]) -> (u8, usize) {
    haystacks
        .iter()
        .map(|t| verb_score(t, verbs))
        .fold((0u8, 0usize), |acc, cur| {
            if (cur.0, cur.1) > (acc.0, acc.1) {
                cur
            } else {
                acc
            }
        })
}

/// Khớp hành động vào một NPC duy nhất đang ở cùng địa điểm với người chơi: ưu tiên
/// động từ thù địch → tấn công; động từ thân thiện → tương tác. Nhiều NPC cùng khớp
/// thì cần làm rõ (NeedsSimulation) thay vì đoán.
fn route_npc_action(
    snapshot: &WorldSnapshot,
    haystacks: &[String],
    verb_haystacks: &[String],
) -> Option<RoutedIntent> {
    let player = snapshot.get_character(&snapshot.player_character_id)?;
    if player.location_id.as_str().is_empty() {
        return None;
    }
    let (hostile_strength, hostile_hits) = best_verb_score(verb_haystacks, HOSTILE_VERBS);
    let (friendly_strength, friendly_hits) = best_verb_score(verb_haystacks, FRIENDLY_VERBS);
    if hostile_hits == 0 && friendly_hits == 0 {
        return None;
    }
    // So sánh (độ mạnh, số từ khớp) thay vì "thù địch thắng tuyệt đối".
    // "Trò chuyện với Lý lão đầu" khớp thân thiện đúng dấu (mạnh 2, 2 từ) còn thù
    // địch chỉ khớp sau khi bỏ dấu ("đầu"→"đấu", mạnh 1) nên giờ ra `Interact`;
    // "Tấn công Lý lão đầu" có thù địch mạnh 2, 2 từ nên hoà và vẫn ra `Attack`.
    let wants_attack =
        hostile_hits > 0 && (hostile_strength, hostile_hits) >= (friendly_strength, friendly_hits);
    if !wants_attack && friendly_hits == 0 {
        return None;
    }
    let mut matches: BTreeSet<EntityId> = BTreeSet::new();
    for npc in snapshot.characters.values() {
        if npc.role != CharacterRole::Npc || npc.location_id != player.location_id {
            continue;
        }
        let name_hit = !npc.name.trim().is_empty()
            && haystacks
                .iter()
                .any(|t| t.contains(&fold_for_match(&npc.name)));
        let id_hit = haystacks.iter().any(|t| contains_token(t, npc.id.as_str()));
        if name_hit || id_hit {
            matches.insert(npc.id.clone());
        }
    }
    match matches.len() {
        1 => {
            let target = matches.into_iter().next().expect("one");
            Some(if wants_attack {
                RoutedIntent::Attack { target }
            } else {
                RoutedIntent::Interact { target }
            })
        }
        0 => {
            // Lỗi F29 (NHAT-KY 170): câu "Nhìn tên này thật đáng ghét, ta bèn giết hắn
            // rồi đi ra" có động từ thù địch nhưng **không nêu tên** NPC nào, nên router
            // trả `None` và lượt rơi xuống nhánh kể chuyện: người chơi giết người mà
            // không mất một điểm máu, không ai chết. Khi địa điểm chỉ có **đúng một**
            // NPC và câu có đại từ chỉ người ("hắn", "gã", "lão ta"…), đích là hiển
            // nhiên — không cần hỏi lại người chơi.
            let only_npc = single_npc_here(snapshot, player)?;
            if !mentions_person_pronoun(haystacks) {
                return None;
            }
            Some(if wants_attack {
                RoutedIntent::Attack { target: only_npc }
            } else {
                RoutedIntent::Interact { target: only_npc }
            })
        }
        _ if wants_attack => Some(RoutedIntent::NeedsSimulation {
            reason: "Văn bản khớp nhiều NPC, cần làm rõ mục tiêu tấn công".to_string(),
        }),
        _ => Some(RoutedIntent::NeedsSimulation {
            reason: "Văn bản khớp nhiều NPC, cần làm rõ người muốn trò chuyện".to_string(),
        }),
    }
}

/// NPC **duy nhất** đang ở cùng địa điểm với người chơi, nếu có đúng một.
///
/// Chỉ dùng để giải đích cho đại từ; hai NPC trở lên thì không đoán — trả `None` để
/// router rơi về nhánh kể chuyện như trước.
fn single_npc_here(snapshot: &WorldSnapshot, player: &Character) -> Option<EntityId> {
    let mut found: Option<EntityId> = None;
    for npc in snapshot.characters.values() {
        if npc.role != CharacterRole::Npc
            || npc.location_id != player.location_id
            || npc.actual_life_state == ActualLifeState::Dead
        {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(npc.id.clone());
    }
    found
}

/// Đại từ / cụm chỉ **một người** đã nhắc trước đó ("hắn", "gã", "lão già này"…).
///
/// Chỉ xét trên văn bản đã bỏ dấu và so theo **từ nguyên vẹn**, nên "hắn" không khớp
/// trong "hắn ta" hai lần hay trong một từ dài hơn. Cố ý **không** có `"nó"`, `"y"`,
/// `"ả"`: quá ngắn/dễ trùng từ khác ("nó" còn dùng cho đồ vật, "y" trùng "y phục").
fn mentions_person_pronoun(haystacks: &[String]) -> bool {
    const PERSON_PRONOUNS: &[&str] = &["han", "ga", "lao", "mu", "ong", "ba", "anh", "chi"];
    haystacks.iter().any(|t| {
        t.split(|c: char| !c.is_alphanumeric())
            .any(|w| PERSON_PRONOUNS.contains(&w))
    })
}

/// Văn bản có chứa **một từ đứng riêng** khớp danh sách động từ không.
///
/// Dùng `match_verb` chứ không tự bỏ dấu: từ có dấu khác dạng bỏ dấu (`tự`, `tử`,
/// `muối`) là từ đồng âm chứ không phải cách gõ tắt, nên không được khớp động từ
/// (`tự` ≠ `tu`; xem `has_own_diacritics`).
fn mentions_verb(text: &str, verbs: &[&str]) -> bool {
    // NHAT-KY 114: phải fold **cả hai vế**. Trước đây chỉ fold từ trong câu nên
    // `verbs` có dấu ("nhận", "nhiệm") không bao giờ khớp "nhan"/"nhiem".
    text.split(|c: char| !c.is_alphanumeric())
        .any(|w| match_verb(w, verbs).is_some())
}

/// Số lượng trong câu ("mua 3 bình", "bán hai viên"). Mặc định 1.
fn parse_quantity(haystacks: &[String]) -> u32 {
    for t in haystacks {
        for word in t.split(|c: char| !c.is_alphanumeric()) {
            if let Ok(n) = word.parse::<u32>()
                && n > 0
            {
                return n.min(99);
            }
            let n = match word {
                "một" => 1,
                "hai" => 2,
                "ba" => 3,
                "bốn" => 4,
                "năm" => 5,
                _ => continue,
            };
            return n;
        }
    }
    1
}

/// Token id so khớp trên ranh giới từ (tránh `loc_a` khớp trong `loc_abc`).
fn contains_token(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let before_ok = abs == 0
            || !haystack[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
        let after = abs + needle.len();
        let after_ok = after == haystack.len()
            || !haystack[after..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::action::{SegmentKind, SegmentOrigin};
    use crate::domain::character::{
        ActualLifeState, Character, CharacterRole, CharacterStats, CultivationStage,
    };
    use crate::domain::ids::{EntityId, Revision, SaveId};
    use crate::domain::world::{Location, LocationEdge, WorldSnapshot};
    use std::collections::BTreeMap;

    fn item(id: &str) -> ItemDefId {
        ItemDefId::new(id).unwrap()
    }

    fn snap() -> WorldSnapshot {
        let player = EntityId::new("player_1").unwrap();
        let mut characters = BTreeMap::new();
        characters.insert(
            player.clone(),
            Character {
                id: player.clone(),
                name: "Lâm Phong".to_string(),
                role: CharacterRole::Player,
                age_at_creation: Some(18),
                birth_game_time_ms: Some(0),
                actual_life_state: ActualLifeState::Alive,
                location_id: LocationId::new("loc_gate").unwrap(),
                level: 1,
                cultivation: CultivationStage {
                    realm_id: "qi".into(),
                    realm_name: "Luyện Khí".into(),
                    stage: 1,
                },
                stats: CharacterStats {
                    hp: 10,
                    max_hp: 10,
                    qi: 5,
                    max_qi: 5,
                    stamina: 5,
                    max_stamina: 5,
                    attack: 1,
                    defense: 1,
                    accuracy: 80,
                    evasion: 5,
                    cultivation_progress: 0,
                    strength: 0,
                    agility: 0,
                    vitality: 0,
                    energy: 0,
                    unspent_points: 0,
                },
                status_effects: BTreeMap::new(),
                is_heaven_enemy: false,
            },
        );
        let mut locations = BTreeMap::new();
        for (id, name) in [
            ("loc_gate", "Sơn Môn"),
            ("loc_courtyard", "Sân Ngoài"),
            ("loc_forest", "Rừng Sau Núi"),
        ] {
            let lid = LocationId::new(id).unwrap();
            locations.insert(
                lid.clone(),
                Location {
                    id: lid,
                    name: name.to_string(),
                    description: String::new(),
                    danger_level: 0,
                },
            );
        }
        let gate = LocationId::new("loc_gate").unwrap();
        let courtyard = LocationId::new("loc_courtyard").unwrap();
        let forest = LocationId::new("loc_forest").unwrap();
        let edges = vec![
            LocationEdge {
                from: gate.clone(),
                to: courtyard.clone(),
                travel_time_ms: 1000,
                is_bidirectional: true,
                description: None,
            },
            LocationEdge {
                from: courtyard,
                to: forest,
                travel_time_ms: 1000,
                is_bidirectional: true,
                description: None,
            },
        ];
        WorldSnapshot {
            save_id: SaveId::new("save_1").unwrap(),
            revision: Revision::new(1),
            requested_revision: Revision::new(1),
            turn_counter: 0,
            game_time_ms: 0,
            world_seed: 0,
            player_character_id: player,
            characters,
            locations,
            edges,
            documents: BTreeMap::new(),
            inventory: BTreeMap::new(),
            wallet: BTreeMap::new(),
            relationships: Vec::new(),
            quests: Vec::new(),
        }
    }

    fn tables<'a>(
        names: &'a [(ItemDefId, String)],
        owned: &'a [ItemDefId],
        buy: &'a [(String, ItemDefId)],
        sell: &'a [(String, ItemDefId)],
    ) -> RoutingTables<'a> {
        RoutingTables {
            item_names: names,
            items_in_inventory: owned,
            buy_offers_here: buy,
            sell_offers_here: sell,
            quests_here: &[],
        }
    }

    #[test]
    fn quest_verbs_match_with_and_without_diacritics() {
        // NHAT-KY 114: `mentions_verb` từng fold từ trong câu nhưng KHÔNG fold danh
        // sách động từ, nên "nhận"/"nhiệm" (có dấu) không bao giờ khớp sau khi fold.
        // Hậu quả thật: lượt "Nhận nhiệm vụ …" rơi xuống route_move rồi NeedsSimulation.
        let s = snap();
        let empty: Vec<ItemDefId> = vec![];
        let no_names: Vec<(ItemDefId, String)> = vec![];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let quests = vec![(
            "quest_son_mon_thu_thach".to_string(),
            "Thử thách Sơn Môn".to_string(),
            QuestState::NotStarted,
        )];
        let t = RoutingTables {
            item_names: &no_names,
            items_in_inventory: &empty,
            buy_offers_here: &offs,
            sell_offers_here: &offs,
            quests_here: &quests,
        };
        let accept = RoutedIntent::Quest(QuestAction::Accept {
            quest_id: "quest_son_mon_thu_thach".to_string(),
        });
        for text in [
            "Nhận nhiệm vụ Thử thách Sơn Môn",
            "nhan nhiem vu Thu thach Son Mon",
            "NHẬN NHIỆM VỤ THỬ THÁCH SƠN MÔN",
        ] {
            assert_eq!(
                route_player_intent(&s, &t, &[], text),
                accept,
                "{text} phải route sang Quest::Accept"
            );
        }
    }

    #[test]
    fn routes_by_location_name() {
        let s = snap();
        let empty: Vec<ItemDefId> = vec![];
        let no_names: Vec<(ItemDefId, String)> = vec![];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&no_names, &empty, &offs, &offs);
        assert_eq!(
            route_player_intent(&s, &t, &[], "Ta đi ra sân ngoài xem thử"),
            RoutedIntent::Move {
                to_location: LocationId::new("loc_courtyard").unwrap()
            }
        );
    }

    #[test]
    fn unreachable_location_requires_simulation() {
        let s = snap();
        let empty: Vec<ItemDefId> = vec![];
        let no_names: Vec<(ItemDefId, String)> = vec![];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&no_names, &empty, &offs, &offs);
        // Rừng không kề Sơn Môn (đi qua Sân Ngoài) → không phải đích di chuyển một bước.
        assert!(matches!(
            route_player_intent(&s, &t, &[], "move to loc_forest"),
            RoutedIntent::NeedsSimulation { .. }
        ));
    }

    #[test]
    fn unaccented_input_still_routes_to_location() {
        // NHAT-KY 114: người chơi gõ không dấu vẫn phải tới được đích kề.
        // Nhân vật test đứng ở `loc_gate` (Sơn Môn) → đích kề duy nhất là Sân Ngoài.
        let s = snap();
        let empty: Vec<ItemDefId> = vec![];
        let no_names: Vec<(ItemDefId, String)> = vec![];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&no_names, &empty, &offs, &offs);
        for text in [
            "Di toi San Ngoai",
            "di toi san ngoai",
            "Đi tới Sân Ngoài",
            "ĐI TỚI SÂN NGOÀI",
        ] {
            assert_eq!(
                route_player_intent(&s, &t, &[], text),
                RoutedIntent::Move {
                    to_location: LocationId::new("loc_courtyard").unwrap()
                },
                "{text} phải route được sang loc_courtyard"
            );
        }
    }

    #[test]
    fn fold_for_match_strips_vietnamese_diacritics() {
        assert_eq!(super::fold_for_match("Hắc Lâm"), "hac lam");
        assert_eq!(super::fold_for_match("Đi tới Hắc Lâm."), "di toi hac lam.");
        assert_eq!(super::fold_for_match("Luyện Khí"), "luyen khi");
        assert_eq!(super::fold_for_match("LÝ LÃO ĐẦU"), "ly lao dau");
        assert_eq!(super::fold_for_match("Tĩnh Tâm Quyết"), "tinh tam quyet");
        assert_eq!(super::fold_for_match("luyen khi"), "luyen khi");
    }

    /// Dựng snapshot có một NPC tên "Lý lão đầu" đứng cùng địa điểm người chơi.
    fn snap_with_elder() -> WorldSnapshot {
        let mut s = snap();
        let npc = EntityId::new("npc_1").unwrap();
        s.characters.insert(
            npc.clone(),
            Character {
                id: npc,
                name: "Lý lão đầu".to_string(),
                role: CharacterRole::Npc,
                age_at_creation: Some(70),
                birth_game_time_ms: Some(0),
                actual_life_state: ActualLifeState::Alive,
                location_id: LocationId::new("loc_gate").unwrap(),
                level: 1,
                cultivation: CultivationStage {
                    realm_id: "qi".into(),
                    realm_name: "Luyện Khí".into(),
                    stage: 1,
                },
                stats: CharacterStats {
                    hp: 10,
                    max_hp: 10,
                    qi: 0,
                    max_qi: 0,
                    stamina: 5,
                    max_stamina: 5,
                    attack: 1,
                    defense: 1,
                    accuracy: 80,
                    evasion: 5,
                    cultivation_progress: 0,
                    strength: 0,
                    agility: 0,
                    vitality: 0,
                    energy: 0,
                    unspent_points: 0,
                },
                status_effects: BTreeMap::new(),
                is_heaven_enemy: false,
            },
        );
        s
    }

    #[test]
    fn chatting_with_elder_does_not_route_to_attack() {
        // Lỗi thật gặp khi test GUI: "Trò chuyện với Lý lão đầu." bị định tuyến thành
        // TẤN CÔNG, vì bỏ dấu thì "đầu" == "đấu" và HOSTILE_VERBS thắng tuyệt đối.
        // AI nhận plan `attack` rồi viết cảnh Lâm Phong vung tay đánh lão — sai hẳn ý
        // người chơi. Tầng khớp-đúng-dấu phải thắng tầng khớp-bỏ-dấu.
        let s = snap_with_elder();
        let empty: Vec<ItemDefId> = vec![];
        let no_names: Vec<(ItemDefId, String)> = vec![];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&no_names, &empty, &offs, &offs);
        let target = EntityId::new("npc_1").unwrap();
        for text in [
            "Trò chuyện với Lý lão đầu.",
            "trò chuyện với lý lão đầu",
            "Hỏi thăm Lý lão đầu",
            "Chào hỏi Lý lão đầu",
        ] {
            assert_eq!(
                route_player_intent(&s, &t, &[], text),
                RoutedIntent::Interact {
                    target: target.clone()
                },
                "{text} phải là trò chuyện, không phải tấn công"
            );
        }
    }

    #[test]
    fn attacking_elder_still_routes_to_attack() {
        // Mặt còn lại của cùng lỗi: sửa xong không được làm mất đường tấn công.
        let s = snap_with_elder();
        let empty: Vec<ItemDefId> = vec![];
        let no_names: Vec<(ItemDefId, String)> = vec![];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&no_names, &empty, &offs, &offs);
        let target = EntityId::new("npc_1").unwrap();
        for text in [
            "Tấn công Lý lão đầu",
            "tan cong Ly lao dau",
            "Đánh Lý lão đầu",
            "Giết Lý lão đầu",
        ] {
            assert_eq!(
                route_player_intent(&s, &t, &[], text),
                RoutedIntent::Attack {
                    target: target.clone()
                },
                "{text} phải là tấn công"
            );
        }
    }

    #[test]
    fn current_location_is_not_a_move_target() {
        let s = snap();
        let empty: Vec<ItemDefId> = vec![];
        let no_names: Vec<(ItemDefId, String)> = vec![];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&no_names, &empty, &offs, &offs);
        assert!(matches!(
            route_player_intent(&s, &t, &[], "Ở lại sơn môn"),
            RoutedIntent::NeedsSimulation { .. }
        ));
    }

    #[test]
    fn uses_segment_text() {
        let s = snap();
        let empty: Vec<ItemDefId> = vec![];
        let no_names: Vec<(ItemDefId, String)> = vec![];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&no_names, &empty, &offs, &offs);
        let seg = InputSegment {
            id: "seg1".into(),
            kind: SegmentKind::Action,
            actor_id: None,
            target_ids: vec![],
            channel: None,
            text: "bước ra sân ngoài".into(),
            origin: SegmentOrigin::UserTagged,
        };
        assert_eq!(
            route_player_intent(&s, &t, &[seg], ""),
            RoutedIntent::Move {
                to_location: LocationId::new("loc_courtyard").unwrap()
            }
        );
    }

    #[test]
    fn owns_item_routes_use_item() {
        let s = snap();
        let names = [(item("item_hoi_linh_dan"), "Hồi Linh Đan".to_string())];
        let owned = [item("item_hoi_linh_dan")];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&names, &owned, &offs, &offs);
        assert_eq!(
            route_player_intent(&s, &t, &[], "dùng hồi linh đan"),
            RoutedIntent::UseItem {
                item: item("item_hoi_linh_dan")
            }
        );
    }

    #[test]
    fn item_with_tu_syllable_is_used_not_cultivated() {
        // "Tụ Khí Đan" chứa âm tiết "tu" — trước NHAT-KY 133 nhánh tu luyện đứng trước
        // nên câu này bị nuốt thành `Practice`, người chơi không bao giờ uống được đan.
        let s = snap();
        let names = [(item("item_tu_khi_dan"), "Tụ Khí Đan".to_string())];
        let owned = [item("item_tu_khi_dan")];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&names, &owned, &offs, &offs);
        assert_eq!(
            route_player_intent(&s, &t, &[], "Dùng Tụ Khí Đan"),
            RoutedIntent::UseItem {
                item: item("item_tu_khi_dan")
            }
        );
        assert_eq!(
            route_player_intent(&s, &t, &[], "dung tu khi dan"),
            RoutedIntent::UseItem {
                item: item("item_tu_khi_dan")
            }
        );
    }

    #[test]
    fn plain_cultivation_still_routes_to_practice() {
        // Đảo thứ tự không được làm mất đường tu luyện: không có vật phẩm nào khớp thì
        // "ta ngồi tu luyện" vẫn phải là `Practice`.
        let s = snap();
        let names = [(item("item_tu_khi_dan"), "Tụ Khí Đan".to_string())];
        let owned = [item("item_tu_khi_dan")];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&names, &owned, &offs, &offs);
        assert_eq!(
            route_player_intent(&s, &t, &[], "ta ngồi tu luyện"),
            RoutedIntent::Practice
        );
    }

    #[test]
    fn undiacritized_cultivation_still_routes_to_practice() {
        // Người chơi gõ nhanh không dấu vẫn phải tu luyện được: khi từ gõ vào **không
        // có dấu**, không có cách nào phân biệt "tu" với "tự", nên chấp nhận khớp.
        let s = snap();
        let names = [(item("item_tu_khi_dan"), "Tụ Khí Đan".to_string())];
        let owned = [item("item_tu_khi_dan")];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&names, &owned, &offs, &offs);
        assert_eq!(
            route_player_intent(&s, &t, &[], "ta ngoi tu luyen"),
            RoutedIntent::Practice
        );
    }

    /// F26: trước đây chỉ đúng hai từ `tu`/`luyện` hoạt động, nên "ngồi thiền", "đả tọa",
    /// "nhập định"… đều rơi vào `NeedsSimulation` và người chơi phải duyệt kế hoạch tay.
    #[test]
    fn widened_practice_verbs_all_route_to_practice() {
        let s = snap();
        let t = tables(&[], &[], &[], &[]);
        for text in [
            "ta ngồi thiền",
            "ta đả tọa trong hang",
            "nhập định một canh giờ",
            "vận khí một vòng",
            "điều tức dưới gốc tùng",
            "ta tọa thiền",
            "Ta luyện công",
            "ta hit tho sau tran chien",
        ] {
            assert_eq!(
                route_player_intent(&s, &t, &[], text),
                RoutedIntent::Practice,
                "{text} phải là Practice"
            );
        }
    }

    /// Âm tiết **không** được thêm vào bảng tu luyện vì chúng khớp cả câu đời thường.
    #[test]
    fn ambiguous_syllables_are_not_practice_verbs() {
        let s = snap();
        let t = tables(&[], &[], &[], &[]);
        for text in [
            "ta định đi ra cổng",
            "nơi đây yên tĩnh quá",
            "ta thở dài một hơi",
            "ta vào quán rượu",
            "ta nhập thành",
            "Tụ Khí Phong ở phía bắc",
        ] {
            assert!(
                !matches!(
                    route_player_intent(&s, &t, &[], text),
                    RoutedIntent::Practice
                ),
                "{text} không được coi là tu luyện"
            );
        }
    }

    /// Đánh đổi đã biết: `luyện` là một trong hai động từ gốc nên **không** thể loại bỏ,
    /// và nó cũng xuất hiện trong tên cảnh giới. Câu kể "Luyện Khí tầng 3" vì thế vẫn bị
    /// hiểu là luyện tập — chấp nhận được vì đó là câu rất hiếm khi người chơi gõ, còn cái
    /// giá của việc bỏ `luyện` là mất toàn bộ đường tu luyện cũ.
    #[test]
    fn realm_name_reuse_of_luyen_is_a_known_accepted_tradeoff() {
        let s = snap();
        let t = tables(&[], &[], &[], &[]);
        assert_eq!(
            route_player_intent(&s, &t, &[], "Luyện Khí tầng 3"),
            RoutedIntent::Practice
        );
    }

    /// NHAT-KY 165: `tự` ("bản thân") bỏ dấu thành `tu` nên từng bị định tuyến thành
    /// tu luyện, nuốt mất lượt tự sát của người chơi. Thanh Sinh lực đứng im 3 lần.
    #[test]
    fn self_harm_is_not_routed_to_practice() {
        let s = snap();
        let t = tables(&[], &[], &[], &[]);
        for text in [
            "Ta tự đâm con dao găm vào ngực mình.",
            "ta tự sát",
            "Ta rút kiếm tự vẫn tại chỗ",
            "tự tử",
        ] {
            // Không có đích tất định ⇒ phải để AI mô phỏng, KHÔNG được là Practice.
            assert!(
                matches!(
                    route_player_intent(&s, &t, &[], text),
                    RoutedIntent::NeedsSimulation { .. }
                ),
                "{text} phải là NeedsSimulation"
            );
        }
    }

    /// F33: trước bản này router **không có** đường nào trả `attempt_breakthrough`.
    /// Gõ "đột phá" rơi xuống `route_move`, không khớp địa điểm nào, nên thành
    /// `NeedsSimulation` — người chơi đọc một tràng văn mà cảnh giới không nhúc nhích,
    /// và lần nào cũng phải duyệt kế hoạch tay.
    #[test]
    fn breakthrough_phrases_route_to_breakthrough() {
        let s = snap();
        let t = tables(&[], &[], &[], &[]);
        for text in [
            "Ta đột phá cảnh giới",
            "ta dot pha len truc co",
            "Ta xung kích bình cảnh",
            "phá cảnh ngay bây giờ",
            "ĐỘT PHÁ!",
        ] {
            assert_eq!(
                route_player_intent(&s, &t, &[], text),
                RoutedIntent::Breakthrough,
                "{text} phải là Breakthrough"
            );
        }
    }

    /// Đột phá thắng tu luyện khi câu chứa cả hai, vì đó mới là điều người chơi muốn.
    #[test]
    fn breakthrough_wins_over_practice_in_the_same_sentence() {
        let s = snap();
        let t = tables(&[], &[], &[], &[]);
        assert_eq!(
            route_player_intent(&s, &t, &[], "ta ngồi thiền để đột phá"),
            RoutedIntent::Breakthrough
        );
    }

    /// Tên cảnh giới trong câu kể không được biến thành hành động đột phá.
    #[test]
    fn realm_names_are_not_breakthrough_attempts() {
        let s = snap();
        let t = tables(&[], &[], &[], &[]);
        for text in [
            "Ta đang ở Luyện Khí tầng 3",
            "Truc Co la canh gioi tiep theo",
        ] {
            assert!(
                !matches!(
                    route_player_intent(&s, &t, &[], text),
                    RoutedIntent::Breakthrough
                ),
                "{text} không phải lệnh đột phá"
            );
        }
    }

    /// Plan node do router đề xuất phải mang đúng tag hợp lệ của `ActionIntent`.
    #[test]
    fn breakthrough_suggests_the_wire_tag_the_executor_knows() {
        assert_eq!(
            RoutedIntent::Breakthrough.suggested_plan_intent(),
            Some(serde_json::json!({"type": "attempt_breakthrough"}))
        );
    }

    #[test]
    fn match_verb_rejects_diacritic_homophones() {
        // Tầng bỏ-dấu chỉ dành cho từ **không dấu**.
        assert_eq!(super::match_verb("tu", &["tu", "luyện"]), Some(2));
        assert_eq!(super::match_verb("luyện", &["tu", "luyện"]), Some(2));
        assert_eq!(super::match_verb("tự", &["tu", "luyện"]), None);
        assert_eq!(super::match_verb("tử", &["tu", "luyện"]), None);
        assert_eq!(super::match_verb("tư", &["tu", "luyện"]), None);
        assert_eq!(super::match_verb("luyen", &["tu", "luyện"]), Some(1));
        assert_eq!(super::match_verb("muối", &["mua"]), None);
        assert_eq!(super::match_verb("mua", &["mua"]), Some(2));
    }

    #[test]
    fn buying_parses_offer_and_quantity() {
        let s = snap();
        let names = [(item("item_tu_khi_dan"), "Tụ Khí Đan".to_string())];
        let owned: Vec<ItemDefId> = vec![];
        let buy = [("offer_shop_1".to_string(), item("item_tu_khi_dan"))];
        let sell: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&names, &owned, &buy, &sell);
        assert_eq!(
            route_player_intent(&s, &t, &[], "mua 3 tụ khí đan"),
            RoutedIntent::Buy {
                offer: "offer_shop_1".to_string(),
                quantity: 3
            }
        );
        assert!(matches!(
            route_player_intent(&s, &t, &[], "bán hồi linh đan"),
            RoutedIntent::NeedsSimulation { .. } | RoutedIntent::Move { .. }
        ));
    }

    #[test]
    fn token_boundaries_prevent_false_ids() {
        assert!(!contains_token("loc_forest_road", "loc_forest"));
        assert!(contains_token("go loc_forest now", "loc_forest"));
    }

    #[test]
    fn free_form_opening_chat_requires_simulation_with_honest_reason() {
        // Lỗi thật (bug 3 của người chơi): lượt đầu "xin chào" bị router đẩy sang nhánh
        // di chuyển, rồi thông điệp lỗi nói "Không xác định được đích di chuyển kề vị trí
        // hiện tại" — sai hẳn ý người chơi (họ chào, không đi đâu). Router vẫn phải trả
        // `NeedsSimulation` (không có thao tác tất định) nhưng lý do phải trung thực.
        let s = snap();
        let empty: Vec<ItemDefId> = vec![];
        let no_names: Vec<(ItemDefId, String)> = vec![];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&no_names, &empty, &offs, &offs);
        for text in ["xin chào", "Xin chào!", "ta nhìn quanh"] {
            match route_player_intent(&s, &t, &[], text) {
                RoutedIntent::NeedsSimulation { reason } => {
                    assert!(
                        !reason.contains("đích di chuyển"),
                        "\"{text}\" không phải ý định di chuyển, lý do không được nói về \
                         đích di chuyển: {reason}"
                    );
                }
                other => panic!("\"{text}\" phải là NeedsSimulation, nhận {other:?}"),
            }
        }
    }

    #[test]
    fn violence_with_a_pronoun_resolves_to_the_only_npc_here() {
        // Lỗi F29 (NHAT-KY 170): "giết hắn rồi đi ra" — câu thật của người chơi ở lượt
        // rev 34. Trước bản sửa, router đòi **tên hoặc id NPC** phải xuất hiện trong câu
        // nên trả `None`; lượt rơi xuống nhánh kể chuyện, người chơi giết người mà không
        // mất máu, không ai chết. Ở đây chỉ có **một** NPC cùng địa điểm nên đích là
        // hiển nhiên: phải ra `Attack` ngay.
        let s = snap_with_elder();
        let empty: Vec<ItemDefId> = vec![];
        let no_names: Vec<(ItemDefId, String)> = vec![];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&no_names, &empty, &offs, &offs);
        let text = "Nhìn tên này thật đáng gét, ta bèn giết hắn rồi đi ra";
        assert_eq!(
            route_player_intent(&s, &t, &[], text),
            RoutedIntent::Attack {
                target: EntityId::new("npc_1").unwrap()
            },
            "một NPC duy nhất + đại từ 'hắn' phải resolve thành Attack"
        );
    }

    #[test]
    fn violence_with_pronoun_and_several_npcs_requires_simulation() {
        // Không đoán khi có từ hai NPC trở lên: giết nhầm người là hệ quả không lấy lại
        // được, nên để AI hỏi lại thay vì chọn hộ.
        let mut s = snap_with_elder();
        let mut second = s
            .characters
            .get(&EntityId::new("npc_1").unwrap())
            .unwrap()
            .clone();
        let second_id = EntityId::new("npc_2").unwrap();
        second.id = second_id.clone();
        second.name = "Vương nhị".to_string();
        s.characters.insert(second_id, second);
        let empty: Vec<ItemDefId> = vec![];
        let no_names: Vec<(ItemDefId, String)> = vec![];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&no_names, &empty, &offs, &offs);
        match route_player_intent(&s, &t, &[], "Ta bèn giết hắn rồi đi ra") {
            RoutedIntent::NeedsSimulation { reason } => {
                assert!(!reason.is_empty(), "phải nêu lý do cần làm rõ mục tiêu")
            }
            other => panic!("hai NPC thì phải NeedsSimulation, nhận {other:?}"),
        }
    }

    #[test]
    fn violence_without_any_pronoun_stays_undetermined() {
        // Có động từ địch ý nhưng không nêu tên, không có đại từ chỉ người ⇒ không được
        // tự chọn NPC. "Đánh một chiêu" không nói ai.
        let s = snap_with_elder();
        let empty: Vec<ItemDefId> = vec![];
        let no_names: Vec<(ItemDefId, String)> = vec![];
        let offs: Vec<(String, ItemDefId)> = vec![];
        let t = tables(&no_names, &empty, &offs, &offs);
        match route_player_intent(&s, &t, &[], "Ta vung tay đánh một chiêu") {
            RoutedIntent::NeedsSimulation { .. } => {}
            other => panic!("không có đích thì phải NeedsSimulation, nhận {other:?}"),
        }
    }
}
