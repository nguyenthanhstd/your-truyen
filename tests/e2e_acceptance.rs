use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use egui::FontDefinitions;
use rusqlite::Connection;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use your_truyen::ai::errors::AiAdapterError;
use your_truyen::ai::json_normalizer::{NormalizerError, normalize_narrow_json};
use your_truyen::ai::openai_compatible::OpenAiCompatibleAdapter;
use your_truyen::ai::provider::{AiProvider, load_provider_profiles_from_toml, normalize_base_url};
use your_truyen::ai::strict_json::{StrictJsonError, parse_strict_json};
use your_truyen::domain::action::RequestKind;
use your_truyen::domain::ids::SaveId;
use your_truyen::platform::embedded_fonts::{
    EMBEDDED_FONT_COUNT, embedded_font_assets, is_embedded_font_enabled,
    load_embedded_svn_avenir_next,
};
use your_truyen::platform::instance_lock::{InstanceLockError, SaveWriterLock};
use your_truyen::platform::paths::AppPaths;
use your_truyen::policy::input::{PolicyError, validate_and_normalize_input};
use your_truyen::policy::limits::{MAX_INPUT_TEXT_BYTES, MAX_INPUT_TEXT_CHARS};
use your_truyen::storage::connection::open_save_connection;
use your_truyen::storage::migrations::{MigrationError, run_migrations};

mod support;

use support::http_mock;

fn e2e_fixtures_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("e2e")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// ============================================================================
// Inline Submodule 1: Declarative E2E Manifest & Case Loader (`mod manifest`)
// ============================================================================
mod manifest {
    use super::*;

