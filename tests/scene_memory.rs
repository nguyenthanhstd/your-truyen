//! Nghiệm thu T56 — scene memory đúng revision (`.plan/18`, `.plan/24`).
//!
//! Năm bất biến được kiểm ở đây:
//! 1. Trạng thái cảnh là **per-revision** — đọc revision cũ trả đúng người tham gia cũ.
//! 2. Summary chỉ là cache: đổi summary không đổi fingerprint và không đụng số liệu.
//! 3. Deadline là **giờ truyện** — mở lại save không tự làm deadline chạy/đóng cảnh.
//! 4. Người tham gia round-trip đủ role/position/is_present.
//! 5. Goals + pending plan/transfer JSON round-trip; cảnh đóng bị loại khỏi danh sách mở.

use your_truyen::engine::scene_memory::*;
use your_truyen::storage::connection::open_in_memory_connection;
use your_truyen::storage::migrations::run_migrations;

fn migrated() -> rusqlite::Connection {
    let mut conn = open_in_memory_connection().expect("in-memory conn");
    run_migrations(&mut conn).expect("migrations");
    conn
}

fn scene(scene_id: &str) -> SceneState {
    SceneState {
        scene_id: scene_id.to_string(),
        location_id: "loc_outer_courtyard".to_string(),
        activity: "đứng chờ trước sân".to_string(),
        started_at_game_time_ms: 12_000,
        deadline_game_time_ms: Some(12_000 + 60_000),
        is_open: true,
        summary: "Ngươi đứng trước sân, đệ tử 002 đã tới.".to_string(),
        pending_transfer: None,
        pending_plan: None,
        goals: SceneGoals::default(),
        participants: Vec::new(),
        policy_version: SCENE_POLICY_VERSION.to_string(),
    }
}

fn participant(entity_id: &str, role: ParticipantRole) -> ScopedParticipant {
    ScopedParticipant {
        entity_id: entity_id.to_string(),
        role,
        activity: "quan sát".to_string(),
        position: Some((1, 2)),
        is_present: true,
    }
}

#[test]
fn scene_memory_is_per_revision() {
    let conn = migrated();

    let mut rev5 = scene("scene_courtyard");
    rev5.participants = vec![
        participant("player_1", ParticipantRole::Protagonist),
        participant("npc_002", ParticipantRole::Neutral),
    ];
    write_scene(&conn, 5, &rev5).expect("write at revision 5");

    let mut rev6 = scene("scene_courtyard");
    rev6.activity = "rời sân sang ngoại viện".to_string();
    rev6.participants = vec![
        participant("player_1", ParticipantRole::Protagonist),
        participant("npc_003", ParticipantRole::Hostile),
    ];
    write_scene(&conn, 6, &rev6).expect("write at revision 6");

    let back5 = read_scene(&conn, 5, "scene_courtyard").expect("read revision 5");
    assert_eq!(
        back5
            .participants
            .iter()
            .map(|p| p.entity_id.as_str())
            .collect::<Vec<_>>(),
        vec!["npc_002", "player_1"]
    );
    assert_eq!(back5.activity, "đứng chờ trước sân");

    let back6 = read_scene(&conn, 6, "scene_courtyard").expect("read revision 6");
    assert_eq!(
        back6
            .participants
            .iter()
            .map(|p| p.entity_id.as_str())
            .collect::<Vec<_>>(),
        vec!["npc_003", "player_1"]
    );
    assert_eq!(back6.activity, "rời sân sang ngoại viện");
    assert_ne!(fingerprint_scene(&back5), fingerprint_scene(&back6));
}

#[test]
fn scene_memory_summary_does_not_change_fingerprint() {
    let mut a = scene("scene_courtyard");
    a.goals = SceneGoals {
        short_term: vec!["hỏi tên đệ tử".to_string()],
        long_term: vec!["nhập nội môn".to_string()],
    };
    a.participants = vec![participant("player_1", ParticipantRole::Protagonist)];

    // Summary sai lệch hoàn toàn (bịa HP, bịa người chết) nhưng structured y nguyên.
    let mut b = a.clone();
    b.summary = "Ngươi đã chết, HP 0/100, đệ tử 002 phản bội và kế hoạch bị hủy.".to_string();
    b.summary.push_str(&"bịa".repeat(500));

    assert_eq!(fingerprint_scene(&a), fingerprint_scene(&b));

    let conn = migrated();
    write_scene(&conn, 7, &a).expect("write authoritative scene");
    write_scene(&conn, 7, &b).expect("overwrite with wrong summary");

    let back = read_scene(&conn, 7, "scene_courtyard").expect("read back");
    assert_eq!(back.summary, b.summary);
    assert_eq!(back.deadline_game_time_ms, a.deadline_game_time_ms);
    assert_eq!(back.goals, a.goals);
    assert_eq!(fingerprint_scene(&back), fingerprint_scene(&a));
}

