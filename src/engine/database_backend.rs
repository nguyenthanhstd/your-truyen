use rusqlite::Connection;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::ai::protocol::WorldDraftProposal;
use crate::ai::provider::{AgentRequest, AiProvider, ChatMessage, ResponseFormatPreference};
use crate::ai::strict_json::parse_strict_json;
use crate::domain::ids::{RequestId, Revision, SaveId, TurnId};
use crate::domain::outcome::{CanonicalReceipt, NarrativeBlockKind};
use crate::engine::bootstrap::{
    BootstrapError, WorldDraft, WorldDraftPreview, bootstrap_world_save_with_operation,
};
use crate::engine::coordinator::{
    BoxFuture, CoordinatorBackend, ProgressEmitter, TurnBackendOutcome, TurnExecutionContext,
};
use crate::engine::events::UserFacingError;
use crate::engine::speaker_labels::{EntityNames, entity_names, resolve_speaker_label};
use crate::engine::turn_runner::TurnRunner;
use crate::engine::view_models::{
    NarrativeBlockView, SaveViewModel, TranscriptSearchView, TurnView, WorldDraftRequest,
};
use crate::platform::paths::AppPaths;
use crate::storage::connection::open_save_connection;
use crate::storage::snapshot_reader::read_world_snapshot;

pub struct DatabaseCoordinatorBackend {
    paths: AppPaths,
    /// Provider hiện hành. `RwLock` cho phép Cài đặt → AI đổi provider lúc chạy:
    // lần gọi kế tiếp thấy provider mới mà không phải khởi động lại app.
    ai_provider: tokio::sync::RwLock<Arc<dyn AiProvider>>,
}

impl DatabaseCoordinatorBackend {
    pub fn new(paths: AppPaths, ai_provider: Arc<dyn AiProvider>) -> Self {
        Self {
            paths,
            ai_provider: tokio::sync::RwLock::new(ai_provider),
        }
    }

    /// Mở bản lưu và **luôn** chạy migration còn thiếu trước khi trả connection.
    ///
    /// `bootstrap` chỉ chạy migration cho bản lưu mới tạo; mọi đường đọc/ghi bản lưu
    /// cũ phải đi qua đây, nếu không schema nâng cấp (ví dụ v20 thêm cột chỉ số) sẽ
    /// làm mọi câu SELECT của `snapshot_reader` thất bại với "no such column".
    fn open_upgraded_connection(db_path: &std::path::Path) -> Result<Connection, String> {
        let mut conn = open_save_connection(db_path)
            .map_err(|e| format!("Lỗi kết nối SQLite bản lưu: {}", e))?;
        crate::storage::migrations::run_migrations(&mut conn)
            .map_err(|e| format!("Lỗi nâng cấp schema bản lưu: {}", e))?;
        Ok(conn)
    }

    fn read_turn_view(
        conn: &Connection,
        names: &EntityNames,
        turn_id_val: i64,
        request_id_str: String,
        rev_val: i64,
        summary: String,
        elapsed_game_ms: u64,
    ) -> Result<TurnView, rusqlite::Error> {
        let turn_id = TurnId::new(turn_id_val as u64);
        let request_id = RequestId::new(request_id_str)
            .unwrap_or_else(|_| RequestId::new("req_unknown").unwrap());
        let revision = Revision::new(rev_val as u64);

        // `restricted` blocks chỉ dành cho nội bộ engine; người chơi không bao giờ được thấy
        // chúng khi nạp lại bản lưu (khớp với `turn_runner::replay_committed_turn`).
        let mut block_stmt = conn.prepare(
            "SELECT block_id, kind, text, speaker_id, channel
             FROM narrative_blocks
             WHERE turn_id = ?1 AND reader_visibility <> 'restricted'
             ORDER BY ordinal ASC;",
        )?;

        let block_rows = block_stmt.query_map([turn_id_val], |brow| {
            let bid: String = brow.get(0)?;
            let kind_str: String = brow.get(1)?;
            let text: String = brow.get(2)?;
            // Cột này chứa **entity id** thô (`npc_1`), không phải tên — phải tra bảng
            // `entities` mới có nhãn đọc được (bug 6).
            let speaker_label: Option<String> =
                resolve_speaker_label(names, brow.get::<_, Option<String>>(3)?.as_deref());
            let channel: Option<String> = brow.get(4)?;

            let kind = match kind_str.to_lowercase().as_str() {
                "action" => NarrativeBlockKind::Action,
                "dialogue" => NarrativeBlockKind::Dialogue,
                "thought" => NarrativeBlockKind::Thought,
                "scene" => NarrativeBlockKind::Scene,
                "system" => NarrativeBlockKind::System,
                "inference" => NarrativeBlockKind::Inference,
                "hypothetical" => NarrativeBlockKind::Hypothetical,
                _ => NarrativeBlockKind::Action,
            };

            Ok(NarrativeBlockView {
                id: bid,
                kind,
                speaker_label,
                channel,
                text,
            })
        })?;

        let mut blocks = Vec::new();
        for b in block_rows {
            blocks.push(b?);
        }

        let player_summary =
            if let Some(stripped) = summary.strip_prefix(&format!("Lượt {}: ", turn_id_val)) {
                stripped.to_string()
            } else {
                summary
            };

        // Lời người chơi cho bong bóng chat (bug 10). Bản ghi chỉ tồn tại khi
        // `text_original` không rỗng, nên `None` là bình thường với lượt hệ thống sinh.
        let player_input = conn
            .query_row(
                "SELECT content FROM messages
                 WHERE turn_id = ?1 AND role = 'player'
                 ORDER BY message_id LIMIT 1;",
                [turn_id_val],
                |r| r.get::<_, String>(0),
            )
            .unwrap_or_default();

        // Mốc thời gian truyện của đúng lượt này: đồng hồ tích luỹ nằm ở
        // `world_state_revisions` của `revision_after`, nên hai lượt liên tiếp nối nhau
        // thay vì mỗi lượt tự đếm lại từ 0.
        let clock_label = conn
            .query_row(
                "SELECT COALESCE(game_time_ms, 0) FROM world_state_revisions WHERE revision = ?1;",
                [rev_val],
                |r| r.get::<_, i64>(0),
            )
            .map(|ms| crate::domain::game_clock::format_clock(ms.max(0) as u64))
            .unwrap_or_else(|_| crate::domain::game_clock::format_clock(0));

        Ok(TurnView {
            turn_id,
            request_id,
            revision,
            player_summary,
            blocks,
            elapsed_game_ms,
            clock_label,
            player_input,
        })
    }

