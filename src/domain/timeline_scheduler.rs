//! Scheduler thời gian trong truyện (`T61`, `.plan/17`, `.plan/26`): xếp thứ tự sự kiện
//! theo `game_time_ms` + `phase`, giữ chỗ tài nguyên theo cửa sổ thời gian và quản lý
//! plan bị tạm dừng.
//!
//! Toàn bộ tệp là logic thuần: 0 I/O, 0 GUI và **không bao giờ đọc đồng hồ hệ thống**
//! (`SystemTime::now`, `Instant::now`). Mọi mốc thời gian là `game_time_ms` do tầng trên
//! truyền vào, nên cùng một save cộng cùng một input luôn cho cùng thứ tự sự kiện, cùng
//! quyết định giữ chỗ và cùng receipt — bất kể người chơi tải lại save sau bao nhiêu
//! ngày. Tệp này cũng không tạo nguồn RNG thứ hai; mọi roll vẫn đi qua `domain::rng`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::plan::PlanGraph;
use crate::domain::plan_canonicalizer::{CanonicalPlan, PlanLockError, canonicalize_plan};

pub const TIMELINE_POLICY_VERSION: &str = "timeline_policy_v1";
pub const PLAN_POLICY_VERSION: &str = "plan_policy_v1";

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TimelineError {
    #[error("Pha thời gian không hợp lệ: '{0}'")]
    UnknownPhase(String),

    #[error("Loại sự kiện không hợp lệ: '{0}'")]
    UnknownKind(String),

    #[error("Loại tài nguyên không hợp lệ: '{0}'")]
    UnknownResource(String),

    #[error("Lý do tạm dừng plan không hợp lệ: '{0}'")]
    UnknownPlanReason(String),

    #[error(
        "Cửa sổ giữ chỗ rỗng hoặc ngược thời gian: {start_game_time_ms}ms → {end_game_time_ms}ms"
    )]
    InvalidReservationWindow {
        start_game_time_ms: i64,
        end_game_time_ms: i64,
    },

    #[error("Giữ chỗ tài nguyên bị âm ({amount}) cho '{resource_key}'")]
    NegativeReservationAmount { resource_key: String, amount: i64 },

    #[error("Mã giữ chỗ '{0}' đã tồn tại trong sổ")]
    DuplicateReservation(String),

    #[error(
        "Giữ chỗ '{resource_key}' tại {at_game_time_ms}ms vượt sức chứa: \
         đã giữ {committed} + cần {requested} > {capacity}"
    )]
    InsufficientCapacity {
        resource_key: String,
        at_game_time_ms: i64,
        capacity: i64,
        committed: i64,
        requested: i64,
    },

    #[error("Cộng dồn giữ chỗ tài nguyên bị tràn số i64")]
    AmountOverflow,

    #[error(
        "Plan tạm dừng ở mốc tương lai {created_at_game_time_ms}ms so với hiện tại {now_game_time_ms}ms"
    )]
    PlanCreatedInFuture {
        created_at_game_time_ms: i64,
        now_game_time_ms: i64,
    },

    #[error("Sai policy version: cần '{expected}', gặp '{found}'")]
    PolicyVersionMismatch {
        expected: &'static str,
        found: String,
    },

    #[error("plan_json không đọc được thành PlanGraph: {0}")]
    InvalidPlanJson(String),

    #[error("Kế hoạch không chuẩn hóa được: {0}")]
    PlanNotCanonical(#[from] PlanLockError),
}

/// Pha giải quyết trong một tick thời gian. Thứ tự khai báo **chính là** thứ tự phân
/// giải (`Ord` dẫn xuất), nên `Cast` luôn chạy trước `Tick` tại cùng `game_time_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelinePhase {
    Cast,
    Move,
    Attack,
    Effect,
    Interrupt,
    Tick,
}

impl TimelinePhase {
    pub const ALL: [Self; 6] = [
        Self::Cast,
        Self::Move,
        Self::Attack,
        Self::Effect,
        Self::Interrupt,
        Self::Tick,
    ];

    /// Khóa lưu trữ, trùng đúng giá trị `timeline_events.kind` của migration 0014.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cast => "cast",
            Self::Move => "move",
            Self::Attack => "attack",
            Self::Effect => "effect",
            Self::Interrupt => "interrupt",
            Self::Tick => "tick",
        }
    }

    /// Giá trị số cho cột `timeline_events.phase` (INTEGER).
    pub fn phase_order(self) -> i64 {
        self as i64
    }

    pub fn parse(raw: &str) -> Result<Self, TimelineError> {
        match raw.trim() {
            "cast" => Ok(Self::Cast),
            "move" => Ok(Self::Move),
            "attack" => Ok(Self::Attack),
            "effect" => Ok(Self::Effect),
            "interrupt" => Ok(Self::Interrupt),
            "tick" => Ok(Self::Tick),
            other => Err(TimelineError::UnknownPhase(other.to_string())),
        }
    }
}

