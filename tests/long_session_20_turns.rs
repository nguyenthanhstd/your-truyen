//! Phiên chơi dài 20 lượt qua **backend thật** (`DatabaseCoordinatorBackend`).
//!
//! Mục tiêu (S3): chứng minh chuỗi 20 lượt liên tiếp — di chuyển, tu luyện, trò chuyện,
//! kể chuyện thuần — đều đi hết đường ống: router → resolver Rust → `FinalVerifier` →
//! commit, mỗi lượt đúng **một** `loop_1` (không đốt vòng sửa nào), revision tiến 1:1,
//! và khối RAG (`## TRI THỨC LIÊN QUAN (TRUY HỒI RAG)`) thật sự có mặt trong prompt.

mod support;

use support::long_session::{
    HARNESS_SAVE_ID, LongSession, informational_payload, interact_payload, practice_payload,
};
use your_truyen::domain::cultivation_resolver::PRACTICE_SESSION_MS;

const RAG_HEADER: &str = "\n## TRI THỨC LIÊN QUAN (TRUY HỒI RAG)\n";

/// Thời gian một lượt kể chuyện thuần trôi (Rust chốt, không theo model đề xuất).
const NARRATIVE_MS: u64 = your_truyen::domain::narrative_effect_resolver::NARRATIVE_TURN_ELAPSED_MS;

/// Câu người chơi cho từng loại lượt (đã đối chiếu `route_player_intent`).
const MOVE_OUT: &str = "Đi tới Ngoại Viện";
const MOVE_BACK: &str = "Đi về Sơn Môn";
const PRACTICE: &str = "Ta ngồi thiền tu luyện";
const INTERACT: &str = "Ta trò chuyện với Đệ tử trực cổng 002";
/// Lượt kể chuyện thuần. Câu này **nguyên văn** nằm trong `doc_loc_sect_gate` nên truy vấn
/// RAG (`MATCH` nối `AND` mọi token) chắc chắn trúng, đồng thời không khớp địa điểm/NPC
/// nào ⇒ router trả `NeedsSimulation` ⇒ biên nhận rỗng 0 ms.
const CHITCHAT: &str = "Bậc đá ngàn cấp phủ rêu phong";

