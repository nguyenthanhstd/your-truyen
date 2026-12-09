//! Nghiệm thu T62 — kế hoạch phối hợp nhiều actor (`.plan/10` T62, `.plan/20`).
//!
//! Bộ test này cố tình dựng kế hoạch **12 node** trên 3 actor để chứng minh không có
//! trần số bước: `PlanGraph` chỉ từ chối kế hoạch sai cấu trúc (chu trình, phụ thuộc
//! treo, actor lạ), không từ chối kế hoạch dài. Các bất biến còn lại là: xung đột giữ
//! chỗ tài nguyên phải bị chặn, node chưa thực hiện không được biến mất, hash khóa phải
//! ổn định khi JSON đổi thứ tự và kế hoạch đang chờ phải sống sót qua SQLite.

mod support;

use std::collections::{BTreeMap, BTreeSet};

use your_truyen::domain::action::ActionIntent;
use your_truyen::domain::ids::{EntityId, LocationId, PlanNodeId, RequestId, Revision, SaveId};
use your_truyen::domain::plan::{
    PlanError, PlanGraph, PlanNode, PlanNodeState, ResourceReservation,
};
use your_truyen::domain::plan_approval_gate::{
    APPROVAL_DEADLINE_MS, ApprovalCommand, ApprovalGateError, ApprovalGateState, ApprovalIdentity,
    ApprovalOutcome, PlanApprovalGate,
};
use your_truyen::domain::plan_canonicalizer::{PlanLockError, canonicalize_plan, verify_plan_lock};
use your_truyen::domain::timeline_scheduler::{
    PlanPauseReason, ReservationLedger, ReservationResource,
    ResourceReservation as TimedReservation, TimelineError, canonicalize_pending_plan, pause_plan,
    resume_plan,
};

const NODE_COUNT: usize = 12;

/// Ba actor phối hợp: người chơi chính, đồng minh NPC và người chơi phụ.
const ACTORS: [&str; 3] = ["player_1", "npc_ally_1", "player_2"];

fn actor_at(index: usize) -> &'static str {
    ACTORS[index % ACTORS.len()]
}

fn entity(raw: &str) -> EntityId {
    EntityId::new(raw).expect("EntityId hợp lệ")
}

fn node_id(index: usize) -> PlanNodeId {
    PlanNodeId::new(format!("node_{:02}", index + 1)).expect("PlanNodeId hợp lệ")
}

/// Node thứ `index` (0-based): actor xoay vòng, ý định phân biệt được, phụ thuộc node trước.
fn chained_node(index: usize) -> PlanNode {
    PlanNode {
        id: node_id(index),
        actor_id: entity(actor_at(index)),
        intent: ActionIntent::Inspect {
            target_id: Some(entity(&format!("marker_{:02}", index + 1))),
        },
        depends_on: if index == 0 {
            Vec::new()
        } else {
            vec![node_id(index - 1)]
        },
        state: PlanNodeState::Pending,
    }
}

/// Kế hoạch 12 node nối chuỗi `node_01 → … → node_12` trên 3 actor.
fn twelve_node_plan() -> PlanGraph {
    let mut graph = PlanGraph::new((0..NODE_COUNT).map(chained_node).collect());
    graph.goal = "phối hợp ba actor giữ cổng tông môn".to_string();
    graph
}

fn known_actors() -> BTreeSet<EntityId> {
    ACTORS.iter().map(|actor| entity(actor)).collect()
}

fn timed_reservation(
    id: &str,
    resource_key: &str,
    amount: i64,
    start_game_time_ms: i64,
    end_game_time_ms: i64,
) -> TimedReservation {
    TimedReservation {
        reservation_id: id.to_string(),
        resource: ReservationResource::Slot,
        resource_key: resource_key.to_string(),
        amount,
        start_game_time_ms,
        end_game_time_ms,
        is_released: false,
    }
}