    /// Cảnh mở đầu dựng từ `world_settings` + **revision khởi tạo**. Không ghi gì vào DB:
    /// xem giải thích ở `crate::engine::prologue`.
    fn load_opening_scene(
        conn: &Connection,
        snapshot: &crate::domain::world::WorldSnapshot,
    ) -> crate::engine::prologue::OpeningScene {
        let mut settings = std::collections::BTreeMap::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT setting_key, setting_value FROM world_settings
             WHERE setting_key IN ('world_name', 'lore_summary', 'tone', 'narration_perspective');",
        ) && let Ok(rows) =
            stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for row in rows.flatten() {
                settings.insert(row.0, row.1);
            }
        }
        let facts = crate::engine::prologue::OpeningFacts::from_snapshot(snapshot);
        // F17: địa điểm/NPC của cảnh mở đầu phải lấy từ revision 1, không phải từ chỗ
        // người chơi đang đứng lúc nạp save — nếu không câu "tỉnh dậy giữa X" sẽ đổi
        // theo chân nhân vật. Đọc hỏng rev 1 thì rơi về facts hiện tại (vẫn hơn là
        // không có cảnh mở đầu).
        let facts = match read_world_snapshot(conn, Revision::new(1)) {
            Ok(start_snapshot) => {
                let start = crate::engine::prologue::OpeningFacts::from_snapshot(&start_snapshot);
                facts.anchored_at(&start)
            }
            Err(_) => facts,
        };
        let ctx = crate::engine::prologue::OpeningContext::from_settings_map(&settings);
        crate::engine::prologue::build_opening_scene(&facts, &ctx)
    }

    fn load_recent_turns(
        conn: &Connection,
        limit: usize,
    ) -> Result<Vec<TurnView>, rusqlite::Error> {
        // Lấy `limit` lượt **mới nhất** (DESC) rồi đảo lại để giữ thứ tự thời gian.
        let mut stmt = conn.prepare(
            "SELECT tc.turn_id, tc.request_id, tc.revision_after, COALESCE(sr.summary, ''),
                    tc.canonical_receipt_json
             FROM turn_commits tc
             LEFT JOIN save_revisions sr ON sr.turn_id = tc.turn_id
             ORDER BY tc.turn_id DESC
             LIMIT ?1;",
        )?;

        let rows = stmt.query_map([limit as i64], |row| {
            let tid: i64 = row.get(0)?;
            let rid: String = row.get(1)?;
            let rev: i64 = row.get(2)?;
            let summary: String = row.get(3)?;
            let receipt_json: String = row.get(4)?;
            Ok((tid, rid, rev, summary, receipt_json))
        })?;

        let mut turns = Vec::new();
        let names = entity_names(conn);
        for r in rows {
            let (tid, rid, rev, summary, receipt_json) = r?;
            let elapsed_game_ms = serde_json::from_str::<CanonicalReceipt>(&receipt_json)
                .map(|r| r.elapsed_game_ms)
                .unwrap_or(0);
            turns.push(Self::read_turn_view(
                conn,
                &names,
                tid,
                rid,
                rev,
                summary,
                elapsed_game_ms,
            )?);
        }

        turns.reverse();
        Ok(turns)
    }
}

impl DatabaseCoordinatorBackend {
    /// Đổi provider đang dùng ngay lập tức (sau khi người chơi lưu hồ sơ + khoá mới).
    ///
    /// Lượt đang chạy đã giữ bản `Arc` cũ nên **không** bị đổi giữa chừng; lượt kế tiếp
    /// dùng provider mới.
    ///
    /// Đồng bộ (`try_write`) để `UiBridge` giữ được `&EngineCoordinator` thay vì
    /// `&mut self`: chỉ thiết lập **một lần** lúc lưu hồ sơ, không giành với ai.
    pub fn replace_ai_provider_now(&self, provider: Arc<dyn AiProvider>) -> bool {
        match self.ai_provider.try_write() {
            Ok(mut guard) => {
                *guard = provider;
                true
            }
            Err(_) => false,
        }
    }
}