#[test]
fn scene_memory_deadline_uses_story_time() {
    let conn = migrated();

    let mut stale = scene("scene_courtyard");
    // Deadline ở quá khứ xa so với đồng hồ máy, nhưng vẫn là "tương lai" của giờ truyện.
    stale.deadline_game_time_ms = Some(-86_400_000);
    write_scene(&conn, 11, &stale).expect("write stale deadline");

    // "Mở lại save" nhiều lần: đọc đi đọc lại không được đóng cảnh hay đổi mốc.
    for _ in 0..3 {
        let reopened = read_scene(&conn, 11, "scene_courtyard").expect("reopen scene");
        assert!(reopened.is_open, "đọc lại không được tự đóng cảnh");
        assert_eq!(reopened.deadline_game_time_ms, Some(-86_400_000));
        assert_eq!(
            reopened.started_at_game_time_ms,
            stale.started_at_game_time_ms
        );

        let open = read_open_scenes(&conn, 11).expect("open scenes");
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].scene_id, "scene_courtyard");
    }

    let reopened = read_scene(&conn, 11, "scene_courtyard").expect("reopen scene");
    // Chỉ lượt chơi (giờ truyện do engine cấp) mới được coi là quá hạn.
    ensure_deadline_still_open(&reopened, -86_400_001).expect("trước mốc thì còn hạn");
    assert!(matches!(
        ensure_deadline_still_open(&reopened, -86_400_000),
        Err(SceneError::DeadlineInPast { .. })
    ));
}

#[test]
fn scene_memory_participants_round_trip() {
    let conn = migrated();

    let mut state = scene("scene_courtyard");
    state.participants = vec![
        ScopedParticipant {
            entity_id: "player_1".to_string(),
            role: ParticipantRole::Protagonist,
            activity: "thi triển kiếm quyết".to_string(),
            position: Some((-3, 7)),
            is_present: true,
        },
        ScopedParticipant {
            entity_id: "npc_002".to_string(),
            role: ParticipantRole::Ally,
            activity: "giữ cổng".to_string(),
            position: None,
            is_present: false,
        },
        ScopedParticipant {
            entity_id: "npc_003".to_string(),
            role: ParticipantRole::Neutral,
            activity: "".to_string(),
            position: Some((0, 0)),
            is_present: true,
        },
        ScopedParticipant {
            entity_id: "npc_004".to_string(),
            role: ParticipantRole::Hostile,
            activity: "phục kích".to_string(),
            position: Some((i32::MIN, i32::MAX)),
            is_present: true,
        },
        ScopedParticipant {
            entity_id: "npc_005".to_string(),
            role: ParticipantRole::Bystander,
            activity: "bán thuốc".to_string(),
            position: None,
            is_present: false,
        },
    ];

    write_scene(&conn, 3, &state).expect("write participants");
    let back = read_scene(&conn, 3, "scene_courtyard").expect("read participants");
    // Thứ tự đọc là theo `entity_id` (ổn định giữa các lần), nội dung phải trùng khít.
    let mut expected = state.participants.clone();
    expected.sort_by(|a, b| a.entity_id.cmp(&b.entity_id));
    assert_eq!(back.participants, expected);

    for role in ParticipantRole::ALL {
        assert_eq!(ParticipantRole::parse(role.as_str()), Some(role));
    }
    assert_eq!(
        ParticipantRole::parse(" Protagonist "),
        Some(ParticipantRole::Protagonist)
    );
    assert_eq!(ParticipantRole::parse("kẻ thù"), None);

    let write_again = read_scene(&conn, 3, "scene_courtyard").expect("second read is stable");
    assert_eq!(fingerprint_scene(&back), fingerprint_scene(&write_again));
}

#[test]
fn scene_memory_goals_round_trip() {
    let conn = migrated();

    let mut state = scene("scene_courtyard");
    state.goals = SceneGoals {
        short_term: vec!["hỏi tên đệ tử".to_string(), "tìm nước uống".to_string()],
        long_term: vec!["nhập nội môn".to_string()],
    };
    write_scene(&conn, 4, &state).expect("write goals");

    let back = read_scene(&conn, 4, "scene_courtyard").expect("read goals");
    assert_eq!(back.goals, state.goals);

    // `SceneGoals` mặc định ghi ra `{"short_term":[],"long_term":[]}` — đọc lại vẫn rỗng.
    write_scene(&conn, 5, &scene("scene_courtyard")).expect("write empty goals");
    let empty = read_scene(&conn, 5, "scene_courtyard").expect("read empty goals");
    assert_eq!(empty.goals, SceneGoals::default());
}

