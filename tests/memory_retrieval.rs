//! Nghiệm thu T57 (guide runtime) + T58 (retrieval & knowledge theo góc nhìn).
//!
//! Sáu bất biến được kiểm ở đây:
//! 1. Guide luôn được nạp bản mới nhất: `upsert_guide` tự tính lại `sha256` và bump
//!    `source_revision`, export cũ luôn phát hiện được.
//! 2. Guide **không** là nguồn quyền OS: mọi hàm chỉ làm việc trên struct đã nạp.
//! 3. Lời đồn không bao giờ trả về như fact, và chỉ hiện khi `allow_rumors`.
//! 4. Claim ngoài `known_by_json` của góc nhìn là vô hình — không lọt vào snippet.
//! 5. Sửa nội dung không được khớp chỉ mục cũ (re-index xóa dòng cũ trước).
//! 6. Tiếng Việt không phân biệt hoa/thường và ngân sách truy hồi được tôn trọng.

use your_truyen::engine::knowledge::*;
use your_truyen::storage::connection::open_in_memory_connection;
use your_truyen::storage::migrations::run_migrations;
use your_truyen::storage::rag_guides::*;
use your_truyen::storage::sha256_hex;

fn migrated() -> rusqlite::Connection {
    let mut conn = open_in_memory_connection().expect("in-memory conn");
    run_migrations(&mut conn).expect("migrations");
    conn
}

// ---------------------------------------------------------------------------
// T57 — guide runtime
// ---------------------------------------------------------------------------

fn guide(path: &str, revision: i64, body: &str) -> GuideResource {
    GuideResource::new(
        format!("guide_{path}"),
        path,
        "Runtime README",
        "Tóm tắt runtime cơ bản.",
        body,
        revision,
        "2026-01-01T00:00:00Z",
    )
}

fn player_scope() -> PerspectiveScope {
    PerspectiveScope {
        reader_visibility_allowlist: vec![ReaderVisibility::PlayerVisible],
        allowed_entity_ids: vec!["player".to_string()],
        allow_rumors: false,
    }
}

fn default_budget() -> RetrievalBudget {
    RetrievalBudget::new(DEFAULT_RETRIEVAL_BUDGET_CHARS, 10)
}

fn join_snippets(hits: &[KnowledgeHit]) -> String {
    hits.iter()
        .map(|h| h.snippet.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn guides_upsert_recomputes_sha_and_bumps_revision() {
    let conn = migrated();
    let mut first = guide("world/rag/README.md", 5, "Body một.");
    first.sha256 = "hash-caller-sai".to_string();
    upsert_guide(&conn, &first).expect("upsert 1");

    let stored = load_guide(&conn, "world/rag/README.md")
        .expect("load")
        .expect("phải có");
    assert_eq!(stored.source_revision, 5);
    assert_eq!(stored.sha256, sha256_hex("Body một."));
    assert_ne!(stored.sha256, "hash-caller-sai");

    // Ghi với revision thấp hơn phải bị bump — revision không bao giờ lùi.
    upsert_guide(&conn, &guide("world/rag/README.md", 2, "Body hai.")).expect("upsert 2");
    let stored = load_guide(&conn, "world/rag/README.md")
        .expect("load")
        .expect("phải có");
    assert_eq!(stored.source_revision, 6);
    assert_eq!(stored.sha256, sha256_hex("Body hai."));

    // Caller đưa revision cao hơn thì tôn trọng.
    upsert_guide(&conn, &guide("world/rag/README.md", 40, "Body ba.")).expect("upsert 3");
    let stored = load_guide(&conn, "world/rag/README.md")
        .expect("load")
        .expect("phải có");
    assert_eq!(stored.source_revision, 40);
}

#[test]
fn guides_dedup_keeps_newest_revision_deterministically() {
    let mut old = guide("a.md", 1, "Nội dung trùng nhau.");
    old.guide_id = "guide_a".to_string();
    let mut mid = guide("b.md", 3, "Nội dung trùng nhau.");
    mid.guide_id = "guide_b".to_string();
    let mut newest = guide("c.md", 9, "Nội dung trùng nhau.");
    newest.guide_id = "guide_c".to_string();

    let kept = dedup_guides_for_prompt(&[old, mid, newest.clone()]);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].guide_id, "guide_c");
    assert_eq!(kept[0].source_revision, 9);

    // Hòa revision → giữ `guide_id` nhỏ hơn, kết quả tất định.
    let mut twin = newest.clone();
    twin.guide_id = "guide_0".to_string();
    let kept = dedup_guides_for_prompt(&[newest, twin]);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].guide_id, "guide_0");
}