#[test]
fn ten_action_plan_is_accepted() {
    let graph = twelve_node_plan();
    assert_eq!(graph.nodes.len(), NODE_COUNT);

    // Không có trần số bước: 12 node (vượt xa mọi cap 3 action) vẫn phải hợp lệ.
    let order = graph
        .validate(Some(&known_actors()))
        .expect("kế hoạch 12 node nhiều actor phải hợp lệ, không bị chặn vì số bước");

    assert_eq!(
        order.len(),
        NODE_COUNT,
        "topological order phải chứa đủ node"
    );
    assert_eq!(order[0], node_id(0));
    assert_eq!(order[NODE_COUNT - 1], node_id(NODE_COUNT - 1));

    let closure = graph.dependency_closure(&[node_id(NODE_COUNT - 1)]);
    assert_eq!(
        closure.len(),
        NODE_COUNT,
        "closure của node cuối phải kéo theo toàn bộ 12 node"
    );
    for index in 0..NODE_COUNT {
        assert!(
            closure.contains(&node_id(index)),
            "closure thiếu {}",
            node_id(index)
        );
    }
}

#[test]
fn cycle_in_dependencies_is_rejected() {
    let mut nodes: Vec<PlanNode> = (0..3).map(chained_node).collect();
    // node_01 → node_02 → node_03 → node_01
    nodes[0].depends_on = vec![node_id(2)];

    let graph = PlanGraph::new(nodes);
    let error = graph
        .validate(None)
        .expect_err("chu trình phải bị từ chối, không được treo hay panic");

    assert!(
        matches!(error, PlanError::CycleDetected(_)),
        "phải trả CycleDetected, gặp {error:?}"
    );
}

#[test]
fn double_resource_reservation_is_rejected() {
    let mut ledger = ReservationLedger::new();
    ledger.set_capacity(ReservationResource::Slot, "gate_slot", 1);
    ledger.set_capacity(ReservationResource::Slot, "altar_slot", 1);

    let first = timed_reservation("res_a", "gate_slot", 1, 0, 1_000);
    ledger
        .try_reserve(&first)
        .expect("giữ chỗ đầu tiên phải thành công");

    let overlapping = timed_reservation("res_b", "gate_slot", 1, 500, 1_500);
    assert!(
        overlapping.overlaps(&first),
        "hai cửa sổ chồng lấn phải được nhận diện là chồng lấn"
    );
    let error = ledger
        .try_reserve(&overlapping)
        .expect_err("hai node giữ cùng một slot trong cửa sổ chồng lấn phải bị từ chối");
    assert!(
        matches!(error, TimelineError::InsufficientCapacity { .. }),
        "phải trả InsufficientCapacity, gặp {error:?}"
    );

    // Cửa sổ nối tiếp (end == start) không chồng lấn nên phải giữ được.
    let non_overlapping = timed_reservation("res_c", "gate_slot", 1, 1_000, 2_000);
    assert!(!non_overlapping.overlaps(&first));
    ledger
        .try_reserve(&non_overlapping)
        .expect("cửa sổ nối tiếp phải giữ chỗ được");

    // Tài nguyên khác khóa thì không đụng nhau.
    let other_key = timed_reservation("res_d", "altar_slot", 1, 0, 1_000);
    ledger
        .try_reserve(&other_key)
        .expect("khóa tài nguyên khác phải độc lập");
}

