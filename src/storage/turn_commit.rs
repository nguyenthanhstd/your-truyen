//! Commit một lượt vào SQLite — **một transaction `BEGIN IMMEDIATE` duy nhất**.
//!
//! Mọi thay đổi của lượt (`CanonicalPatch` đã resolve) được áp lên bảng nguồn, đồng thời
//! chụp lại trạng thái thế giới tại `new_revision` vào các bảng `*_by_revision` để
//! `snapshot_reader` đọc được snapshot bất biến theo revision (`C3`).
//!
//! Nguyên tắc:
//! - `BEGIN IMMEDIATE` lấy khóa ghi ngay từ đầu → kiểm tra revision và ghi không thể
//!   chen ngang bởi tiến trình khác.
//! - `StatDelta` dùng **`applied_delta`** đã clamp ở resolver; commit không clamp lại và
//!   không đoán tên cột.
//! - `GrantItem` / `ConsumeItem` / `TransferCurrency` thực sự được ghi (trước đây bị bỏ).
//! - Block giữ nguyên visibility/epistemic/known_by thay vì gán cứng.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use thiserror::Error;

use crate::domain::ids::{RequestId, Revision, TurnId};
use crate::domain::outcome::{
    CanonicalPatch, CanonicalReceipt, EffectAtom, NarrativeBlock, ReaderVisibility,
};
use crate::engine::view_models::TurnView;

#[derive(Debug, Error)]
pub enum TurnCommitError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error(
        "Revision conflict: expected base revision {expected}, but database is at revision {actual}"
    )]
    RevisionConflict { expected: u64, actual: u64 },

    #[error("Save metadata missing")]
    SaveMetaMissing,

    #[error("Vật phẩm '{0}' chưa có trong item_definitions")]
    UnknownItemDefinition(String),

    #[error("Số dư '{currency}' của '{owner}' âm sau giao dịch ({balance})")]
    NegativeBalance {
        owner: String,
        currency: String,
        balance: i64,
    },

    #[error("Chỉ số '{0}' không hợp lệ để cập nhật")]
    UnknownStat(String),

    #[error("Nhân vật '{0}' không tồn tại")]
    UnknownCharacter(String),

    #[error("Commit vi phạm {0} khóa ngoại")]
    ForeignKeyViolation(i64),

    #[error("Offer '{0}' không tồn tại")]
    UnknownOffer(String),

    #[error("Tồn kho của offer '{offer_id}' không hợp lệ: {stock}")]
    NegativeStock { offer_id: String, stock: i64 },

    #[error("Lỗi đánh chỉ mục tri thức: {0}")]
    Knowledge(#[from] crate::engine::knowledge::KnowledgeError),
}

/// Dữ liệu đầu vào văn bản của lượt, để lưu `messages`/`input_segments`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnTranscriptInput {
    pub text_original: String,
    /// (ordinal, kind, actor_id, channel, text, origin)
    pub segments: Vec<TranscriptSegment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptSegment {
    pub ordinal: u32,
    pub kind: String,
    pub actor_id: Option<String>,
    /// Người/đối tượng bị nhắm tới (`.plan/05:41`). Lưu JSON để Retry/Branch khôi phục.
    pub target_ids: Vec<String>,
    pub channel: Option<String>,
    pub text: String,
    pub origin: String,
}

/// Kết quả commit: revision mới **và** `turn_id` thật đã cấp trong transaction.
///
/// `turn_id` phải lấy từ đây (không tự đoán ở tầng engine) để `TurnView` trả cho UI
/// luôn khớp bản ghi đã commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitOutcome {
    pub revision: Revision,
    pub turn_id: TurnId,
}

/// Commit lượt. Trả về revision mới và `turn_id` đã cấp.
///
/// `blocks` là các block render cho người chơi (kèm metadata thật); `patch.system_blocks`
/// ghi bổ sung dưới dạng block hệ thống chưa render nếu người gọi không đưa sẵn.
#[allow(clippy::too_many_arguments)]
pub fn commit_turn_transaction(
    conn: &mut Connection,
    request_id: &RequestId,
    fingerprint: &[u8; 32],
    receipt: &CanonicalReceipt,
    patch: &CanonicalPatch,
    view: &TurnView,
    blocks: &[NarrativeBlock],
    transcript: &TurnTranscriptInput,
) -> Result<CommitOutcome, TurnCommitError> {
    commit_turn_transaction_with_timeline(
        conn,
        request_id,
        fingerprint,
        receipt,
        patch,
        view,
        blocks,
        transcript,
        &[],
    )
}