/// Loại sự kiện của `timeline_events.kind` (CHECK constraint của migration 0014). Tập
/// giá trị trùng tên với [`TimelinePhase`] để một sự kiện luôn thuộc đúng một pha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineEventKind {
    Cast,
    Move,
    Attack,
    Effect,
    Interrupt,
    Tick,
}

impl TimelineEventKind {
    pub const ALL: [Self; 6] = [
        Self::Cast,
        Self::Move,
        Self::Attack,
        Self::Effect,
        Self::Interrupt,
        Self::Tick,
    ];

    pub fn as_str(self) -> &'static str {
        self.phase().as_str()
    }

    pub fn parse(raw: &str) -> Result<Self, TimelineError> {
        Ok(match TimelinePhase::parse(raw)? {
            TimelinePhase::Cast => Self::Cast,
            TimelinePhase::Move => Self::Move,
            TimelinePhase::Attack => Self::Attack,
            TimelinePhase::Effect => Self::Effect,
            TimelinePhase::Interrupt => Self::Interrupt,
            TimelinePhase::Tick => Self::Tick,
        })
    }

    pub fn phase(self) -> TimelinePhase {
        match self {
            Self::Cast => TimelinePhase::Cast,
            Self::Move => TimelinePhase::Move,
            Self::Attack => TimelinePhase::Attack,
            Self::Effect => TimelinePhase::Effect,
            Self::Interrupt => TimelinePhase::Interrupt,
            Self::Tick => TimelinePhase::Tick,
        }
    }
}

/// Một dòng của `timeline_events`. `kind` giữ dạng chuỗi để phản chiếu đúng cột TEXT
/// của SQLite; dùng [`TimelineEvent::kind_enum`] khi cần giá trị đã kiểm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineEvent {
    pub event_uid: String,
    pub game_time_ms: i64,
    pub phase: TimelinePhase,
    pub actor_id: String,
    pub kind: String,
    pub payload: serde_json::Value,
    pub causality_id: Option<String>,
    pub policy_version: String,
}

impl TimelineEvent {
    pub fn kind_enum(&self) -> Result<TimelineEventKind, TimelineError> {
        TimelineEventKind::parse(&self.kind)
    }

    /// Khóa sắp xếp chuẩn: `(game_time_ms, phase_order, event_uid)`.
    fn sort_key(&self) -> (i64, TimelinePhase, &str) {
        (self.game_time_ms, self.phase, self.event_uid.as_str())
    }
}

/// Loại tài nguyên được giữ chỗ, khớp CHECK constraint của `timeline_reservations`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReservationResource {
    Stamina,
    Qi,
    Hp,
    Item,
    Slot,
}

impl ReservationResource {
    pub const ALL: [Self; 5] = [Self::Stamina, Self::Qi, Self::Hp, Self::Item, Self::Slot];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stamina => "stamina",
            Self::Qi => "qi",
            Self::Hp => "hp",
            Self::Item => "item",
            Self::Slot => "slot",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, TimelineError> {
        match raw.trim() {
            "stamina" => Ok(Self::Stamina),
            "qi" => Ok(Self::Qi),
            "hp" => Ok(Self::Hp),
            "item" => Ok(Self::Item),
            "slot" => Ok(Self::Slot),
            other => Err(TimelineError::UnknownResource(other.to_string())),
        }
    }
}

/// Một dòng của `timeline_reservations`: giữ chỗ `amount` đơn vị tài nguyên trong cửa
/// sổ nửa mở `[start_game_time_ms, end_game_time_ms)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceReservation {
    pub reservation_id: String,
    pub resource: ReservationResource,
    pub resource_key: String,
    pub amount: i64,
    pub start_game_time_ms: i64,
    pub end_game_time_ms: i64,
    pub is_released: bool,
}

impl ResourceReservation {
    pub fn window_valid(&self) -> bool {
        self.end_game_time_ms > self.start_game_time_ms
    }

    /// Hai cửa sổ chồng lấn khi phần giao nửa mở khác rỗng. Cửa sổ nối tiếp
    /// (`end` của cái này bằng `start` của cái kia) **không** chồng lấn.
    pub fn overlaps(&self, other: &Self) -> bool {
        self.start_game_time_ms < other.end_game_time_ms
            && other.start_game_time_ms < self.end_game_time_ms
    }