#[test]
fn unhandled_remainder_is_not_silently_dropped() {
    let mut graph = twelve_node_plan();
    // Mô phỏng: đã giải quyết xong node_10, node_11 còn dở, node_12 chưa đụng tới.
    for node in &mut graph.nodes {
        match &node.id {
            id if *id == node_id(0) || *id == node_id(5) || *id == node_id(9) => {
                node.state = PlanNodeState::Completed;
            }
            id if *id == node_id(10) => node.state = PlanNodeState::InProgress,
            _ => {}
        }
    }
    let pending_ids: Vec<PlanNodeId> = graph
        .nodes
        .iter()
        .filter(|node| node.state == PlanNodeState::Pending)
        .map(|node| node.id.clone())
        .collect();
    assert!(
        !pending_ids.is_empty(),
        "fixture phải còn node chưa thực hiện để kiểm phần dư"
    );

    // 1. Phần dư vẫn nằm trong thứ tự topological — không bị lọc theo trạng thái.
    let order = graph
        .validate(None)
        .expect("trạng thái node không làm hỏng DAG");
    for id in &pending_ids {
        assert!(
            order.contains(id),
            "node chưa thực hiện {id} bị rơi khỏi thứ tự thực thi"
        );
    }

    // 2. Phần dư vẫn được cấp slot RNG — không thể lặng lẽ biến mất khỏi khóa.
    let canonical = canonicalize_plan(&graph, None).expect("chuẩn hóa được");
    assert_eq!(canonical.slots.len(), NODE_COUNT);
    for id in &pending_ids {
        assert!(
            canonical.slots.iter().any(|slot| &slot.node_id == id),
            "node chưa thực hiện {id} không được cấp slot, tức đã bị bỏ im lặng"
        );
    }

    // 3. Đường thật của engine là `pause_plan` → `resume_plan`: phần dư được giữ nguyên
    //    trong `pending_plans.plan_json` (không có error variant nào cho "node dư").
    let plan_json = serde_json::to_value(&graph).expect("PlanGraph phải serialize được");
    let paused = pause_plan(
        "plan_t62_remainder",
        "scene_sect_gate",
        node_id(11).as_str(),
        plan_json.clone(),
        PlanPauseReason::WaitingForPlayer,
        7_500,
    );
    let resumed = resume_plan(&paused, 8_000).expect("resume phải trả lại kế hoạch");
    assert_eq!(resumed, plan_json, "plan_json phải round-trip nguyên vẹn");

    let restored: PlanGraph =
        serde_json::from_value(resumed).expect("plan_json phải đọc lại thành PlanGraph");
    for id in &pending_ids {
        let node = restored
            .node(id)
            .unwrap_or_else(|| panic!("node {id} bị mất sau khi pause/resume"));
        assert_eq!(
            node.state,
            PlanNodeState::Pending,
            "trạng thái node chưa thực hiện phải được giữ nguyên"
        );
    }

    // 4. Kế hoạch tạm dừng chuẩn hóa được bằng đúng helper của canonicalizer.
    let from_pending = canonicalize_pending_plan(&plan_json)
        .expect("plan_json của pending plan phải chuẩn hóa được");
    assert_eq!(
        from_pending.locked_plan_hash, canonical.locked_plan_hash,
        "hash của pending plan phải trùng hash lúc duyệt"
    );
}

#[test]
fn delegation_to_npc_actor_is_allowed() {
    let graph = PlanGraph::new(vec![
        PlanNode {
            id: PlanNodeId::new("node_01").unwrap(),
            actor_id: entity("player_1"),
            intent: ActionIntent::Delegate {
                actor_id: entity("npc_ally_1"),
                instruction: "giữ cổng phía đông".to_string(),
            },
            depends_on: Vec::new(),
            state: PlanNodeState::Pending,
        },
        PlanNode {
            id: PlanNodeId::new("node_02").unwrap(),
            actor_id: entity("npc_ally_1"),
            intent: ActionIntent::Move {
                to_location_id: LocationId::new("loc_east_gate").unwrap(),
            },
            depends_on: vec![PlanNodeId::new("node_01").unwrap()],
            state: PlanNodeState::Pending,
        },
        PlanNode {
            id: PlanNodeId::new("node_03").unwrap(),
            actor_id: entity("npc_guard_2"),
            intent: ActionIntent::Inspect {
                target_id: Some(entity("obj_bell")),
            },
            depends_on: vec![PlanNodeId::new("node_02").unwrap()],
            state: PlanNodeState::Pending,
        },
    ]);

    let known: BTreeSet<EntityId> = ["player_1", "npc_ally_1", "npc_guard_2"]
        .iter()
        .map(|actor| entity(actor))
        .collect();
    let order = graph
        .validate(Some(&known))
        .expect("node thuộc actor npc_* đã biết phải được phép thực hiện");
    assert_eq!(order.len(), 3);

    // Allowlist vẫn có hiệu lực: bỏ NPC ra khỏi danh sách actor đã biết thì bị chặn.
    let only_player: BTreeSet<EntityId> = ["player_1"].iter().map(|actor| entity(actor)).collect();
    let error = graph
        .validate(Some(&only_player))
        .expect_err("actor npc_* không có trong allowlist phải bị từ chối");
    assert!(
        matches!(error, PlanError::UnknownActor { .. }),
        "phải trả UnknownActor, gặp {error:?}"
    );
}