/// Như [`commit_turn_transaction`], nhưng ghi luôn lịch sự kiện của lượt.
///
/// Trước bản này, `turn_runner` dựng `TimelineEvent` cho từng node rồi
/// `resolve_timeline` sắp thứ tự — và **vứt toàn bộ kết quả** (chỉ còn dùng để log số
/// lượng). Bảng `timeline_events` vì thế chưa bao giờ có dòng nào do đường chạy thật
/// sinh ra, nên mọi công cụ soi tiến trình đều rỗng (F14).
///
/// Ghi trong **cùng** transaction với phần còn lại để `turn_rewind` cắt được đồng bộ:
/// `timeline_events` có khóa ngoại theo `revision`, không được sống sót sau khi lượt bị
/// hoàn tác.
#[allow(clippy::too_many_arguments)]
pub fn commit_turn_transaction_with_timeline(
    conn: &mut Connection,
    request_id: &RequestId,
    fingerprint: &[u8; 32],
    receipt: &CanonicalReceipt,
    patch: &CanonicalPatch,
    view: &TurnView,
    blocks: &[NarrativeBlock],
    transcript: &TurnTranscriptInput,
    timeline: &[crate::domain::timeline_scheduler::TimelineEvent],
) -> Result<CommitOutcome, TurnCommitError> {
    // `BEGIN IMMEDIATE`: lấy khóa ghi trước khi đọc revision, tránh race two-writer.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    // 1. Kiểm tra revision nền — trong cùng khóa ghi IMMEDIATE.
    let (current_rev_num, current_turn_counter, save_id): (i64, i64, String) = tx
        .query_row(
            "SELECT revision, turn_counter, save_id FROM save_meta LIMIT 1;",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => TurnCommitError::SaveMetaMissing,
            other => TurnCommitError::Sqlite(other),
        })?;

    if current_rev_num as u64 != receipt.base_revision.as_u64() {
        return Err(TurnCommitError::RevisionConflict {
            expected: receipt.base_revision.as_u64(),
            actual: current_rev_num as u64,
        });
    }

    let new_rev = receipt.new_revision;
    let next_turn_id = current_turn_counter + 1;
    let now_str = chrono_now_iso();

    // 2. Ghi request (idempotency: mỗi (save_id, request_id) chỉ commit một lần).
    //    `request_id` là khóa chính toàn cục nên xung đột chỉ xảy ra khi cùng request;
    //    cập nhật cả `save_id`/`input_fingerprint` để dòng không lệch với lần ghi mới.
    tx.execute(
        "INSERT INTO requests (request_id, save_id, input_fingerprint, request_kind, expected_base_revision, status, committed_revision, created_at)
         VALUES (?1, ?6, ?2, 'gameplay', ?3, 'committed', ?4, ?5)
         ON CONFLICT(request_id) DO UPDATE SET
            save_id = excluded.save_id,
            input_fingerprint = excluded.input_fingerprint,
            status = 'committed',
            committed_revision = excluded.committed_revision;",
        rusqlite::params![
            request_id.as_str(),
            fingerprint.as_slice(),
            receipt.base_revision.as_u64() as i64,
            new_rev.as_u64() as i64,
            now_str,
            save_id,
        ],
    )?;

    // 3. Attempt. Dòng này có thể đã tồn tại do `begin_attempt` mở journal trước khi
    //    gọi AI (trạng thái `running`); commit chỉ nâng nó lên `committed`.
    let attempt_id = format!("att_{}_{}", request_id.as_str(), next_turn_id);
    tx.execute(
        "INSERT INTO turn_attempts (attempt_id, request_id, turn_id, status, created_at)
         VALUES (?1, ?2, ?3, 'committed', ?4)
         ON CONFLICT(attempt_id) DO UPDATE SET
            status = 'committed',
            finished_at = excluded.created_at;",
        rusqlite::params![attempt_id, request_id.as_str(), next_turn_id, now_str],
    )?;

    // 5. Turn commit record.
    let receipt_json = serde_json::to_string(receipt)?;
    let patch_json = serde_json::to_string(patch)?;
    tx.execute(
        "INSERT INTO turn_commits (turn_id, revision_before, revision_after, request_id, committed_at, canonical_receipt_json, canonical_patch_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
        rusqlite::params![
            next_turn_id,
            receipt.base_revision.as_u64() as i64,
            new_rev.as_u64() as i64,
            request_id.as_str(),
            now_str,
            receipt_json,
            patch_json,
        ],
    )?;

    // 6. Message của người chơi (nếu có văn bản).
    if !transcript.text_original.trim().is_empty() {
        tx.execute(
            "INSERT INTO messages (message_id, turn_id, role, content, created_at)
             VALUES (?1, ?2, 'player', ?3, ?4);",
            rusqlite::params![
                format!("msg_{}_player", next_turn_id),
                next_turn_id,
                transcript.text_original,
                now_str
            ],
        )?;
    }

    // 7. Input segments.
    for seg in &transcript.segments {
        tx.execute(
            "INSERT INTO input_segments (segment_id, request_id, ordinal, kind, actor_id, channel, text, origin, targets)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9);",
            rusqlite::params![
                format!("seg_{}_{}", request_id.as_str(), seg.ordinal),
                request_id.as_str(),
                seg.ordinal as i64,
                seg.kind,
                seg.actor_id,
                seg.channel,
                seg.text,
                seg.origin,
                serde_json::to_string(&seg.target_ids).unwrap_or_else(|_| "[]".to_string()),
            ],
        )?;
    }

    // 8. Narrative blocks với metadata thật.
    let mut all_blocks: Vec<NarrativeBlock> = blocks.to_vec();
    for block in &patch.system_blocks {
        if !all_blocks.iter().any(|b| b.id == block.id) {
            all_blocks.push(block.clone());
        }
    }
    for (ordinal, block) in all_blocks.iter().enumerate() {
        let visibility = match block.reader_visibility {
            ReaderVisibility::PlayerScene => "player_scene",
            ReaderVisibility::Omniscient => "omniscient",
            ReaderVisibility::Restricted => "restricted",
        };
        let known_by: Vec<&str> = block
            .known_by_entity_ids
            .iter()
            .map(|e| e.as_str())
            .collect();
        tx.execute(
            "INSERT INTO narrative_blocks (block_id, turn_id, ordinal, kind, text, reader_visibility, epistemic_status, known_by_entities_json, speaker_id, channel)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10);",
            rusqlite::params![
                format!("{}_{}", next_turn_id, ordinal),
                next_turn_id,
                ordinal as i64,
                block_kind_str(block),
                block.text,
                visibility,
                epistemic_str(block),
                serde_json::to_string(&known_by)?,
                block.speaker_id.as_ref().map(|s| s.as_str()),
                block.channel.as_deref(),
            ],
        )?;
    }

    // 9. Events (mỗi effect = một sự kiện canonical có revision alias).
    for (ordinal, effect) in patch.effects.iter().enumerate() {
        let event_id = format!("ev_{}_{}", next_turn_id, ordinal);
        let (event_type, payload) = describe_effect(&effect.atom)?;
        tx.execute(
            "INSERT INTO events (event_id, turn_id, ordinal, event_type, payload_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6);",
            rusqlite::params![
                event_id,
                next_turn_id,
                ordinal as i64,
                event_type,
                payload,
                now_str
            ],
        )?;
        tx.execute(
            "INSERT INTO turn_events_by_revision (revision, event_id, event_type, summary)
             VALUES (?1, ?2, ?3, ?4);",
            rusqlite::params![new_rev.as_u64() as i64, event_id, event_type, payload,],
        )?;
        insert_event_entities(&tx, &event_id, &effect.atom)?;

        // RAG (S3): sự kiện canonical là nguồn truy hồi chính của các lượt sau. Chỉ mục
        // phải nằm **trong** transaction này để `turn_rewind` cắt được đồng bộ với `events`.
        let searchable = event_payload_text(&payload);
        crate::engine::knowledge::index_event(
            &tx,
            &event_id,
            new_rev.as_u64() as i64,
            event_type,
            &searchable,
        )?;
    }

    // 10. Đồng hồ thế giới: cộng elapsed của lượt.
    let prev_time: Option<String> = tx
        .query_row(
            "SELECT setting_value FROM world_settings WHERE setting_key = 'game_time_ms';",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let prev_ms: u64 = prev_time
        .as_deref()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let new_ms = prev_ms.saturating_add(patch.elapsed_game_ms);
    tx.execute(
        "INSERT INTO world_settings (setting_key, setting_value) VALUES ('game_time_ms', ?1)
         ON CONFLICT(setting_key) DO UPDATE SET setting_value = excluded.setting_value;",
        rusqlite::params![new_ms.to_string()],
    )?;

    // 11. Chụp snapshot tại revision mới. Snapshot phải phản ánh trạng thái **sau** lượt:
    //     a. áp phần hiệu lực ghi vào bảng nguồn (vị trí, chỉ số);
    //     b. đăng ký revision và chép bảng theo revision từ revision trước;
    //     c. áp phần hiệu lực theo revision (inventory, tiền, quest, quan hệ, status);
    //     d. đồng bộ bảng nguồn theo revision mới để lượt sau dùng giá trị mới.
    apply_snapshot_sources(&tx, patch)?;
    advance_save_revision(&tx, new_rev)?;
    snapshot_per_revision(&tx, new_rev)?;
    apply_patch(&tx, patch, new_rev)?;
    apply_source_tables(&tx, patch, new_rev)?;

    // 12. Lịch sử revision + mốc thời gian.
    let summary = format!("Lượt {}: {}", next_turn_id, view.player_summary);
    tx.execute(
        "INSERT INTO save_revisions (revision, committed_at, request_id, turn_id, summary)
         VALUES (?1, ?2, ?3, ?4, ?5);",
        rusqlite::params![
            new_rev.as_u64() as i64,
            now_str,
            request_id.as_str(),
            next_turn_id,
            summary,
        ],
    )?;
    tx.execute(
        "UPDATE save_meta SET updated_at = ?1;",
        rusqlite::params![now_str],
    )?;

    // 13. Lịch sự kiện của lượt (`timeline_events`). Ghi **sau** khi đã có revision mới và
    // **trước** commit, để `turn_rewind` xoá được cùng nhịp với `events`/`narrative_blocks`.
    for event in timeline {
        tx.execute(
            "INSERT OR REPLACE INTO timeline_events
                (revision, event_uid, game_time_ms, phase, actor_id, kind, payload_json, causality_id, policy_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9);",
            rusqlite::params![
                new_rev.as_u64() as i64,
                event.event_uid,
                event.game_time_ms,
                event.phase.phase_order(),
                event.actor_id,
                event.kind,
                serde_json::to_string(&event.payload)?,
                event.causality_id,
                event.policy_version,
            ],
        )?;
    }

    tx.commit()?;

    // 14. Kiểm tra toàn vẹn khóa ngoại sau commit (bắt lỗi tham chiếu treo do patch lạ).
    let violations: i64 =
        conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check;", [], |r| {
            r.get(0)
        })?;
    if violations > 0 {
        return Err(TurnCommitError::ForeignKeyViolation(violations));
    }

    Ok(CommitOutcome {
        revision: new_rev,
        turn_id: TurnId::new(next_turn_id as u64),
    })
}

