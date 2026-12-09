//! Nghiệm thu T61: thứ tự timeline tất định, giữ chỗ tài nguyên theo cửa sổ và plan
//! tạm dừng round-trip (`.plan/17`, `.plan/26`).

use rand_chacha::ChaCha8Rng;
use rand_core::{Rng, SeedableRng};
use serde_json::json;

use your_truyen::domain::timeline_scheduler::*;

fn event(uid: &str, game_time_ms: i64, phase: TimelinePhase) -> TimelineEvent {
    TimelineEvent {
        event_uid: uid.to_string(),
        game_time_ms,
        phase,
        actor_id: "player_1".to_string(),
        kind: phase.as_str().to_string(),
        payload: json!({}),
        causality_id: None,
        policy_version: TIMELINE_POLICY_VERSION.to_string(),
    }
}

fn reservation(
    id: &str,
    key: &str,
    amount: i64,
    start_game_time_ms: i64,
    end_game_time_ms: i64,
) -> ResourceReservation {
    ResourceReservation {
        reservation_id: id.to_string(),
        resource: ReservationResource::Stamina,
        resource_key: key.to_string(),
        amount,
        start_game_time_ms,
        end_game_time_ms,
        is_released: false,
    }
}

fn uids(events: &[TimelineEvent]) -> Vec<&str> {
    events.iter().map(|e| e.event_uid.as_str()).collect()
}

/// Fisher–Yates tất định để tạo hoán vị lặp lại được (không thêm nguồn ngẫu nhiên).
fn shuffled(events: &[TimelineEvent], rng: &mut ChaCha8Rng) -> Vec<TimelineEvent> {
    let mut out = events.to_vec();
    for i in (1..out.len()).rev() {
        let j = (rng.next_u64() % (i as u64 + 1)) as usize;
        out.swap(i, j);
    }
    out
}

#[test]
fn timeline_same_timestamp_same_phase_orders_by_event_uid() {
    let mut events = vec![
        event("evt_c", 1_000, TimelinePhase::Attack),
        event("evt_a", 1_000, TimelinePhase::Attack),
        event("evt_b", 1_000, TimelinePhase::Attack),
    ];

    order_timeline_events(&mut events);
    assert_eq!(uids(&events), vec!["evt_a", "evt_b", "evt_c"]);

    // Đảo thứ tự đầu vào rồi sắp lại: kết quả không đổi.
    events.reverse();
    order_timeline_events(&mut events);
    assert_eq!(uids(&events), vec!["evt_a", "evt_b", "evt_c"]);
}

#[test]
fn timeline_phase_order_is_cast_move_attack_effect_interrupt_tick() {
    let order = [
        TimelinePhase::Cast,
        TimelinePhase::Move,
        TimelinePhase::Attack,
        TimelinePhase::Effect,
        TimelinePhase::Interrupt,
        TimelinePhase::Tick,
    ];

    // Đưa vào theo thứ tự đảo ngược để chắc chắn sort mới là thứ tạo ra kết quả.
    let mut events: Vec<TimelineEvent> = order
        .iter()
        .rev()
        .enumerate()
        .map(|(index, phase)| event(&format!("evt_{index:02}"), 5_000, *phase))
        .collect();

    order_timeline_events(&mut events);
    let resolved: Vec<TimelinePhase> = events.iter().map(|e| e.phase).collect();
    assert_eq!(resolved, order.to_vec());

    // Thứ tự Ord của enum phải trùng thứ tự khai báo.
    let mut compared = order.to_vec();
    compared.sort();
    assert_eq!(compared, order.to_vec());
}

#[test]
fn timeline_ordering_is_shuffle_invariant_over_50_seeds() {
    let base = vec![
        event("evt_09", 2_000, TimelinePhase::Effect),
        event("evt_01", 1_000, TimelinePhase::Cast),
        event("evt_07", 2_000, TimelinePhase::Attack),
        event("evt_03", 1_000, TimelinePhase::Tick),
        event("evt_05", 1_000, TimelinePhase::Attack),
        event("evt_02", 1_000, TimelinePhase::Move),
        event("evt_08", 2_000, TimelinePhase::Interrupt),
        event("evt_04", 1_500, TimelinePhase::Cast),
        event("evt_06", 2_000, TimelinePhase::Cast),
    ];

    let mut reference = base.clone();
    order_timeline_events(&mut reference);
    let expected = uids(&reference);

    for seed in 0..50u64 {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let mut permuted = shuffled(&base, &mut rng);
        order_timeline_events(&mut permuted);
        assert_eq!(uids(&permuted), expected, "seed {seed} lệch thứ tự");

        // Chạy lại lần hai trên kết quả đã sắp: vẫn y hệt (sort ổn định).
        order_timeline_events(&mut permuted);
        assert_eq!(uids(&permuted), expected, "seed {seed} lần hai lệch");
    }

    assert_eq!(
        expected,
        vec![
            "evt_01", "evt_02", "evt_05", "evt_03", "evt_04", "evt_06", "evt_07", "evt_09",
            "evt_08",
        ]
    );
}