#[test]
fn canonical_plan_hash_is_stable_under_json_reordering() {
    let forward = twelve_node_plan();
    let mut reversed_nodes = forward.nodes.clone();
    reversed_nodes.reverse();
    let reversed = PlanGraph {
        nodes: reversed_nodes,
        goal: forward.goal.clone(),
        reservations: BTreeMap::new(),
    };

    let canon_forward = canonicalize_plan(&forward, Some(&known_actors())).expect("chuẩn hóa A");
    let canon_reversed = canonicalize_plan(&reversed, Some(&known_actors())).expect("chuẩn hóa B");

    assert_eq!(
        canon_forward.locked_plan_hash_hex(),
        canon_reversed.locked_plan_hash_hex(),
        "đổi thứ tự Vec<PlanNode> không được tạo hash mới"
    );
    assert_eq!(canon_forward.canonical_json, canon_reversed.canonical_json);
    assert_eq!(
        canon_forward.execution_order,
        canon_reversed.execution_order
    );
    assert_eq!(canon_forward.slots, canon_reversed.slots);
}

#[test]
fn verify_plan_lock_rejects_mutated_plan() {
    let graph = twelve_node_plan();
    let locked = canonicalize_plan(&graph, Some(&known_actors())).expect("khóa kế hoạch");
    verify_plan_lock(&graph, Some(&known_actors()), &locked.locked_plan_hash)
        .expect("bản không đổi phải qua được verify");

    let mut mutated = graph.clone();
    // Đổi target của một node sau khi khóa: cùng cấu trúc nhưng khác quyết định.
    mutated.nodes[5].intent = ActionIntent::Attack {
        target_id: entity("npc_intruder_1"),
    };
    let error = verify_plan_lock(&mutated, Some(&known_actors()), &locked.locked_plan_hash)
        .expect_err("kế hoạch bị sửa sau khi khóa phải bị từ chối");
    assert_eq!(error, PlanLockError::PlanLocked);

    // Đổi dependency cũng là sửa kế hoạch.
    let mut rewired = graph.clone();
    rewired.nodes[8].depends_on = vec![node_id(0)];
    assert_eq!(
        verify_plan_lock(&rewired, Some(&known_actors()), &locked.locked_plan_hash)
            .expect_err("đổi dependency phải bị từ chối"),
        PlanLockError::PlanLocked
    );
}

#[test]
fn pending_plan_round_trips_through_sqlite() {
    let graph = twelve_node_plan();
    let canonical = canonicalize_plan(&graph, Some(&known_actors())).expect("chuẩn hóa kế hoạch");
    let plan_json = serde_json::to_string(&graph).expect("PlanGraph phải serialize được");

    let mut conn = your_truyen::storage::open_in_memory_connection()
        .expect("mở được SQLite in-memory cho test");
    your_truyen::storage::run_migrations(&mut conn).expect("migration phải chạy được");

    conn.execute(
        "INSERT INTO pending_plans (
            revision, plan_id, scene_id, paused_at_node_id, plan_json,
            reason, created_at_game_time_ms, policy_version
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            3_i64,
            "plan_t62_sqlite",
            "scene_sect_gate",
            node_id(11).as_str(),
            plan_json,
            PlanPauseReason::WaitingForPlayer.as_str(),
            7_500_i64,
            your_truyen::domain::timeline_scheduler::PLAN_POLICY_VERSION,
        ],
    )
    .expect("chèn được hàng pending_plans");

    let (stored_json, stored_reason, stored_version): (String, String, String) = conn
        .query_row(
            "SELECT plan_json, reason, policy_version FROM pending_plans
             WHERE revision = ?1 AND plan_id = ?2",
            rusqlite::params![3_i64, "plan_t62_sqlite"],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("đọc lại được hàng pending_plans");

    assert_eq!(stored_reason, "waiting_for_player");
    assert_eq!(
        stored_version,
        your_truyen::domain::timeline_scheduler::PLAN_POLICY_VERSION
    );

    let stored_value: serde_json::Value =
        serde_json::from_str(&stored_json).expect("plan_json đọc lại phải là JSON hợp lệ");
    let restored =
        canonicalize_pending_plan(&stored_value).expect("plan_json đã lưu phải chuẩn hóa lại được");
    assert_eq!(
        restored.locked_plan_hash, canonical.locked_plan_hash,
        "hash sau khi qua SQLite phải trùng hash lúc duyệt"
    );
    assert_eq!(
        restored.locked_plan_hash_hex(),
        canonical.locked_plan_hash_hex()
    );
    assert_eq!(restored.execution_order.len(), NODE_COUNT);
}

