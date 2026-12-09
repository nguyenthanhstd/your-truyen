//! Khế ước/nghĩa vụ có điều khoản và "trạng thái sống đã biết" theo người quan sát (T60).
//!
//! Bất biến:
//!
//! - **Nhiều vai trò cùng tồn tại.** Một cặp `(owner_id, counterparty_id)` có thể vừa là
//!   gia đình, vừa là đồng đội, vừa là chủ nợ. Mỗi vai trò là một dòng riêng trong
//!   `contracts_relations`; [`validate_contract`] chỉ soi **một dòng**, không từ chối cặp
//!   đã có vai trò khác.
//! - **Authority ≠ trust.** `authority_level` là phạm vi quyền cưỡng chế của khế ước, không
//!   phải mức tin tưởng. Cột này **không** đi vào bất kỳ phép tính trust nào trong tệp
//!   này: [`obligation_view`] và [`ContractRelation::is_effective_at`] đều bỏ hẳn nó.
//! - **Không rò rỉ tri thức (`GL12`).** [`resolve_known_life_status`] chỉ suy từ quan sát
//!   mà người xem được phép biết, cộng tuổi bằng chứng theo **giờ truyện**; trường
//!   `secret_actual_state` không được đọc ở bất kỳ nhánh nào.
//!
//! `src/domain/` không có I/O: tệp này chỉ chứa kiểu dữ liệu, validation và resolver thuần.

use serde::{Deserialize, Serialize};

use crate::domain::character::ActualLifeState;
use crate::domain::ids::EntityId;

/// Phiên bản chính sách quan hệ/khế ước, ghi kèm mỗi dòng để nâng cấp về sau.
pub const CONTRACT_POLICY_VERSION: &str = "relationship_policy_v1";

/// Trần `authority_level` — khớp `CHECK (authority_level BETWEEN 0 AND 100)` ở `0013`.
pub const MAX_AUTHORITY_LEVEL: u8 = 100;

/// Lỗi khi kiểm tra một khế ước/nghĩa vụ.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ContractError {
    #[error("Khế ước '{contract_id}' có hai bên trùng nhau ('{party}')")]
    SelfContract { contract_id: String, party: String },

    #[error("Khế ước '{contract_id}' có authority_level {level} vượt trần {MAX_AUTHORITY_LEVEL}")]
    AuthorityLevelOutOfRange { contract_id: String, level: u8 },

    #[error("Khế ước '{contract_id}' thuộc loại 'contract' nhưng thiếu nội dung nghĩa vụ")]
    MissingObligation { contract_id: String },

    #[error(
        "Khế ước '{contract_id}' có thời hạn không hợp lệ: hết hạn {expires_at_game_time_ms} ms \
         không được ≤ bắt đầu {started_at_game_time_ms} ms"
    )]
    InvalidWindow {
        contract_id: String,
        started_at_game_time_ms: i64,
        expires_at_game_time_ms: i64,
    },
}

/// Vai trò ràng buộc giữa hai bên — khớp `CHECK (kind IN (...))` ở `0013`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContractKind {
    Family,
    Party,
    Dependent,
    Retainer,
    Slave,
    Ally,
    Contract,
}

impl ContractKind {
    /// Toàn bộ vai trò hợp lệ, dùng cho round-trip test và UI.
    pub const ALL: [Self; 7] = [
        Self::Family,
        Self::Party,
        Self::Dependent,
        Self::Retainer,
        Self::Slave,
        Self::Ally,
        Self::Contract,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Family => "family",
            Self::Party => "party",
            Self::Dependent => "dependent",
            Self::Retainer => "retainer",
            Self::Slave => "slave",
            Self::Ally => "ally",
            Self::Contract => "contract",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "family" => Self::Family,
            "party" => Self::Party,
            "dependent" => Self::Dependent,
            "retainer" => Self::Retainer,
            "slave" => Self::Slave,
            "ally" => Self::Ally,
            "contract" => Self::Contract,
            _ => return None,
        })
    }

    pub const fn label_vi(self) -> &'static str {
        match self {
            Self::Family => "Gia đình",
            Self::Party => "Đồng đội",
            Self::Dependent => "Người phụ thuộc",
            Self::Retainer => "Thuộc hạ",
            Self::Slave => "Nô lệ",
            Self::Ally => "Đồng minh",
            Self::Contract => "Khế ước",
        }
    }
}

/// Điều khoản tự do của khế ước — serialize vào cột `terms_json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractTerms {
    /// Thời hạn theo giờ truyện (ms); `None` = vô thời hạn.
    pub duration_game_time_ms: Option<i64>,
    /// Mức phạt khi vi phạm, dạng văn bản (engine không tự suy hình phạt).
    pub penalty_text: String,
    /// Ghi chú tự do của điều khoản.
    pub notes: String,
}