#[test]
fn timeline_resolve_is_pure_and_idempotent() {
    let input = vec![
        event("evt_b", 3_000, TimelinePhase::Tick),
        event("evt_a", 3_000, TimelinePhase::Cast),
        event("evt_a", 3_000, TimelinePhase::Cast),
    ];

    let first = resolve_timeline(&input);
    let second = resolve_timeline(&first);

    assert_eq!(first, second);
    assert_eq!(uids(&first), vec!["evt_a", "evt_b"]);
    // Input gốc không bị thay đổi.
    assert_eq!(input[0].event_uid, "evt_b");
}

#[test]
fn timeline_kind_and_phase_strings_match_sql_check_constraint() {
    // Đúng thứ tự CHECK constraint / cột `kind` của migration 0014.
    let expected = ["cast", "move", "attack", "effect", "interrupt", "tick"];
    let actual: Vec<&str> = TimelinePhase::ALL.iter().map(|p| p.as_str()).collect();
    assert_eq!(actual, expected.to_vec());

    for phase in TimelinePhase::ALL {
        assert_eq!(TimelinePhase::parse(phase.as_str()), Ok(phase));
        let kind = TimelineEventKind::parse(phase.as_str()).expect("kind parse");
        assert_eq!(kind.as_str(), phase.as_str());
        assert_eq!(kind.phase(), phase);
    }
    assert_eq!(
        TimelinePhase::parse("AOE"),
        Err(TimelineError::UnknownPhase("AOE".to_string()))
    );
    assert_eq!(
        TimelineEventKind::parse("splash"),
        Err(TimelineError::UnknownPhase("splash".to_string()))
    );

    let evt = event("evt_1", 0, TimelinePhase::Cast);
    assert_eq!(evt.kind_enum(), Ok(TimelineEventKind::Cast));

    for resource in ReservationResource::ALL {
        assert_eq!(ReservationResource::parse(resource.as_str()), Ok(resource));
    }
    assert!(matches!(
        ReservationResource::parse("mana"),
        Err(TimelineError::UnknownResource(_))
    ));

    for reason in PlanPauseReason::ALL {
        assert_eq!(PlanPauseReason::parse(reason.as_str()), Ok(reason));
    }
    assert!(matches!(
        PlanPauseReason::parse("nap_time"),
        Err(TimelineError::UnknownPlanReason(_))
    ));
}

#[test]
fn reservation_overlapping_window_is_rejected() {
    let mut ledger = ReservationLedger::new();
    ledger.set_capacity(ReservationResource::Stamina, "player_1", 10);

    ledger
        .try_reserve(&reservation("res_1", "player_1", 6, 0, 1_000))
        .expect("6 <= 10 nên phải giữ được");
    assert_eq!(
        ledger.available(ReservationResource::Stamina, "player_1", 500),
        4
    );

    let overlap = ledger.try_reserve(&reservation("res_2", "player_1", 5, 500, 1_500));
    assert!(matches!(
        overlap,
        Err(TimelineError::InsufficientCapacity {
            capacity: 10,
            committed: 6,
            requested: 5,
            ..
        })
    ));
    // Giữ chỗ thất bại không được ghi vào sổ.
    assert!(ledger.reservation("res_2").is_none());
    assert_eq!(
        ledger.available(ReservationResource::Stamina, "player_1", 750),
        4
    );
}

