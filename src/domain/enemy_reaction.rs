//! Cảm nhận và phản ứng của địch (`T64`, `.plan/17`, `.plan/26`).
//!
//! Hai bất biến cốt tử được cài ở đây:
//! 1. **Địch không toàn tri** — nó chỉ hành động khi có ít nhất một cảm nhận đã
//!    xảy ra (`at_game_time_ms <= now`). Cảm nhận đến từ tương lai bị bỏ hoàn toàn,
//!    và mỗi kênh có trần tin cậy riêng (nghe kể lại không bao giờ bằng tự mắt thấy).
//! 2. **Địch không đứng đợi hết plan của người chơi** — phản ứng luôn được lên lịch
//!    đúng `now_game_time_ms`; không có nhánh nào trả về mốc cuối của plan/diễn tiến.
//!
//! Tệp là logic thuần: 0 I/O, 0 GUI, không đọc đồng hồ hệ thống, không tạo nguồn RNG.
//! Cùng một input luôn cho cùng một quyết định, bất kể thứ tự phần tử trong
//! `perceptions`, nên save tải lại sau nhiều ngày vẫn ra đúng hành vi cũ.

use serde::{Deserialize, Serialize};

/// Phiên bản chính sách phản ứng. Tăng khi ngưỡng/trần tin cậy đổi nghĩa.
pub const ENEMY_REACTION_POLICY_VERSION: &str = "enemy_reaction_v1";

/// Cảm nhận cũ hơn mốc này bắt đầu mất tin cậy (tính theo thời gian **trong truyện**).
pub const STALE_AFTER_MS: i64 = 3_000;

/// Mỗi cửa sổ [`STALE_AFTER_MS`] vượt mốc cũ trừ thêm chừng này điểm tin cậy.
const DECAY_POINTS_PER_STALE_WINDOW: i64 = 20;

/// Sĩ khí bằng hoặc dưới mức này thì địch hoảng và rút lui.
const MORALE_RETREAT_MAX: u8 = 20;

/// Sĩ khí từ mức này trở lên thì địch đủ hung hãn để ra đòn ngay.
const MORALE_STRIKE_MIN: u8 = 50;

/// Kênh mà địch có thể biết được chuyện đang xảy ra ở tick này.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PerceptionChannel {
    /// Nhìn thấy trực tiếp người chơi (cùng vùng, không bị che khuất).
    Sight,
    /// Nghe thấy động tĩnh (tiếng bước, giao chiến) nhưng không thấy.
    Hearing,
    /// Được kẻ khác kể lại — có thể cũ, có thể sai.
    Report,
}

impl PerceptionChannel {
    pub const ALL: [Self; 3] = [Self::Sight, Self::Hearing, Self::Report];

    /// Khóa lưu trữ ổn định.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sight => "sight",
            Self::Hearing => "hearing",
            Self::Report => "report",
        }
    }

    /// Nhãn tiếng Việt cho nhật ký/UI.
    pub fn label_vi(self) -> &'static str {
        match self {
            Self::Sight => "Nhìn thấy trực tiếp",
            Self::Hearing => "Nghe thấy tiếng",
            Self::Report => "Nghe người khác kể",
        }
    }

    /// Chỉ tự mắt thấy mới đủ căn cứ chặn đường/ra đòn; nghe và nghe kể lại thì không.
    pub fn allows_intercept(self) -> bool {
        matches!(self, Self::Sight)
    }

    /// Ưu tiên khi chọn bằng chứng mạnh nhất: mắt thấy > tai nghe > nghe kể.
    fn evidence_rank(self) -> u8 {
        match self {
            Self::Sight => 2,
            Self::Hearing => 1,
            Self::Report => 0,
        }
    }
}