impl CoordinatorBackend for DatabaseCoordinatorBackend {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn probe_ai_provider(
        &self,
        profile: crate::ai::provider::ProviderProfileConfig,
        api_key: String,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::AiProbeResultView, UserFacingError>> {
        Box::pin(async move {
            use crate::ai::openai_compatible::OpenAiCompatibleAdapter;
            let provider_id = profile.provider_id.clone();
            let adapter = OpenAiCompatibleAdapter::new(profile, api_key).map_err(|e| {
                // `user_facing_reason` là chuỗi cố định, không lẫn khoá hay body provider.
                UserFacingError::network(format!(
                    "Hồ sơ provider không dựng được adapter: {}",
                    e.user_facing_reason()
                ))
            })?;
            // Không prefix "Không kết nối được": cùng câu đó từng đè lên cả lỗi
            // key sai lẫn lỗi đọc payload, khiến người dùng tưởng hỏng mạng.
            // `user_facing_reason()` đã là chuỗi cố định, không chứa khoá/body.
            let report = adapter.probe(CancellationToken::new()).await.map_err(|e| {
                UserFacingError::network(format!(
                    "Kiểm tra kết nối thất bại: {}",
                    e.user_facing_reason()
                ))
            })?;
            Ok(crate::engine::view_models::AiProbeResultView {
                provider_id,
                reachable: report.reachable,
                model_count: report.model_count,
                default_model_found: report.default_model_found,
                message: report.message,
            })
        })
    }

    fn load_save(&self, save_id: SaveId) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
        Box::pin(async move {
            let db_path = self.paths.save_world_db_path(&save_id);
            if !db_path.exists() {
                return Err(UserFacingError::storage(format!(
                    "Bản lưu '{}' không tồn tại tại: {}",
                    save_id.as_str(),
                    db_path.display()
                )));
            }

            let conn =
                Self::open_upgraded_connection(&db_path).map_err(UserFacingError::storage)?;

            // Phục hồi sau khi app bị đóng giữa lượt: đánh dấu attempt `running`
            // thành `interrupted` (KHÔNG tự động replay) rồi dọn raw body theo TR01.
            let now = crate::storage::migrations::chrono_now_iso();
            if let Err(e) = crate::storage::recovery::mark_interrupted_attempts(&conn, &now) {
                tracing::warn!(error = %e, "Không đánh dấu được attempt bị ngắt");
            }
            if let Err(e) = crate::storage::trace_retention::enforce_retention(&conn) {
                tracing::warn!(error = %e, "Không áp được chính sách lưu vết");
            }

            // Bản lưu tạo trước NHAT-KY 146 không có tuổi lẫn kỹ năng nhập môn, trong khi
            // panel Trạng thái luôn hiển thị hai mục đó. Backfill idempotent tại đây để
            // người chơi cũ thấy đủ dữ liệu mà không cần tạo lại thế giới.
            match crate::storage::starter_kit::ensure_starter_kit(&conn) {
                Ok(true) => tracing::info!("Đã bổ sung tuổi/kỹ năng nhập môn cho bản lưu cũ"),
                Ok(false) => {}
                Err(e) => tracing::warn!(error = %e, "Không bổ sung được tuổi/kỹ năng nhập môn"),
            }

            // Bản lưu tạo trước NHAT-KY 153 chưa có chỉ mục RAG (`documents_fts` /
            // `events_fts` rỗng), nên model sẽ "quên" toàn bộ quá khứ của truyện. Chỉ
            // mục là dữ liệu suy ra nên backfill lại an toàn và chỉ chạy một lần.
            match crate::engine::knowledge_backfill::backfill_if_empty(&conn) {
                Ok(Some(report)) if !report.is_empty() => tracing::info!(
                    documents = report.documents,
                    events = report.events,
                    "Đã dựng chỉ mục tri thức cho bản lưu cũ"
                ),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "Không dựng được chỉ mục tri thức"),
            }

            let current_rev: i64 = conn
                .query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| r.get(0))
                .map_err(|e| {
                    UserFacingError::storage(format!("Không đọc được revision bản lưu: {}", e))
                })?;

            let snapshot =
                read_world_snapshot(&conn, Revision::new(current_rev as u64)).map_err(|e| {
                    UserFacingError::storage(format!("Lỗi đọc snapshot thế giới: {}", e))
                })?;

            let player = snapshot
                .characters
                .get(&snapshot.player_character_id)
                .ok_or_else(|| {
                    UserFacingError::storage("Không tìm thấy nhân vật chính trong bản lưu")
                })?;

            let location_name = snapshot
                .locations
                .get(&player.location_id)
                .map(|l| l.name.clone())
                .unwrap_or_else(|| "Không rõ địa điểm".to_string());

            let title: String = conn
                .query_row(
                    "SELECT setting_value FROM world_settings WHERE setting_key = 'world_name' LIMIT 1;",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or_else(|_| format!("Bản lưu {}", save_id.as_str()));

            let recent_turns = Self::load_recent_turns(&conn, 50).map_err(|e| {
                UserFacingError::storage(format!("Lỗi đọc danh sách lượt trước: {}", e))
            })?;

            let opening_scene = Self::load_opening_scene(&conn, &snapshot);

            let realm_label = if player.cultivation.stage > 0 {
                format!(
                    "{} tầng {}",
                    player.cultivation.realm_name, player.cultivation.stage
                )
            } else {
                player.cultivation.realm_name.clone()
            };

            Ok(SaveViewModel {
                save_id,
                title,
                revision: snapshot.revision,
                player_name: player.name.clone(),
                realm_label,
                location_name,
                hp: player.stats.hp,
                max_hp: player.stats.max_hp,
                qi: player.stats.qi,
                max_qi: player.stats.max_qi,
                stamina: player.stats.stamina,
                max_stamina: player.stats.max_stamina,
                recent_turns,
                opening_scene: Some(opening_scene),
            })
        })
    }

    fn execute_turn(
        &self,
        ctx: TurnExecutionContext,
        progress: ProgressEmitter,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, TurnBackendOutcome> {
        Box::pin(async move {
            let db_path = self.paths.save_world_db_path(&ctx.save_id);
            if !db_path.exists() {
                return TurnBackendOutcome::Failed {
                    error: UserFacingError::storage(format!(
                        "Bản lưu '{}' không tồn tại tại: {}",
                        ctx.save_id.as_str(),
                        db_path.display()
                    )),
                    recoverable_input: ctx.text_original,
                };
            }

            let mut conn = match Self::open_upgraded_connection(&db_path) {
                Ok(c) => c,
                Err(e) => {
                    return TurnBackendOutcome::Failed {
                        error: UserFacingError::storage(e),
                        recoverable_input: ctx.text_original,
                    };
                }
            };

            let staging_dir = self.paths.staging_dir();
            let _ = std::fs::create_dir_all(&staging_dir);

            let progress_emitter: crate::engine::turn_runner::ProgressEmitter =
                Arc::new(move |phase, flag, _msg| {
                    progress.emit(phase, flag, 0, 0);
                });

            TurnRunner::execute_turn(
                &mut conn,
                self.ai_provider.read().await.clone(),
                ctx,
                &staging_dir,
                progress_emitter,
                cancel,
                true,
            )
            .await
        })
    }

    fn get_turn_result(
        &self,
        save_id: SaveId,
        request_id: RequestId,
    ) -> BoxFuture<'_, Result<Option<TurnView>, UserFacingError>> {
        Box::pin(async move {
            let db_path = self.paths.save_world_db_path(&save_id);
            if !db_path.exists() {
                return Ok(None);
            }

            let conn =
                Self::open_upgraded_connection(&db_path).map_err(UserFacingError::storage)?;

            let mut stmt = match conn.prepare(
                "SELECT tc.turn_id, tc.request_id, tc.revision_after, COALESCE(sr.summary, ''),
                        tc.canonical_receipt_json
                 FROM turn_commits tc
                 LEFT JOIN save_revisions sr ON sr.turn_id = tc.turn_id
                 WHERE tc.request_id = ?1;",
            ) {
                Ok(s) => s,
                Err(e) => {
                    return Err(UserFacingError::storage(format!(
                        "Lỗi truy vấn turn: {}",
                        e
                    )));
                }
            };

            let mut rows = match stmt.query([request_id.as_str()]) {
                Ok(r) => r,
                Err(e) => {
                    return Err(UserFacingError::storage(format!(
                        "Lỗi truy vấn turn: {}",
                        e
                    )));
                }
            };

            if let Some(row) = rows
                .next()
                .map_err(|e| UserFacingError::storage(e.to_string()))?
            {
                let tid: i64 = row
                    .get(0)
                    .map_err(|e| UserFacingError::storage(e.to_string()))?;
                let rid: String = row
                    .get(1)
                    .map_err(|e| UserFacingError::storage(e.to_string()))?;
                let rev: i64 = row
                    .get(2)
                    .map_err(|e| UserFacingError::storage(e.to_string()))?;
                let summary: String = row
                    .get(3)
                    .map_err(|e| UserFacingError::storage(e.to_string()))?;
                let receipt_json: String = row
                    .get(4)
                    .map_err(|e| UserFacingError::storage(e.to_string()))?;
                let elapsed_game_ms = serde_json::from_str::<CanonicalReceipt>(&receipt_json)
                    .map(|r| r.elapsed_game_ms)
                    .unwrap_or(0);

                let view = Self::read_turn_view(
                    &conn,
                    &entity_names(&conn),
                    tid,
                    rid,
                    rev,
                    summary,
                    elapsed_game_ms,
                )
                .map_err(|e| UserFacingError::storage(format!("Lỗi đọc turn view: {}", e)))?;
                Ok(Some(view))
            } else {
                Ok(None)
            }
        })
    }

    fn generate_world_draft(
        &self,
        request: WorldDraftRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<(WorldDraft, WorldDraftPreview), UserFacingError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(UserFacingError::engine(
                    "Đã hủy tạo bản nháp thế giới.".to_string(),
                ));
            }

            let mut draft = if !request.use_ai_generator {
                request
                    .build_template_draft()
                    .map_err(UserFacingError::engine)?
            } else {
                // Mẫu đầy đủ sinh bằng `serde_json` để khớp đúng `WorldDraftProposal`:
                // prompt cũ chỉ liệt kê 5 trường, model bỏ qua `player.start_location_id`
                // và `locations` rồi bị parser từ chối (NHAT-KY 108).
                //
                // Chỉ số khởi đầu **không còn là hằng số rời**: chúng được suy ra từ 4
                // thuộc tính gốc ở cấp 1 qua `attributes::derive`. In số cứng ở đây (mẫu
                // cũ ghi 100/100/50/50) làm model sinh bản lưu mang trần lệch bảng dẫn
                // xuất ngay từ revision 1, và cú đột phá đầu tiên sẽ thấy trần co lại
                // (NHAT-KY 135).
                let derived = crate::domain::attributes::derive(
                    crate::domain::attributes::Attributes::default(),
                    1,
                );
                let example = serde_json::json!({
                    "protocol_version": 2,
                    "world_name": request.world_name,
                    "lore_summary": request.lore_description,
                    "tone": if request.tone.trim().is_empty() { "xianxia" } else { request.tone.trim() },
                    "narration_perspective": request.narration_perspective.as_setting_str(),
                    "difficulty_preset": request.selected_preset.as_setting_key(),
                    "rule_pack": "tu_tien_co_ban_v1",
                    "world_seed": 1,
                    "player": {
                        "name": request.player_name,
                        "start_location_id": "loc_1",
                        "initial_hp": derived.max_hp,
                        "initial_max_hp": derived.max_hp,
                        "initial_qi": derived.max_qi,
                        "initial_max_qi": derived.max_qi
                    },
                    "locations": [
                        {"location_id": "loc_1", "name": "<tên địa điểm bắt đầu>",
                         "description": "<mô tả một câu>", "danger_level": 0},
                        {"location_id": "loc_2", "name": "<tên địa điểm thứ hai>",
                         "description": "<mô tả một câu>", "danger_level": 1}
                    ],
                    "edges": [
                        {"from": "loc_1", "to": "loc_2", "travel_time_ms": 2700000,
                         "is_bidirectional": true}
                    ],
                    "npcs": [{
                        "npc_id": "npc_1", "name": "<tên NPC>",
                        "description": "<mô tả một câu>", "start_location_id": "loc_1",
                        "initial_hp": 50, "initial_max_hp": 50,
                        "initial_qi": 20, "initial_max_qi": 50
                    }],
                    "documents": {},
                    "requested_mechanisms": []
                });
                let prompt = format!(
                    "Hãy tạo thế giới tu tiên và trả về ĐÚNG MỘT JSON object theo mẫu dưới đây \
                     (giữ nguyên mọi khoá và kiểu dữ liệu; chỉ thay nội dung trong `<...>` và \
                     các giá trị số cho hợp lý):\n{example}\n\
                     Bắt buộc:\n\
                     - `player.start_location_id` phải là một `location_id` trong `locations`.\n\
                     - Mọi `edges[].from`/`edges[].to` và `npcs[].start_location_id` cũng phải \
                     là `location_id` có trong `locations`.\n\
                     - `locations` cần ít nhất 2 địa điểm; `danger_level` là số nguyên 0-5.\n\
                     - `rule_pack` giữ nguyên \"tu_tien_co_ban_v1\", `protocol_version` = 2."
                );
                // Sao ra `Arc` rồi nhả read-guard trước khi gọi mạng: lượt này giữ provider
                // cũ nếu người chơi đổi cấu hình giữa chừng, và phía UI lưu hồ sơ mới không
                // phải đợi hết lượt sinh thế giới.
                let provider = self.ai_provider.read().await.clone();
                let ai_req = AgentRequest {
                    messages: vec![
                        ChatMessage::system(
                            "Bạn là kiến trúc sư thế giới cho game tu tiên. Chỉ trả về một JSON object WorldDraftProposal hợp lệ.",
                        ),
                        ChatMessage::user(prompt),
                    ],
                    temperature: Some(0.4),
                    // Trần 2 048 cũ cắt giữa bản nháp thế giới nhiều địa điểm; dùng đúng
                    // trần người chơi đã khai cho provider này.
                    max_tokens: Some(provider.capabilities().max_output_tokens),
                    model: None,
                    response_format: Some(ResponseFormatPreference::JsonObject),
                };
                let raw = provider
                    .generate(ai_req, None, cancel.clone())
                    .await
                    .map_err(|e| {
                        // Chỉ nêu loại sự cố: body provider có thể chứa khoá API.
                        UserFacingError::network(format!(
                            "Lỗi gọi AI tạo thế giới: {}",
                            e.user_facing_reason()
                        ))
                    })?;

                if cancel.is_cancelled() {
                    return Err(UserFacingError::engine(
                        "Đã hủy tạo bản nháp thế giới.".to_string(),
                    ));
                }

                let proposal: WorldDraftProposal =
                    parse_strict_json(&raw.content).map_err(|e| {
                        UserFacingError::engine(format!("JSON đề xuất thế giới không hợp lệ: {e}"))
                    })?;

                let mut parsed = WorldDraft::try_from(proposal).map_err(|e| {
                    UserFacingError::engine(format!("Bản nháp AI vi phạm hợp đồng: {e}"))
                })?;
                parsed.difficulty_preset = request.selected_preset;
                parsed.narration_perspective = request.narration_perspective;
                // Tên người chơi là ý người dùng: model hay trả lại tên trong mẫu JSON
                // ("Lâm Phong") thay vì tên đã nhập, làm đổi tên nhân vật không có tác dụng.
                let requested_name = request.player_name.trim();
                if !requested_name.is_empty()
                    && let Some(player) = parsed.player.as_mut()
                {
                    player.name = requested_name.to_string();
                }
                if !request.tone.trim().is_empty() {
                    parsed.tone = request.tone.trim().to_string();
                }
                if let Some(seed) = request.world_seed {
                    parsed.world_seed = seed;
                }
                if !request.requested_mechanisms.is_empty() {
                    parsed.requested_mechanisms = request.requested_mechanisms.clone();
                }
                parsed
            };

            draft
                .resolve_temp_refs(&BTreeMap::new())
                .map_err(|e| UserFacingError::engine(format!("Lỗi phân giải tham chiếu: {e}")))?;
            let preview = draft
                .generate_preview()
                .map_err(|e| UserFacingError::engine(format!("Bản nháp không hợp lệ: {e}")))?;
            Ok((draft, preview))
        })
    }

    fn confirm_world_draft(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        draft: WorldDraft,
    ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
        Box::pin(async move {
            let db_path = self.paths.save_world_db_path(&save_id);
            let save_id_for_blocking = save_id.clone();

            let bootstrap_res = tokio::task::spawn_blocking(move || {
                let conn = bootstrap_world_save_with_operation(
                    &db_path,
                    &save_id_for_blocking,
                    &draft,
                    Some(operation_id),
                )?;
                drop(conn);
                Ok::<(), BootstrapError>(())
            })
            .await
            .map_err(|e| UserFacingError::storage(format!("Tác vụ khởi tạo bị gián đoạn: {e}")))?;

            bootstrap_res.map_err(|e| match e {
                BootstrapError::InvalidDraft(err) => UserFacingError::engine(err.to_string()),
                other => UserFacingError::storage(format!("Lỗi khởi tạo bản lưu: {other}")),
            })?;

            self.load_save(save_id).await
        })
    }

    fn export_world_markdown(
        &self,
        save_id: SaveId,
        dest_dir: std::path::PathBuf,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::ExportResultView, UserFacingError>> {
        Box::pin(async move {
            let db_path = self.paths.save_world_db_path(&save_id);
            let save_id_for_blocking = save_id.clone();
            let dest_for_blocking = dest_dir.clone();
            let now = crate::storage::migrations::chrono_now_iso();

            let res = tokio::task::spawn_blocking(move || {
                let conn = Self::open_upgraded_connection(&db_path).map_err(|e| {
                    crate::storage::markdown_export::MarkdownExportError::Io(std::io::Error::other(
                        e.to_string(),
                    ))
                })?;
                crate::storage::markdown_export::export_world_markdown(
                    &conn,
                    &save_id_for_blocking,
                    &dest_for_blocking,
                    &now,
                )
            })
            .await
            .map_err(|e| UserFacingError::storage(format!("Tác vụ export bị gián đoạn: {e}")))?;

            let manifest = res.map_err(|e| UserFacingError::storage(e.to_string()))?;
            let total_bytes = manifest.files.iter().map(|f| f.bytes).sum();
            Ok(crate::engine::view_models::ExportResultView {
                save_id,
                dest_dir,
                source_revision: Revision::new(manifest.source_revision),
                file_count: manifest.files.len(),
                total_bytes,
            })
        })
    }

    fn preview_lore_import(
        &self,
        save_id: SaveId,
        source_dir: std::path::PathBuf,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::LoreImportPreviewView, UserFacingError>>
    {
        Box::pin(async move {
            let db_path = self.paths.save_world_db_path(&save_id);

            let res = tokio::task::spawn_blocking(move || {
                let conn = Self::open_upgraded_connection(&db_path).map_err(|e| {
                    crate::storage::markdown_export::MarkdownExportError::Io(std::io::Error::other(
                        e.to_string(),
                    ))
                })?;
                crate::storage::markdown_export::preview_lore_import(&conn, &source_dir)
            })
            .await
            .map_err(|e| UserFacingError::storage(format!("Tác vụ đọc lore bị gián đoạn: {e}")))?;

            let preview = res.map_err(|e| UserFacingError::storage(e.to_string()))?;
            Ok(crate::engine::view_models::LoreImportPreviewView {
                save_id,
                source_dir: preview.source_dir.clone(),
                source_revision: Revision::new(preview.source_revision),
                added: preview.added.clone(),
                modified: preview.modified.clone(),
                removed: preview.removed.clone(),
            })
        })
    }

    fn confirm_lore_import(
        &self,
        save_id: SaveId,
        source_dir: std::path::PathBuf,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::LoreImportResultView, UserFacingError>>
    {
        Box::pin(async move {
            let db_path = self.paths.save_world_db_path(&save_id);

            let res = tokio::task::spawn_blocking(move || {
                let mut conn = Self::open_upgraded_connection(&db_path).map_err(|e| {
                    crate::storage::markdown_export::MarkdownExportError::Io(std::io::Error::other(
                        e.to_string(),
                    ))
                })?;
                let preview =
                    crate::storage::markdown_export::preview_lore_import(&conn, &source_dir)?;
                crate::storage::markdown_export::commit_lore_import(&mut conn, &preview, false)
            })
            .await
            .map_err(|e| UserFacingError::storage(format!("Tác vụ nhập lore bị gián đoạn: {e}")))?;

            let outcome = res.map_err(|e| UserFacingError::storage(e.to_string()))?;
            Ok(crate::engine::view_models::LoreImportResultView {
                save_id,
                revision: outcome.revision,
                added: outcome.added,
                modified: outcome.modified,
                removed: outcome.removed,
            })
        })
    }

    fn list_saves(
        &self,
    ) -> BoxFuture<'_, Result<Vec<crate::engine::view_models::SaveSummaryView>, UserFacingError>>
    {
        Box::pin(async move {
            let saves_dir = self.paths.saves_dir();
            let res = tokio::task::spawn_blocking(move || {
                let mut out = Vec::new();
                let entries = match std::fs::read_dir(&saves_dir) {
                    Ok(e) => e,
                    Err(_) => return out,
                };
                for entry in entries.flatten() {
                    if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        continue;
                    }
                    let db_path = entry.path().join("world.sqlite");
                    if !db_path.exists() {
                        continue;
                    }
                    if let Ok(summary) = read_save_summary(&db_path) {
                        out.push(summary);
                    }
                }
                out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                out
            })
            .await
            .map_err(|e| UserFacingError::storage(format!("Tác vụ liệt kê bị gián đoạn: {e}")))?;
            Ok(res)
        })
    }

    fn rename_save(
        &self,
        save_id: SaveId,
        new_title: String,
    ) -> BoxFuture<'_, Result<(), UserFacingError>> {
        Box::pin(async move {
            let trimmed = new_title.trim().to_string();
            if trimmed.is_empty() {
                return Err(UserFacingError::engine("Tên bản lưu không được để trống."));
            }
            let db_path = self.paths.save_world_db_path(&save_id);
            let res = tokio::task::spawn_blocking(move || -> Result<(), String> {
                let conn = Self::open_upgraded_connection(&db_path)?;
                conn.execute(
                    "INSERT INTO world_settings (setting_key, setting_value) VALUES ('world_name', ?1) \
                     ON CONFLICT(setting_key) DO UPDATE SET setting_value = excluded.setting_value;",
                    [&trimmed],
                )
                .map_err(|e| e.to_string())?;
                Ok(())
            })
            .await
            .map_err(|e| UserFacingError::storage(format!("Tác vụ đổi tên bị gián đoạn: {e}")))?;
            res.map_err(UserFacingError::storage)
        })
    }

    fn spend_attribute_point(
        &self,
        save_id: SaveId,
        kind: crate::domain::attributes::AttributeKind,
        amount: u64,
    ) -> BoxFuture<'_, Result<Revision, UserFacingError>> {
        Box::pin(async move {
            let db_path = self.paths.save_world_db_path(&save_id);
            let res = tokio::task::spawn_blocking(move || -> Result<Revision, String> {
                let mut conn = Self::open_upgraded_connection(&db_path)?;
                let character_id: String = conn
                    .query_row(
                        "SELECT character_id FROM characters WHERE role = 'player' \
                         ORDER BY character_id LIMIT 1;",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(|e| format!("Không tìm thấy nhân vật chính: {e}"))?;
                let character_id =
                    crate::domain::ids::EntityId::new(character_id).map_err(|e| e.to_string())?;
                let change = crate::storage::management_commit::ManagementChange::AttributeSpend {
                    character_id,
                    kind,
                    amount,
                };
                crate::storage::management_commit::commit_management_change(
                    &mut conn, &change, false,
                )
                .map(|outcome| outcome.revision)
                .map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| UserFacingError::storage(format!("Tác vụ cộng điểm bị gián đoạn: {e}")))?;
            res.map_err(UserFacingError::storage)
        })
    }

    fn rewind_last_turn(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        new_rng_branch: bool,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::TurnRewoundView, UserFacingError>> {
        Box::pin(async move {
            let source_db = self.paths.save_world_db_path(&save_id);
            let new_save_id = SaveId::new(format!(
                "{}_{}",
                save_id.as_str(),
                &operation_id.simple().to_string()[..8]
            ))
            .map_err(|e| UserFacingError::engine(e.to_string()))?;
            let final_dir = self.paths.save_dir(&new_save_id);
            let staging_dir = self.paths.restore_staging_dir(&new_save_id);
            let snapshot_dir = self.paths.save_snapshots_dir(&save_id).join("rewind");
            let op_str = operation_id.to_string();
            let now = crate::storage::migrations::chrono_now_iso();
            let source_for_blocking = save_id.clone();
            let new_for_blocking = new_save_id.clone();

            let res = tokio::task::spawn_blocking(move || -> Result<(bool, String, Vec<crate::domain::action::InputSegment>), String> {
                let conn = Self::open_upgraded_connection(&source_db)?;
                let last_turn: i64 = conn
                    .query_row("SELECT COALESCE(MAX(turn_id), 0) FROM turn_commits;", [], |r| r.get(0))
                    .map_err(|e| e.to_string())?;
                if last_turn == 0 {
                    return Err("Bản lưu chưa có lượt nào để tua lại.".to_string());
                }
                let retry = crate::storage::turn_rewind::retry_turn_input(&conn, last_turn)
                    .map_err(|e| e.to_string())?;
                drop(conn);

                let req = crate::storage::turn_rewind::BranchRequest {
                    source_db_path: &source_db,
                    source_save_id: &source_for_blocking,
                    turn_id: last_turn,
                    new_save_id: &new_for_blocking,
                    final_dir: &final_dir,
                    staging_dir: &staging_dir,
                    snapshot_dir: &snapshot_dir,
                    operation_id: &op_str,
                    new_title: None,
                    now_iso: &now,
                };
                let outcome = crate::storage::turn_rewind::create_branch_save(&req)
                    .map_err(|e| e.to_string())?;
                if new_rng_branch {
                    // Nhánh RNG mới: đổi `world_seed` để mọi roll về sau khác nhánh gốc.
                    let conn = Self::open_upgraded_connection(&outcome.new_db_path)?;
                    let seed = uuid::Uuid::new_v4().simple().to_string();
                    conn.execute(
                        "INSERT INTO world_settings (setting_key, setting_value) VALUES ('world_seed', ?1) \
                         ON CONFLICT(setting_key) DO UPDATE SET setting_value = excluded.setting_value;",
                        [&seed],
                    )
                    .map_err(|e| e.to_string())?;
                }
                Ok((outcome.created, retry.text, retry.segments))
            })
            .await
            .map_err(|e| UserFacingError::storage(format!("Tác vụ tua lại bị gián đoạn: {e}")))?;

            let (created, restored_input, restored_segments) =
                res.map_err(UserFacingError::storage)?;
            let new_save_view = self.load_save(new_save_id).await?;
            Ok(crate::engine::view_models::TurnRewoundView {
                new_save_view: Box::new(new_save_view),
                restored_input,
                restored_segments,
                created,
            })
        })
    }

    fn branch_from_turn(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        target_revision: Revision,
        new_title: String,
    ) -> BoxFuture<'_, Result<SaveViewModel, UserFacingError>> {
        Box::pin(async move {
            let source_db = self.paths.save_world_db_path(&save_id);
            let new_save_id = SaveId::new(format!(
                "{}_{}",
                save_id.as_str(),
                &operation_id.simple().to_string()[..8]
            ))
            .map_err(|e| UserFacingError::engine(e.to_string()))?;
            let final_dir = self.paths.save_dir(&new_save_id);
            let staging_dir = self.paths.restore_staging_dir(&new_save_id);
            let snapshot_dir = self.paths.save_snapshots_dir(&save_id).join("branch");
            let op_str = operation_id.to_string();
            let now = crate::storage::migrations::chrono_now_iso();
            let source_for_blocking = save_id.clone();
            let new_for_blocking = new_save_id.clone();
            let title_for_blocking = new_title.trim().to_string();

            let res = tokio::task::spawn_blocking(move || -> Result<(), String> {
                let conn = Self::open_upgraded_connection(&source_db)?;
                let rev_i64 = target_revision.try_to_i64().map_err(|e| e.to_string())?;
                // Nhánh "từ lượt này" = trước lựa chọn của lượt đó, nên tìm lượt có
                // `revision_before` đúng bằng revision đích.
                let turn_id: i64 = conn
                    .query_row(
                        "SELECT turn_id FROM turn_commits WHERE revision_before = ?1 ORDER BY turn_id LIMIT 1;",
                        [rev_i64],
                        |r| r.get(0),
                    )
                    .map_err(|_| {
                        format!(
                            "Revision {} không phải điểm bắt đầu của lượt nào.",
                            target_revision.as_u64()
                        )
                    })?;
                drop(conn);

                let title_opt = if title_for_blocking.is_empty() {
                    None
                } else {
                    Some(title_for_blocking.as_str())
                };
                let req = crate::storage::turn_rewind::BranchRequest {
                    source_db_path: &source_db,
                    source_save_id: &source_for_blocking,
                    turn_id,
                    new_save_id: &new_for_blocking,
                    final_dir: &final_dir,
                    staging_dir: &staging_dir,
                    snapshot_dir: &snapshot_dir,
                    operation_id: &op_str,
                    new_title: title_opt,
                    now_iso: &now,
                };
                crate::storage::turn_rewind::create_branch_save(&req)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| UserFacingError::storage(format!("Tác vụ tạo nhánh bị gián đoạn: {e}")))?;

            res.map_err(UserFacingError::storage)?;
            self.load_save(new_save_id).await
        })
    }

    fn clone_save(
        &self,
        save_id: SaveId,
        operation_id: uuid::Uuid,
        new_title: String,
    ) -> BoxFuture<'_, Result<(SaveViewModel, bool), UserFacingError>> {
        Box::pin(async move {
            let source_db = self.paths.save_world_db_path(&save_id);
            let new_save_id = SaveId::new(format!(
                "{}_{}",
                save_id.as_str(),
                &operation_id.simple().to_string()[..8]
            ))
            .map_err(|e| UserFacingError::engine(e.to_string()))?;
            let final_dir = self.paths.save_dir(&new_save_id);
            let staging_dir = self.paths.restore_staging_dir(&new_save_id);
            let snapshot_dir = self.paths.save_snapshots_dir(&save_id).join("clone");
            let op_str = operation_id.to_string();
            let now = crate::storage::migrations::chrono_now_iso();
            let source_for_blocking = save_id.clone();
            let new_for_blocking = new_save_id.clone();
            let title_for_blocking = new_title.trim().to_string();
            let user_notes_src = self.paths.save_user_notes_path(&save_id);
            let user_notes_dst = self.paths.save_user_notes_path(&new_save_id);
            let notes_new_id = new_save_id.as_str().to_string();

            let res = tokio::task::spawn_blocking(
                move || -> Result<(bool, Option<UserFacingError>), String> {
                    let title_opt = if title_for_blocking.is_empty() {
                        None
                    } else {
                        Some(title_for_blocking.as_str())
                    };
                    let req = crate::storage::save_clone::CloneRequest {
                        source_db_path: &source_db,
                        source_save_id: &source_for_blocking,
                        new_save_id: &new_for_blocking,
                        final_dir: &final_dir,
                        staging_dir: &staging_dir,
                        snapshot_dir: &snapshot_dir,
                        operation_id: &op_str,
                        new_title: title_opt,
                        now_iso: &now,
                    };
                    let outcome =
                        crate::storage::save_clone::clone_save(&req).map_err(|e| e.to_string())?;

                    // Sổ tay cá nhân là sidecar: sao chép nó là *phụ* — bản lưu chính đã
                    // xong, nên lỗi ở đây chỉ báo cho người chơi chứ không xoá bản sao.
                    let notes_warning = if user_notes_src.exists() {
                        crate::storage::user_notes_store::clone_user_notes_with_new_save_id(
                            &user_notes_src,
                            &user_notes_dst,
                            &notes_new_id,
                        )
                        .err()
                        .map(|e| {
                            UserFacingError::storage(format!(
                                "Đã nhân bản bản lưu nhưng chưa chép được sổ tay cá nhân: {e}"
                            ))
                        })
                    } else {
                        None
                    };
                    Ok((outcome.created, notes_warning))
                },
            )
            .await
            .map_err(|e| UserFacingError::storage(format!("Tác vụ nhân bản bị gián đoạn: {e}")))?;

            let (created, notes_warning) = res.map_err(UserFacingError::storage)?;
            if let Some(warning) = notes_warning {
                // Không có kênh cảnh báo riêng trong `SaveViewModel`; ghi vào log để
                // chẩn đoán, còn người chơi thấy thông điệp thành công của bản lưu.
                tracing::warn!(%warning.message, "clone_user_notes_failed");
            }
            let save = self.load_save(new_save_id).await?;
            Ok((save, created))
        })
    }

    fn fetch_transcript_page(
        &self,
        save_id: SaveId,
        before_turn_id: Option<i64>,
        limit: usize,
    ) -> BoxFuture<'_, Result<(Vec<TurnView>, bool), UserFacingError>> {
        Box::pin(async move {
            let db_path = self.paths.save_world_db_path(&save_id);
            let res =
                tokio::task::spawn_blocking(move || -> Result<(Vec<TurnView>, bool), String> {
                    let conn = Self::open_upgraded_connection(&db_path)?;
                    // Lấy dư 1 dòng để biết còn trang cũ hơn hay không.
                    let rows = crate::storage::snapshot_reader::read_transcript_page(
                        &conn,
                        before_turn_id,
                        limit + 1,
                    )
                    .map_err(|e| e.to_string())?;
                    let has_more = rows.len() > limit;
                    let take = rows.len().min(limit);
                    let names = entity_names(&conn);
                    let mut turns = Vec::with_capacity(take);
                    for row in rows.into_iter().take(take) {
                        let summary = row.summary.unwrap_or_default();
                        let elapsed_game_ms: u64 = conn
                        .query_row(
                            "SELECT canonical_receipt_json FROM turn_commits WHERE turn_id = ?1;",
                            [row.turn_id],
                            |r| r.get::<_, String>(0),
                        )
                        .ok()
                        .and_then(|json| {
                            serde_json::from_str::<CanonicalReceipt>(&json)
                                .ok()
                                .map(|r| r.elapsed_game_ms)
                        })
                        .unwrap_or(0);
                        let request_id = conn
                            .query_row(
                                "SELECT request_id FROM turn_commits WHERE turn_id = ?1;",
                                [row.turn_id],
                                |r| r.get::<_, String>(0),
                            )
                            .unwrap_or_else(|_| "req_unknown".to_string());
                        turns.push(
                            Self::read_turn_view(
                                &conn,
                                &names,
                                row.turn_id,
                                request_id,
                                row.revision.as_u64() as i64,
                                summary,
                                elapsed_game_ms,
                            )
                            .map_err(|e| e.to_string())?,
                        );
                    }
                    Ok((turns, has_more))
                })
                .await
                .map_err(|e| {
                    UserFacingError::storage(format!("Tác vụ nạp trang bị gián đoạn: {e}"))
                })?;

            res.map_err(UserFacingError::storage)
        })
    }

    fn search_transcript(
        &self,
        save_id: SaveId,
        query: String,
        offset: u32,
        page_size: u32,
    ) -> BoxFuture<'_, Result<TranscriptSearchView, UserFacingError>> {
        Box::pin(async move {
            let db_path = self.paths.save_world_db_path(&save_id);
            let res =
                tokio::task::spawn_blocking(move || -> Result<TranscriptSearchView, String> {
                    let conn = Self::open_upgraded_connection(&db_path)?;
                    let page = crate::storage::search_transcript(&conn, &query, offset, page_size)
                        .map_err(|e| e.to_string())?;
                    Ok(TranscriptSearchView::from(page))
                })
                .await
                .map_err(|e| {
                    UserFacingError::storage(format!("Tác vụ tìm kiếm bị gián đoạn: {e}"))
                })?;

            res.map_err(UserFacingError::storage)
        })
    }

    fn export_archive(
        &self,
        save_id: SaveId,
        dest_zip: std::path::PathBuf,
        include_user_notes: bool,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::ArchiveExportResultView, UserFacingError>>
    {
        Box::pin(async move {
            let save_dir = self.paths.save_dir(&save_id);
            let notes_path = self.paths.save_user_notes_path(&save_id);
            let save_for_task = save_id.clone();
            let zip_for_task = dest_zip.clone();
            let has_notes = include_user_notes && notes_path.is_file();

            let res = tokio::task::spawn_blocking(move || {
                let options = crate::storage::archive::ArchiveExportOptions {
                    include_raw_ai_trace: false,
                    include_user_notes: has_notes,
                    app_version: env!("CARGO_PKG_VERSION").to_string(),
                };
                crate::storage::archive::export_archive(&save_dir, &zip_for_task, &options)
                    .map(|manifest| (manifest, has_notes))
            })
            .await
            .map_err(|e| {
                UserFacingError::storage(format!("Tác vụ xuất gói ZIP bị gián đoạn: {e}"))
            })?;

            let (manifest, includes_user_notes) =
                res.map_err(|e| UserFacingError::storage(e.to_string()))?;
            let total_bytes = manifest.entries.iter().map(|entry| entry.size).sum();
            Ok(crate::engine::view_models::ArchiveExportResultView {
                save_id: save_for_task,
                zip_path: dest_zip,
                schema_version: manifest.schema_version,
                revision: Revision::try_from(manifest.revision).unwrap_or(Revision::INITIAL),
                turn_counter: u64::try_from(manifest.turn_counter).unwrap_or(0),
                entry_count: manifest.entries.len(),
                total_bytes,
                includes_user_notes,
            })
        })
    }

    fn import_archive(
        &self,
        source_zip: std::path::PathBuf,
        dest_save_id: SaveId,
    ) -> BoxFuture<'_, Result<crate::engine::view_models::ArchiveImportResultView, UserFacingError>>
    {
        Box::pin(async move {
            let dest_dir = self.paths.save_dir(&dest_save_id);
            let dest_for_task = dest_dir.clone();
            let zip_for_task = source_zip.clone();

            let res = tokio::task::spawn_blocking(move || {
                crate::storage::archive::import_archive(&zip_for_task, &dest_for_task)
            })
            .await
            .map_err(|e| {
                UserFacingError::storage(format!("Tác vụ nhập gói ZIP bị gián đoạn: {e}"))
            })?;

            let manifest = res.map_err(|e| UserFacingError::storage(e.to_string()))?;
            Ok(crate::engine::view_models::ArchiveImportResultView {
                save_id: dest_save_id,
                imported_from: manifest.save_id.clone(),
                source_zip,
                schema_version: manifest.schema_version,
                revision: Revision::try_from(manifest.revision).unwrap_or(Revision::INITIAL),
                turn_counter: u64::try_from(manifest.turn_counter).unwrap_or(0),
                entry_count: manifest.entries.len(),
            })
        })
    }
}

/// Đọc tóm tắt một bản lưu từ `world.sqlite` (T35).
fn read_save_summary(
    db_path: &std::path::Path,
) -> Result<crate::engine::view_models::SaveSummaryView, String> {
    let conn = Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;

    let (save_id_raw, revision_raw, turn_counter_raw, branch_kind, parent_raw, updated_at) = conn
        .query_row(
            "SELECT save_id, revision, turn_counter, branch_kind, parent_save_id, updated_at \
             FROM save_meta LIMIT 1;",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .map_err(|e| e.to_string())?;

    let title: Option<String> = conn
        .query_row(
            "SELECT setting_value FROM world_settings WHERE setting_key = 'world_name';",
            [],
            |r| r.get(0),
        )
        .ok();

    Ok(crate::engine::view_models::SaveSummaryView {
        save_id: SaveId::new(save_id_raw.clone()).map_err(|e| e.to_string())?,
        title: title.unwrap_or(save_id_raw),
        revision: Revision::try_from(revision_raw).map_err(|e| e.to_string())?,
        turn_counter: u64::try_from(turn_counter_raw).unwrap_or(0),
        branch_kind,
        parent_save_id: parent_raw.and_then(|p| SaveId::new(p).ok()),
        updated_at,
    })
}