#[test]
fn reservation_non_overlapping_window_is_accepted() {
    let mut ledger = ReservationLedger::new();
    ledger.set_capacity(ReservationResource::Stamina, "player_1", 10);

    ledger
        .try_reserve(&reservation("res_1", "player_1", 6, 0, 1_000))
        .expect("giữ chỗ đầu");
    // Bắt đầu đúng lúc cửa sổ trước kết thúc → không chồng lấn (nửa mở).
    ledger
        .try_reserve(&reservation("res_2", "player_1", 5, 1_000, 2_000))
        .expect("cửa sổ nối tiếp phải được nhận");

    assert_eq!(
        ledger.available(ReservationResource::Stamina, "player_1", 999),
        4
    );
    assert_eq!(
        ledger.available(ReservationResource::Stamina, "player_1", 1_000),
        5
    );
    assert_eq!(
        ledger.available(ReservationResource::Stamina, "player_1", 2_000),
        10
    );
}

#[test]
fn reservation_release_frees_the_window() {
    let mut ledger = ReservationLedger::new();
    ledger.set_capacity(ReservationResource::Stamina, "player_1", 10);

    ledger
        .try_reserve(&reservation("res_1", "player_1", 6, 0, 1_000))
        .unwrap();
    assert!(
        ledger
            .try_reserve(&reservation("res_2", "player_1", 5, 0, 1_000))
            .is_err()
    );

    ledger.release("res_1");
    assert!(
        ledger
            .reservation("res_1")
            .expect("vẫn giữ bản ghi")
            .is_released
    );
    assert_eq!(
        ledger.available(ReservationResource::Stamina, "player_1", 500),
        10
    );
    ledger
        .try_reserve(&reservation("res_2", "player_1", 5, 0, 1_000))
        .expect("sau khi release phải giữ được");
    assert_eq!(
        ledger.available(ReservationResource::Stamina, "player_1", 500),
        5
    );

    // Release mã không tồn tại là no-op (replay hàng đợi vẫn idempotent).
    ledger.release("res_missing");
}

#[test]
fn reservation_rejects_invalid_amounts_and_duplicate_ids() {
    let mut ledger = ReservationLedger::new();
    ledger.set_capacity(ReservationResource::Stamina, "player_1", 10);

    assert!(matches!(
        ledger.try_reserve(&reservation("res_neg", "player_1", -1, 0, 100)),
        Err(TimelineError::NegativeReservationAmount { .. })
    ));
    assert!(matches!(
        ledger.try_reserve(&reservation("res_empty", "player_1", 1, 500, 500)),
        Err(TimelineError::InvalidReservationWindow { .. })
    ));
    assert!(matches!(
        ledger.try_reserve(&reservation("res_rev", "player_1", 1, 900, 100)),
        Err(TimelineError::InvalidReservationWindow { .. })
    ));

    ledger
        .try_reserve(&reservation("res_dup", "player_1", 1, 0, 100))
        .unwrap();
    assert!(matches!(
        ledger.try_reserve(&reservation("res_dup", "player_1", 1, 200, 300)),
        Err(TimelineError::DuplicateReservation(_))
    ));

    // Tài nguyên chưa khai báo sức chứa coi như 0 → không giữ được.
    let mut qi = reservation("res_qi", "player_1", 1, 0, 100);
    qi.resource = ReservationResource::Qi;
    assert!(matches!(
        ledger.try_reserve(&qi),
        Err(TimelineError::InsufficientCapacity {
            capacity: 0,
            committed: 0,
            requested: 1,
            ..
        })
    ));
    assert_eq!(ledger.capacity(ReservationResource::Qi, "player_1"), 0);
}

#[test]
fn reservation_expiry_uses_story_time_only() {
    let held = reservation("res_1", "player_1", 3, 1_000, 2_000);

    // Trước cửa sổ và ngay trong cửa sổ: chưa hết hạn.
    assert!(!is_expired(&held, 0));
    assert!(!is_expired(&held, 999));
    assert!(!is_expired(&held, 1_000));
    assert!(!is_expired(&held, 1_999));
    // Chạm đúng mốc kết thúc: hết hạn (cửa sổ nửa mở).
    assert!(is_expired(&held, 2_000));
    // Sau đó rất lâu (save tải lại nhiều ngày sau) vẫn chỉ phụ thuộc mốc truyện.
    assert!(is_expired(&held, 99_999_999));

    // Cùng một mốc `now` phải cho cùng kết quả bất kể gọi lúc nào: tính thuần.
    assert_eq!(is_expired(&held, 2_500), is_expired(&held, 2_500));
}