/// Một điều địch đã cảm nhận được.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Perception {
    pub channel: PerceptionChannel,
    /// Mốc thời gian truyện (ms) lúc cảm nhận xảy ra.
    pub at_game_time_ms: i64,
    /// `true` khi cảm nhận nói về vị trí **hiện tại** của người chơi.
    pub player_visible: bool,
    /// Độ tin cậy thô 0..=100; kênh nghe/nghe kể bị chặn trần thấp hơn.
    pub confidence: u8,
}

/// Việc địch quyết làm ngay tại tick này.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReactionKind {
    /// Không làm gì — địch thật sự không biết gì.
    Idle,
    /// Quay sang nhìn/dò tìm — rẻ, chưa cam kết.
    Search,
    /// Lao tới chặn đường người chơi.
    Intercept,
    /// Ra đòn ngay.
    Strike,
    /// Bỏ chạy.
    Retreat,
}

impl ReactionKind {
    pub const ALL: [Self; 5] = [
        Self::Idle,
        Self::Search,
        Self::Intercept,
        Self::Strike,
        Self::Retreat,
    ];

    /// Khóa lưu trữ ổn định.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Search => "search",
            Self::Intercept => "intercept",
            Self::Strike => "strike",
            Self::Retreat => "retreat",
        }
    }

    /// Nhãn tiếng Việt cho nhật ký/UI.
    pub fn label_vi(self) -> &'static str {
        match self {
            Self::Idle => "Không phản ứng",
            Self::Search => "Dò tìm",
            Self::Intercept => "Chặn đường",
            Self::Strike => "Ra đòn ngay",
            Self::Retreat => "Rút lui",
        }
    }

    /// Phản ứng không phụ thuộc bước nào trong plan tương lai nên thi hành được ngay.
    /// Chỉ `Idle` là không hành động.
    pub fn is_immediate(self) -> bool {
        !matches!(self, Self::Idle)
    }
}

/// Đầu vào thuần cho một lần quyết định của một địch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnemyReactionInput<'a> {
    pub enemy_id: &'a str,
    pub now_game_time_ms: i64,
    /// Có thể đã sắp xếp hoặc chưa — engine tự sắp bên trong.
    pub perceptions: &'a [Perception],
    /// Hồi chiêu hành động (ms); `<= 0` nghĩa là sẵn sàng.
    pub cooldown_ms: i64,
    /// Sĩ khí 0..=100; thấp thì thiên về rút lui.
    pub morale: u8,
    /// `true` khi địch không có vũ khí/phương tiện để ra đòn.
    pub unarmed: bool,
}

/// Quyết định của một địch trong một tick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnemyReaction {
    pub enemy_id: String,
    pub kind: ReactionKind,
    /// Mốc lên lịch của phản ứng (ms thời gian truyện). **Không bao giờ** chờ phần
    /// còn lại của plan người chơi.
    pub fire_at_game_time_ms: i64,
    /// Tin cậy thực dùng, sau khi chặn trần kênh và trừ do cũ.
    pub effective_confidence: u8,
    /// `true` khi phản ứng dựa trên `Report` — nguồn có thể sai.
    pub based_on_hearsay: bool,
}

/// Trần tin cậy theo kênh: nghe và nghe kể lại không bao giờ đạt 100.
pub fn confidence_cap(channel: PerceptionChannel) -> u8 {
    match channel {
        PerceptionChannel::Sight => 100,
        PerceptionChannel::Hearing => 70,
        PerceptionChannel::Report => 50,
    }
}