#[test]
fn aggregate_reservations_stay_deterministic() {
    // Giữ chỗ khai trong PlanGraph chỉ được cộng dồn; từ chối số âm là việc của domain.
    let mut reservations: BTreeMap<PlanNodeId, ResourceReservation> = BTreeMap::new();
    for index in 0..NODE_COUNT {
        let mut by_resource = BTreeMap::new();
        by_resource.insert("stamina".to_string(), (index as i64) + 1);
        by_resource.insert("qi".to_string(), 2);
        reservations.insert(
            node_id(index),
            ResourceReservation {
                resources: by_resource,
            },
        );
    }

    let totals = ResourceReservation::aggregate(reservations.values())
        .expect("cộng dồn giữ chỗ không được tràn số");
    assert_eq!(totals.resources.get("qi"), Some(&(2 * NODE_COUNT as i64)));
    assert_eq!(
        totals.resources.get("stamina"),
        Some(&((NODE_COUNT as i64) * (NODE_COUNT as i64 + 1) / 2))
    );
    totals.validate().expect("tổng không âm phải hợp lệ");

    let negative = BTreeMap::from([("stamina".to_string(), -1_i64)]);
    let error = ResourceReservation {
        resources: negative,
    }
    .validate()
    .expect_err("giữ chỗ âm phải bị từ chối");
    assert!(matches!(error, PlanError::NegativeReservation { .. }));
}

// ===========================================================================
// T75 — cổng duyệt kế hoạch (`need_simulation`) trước TimelineScheduler.
//
// Bất biến nghiệm thu (`.plan/10` dòng T75, `.plan/11` LP06):
// 1. Cổng chặn scheduler tuyệt đối cho tới khi người chơi duyệt đúng hash.
// 2. Đồng hồ thực thi 180 giây **đứng yên** trong lúc chờ, chỉ chạy lại sau khi duyệt.
// 3. Chỉ `ApprovePlan` khớp đủ 5 danh tính + đúng hash mới khóa `locked_plan_hash`,
//    và scheduler chỉ được chạy **một lần**.
// 4. Hủy/sửa kết thúc lượt sạch, giữ nguyên `edited_plan_json` để trả lại composer.
// ===========================================================================

fn approval_identity() -> ApprovalIdentity {
    ApprovalIdentity {
        save_id: SaveId::new("save_t75").expect("SaveId hợp lệ"),
        request_id: RequestId::new("req_t75_approval").expect("RequestId hợp lệ"),
        expected_base_revision: Revision::new(42),
        generation: 7,
    }
}

const CANDIDATE_HASH: &str = "9f2c4d1e0b7a6358c1d2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f708192";

fn approve_command(hash: &str) -> ApprovalCommand {
    ApprovalCommand::Approve {
        identity: approval_identity(),
        approved_plan_hash: hash.to_string(),
    }
}

#[test]
fn approval_gate_blocks_scheduler_until_approved() {
    let mut gate = PlanApprovalGate::open(approval_identity(), CANDIDATE_HASH, 2_500, 10_000);

    assert_eq!(gate.state(), ApprovalGateState::AwaitingApproval);
    assert!(
        !gate.timeline_may_run(),
        "scheduler phải bị chặn khi còn chờ duyệt"
    );
    assert!(
        !gate.record_scheduler_run(),
        "không được ghi nhận chạy scheduler trước khi duyệt"
    );
    assert_eq!(gate.scheduler_runs(), 0);
    assert_eq!(gate.locked_plan_hash(), None);

    let outcome = gate
        .apply_outcome(&approve_command(CANDIDATE_HASH), 25_000)
        .expect("duyệt đúng hash phải thành công");
    assert_eq!(
        outcome,
        ApprovalOutcome::Approved {
            locked_plan_hash: CANDIDATE_HASH.to_string()
        }
    );
    assert!(gate.timeline_may_run());
    assert_eq!(gate.locked_plan_hash(), Some(CANDIDATE_HASH));
}