    pub fn contains(&self, at_game_time_ms: i64) -> bool {
        self.start_game_time_ms <= at_game_time_ms && at_game_time_ms < self.end_game_time_ms
    }
}

/// Sổ giữ chỗ trong bộ nhớ: sức chứa theo `(resource, resource_key)` và các cửa sổ đã
/// giữ, để hai action không tiêu cùng một lượt tài nguyên.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReservationLedger {
    capacities: BTreeMap<(ReservationResource, String), i64>,
    reservations: BTreeMap<String, ResourceReservation>,
}

impl ReservationLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_capacity(&mut self, resource: ReservationResource, key: &str, capacity: i64) {
        self.capacities
            .insert((resource, key.to_string()), capacity.max(0));
    }

    pub fn capacity(&self, resource: ReservationResource, key: &str) -> i64 {
        self.capacities
            .get(&(resource, key.to_string()))
            .copied()
            .unwrap_or(0)
    }

    /// Giữ chỗ nếu mọi thời điểm trong cửa sổ mới vẫn còn đủ sức chứa.
    pub fn try_reserve(&mut self, reservation: &ResourceReservation) -> Result<(), TimelineError> {
        if reservation.amount < 0 {
            return Err(TimelineError::NegativeReservationAmount {
                resource_key: reservation.resource_key.clone(),
                amount: reservation.amount,
            });
        }
        if !reservation.window_valid() {
            return Err(TimelineError::InvalidReservationWindow {
                start_game_time_ms: reservation.start_game_time_ms,
                end_game_time_ms: reservation.end_game_time_ms,
            });
        }
        if self.reservations.contains_key(&reservation.reservation_id) {
            return Err(TimelineError::DuplicateReservation(
                reservation.reservation_id.clone(),
            ));
        }

        let capacity = self.capacity(reservation.resource, &reservation.resource_key);
        let overlapping: Vec<&ResourceReservation> = self
            .reservations
            .values()
            .filter(|held| {
                !held.is_released
                    && held.resource == reservation.resource
                    && held.resource_key == reservation.resource_key
                    && held.overlaps(reservation)
            })
            .collect();

        // Mức sử dụng là hàm bậc thang, nên cực đại trong cửa sổ mới chỉ có thể xuất
        // hiện ở điểm bắt đầu của cửa sổ mới hoặc của một cửa sổ đang chồng lấn.
        let mut probes: BTreeSet<i64> = BTreeSet::new();
        for held in &overlapping {
            probes.insert(held.start_game_time_ms.max(reservation.start_game_time_ms));
        }
        probes.insert(reservation.start_game_time_ms);
        probes.retain(|at| reservation.contains(*at));

        for at in probes {
            let mut committed = 0i64;
            for held in &overlapping {
                if held.contains(at) {
                    committed = committed
                        .checked_add(held.amount)
                        .ok_or(TimelineError::AmountOverflow)?;
                }
            }
            let total = committed
                .checked_add(reservation.amount)
                .ok_or(TimelineError::AmountOverflow)?;
            if total > capacity {
                return Err(TimelineError::InsufficientCapacity {
                    resource_key: reservation.resource_key.clone(),
                    at_game_time_ms: at,
                    capacity,
                    committed,
                    requested: reservation.amount,
                });
            }
        }

        self.reservations
            .insert(reservation.reservation_id.clone(), reservation.clone());
        Ok(())
    }

    /// Trả chỗ đã giữ để cửa sổ tương ứng được dùng lại. Mã không tồn tại thì không làm
    /// gì, nên replay hàng đợi vẫn idempotent.
    pub fn release(&mut self, reservation_id: &str) {
        if let Some(held) = self.reservations.get_mut(reservation_id) {
            held.is_released = true;
        }
    }

    /// Số đơn vị còn trống tại `at_game_time_ms`: chỉ trừ các cửa sổ đang phủ đúng thời
    /// điểm đó và chưa được trả. Không đọc đồng hồ máy.
    pub fn available(&self, resource: ReservationResource, key: &str, at_game_time_ms: i64) -> i64 {
        let mut used = 0i64;
        for held in self.reservations.values() {
            if !held.is_released
                && held.resource == resource
                && held.resource_key == key
                && held.contains(at_game_time_ms)
            {
                used = used.saturating_add(held.amount);
            }
        }
        self.capacity(resource, key).saturating_sub(used).max(0)
    }

    pub fn reservation(&self, reservation_id: &str) -> Option<&ResourceReservation> {
        self.reservations.get(reservation_id)
    }
}