#[test]
fn scene_memory_pending_plan_round_trip() {
    let conn = migrated();

    let mut none_plan = scene("scene_courtyard");
    none_plan.pending_transfer = None;
    none_plan.pending_plan = None;
    write_scene(&conn, 8, &none_plan).expect("write scene without pending");

    let back = read_scene(&conn, 8, "scene_courtyard").expect("read without pending");
    assert!(back.pending_plan.is_none());
    assert!(back.pending_transfer.is_none());

    let mut with_pending = scene("scene_courtyard");
    with_pending.pending_plan = Some(serde_json::json!({
        "plan_id": "plan_7",
        "goal": "vượt cổng ngoại viện",
        "steps": [{"kind": "move", "target": "loc_inner_hall"}],
        "approved": false
    }));
    with_pending.pending_transfer = Some(serde_json::json!({
        "kind": "scene_transfer",
        "to_location_id": "loc_inner_hall",
        "reason": "được gọi vào"
    }));
    write_scene(&conn, 9, &with_pending).expect("write scene with pending");

    let back = read_scene(&conn, 9, "scene_courtyard").expect("read with pending");
    assert_eq!(back.pending_plan, with_pending.pending_plan);
    assert_eq!(back.pending_transfer, with_pending.pending_transfer);

    // Xoá pending plan ở cùng revision phải ghi NULL lại được (không dính giá trị cũ).
    with_pending.pending_plan = None;
    write_scene(&conn, 9, &with_pending).expect("clear pending plan");
    let cleared = read_scene(&conn, 9, "scene_courtyard").expect("read cleared");
    assert!(cleared.pending_plan.is_none());
    assert_eq!(cleared.pending_transfer, with_pending.pending_transfer);
}

#[test]
fn scene_memory_closed_scene_excluded_from_open_list() {
    let conn = migrated();

    let mut open_a = scene("scene_a_courtyard");
    open_a.participants = vec![participant("player_1", ParticipantRole::Protagonist)];
    write_scene(&conn, 2, &open_a).expect("write open scene a");

    let mut open_b = scene("scene_b_hall");
    open_b.location_id = "loc_inner_hall".to_string();
    write_scene(&conn, 2, &open_b).expect("write open scene b");

    let mut closed = scene("scene_c_gate");
    closed.location_id = "loc_sect_gate".to_string();
    closed.is_open = false;
    write_scene(&conn, 2, &closed).expect("write closed scene");

    let open = read_open_scenes(&conn, 2).expect("read open list");
    assert_eq!(
        open.iter().map(|s| s.scene_id.as_str()).collect::<Vec<_>>(),
        vec!["scene_a_courtyard", "scene_b_hall"]
    );
    assert!(open.iter().all(|s| s.is_open));

    // Cảnh đóng vẫn đọc được trực tiếp — đó là bằng chứng lịch sử, không phải rác.
    let back = read_scene(&conn, 2, "scene_c_gate").expect("closed scene still readable");
    assert!(!back.is_open);
    assert_eq!(back.location_id, "loc_sect_gate");

    // Revision khác chưa có cảnh nào.
    assert!(
        read_open_scenes(&conn, 1)
            .expect("empty revision")
            .is_empty()
    );
}

#[test]
fn scene_memory_missing_scene_is_not_found() {
    let conn = migrated();

    let error = read_scene(&conn, 0, "scene_khong_ton_tai").expect_err("must be NotFound");
    assert!(matches!(error, SceneError::NotFound(ref id) if id == "scene_khong_ton_tai"));

    write_scene(&conn, 1, &scene("scene_courtyard")).expect("write scene");
    let other_revision = read_scene(&conn, 2, "scene_courtyard").expect_err("other revision");
    assert!(matches!(other_revision, SceneError::NotFound(_)));
}

#[test]
fn scene_memory_rejects_invalid_summary_and_duplicate_participants() {
    let conn = migrated();

    let mut too_long = scene("scene_courtyard");
    too_long.summary = "a".repeat(MAX_SCENE_SUMMARY_CHARS + 1);
    assert!(matches!(
        write_scene(&conn, 1, &too_long),
        Err(SceneError::InvalidSummary(_))
    ));

    let mut with_nul = scene("scene_courtyard");
    with_nul.summary = "tóm tắt\0hỏng".to_string();
    assert!(matches!(
        write_scene(&conn, 1, &with_nul),
        Err(SceneError::InvalidSummary(_))
    ));

    let mut duplicated = scene("scene_courtyard");
    duplicated.participants = vec![
        participant("player_1", ParticipantRole::Protagonist),
        participant("player_1", ParticipantRole::Ally),
    ];
    assert!(matches!(
        write_scene(&conn, 1, &duplicated),
        Err(SceneError::Domain(_))
    ));

    // Mọi lần ghi hỏng đều không để lại dòng dở.
    assert!(matches!(
        read_scene(&conn, 1, "scene_courtyard"),
        Err(SceneError::NotFound(_))
    ));
}

#[test]
fn scene_memory_write_in_tx_rolls_back_with_caller_transaction() {
    let conn = migrated();

    {
        let tx = conn.unchecked_transaction().expect("begin tx");
        write_scene_in_tx(&tx, 1, &scene("scene_courtyard")).expect("write in tx");
        // Caller bỏ transaction không commit → không được rò dữ liệu ra ngoài.
        drop(tx);
    }

    assert!(matches!(
        read_scene(&conn, 1, "scene_courtyard"),
        Err(SceneError::NotFound(_))
    ));

    let tx = conn.unchecked_transaction().expect("begin tx");
    write_scene_in_tx(&tx, 1, &scene("scene_courtyard")).expect("write in tx");
    tx.commit().expect("commit");
    assert_eq!(
        read_scene(&conn, 1, "scene_courtyard")
            .expect("after commit")
            .scene_id,
        "scene_courtyard"
    );
}