#[test]
fn guides_export_contains_summary_and_revision() {
    let conn = migrated();
    upsert_guide(&conn, &guide("AGENT.md", 7, "Thân guide hiện tại.")).expect("upsert");
    let stored = load_guide(&conn, "AGENT.md").expect("load").expect("có");
    let md = export_guide_markdown(&stored);

    assert!(md.starts_with("# Runtime README\n"));
    assert!(
        md.contains("Tóm tắt runtime cơ bản."),
        "export thiếu summary"
    );
    assert!(md.contains("source_revision: 7"), "export thiếu revision");
    assert!(md.contains("Thân guide hiện tại."));
}

#[test]
fn guides_stale_export_is_detectable_after_body_change() {
    let conn = migrated();
    upsert_guide(&conn, &guide("AGENT.md", 1, "Bản cũ.")).expect("upsert 1");
    let old = load_guide(&conn, "AGENT.md").expect("load").expect("có");
    let old_md = export_guide_markdown(&old);

    upsert_guide(&conn, &guide("AGENT.md", 1, "Bản mới.")).expect("upsert 2");
    let new = load_guide(&conn, "AGENT.md").expect("load").expect("có");
    let new_md = export_guide_markdown(&new);

    assert_ne!(old_md, new_md, "export phải đổi khi body đổi");
    assert!(!old_md.contains("Bản mới."));
    assert!(new.source_revision > old.source_revision);
    assert!(new_md.contains(&format!("source_revision: {}", new.source_revision)));
}

#[test]
fn guides_are_not_os_permissions() {
    // `path` trỏ tới nơi không tồn tại. Guide vẫn hoạt động bình thường vì module này
    // không mở tệp/không `canonicalize`/không suy ra quyền đọc-ghi đĩa từ `path`.
    let ghost_path = "__khong_ton_tai__/world/rag/README.md";
    let ghost = GuideResource::new(
        "guide_ghost",
        ghost_path,
        "Ghost guide",
        "Guide không có trên đĩa.",
        "Nội dung vẫn dùng được.",
        3,
        "2026-01-01T00:00:00Z",
    );

    let kept = dedup_guides_for_prompt(std::slice::from_ref(&ghost));
    assert_eq!(kept.len(), 1);
    let md = export_guide_markdown(&ghost);
    assert!(md.contains("Nội dung vẫn dùng được."));
    assert!(md.contains("Guide không có trên đĩa."));
    assert!(!std::path::Path::new(ghost_path).exists());
}

#[test]
fn guides_list_and_load_round_trip() {
    let conn = migrated();
    assert!(list_guides(&conn).expect("list").is_empty());

    upsert_guide(&conn, &guide("scenes/current.md", 1, "Cảnh hiện tại.")).expect("a");
    upsert_guide(&conn, &guide("world/rag/AGENT.md", 2, "AGENT runtime.")).expect("b");

    let all = list_guides(&conn).expect("list");
    assert_eq!(all.len(), 2);
    assert!(all.windows(2).all(|w| w[0].guide_id <= w[1].guide_id));
    assert!(load_guide(&conn, "khong-co.md").expect("load").is_none());
    assert_eq!(
        load_guide(&conn, "scenes/current.md")
            .expect("load")
            .expect("có")
            .source_revision,
        1
    );
}

#[test]
fn guides_reject_empty_body_and_report_policy_version() {
    let conn = migrated();
    assert!(matches!(
        upsert_guide(&conn, &guide("empty.md", 1, "   ")),
        Err(RagGuideError::EmptyBody)
    ));
    assert!(list_guides(&conn).expect("list").is_empty());
    assert_eq!(GUIDE_POLICY_VERSION, "guide_policy_v1");
}

// ---------------------------------------------------------------------------
// T58 — retrieval & knowledge theo góc nhìn
// ---------------------------------------------------------------------------