/// Một vai trò/nghĩa vụ có điều khoản, ánh xạ 1-1 với dòng `contracts_relations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractRelation {
    pub contract_id: String,
    pub owner_id: EntityId,
    pub counterparty_id: EntityId,
    pub kind: ContractKind,
    /// Phạm vi quyền cưỡng chế `0..=100`. **Không phải** trust — xem tài liệu module.
    pub authority_level: u8,
    pub obligation: String,
    pub terms: ContractTerms,
    pub started_at_game_time_ms: i64,
    pub expires_at_game_time_ms: Option<i64>,
    pub is_active: bool,
    pub policy_version: String,
}

impl ContractRelation {
    /// Khế ước đang có hiệu lực tại `game_time_ms`; khoảng nửa mở
    /// `[started_at, expires_at)` giống `StatusEffect`.
    pub fn is_effective_at(&self, game_time_ms: i64) -> bool {
        self.is_active
            && game_time_ms >= self.started_at_game_time_ms
            && self
                .expires_at_game_time_ms
                .is_none_or(|end| game_time_ms < end)
    }
}

/// Đầu ra "liên quan trust" của một khế ước.
///
/// `authority_level` cố ý **không** có mặt: hai khế ước chỉ khác nhau ở mức quyền hạn phải
/// cho ra cùng một view, vì quyền cưỡng chế không đổi thiện cảm/tin tưởng.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObligationView<'a> {
    pub kind: ContractKind,
    pub obligation: &'a str,
    pub terms: &'a ContractTerms,
    pub started_at_game_time_ms: i64,
    pub expires_at_game_time_ms: Option<i64>,
    pub is_active: bool,
}

/// Chiếu khế ước sang phần chỉ liên quan nghĩa vụ/trust (bỏ `authority_level`).
pub fn obligation_view(rel: &ContractRelation) -> ObligationView<'_> {
    ObligationView {
        kind: rel.kind,
        obligation: &rel.obligation,
        terms: &rel.terms,
        started_at_game_time_ms: rel.started_at_game_time_ms,
        expires_at_game_time_ms: rel.expires_at_game_time_ms,
        is_active: rel.is_active,
    }
}

/// Kiểm tra một dòng khế ước. Không bao giờ từ chối cặp đã có vai trò khác.
pub fn validate_contract(rel: &ContractRelation) -> Result<(), ContractError> {
    if rel.owner_id == rel.counterparty_id {
        return Err(ContractError::SelfContract {
            contract_id: rel.contract_id.clone(),
            party: rel.owner_id.as_str().to_string(),
        });
    }
    if rel.authority_level > MAX_AUTHORITY_LEVEL {
        return Err(ContractError::AuthorityLevelOutOfRange {
            contract_id: rel.contract_id.clone(),
            level: rel.authority_level,
        });
    }
    if rel.kind == ContractKind::Contract && rel.obligation.trim().is_empty() {
        return Err(ContractError::MissingObligation {
            contract_id: rel.contract_id.clone(),
        });
    }
    if let Some(expires) = rel.expires_at_game_time_ms
        && expires <= rel.started_at_game_time_ms
    {
        return Err(ContractError::InvalidWindow {
            contract_id: rel.contract_id.clone(),
            started_at_game_time_ms: rel.started_at_game_time_ms,
            expires_at_game_time_ms: expires,
        });
    }
    Ok(())
}

/// Mọi vai trò đang ghi giữa một cặp, theo thứ tự xuất hiện trong `rels`.
pub fn roles_for_pair<'a>(
    rels: &'a [ContractRelation],
    owner: &EntityId,
    counterparty: &EntityId,
) -> Vec<&'a ContractRelation> {
    rels.iter()
        .filter(|rel| &rel.owner_id == owner && &rel.counterparty_id == counterparty)
        .collect()
}

/// Mức chắc chắn của một quan sát — khớp `CHECK (confidence IN (...))` ở `0013`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationConfidence {
    Certain,
    Probable,
    Rumor,
}

impl ObservationConfidence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Certain => "certain",
            Self::Probable => "probable",
            Self::Rumor => "rumor",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "certain" => Self::Certain,
            "probable" => Self::Probable,
            "rumor" => Self::Rumor,
            _ => return None,
        })
    }
}

/// Trạng thái được quan sát — khớp `CHECK (observed_state IN (...))` ở `0013`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedLifeState {
    Alive,
    Unconscious,
    Missing,
    Dead,
    Unknown,
}

impl ObservedLifeState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Alive => "alive",
            Self::Unconscious => "unconscious",
            Self::Missing => "missing",
            Self::Dead => "dead",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "alive" => Self::Alive,
            "unconscious" => Self::Unconscious,
            "missing" => Self::Missing,
            "dead" => Self::Dead,
            "unknown" => Self::Unknown,
            _ => return None,
        })
    }
}

/// Một quan sát của `observer_id` về `target_id`, ánh xạ dòng `life_observations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifeObservation {
    pub observer_id: EntityId,
    pub target_id: EntityId,
    pub observed_state: ObservedLifeState,
    pub observed_at_game_time_ms: i64,
    pub source_event_id: Option<String>,
    pub confidence: ObservationConfidence,
}