#[test]
fn approval_gate_freezes_execution_clock_while_waiting() {
    let mut gate = PlanApprovalGate::open(approval_identity(), CANDIDATE_HASH, 1_000, 5_000);

    // 179 giây chờ người chơi: đồng hồ thực thi vẫn đứng ở mốc trước khi chờ.
    let after_long_wait = 5_000 + APPROVAL_DEADLINE_MS - 1_000;
    assert_eq!(gate.active_execution_elapsed_ms(after_long_wait), 1_000);
    assert!(
        !gate.deadline_expired(after_long_wait, APPROVAL_DEADLINE_MS),
        "chờ duyệt không bao giờ được tính vào deadline thực thi"
    );
    assert_eq!(
        gate.frozen_ms(after_long_wait),
        APPROVAL_DEADLINE_MS - 1_000,
        "thời gian chờ phải được ghi nhận riêng"
    );

    // Duyệt tại mốc đó: đồng hồ chạy tiếp từ 1.000 ms, không cộng thời gian chờ.
    gate.apply_outcome(&approve_command(CANDIDATE_HASH), after_long_wait)
        .expect("duyệt phải thành công");
    assert_eq!(gate.active_execution_elapsed_ms(after_long_wait), 1_000);
    assert_eq!(
        gate.active_execution_elapsed_ms(after_long_wait + 2_000),
        3_000,
        "sau khi duyệt, đồng hồ chạy tiếp bình thường"
    );
    assert!(
        !gate.deadline_expired(after_long_wait + 2_000, APPROVAL_DEADLINE_MS),
        "3 giây thực thi vẫn còn xa deadline 180 giây"
    );
}

#[test]
fn approval_gate_runs_scheduler_exactly_once_after_approval() {
    let mut gate = PlanApprovalGate::open(approval_identity(), CANDIDATE_HASH, 0, 0);
    gate.apply_outcome(&approve_command(CANDIDATE_HASH), 1_000)
        .expect("duyệt phải thành công");

    assert!(gate.record_scheduler_run(), "lần chạy đầu phải được phép");
    assert_eq!(gate.scheduler_runs(), 1);
    assert!(
        !gate.record_scheduler_run(),
        "scheduler không bao giờ được chạy lần hai cho cùng một hash"
    );
    assert_eq!(gate.scheduler_runs(), 1);
}