/// Chụp toàn bộ trạng thái thế giới (location, edge, character, stats, documents,
/// inventory, currency, cultivation, status effects) tại `revision`.
///
/// `pub(crate)` vì [`crate::storage::management_commit`] cũng nâng revision ngoài lượt
/// chơi và **phải** chụp đủ các bảng theo revision; thiếu bước này thì
/// `snapshot_reader` lọc `WHERE revision = ?1` và trả rỗng trong im lặng — panel Trạng
/// thái, túi đồ, quan hệ, kỹ năng trắng trơn (F23).
pub(crate) fn snapshot_per_revision(
    tx: &rusqlite::Transaction<'_>,
    revision: Revision,
) -> rusqlite::Result<()> {
    let rev = revision.as_u64() as i64;
    tx.execute(
        "INSERT INTO world_locations_by_revision (revision, location_id, name, description, danger_level)
         SELECT ?1, location_id, name, description, danger_level FROM locations;",
        [rev],
    )?;
    tx.execute(
        "INSERT INTO world_edges_by_revision (revision, from_location_id, to_location_id, travel_time_ms, is_bidirectional, description)
         SELECT ?1, from_location_id, to_location_id, travel_time_ms, is_bidirectional, description FROM location_edges;",
        [rev],
    )?;
    tx.execute(
        "INSERT INTO characters_by_revision (revision, character_id, role, location_id, actual_life_state, known_life_status, age_at_creation, is_heaven_enemy)
         SELECT ?1, character_id, role, location_id, actual_life_state, known_life_status,
                (SELECT CAST(setting_value AS INTEGER) FROM world_settings WHERE setting_key = 'character.' || character_id || '.age'),
                is_heaven_enemy
         FROM characters;",
        [rev],
    )?;
    tx.execute(
        "INSERT INTO character_stats_by_revision (revision, character_id, hp, max_hp, qi, max_qi, stamina, max_stamina, attack, defense, accuracy, evasion, cultivation_progress, strength, agility, vitality, energy, unspent_points)
         SELECT ?1, character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
                attack, defense, accuracy, evasion, cultivation_progress,
                strength, agility, vitality, energy, unspent_points
         FROM character_stats;",
        [rev],
    )?;
    tx.execute(
        "INSERT INTO documents_by_revision (revision, path, content)
         SELECT ?1, path, content FROM documents;",
        [rev],
    )?;
    // Inventory / currency / cultivation / status: copy trọn từ revision trước (hoặc
    // từ trạng thái đang sống nếu chưa có). Writer cập nhật live trước khi gọi.
    copy_rows_from_previous(
        tx,
        rev,
        "inventory_stacks",
        "revision, owner_id, item_def_id, quantity",
    )?;
    copy_rows_from_previous(
        tx,
        rev,
        "currency_accounts",
        "revision, owner_id, currency, balance",
    )?;
    copy_rows_from_previous(
        tx,
        rev,
        "cultivation_state",
        "revision, character_id, realm_id, realm_name, stage, progress, breakthrough_threshold, is_sealed",
    )?;
    // `cultivation_state.progress` là **bản sao** của `character_stats.cultivation_progress`
    // (cột có thẩm quyền — `read_characters` đọc nó để vẽ thanh tu vi). Bước chép ở trên
    // chỉ mang giá trị cũ sang, mà `CultivationAdvance` chỉ phát ra **khi đột phá**, nên
    // trước NHAT-KY 134 cột này đứng yên ở giá trị khởi tạo qua mọi lượt luyện không đột
    // phá. Đồng bộ lại mỗi revision để hai bảng không bao giờ nói khác nhau.
    tx.execute(
        "UPDATE cultivation_state
            SET progress = COALESCE(
                    (SELECT s.cultivation_progress FROM character_stats s
                      WHERE s.character_id = cultivation_state.character_id),
                    progress)
          WHERE revision = ?1;",
        [rev],
    )?;
    copy_rows_from_previous(tx, rev, "quests", "revision, quest_id, state, step")?;
    copy_rows_from_previous(
        tx,
        rev,
        "relationships",
        "revision, owner_id, target_id, affinity, trust, category",
    )?;
    copy_rows_from_previous(
        tx,
        rev,
        "status_effects",
        "revision, character_id, effect_id, effect_def_id, tags_json, starts_at_game_time_ms, expires_at_game_time_ms, source_event_id",
    )?;
    // Tồn kho cửa hàng cũng là trạng thái theo revision (T21).
    copy_rows_from_previous(
        tx,
        rev,
        "shop_stock_by_revision",
        "revision, offer_id, stock",
    )?;
    // Năng lực / kỹ năng theo revision: thiếu ba bảng này thì kỹ năng học được ở lượt
    // trước biến mất khỏi panel Trạng thái ngay lượt sau.
    copy_rows_from_previous(
        tx,
        rev,
        "character_abilities",
        "revision, character_id, ability_def_id, state, learned_at_game_time_ms, cooldown_until_game_time_ms",
    )?;
    copy_rows_from_previous(
        tx,
        rev,
        "ability_slots",
        "revision, character_id, slot_index, ability_def_id, is_unlocked",
    )?;
    copy_rows_from_previous(
        tx,
        rev,
        "capability_facts",
        "revision, character_id, capability_key, level, confidence, source_event_id, policy_version",
    )?;
    Ok(())
}

/// Sao chép các dòng trạng thái từ revision liền trước sang `rev`. Lần commit đầu tiên
/// (chưa có revision nào trước đó) đọc từ revision nhỏ nhất đang có trong bảng.
///
/// `pub(crate)` vì [`crate::storage::management_commit`] cũng phải chụp snapshot theo
/// revision (cùng một quy tắc chép dòng), không được viết bản sao thứ hai.
pub(crate) fn copy_rows_from_previous(
    tx: &rusqlite::Transaction<'_>,
    rev: i64,
    table: &str,
    columns: &str,
) -> rusqlite::Result<()> {
    let (prev_rev,): (Option<i64>,) = tx.query_row(
        "SELECT MAX(revision) FROM world_state_revisions WHERE revision < ?1;",
        [rev],
        |r| Ok((r.get(0)?,)),
    )?;

    // Không thoát sớm khi revision này đã có dòng: vẫn chép thêm dòng do writer vừa áp
    // (vd GrantItem cho vật phẩm mới); `INSERT OR IGNORE` giữ nguyên dòng đã ghi.
    // `table`/`columns` là hằng chuỗi do mã nguồn cung cấp (không phải dữ liệu người dùng).
    let first_col = columns.split(',').next().unwrap_or("revision").trim();
    let rest: String = columns[first_col.len()..].to_string();
    // Luôn lọc theo một revision cụ thể: nếu không có revision trước, dùng revision nhỏ
    // nhất đang có trong bảng thay vì chép toàn bảng (tránh nhân bản dữ liệu cũ).
    tx.execute(
        &format!(
            "INSERT OR IGNORE INTO {table} ({columns})
             SELECT ?1{rest} FROM {table}
             WHERE revision = COALESCE(?2, (SELECT MIN(revision) FROM {table}));"
        ),
        rusqlite::params![rev, prev_rev],
    )?;
    Ok(())
}

fn apply_patch(
    tx: &rusqlite::Transaction<'_>,
    patch: &CanonicalPatch,
    rev: Revision,
) -> Result<(), TurnCommitError> {
    // Mọi hiệu lực chỉ được ghi tại revision đích của lượt; các revision cũ là bất biến.
    let rev = rev.as_u64() as i64;
    for effect in &patch.effects {
        match &effect.atom {
            // Phần bảng nguồn (vị trí, chỉ số, NPC, trạng thái sinh mệnh, hồi phục) đã áp
            // ở `apply_snapshot_sources` **trước** bước chụp snapshot; ở đây không lặp lại.
            EffectAtom::MoveCharacter { .. }
            | EffectAtom::StatDelta(_)
            | EffectAtom::ActorCreate { .. }
            | EffectAtom::LifeStateChange { .. }
            | EffectAtom::VitalRecovery { .. } => {}
            EffectAtom::GrantItem {
                owner,
                item_def,
                qty,
            } => {
                adjust_inventory(tx, owner.as_str(), item_def.as_str(), *qty as i64)?;
            }
            EffectAtom::ConsumeItem {
                owner,
                item_def,
                qty,
            } => {
                adjust_inventory(tx, owner.as_str(), item_def.as_str(), -(*qty as i64))?;
            }
            EffectAtom::TransferCurrency {
                from,
                to,
                currency,
                amount,
            } => {
                adjust_currency(tx, from.as_str(), currency, -amount)?;
                adjust_currency(tx, to.as_str(), currency, *amount)?;
            }
            EffectAtom::RelationshipChange {
                owner,
                target,
                affinity_applied,
                trust_applied,
                category,
            } => {
                apply_relationship(
                    tx,
                    rev,
                    owner.as_str(),
                    target.as_str(),
                    *affinity_applied,
                    *trust_applied,
                    category.as_str(),
                )?;
            }
            EffectAtom::QuestProgress {
                quest_id,
                state,
                step,
            } => {
                tx.execute(
                    "INSERT INTO quests (revision, quest_id, state, step) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(revision, quest_id) DO UPDATE SET state = ?3, step = ?4;",
                    rusqlite::params![rev, quest_id, state.as_str(), *step as i64],
                )?;
            }
            EffectAtom::ApplyEffect {
                target,
                effect_def_id,
                tags,
                expires_at_ms,
            } => {
                let effect_id = status_effect_id(&effect.cause, effect_def_id);
                apply_status_effect(
                    tx,
                    rev,
                    &effect_id,
                    target.as_str(),
                    effect_def_id,
                    tags,
                    *expires_at_ms,
                )?;
            }
            EffectAtom::ShopStockDelta { offer_id, delta } => {
                apply_shop_stock_delta(tx, rev, offer_id, *delta)?;
            }
            EffectAtom::CultivationAdvance {
                character,
                realm_id,
                realm_name,
                stage,
                progress_after,
            } => {
                apply_cultivation_advance(
                    tx,
                    rev,
                    character.as_str(),
                    realm_id,
                    realm_name,
                    *stage,
                    *progress_after,
                )?;
            }
        }
    }
    Ok(())
}