#[test]
fn pending_plan_round_trips_losslessly_through_json() {
    let plan_json = json!({
        "nodes": [
            {
                "id": "node_1",
                "actor_id": "player_1",
                "intent": { "type": "move", "to_location_id": "loc_outer_courtyard" },
                "depends_on": [],
                "state": "pending"
            }
        ],
        "goal": "walk_out",
        "reservations": {}
    });

    let paused = pause_plan(
        "plan_1",
        "scene_courtyard",
        "node_1",
        plan_json.clone(),
        PlanPauseReason::WaitingForPlayer,
        4_200,
    );
    assert_eq!(paused.policy_version, PLAN_POLICY_VERSION);
    assert_eq!(paused.created_at_game_time_ms, 4_200);
    assert_eq!(paused.reason.as_str(), "waiting_for_player");

    let encoded = serde_json::to_string(&paused).expect("serialize pending plan");
    let decoded: PendingPlan = serde_json::from_str(&encoded).expect("deserialize pending plan");
    assert_eq!(decoded, paused);

    let resumed = resume_plan(&decoded, 4_200).expect("đúng mốc nên resume được");
    assert_eq!(resumed, plan_json);

    // Resume muộn hơn cũng phải trả lại đúng payload.
    assert_eq!(
        resume_plan(&decoded, 10_000).expect("resume muộn"),
        plan_json
    );
}

#[test]
fn pending_plan_from_the_future_is_rejected() {
    let paused = pause_plan(
        "plan_2",
        "scene_courtyard",
        "node_1",
        json!({ "nodes": [] }),
        PlanPauseReason::BlockedByEvent,
        9_000,
    );

    assert!(matches!(
        resume_plan(&paused, 8_999),
        Err(TimelineError::PlanCreatedInFuture {
            created_at_game_time_ms: 9_000,
            now_game_time_ms: 8_999,
        })
    ));
    assert!(resume_plan(&paused, 9_000).is_ok());

    let mut stale_policy = paused.clone();
    stale_policy.policy_version = "plan_policy_v0".to_string();
    assert!(matches!(
        resume_plan(&stale_policy, 9_000),
        Err(TimelineError::PolicyVersionMismatch { .. })
    ));
}

#[test]
fn pending_plan_json_canonicalizes_with_shared_helper() {
    let plan_json = json!({
        "nodes": [
            {
                "id": "tmp_b",
                "actor_id": "player_1",
                "intent": { "type": "move", "to_location_id": "loc_outer_courtyard" },
                "depends_on": []
            },
            {
                "id": "tmp_a",
                "actor_id": "npc_2",
                "intent": { "type": "move", "to_location_id": "loc_outer_courtyard" },
                "depends_on": []
            }
        ]
    });

    let canonical = canonicalize_pending_plan(&plan_json).expect("plan hợp lệ");
    assert_eq!(canonical.slots.len(), 2);
    assert_eq!(canonical.slots[0].slot_id.as_str(), "slot_1");

    // Payload rác phải báo lỗi chứ không panic.
    assert!(matches!(
        canonicalize_pending_plan(&json!({ "nodes": "oops" })),
        Err(TimelineError::InvalidPlanJson(_))
    ));
}

#[test]
fn timeline_policy_versions_are_the_sql_defaults() {
    assert_eq!(TIMELINE_POLICY_VERSION, "timeline_policy_v1");
    assert_eq!(PLAN_POLICY_VERSION, "plan_policy_v1");
    let evt = event("evt_1", 0, TimelinePhase::Cast);
    assert_eq!(evt.policy_version, "timeline_policy_v1");
}

// ---------------------------------------------------------------------------
// T64 — địch không toàn tri và không đứng đợi hết plan của người chơi
// ---------------------------------------------------------------------------

use your_truyen::domain::enemy_reaction::{
    ENEMY_REACTION_POLICY_VERSION, EnemyReactionInput, Perception, PerceptionChannel, ReactionKind,
    STALE_AFTER_MS, confidence_cap, decide_enemy_reaction, has_actionable_perception,
};

fn sight(at_game_time_ms: i64, confidence: u8) -> Perception {
    Perception {
        channel: PerceptionChannel::Sight,
        at_game_time_ms,
        player_visible: true,
        confidence,
    }
}

fn hearing(at_game_time_ms: i64, confidence: u8) -> Perception {
    Perception {
        channel: PerceptionChannel::Hearing,
        at_game_time_ms,
        player_visible: false,
        confidence,
    }
}