#[test]
fn knowledge_rumor_is_never_returned_as_fact() {
    let conn = migrated();
    index_claim(
        &conn,
        &ClaimRow::new(
            1,
            "claim_rumor",
            "npc_1",
            "đã đánh cắp",
            "linh thạch của tông môn",
            EpistemicStatus::Rumor,
            &["player"],
        ),
    )
    .expect("index");

    // Chiều 1: chưa cho phép đọc lời đồn → không thấy gì.
    let hidden = retrieve(&conn, "đánh cắp", &player_scope(), &default_budget()).expect("retrieve");
    assert!(hidden.is_empty(), "lời đồn lộ khi allow_rumors = false");

    // Chiều 2: cho phép → hiện, nhưng status phải giữ nguyên Rumor.
    let mut scope = player_scope();
    scope.allow_rumors = true;
    let shown =
        retrieve(&conn, "đánh cắp", &scope, &default_budget()).expect("retrieve khi cho phép");
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].epistemic_status, EpistemicStatus::Rumor);
    assert_ne!(shown[0].epistemic_status, EpistemicStatus::Fact);
}

#[test]
fn knowledge_secret_claim_never_leaks_through_snippet() {
    let conn = migrated();
    index_claim(
        &conn,
        &ClaimRow::new(
            1,
            "claim_secret",
            "npc_2",
            "giữ bí mật",
            "secret_phrase nằm trong hầm ngầm",
            EpistemicStatus::Fact,
            &["npc_2"],
        ),
    )
    .expect("index");

    let claim = ClaimRow::new(
        1,
        "claim_secret",
        "npc_2",
        "giữ bí mật",
        "secret_phrase nằm trong hầm ngầm",
        EpistemicStatus::Fact,
        &["npc_2"],
    );
    assert!(!is_claim_visible(&claim, &player_scope()));

    let mut scope = player_scope();
    scope.allowed_entity_ids = vec!["player".to_string()];
    let hits = retrieve(&conn, "secret_phrase", &scope, &default_budget()).expect("retrieve");
    assert!(hits.is_empty(), "claim ngoài known_by phải vô hình");

    let all_snippets = join_snippets(&hits);
    assert!(!all_snippets.contains("secret_phrase"));
}

#[test]
fn knowledge_reindex_never_serves_stale_content() {
    let conn = migrated();
    index_document(&conn, "doc_1", 1, "Lore", "sương mù dày đặc").expect("index 1");
    index_document(&conn, "doc_1", 2, "Lore", "nắng gắt").expect("index 2");

    let stale = retrieve(&conn, "sương", &player_scope(), &default_budget()).expect("retrieve");
    assert!(stale.is_empty(), "chỉ mục cũ còn khớp sau khi sửa nội dung");

    let fresh = retrieve(&conn, "nắng", &player_scope(), &default_budget()).expect("retrieve");
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].revision, 2);
    assert_eq!(fresh[0].source, KnowledgeSource::Document);
}

#[test]
fn knowledge_vietnamese_is_case_insensitive() {
    let conn = migrated();
    index_document(&conn, "doc_vn", 1, "Thời tiết", "Sương Mù phủ kín sơn cốc").expect("index");

    for query in ["sương mù", "SƯƠNG MÙ", "Sương Mù", "sưƠng mÙ"] {
        let hits = retrieve(&conn, query, &player_scope(), &default_budget()).expect("retrieve");
        assert_eq!(hits.len(), 1, "truy vấn `{query}` phải khớp");
    }
}

#[test]
fn knowledge_budget_caps_hits_and_snippet_chars() {
    let conn = migrated();
    for i in 0..6 {
        index_document(
            &conn,
            &format!("doc_{i}"),
            1,
            "Lore",
            "sương mù kéo dài trên đỉnh núi rất dài và còn nhiều chữ phía sau nữa",
        )
        .expect("index");
    }

    let budget = RetrievalBudget::new(60, 2);
    let hits = retrieve(&conn, "sương", &player_scope(), &budget).expect("retrieve");
    assert!(!hits.is_empty(), "ngân sách nhỏ vẫn phải trả được hit");
    assert!(hits.len() <= 2, "vượt max_hits: {}", hits.len());
    let total: usize = hits.iter().map(|h| h.snippet.chars().count()).sum();
    assert!(total <= 60, "tổng snippet {total} vượt max_chars 60");

    // Ngân sách 0 → không trả gì thay vì panic.
    let zero = RetrievalBudget::new(0, 0);
    assert!(
        retrieve(&conn, "sương", &player_scope(), &zero)
            .expect("retrieve")
            .is_empty()
    );
}