/// Trừ/cộng tồn kho cửa hàng tại revision đích. Tồn kho là hữu hạn (plan 05) nên
/// không cho âm: nếu âm thì báo lỗi thay vì ghi số vô lý.
fn apply_shop_stock_delta(
    tx: &rusqlite::Transaction<'_>,
    rev: i64,
    offer_id: &str,
    delta: i64,
) -> Result<(), TurnCommitError> {
    let current: Option<i64> = tx
        .query_row(
            "SELECT stock FROM shop_stock_by_revision WHERE revision = ?1 AND offer_id = ?2;",
            rusqlite::params![rev, offer_id],
            |r| r.get(0),
        )
        .optional()?;
    let base = match current {
        Some(v) => v,
        None => tx
            .query_row(
                "SELECT stock FROM shop_offers WHERE offer_id = ?1;",
                rusqlite::params![offer_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .ok_or_else(|| TurnCommitError::UnknownOffer(offer_id.to_string()))?,
    };
    let next = base
        .checked_add(delta)
        .ok_or(TurnCommitError::NegativeStock {
            offer_id: offer_id.to_string(),
            stock: base,
        })?;
    if next < 0 {
        return Err(TurnCommitError::NegativeStock {
            offer_id: offer_id.to_string(),
            stock: next,
        });
    }
    tx.execute(
        "INSERT INTO shop_stock_by_revision (revision, offer_id, stock) VALUES (?1, ?2, ?3)
         ON CONFLICT(revision, offer_id) DO UPDATE SET stock = ?3;",
        rusqlite::params![rev, offer_id, next],
    )?;
    Ok(())
}

/// Ghi một hiệu ứng trạng thái tại revision đích.
///
/// `status_effects` được `copy_rows_from_previous` chép sang revision mới **trước**
/// `apply_patch`, nên phải dùng `INSERT OR REPLACE` để hiệu ứng mới/ghi đè thắng bản sao.
/// `starts_at_game_time_ms` lấy đồng hồ thế giới của revision đích (đã cộng elapsed ở
/// bước 10) — model không có thẩm quyền đặt mốc bắt đầu.
fn apply_status_effect(
    tx: &rusqlite::Transaction<'_>,
    rev: i64,
    effect_id: &str,
    character_id: &str,
    effect_def_id: &str,
    tags: &std::collections::BTreeSet<crate::domain::character::StatusConditionTag>,
    expires_at_ms: u64,
) -> Result<(), TurnCommitError> {
    let starts_at: i64 = tx
        .query_row(
            "SELECT COALESCE(game_time_ms, 0) FROM world_state_revisions WHERE revision = ?1;",
            rusqlite::params![rev],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0);
    let tags_json = serde_json::to_string(
        &tags
            .iter()
            .map(|tag| tag.as_wire())
            .collect::<Vec<String>>(),
    )
    .unwrap_or_else(|_| "[]".to_string());
    // Hiệu ứng đã hết hạn ngay khi vừa áp (expires_at <= now) là vô nghĩa: ghi `NULL`
    // để nó tồn tại vĩnh viễn còn hơn ghi một dòng chết mà UI coi như không có.
    let expires = i64::try_from(expires_at_ms).unwrap_or(i64::MAX);
    let expires_at = if expires > starts_at {
        Some(expires)
    } else {
        None
    };
    tx.execute(
        "INSERT OR REPLACE INTO status_effects
            (revision, character_id, effect_id, effect_def_id, tags_json,
             starts_at_game_time_ms, expires_at_game_time_ms, source_event_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL);",
        rusqlite::params![
            rev,
            character_id,
            effect_id,
            effect_def_id,
            tags_json,
            starts_at,
            expires_at
        ],
    )?;
    Ok(())
}

/// `effect_id` do **Rust** cấp: định danh node + mã hiệu ứng, đủ ổn định để hai node
/// khác nhau không ghi đè lên nhau trong cùng một lượt.
fn status_effect_id(cause: &crate::domain::outcome::EffectCause, effect_def_id: &str) -> String {
    let prefix = match cause {
        crate::domain::outcome::EffectCause::PlanNode(node) => node.as_str().to_string(),
        crate::domain::outcome::EffectCause::ScheduledEvent(id) => format!("event_{id}"),
        crate::domain::outcome::EffectCause::RuleTrigger(name) => format!("rule_{name}"),
    };
    format!("{prefix}__{effect_def_id}")
}

/// Ghi nhận đột phá cảnh giới: cập nhật `cultivation_state` tại revision đích.
///
/// `breakthrough_threshold` phải được tính lại theo **tầng mới**, không chép lại ngưỡng
/// của tầng cũ. Trước NHAT-KY 134 hàm này đọc ngưỡng từ dòng vừa sao chép rồi ghi trả
/// nguyên xi, nên sau khi lên tầng 2 bảng vẫn ghi ngưỡng 100 của tầng 1 (đúng phải là
/// 250) và cột này lệch vĩnh viễn. Bảng `CultivationRules::default()` là nguồn sự thật
/// duy nhất về ngưỡng (cùng nguồn mà `view_models`/`plan_node_executor` dùng để hiển thị
/// thanh tiến độ), nên writer suy ra từ đó chứ không tự đặt hằng số.
fn apply_cultivation_advance(
    tx: &rusqlite::Transaction<'_>,
    rev: i64,
    character_id: &str,
    realm_id: &str,
    realm_name: &str,
    stage: u32,
    progress_after: u64,
) -> Result<(), TurnCommitError> {
    // Ngưỡng để đột phá **khỏi cấp hiện tại**, suy ra từ cùng nguồn mà panel trạng thái
    // dùng để vẽ thanh tiến độ (`level_curve::need`). Bậc thang không có trần nên luôn có
    // giá trị, không còn nhánh "tầng cuối".
    let threshold = crate::domain::level_curve::need(stage) as i64;
    tx.execute(
        "INSERT INTO cultivation_state
            (revision, character_id, realm_id, realm_name, stage, progress, breakthrough_threshold, is_sealed)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)
         ON CONFLICT(revision, character_id) DO UPDATE SET
            realm_id = ?3, realm_name = ?4, stage = ?5, progress = ?6,
            breakthrough_threshold = ?7;",
        rusqlite::params![
            rev,
            character_id,
            realm_id,
            realm_name,
            i64::from(stage),
            progress_after as i64,
            threshold
        ],
    )?;
    Ok(())
}

fn stat_columns(stat: &str) -> Option<(&'static str, Option<&'static str>)> {
    Some(match stat {
        "hp" => ("hp", Some("max_hp")),
        "qi" => ("qi", Some("max_qi")),
        "stamina" => ("stamina", Some("max_stamina")),
        "max_hp" => ("max_hp", None),
        "max_qi" => ("max_qi", None),
        "max_stamina" => ("max_stamina", None),
        "attack" => ("attack", None),
        "defense" => ("defense", None),
        "accuracy" => ("accuracy", None),
        "evasion" => ("evasion", None),
        "cultivation_progress" => ("cultivation_progress", None),
        "strength" => ("strength", None),
        "agility" => ("agility", None),
        "vitality" => ("vitality", None),
        "energy" => ("energy", None),
        "unspent_points" => ("unspent_points", None),
        _ => return None,
    })
}

/// Phần hiệu lực ghi vào **bảng nguồn** (đọc bởi `snapshot_per_revision`): vị trí nhân vật
/// và chỉ số. Các phần còn lại áp sau khi chép trạng thái theo revision.
///
/// Bảng nguồn (`characters`, `character_stats`, `entities`) không có cột `revision`, nên
/// hàm này không cần revision đích.
fn apply_snapshot_sources(
    tx: &rusqlite::Transaction<'_>,
    patch: &CanonicalPatch,
) -> Result<(), TurnCommitError> {
    for effect in &patch.effects {
        match &effect.atom {
            EffectAtom::MoveCharacter {
                actor, to_location, ..
            } => {
                let n = tx.execute(
                    "UPDATE characters SET location_id = ?1 WHERE character_id = ?2;",
                    rusqlite::params![to_location.as_str(), actor.as_str()],
                )?;
                if n != 1 {
                    return Err(TurnCommitError::UnknownCharacter(actor.to_string()));
                }
            }
            EffectAtom::StatDelta(delta) => {
                let (col, max_col) = stat_columns(delta.stat.as_str())
                    .ok_or_else(|| TurnCommitError::UnknownStat(delta.stat.clone()))?;
                // `applied_delta` đã được clamp tại resolver; vẫn kẹp vào [0, max] phòng
                // trường hợp dữ liệu DB lệch (không bao giờ tăng ngoài giới hạn).
                // `character_stats` là bảng **nguồn** (khóa chính `character_id`, không có
                // cột `revision`) — lọc theo revision ở đây sẽ khớp 0 dòng và làm mất
                // toàn bộ thay đổi chỉ số.
                let query = if let Some(max_col) = max_col {
                    format!(
                        "UPDATE character_stats SET {col} = MAX(0, MIN({max_col}, {col} + ?1)) WHERE character_id = ?2;"
                    )
                } else {
                    format!(
                        "UPDATE character_stats SET {col} = MAX(0, {col} + ?1) WHERE character_id = ?2;"
                    )
                };
                let n = tx.execute(
                    &query,
                    rusqlite::params![delta.applied_delta, delta.target.as_str()],
                )?;
                if n != 1 {
                    return Err(TurnCommitError::UnknownCharacter(delta.target.to_string()));
                }
            }
            // NPC mới: ghi thực thể/nhân vật trước khi chụp snapshot để snapshot thấy nó.
            EffectAtom::ActorCreate { actor } => create_npc_source(tx, actor)?,
            // Hai atom dưới đây là chuyện của Rust (NHAT-KY 169): máu về 0 thì gục, hồi
            // theo thời gian truyện. Ghi thẳng vào bảng nguồn để `snapshot_per_revision`
            // chụp lại đúng trạng thái trong cùng revision.
            EffectAtom::LifeStateChange { character, state } => {
                let n = tx.execute(
                    "UPDATE characters SET actual_life_state = ?1 WHERE character_id = ?2;",
                    rusqlite::params![life_state_text(*state), character.as_str()],
                )?;
                if n != 1 {
                    return Err(TurnCommitError::UnknownCharacter(character.to_string()));
                }
            }
            EffectAtom::VitalRecovery {
                character,
                hp,
                qi,
                stamina,
            } => {
                // `MAX(0, MIN(max_*, * + ?))` ở đúng một câu SQL để không bao giờ vượt trần,
                // kể cả khi bảng nguồn đã lệch vì một nguồn khác.
                let n = tx.execute(
                    "UPDATE character_stats SET
                         hp      = MAX(0, MIN(max_hp,      hp      + ?2)),
                         qi      = MAX(0, MIN(max_qi,      qi      + ?3)),
                         stamina = MAX(0, MIN(max_stamina, stamina + ?4))
                     WHERE character_id = ?1;",
                    rusqlite::params![character.as_str(), *hp as i64, *qi as i64, *stamina as i64],
                )?;
                if n != 1 {
                    return Err(TurnCommitError::UnknownCharacter(character.to_string()));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Nhãn TEXT của trạng thái sinh mệnh trong bảng nguồn `characters`
/// (`snapshot_reader::parse_life_state` đọc đúng ba giá trị này).
fn life_state_text(state: crate::domain::character::ActualLifeState) -> &'static str {
    match state {
        crate::domain::character::ActualLifeState::Alive => "alive",
        crate::domain::character::ActualLifeState::Unconscious => "unconscious",
        crate::domain::character::ActualLifeState::Dead => "dead",
    }
}

/// Ghi NPC mới vào **bảng nguồn** (`entities`, `characters`, `character_stats`) để snapshot
/// tiếp theo nhìn thấy nó. ID đã do domain cấp (`npc::assign_npc_id`).
fn create_npc_source(
    tx: &rusqlite::Transaction<'_>,
    actor: &crate::domain::npc::NpcBlueprint,
) -> Result<(), TurnCommitError> {
    tx.execute(
        "INSERT INTO entities (entity_id, kind, name, description, is_active)
         VALUES (?1, 'npc', ?2, ?3, 1)
         ON CONFLICT(entity_id) DO UPDATE SET is_active = 1;",
        rusqlite::params![actor.npc_id.as_str(), actor.name, actor.description],
    )?;
    tx.execute(
        "INSERT INTO characters (character_id, role, location_id, actual_life_state, known_life_status)
         VALUES (?1, 'npc', ?2, 'alive', 'alive')
         ON CONFLICT(character_id) DO UPDATE SET location_id = excluded.location_id;",
        rusqlite::params![actor.npc_id.as_str(), actor.location_id.as_str()],
    )?;
    // Sinh bằng hư sống mặc định; snapshot theo revision đọc từ bảng này.
    tx.execute(
        "INSERT INTO character_stats
             (character_id, hp, max_hp, qi, max_qi, stamina, max_stamina,
              physical_atk, spiritual_atk, physical_def, spiritual_def, speed)
         VALUES (?1, 20, 20, 0, 0, 20, 20, 2, 0, 1, 1, 10)
         ON CONFLICT(character_id) DO NOTHING;",
        rusqlite::params![actor.npc_id.as_str()],
    )?;
    Ok(())
}

/// Đồng bộ **bảng nguồn** (inventory_stacks, currency_accounts) theo revision mới nhất sau
/// khi đã áp patch lên bảng theo revision. Nhờ vậy lượt sau đọc giá trị mới (vd. dùng vật
/// phẩm vừa nhận), còn mọi revision cũ giữ nguyên bản ghi bất biến.
fn apply_source_tables(
    tx: &rusqlite::Transaction<'_>,
    patch: &CanonicalPatch,
    rev: Revision,
) -> Result<(), TurnCommitError> {
    let rev = rev.as_u64() as i64;
    for effect in &patch.effects {
        match &effect.atom {
            EffectAtom::GrantItem {
                owner,
                item_def,
                qty,
            } => {
                // Sau `apply_patch`, dòng tại `rev` đã là trạng thái cuối của lượt: chỉ cần
                // bảo đảm nó tồn tại (dòng có sẵn được bước chép dựng lên).
                if source_inventory(tx, rev, owner.as_str(), item_def.as_str())?.is_none() {
                    write_source_inventory(
                        tx,
                        rev,
                        owner.as_str(),
                        item_def.as_str(),
                        *qty as i64,
                    )?;
                }
            }
            EffectAtom::ConsumeItem {
                owner,
                item_def,
                qty: _,
            } => {
                // Hết hàng thì gỡ dòng (tránh dòng số lượng 0 còn sót ở bảng nguồn).
                if source_inventory(tx, rev, owner.as_str(), item_def.as_str())? == Some(0) {
                    tx.execute(
                        "DELETE FROM inventory_stacks
                         WHERE revision = ?1 AND owner_id = ?2 AND item_def_id = ?3;",
                        rusqlite::params![rev, owner.as_str(), item_def.as_str()],
                    )?;
                }
            }
            EffectAtom::TransferCurrency {
                to,
                currency,
                amount,
                ..
            } => match source_balance(tx, rev, to.as_str(), currency)? {
                Some(_) => {}
                None => {
                    write_source_balance(tx, rev, to.as_str(), currency, (*amount).max(0))?;
                }
            },
            _ => {}
        }
    }
    Ok(())
}

fn source_inventory(
    tx: &rusqlite::Transaction<'_>,
    rev: i64,
    owner: &str,
    item_def: &str,
) -> Result<Option<i64>, TurnCommitError> {
    // Bảng theo revision: ưu tiên dòng tại revision hiện tại, sau đó dòng mới nhất.
    tx.prepare_cached(
        "SELECT quantity FROM inventory_stacks
         WHERE owner_id = ?1 AND item_def_id = ?2 AND revision = ?3;",
    )?
    .query_one(rusqlite::params![owner, item_def, rev], |r| {
        r.get::<_, i64>(0)
    })
    .optional()
    .map_err(TurnCommitError::from)
}

fn source_balance(
    tx: &rusqlite::Transaction<'_>,
    rev: i64,
    owner: &str,
    currency: &str,
) -> Result<Option<i64>, TurnCommitError> {
    tx.prepare_cached(
        "SELECT balance FROM currency_accounts
         WHERE owner_id = ?1 AND currency = ?2 AND revision = ?3;",
    )?
    .query_one(rusqlite::params![owner, currency, rev], |r| {
        r.get::<_, i64>(0)
    })
    .optional()
    .map_err(TurnCommitError::from)
}

fn write_source_inventory(
    tx: &rusqlite::Transaction<'_>,
    rev: i64,
    owner: &str,
    item_def: &str,
    quantity: i64,
) -> Result<(), TurnCommitError> {
    tx.execute(
        "INSERT INTO inventory_stacks (revision, owner_id, item_def_id, quantity) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(revision, owner_id, item_def_id) DO UPDATE SET quantity = excluded.quantity;",
        rusqlite::params![rev, owner, item_def, quantity],
    )?;
    Ok(())
}

fn write_source_balance(
    tx: &rusqlite::Transaction<'_>,
    rev: i64,
    owner: &str,
    currency: &str,
    balance: i64,
) -> Result<(), TurnCommitError> {
    tx.execute(
        "INSERT INTO currency_accounts (revision, owner_id, currency, balance) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(revision, owner_id, currency) DO UPDATE SET balance = excluded.balance;",
        rusqlite::params![rev, owner, currency, balance],
    )?;
    Ok(())
}

/// Đăng ký `new_rev` và nâng `save_meta` lên revision mới. Chạy **trước** khi chụp
/// snapshot vì bước chép chỉ nhìn thấy các revision đã đăng ký trong `world_state_revisions`
/// (và `save_revisions.revision` có khóa ngoại tới đó).
fn advance_save_revision(
    tx: &rusqlite::Transaction<'_>,
    new_rev: Revision,
) -> Result<(), TurnCommitError> {
    let (next_turn_id, new_ms_str): (i64, String) = tx.query_row(
        "SELECT (SELECT turn_counter FROM save_meta LIMIT 1) + 1,
                COALESCE((SELECT setting_value FROM world_settings WHERE setting_key = 'game_time_ms'), '0');",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let new_ms: i64 = new_ms_str.parse().unwrap_or(0);
    tx.execute(
        "INSERT INTO world_state_revisions (revision, game_time_ms) VALUES (?1, ?2)
         ON CONFLICT(revision) DO UPDATE SET game_time_ms = excluded.game_time_ms;",
        rusqlite::params![new_rev.as_u64() as i64, new_ms],
    )?;
    tx.execute(
        "UPDATE save_meta SET revision = ?1, turn_counter = ?2 WHERE rowid = (SELECT MIN(rowid) FROM save_meta);",
        rusqlite::params![new_rev.as_u64() as i64, next_turn_id],
    )?;
    Ok(())
}

fn adjust_inventory(
    tx: &rusqlite::Transaction<'_>,
    owner: &str,
    item_def: &str,
    delta: i64,
) -> Result<(), TurnCommitError> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM item_definitions WHERE item_def_id = ?1);",
        [item_def],
        |r| r.get(0),
    )?;
    if !exists {
        return Err(TurnCommitError::UnknownItemDefinition(item_def.to_string()));
    }
    // Tồn kho đang sống = dòng mới nhất trong `inventory_stacks` (bảng theo revision).
    let cur: i64 = tx
        .query_row(
            "SELECT COALESCE((SELECT quantity FROM inventory_stacks
                              WHERE owner_id = ?1 AND item_def_id = ?2
                              ORDER BY revision DESC LIMIT 1), 0);",
            rusqlite::params![owner, item_def],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let next = (cur + delta).max(0);
    let rev: i64 = tx.query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| r.get(0))?;
    if next == 0 {
        tx.execute(
            "DELETE FROM inventory_stacks WHERE revision = ?1 AND owner_id = ?2 AND item_def_id = ?3;",
            rusqlite::params![rev, owner, item_def],
        )?;
    } else {
        tx.execute(
            "INSERT INTO inventory_stacks (revision, owner_id, item_def_id, quantity) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(revision, owner_id, item_def_id) DO UPDATE SET quantity = ?4;",
            rusqlite::params![rev, owner, item_def, next],
        )?;
    }
    Ok(())
}

/// Ghi quan hệ tại revision hiện tại: đọc dòng ở revision trước (hoặc 0), cộng delta đã
/// kẹp rồi upsert. Đây là nơi duy nhất ghi bảng `relationships`.
fn apply_relationship(
    tx: &rusqlite::Transaction<'_>,
    rev: i64,
    owner: &str,
    target: &str,
    affinity_delta: i32,
    trust_delta: i32,
    category: &str,
) -> Result<(), TurnCommitError> {
    tx.execute(
        "INSERT INTO relationships (revision, owner_id, target_id, affinity, trust, category)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(revision, owner_id, target_id) DO UPDATE SET
            affinity = affinity + ?4, trust = trust + ?5, category = ?6;",
        rusqlite::params![rev, owner, target, affinity_delta, trust_delta, category],
    )?;
    Ok(())
}

fn adjust_currency(
    tx: &rusqlite::Transaction<'_>,
    owner: &str,
    currency: &str,
    delta: i64,
) -> Result<(), TurnCommitError> {
    let rev: i64 = tx.query_row("SELECT revision FROM save_meta LIMIT 1;", [], |r| r.get(0))?;
    // Quỹ hệ thống là nguồn tiền vô hạn: trừ tiền khỏi quỹ không bị coi là âm số dư.
    let is_treasury = owner == crate::domain::quest::SYSTEM_TREASURY_ENTITY;
    if is_treasury && delta < 0 {
        return Ok(());
    }
    let cur: Option<i64> = tx
        .query_row(
            "SELECT COALESCE((SELECT balance FROM currency_accounts
                              WHERE owner_id = ?1 AND currency = ?2
                              ORDER BY revision DESC LIMIT 1), 0);",
            rusqlite::params![owner, currency],
            |r| r.get(0),
        )
        .optional()?;
    let balance = cur.unwrap_or(0) + delta;
    if balance < 0 && !is_treasury {
        return Err(TurnCommitError::NegativeBalance {
            owner: owner.to_string(),
            currency: currency.to_string(),
            balance,
        });
    }
    tx.execute(
        "INSERT INTO currency_accounts (revision, owner_id, currency, balance) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(revision, owner_id, currency) DO UPDATE SET balance = ?4;",
        rusqlite::params![rev, owner, currency, balance],
    )?;
    Ok(())
}