fn report(at_game_time_ms: i64, confidence: u8) -> Perception {
    Perception {
        channel: PerceptionChannel::Report,
        at_game_time_ms,
        player_visible: false,
        confidence,
    }
}

/// Địch dựng sự kiện Intercept bằng chính mốc `fire_at_game_time_ms` do domain trả về.
fn enemy_event(
    reaction_uid: &str,
    reaction: &your_truyen::domain::enemy_reaction::EnemyReaction,
) -> TimelineEvent {
    let mut evt = event(
        reaction_uid,
        reaction.fire_at_game_time_ms,
        TimelinePhase::Attack,
    );
    evt.actor_id = reaction.enemy_id.clone();
    evt.kind = TimelinePhase::Attack.as_str().to_string();
    evt.payload = json!({ "reaction": reaction.kind.as_str() });
    evt
}

#[test]
fn enemy_without_perception_is_idle_at_now() {
    let input = EnemyReactionInput {
        enemy_id: "enemy_1",
        now_game_time_ms: 7_500,
        perceptions: &[],
        cooldown_ms: 0,
        morale: 100,
        unarmed: false,
    };

    let reaction = decide_enemy_reaction(&input);
    assert_eq!(reaction.kind, ReactionKind::Idle);
    assert_eq!(reaction.fire_at_game_time_ms, 7_500);
    assert_eq!(reaction.effective_confidence, 0);
    assert!(!reaction.based_on_hearsay);
    assert!(!has_actionable_perception(&[], 7_500));
}

#[test]
fn enemy_ignores_perception_from_the_future() {
    let future = [sight(9_000, 100)];
    let now = 5_000;
    assert!(!has_actionable_perception(&future, now));

    let input = EnemyReactionInput {
        enemy_id: "enemy_1",
        now_game_time_ms: now,
        perceptions: &future,
        cooldown_ms: 0,
        morale: 100,
        unarmed: false,
    };
    let reaction = decide_enemy_reaction(&input);
    assert_eq!(
        reaction.kind,
        ReactionKind::Idle,
        "cảm nhận ở tương lai không được dùng"
    );
    assert_eq!(reaction.effective_confidence, 0);
    assert_eq!(reaction.fire_at_game_time_ms, now);

    // Chỉ cần một cảm nhận đã xảy ra là đủ hành động.
    let mixed = [sight(9_000, 100), sight(4_000, 100)];
    assert!(has_actionable_perception(&mixed, now));
}

#[test]
fn enemy_intercept_fires_at_now_before_player_plan_tail() {
    let now = 10_000;
    let perceptions = [sight(now, 90)];
    let input = EnemyReactionInput {
        enemy_id: "enemy_guard",
        now_game_time_ms: now,
        perceptions: &perceptions,
        cooldown_ms: 0,
        morale: 40,
        unarmed: false,
    };
    let reaction = decide_enemy_reaction(&input);
    assert_eq!(reaction.kind, ReactionKind::Intercept);
    assert_eq!(reaction.fire_at_game_time_ms, now);

    // Plan người chơi còn dài: cast mở đầu tại `now`, đuôi plan rất muộn.
    let mut timeline = vec![
        event("plan_tail", now + 5_000, TimelinePhase::Effect),
        event("plan_cast_open", now, TimelinePhase::Cast),
        enemy_event("enemy_intercept", &reaction),
    ];
    order_timeline_events(&mut timeline);

    let ordered = uids(&timeline);
    let enemy_index = ordered
        .iter()
        .position(|uid| *uid == "enemy_intercept")
        .expect("sự kiện địch phải còn trong timeline");
    let tail_index = ordered
        .iter()
        .position(|uid| *uid == "plan_tail")
        .expect("đuôi plan phải còn trong timeline");
    assert!(
        enemy_index < tail_index,
        "Intercept phải xảy ra trước đuôi plan: {ordered:?}"
    );
}