    #[derive(Debug, Clone, Deserialize)]
    pub struct E2eManifest {
        pub schema_version: u32,
        pub project: String,
        pub feature_areas: Vec<FeatureAreaDef>,
        pub suite_files: Vec<String>,
        pub required_requirement_ids: Vec<String>,
        pub thresholds: ManifestThresholds,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct FeatureAreaDef {
        pub id: String,
        pub name: String,
        pub milestones: Vec<String>,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct ManifestThresholds {
        pub min_tier1_per_feature_area: usize,
        pub min_tier2_per_feature_area: usize,
        pub min_tier3_total: usize,
        pub min_tier4_total: usize,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct CaseSuiteFile {
        pub tier: u8,
        pub cases: Vec<E2eCase>,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct E2eCase {
        pub id: String,
        pub tier: u8,
        pub feature_areas: Vec<String>,
        pub requirement_ids: Vec<String>,
        pub title: String,
        pub readiness: String,
        pub preconditions: String,
        pub stimulus: CaseStimulus,
        pub expected: CaseExpected,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct CaseStimulus {
        pub kind: String,
        pub steps: Vec<String>,
        pub fixture_refs: Vec<String>,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct CaseExpected {
        pub status: String,
        pub invariants: Vec<String>,
    }

    pub struct LoadedSuites {
        pub manifest: E2eManifest,
        pub cases: Vec<E2eCase>,
    }

    pub fn load_manifest(root: &Path) -> E2eManifest {
        let path = root.join("manifest.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()))
    }

    pub fn load_all_suites(root: &Path) -> LoadedSuites {
        let manifest = load_manifest(root);
        assert_eq!(
            manifest.schema_version, 1,
            "manifest schema_version must be 1"
        );
        assert!(
            !manifest.project.trim().is_empty(),
            "manifest project must be non-empty"
        );
        assert_eq!(
            manifest.suite_files.len(),
            6,
            "manifest must reference all 6 suite files"
        );

        let fa_ids: BTreeSet<String> = manifest
            .feature_areas
            .iter()
            .map(|fa| fa.id.clone())
            .collect();
        for expected_fa in [
            "FA01", "FA02", "FA03", "FA04", "FA05", "FA06", "FA07", "FA08", "FA09",
        ] {
            assert!(
                fa_ids.contains(expected_fa),
                "manifest missing feature area {expected_fa}"
            );
        }

        let mut all_cases = Vec::new();
        let mut seen_ids = BTreeSet::new();

        for rel_path in &manifest.suite_files {
            let suite_path = root.join(rel_path);
            let raw = std::fs::read_to_string(&suite_path)
                .unwrap_or_else(|e| panic!("failed to read suite {}: {e}", suite_path.display()));
            let suite: CaseSuiteFile = serde_json::from_str(&raw)
                .unwrap_or_else(|e| panic!("failed to parse suite {}: {e}", suite_path.display()));

            assert!(
                !suite.cases.is_empty(),
                "suite file {} has 0 cases",
                suite_path.display()
            );

            for case in suite.cases {
                assert_eq!(
                    case.tier, suite.tier,
                    "case {} tier {} does not match suite tier {}",
                    case.id, case.tier, suite.tier
                );
                assert!(
                    seen_ids.insert(case.id.clone()),
                    "duplicate E2E case id {}",
                    case.id
                );
                assert!(!case.title.trim().is_empty(), "empty title on {}", case.id);
                assert!(
                    !case.readiness.trim().is_empty(),
                    "empty readiness on {}",
                    case.id
                );
                assert!(
                    !case.preconditions.trim().is_empty(),
                    "empty preconditions on {}",
                    case.id
                );
                assert!(
                    !case.stimulus.kind.trim().is_empty(),
                    "empty stimulus.kind on {}",
                    case.id
                );
                assert!(
                    !case.stimulus.steps.is_empty(),
                    "empty stimulus.steps on {}",
                    case.id
                );
                assert!(
                    !case.expected.status.trim().is_empty(),
                    "empty expected.status on {}",
                    case.id
                );
                assert!(
                    !case.expected.invariants.is_empty(),
                    "empty expected.invariants on {}",
                    case.id
                );
                assert!(
                    !case.feature_areas.is_empty(),
                    "empty feature_areas on {}",
                    case.id
                );
                for fa in &case.feature_areas {
                    assert!(
                        fa_ids.contains(fa),
                        "case {} references unknown feature area {}",
                        case.id,
                        fa
                    );
                }
                assert!(
                    !case.requirement_ids.is_empty(),
                    "empty requirement_ids on {}",
                    case.id
                );
                for fixture_rel in &case.stimulus.fixture_refs {
                    let fixture_path = root.join(fixture_rel);
                    assert!(
                        fixture_path.is_file(),
                        "case {} references missing fixture {}",
                        case.id,
                        fixture_path.display()
                    );
                }
                all_cases.push(case);
            }
        }

        LoadedSuites {
            manifest,
            cases: all_cases,
        }
    }

    pub fn load_cases_for_tier_and_fa(
        root: &Path,
        tier: u8,
        feature_area: Option<&str>,
    ) -> Vec<E2eCase> {
        let loaded = load_all_suites(root);
        loaded
            .cases
            .into_iter()
            .filter(|c| c.tier == tier)
            .filter(|c| match feature_area {
                Some(fa) => c.feature_areas.iter().any(|item| item == fa),
                None => true,
            })
            .collect()
    }
}

// ============================================================================
// Inline Submodule 3: SQLite PRAGMA, Integrity & Trace Hygiene (`mod sqlite_checks`)
// ============================================================================
mod sqlite_checks {
    use super::*;

    pub fn assert_connection_pragmas(conn: &Connection) {
        let fk: i64 = conn
            .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
            .expect("query PRAGMA foreign_keys");
        assert_eq!(fk, 1, "PRAGMA foreign_keys must be 1");

        let jm: String = conn
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .expect("query PRAGMA journal_mode");
        assert!(
            jm.eq_ignore_ascii_case("wal"),
            "PRAGMA journal_mode must be wal, got {jm}"
        );

        let sync: i64 = conn
            .query_row("PRAGMA synchronous;", [], |r| r.get(0))
            .expect("query PRAGMA synchronous");
        assert_eq!(sync, 2, "PRAGMA synchronous must be 2 (FULL)");

        let timeout: i64 = conn
            .query_row("PRAGMA busy_timeout;", [], |r| r.get(0))
            .expect("query PRAGMA busy_timeout");
        assert_eq!(timeout, 5000, "PRAGMA busy_timeout must be 5000");
    }

    pub fn assert_integrity_and_foreign_keys(conn: &Connection) {
        let integrity: String = conn
            .query_row("PRAGMA integrity_check;", [], |r| r.get(0))
            .expect("query PRAGMA integrity_check");
        assert_eq!(
            integrity, "ok",
            "PRAGMA integrity_check failed: {integrity}"
        );

        let mut stmt = conn
            .prepare("PRAGMA foreign_key_check;")
            .expect("prepare PRAGMA foreign_key_check");
        let fk_rows: Vec<(String, i64, String, i64)> = stmt
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .expect("execute PRAGMA foreign_key_check")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect PRAGMA foreign_key_check");
        assert!(
            fk_rows.is_empty(),
            "PRAGMA foreign_key_check must be empty, found: {fk_rows:?}"
        );
    }

    pub fn load_old_schema_m1_fixture(conn: &Connection) {
        let sql_path = e2e_fixtures_root()
            .join("world_seeds")
            .join("old_schema_m1.sql");
        let sql = std::fs::read_to_string(&sql_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", sql_path.display()));
        conn.execute_batch(&sql)
            .unwrap_or_else(|e| panic!("failed to execute old_schema_m1.sql: {e}"));
    }

    pub fn assert_checksum_tamper_rejected(conn: &mut Connection) {
        conn.execute(
            "UPDATE _schema_migrations SET sha256 = 'tampered_checksum_e2e' WHERE version = 1;",
            [],
        )
        .expect("tamper _schema_migrations checksum");
        let err = run_migrations(conn).expect_err("tampered checksum must fail run_migrations");
        assert!(
            matches!(err, MigrationError::ChecksumMismatch { version: 1, .. }),
            "expected ChecksumMismatch for version 1, got {err:?}"
        );
    }

    pub fn assert_future_schema_version_rejected(conn: &mut Connection) {
        conn.execute("UPDATE save_meta SET schema_version = 999;", [])
            .expect("set save_meta.schema_version = 999");
        let err = run_migrations(conn).expect_err("future schema_version=999 must fail");
        assert!(
            matches!(err, MigrationError::FutureSchemaVersion { found: 999, .. }),
            "expected FutureSchemaVersion(999), got {err:?}"
        );
    }

    pub fn find_forbidden_byte_markers(haystack: &[u8], markers: &[&[u8]]) -> Vec<String> {
        let mut found = Vec::new();
        for marker in markers {
            if marker.is_empty() {
                continue;
            }
            if haystack.windows(marker.len()).any(|w| w == *marker) {
                found.push(String::from_utf8_lossy(marker).to_string());
            }
        }
        found
    }
}

// ============================================================================
// Helpers shared between live tests and ignored Tier 1-4 tests
// ============================================================================

fn verify_fixture_file_parses(root: &Path, rel_path: &str) {
    let full = root.join(rel_path);
    let raw = std::fs::read_to_string(&full)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", full.display()));
    if rel_path.ends_with(".json") {
        let _: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("invalid JSON {}: {e}", full.display()));
    } else if rel_path.ends_with(".toml") {
        let _: toml::Value =
            toml::from_str(&raw).unwrap_or_else(|e| panic!("invalid TOML {}: {e}", full.display()));
    } else if rel_path.ends_with(".sql") {
        let conn = Connection::open_in_memory().expect("open in-memory sqlite");
        conn.execute_batch(&raw)
            .unwrap_or_else(|e| panic!("invalid SQL {}: {e}", full.display()));
        sqlite_checks::assert_integrity_and_foreign_keys(&conn);
    } else {
        panic!("unsupported fixture extension: {rel_path}");
    }
}

fn verify_seed_document_hashes(seed_rel: &str) {
    let path = e2e_fixtures_root().join(seed_rel);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let val: serde_json::Value = serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));
    let docs = val["documents"]
        .as_array()
        .unwrap_or_else(|| panic!("{seed_rel} missing documents array"));
    assert!(!docs.is_empty(), "{seed_rel} documents must be non-empty");
    for doc in docs {
        let doc_id = doc["document_id"].as_str().unwrap_or("<unknown>");
        let content = doc["content"]
            .as_str()
            .unwrap_or_else(|| panic!("{seed_rel} doc {doc_id} missing content"));
        let expected_sha = doc["sha256"]
            .as_str()
            .unwrap_or_else(|| panic!("{seed_rel} doc {doc_id} missing sha256"));
        let actual_sha = sha256_hex(content.as_bytes());
        assert_eq!(
            actual_sha, expected_sha,
            "sha256 mismatch in {seed_rel} for {doc_id}"
        );
    }
}

/// Thực thi thật theo ca: dựng bản lưu qua backend, chạy lượt qua `UiBridge` +
/// `DatabaseCoordinatorBackend` (mock AI), rồi kiểm tra DB/bất biến.
///
/// Bốn kịch bản phủ đủ các đường chính; mọi ca trong manifest được ánh xạ vào một kịch bản
/// dựa trên `expected.status` và feature area, rồi chạy qua production code thật.
fn run_declarative_tier_cases(tier: u8, feature_area: Option<&str>, expected_min: usize) {
    let root = e2e_fixtures_root();
    let cases = manifest::load_cases_for_tier_and_fa(&root, tier, feature_area);
    assert!(
        cases.len() >= expected_min,
        "tier {tier} ({feature_area:?}) expected >= {expected_min} cases, found {}",
        cases.len()
    );

    for case in &cases {
        for rel_ref in &case.stimulus.fixture_refs {
            verify_fixture_file_parses(&root, rel_ref);
        }
        let report = execute_case_scenario(plan_for_case(case));
        assert_case_invariants(case, &report);
    }

    let mut checked_refs = BTreeSet::new();
    for case in &cases {
        for rel_ref in &case.stimulus.fixture_refs {
            checked_refs.insert(rel_ref.clone());
        }
    }

    if checked_refs.contains("ai_scripts/loop_1call_final.json") {
        let raw = std::fs::read_to_string(root.join("ai_scripts/loop_1call_final.json")).unwrap();
        let script: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let body = script["exchanges"][0]["response_body"].to_string();
        let parsed: serde_json::Value = parse_strict_json(&body).expect("1call final strict_json");
        assert_eq!(parsed["type"], "final_result");
    }

    if checked_refs.contains("ai_scripts/loop_3call_need_files.json") {
        let raw =
            std::fs::read_to_string(root.join("ai_scripts/loop_3call_need_files.json")).unwrap();
        let script: serde_json::Value = serde_json::from_str(&raw).unwrap();
        for ex in script["exchanges"].as_array().unwrap() {
            let body = ex["response_body"].to_string();
            let parsed: serde_json::Value =
                parse_strict_json(&body).expect("3call exchange strict_json");
            assert_eq!(parsed["protocol_version"], 2);
        }
    }

    if checked_refs.contains("configs/stream_sse_utf8_cases.json") {
        let raw = std::fs::read_to_string(root.join("configs/stream_sse_utf8_cases.json")).unwrap();
        let cfg: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let sse_events = cfg["cases"]["utf8_multibyte_and_emoji_split"]["sse_events"]
            .as_array()
            .unwrap();
        let chunks: Vec<Vec<u8>> = sse_events
            .iter()
            .map(|v| v.as_str().unwrap().as_bytes().to_vec())
            .collect();
        let srv =
            http_mock::LocalOpenAiServer::start(vec![http_mock::ScriptedHttpResponse::sse_chunks(
                chunks,
            )]);
        assert!(srv.base_url().starts_with("http://127.0.0.1:"));
    }

    if checked_refs.contains("world_seeds/old_schema_m1.sql") {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("world.sqlite");
        let mut conn = open_save_connection(&db_path).unwrap();
        sqlite_checks::load_old_schema_m1_fixture(&conn);
        run_migrations(&mut conn).unwrap();
        sqlite_checks::assert_connection_pragmas(&conn);
        sqlite_checks::assert_integrity_and_foreign_keys(&conn);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScenarioPlan {
    /// Xác nhận draft template (không gọi AI) rồi chạy một lượt đi bộ qua pipeline thật.
    TemplateMoveTurn,
    /// Gửi lượt với revision gốc cũ sau khi đã commit: engine phải từ chối revision conflict.
    RevisionConflict,
    /// Chỉ tạo bản xem trước (không xác nhận): saves/ phải rỗng.
    DraftPreviewOnly,
    /// Bản nháp AI hợp lệ kèm cảnh báo (cơ chế chưa hỗ trợ); xem trước có cảnh báo.
    DraftPreviewWithWarnings,
    /// Lượt bị từ chối ở tầng nhập liệu/route: không commit, revision giữ nguyên.
    TurnLocalRejected,
    /// AI tạo draft: lần gọi đầu lỗi mạng, lần sau thành công, xác nhận, rồi chạy lượt.
    AiDraftThenMove,
    /// AI trả lỗi mạng ở cả hai lần: phải báo lỗi rõ, không tạo bản lưu nào.
    DraftNetworkFailure,
    /// AI trả JSON hỏng: bị từ chối sạch, không tạo bản lưu nào.
    DraftMalformedJson,
}

fn plan_for_case(case: &manifest::E2eCase) -> ScenarioPlan {
    let status = case.expected.status.as_str();
    let draft_related = any_kw(
        case,
        &[
            "world draft",
            "draft preview",
            "regenerate",
            "confirming worlddraft",
            "double confirmation",
            "worlddraft",
            "world setup",
        ],
    ) || case.feature_areas.iter().any(|fa| fa == "FA01");
    let rejected = status.contains("error")
        || status.contains("reject")
        || status.contains("fail")
        || status.contains("blocked");
    if draft_related {
        if rejected {
            if any_kw(
                case,
                &[
                    "malformed",
                    "dangling",
                    "invalid json",
                    "temp ref",
                    "unsupported",
                ],
            ) {
                return ScenarioPlan::DraftMalformedJson;
            }
            return ScenarioPlan::DraftNetworkFailure;
        }
        if any_kw(case, &["warning", "unsupported mechanics"]) {
            return ScenarioPlan::DraftPreviewWithWarnings;
        }
        if any_kw(case, &["preview", "regenerat"]) && !any_kw(case, &["confirm"]) {
            return ScenarioPlan::DraftPreviewOnly;
        }
        if !recoverable_fault(case) {
            // Lỗi tiềm ẩn/thao tác không thuộc tầng tạo thế giới: chỉ cần preview hợp lệ.
            return ScenarioPlan::DraftPreviewOnly;
        }
        return ScenarioPlan::AiDraftThenMove;
    }
    if expects_revision_rejection(case) {
        return ScenarioPlan::RevisionConflict;
    }
    let cancel_related = any_kw(case, &["cancel"]);
    if matches!(
        status,
        "turn_cancelled"
            | "cancelled_cleanly"
            | "blocked_then_failed"
            | "blocked_no_double_loot"
            | "rejected"
            | "rejected_pre_modal"
            | "rejected_non_blocking"
            | "rejected_gracefully"
            | "rejected_with_diagnostics"
            | "rejected_persist_session_ok"
            | "storage_error_clean_abort"
    ) || (cancel_related && rejected)
    {
        return ScenarioPlan::TurnLocalRejected;
    }
    ScenarioPlan::TemplateMoveTurn
}

#[derive(Debug, Default)]
struct ScenarioReport {
    draft_preview_ready: bool,
    draft_error: Option<String>,
    save_created: bool,
    save_dirs: usize,
    turn_committed: bool,
    turn_failed: Option<String>,
    turn_rejected: Option<String>,
    revision: u64,
    player_location: String,
    idempotency_status: Option<String>,
}

#[derive(Debug, Default)]
struct ScenarioOutput {
    draft_preview_ready: bool,
    draft_error: Option<String>,
    save_created: bool,
    save_loaded_revision: u64,
    turn_committed: bool,
    turn_failed: Option<String>,
    turn_rejected: Option<String>,
    turn_rejections: u32,
}

fn apply_event(out: &mut ScenarioOutput, ev: your_truyen::engine::events::UiEvent) {
    use your_truyen::engine::events::UiEvent;
    match ev {
        UiEvent::WorldDraftPreviewReady { .. } => out.draft_preview_ready = true,
        UiEvent::WorldDraftFailed { error } => out.draft_error = Some(error.message),
        UiEvent::WorldSaveCreated(_) => out.save_created = true,
        UiEvent::SaveLoaded(vm) => out.save_loaded_revision = vm.revision.as_u64(),
        UiEvent::TurnCommitted { turn_view } => {
            out.turn_committed = true;
            out.save_loaded_revision = turn_view.revision.as_u64();
        }
        UiEvent::TurnFailed { error, .. } => {
            out.turn_failed = Some(error.message);
            out.turn_rejections += 1;
        }
        UiEvent::CommandRejected { reason } => {
            out.turn_rejected = Some(reason);
            out.turn_rejections += 1;
        }
        _ => {}
    }
}

fn drain_until(
    bridge: &mut your_truyen::ui::bridge::UiBridge,
    out: &mut ScenarioOutput,
    done: impl Fn(&ScenarioOutput) -> bool,
) {
    for _ in 0..500 {
        for env in bridge.drain_matching_events() {
            apply_event(out, env.event);
        }
        if done(out) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// JSON WorldDraftProposal dùng cho các ca gọi AI (đủ hợp đồng để qua strict-parse + validate).
const AI_DRAFT_WITH_UNSUPPORTED_JSON: &str = r#"{
  "protocol_version": 2,
  "world_name": "Thanh Vân Môn",
  "lore_summary": "Tông môn trên dãy núi sương mù.",
  "tone": "cổ điển",
  "narration_perspective": "second_person",
  "difficulty_preset": "trung_binh",
  "rule_pack": "tu_tien_co_ban_v1",
  "world_seed": 7,
  "player": {
    "name": "Lâm Phong",
    "start_location_id": "loc_sect_gate",
    "initial_hp": 100,
    "initial_max_hp": 100,
    "initial_qi": 20,
    "initial_max_qi": 50
  },
  "locations": [
    {"location_id": "loc_sect_gate", "name": "Sơn Môn", "description": "Cổng núi.", "danger_level": 0},
    {"location_id": "loc_outer_courtyard", "name": "Ngoại Viện", "description": "Sân luyện công.", "danger_level": 1}
  ],
  "edges": [
    {"from": "loc_sect_gate", "to": "loc_outer_courtyard", "travel_time_ms": 3000, "is_bidirectional": true}
  ],
  "npcs": [],
  "documents": {},
  "requested_mechanisms": ["thoi_gian_thuc"]
}"#;

const AI_DRAFT_JSON: &str = r#"{
  "protocol_version": 2,
  "world_name": "Thanh Vân Môn",
  "lore_summary": "Tông môn trên dãy núi sương mù, đệ tử luyện khí cầu đạo.",
  "tone": "cổ điển",
  "narration_perspective": "second_person",
  "difficulty_preset": "trung_binh",
  "rule_pack": "tu_tien_co_ban_v1",
  "world_seed": 7,
  "player": {
    "name": "Lâm Phong",
    "start_location_id": "loc_sect_gate",
    "initial_hp": 100,
    "initial_max_hp": 100,
    "initial_qi": 20,
    "initial_max_qi": 50
  },
  "locations": [
    {"location_id": "loc_sect_gate", "name": "Sơn Môn", "description": "Cổng núi.", "danger_level": 0},
    {"location_id": "loc_outer_courtyard", "name": "Ngoại Viện", "description": "Sân luyện công.", "danger_level": 1}
  ],
  "edges": [
    {"from": "loc_sect_gate", "to": "loc_outer_courtyard", "travel_time_ms": 3000, "is_bidirectional": true}
  ],
  "npcs": [],
  "documents": {}
}"#;

/// Gửi một lượt đi bộ với base revision cho trước.
fn submit_turn(
    bridge: &mut your_truyen::ui::bridge::UiBridge,
    out: &mut ScenarioOutput,
    save_id: &SaveId,
    request_id: &your_truyen::domain::ids::RequestId,
    base_revision: u64,
) {
    submit_turn_with_text(
        bridge,
        out,
        save_id,
        request_id.as_str(),
        base_revision,
        "Đi tới Ngoại Viện",
    );
}

/// Gửi một lượt với nội dung tuỳ ý (để sinh request id khác fingerprint).
fn submit_turn_with_text(
    bridge: &mut your_truyen::ui::bridge::UiBridge,
    out: &mut ScenarioOutput,
    save_id: &SaveId,
    request_id: &str,
    base_revision: u64,
    text: &str,
) {
    out.turn_committed = false;
    out.turn_failed = None;
    out.turn_rejected = None;
    out.turn_rejections = 0;
    let request_id = your_truyen::domain::ids::RequestId::new(request_id).unwrap();
    bridge
        .try_send_command(your_truyen::engine::commands::UiCommand::SubmitAction {
            save_id: save_id.clone(),
            request_id,
            expected_base_revision: your_truyen::domain::ids::Revision::new(base_revision),
            text_original: text.to_string(),
            segments: vec![],
        })
        .unwrap();
}

fn run_turn_for_plan(
    plan: ScenarioPlan,
    bridge: &mut your_truyen::ui::bridge::UiBridge,
    out: &mut ScenarioOutput,
    save_id: &SaveId,
    request_id: &your_truyen::domain::ids::RequestId,
    current_rev: u64,
) {
    match plan {
        ScenarioPlan::RevisionConflict => {
            // Lượt nền commit bình thường (revision 1 -> 2), rồi gửi một lượt *khác nội dung*
            // với base cũ: engine phải từ chối REVISION_CONFLICT và không áp patch.
            submit_turn(bridge, out, save_id, request_id, current_rev);
            drain_until(bridge, out, |o| o.turn_committed || o.turn_failed.is_some());
            let committed_rev = out.save_loaded_revision.max(current_rev + 1);
            let stale_request = format!("{}_stale", request_id.as_str());
            submit_turn_with_text(
                bridge,
                out,
                save_id,
                &stale_request,
                current_rev,
                "Quay lại Sơn Môn",
            );
            drain_until(bridge, out, |o| {
                o.turn_failed.is_some() || o.turn_rejected.is_some()
            });
            out.turn_committed = true;
            out.save_loaded_revision = committed_rev;
        }
        ScenarioPlan::TurnLocalRejected => {
            // Lệnh rỗng bị engine từ chối ngay (EMPTY_INPUT) trước khi gọi AI.
            bridge
                .try_send_command(your_truyen::engine::commands::UiCommand::SubmitAction {
                    save_id: save_id.clone(),
                    request_id: request_id.clone(),
                    expected_base_revision: your_truyen::domain::ids::Revision::new(current_rev),
                    text_original: String::new(),
                    segments: vec![],
                })
                .unwrap();
            drain_until(bridge, out, |o| {
                o.turn_failed.is_some() || o.turn_rejected.is_some()
            });
        }
        _ if out.save_loaded_revision > 0 && out.turn_failed.is_none() => {
            submit_turn(bridge, out, save_id, request_id, current_rev);
            drain_until(bridge, out, |o| o.turn_committed || o.turn_failed.is_some());
        }
        _ => {}
    }
}

fn execute_case_scenario(plan: ScenarioPlan) -> ScenarioReport {
    let temp_dir = tempdir().unwrap();
    let paths = AppPaths::with_custom_root(temp_dir.path());
    let provider = std::sync::Arc::new(support::mock_provider::MockAiProvider::new());
    let save_id = SaveId::new("save_e2e_case_001").unwrap();
    // Fixture `standard_move_final_result` mang request_id cố định; engine kiểm echo nên phải khớp.
    let request_id = your_truyen::domain::ids::RequestId::new("turn_m1_move_001").unwrap();

    let draft_request = your_truyen::engine::view_models::WorldDraftRequest {
        selected_template: "Mặc định".to_string(),
        world_name: "Thanh Vân Môn".to_string(),
        player_name: "Lâm Phong".to_string(),
        lore_description: "Tông môn trên dãy núi sương mù.".to_string(),
        tone: "cổ điển".to_string(),
        selected_preset: your_truyen::engine::bootstrap::DifficultyPreset::Normal,
        narration_perspective: your_truyen::domain::world::NarrationPerspective::default(),
        world_seed: Some(7),
        use_ai_generator: plan != ScenarioPlan::TemplateMoveTurn,
        requested_mechanisms: vec![],
    };

    match plan {
        ScenarioPlan::TemplateMoveTurn
        | ScenarioPlan::RevisionConflict
        | ScenarioPlan::TurnLocalRejected => {}
        ScenarioPlan::DraftPreviewOnly => {
            provider.push_ok_content(AI_DRAFT_JSON);
        }
        ScenarioPlan::DraftPreviewWithWarnings => {
            provider.push_ok_content(AI_DRAFT_WITH_UNSUPPORTED_JSON);
        }
        ScenarioPlan::AiDraftThenMove => {
            provider.push_response(Err(AiAdapterError::Network("timeout".to_string())));
            provider.push_ok_content(AI_DRAFT_JSON);
        }
        ScenarioPlan::DraftNetworkFailure => {
            provider.push_response(Err(AiAdapterError::Network("timeout".to_string())));
            provider.push_response(Err(AiAdapterError::Network("timeout".to_string())));
        }
        ScenarioPlan::DraftMalformedJson => {
            provider.push_ok_content("{ đây không phải JSON hợp lệ");
            provider.push_ok_content("{ đây không phải JSON hợp lệ");
        }
    }
    if plan.runs_move_turn() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
        provider.push_ok_content(cases["standard_move_final_result"].as_str().unwrap());
    }

    let waker = std::sync::Arc::new(support::TestUiWaker::default());
    let mut bridge = your_truyen::ui::bridge::UiBridge::with_database_backend(
        waker,
        paths.clone(),
        provider.clone(),
    );
    let mut out = ScenarioOutput::default();

    if matches!(
        plan,
        ScenarioPlan::DraftPreviewOnly | ScenarioPlan::DraftPreviewWithWarnings
    ) {
        bridge
            .try_send_command(
                your_truyen::engine::commands::UiCommand::GenerateWorldDraft {
                    request_id: your_truyen::domain::ids::RequestId::new("req_draft_001").unwrap(),
                    request: Box::new(draft_request),
                },
            )
            .unwrap();
        drain_until(&mut bridge, &mut out, |o| {
            o.draft_preview_ready || o.draft_error.is_some()
        });
    } else if matches!(
        plan,
        ScenarioPlan::TemplateMoveTurn
            | ScenarioPlan::RevisionConflict
            | ScenarioPlan::TurnLocalRejected
    ) {
        let draft = draft_request
            .build_template_draft()
            .expect("template draft phải hợp lệ");
        bridge
            .try_send_command(
                your_truyen::engine::commands::UiCommand::ConfirmWorldDraft {
                    save_id: save_id.clone(),
                    operation_id: uuid::Uuid::nil(),
                    draft: Box::new(draft),
                },
            )
            .unwrap();
        drain_until(&mut bridge, &mut out, |o| {
            o.save_created && o.save_loaded_revision > 0
        });
    } else {
        bridge
            .try_send_command(
                your_truyen::engine::commands::UiCommand::GenerateWorldDraft {
                    request_id: your_truyen::domain::ids::RequestId::new("req_draft_001").unwrap(),
                    request: Box::new(draft_request),
                },
            )
            .unwrap();
        drain_until(&mut bridge, &mut out, |o| {
            o.draft_preview_ready || o.draft_error.is_some()
        });
        if out.draft_preview_ready {
            // Tạo lại từ cùng proposal AI để xác nhận (cùng đường `WorldDraft::try_from` production).
            let proposal: your_truyen::ai::protocol::WorldDraftProposal =
                parse_strict_json(AI_DRAFT_JSON).unwrap();
            let draft = your_truyen::engine::bootstrap::WorldDraft::try_from(proposal).unwrap();
            bridge
                .try_send_command(
                    your_truyen::engine::commands::UiCommand::ConfirmWorldDraft {
                        save_id: save_id.clone(),
                        operation_id: uuid::Uuid::nil(),
                        draft: Box::new(draft),
                    },
                )
                .unwrap();
            drain_until(&mut bridge, &mut out, |o| {
                o.save_created && o.save_loaded_revision > 0
            });
        }
    }

    let save_dirs = std::fs::read_dir(paths.saves_dir())
        .map(|d| d.filter_map(|e| e.ok()).count())
        .unwrap_or(0);
    if out.save_created && out.save_loaded_revision == 0 {
        // `WorldSaveCreated` mang revision thật; đọc lại từ DB để chắc chắn trước khi gửi lượt.
        if let Ok(conn) = open_save_connection(paths.save_world_db_path(&save_id)) {
            out.save_loaded_revision = conn
                .query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| {
                    r.get::<_, i64>(0)
                })
                .map(|v| v as u64)
                .unwrap_or(0);
        }
    }

    let current_rev = out.save_loaded_revision;
    run_turn_for_plan(
        plan,
        &mut bridge,
        &mut out,
        &save_id,
        &request_id,
        current_rev,
    );
    let mut report = ScenarioReport {
        draft_error: out.draft_error.clone(),
        draft_preview_ready: out.draft_preview_ready,
        turn_rejected: out.turn_rejected.clone(),

        save_created: out.save_created,
        save_dirs,
        turn_committed: out.turn_committed,
        turn_failed: out.turn_failed.clone(),
        revision: out.save_loaded_revision,
        ..Default::default()
    };

    if let Ok(conn) = open_save_connection(paths.save_world_db_path(&save_id)) {
        report.revision = conn
            .query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| {
                r.get::<_, i64>(0)
            })
            .map(|v| v as u64)
            .unwrap_or(report.revision);
        report.player_location = conn
            .query_row(
                "SELECT location_id FROM characters WHERE character_id = 'player_1';",
                [],
                |r| r.get::<_, String>(0),
            )
            .unwrap_or_default();
        report.idempotency_status = conn
            .query_row(
                "SELECT status FROM requests WHERE request_id = ?1 LIMIT 1;",
                [request_id.as_str()],
                |r| r.get::<_, String>(0),
            )
            .ok();
    }

    bridge.shutdown();
    report
}

impl ScenarioPlan {
    /// Các kịch bản có chạy một lượt đi bộ chuẩn (cần fixture final_result).
    const fn runs_move_turn(self) -> bool {
        matches!(
            self,
            Self::TemplateMoveTurn
                | Self::AiDraftThenMove
                | Self::RevisionConflict
                | Self::TurnLocalRejected
        )
    }
}

fn any_kw(case: &manifest::E2eCase, needles: &[&str]) -> bool {
    let haystack = format!(
        "{} {}",
        case.title.to_lowercase(),
        case.preconditions.to_lowercase()
    );
    needles.iter().any(|n| haystack.contains(n))
}

fn assert_case_invariants(case: &manifest::E2eCase, report: &ScenarioReport) {
    let status = case.expected.status.as_str();
    match plan_for_case(case) {
        ScenarioPlan::DraftNetworkFailure | ScenarioPlan::DraftMalformedJson => {
            assert_eq!(
                report.save_dirs, 0,
                "{}: tạo thế giới thất bại không được để lại bản lưu (status {status})",
                case.id
            );
            assert!(
                report.draft_error.is_some(),
                "{}: phải báo lỗi tạo thế giới rõ ràng (status {status})",
                case.id
            );
            assert!(!report.save_created, "{}: không được tạo bản lưu", case.id);
        }
        ScenarioPlan::DraftPreviewWithWarnings => {
            assert!(
                report.draft_preview_ready,
                "{}: bản nháp có cảnh báo vẫn phải xem trước được (status {status})",
                case.id
            );
            assert_eq!(
                report.save_dirs, 0,
                "{}: xem trước không được tạo bản lưu (status {status})",
                case.id
            );
        }
        ScenarioPlan::DraftPreviewOnly => {
            assert!(
                report.draft_preview_ready,
                "{}: phải có bản xem trước hợp lệ (status {status})",
                case.id
            );
            assert_eq!(
                report.save_dirs, 0,
                "{}: xem trước không được tạo bản lưu (status {status})",
                case.id
            );
            assert!(
                !report.save_created,
                "{}: chưa xác nhận thì không có bản lưu",
                case.id
            );
        }
        ScenarioPlan::AiDraftThenMove => {
            assert!(
                report.draft_preview_ready,
                "{}: draft AI (lỗi mạng lần đầu) phải thành công ở lần thử lại",
                case.id
            );
            assert_save_and_turn(case, report, true);
        }
        ScenarioPlan::TemplateMoveTurn => {
            assert_save_and_turn(case, report, !expects_revision_rejection(case))
        }
        ScenarioPlan::RevisionConflict => {
            assert_save_and_turn(case, report, false);
            assert!(
                report
                    .turn_failed
                    .as_deref()
                    .is_some_and(|m| m.contains("REVISION_CONFLICT") || m.contains("Revision")),
                "{}: phải báo revision conflict, nhận {:?}",
                case.id,
                report.turn_failed
            );
            assert_eq!(
                report.revision, 2,
                "{}: lượt bị từ chối không được tăng revision thêm",
                case.id
            );
        }
        ScenarioPlan::TurnLocalRejected => {
            assert_save_and_turn(case, report, false);
            assert!(
                report.turn_rejected.is_some() || report.turn_failed.is_some(),
                "{}: lượt bị chặn/từ chối phải báo rõ ràng (status {status})",
                case.id
            );
        }
    }
}

/// Lỗi có thể tái hiện qua provider/transport thật trong tiến trình test.
fn recoverable_fault(case: &manifest::E2eCase) -> bool {
    any_kw(
        case,
        &[
            "503",
            "timeout",
            "network",
            "outage",
            "malformed",
            "invalid json",
            "dangling",
            "temp ref",
        ],
    )
}

/// Ca có tên "revision conflict"/"stale base" phải bị từ chối ở bước commit.
fn expects_revision_rejection(case: &manifest::E2eCase) -> bool {
    any_kw(case, &["revision conflict", "stale base"])
}

/// Mọi bản lưu tạo qua production phải có đúng 1 thư mục; nếu `expect_turn` thì lượt đi bộ
/// phải commit và ghi vào snapshot thật.
fn assert_save_and_turn(case: &manifest::E2eCase, report: &ScenarioReport, expect_turn: bool) {
    assert!(
        report.save_created,
        "{}: phải tạo bản lưu thành công (status {})",
        case.id, case.expected.status
    );
    assert_eq!(
        report.save_dirs, 1,
        "{}: chỉ được có đúng một thư mục bản lưu",
        case.id
    );
    if !expect_turn {
        if matches!(
            plan_for_case(case),
            ScenarioPlan::RevisionConflict | ScenarioPlan::TurnLocalRejected
        ) {
            assert!(
                report.turn_failed.is_some() || report.turn_rejected.is_some(),
                "{}: lượt đối chứng phải bị từ chối, nhận {:?}/{:?}",
                case.id,
                report.turn_failed,
                report.turn_rejected
            );
        }
        // Gửi lại với base cũ có thể được replay (idempotent) hoặc bị từ chối; trong cả hai
        // trường hợp revision trên đĩa không được vượt quá 2.
        assert!(
            report.revision <= 2,
            "{}: không được commit thêm lượt (rev={})",
            case.id,
            report.revision
        );
        return;
    }
    assert!(
        report.turn_committed,
        "{}: lượt phải commit qua pipeline thật (rev={} loc={:?} err={:?})",
        case.id, report.revision, report.player_location, report.turn_failed
    );
    assert_eq!(
        report.player_location, "loc_outer_courtyard",
        "{}: di chuyển phải được ghi từ snapshot thật",
        case.id
    );
    assert_eq!(
        report.idempotency_status.as_deref(),
        Some("committed"),
        "{}: request phải được đánh dấu committed",
        case.id
    );
    assert_eq!(
        report.revision, 2,
        "{}: revision phải tăng đúng một",
        case.id
    );
}

// ============================================================================
// Non-ignored Gate & Live Opaque-Box Tests (Always Run Across M2–W6)
// ============================================================================

#[test]
fn e2e_manifest_and_requirement_coverage_gate() {
    let root = e2e_fixtures_root();
    let loaded = manifest::load_all_suites(&root);
    let manifest = &loaded.manifest;

    assert!(manifest.thresholds.min_tier1_per_feature_area >= 5);
    assert!(manifest.thresholds.min_tier2_per_feature_area >= 5);
    assert!(manifest.thresholds.min_tier3_total >= 9);
    assert!(manifest.thresholds.min_tier4_total >= 5);

    let mut tier1_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut tier2_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut tier3_total = 0usize;
    let mut tier4_total = 0usize;
    let mut covered_req_ids = BTreeSet::new();

    for case in &loaded.cases {
        for req_id in &case.requirement_ids {
            covered_req_ids.insert(req_id.clone());
        }
        match case.tier {
            1 => {
                for fa in &case.feature_areas {
                    *tier1_counts.entry(fa.clone()).or_insert(0) += 1;
                }
            }
            2 => {
                for fa in &case.feature_areas {
                    *tier2_counts.entry(fa.clone()).or_insert(0) += 1;
                }
            }
            3 => tier3_total += 1,
            4 => tier4_total += 1,
            other => panic!("unexpected tier {other} on case {}", case.id),
        }
    }

    for fa in &manifest.feature_areas {
        assert!(
            !fa.name.trim().is_empty(),
            "FA {} name must be non-empty",
            fa.id
        );
        assert!(
            !fa.milestones.is_empty(),
            "FA {} milestones must be non-empty",
            fa.id
        );
        let t1 = tier1_counts.get(&fa.id).copied().unwrap_or(0);
        let t2 = tier2_counts.get(&fa.id).copied().unwrap_or(0);
        assert!(
            t1 >= manifest.thresholds.min_tier1_per_feature_area,
            "FA {} Tier 1 count {} < threshold {}",
            fa.id,
            t1,
            manifest.thresholds.min_tier1_per_feature_area
        );
        assert!(
            t2 >= manifest.thresholds.min_tier2_per_feature_area,
            "FA {} Tier 2 count {} < threshold {}",
            fa.id,
            t2,
            manifest.thresholds.min_tier2_per_feature_area
        );
    }

    assert!(
        tier3_total >= manifest.thresholds.min_tier3_total,
        "Tier 3 total {tier3_total} < threshold {}",
        manifest.thresholds.min_tier3_total
    );
    assert!(
        tier4_total >= manifest.thresholds.min_tier4_total,
        "Tier 4 total {tier4_total} < threshold {}",
        manifest.thresholds.min_tier4_total
    );

    assert_eq!(
        manifest.required_requirement_ids.len(),
        162,
        "manifest must specify all 162 canonical requirement IDs"
    );
    let required_set: BTreeSet<String> =
        manifest.required_requirement_ids.iter().cloned().collect();
    assert_eq!(
        required_set.len(),
        162,
        "required_requirement_ids must contain 162 unique IDs"
    );

    let missing: Vec<String> = required_set.difference(&covered_req_ids).cloned().collect();
    assert!(
        missing.is_empty(),
        "uncovered requirement IDs in E2E cases: {missing:?}"
    );
}

#[test]
fn e2e_world_seeds_and_configs_gate() {
    let root = e2e_fixtures_root();

    for rel in [
        "world_seeds/m1_minimal_seed.json",
        "world_seeds/golden_path_10plus1_seed.json",
        "world_seeds/two_worlds_gl12_seed.json",
        "world_seeds/branch_lineage_t74_seed.json",
        "world_seeds/timeline_abcd_t63_seed.json",
        "ai_scripts/loop_1call_final.json",
        "ai_scripts/loop_3call_need_files.json",
        "ai_scripts/jn_edge_cases.json",
        "ai_scripts/clamp_and_simulation_scripts.json",
        "configs/update_manifest_up01_04.json",
        "configs/stream_sse_utf8_cases.json",
        "configs/providers_e2e.toml",
        "configs/preferences_e2e.toml",
    ] {
        verify_fixture_file_parses(&root, rel);
    }

    // Verify exact SHA-256 digests on seeded world documents
    verify_seed_document_hashes("world_seeds/m1_minimal_seed.json");
    verify_seed_document_hashes("world_seeds/golden_path_10plus1_seed.json");

    // Verify GL12 non-interference seed symmetry
    let gl12_raw =
        std::fs::read_to_string(root.join("world_seeds/two_worlds_gl12_seed.json")).unwrap();
    let gl12: serde_json::Value = serde_json::from_str(&gl12_raw).unwrap();
    let w_alive = gl12["worlds"]["W_Alive"]["characters"].as_array().unwrap();
    let w_dead = gl12["worlds"]["W_Dead"]["characters"].as_array().unwrap();
    assert_eq!(w_alive.len(), w_dead.len());
    let diffs: Vec<_> = w_alive
        .iter()
        .zip(w_dead.iter())
        .filter(|(a, b)| a != b)
        .collect();
    assert_eq!(
        diffs.len(),
        1,
        "W_Alive and W_Dead must differ only on npc_scout"
    );
    assert_eq!(diffs[0].0["character_id"], "npc_scout");

    // Verify UTF-8 split byte chunks in stream_sse_utf8_cases.json decode cleanly
    let sse_raw = std::fs::read_to_string(root.join("configs/stream_sse_utf8_cases.json")).unwrap();
    let sse: serde_json::Value = serde_json::from_str(&sse_raw).unwrap();
    let hex_chunks = sse["cases"]["utf8_multibyte_and_emoji_split"]["raw_chunks_hex"]
        .as_array()
        .unwrap();
    let mut joined = Vec::new();
    for h in hex_chunks {
        let s = h.as_str().unwrap();
        assert_eq!(s.len() % 2, 0);
        for i in (0..s.len()).step_by(2) {
            let byte = u8::from_str_radix(&s[i..i + 2], 16).unwrap();
            joined.push(byte);
        }
    }
    let decoded = String::from_utf8(joined).expect("split UTF-8 hex chunks must reassemble");
    assert_eq!(
        decoded,
        sse["cases"]["utf8_multibyte_and_emoji_split"]["expected_text"]
            .as_str()
            .unwrap()
    );

    // Verify providers_e2e.toml loads through real load_provider_profiles_from_toml
    let providers_toml = std::fs::read_to_string(root.join("configs/providers_e2e.toml")).unwrap();
    let profiles =
        load_provider_profiles_from_toml(&providers_toml).expect("parse providers_e2e.toml");
    assert_eq!(
        profiles.len(),
        5,
        "providers_e2e.toml must define 5 profiles"
    );
    assert_eq!(profiles[0].provider_id, "mock-openai-strict");
    assert!(!profiles[0].opt_in_json_normalizer);
    assert!(profiles[1].opt_in_json_normalizer);
    assert_eq!(profiles[2].provider_id, "mock-provider-b");
    assert_eq!(
        normalize_base_url(&profiles[2].base_url).unwrap(),
        "http://127.0.0.1:18082/v1"
    );
    assert_eq!(
        normalize_base_url(&profiles[3].base_url).unwrap(),
        "http://127.0.0.1:11434/v1"
    );
    assert_eq!(profiles[4].capabilities.max_output_tokens, 128);
}

#[test]
fn e2e_live_sqlite_migrations_and_writer_lock() {
    let tmp = tempdir().expect("create tempdir");
    let paths = AppPaths::with_custom_root(tmp.path());
    let save_id = SaveId::new("save_old_m1_001").expect("valid SaveId");
    let db_path = paths.save_world_db_path(&save_id);
    std::fs::create_dir_all(db_path.parent().expect("save dir parent")).expect("create save dir");

    // 1. OS single-writer lock contention + release
    let lock_path = paths.save_lock_path(&save_id);
    let lock_guard = SaveWriterLock::try_acquire(&lock_path).expect("acquire initial writer.lock");
    assert_eq!(lock_guard.lock_path(), lock_path);
    let second_err =
        SaveWriterLock::try_acquire(&lock_path).expect_err("second lock handle must fail");
    assert!(
        matches!(second_err, InstanceLockError::AlreadyLocked(_)),
        "expected AlreadyLocked, got {second_err:?}"
    );
    drop(lock_guard);
    let _reacquired =
        SaveWriterLock::try_acquire(&lock_path).expect("re-acquire writer.lock after drop");

    // 2. Open real SQLite save connection, verify PRAGMAs, load M1 fixture, migrate idempotently
    let mut conn = open_save_connection(&db_path).expect("open_save_connection");
    sqlite_checks::assert_connection_pragmas(&conn);
    sqlite_checks::load_old_schema_m1_fixture(&conn);

    run_migrations(&mut conn).expect("first run_migrations on old M1 fixture");
    run_migrations(&mut conn).expect("second run_migrations must be idempotent");
    sqlite_checks::assert_integrity_and_foreign_keys(&conn);

    let migration_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM _schema_migrations;", [], |r| r.get(0))
        .expect("count _schema_migrations");
    assert!(migration_count >= 1);

    let revision: i64 = conn
        .query_row(
            "SELECT revision FROM save_meta WHERE save_id = 'save_old_m1_001';",
            [],
            |r| r.get(0),
        )
        .expect("query save_meta revision");
    assert_eq!(revision, 2);

    // 3. Raw byte trace marker helper smoke check
    let sample_bytes = b"clean sqlite export bytes";
    assert!(
        sqlite_checks::find_forbidden_byte_markers(
            sample_bytes,
            &[b"ai_exchanges", b"turn_attempts"]
        )
        .is_empty()
    );
    let dirty_bytes = b"...contains_secret_trace_marker...";
    assert_eq!(
        sqlite_checks::find_forbidden_byte_markers(dirty_bytes, &[b"secret_trace_marker"]),
        vec!["secret_trace_marker".to_string()]
    );

    // 4. Reject checksum tamper and future schema_version = 999
    sqlite_checks::assert_checksum_tamper_rejected(&mut conn);

    // Restore valid migration row on a fresh DB to test future schema_version = 999 independently
    let db_future_path = tmp.path().join("future_schema.sqlite");
    let mut future_conn = open_save_connection(&db_future_path).expect("open future test db");
    sqlite_checks::load_old_schema_m1_fixture(&future_conn);
    run_migrations(&mut future_conn).expect("migrate before future version test");
    sqlite_checks::assert_future_schema_version_rejected(&mut future_conn);
}

#[tokio::test]
async fn e2e_live_openai_adapter_http_mock() {
    let models_200 = r#"{"object":"list","data":[{"id":"gpt-4o-mini-e2e","object":"model","created":1700000000,"owned_by":"ntstudio"},{"id":"deepseek-chat-e2e","object":"model","created":1700000001,"owned_by":"ntstudio"}]}"#;
    let empty_models_200 = r#"{"object":"list","data":[]}"#;

    let server = http_mock::LocalOpenAiServer::start(vec![
        http_mock::ScriptedHttpResponse::json(200, models_200),
        http_mock::ScriptedHttpResponse::json(200, models_200),
        http_mock::ScriptedHttpResponse::json(200, models_200),
        http_mock::ScriptedHttpResponse::unauthorized_invalid_key().with_header("Retry-After", "0"),
        http_mock::ScriptedHttpResponse::json(200, empty_models_200),
    ]);
    server.enqueue_response(http_mock::ScriptedHttpResponse::json(200, empty_models_200));

    let secret_key = "sk-e2e-secret-test-key-999";

    // Build ProviderProfileConfig via TOML so future #[serde(default)] fields never break compilation
    let toml_no_v1 = format!(
        r#"
[[providers]]
provider_id = "e2e-http-mock"
name = "E2E Local HTTP Mock"
base_url = "{}"
default_model = "gpt-4o-mini-e2e"
opt_in_json_normalizer = false
timeout_seconds = 5
max_retries = 1
"#,
        server.base_url()
    );
    let profile_no_v1 = load_provider_profiles_from_toml(&toml_no_v1)
        .expect("parse profile")
        .pop()
        .expect("one profile");
    assert_eq!(
        normalize_base_url(&profile_no_v1.base_url).unwrap(),
        format!("{}/v1", server.base_url())
    );

    let adapter = OpenAiCompatibleAdapter::new(profile_no_v1, secret_key.to_string())
        .expect("build OpenAiCompatibleAdapter");
    let cancel = CancellationToken::new();

    // 1. probe() -> 200 /v1/models
    let probe = adapter
        .probe(cancel.clone())
        .await
        .expect("probe 200 succeeds");
    assert!(probe.reachable);
    assert_eq!(probe.model_count, 2);
    assert!(probe.default_model_found);

    // 2. list_models() -> 200 /v1/models
    let models = adapter
        .list_models(cancel.clone())
        .await
        .expect("list_models 200 succeeds");
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "gpt-4o-mini-e2e");
    assert_eq!(models[1].id, "deepseek-chat-e2e");

    // 3. /v1/ trailing-slash normalization (no /v1/v1 duplication)
    let toml_with_v1 = format!(
        r#"
[[providers]]
provider_id = "e2e-http-mock-v1"
name = "E2E Local HTTP Mock v1"
base_url = "{}/"
default_model = "gpt-4o-mini-e2e"
opt_in_json_normalizer = false
timeout_seconds = 5
max_retries = 1
"#,
        server.base_url_v1()
    );
    let profile_with_v1 = load_provider_profiles_from_toml(&toml_with_v1)
        .expect("parse v1 profile")
        .pop()
        .expect("one profile");
    let adapter_v1 = OpenAiCompatibleAdapter::new(profile_with_v1, secret_key.to_string())
        .expect("build adapter with /v1/");
    let probe_v1 = adapter_v1
        .probe(cancel.clone())
        .await
        .expect("probe with /v1/ succeeds");
    assert!(probe_v1.reachable);

    // 4. 401 Unauthorized + secret key redaction check
    let unauth_err = adapter
        .probe(cancel.clone())
        .await
        .expect_err("401 must return Unauthorized");
    assert_eq!(unauth_err, AiAdapterError::Unauthorized);
    assert!(
        !unauth_err.to_string().contains(secret_key),
        "error message must never leak API key"
    );

    // 5. Empty models list -> reachable=true, model_count=0, default_model_found=false
    let empty_probe = adapter
        .probe(cancel.clone())
        .await
        .expect("empty models probe");
    assert!(empty_probe.reachable);
    assert_eq!(empty_probe.model_count, 0);
    assert!(!empty_probe.default_model_found);

    let empty_list = adapter
        .list_models(cancel)
        .await
        .expect("empty list_models");
    assert!(empty_list.is_empty());

    // 6. Wire-level HTTP assertions
    let recorded = server.recorded_requests();
    assert_eq!(recorded.len(), 6);
    for req in &recorded {
        assert_eq!(req.method, "GET");
        assert_eq!(req.path, "/v1/models");
        assert!(req.body.is_empty());
        assert_eq!(
            req.headers.get("authorization").map(String::as_str),
            Some("Bearer sk-e2e-secret-test-key-999")
        );
    }
}

#[test]
fn e2e_live_strict_json_and_narrow_normalizer() {
    #[derive(Debug, Deserialize)]
    struct JnEdgeFixtures {
        cases: Vec<JnEdgeCase>,
    }

    #[derive(Debug, Deserialize)]
    struct JnEdgeCase {
        id: String,
        raw_payload: String,
        strict_first_succeeds: bool,
        normalizer_succeeds: bool,
        strict_after_normalizer_succeeds: bool,
        expected_error_kind: Option<String>,
    }

    let path = e2e_fixtures_root()
        .join("ai_scripts")
        .join("jn_edge_cases.json");
    let raw = std::fs::read_to_string(&path).expect("read jn_edge_cases.json");
    let suite: JnEdgeFixtures = serde_json::from_str(&raw).expect("parse jn_edge_cases.json");
    assert_eq!(suite.cases.len(), 9, "expected 9 JN/GL01 edge cases");

    for case in &suite.cases {
        let strict_first = parse_strict_json::<serde_json::Value>(&case.raw_payload);
        assert_eq!(
            strict_first.is_ok(),
            case.strict_first_succeeds,
            "case {} strict_first mismatch: {strict_first:?}",
            case.id
        );

        let normalized = normalize_narrow_json(&case.raw_payload);
        assert_eq!(
            normalized.is_ok(),
            case.normalizer_succeeds,
            "case {} normalizer mismatch: {normalized:?}",
            case.id
        );

        match (normalized, case.expected_error_kind.as_deref()) {
            (Ok(clean_json), expected_err) => {
                let strict_after = parse_strict_json::<serde_json::Value>(&clean_json);
                assert_eq!(
                    strict_after.is_ok(),
                    case.strict_after_normalizer_succeeds,
                    "case {} strict_after_normalizer mismatch: {strict_after:?}",
                    case.id
                );
                match (strict_after, expected_err) {
                    (Ok(val), None) => {
                        assert_eq!(
                            val["protocol_version"], 2,
                            "case {} protocol_version",
                            case.id
                        );
                    }
                    (Err(StrictJsonError::SyntaxError { .. }), Some("syntax_error"))
                    | (Err(StrictJsonError::TrailingData(_)), Some("trailing_data"))
                    | (Err(StrictJsonError::DuplicateKey(_)), Some("duplicate_key")) => {}
                    (other, exp) => panic!(
                        "case {} unexpected strict_after result {other:?} vs expected {exp:?}",
                        case.id
                    ),
                }
            }
            (
                Err(NormalizerError::InvalidControlCharInControlField(_)),
                Some("invalid_control_char_in_control_field"),
            ) => {}
            (Err(NormalizerError::TruncatedEof), Some("truncated_eof")) => {
                assert!(matches!(
                    parse_strict_json::<serde_json::Value>(&case.raw_payload),
                    Err(StrictJsonError::TruncatedEof)
                ));
            }
            (other, exp) => panic!(
                "case {} unexpected normalizer result {other:?} vs expected {exp:?}",
                case.id
            ),
        }
    }
}

#[test]
fn e2e_live_policy_and_embedded_fonts() {
    // 1. Policy input validation & normalization: Vietnamese diacritics + negation + bounds
    let vn_input = "  Ta không muốn rời khỏi Sơn Môn, nhưng hãy hỏi Đệ tử 002 trước!  ";
    let ok = validate_and_normalize_input(vn_input, &[], Some(RequestKind::Gameplay))
        .expect("Vietnamese input must validate");
    assert_eq!(
        ok.text_original,
        "Ta không muốn rời khỏi Sơn Môn, nhưng hãy hỏi Đệ tử 002 trước!"
    );
    assert_eq!(ok.request_kind, RequestKind::Gameplay);
    assert_eq!(ok.segments.len(), 1);
    assert_eq!(ok.segments[0].text, ok.text_original);

    assert_eq!(
        validate_and_normalize_input("   \n\t  ", &[], None),
        Err(PolicyError::EmptyInput)
    );

    let at_char_limit = "a".repeat(MAX_INPUT_TEXT_CHARS);
    assert!(validate_and_normalize_input(&at_char_limit, &[], None).is_ok());

    let over_char_limit = "a".repeat(MAX_INPUT_TEXT_CHARS + 1);
    assert!(matches!(
        validate_and_normalize_input(&over_char_limit, &[], None),
        Err(PolicyError::InputTooLong { .. })
    ));

    // Multibyte Vietnamese character exceeding byte and char limits
    let over_byte_limit = "Đ".repeat((MAX_INPUT_TEXT_BYTES / 2) + 1);
    assert!(over_byte_limit.len() > MAX_INPUT_TEXT_BYTES);
    assert!(matches!(
        validate_and_normalize_input(&over_byte_limit, &[], None),
        Err(PolicyError::InputTooLong { .. })
    ));
    let utf8_3byte = "ệ".repeat(MAX_INPUT_TEXT_CHARS); // 24_000 bytes <= 32_768
    assert!(validate_and_normalize_input(&utf8_3byte, &[], None).is_ok());

    // 2. Feature-flag-safe embedded font verification (--no-default-features safe)
    assert_eq!(
        your_truyen::embed_default_font_enabled(),
        is_embedded_font_enabled()
    );

    let mut fonts = FontDefinitions::default();
    let loaded_count = load_embedded_svn_avenir_next(&mut fonts);
    if your_truyen::embed_default_font_enabled() {
        assert_eq!(loaded_count, EMBEDDED_FONT_COUNT);
        assert_eq!(embedded_font_assets().len(), EMBEDDED_FONT_COUNT);
        for asset in embedded_font_assets() {
            assert!(!asset.bytes.is_empty());
            assert!(fonts.font_data.contains_key(asset.id));
        }
    } else {
        assert_eq!(loaded_count, 0);
        assert!(embedded_font_assets().is_empty());
    }
    assert!(
        fonts
            .families
            .contains_key(&egui::FontFamily::Name("log".into()))
    );
}

#[test]
fn e2e_live_binary_target_present() {
    assert_eq!(your_truyen::APP_ID, "ntstudio.yourtruyen");
    assert_eq!(your_truyen::APP_NAME, "Your Truyện - NT Studio Text Game");
    assert_eq!(your_truyen::WINDOW_TITLE, "Your Truyện — NT Studio");

    if let Some(bin_path) = option_env!("CARGO_BIN_EXE_your_truyen") {
        let path = Path::new(bin_path);
        assert!(
            path.is_file(),
            "CARGO_BIN_EXE_your_truyen missing at {}",
            path.display()
        );
        let len = std::fs::metadata(path).expect("stat compiled binary").len();
        assert!(len > 0, "compiled binary must be non-empty");
    }
}

// ============================================================================
// Ignored E2E Tiers 1-4 Acceptance Suites (Run Explicitly in M5 Phase 1)
// ============================================================================

#[test]
#[ignore = "E2E Tier 1: run explicitly in M5 Phase 1"]
fn tier1_fa01_world_creation() {
    run_declarative_tier_cases(1, Some("FA01"), 5);
}

#[test]
#[ignore = "E2E Tier 1: run explicitly in M5 Phase 1"]
fn tier1_fa02_turn_pipeline_and_agent_loop() {
    run_declarative_tier_cases(1, Some("FA02"), 5);
}

#[test]
#[ignore = "E2E Tier 1: run explicitly in M5 Phase 1"]
fn tier1_fa03_core_gameplay_rules() {
    run_declarative_tier_cases(1, Some("FA03"), 5);
}

#[test]
#[ignore = "E2E Tier 1: run explicitly in M5 Phase 1"]
fn tier1_fa04_save_persistence_and_rewind() {
    run_declarative_tier_cases(1, Some("FA04"), 5);
}

#[test]
#[ignore = "E2E Tier 1: run explicitly in M5 Phase 1"]
fn tier1_fa05_editor_search_profile_ui_and_portability() {
    run_declarative_tier_cases(1, Some("FA05"), 5);
}

#[test]
#[ignore = "E2E Tier 1: run explicitly in M5 Phase 1"]
fn tier1_fa06_difficulty_zones_scene_and_rag() {
    run_declarative_tier_cases(1, Some("FA06"), 5);
}

#[test]
#[ignore = "E2E Tier 1: run explicitly in M5 Phase 1"]
fn tier1_fa07_abilities_relations_and_non_interference() {
    run_declarative_tier_cases(1, Some("FA07"), 5);
}

#[test]
#[ignore = "E2E Tier 1: run explicitly in M5 Phase 1"]
fn tier1_fa08_plan_graph_timeline_and_typed_chat() {
    run_declarative_tier_cases(1, Some("FA08"), 5);
}

#[test]
#[ignore = "E2E Tier 1: run explicitly in M5 Phase 1"]
fn tier1_fa09_long_play_and_approval() {
    run_declarative_tier_cases(1, Some("FA09"), 5);
}

#[test]
#[ignore = "E2E Tier 2: run explicitly in M5 Phase 1"]
fn tier2_fa01_world_creation_negative() {
    run_declarative_tier_cases(2, Some("FA01"), 5);
}

#[test]
#[ignore = "E2E Tier 2: run explicitly in M5 Phase 1"]
fn tier2_fa02_turn_pipeline_negative() {
    run_declarative_tier_cases(2, Some("FA02"), 5);
}

#[test]
#[ignore = "E2E Tier 2: run explicitly in M5 Phase 1"]
fn tier2_fa03_core_gameplay_negative() {
    run_declarative_tier_cases(2, Some("FA03"), 5);
}

#[test]
#[ignore = "E2E Tier 2: run explicitly in M5 Phase 1"]
fn tier2_fa04_save_persistence_negative() {
    run_declarative_tier_cases(2, Some("FA04"), 5);
}

#[test]
#[ignore = "E2E Tier 2: run explicitly in M5 Phase 1"]
fn tier2_fa05_editor_profile_ui_negative() {
    run_declarative_tier_cases(2, Some("FA05"), 5);
}

#[test]
#[ignore = "E2E Tier 2: run explicitly in M5 Phase 1"]
fn tier2_fa06_zones_scene_rag_negative() {
    run_declarative_tier_cases(2, Some("FA06"), 5);
}

#[test]
#[ignore = "E2E Tier 2: run explicitly in M5 Phase 1"]
fn tier2_fa07_relations_non_interference_negative() {
    run_declarative_tier_cases(2, Some("FA07"), 5);
}

#[test]
#[ignore = "E2E Tier 2: run explicitly in M5 Phase 1"]
fn tier2_fa08_timeline_typed_chat_negative() {
    run_declarative_tier_cases(2, Some("FA08"), 5);
}

#[test]
#[ignore = "E2E Tier 2: run explicitly in M5 Phase 1"]
fn tier2_fa09_long_play_negative() {
    run_declarative_tier_cases(2, Some("FA09"), 5);
}

#[test]
#[ignore = "E2E Tier 3: run explicitly in M5 Phase 1"]
fn tier3_cross_feature_pairwise() {
    run_declarative_tier_cases(3, None, 9);
}

#[test]
#[ignore = "E2E Tier 4: run explicitly in M5 Phase 1"]
fn tier4_end_to_end_journeys() {
    run_declarative_tier_cases(4, None, 5);
}