fn insert_event_entities(
    tx: &rusqlite::Transaction<'_>,
    event_id: &str,
    atom: &EffectAtom,
) -> Result<(), TurnCommitError> {
    let link = |entity: &str, role: &str| -> Result<(), TurnCommitError> {
        // Chỉ liên kết entity đã tồn tại để không vi phạm khóa ngoại.
        tx.execute(
            "INSERT OR IGNORE INTO event_entities (event_id, entity_id, role)
             SELECT ?1, ?2, ?3 WHERE EXISTS(SELECT 1 FROM entities WHERE entity_id = ?2);",
            rusqlite::params![event_id, entity, role],
        )?;
        Ok(())
    };
    match atom {
        EffectAtom::MoveCharacter {
            actor, to_location, ..
        } => {
            link(actor.as_str(), "actor")?;
            // Location là entity (FK) nhưng không phải nhân vật — ghi role "location".
            link(to_location.as_str(), "location")?;
        }
        EffectAtom::StatDelta(d) => link(d.target.as_str(), "target")?,
        EffectAtom::GrantItem { owner, .. } | EffectAtom::ConsumeItem { owner, .. } => {
            link(owner.as_str(), "owner")?
        }
        EffectAtom::TransferCurrency { from, to, .. } => {
            link(from.as_str(), "from")?;
            link(to.as_str(), "to")?;
        }
        EffectAtom::QuestProgress { .. } => {}
        EffectAtom::RelationshipChange { owner, target, .. } => {
            link(owner.as_str(), "owner")?;
            link(target.as_str(), "target")?;
        }
        EffectAtom::ApplyEffect { target, .. } => link(target.as_str(), "target")?,
        // NPC mới chưa có dòng `entities` tại thời điểm này; bản thân hiệu lực đã là bản ghi.
        EffectAtom::ActorCreate { .. } => {}
        // Offer không phải entity nên không liên kết được; đột phá thì liên kết nhân vật.
        EffectAtom::ShopStockDelta { .. } => {}
        EffectAtom::CultivationAdvance { character, .. } => link(character.as_str(), "target")?,
        EffectAtom::LifeStateChange { character, .. }
        | EffectAtom::VitalRecovery { character, .. } => link(character.as_str(), "target")?,
    }
    Ok(())
}