#[tokio::test]
async fn twenty_turn_session_commits_every_turn() {
    use your_truyen::engine::coordinator::CoordinatorBackend;

    let mut session = LongSession::new().await;
    // Đồng hồ truyện cộng dồn qua từng lượt; `clock_label` phải bám đúng tổng này.
    let mut accumulated_ms: u64 = 0;
    // Đếm thật số lượt tu luyện đã chạy. Bản cũ suy ra từ `cultivation_progress / 10`,
    // nhưng `practice_gain` giờ phụ thuộc cấp nên phép chia đó vô nghĩa.
    let mut practice_count: u32 = 0;

    let initial = session
        .backend
        .load_save(session.save_id.clone())
        .await
        .unwrap();
    assert_eq!(initial.revision.as_u64(), 1);
    assert!(initial.recent_turns.is_empty());

    for turn in 1..=20u64 {
        let req_id = format!("turn_long_{turn:02}");
        let at_gate = current_location_is(&session, "loc_sect_gate");

        // Luân phiên bốn loại lượt; mọi lượt đều phải qua đường ống thật.
        let kind = match turn % 5 {
            0 => TurnKind::Practice,
            1 => TurnKind::Information,
            2 => TurnKind::MoveOut,
            3 => TurnKind::Interact,
            _ => TurnKind::MoveBack,
        };

        let (text, expected_ms) = match kind {
            // Đi ra Ngoại Viện: chỉ hợp lệ khi đang ở Sơn Môn.
            TurnKind::MoveOut if at_gate => {
                session.queue_move(&req_id, "loc_sect_gate", "loc_outer_courtyard");
                (MOVE_OUT, Some(3000u64))
            }
            // Đi về Sơn Môn: chỉ hợp lệ khi đang ở Ngoại Viện.
            TurnKind::MoveBack if !at_gate => {
                session.queue_move(&req_id, "loc_outer_courtyard", "loc_sect_gate");
                (MOVE_BACK, Some(3000u64))
            }
            TurnKind::Practice if at_gate && practice_count < 3 => {
                let payload = practice_payload(&session.snapshot(), &req_id, session.revision);
                session.queue_payload(payload);
                practice_count += 1;
                (PRACTICE, Some(PRACTICE_SESSION_MS))
            }
            TurnKind::Interact if !at_gate => {
                session.queue_payload(interact_payload(&req_id, session.revision));
                (INTERACT, Some(0u64))
            }
            // Mọi nhánh còn lại (kể cả khi vị trí không khớp) về lượt kể chuyện thuần,
            // vì router không thấy thao tác tất định nên biên nhận rỗng, và Rust cộng
            // đúng 15 phút cho lượt kể chuyện.
            _ => {
                session.queue_payload(informational_payload(
                    &req_id,
                    session.revision,
                    "Thiên Đạo lặng thinh nhìn xuống, mây trắng cuộn qua đỉnh núi.",
                ));
                (CHITCHAT, Some(NARRATIVE_MS))
            }
        };

        let view = session.run_turn(text, &req_id).await;
        assert_eq!(
            view.elapsed_game_ms,
            expected_ms.unwrap(),
            "lượt {req_id} ({kind:?}) sai thời gian trôi"
        );
        assert!(
            !view.clock_label.is_empty(),
            "lượt {req_id} phải có mốc thời gian"
        );
        accumulated_ms += view.elapsed_game_ms;
        assert_eq!(
            view.clock_label,
            your_truyen::domain::game_clock::format_clock(accumulated_ms),
            "mốc thời gian phải cộng dồn đơn điệu qua {turn} lượt"
        );
        assert!(!view.blocks.is_empty(), "lượt {req_id} phải có tường thuật");
        assert_eq!(
            view.turn_id.as_u64(),
            turn,
            "lượt {req_id} phải là turn thứ {turn}"
        );
    }

    // 20 lượt ⇒ revision 21, turn_counter 20.
    assert_eq!(session.revision, 21);

    // Một `loop_1` cho mỗi lượt: không vòng sửa nào bị đốt.
    let flags = session.provider.recorded_loop_flags();
    assert_eq!(flags.len(), 20, "phải đúng 20 lời gọi model");
    assert!(
        flags.iter().all(|f| f == "loop_1"),
        "không lượt nào được phải sửa lại, nhận {flags:?}"
    );

    // Khối RAG phải thật sự vào prompt (S3: "tăng số lần RAG").
    let prompt_text = session.all_prompt_text();
    assert!(
        prompt_text.contains(RAG_HEADER),
        "prompt phải chứa khối truy hồi RAG"
    );
    assert!(
        prompt_text.contains("world/locations/loc_sect_gate.md"),
        "khối RAG phải trích được tài liệu Sơn Môn cho câu hỏi mô tả bậc đá"
    );

    // Trạng thái bền trên đĩa: revision + turn_counter + vị trí hiện tại.
    let conn = session.reopen();
    let (revision, turn_counter): (i64, i64) = conn
        .query_row(
            "SELECT revision, turn_counter FROM save_meta WHERE save_id = ?1",
            [HARNESS_SAVE_ID],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(revision, 21);
    assert_eq!(turn_counter, 20);

    let snapshot = your_truyen::storage::snapshot_reader::read_world_snapshot(
        &conn,
        your_truyen::domain::ids::Revision::new(21),
    )
    .unwrap();
    let player = snapshot
        .characters
        .get(&your_truyen::domain::ids::EntityId::new("player_1").unwrap())
        .unwrap();
    assert_eq!(
        player.stats.cultivation_progress,
        your_truyen::domain::level_curve::practice_gain(2),
        "3 lượt tu luyện: +50 (cấp 1) → +50 chạm ngưỡng need(1)=100 ⇒ đột phá cấp 2, \
         tiến độ tiêu hết về 0 → +practice_gain(2) ở cấp 2"
    );
    assert_eq!(
        player.cultivation.stage, 2,
        "hai lượt tu luyện đầu phải đủ ngưỡng need(1)=100 để đột phá lên cấp 2"
    );
}

#[derive(Debug, Clone, Copy)]
enum TurnKind {
    MoveOut,
    MoveBack,
    Practice,
    Interact,
    Information,
}

fn current_location_is(session: &LongSession, expected: &str) -> bool {
    let conn = session.reopen();
    let snapshot = your_truyen::storage::snapshot_reader::read_world_snapshot(
        &conn,
        your_truyen::domain::ids::Revision::new(session.revision),
    )
    .unwrap();
    snapshot
        .characters
        .get(&your_truyen::domain::ids::EntityId::new("player_1").unwrap())
        .is_some_and(|c| c.location_id.as_str() == expected)
}