#[test]
fn enemy_strike_fires_at_now_before_long_player_cast() {
    let now = 2_000;
    let perceptions = [sight(now, 100)];
    let input = EnemyReactionInput {
        enemy_id: "enemy_assassin",
        now_game_time_ms: now,
        perceptions: &perceptions,
        cooldown_ms: 0,
        morale: 100,
        unarmed: false,
    };
    let reaction = decide_enemy_reaction(&input);
    assert_eq!(reaction.kind, ReactionKind::Strike);
    assert_eq!(reaction.fire_at_game_time_ms, now);

    let mut timeline = vec![
        event("player_cast_tail", now + 60_000, TimelinePhase::Attack),
        event("player_cast_start", now + 1, TimelinePhase::Cast),
        enemy_event("enemy_strike", &reaction),
    ];
    order_timeline_events(&mut timeline);

    let ordered: Vec<String> = uids(&timeline).into_iter().map(str::to_string).collect();
    assert_eq!(ordered[0], "enemy_strike");
    assert_eq!(ordered[1], "player_cast_start");
    assert_eq!(ordered[2], "player_cast_tail");

    // Kể cả khi đuôi plan đứng trước trong mảng đầu vào, thứ tự vẫn vậy.
    timeline.reverse();
    order_timeline_events(&mut timeline);
    assert_eq!(uids(&timeline), ordered);
}

#[test]
fn enemy_channel_caps_and_hearsay_flag() {
    assert_eq!(confidence_cap(PerceptionChannel::Sight), 100);
    assert!(confidence_cap(PerceptionChannel::Hearing) <= 70);
    assert!(confidence_cap(PerceptionChannel::Report) <= 50);
    assert!(confidence_cap(PerceptionChannel::Sight) > confidence_cap(PerceptionChannel::Hearing));
    assert!(confidence_cap(PerceptionChannel::Hearing) > confidence_cap(PerceptionChannel::Report));

    // Report khai 100 vẫn bị chặn trần và bị đánh dấu là tin đồn.
    let hearsay = [report(1_000, 100)];
    let input = EnemyReactionInput {
        enemy_id: "enemy_spy",
        now_game_time_ms: 1_000,
        perceptions: &hearsay,
        cooldown_ms: 0,
        morale: 100,
        unarmed: false,
    };
    let reaction = decide_enemy_reaction(&input);
    assert_eq!(
        reaction.effective_confidence,
        confidence_cap(PerceptionChannel::Report)
    );
    assert!(reaction.based_on_hearsay);
    assert!(
        !reaction.kind.is_immediate() || reaction.kind == ReactionKind::Search,
        "Report không đủ căn cứ để chặn/đánh: {:?}",
        reaction.kind
    );

    // Sight cùng mốc thì giữ nguyên 100 và không bị coi là tin đồn.
    let direct = [sight(1_000, 100)];
    let direct_input = EnemyReactionInput {
        enemy_id: "enemy_guard",
        now_game_time_ms: 1_000,
        perceptions: &direct,
        cooldown_ms: 0,
        morale: 100,
        unarmed: false,
    };
    let direct_reaction = decide_enemy_reaction(&direct_input);
    assert_eq!(direct_reaction.effective_confidence, 100);
    assert!(!direct_reaction.based_on_hearsay);

    // Nghe thấy cũng bị chặn trần.
    let heard = [hearing(1_000, 100)];
    let heard_input = EnemyReactionInput {
        enemy_id: "enemy_scout",
        now_game_time_ms: 1_000,
        perceptions: &heard,
        cooldown_ms: 0,
        morale: 100,
        unarmed: false,
    };
    assert_eq!(
        decide_enemy_reaction(&heard_input).effective_confidence,
        confidence_cap(PerceptionChannel::Hearing)
    );
}

#[test]
fn enemy_stale_sight_decays_monotonically() {
    let perception = sight(0, 100);
    let at = |age_ms: i64| {
        let input = EnemyReactionInput {
            enemy_id: "enemy_guard",
            now_game_time_ms: age_ms,
            perceptions: std::slice::from_ref(&perception),
            cooldown_ms: 0,
            morale: 40,
            unarmed: false,
        };
        decide_enemy_reaction(&input).effective_confidence
    };

    // Trong ngưỡng cũ: giữ nguyên.
    assert_eq!(at(0), 100);
    assert_eq!(at(STALE_AFTER_MS), 100);

    // Quá ngưỡng: giảm đơn điệu, không bao giờ tăng.
    let mut previous = at(STALE_AFTER_MS);
    let mut age = STALE_AFTER_MS;
    while age < STALE_AFTER_MS * 8 {
        age += 250;
        let current = at(age);
        assert!(
            current <= previous,
            "tuổi {age}ms phải không tăng tin cậy: {previous} -> {current}"
        );
        previous = current;
    }
    assert!(previous < at(STALE_AFTER_MS), "cũ hơn phải kém tin cậy hơn");
    assert!(age > STALE_AFTER_MS);
}