fn describe_effect(atom: &EffectAtom) -> Result<(&'static str, String), TurnCommitError> {
    Ok(match atom {
        EffectAtom::MoveCharacter { .. } => ("character_moved", serde_json::to_string(atom)?),
        EffectAtom::StatDelta(_) => ("stat_changed", serde_json::to_string(atom)?),
        EffectAtom::GrantItem { .. } => ("item_granted", serde_json::to_string(atom)?),
        EffectAtom::ConsumeItem { .. } => ("item_consumed", serde_json::to_string(atom)?),
        EffectAtom::TransferCurrency { .. } => {
            ("currency_transferred", serde_json::to_string(atom)?)
        }
        EffectAtom::RelationshipChange { .. } => {
            ("relationship_changed", serde_json::to_string(atom)?)
        }
        EffectAtom::QuestProgress { .. } => ("quest_progressed", serde_json::to_string(atom)?),
        EffectAtom::ApplyEffect { .. } => ("effect_applied", serde_json::to_string(atom)?),
        EffectAtom::ActorCreate { .. } => ("actor_created", serde_json::to_string(atom)?),
        EffectAtom::ShopStockDelta { .. } => ("shop_stock_changed", serde_json::to_string(atom)?),
        EffectAtom::CultivationAdvance { .. } => {
            ("cultivation_advanced", serde_json::to_string(atom)?)
        }
        EffectAtom::LifeStateChange { .. } => ("life_state_changed", serde_json::to_string(atom)?),
        EffectAtom::VitalRecovery { .. } => ("vitals_recovered", serde_json::to_string(atom)?),
    })
}

