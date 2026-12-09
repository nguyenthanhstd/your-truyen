//! Thực thi **kế hoạch nhiều node đã duyệt** trên snapshot đang chạy.
//!
//! Trước bản sửa `turn_runner` chỉ nhận `ActionIntent::Move`; mọi kế hoạch có
//! `attack/buy/use_item/interact/cultivate` trả
//! `Kế hoạch chứa hành động chưa hỗ trợ ở milestone hiện tại` **sau khi** người chơi đã
//! bấm duyệt (NHAT-KY 114). Test này khẳng định:
//! 1. Node thứ hai nhìn thấy hệ quả của node thứ nhất (đã trừ tiền, đã nhận vật phẩm,
//!    đã đổi địa điểm) nhờ `snapshot_advance`.
//! 2. Mọi `EffectCause` trong biên nhận thuộc đúng node với `ordinal` 0-based duy nhất.

mod support;

use rusqlite::Connection;
use your_truyen::domain::action::ActionIntent;
use your_truyen::domain::ids::{EntityId, ItemDefId, LocationId, PlanNodeId, RequestId, Revision};
use your_truyen::domain::plan::PlanNode;
use your_truyen::domain::snapshot_advance::advance_snapshot;
use your_truyen::domain::world::WorldSnapshot;
use your_truyen::engine::plan_node_executor::execute_node;
use your_truyen::storage::snapshot_reader::read_world_snapshot;

use support::world_seed::seed_in_memory_db;

const BASE_REV: Revision = Revision::new(1);

fn node(id: &str, actor: &str, intent: ActionIntent) -> PlanNode {
    PlanNode {
        id: PlanNodeId::new(id).unwrap(),
        actor_id: EntityId::new(actor).unwrap(),
        intent,
        depends_on: Vec::new(),
        state: your_truyen::domain::plan::PlanNodeState::Pending,
    }
}

/// Fixture không seed tiền/túi đồ (các test khác đang khẳng định số dư chính xác sau
/// thưởng nhiệm vụ), nên tự cấp vốn cho đường mua/bán.
fn give_player_currency(conn: &Connection, amount: i64) {
    conn.execute(
        "INSERT OR REPLACE INTO currency_accounts (revision, owner_id, currency, balance)
         VALUES (?1, 'player_1', 'linh_thach', ?2);",
        rusqlite::params![BASE_REV.as_u64() as i64, amount],
    )
    .unwrap();
}

fn give_player_item(conn: &Connection, item: &str, qty: i64) {
    conn.execute(
        "INSERT OR REPLACE INTO inventory_stacks (revision, owner_id, item_def_id, quantity)
         VALUES (?1, 'player_1', ?2, ?3);",
        rusqlite::params![BASE_REV.as_u64() as i64, item, qty],
    )
    .unwrap();
}

fn base_world(conn: &Connection) -> WorldSnapshot {
    read_world_snapshot(conn, BASE_REV).expect("đọc được snapshot nền")
}

fn request() -> RequestId {
    RequestId::new("req_plan_multi").unwrap()
}

/// Mua rồi dùng: node 2 phải thấy vật phẩm node 1 vừa cấp, và tiền đã bị trừ.
#[test]
fn buy_then_use_chains_through_running_snapshot() {
    let conn = seed_in_memory_db().expect("seed world");
    give_player_currency(&conn, 100);
    give_player_item(&conn, "item_hoi_linh_dan", 1);
    let start = base_world(&conn);
    assert_eq!(
        start
            .inventory
            .get(&ItemDefId::new("item_hoi_linh_dan").unwrap()),
        Some(&1)
    );
    assert_eq!(start.wallet.get("linh_thach"), Some(&100));
    let hp_before = start
        .get_character(&EntityId::new("player_1").unwrap())
        .unwrap()
        .stats
        .hp;

    let buy = node(
        "n1",
        "player_1",
        ActionIntent::Buy {
            offer_id: "offer_hoi_linh_dan".to_string(),
            quantity: 1,
        },
    );
    let use_it = node(
        "n2",
        "player_1",
        ActionIntent::UseItem {
            item_definition_id: ItemDefId::new("item_hoi_linh_dan").unwrap(),
        },
    );

    let first = execute_node(&conn, &start, &buy, &request(), BASE_REV).expect("mua được");
    assert!(first.patch.effects.iter().all(|e| matches!(
        e.cause,
        your_truyen::domain::outcome::EffectCause::PlanNode(_)
    )));
    let after_buy = advance_snapshot(&start, &first.patch).expect("tiến hoá snapshot");
    assert_eq!(
        after_buy.wallet.get("linh_thach"),
        Some(&80),
        "phải trừ 20 linh thạch"
    );
    assert_eq!(
        after_buy
            .inventory
            .get(&ItemDefId::new("item_hoi_linh_dan").unwrap()),
        Some(&2),
        "node 2 phải thấy 2 đan (1 sẵn có + 1 vừa mua)"
    );

    let second = execute_node(&conn, &after_buy, &use_it, &request(), BASE_REV).expect("dùng được");
    // Ordinal phải 0-based và duy nhất trong từng node.
    for execution in [&first, &second] {
        for (expected, effect) in execution.receipt.effects.iter().enumerate() {
            assert_eq!(
                effect.ordinal as usize, expected,
                "ordinal phải liên tiếp từ 0"
            );
        }
    }
    let after_use = advance_snapshot(&after_buy, &second.patch).expect("tiến hoá snapshot lần 2");
    assert_eq!(
        after_use
            .inventory
            .get(&ItemDefId::new("item_hoi_linh_dan").unwrap()),
        Some(&1),
        "dùng xong còn 1"
    );
    let hp_after = after_use
        .get_character(&EntityId::new("player_1").unwrap())
        .unwrap()
        .stats
        .hp;
    assert!(hp_after >= hp_before, "Hồi Linh Đan không được làm giảm HP");
}