#[test]
fn enemy_cooldown_yields_idle() {
    let now = 1_000;
    let perceptions = [sight(now, 100)];
    let input = EnemyReactionInput {
        enemy_id: "enemy_guard",
        now_game_time_ms: now,
        perceptions: &perceptions,
        cooldown_ms: 1,
        morale: 100,
        unarmed: false,
    };
    let reaction = decide_enemy_reaction(&input);
    assert_eq!(reaction.kind, ReactionKind::Idle);
    assert_eq!(reaction.fire_at_game_time_ms, now);
}

#[test]
fn enemy_morale_and_unarmed_shape_reaction() {
    let now = 3_000;
    let perceptions = [sight(now, 100)];
    let decide = |morale: u8, unarmed: bool| {
        decide_enemy_reaction(&EnemyReactionInput {
            enemy_id: "enemy_1",
            now_game_time_ms: now,
            perceptions: &perceptions,
            cooldown_ms: 0,
            morale,
            unarmed,
        })
    };

    assert_eq!(decide(20, false).kind, ReactionKind::Retreat);
    assert_eq!(decide(0, false).kind, ReactionKind::Retreat);
    assert_eq!(decide(100, false).kind, ReactionKind::Strike);
    assert_eq!(
        decide(100, true).kind,
        ReactionKind::Intercept,
        "tay không thì không bao giờ Strike"
    );
    assert_eq!(decide(20, true).kind, ReactionKind::Retreat);

    // Không thấy người chơi thì tối đa là dò tìm, không chặn đường.
    let no_contact = [hearing(now, 100)];
    let reaction = decide_enemy_reaction(&EnemyReactionInput {
        enemy_id: "enemy_1",
        now_game_time_ms: now,
        perceptions: &no_contact,
        cooldown_ms: 0,
        morale: 100,
        unarmed: false,
    });
    assert_eq!(reaction.kind, ReactionKind::Search);
}

#[test]
fn enemy_decision_is_deterministic_and_order_invariant() {
    let now = 4_000;
    let base = vec![
        sight(now - 100, 80),
        hearing(now - 50, 70),
        report(now, 50),
        sight(now - 500, 60),
    ];
    let decide = |perceptions: &[Perception]| {
        decide_enemy_reaction(&EnemyReactionInput {
            enemy_id: "enemy_1",
            now_game_time_ms: now,
            perceptions,
            cooldown_ms: 0,
            morale: 60,
            unarmed: false,
        })
    };

    let first = decide(&base);
    let second = decide(&base);
    assert_eq!(first, second, "cùng input phải cùng output");

    let mut rng = ChaCha8Rng::seed_from_u64(64);
    let mut reference = first;
    for seed in 0..25u64 {
        let mut permutation = base.clone();
        for i in (1..permutation.len()).rev() {
            let j = (rng.next_u64() % (i as u64 + 1)) as usize;
            permutation.swap(i, j);
        }
        let reaction = decide(&permutation);
        assert_eq!(reaction, reference, "seed {seed} lệch kết quả");
        reference = reaction;
    }
}

#[test]
fn enemy_reaction_kind_metadata_is_total_and_distinct() {
    assert_eq!(ReactionKind::ALL.len(), 5);
    assert_eq!(ENEMY_REACTION_POLICY_VERSION, "enemy_reaction_v1");

    let mut strings: Vec<&str> = ReactionKind::ALL.iter().map(|k| k.as_str()).collect();
    strings.sort_unstable();
    strings.dedup();
    assert_eq!(strings.len(), 5, "as_str phải phân biệt");

    let mut labels: Vec<&str> = ReactionKind::ALL.iter().map(|k| k.label_vi()).collect();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), 5, "label_vi phải phân biệt");

    for kind in ReactionKind::ALL {
        assert!(!kind.as_str().is_empty());
        assert!(!kind.label_vi().is_empty());
        assert_eq!(kind.is_immediate(), kind != ReactionKind::Idle);
    }

    let mut channels: Vec<&str> = PerceptionChannel::ALL.iter().map(|c| c.as_str()).collect();
    channels.sort_unstable();
    channels.dedup();
    assert_eq!(channels.len(), 3);
    for channel in PerceptionChannel::ALL {
        assert!(!channel.label_vi().is_empty());
        assert_eq!(
            channel.allows_intercept(),
            channel == PerceptionChannel::Sight
        );
    }
}