#[test]
fn approval_gate_rejects_identity_mismatch_field_by_field() {
    let base = approval_identity();
    let cases: [(&'static str, ApprovalIdentity); 4] = [
        (
            "save_id",
            ApprovalIdentity {
                save_id: SaveId::new("save_khac").expect("SaveId hợp lệ"),
                ..base.clone()
            },
        ),
        (
            "request_id",
            ApprovalIdentity {
                request_id: RequestId::new("req_khac").expect("RequestId hợp lệ"),
                ..base.clone()
            },
        ),
        (
            "expected_base_revision",
            ApprovalIdentity {
                expected_base_revision: Revision::new(43),
                ..base.clone()
            },
        ),
        (
            "generation",
            ApprovalIdentity {
                generation: 8,
                ..base.clone()
            },
        ),
    ];

    for (field, identity) in cases {
        let mut gate = PlanApprovalGate::open(approval_identity(), CANDIDATE_HASH, 0, 0);
        let error = gate
            .apply_outcome(
                &ApprovalCommand::Approve {
                    identity,
                    approved_plan_hash: CANDIDATE_HASH.to_string(),
                },
                1_000,
            )
            .expect_err("danh tính lệch phải bị từ chối");
        assert_eq!(
            error,
            ApprovalGateError::IdentityMismatch { field },
            "phải báo đúng trường lệch"
        );
        assert_eq!(error.code(), "PLAN_APPROVAL_STALE");
        assert_eq!(
            gate.state(),
            ApprovalGateState::AwaitingApproval,
            "lệnh sai không được đổi trạng thái cổng"
        );
        assert!(gate.locked_plan_hash().is_none());
    }
}

#[test]
fn approval_gate_rejects_stale_plan_hash() {
    let mut gate = PlanApprovalGate::open(approval_identity(), CANDIDATE_HASH, 0, 0);
    let stale = "0000000000000000000000000000000000000000000000000000000000000000";

    let error = gate
        .apply_outcome(&approve_command(stale), 1_000)
        .expect_err("hash cũ phải bị từ chối");
    assert_eq!(
        error,
        ApprovalGateError::PlanHashMismatch {
            expected: CANDIDATE_HASH.to_string(),
            found: stale.to_string(),
        }
    );
    assert_eq!(error.code(), "PLAN_LOCKED");
    assert!(gate.locked_plan_hash().is_none());
    assert!(!gate.timeline_may_run(), "hash sai không được mở scheduler");
}

#[test]
fn approval_gate_refuses_double_apply() {
    let mut gate = PlanApprovalGate::open(approval_identity(), CANDIDATE_HASH, 0, 0);
    gate.apply_outcome(&approve_command(CANDIDATE_HASH), 1_000)
        .expect("duyệt lần đầu phải thành công");

    let error = gate
        .apply_outcome(&approve_command(CANDIDATE_HASH), 2_000)
        .expect_err("áp lần hai phải bị từ chối");
    assert_eq!(
        error,
        ApprovalGateError::NotAwaiting {
            state: ApprovalGateState::Approved
        }
    );
    assert_eq!(error.code(), "PLAN_GATE_NOT_AWAITING");

    // Cổng chưa mở cũng bị từ chối y như vậy.
    let mut idle = PlanApprovalGate::idle(approval_identity());
    let idle_error = idle
        .apply_outcome(&approve_command(CANDIDATE_HASH), 1_000)
        .expect_err("cổng chưa mở phải từ chối");
    assert_eq!(
        idle_error,
        ApprovalGateError::NotAwaiting {
            state: ApprovalGateState::Idle
        }
    );
    assert!(!idle.timeline_may_run());
}

#[test]
fn approval_gate_withdraw_on_edit_keeps_draft_and_never_runs_scheduler() {
    let mut gate = PlanApprovalGate::open(approval_identity(), CANDIDATE_HASH, 500, 1_000);
    let edited = r#"{"nodes":[{"id":"n1","actor_id":"player_1","intent":{"type":"inspect","target_id":null},"depends_on":[]}],"goal":"đi chậm lại"}"#;

    let outcome = gate
        .apply_outcome(
            &ApprovalCommand::RejectOrEdit {
                identity: approval_identity(),
                edited_plan_json: Some(edited.to_string()),
            },
            4_000,
        )
        .expect("hủy/sửa phải thành công");
    assert_eq!(
        outcome,
        ApprovalOutcome::Withdrawn {
            edited_plan_json: Some(edited.to_string())
        },
        "bản nháp người chơi sửa phải được trả lại nguyên văn"
    );
    assert_eq!(gate.state(), ApprovalGateState::Withdrawn);
    assert!(
        !gate.timeline_may_run(),
        "hủy thì scheduler không được chạy"
    );
    assert!(!gate.record_scheduler_run(), "hủy thì không ghi nhận chạy");
    assert_eq!(gate.scheduler_runs(), 0);
    assert_eq!(
        gate.frozen_ms(4_000),
        3_000,
        "thời gian chờ trước khi hủy vẫn phải được đo"
    );
    assert_eq!(
        gate.active_execution_elapsed_ms(4_000),
        500,
        "đồng hồ thực thi vẫn giữ mốc trước khi chờ sau khi hủy"
    );
}

#[test]
fn approval_gate_external_cancel_withdraws_cleanly() {
    let mut gate = PlanApprovalGate::open(approval_identity(), CANDIDATE_HASH, 0, 0);
    gate.withdraw(9_000);

    assert_eq!(gate.state(), ApprovalGateState::Withdrawn);
    assert!(!gate.record_scheduler_run());

    // Rút lui lần hai là no-op, không nhân đôi thời gian đóng băng.
    let frozen = gate.frozen_ms(20_000);
    gate.withdraw(20_000);
    assert_eq!(gate.frozen_ms(20_000), frozen);
    assert_eq!(gate.state(), ApprovalGateState::Withdrawn);
}