/// Trạng thái sống mà **người xem** được phép tin (Xanh/Vàng/Đỏ của UI).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnownLifeStatus {
    Alive,
    Unconscious,
    Missing,
    Dead,
    Unknown,
}

impl KnownLifeStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Alive => "alive",
            Self::Unconscious => "unconscious",
            Self::Missing => "missing",
            Self::Dead => "dead",
            Self::Unknown => "unknown",
        }
    }

    pub const fn label_vi(self) -> &'static str {
        match self {
            Self::Alive => "Còn sống",
            Self::Unconscious => "Bất tỉnh",
            Self::Missing => "Mất tích",
            Self::Dead => "Đã chết",
            Self::Unknown => "Không rõ",
        }
    }
}

/// Ngữ cảnh suy `known_life_status` cho đúng một góc nhìn.
pub struct KnownLifeStatusInput<'a> {
    pub observations: &'a [LifeObservation],
    /// Trạng thái **bí mật** của engine. Không được đọc trong mọi nhánh suy luận.
    pub secret_actual_state: &'a ActualLifeState,
    pub now_game_time_ms: i64,
    pub stale_after_game_time_ms: i64,
    pub observer_id: &'a EntityId,
    pub target_id: &'a EntityId,
}

/// Quan sát mới nhất của đúng cặp `(observer, target)`; hòa mốc thời gian thì dòng sau thắng.
pub fn newest_observation<'a>(
    observations: &'a [LifeObservation],
    observer: &EntityId,
    target: &EntityId,
) -> Option<&'a LifeObservation> {
    observations
        .iter()
        .filter(|obs| &obs.observer_id == observer && &obs.target_id == target)
        .fold(
            None,
            |best: Option<&'a LifeObservation>, candidate: &'a LifeObservation| match best {
                Some(prev)
                    if prev.observed_at_game_time_ms > candidate.observed_at_game_time_ms =>
                {
                    Some(prev)
                }
                _ => Some(candidate),
            },
        )
}

/// Số bậc mất trọng số do tuổi bằng chứng: mỗi chu kỳ `stale_after` đã trôi qua là một bậc.
fn evidence_steps(age_ms: i64, stale_after_ms: i64) -> u64 {
    if age_ms <= 0 {
        return 0;
    }
    let stale = stale_after_ms.max(0);
    if stale == 0 {
        return u64::MAX;
    }
    u64::try_from((age_ms - 1) / stale).unwrap_or(u64::MAX)
}

/// Mức chắc chắn còn lại sau `steps` bậc: `Certain` → `Probable` → hết hiệu lực;
/// `Probable`/`Rumor` chỉ sống trong chu kỳ đầu tiên.
fn effective_confidence(base: ObservationConfidence, steps: u64) -> Option<ObservationConfidence> {
    match (base, steps) {
        (ObservationConfidence::Certain, 0) => Some(ObservationConfidence::Certain),
        (ObservationConfidence::Certain, 1) => Some(ObservationConfidence::Probable),
        (ObservationConfidence::Probable, 0) => Some(ObservationConfidence::Probable),
        (ObservationConfidence::Rumor, 0) => Some(ObservationConfidence::Rumor),
        _ => None,
    }
}

/// Suy trạng thái sống đã biết **chỉ** từ quan sát + tuổi bằng chứng.
///
/// `input.secret_actual_state` không được đọc: một NPC chết ở xa không làm quan sát còn hạn
/// đổi từ Xanh sang Vàng, và một tin đồn "đã chết" không bao giờ thành Đỏ.
pub fn resolve_known_life_status(input: &KnownLifeStatusInput<'_>) -> KnownLifeStatus {
    let Some(observation) =
        newest_observation(input.observations, input.observer_id, input.target_id)
    else {
        return KnownLifeStatus::Unknown;
    };
    let age_ms = input
        .now_game_time_ms
        .saturating_sub(observation.observed_at_game_time_ms);
    let steps = evidence_steps(age_ms, input.stale_after_game_time_ms);
    let Some(confidence) = effective_confidence(observation.confidence, steps) else {
        return KnownLifeStatus::Unknown;
    };
    match (observation.observed_state, confidence) {
        (
            ObservedLifeState::Alive,
            ObservationConfidence::Certain | ObservationConfidence::Probable,
        ) => KnownLifeStatus::Alive,
        (
            ObservedLifeState::Unconscious,
            ObservationConfidence::Certain | ObservationConfidence::Probable,
        ) => KnownLifeStatus::Unconscious,
        (ObservedLifeState::Dead, ObservationConfidence::Certain) => KnownLifeStatus::Dead,
        (ObservedLifeState::Missing, _) => KnownLifeStatus::Missing,
        (ObservedLifeState::Alive, ObservationConfidence::Rumor)
        | (ObservedLifeState::Unconscious, ObservationConfidence::Rumor)
        | (
            ObservedLifeState::Dead,
            ObservationConfidence::Probable | ObservationConfidence::Rumor,
        )
        | (ObservedLifeState::Unknown, _) => KnownLifeStatus::Unknown,
    }
}