/// Tin cậy thực của một cảm nhận tại `now_game_time_ms`: chặn trần kênh rồi trừ dần
/// theo tuổi. Cảm nhận ở tương lai coi như chưa xảy ra nên trả 0.
pub fn effective_confidence(perception: &Perception, now_game_time_ms: i64) -> u8 {
    if perception.at_game_time_ms > now_game_time_ms {
        return 0;
    }

    let raw = perception
        .confidence
        .min(confidence_cap(perception.channel)) as i64;
    let age_ms = now_game_time_ms.saturating_sub(perception.at_game_time_ms);
    let beyond_stale = age_ms.saturating_sub(STALE_AFTER_MS);
    if beyond_stale <= 0 {
        return raw.max(0) as u8;
    }

    // Chia tách phần nguyên/dư để không tràn i64 với mốc thời gian rất lớn.
    let mut steps = beyond_stale / STALE_AFTER_MS;
    if beyond_stale % STALE_AFTER_MS != 0 {
        steps += 1;
    }
    let lost = steps.saturating_mul(DECAY_POINTS_PER_STALE_WINDOW);
    raw.saturating_sub(lost).max(0) as u8
}

/// `true` khi địch có ít nhất một cảm nhận còn giá trị tại `now_game_time_ms`.
pub fn has_actionable_perception(perceptions: &[Perception], now_game_time_ms: i64) -> bool {
    perceptions
        .iter()
        .any(|perception| effective_confidence(perception, now_game_time_ms) > 0)
}

/// Khóa so sánh để chọn bằng chứng mạnh nhất: kênh, tin cậy, mốc, có thấy người chơi.
fn perception_rank(perception: &Perception, confidence: u8) -> (u8, u8, i64, bool) {
    (
        perception.channel.evidence_rank(),
        confidence,
        perception.at_game_time_ms,
        perception.player_visible,
    )
}

/// Quyết định thuần, tất định và toàn phần cho `input.enemy_id` tại tick này.
pub fn decide_enemy_reaction(input: &EnemyReactionInput<'_>) -> EnemyReaction {
    let now = input.now_game_time_ms;

    // Chỉ cảm nhận đã xảy ra và còn tin cậy mới được dùng; phần tử tương lai bị bỏ qua.
    let mut strongest: Option<(&Perception, u8)> = None;
    for perception in input.perceptions {
        let confidence = effective_confidence(perception, now);
        if confidence == 0 {
            continue;
        }
        let better = match strongest {
            None => true,
            Some((current, current_confidence)) => {
                perception_rank(perception, confidence)
                    > perception_rank(current, current_confidence)
            }
        };
        if better {
            strongest = Some((perception, confidence));
        }
    }

    let Some((perception, confidence)) = strongest else {
        return EnemyReaction {
            enemy_id: input.enemy_id.to_string(),
            kind: ReactionKind::Idle,
            fire_at_game_time_ms: now,
            effective_confidence: 0,
            based_on_hearsay: false,
        };
    };

    // Đang hồi chiêu: không hành động, nhưng vẫn báo mức hiểu biết thật.
    let kind = if input.cooldown_ms > 0 {
        ReactionKind::Idle
    } else {
        choose_reaction_kind(perception, input)
    };

    EnemyReaction {
        enemy_id: input.enemy_id.to_string(),
        kind,
        fire_at_game_time_ms: now,
        effective_confidence: confidence,
        based_on_hearsay: perception.channel == PerceptionChannel::Report,
    }
}

/// Bậc thang phản ứng. Chỉ `Sight` + thấy đúng vị trí người chơi mới được chặn/đánh;
/// nghe tiếng và nghe kể lại tối đa là `Search` (hoặc bỏ chạy khi hết sĩ khí).
fn choose_reaction_kind(perception: &Perception, input: &EnemyReactionInput<'_>) -> ReactionKind {
    let morale = input.morale.min(100);

    if perception.channel.allows_intercept() && perception.player_visible {
        if morale <= MORALE_RETREAT_MAX {
            return ReactionKind::Retreat;
        }
        if input.unarmed {
            return ReactionKind::Intercept;
        }
        if morale >= MORALE_STRIKE_MIN {
            return ReactionKind::Strike;
        }
        return ReactionKind::Intercept;
    }

    if morale <= MORALE_RETREAT_MAX {
        ReactionKind::Retreat
    } else {
        ReactionKind::Search
    }
}