/// Văn bản dùng cho chỉ mục FTS của một event.
///
/// `payload_json` là JSON của `EffectAtom` (khóa kỹ thuật, escape, dấu ngoặc). Nếu đưa
/// nguyên vào chỉ mục thì người chơi gõ "thanh phong tran" sẽ không khớp vì ký tự `"` và
/// tên khóa chen giữa. Việc làm phẳng nằm ở
/// [`crate::engine::knowledge::flatten_payload_text`] để bản backfill cho các bản lưu cũ
/// dùng đúng cùng một quy tắc.
fn event_payload_text(payload: &str) -> String {
    crate::engine::knowledge::flatten_payload_text(payload)
}

fn block_kind_str(block: &NarrativeBlock) -> String {
    serde_json::to_value(block.kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "scene".to_string())
}

fn epistemic_str(block: &NarrativeBlock) -> String {
    serde_json::to_value(block.epistemic_status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "fact".to_string())
}

fn chrono_now_iso() -> String {
    crate::storage::migrations::chrono_now_iso()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::action::{ActionResult, ActionStatus};
    use crate::domain::ids::{EntityId, ItemDefId, LocationId};
    use crate::domain::outcome::{EffectCause, ResolvedEffect, ResolvedStatDelta};
    use crate::storage::migrations::run_migrations;
    use crate::storage::snapshot_reader::read_world_snapshot;
    use crate::storage::snapshot_reader::tests::insert_minimal_world;

    const TREASURY: &str = "entity_system_treasury";

    fn fresh_db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        run_migrations(&mut conn).unwrap();
        conn
    }

    fn player() -> EntityId {
        EntityId::new("player_1").unwrap()
    }

    fn effect(ordinal: u32, atom: EffectAtom) -> ResolvedEffect {
        ResolvedEffect {
            cause: EffectCause::RuleTrigger("test".to_string()),
            ordinal,
            atom,
        }
    }

    fn stat_delta(stat: &str, requested: i64, applied: i64) -> EffectAtom {
        EffectAtom::StatDelta(ResolvedStatDelta {
            target: player(),
            stat: stat.to_string(),
            requested_delta: requested,
            applied_delta: applied,
            clamp_reason: None,
        })
    }

    fn seed_shop_offer(conn: &Connection) {
        conn.execute(
            "INSERT INTO shop_offers
                (offer_id, location_id, seller_id, item_def_id, unit_price, stock, is_buy_offer)
             VALUES ('offer_x', 'loc_a', 'player_1', 'item_hoi_linh_dan', 20, 20, 1);",
            [],
        )
        .unwrap();
    }

    /// Commit một lượt tối thiểu: không block, không transcript, `elapsed_game_ms = 500`.
    fn commit(
        conn: &mut Connection,
        base: u64,
        new: u64,
        effects: Vec<ResolvedEffect>,
    ) -> Result<CommitOutcome, TurnCommitError> {
        let request_id = RequestId::new("req_1").unwrap();
        let receipt = CanonicalReceipt {
            request_id: request_id.clone(),
            base_revision: Revision::new(base),
            new_revision: Revision::new(new),
            elapsed_game_ms: 500,
            action_result: ActionResult {
                status: ActionStatus::Success,
                summary: "test".to_string(),
            },
            effects: effects.clone(),
            locked_plan_hash: None,
            rules_version: "rules_test_v1".to_string(),
        };
        let patch = CanonicalPatch {
            effects,
            elapsed_game_ms: 500,
            system_blocks: Vec::new(),
        };
        let view = TurnView {
            turn_id: TurnId::new(1),
            request_id: request_id.clone(),
            revision: Revision::new(new),
            player_summary: "test".to_string(),
            blocks: Vec::new(),
            elapsed_game_ms: 500,
            clock_label: crate::domain::game_clock::format_clock(500),
            player_input: String::new(),
        };
        commit_turn_transaction(
            conn,
            &request_id,
            &[0u8; 32],
            &receipt,
            &patch,
            &view,
            &[],
            &TurnTranscriptInput::default(),
        )
    }

    #[test]
    fn stat_delta_is_persisted_to_character_stats() {
        let mut conn = fresh_db();
        insert_minimal_world(&conn, 1);

        let outcome = commit(&mut conn, 1, 2, vec![effect(0, stat_delta("hp", -10, -10))]).unwrap();
        assert_eq!(outcome.revision, Revision::new(2));
        assert_eq!(outcome.turn_id, TurnId::new(1));

        // `character_stats` là bảng nguồn, không có cột `revision`: lọc theo revision ở
        // đây từng làm UPDATE khớp 0 dòng và mất sạch thay đổi chỉ số.
        let hp: i64 = conn
            .query_row(
                "SELECT hp FROM character_stats WHERE character_id = 'player_1';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hp, 70, "StatDelta phải thực sự ghi vào character_stats");

        let snap = read_world_snapshot(&conn, Revision::new(2)).unwrap();
        assert_eq!(snap.characters[&snap.player_character_id].stats.hp, 70);
    }

    #[test]
    fn previous_revision_stays_immutable_after_commit() {
        let mut conn = fresh_db();
        insert_minimal_world(&conn, 1);
        commit(&mut conn, 1, 2, vec![effect(0, stat_delta("hp", -10, -10))]).unwrap();

        let at_one = read_world_snapshot(&conn, Revision::new(1)).unwrap();
        assert_eq!(at_one.characters[&at_one.player_character_id].stats.hp, 80);
        let at_two = read_world_snapshot(&conn, Revision::new(2)).unwrap();
        assert_eq!(at_two.characters[&at_two.player_character_id].stats.hp, 70);
    }

    #[test]
    fn shop_stock_delta_decrements_and_rejects_negative() {
        let mut conn = fresh_db();
        insert_minimal_world(&conn, 1);
        seed_shop_offer(&conn);

        commit(
            &mut conn,
            1,
            2,
            vec![effect(
                0,
                EffectAtom::ShopStockDelta {
                    offer_id: "offer_x".to_string(),
                    delta: -3,
                },
            )],
        )
        .unwrap();
        let stock: i64 = conn
            .query_row(
                "SELECT stock FROM shop_stock_by_revision WHERE revision = 2 AND offer_id = 'offer_x';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stock, 17, "tồn kho phải giảm đúng số lượng đã mua");

        let err = commit(
            &mut conn,
            2,
            3,
            vec![effect(
                0,
                EffectAtom::ShopStockDelta {
                    offer_id: "offer_x".to_string(),
                    delta: -999,
                },
            )],
        )
        .unwrap_err();
        assert!(
            matches!(err, TurnCommitError::NegativeStock { .. }),
            "tồn kho âm phải bị từ chối, nhận được {err:?}"
        );
    }

    #[test]
    fn cultivation_advance_upserts_cultivation_state() {
        let mut conn = fresh_db();
        insert_minimal_world(&conn, 1);

        commit(
            &mut conn,
            1,
            2,
            vec![effect(
                0,
                EffectAtom::CultivationAdvance {
                    character: player(),
                    realm_id: "qi_refinement".to_string(),
                    realm_name: "Luyện Khí".to_string(),
                    stage: 2,
                    progress_after: 5,
                },
            )],
        )
        .unwrap();

        let (realm, stage, progress, threshold): (String, i64, i64, i64) = conn
            .query_row(
                "SELECT realm_id, stage, progress, breakthrough_threshold FROM cultivation_state
                 WHERE revision = 2 AND character_id = 'player_1';",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(realm, "qi_refinement");
        assert_eq!(stage, 2);
        assert_eq!(progress, 5);
        assert_eq!(
            threshold,
            crate::domain::level_curve::need(2) as i64,
            "lên cấp 2 phải mang ngưỡng của cấp 2 (need(2) = 440), không chép lại 100 của cấp 1"
        );
    }

    #[test]
    fn cultivation_state_progress_mirrors_character_stats_every_commit() {
        // Một lượt luyện **không** đột phá chỉ phát ra `StatDelta(CultivationProgress)`.
        // `cultivation_state.progress` phải bám theo cột có thẩm quyền thay vì đứng yên
        // ở giá trị của revision trước.
        let mut conn = fresh_db();
        insert_minimal_world(&conn, 1);
        let authoritative_before: i64 = conn
            .query_row(
                "SELECT cultivation_progress FROM character_stats WHERE character_id = 'player_1';",
                [],
                |r| r.get(0),
            )
            .unwrap();

        commit(
            &mut conn,
            1,
            2,
            vec![effect(0, stat_delta("cultivation_progress", 10, 10))],
        )
        .unwrap();

        let (mirror, authoritative): (i64, i64) = conn
            .query_row(
                "SELECT c.progress, s.cultivation_progress
                   FROM cultivation_state c
                   JOIN character_stats s ON s.character_id = c.character_id
                  WHERE c.revision = 2 AND c.character_id = 'player_1';",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(authoritative, authoritative_before + 10);
        assert_eq!(
            mirror, authoritative,
            "bản sao trong cultivation_state phải bằng cột thẩm quyền"
        );
    }

    #[test]
    fn cultivation_advance_keeps_a_threshold_even_at_absurd_levels() {
        // Bậc thang tu luyện **không có trần**: kể cả Luyện Khí tầng 10 000 (kẻ thù thiên
        // đạo) vẫn phải có ngưỡng của cấp kế, để panel không bao giờ hiển thị "đã tối đa"
        // rồi khoá người chơi lại.
        let mut conn = fresh_db();
        insert_minimal_world(&conn, 1);

        commit(
            &mut conn,
            1,
            2,
            vec![effect(
                0,
                EffectAtom::CultivationAdvance {
                    character: player(),
                    realm_id: "qi_refinement".to_string(),
                    realm_name: "Luyện Khí".to_string(),
                    stage: 10_000,
                    progress_after: 7,
                },
            )],
        )
        .unwrap();

        let (stage, progress, threshold): (i64, i64, i64) = conn
            .query_row(
                "SELECT stage, progress, breakthrough_threshold FROM cultivation_state
                 WHERE revision = 2 AND character_id = 'player_1';",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(stage, 10_000);
        assert_eq!(progress, 7);
        assert_eq!(
            threshold,
            crate::domain::level_curve::need(10_000) as i64,
            "không có trần: ngưỡng luôn là yêu cầu của cấp hiện tại"
        );
    }

    #[test]
    fn grant_item_and_currency_are_persisted_at_new_revision() {
        let mut conn = fresh_db();
        insert_minimal_world(&conn, 1);

        commit(
            &mut conn,
            1,
            2,
            vec![
                effect(
                    0,
                    EffectAtom::GrantItem {
                        owner: player(),
                        item_def: ItemDefId::new("item_hoi_linh_dan").unwrap(),
                        qty: 2,
                    },
                ),
                effect(
                    1,
                    EffectAtom::TransferCurrency {
                        from: player(),
                        to: EntityId::new(TREASURY).unwrap(),
                        currency: "linh_thach".to_string(),
                        amount: 10,
                    },
                ),
            ],
        )
        .unwrap();

        let qty: i64 = conn
            .query_row(
                "SELECT quantity FROM inventory_stacks
                 WHERE revision = 2 AND owner_id = 'player_1' AND item_def_id = 'item_hoi_linh_dan';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(qty, 5, "3 sẵn có + 2 nhận thêm");

        let balance: i64 = conn
            .query_row(
                "SELECT balance FROM currency_accounts
                 WHERE revision = 2 AND owner_id = 'player_1' AND currency = 'linh_thach';",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(balance, 65);
    }

    #[test]
    fn commit_rejects_stale_base_revision() {
        let mut conn = fresh_db();
        insert_minimal_world(&conn, 1);

        let err = commit(&mut conn, 5, 6, Vec::new()).unwrap_err();
        assert!(
            matches!(
                err,
                TurnCommitError::RevisionConflict {
                    expected: 5,
                    actual: 1
                }
            ),
            "base revision cũ phải bị từ chối, nhận được {err:?}"
        );
    }

    #[test]
    fn commit_leaves_no_foreign_key_violations() {
        let mut conn = fresh_db();
        insert_minimal_world(&conn, 1);
        seed_shop_offer(&conn);

        commit(
            &mut conn,
            1,
            2,
            vec![
                effect(
                    0,
                    EffectAtom::MoveCharacter {
                        actor: player(),
                        to_location: LocationId::new("loc_a").unwrap(),
                        duration_ms: 0,
                    },
                ),
                effect(1, stat_delta("hp", -5, -5)),
                effect(
                    2,
                    EffectAtom::GrantItem {
                        owner: player(),
                        item_def: ItemDefId::new("item_hoi_linh_dan").unwrap(),
                        qty: 1,
                    },
                ),
                effect(
                    3,
                    EffectAtom::TransferCurrency {
                        from: player(),
                        to: EntityId::new(TREASURY).unwrap(),
                        currency: "linh_thach".to_string(),
                        amount: 10,
                    },
                ),
                effect(
                    4,
                    EffectAtom::ShopStockDelta {
                        offer_id: "offer_x".to_string(),
                        delta: -1,
                    },
                ),
                effect(
                    5,
                    EffectAtom::CultivationAdvance {
                        character: player(),
                        realm_id: "qi_refinement".to_string(),
                        realm_name: "Luyện Khí".to_string(),
                        stage: 2,
                        progress_after: 0,
                    },
                ),
            ],
        )
        .unwrap();

        let violations: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check;", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(violations, 0);
    }

    #[test]
    fn world_clock_and_turn_counter_advance_by_one_turn() {
        let mut conn = fresh_db();
        insert_minimal_world(&conn, 1);

        commit(&mut conn, 1, 2, Vec::new()).unwrap();

        let snap = read_world_snapshot(&conn, Revision::new(2)).unwrap();
        assert_eq!(snap.game_time_ms, 12_500, "12_000 + elapsed 500");
        assert_eq!(snap.turn_counter, 1);
    }

    /// RAG phải khép vòng ngay trong transaction commit: event vừa ghi phải truy hồi
    /// được ở lượt sau. Nếu chỉ mục nằm ngoài transaction (hoặc quên hẳn), người chơi
    /// thấy model "quên" chuyện vừa xảy ra dù dữ liệu đã nằm trong `events`.
    #[test]
    fn committed_event_is_retrievable_by_rag() {
        use crate::engine::knowledge::{
            DEFAULT_RETRIEVAL_BUDGET_CHARS, PerspectiveScope, ReaderVisibility, RetrievalBudget,
            retrieve,
        };

        let mut conn = fresh_db();
        insert_minimal_world(&conn, 1);

        let moved = EffectAtom::MoveCharacter {
            actor: player(),
            to_location: LocationId::new("loc_a").unwrap(),
            duration_ms: 500,
        };
        commit(&mut conn, 1, 2, vec![effect(0, moved)]).unwrap();

        let indexed: i64 = conn
            .query_row("SELECT COUNT(*) FROM events_fts;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(indexed, 1, "commit phải đánh chỉ mục event vừa ghi");

        let scope = PerspectiveScope {
            reader_visibility_allowlist: vec![ReaderVisibility::PlayerVisible],
            allowed_entity_ids: vec!["player_1".to_string()],
            allow_rumors: false,
        };
        let budget = RetrievalBudget::new(DEFAULT_RETRIEVAL_BUDGET_CHARS, 10);
        let hits = retrieve(&conn, "player_1", &scope, &budget).unwrap();
        assert!(
            hits.iter()
                .any(|h| h.title == "character_moved" && h.snippet.contains("player_1")),
            "không truy hồi được event vừa commit: {hits:?}"
        );
    }

    /// Payload `EffectAtom` là JSON nhiều khóa kỹ thuật. Nếu đưa nguyên chuỗi vào FTS
    /// thì từ tiếng Việt bị chen bởi `"`/`{` và tìm kiếm trượt — đây là lý do
    /// `event_payload_text` phải làm phẳng trước khi đánh chỉ mục.
    #[test]
    fn event_payload_text_flattens_json_keys_out_of_the_index() {
        let text = event_payload_text(
            r#"{"MoveCharacter":{"actor":"player_1","to_location":"loc_cho","duration_ms":500}}"#,
        );
        assert!(text.contains("player_1"));
        assert!(text.contains("loc_cho"));
        assert!(text.contains("500"));
        assert!(!text.contains("MoveCharacter"));
        assert!(!text.contains('"'));
    }
}