/// Sắp thứ tự tại chỗ theo `(game_time_ms, phase_order, event_uid)` — tất định với mọi
/// hoán vị đầu vào.
pub fn order_timeline_events(events: &mut [TimelineEvent]) {
    events.sort_by(|left, right| left.sort_key().cmp(&right.sort_key()));
}

/// Thứ tự phân giải thuần: sắp lại theo khóa chuẩn rồi bỏ bản ghi trùng `event_uid`
/// (giữ bản đầu tiên theo thứ tự phân giải). Idempotent — gọi lại trên kết quả cho
/// đúng kết quả đó.
pub fn resolve_timeline(events: &[TimelineEvent]) -> Vec<TimelineEvent> {
    let mut ordered = events.to_vec();
    order_timeline_events(&mut ordered);
    let mut seen: BTreeSet<String> = BTreeSet::new();
    ordered.retain(|event| seen.insert(event.event_uid.clone()));
    ordered
}

/// Hết hạn hoàn toàn theo **thời gian truyện**: chỉ so `end_game_time_ms` với mốc được
/// truyền vào. Không đụng `SystemTime::now()`/`Instant::now()` để save tải lại sau
/// nhiều ngày vẫn cho cùng kết quả.
pub fn is_expired(reservation: &ResourceReservation, now_game_time_ms: i64) -> bool {
    now_game_time_ms >= reservation.end_game_time_ms
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanPauseReason {
    WaitingForPlayer,
    BlockedByEvent,
    OutOfResources,
}

impl PlanPauseReason {
    pub const ALL: [Self; 3] = [
        Self::WaitingForPlayer,
        Self::BlockedByEvent,
        Self::OutOfResources,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::WaitingForPlayer => "waiting_for_player",
            Self::BlockedByEvent => "blocked_by_event",
            Self::OutOfResources => "out_of_resources",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, TimelineError> {
        match raw.trim() {
            "waiting_for_player" => Ok(Self::WaitingForPlayer),
            "blocked_by_event" => Ok(Self::BlockedByEvent),
            "out_of_resources" => Ok(Self::OutOfResources),
            other => Err(TimelineError::UnknownPlanReason(other.to_string())),
        }
    }
}

/// Một dòng của `pending_plans`. `plan_json` được giữ **nguyên vẹn** để
/// pause → serialize → resume không làm đổi kế hoạch người chơi đã khai.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingPlan {
    pub plan_id: String,
    pub scene_id: String,
    pub paused_at_node_id: String,
    pub plan_json: serde_json::Value,
    pub reason: PlanPauseReason,
    pub created_at_game_time_ms: i64,
    pub policy_version: String,
}

/// Tạo checkpoint tạm dừng kế hoạch tại đúng mốc thời gian truyện hiện tại.
pub fn pause_plan(
    plan_id: &str,
    scene_id: &str,
    node_id: &str,
    plan_json: serde_json::Value,
    reason: PlanPauseReason,
    now_game_time_ms: i64,
) -> PendingPlan {
    PendingPlan {
        plan_id: plan_id.to_string(),
        scene_id: scene_id.to_string(),
        paused_at_node_id: node_id.to_string(),
        plan_json,
        reason,
        created_at_game_time_ms: now_game_time_ms,
        policy_version: PLAN_POLICY_VERSION.to_string(),
    }
}

/// Trả lại `plan_json` nguyên bản để engine tiếp tục thi hành. Từ chối plan "đến từ
/// tương lai" (mốc tạo lớn hơn hiện tại) và plan khác policy version.
pub fn resume_plan(
    plan: &PendingPlan,
    now_game_time_ms: i64,
) -> Result<serde_json::Value, TimelineError> {
    if plan.created_at_game_time_ms > now_game_time_ms {
        return Err(TimelineError::PlanCreatedInFuture {
            created_at_game_time_ms: plan.created_at_game_time_ms,
            now_game_time_ms,
        });
    }
    if plan.policy_version != PLAN_POLICY_VERSION {
        return Err(TimelineError::PolicyVersionMismatch {
            expected: PLAN_POLICY_VERSION,
            found: plan.policy_version.clone(),
        });
    }
    Ok(plan.plan_json.clone())
}

/// Chuẩn hóa payload của plan đang tạm dừng bằng đúng helper của `plan_canonicalizer`
/// (không tự nghĩ quy tắc mới) để tầng lưu trữ ghi `slot`/`locked_plan_hash` ổn định.
pub fn canonicalize_pending_plan(
    plan_json: &serde_json::Value,
) -> Result<CanonicalPlan, TimelineError> {
    let graph: PlanGraph = serde_json::from_value(plan_json.clone())
        .map_err(|error| TimelineError::InvalidPlanJson(error.to_string()))?;
    Ok(canonicalize_plan(&graph, None)?)
}