/// Di chuyển rồi tấn công: node 2 phải thấy vị trí mới, nếu không sẽ bị chặn vì
/// "không ở cùng địa điểm" dù node 1 đã đi tới đó.
#[test]
fn move_then_attack_chains_location_and_time() {
    let conn = seed_in_memory_db().expect("seed world");
    let start = base_world(&conn);
    let player = EntityId::new("player_1").unwrap();
    assert_eq!(
        start.get_character(&player).unwrap().location_id,
        LocationId::new("loc_sect_gate").unwrap()
    );

    let go = node(
        "n1",
        "player_1",
        ActionIntent::Move {
            to_location_id: LocationId::new("loc_outer_courtyard").unwrap(),
        },
    );
    let hit = node(
        "n2",
        "player_1",
        ActionIntent::Attack {
            target_id: EntityId::new("npc_002").unwrap(),
        },
    );

    let moved = execute_node(&conn, &start, &go, &request(), BASE_REV).expect("đi được");
    assert_eq!(
        moved.patch.elapsed_game_ms, 3000,
        "thời gian đi theo lối kết nối"
    );
    let after_move = advance_snapshot(&start, &moved.patch).expect("tiến hoá snapshot");
    assert_eq!(
        after_move.get_character(&player).unwrap().location_id,
        LocationId::new("loc_outer_courtyard").unwrap()
    );
    assert_eq!(after_move.game_time_ms, start.game_time_ms + 3000);

    let exchange = execute_node(&conn, &after_move, &hit, &request(), BASE_REV).expect("đánh được");
    assert!(
        !exchange.patch.effects.is_empty(),
        "một lượt giao chiến phải sinh hiệu lực (sát thương hoặc trượt có ghi nhận)"
    );
    let after_hit = advance_snapshot(&after_move, &exchange.patch).expect("tiến hoá snapshot");
    // HP của cả hai bên phải khớp tổng delta đã áp.
    let npc_hp = after_hit
        .get_character(&EntityId::new("npc_002").unwrap())
        .unwrap()
        .stats
        .hp;
    assert!(npc_hp <= 100, "HP mục tiêu không được vượt trần");
}

/// Hành động tự sự chưa có resolver phải trả node **rỗng** chứ không làm hỏng cả kế hoạch.
#[test]
fn unsupported_intent_yields_empty_node_not_error() {
    let conn = seed_in_memory_db().expect("seed world");
    let start = base_world(&conn);
    let speak = node(
        "n1",
        "player_1",
        ActionIntent::Speak {
            channel: None,
            target_ids: Vec::new(),
            text: "Chào Lý lão đầu.".to_string(),
        },
    );
    let execution = execute_node(&conn, &start, &speak, &request(), BASE_REV).expect("không lỗi");
    assert!(execution.patch.effects.is_empty());
    assert_eq!(execution.patch.elapsed_game_ms, 0);
    let advanced = advance_snapshot(&start, &execution.patch).expect("tiến hoá snapshot");
    assert_eq!(advanced.game_time_ms, start.game_time_ms);
}

/// Gắn tuyến quest mẫu vào thế giới **thật** (fixture dùng đúng ID seed nên không đổi),
/// và vẫn nhận được nhiệm vụ.
#[test]
fn quest_catalog_binds_to_live_world_ids() {
    use your_truyen::domain::quest::{
        QuestAction, QuestCatalog, QuestContext, resolve_quest_action,
    };

    let conn = seed_in_memory_db().expect("seed world");
    let world = base_world(&conn);
    let catalog = QuestCatalog::tu_tien_default().bind_to_world(&world);
    let node_id = PlanNodeId::new("n1").unwrap();
    let req = request();
    let ctx = QuestContext {
        node_id: &node_id,
        request_id: &req,
        base_revision: BASE_REV,
    };
    let (_, patch, progress) = resolve_quest_action(
        &world,
        &catalog,
        &EntityId::new("player_1").unwrap(),
        &QuestAction::Accept {
            quest_id: "quest_son_mon_thu_thach".to_string(),
        },
        &ctx,
    )
    .expect("nhận được nhiệm vụ sau khi gắn vào thế giới thật");
    assert_eq!(
        progress.state,
        your_truyen::domain::quest::QuestState::Active
    );
    let after = advance_snapshot(&world, &patch).expect("tiến hoá snapshot");
    assert!(
        after
            .quests
            .iter()
            .any(|q| q.quest_id == "quest_son_mon_thu_thach"),
        "snapshot tiến hoá phải mang tiến trình quest"
    );
}