#[test]
fn retrieval_finds_fact_in_truncated_two_document_history() {
    // Lịch sử bị cắt chỉ còn 2 document: fact vẫn phải tìm được, không phụ thuộc
    // "lịch sử đầy đủ".
    let conn = migrated();
    index_document(
        &conn,
        "doc_a",
        3,
        "Ghi chép",
        "Hắc Long bị phong ấn dưới vực",
    )
    .expect("a");
    index_document(&conn, "doc_b", 3, "Ghi chép", "Trưởng lão rời tông môn").expect("b");

    let hits = retrieve(&conn, "phong ấn", &player_scope(), &default_budget()).expect("retrieve");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].record_id, "doc_a");
    assert_eq!(hits[0].revision, 3);
    assert_eq!(hits[0].epistemic_status, EpistemicStatus::Fact);
}

#[test]
fn retrieval_events_are_scoped_and_searchable() {
    let conn = migrated();
    index_event(
        &conn,
        "evt_1",
        1,
        "battle",
        "Đệ tử 002 chém gãy trường kiếm",
    )
    .expect("index");

    let hits =
        retrieve(&conn, "trường kiếm", &player_scope(), &default_budget()).expect("retrieve");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source, KnowledgeSource::Event);
    assert_eq!(hits[0].record_id, "evt_1");

    // Góc nhìn không có lớp hiển thị nào → không thấy document/event.
    let blind = PerspectiveScope::default();
    assert!(
        retrieve(&conn, "trường kiếm", &blind, &default_budget())
            .expect("retrieve")
            .is_empty()
    );
}

#[test]
fn knowledge_empty_query_and_unparsable_status_fail_closed() {
    let conn = migrated();
    assert!(matches!(
        retrieve(&conn, "   ", &player_scope(), &default_budget()),
        Err(KnowledgeError::EmptyQuery)
    ));
    assert!(matches!(
        retrieve(&conn, "", &player_scope(), &default_budget()),
        Err(KnowledgeError::EmptyQuery)
    ));

    // Claim có body khớp nhưng không còn dòng nguồn (hoặc status lạ) → bỏ, không đoán.
    conn.execute(
        "INSERT INTO claims_fts (claim_id, revision, subject_id, body_lower)
         VALUES ('claim_orphan', 9, 'npc_9', 'linh thạch bí mật');",
        [],
    )
    .expect("seed orphan fts row");
    let hits = retrieve(&conn, "linh thạch", &player_scope(), &default_budget()).expect("retrieve");
    assert!(hits.is_empty(), "claim không có dòng nguồn phải bị bỏ");
    assert_eq!(KNOWLEDGE_POLICY_VERSION, "knowledge_policy_v1");
}

#[test]
fn retrieval_quotes_fts_syntax_injection() {
    let conn = migrated();
    index_document(&conn, "doc_q", 1, "Lore", "kiếm khí rít trong gió").expect("index");

    // Nếu token không được quote, các mảnh cú pháp FTS dưới đây sẽ làm câu lệnh lỗi.
    for hostile in [
        "* NEAR( \"kiếm\" -",
        "kiếm\" OR \"x",
        "kiếm AND NOT (",
        "^{kiếm}",
    ] {
        let hits = retrieve(&conn, hostile, &player_scope(), &default_budget())
            .unwrap_or_else(|e| panic!("cú pháp FTS `{hostile}` làm lỗi: {e}"));
        assert!(hits.len() <= 1, "truy vấn `{hostile}` trả quá nhiều hit");
    }
}

#[test]
fn knowledge_claim_body_and_status_round_trip() {
    assert_eq!(
        claim_body(EpistemicStatus::Fact, "Đánh Bại", "Hắc Long"),
        "fact đánh bại hắc long"
    );
    assert_eq!(
        claim_body(EpistemicStatus::Inference, "có thể", "là gián điệp"),
        "inference có thể là gián điệp"
    );

    for status in [
        EpistemicStatus::Fact,
        EpistemicStatus::Inference,
        EpistemicStatus::Rumor,
        EpistemicStatus::Hypothetical,
    ] {
        assert_eq!(EpistemicStatus::parse(status.as_str()), Some(status));
        assert_eq!(status.to_string(), status.as_str());
    }
    assert_eq!(EpistemicStatus::parse("không tồn tại"), None);
    assert_eq!(ReaderVisibility::PlayerVisible.as_str(), "player_visible");
}