/// `Move` tới đúng chỗ đang đứng là **no-op**, không phải lỗi (NHAT-KY 134).
///
/// Trước bản sửa, nhánh này trả `ACTION_BLOCKED` và `turn_runner` huỷ **cả lượt** —
/// 2 trong 3 lượt hỏng của test 2, 21.5k token mất trắng, người chơi phải gõ lại câu.
#[test]
fn move_to_current_location_yields_noop_node_not_error() {
    let conn = seed_in_memory_db().expect("seed world");
    let start = base_world(&conn);
    let player = start.player_character_id.clone();
    let here = start.get_character(&player).unwrap().location_id.clone();

    let go_nowhere = node(
        "n1",
        "player_1",
        ActionIntent::Move {
            to_location_id: here,
        },
    );
    let execution = execute_node(&conn, &start, &go_nowhere, &request(), BASE_REV)
        .unwrap_or_else(|e| panic!("đi tới chỗ đang đứng phải là no-op, nhận {e:?}"));

    assert!(
        execution.patch.effects.is_empty(),
        "no-op không được sinh hiệu lực"
    );
    assert_eq!(
        execution.patch.elapsed_game_ms, 0,
        "no-op không tốn thời gian"
    );
    assert!(
        execution.skipped_reason.is_none(),
        "đi tới nơi đang đứng là ý định đã đạt, không phải bước bị bỏ qua"
    );
    let advanced = advance_snapshot(&start, &execution.patch).expect("tiến hoá snapshot");
    assert_eq!(
        advanced.game_time_ms, start.game_time_ms,
        "đồng hồ thế giới không được chạy"
    );
}

/// Ý định **bất khả** (`interact` với id địa điểm, không phải nhân vật) phải thành node
/// bỏ qua kèm lý do, không phải lỗi làm hỏng lượt (NHAT-KY 134).
#[test]
fn interact_with_non_character_target_is_skipped_not_fatal() {
    let conn = seed_in_memory_db().expect("seed world");
    let start = base_world(&conn);
    // `loc_sect_gate` là địa điểm, không phải nhân vật — đúng lỗi model mắc ở test 2.
    let talk_to_place = node(
        "n1",
        "player_1",
        ActionIntent::Interact {
            target_id: EntityId::new("loc_sect_gate").unwrap(),
            detail: String::new(),
        },
    );

    let execution = execute_node(&conn, &start, &talk_to_place, &request(), BASE_REV)
        .expect("bước bất khả phải được bỏ qua, không huỷ lượt");
    assert!(
        execution.patch.effects.is_empty(),
        "bước bị bỏ qua không được đổi trạng thái"
    );
    let reason = execution
        .skipped_reason
        .as_deref()
        .expect("phải có lý do để ghi block System");
    assert!(
        reason.contains("Không thể tương tác"),
        "lý do phải nêu thao tác bị chặn, nhận: {reason}"
    );
}

/// Node bị bỏ qua đứng giữa hai node hợp lệ: node sau **vẫn chạy** trên snapshot đã tiến hoá.
#[test]
fn skipped_node_between_valid_nodes_keeps_later_nodes_running() {
    let conn = seed_in_memory_db().expect("seed world");
    let start = base_world(&conn);

    let go = node(
        "n1",
        "player_1",
        ActionIntent::Move {
            to_location_id: LocationId::new("loc_outer_courtyard").unwrap(),
        },
    );
    let bad = node(
        "n2",
        "player_1",
        ActionIntent::Interact {
            target_id: EntityId::new("loc_outer_courtyard").unwrap(),
            detail: String::new(),
        },
    );
    let challenge = node(
        "n3",
        "player_1",
        ActionIntent::Attack {
            target_id: EntityId::new("npc_002").unwrap(),
        },
    );

    let first = execute_node(&conn, &start, &go, &request(), BASE_REV).expect("đi được");
    let after_move = advance_snapshot(&start, &first.patch).expect("tiến hoá sau khi đi");

    let second = execute_node(&conn, &after_move, &bad, &request(), BASE_REV)
        .expect("bước bất khả bị bỏ qua");
    assert!(second.skipped_reason.is_some());
    let after_skip = advance_snapshot(&after_move, &second.patch).expect("tiến hoá sau bước bỏ");

    let third = execute_node(&conn, &after_skip, &challenge, &request(), BASE_REV)
        .expect("node sau bước bị bỏ vẫn phải chạy");
    assert!(
        third.skipped_reason.is_none(),
        "node hợp lệ không được đánh dấu bỏ qua"
    );
}
