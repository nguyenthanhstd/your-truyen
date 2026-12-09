use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use thiserror::Error;

use crate::ai::provider::ChatMessage;
use crate::domain::character::{ActualLifeState, KnownLifeStatus};
use crate::domain::ids::{EntityId, RequestId, Revision};
use crate::domain::outcome::ReaderVisibility;
use crate::domain::world::WorldSnapshot;
use crate::policy::input::ValidatedPlayerInput;
pub use crate::policy::limits::ContextBudgetLimits;
use crate::policy::limits::MAX_CONTEXT_PAYLOAD_BYTES;

// ============================================================================
// Errors
// ============================================================================

#[derive(Debug, Error)]
pub enum ContextBuilderError {
    #[error("Lỗi SQLite khi truy vấn ngữ cảnh: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Ngữ cảnh bắt buộc vượt quá hạn mức tối đa {max_bytes} bytes: {bytes} bytes")]
    MandatoryContextTooLarge { bytes: usize, max_bytes: usize },

    #[error("Vượt quá ngân sách context: {total} tokens (ngân sách khả dụng {budget})")]
    ContextLengthExceeded { total: u32, budget: u32 },

    #[error("Lỗi định dạng ngữ cảnh: {0}")]
    Formatting(String),

    #[error("Summary vượt quá revision hiện tại: through={through}, base={base}")]
    StaleSummary { through: u64, base: u64 },

    #[error("Summary không có nguồn (thiếu source_turn_ids và source_event_ids)")]
    SummaryWithoutSources,

    #[error("Summary sai phiên bản prompt: {found} (cần {expected})")]
    SummaryVersionMismatch { found: String, expected: String },
}

// ============================================================================
// Token Budget Calculator & Estimator
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenBudgetCalculator {
    pub max_context_tokens: u32,
    pub output_reserve_tokens: u32,
}

impl Default for TokenBudgetCalculator {
    fn default() -> Self {
        Self {
            max_context_tokens: 128_000,
            output_reserve_tokens: 4_096,
        }
    }
}

impl TokenBudgetCalculator {
    pub fn new(max_context_tokens: u32, output_reserve_tokens: u32) -> Self {
        Self {
            max_context_tokens,
            output_reserve_tokens,
        }
    }

    /// Ước lượng token tiếng Việt với tỷ lệ an toàn ~1.5 - 2.0 token/từ (mặc định 1.8x từ).
    pub fn estimate_tokens_vietnamese(text: &str) -> u32 {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return 0;
        }
        let word_count = trimmed.split_whitespace().count();
        let from_words = (word_count as f32 * 1.8).ceil() as u32;

        let char_count = trimmed.chars().count();
        let from_chars = (char_count as f32 / 3.5).ceil() as u32;

        std::cmp::max(from_words, from_chars)
    }

    pub fn available_prompt_budget(&self) -> u32 {
        self.max_context_tokens
            .saturating_sub(self.output_reserve_tokens)
    }

    pub fn check_preflight_budget(&self, estimated_prompt_tokens: u32) -> Result<(), &'static str> {
        if estimated_prompt_tokens > self.available_prompt_budget() {
            Err("CONTEXT_LENGTH_EXCEEDED")
        } else {
            Ok(())
        }
    }

    pub fn truncate_history_to_budget<T: Clone>(
        &self,
        history_items: &[T],
        tokens_per_item: u32,
        base_prompt_tokens: u32,
    ) -> Vec<T> {
        let budget = self
            .available_prompt_budget()
            .saturating_sub(base_prompt_tokens);
        let max_items = (budget / tokens_per_item.max(1)) as usize;
        let keep_count = history_items.len().min(max_items);
        history_items[history_items.len() - keep_count..].to_vec()
    }
}

// ============================================================================
// Catalog Item & Aliases
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogItem {
    pub file_id: String,
    pub path: String,
    pub title: String,
    pub summary: String,
    pub revision: u64,
    pub byte_size: usize,
    pub visibility: ReaderVisibility,
}

pub type CatalogEntry = CatalogItem;
pub type ContextCatalogItem = CatalogItem;

// ============================================================================
// Initial Context
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialContext {
    pub system_prompt: String,
    pub messages: Vec<ChatMessage>,
    pub catalog: Vec<CatalogItem>,
    pub effective_input_budget: u32,
    pub estimated_tokens: u32,
    pub total_bytes: usize,
    pub events_truncated: bool,
    pub earliest_turn: Option<u64>,
    /// Summary hành trình dài kèm nguồn; `None` khi chưa đủ dữ liệu để tóm tắt.
    pub history_summary: Option<HistorySummary>,
}

/// Phiên bản prompt dùng để dựng summary. Đổi khi đổi định dạng summary để
/// cache cũ bị loại thay vì lặng lẽ trộn hai định dạng khác nhau.
pub const HISTORY_SUMMARY_PROMPT_VERSION: &str = "history_summary_v1";

/// Số lượt gần nhất được đưa vào summary hành trình dài.
pub const HISTORY_SUMMARY_MAX_TURNS: usize = 20;

/// Số sự kiện gần nhất được đưa vào summary hành trình dài.
pub const HISTORY_SUMMARY_MAX_EVENTS: usize = 20;

/// Tóm tắt hành trình dài **có nguồn** (T35).
///
/// Đây là cache dựng lại được từ dữ liệu bất biến theo revision, không phải
/// authority: `through_revision` chặn summary cũ trộn vào context mới, còn
/// `source_turn_ids`/`source_event_ids` cho phép truy ngược về đúng lượt và
/// sự kiện đã sinh ra nó. Summary thiếu nguồn hoặc vượt quá `base_revision`
/// bị loại bỏ hoàn toàn thay vì đưa lore giả vào prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySummary {
    pub through_revision: Revision,
    pub source_turn_ids: Vec<u64>,
    pub source_event_ids: Vec<String>,
    pub prompt_version: String,
    pub text: String,
}

impl HistorySummary {
    /// Kiểm tra summary có hợp lệ để dùng ở `base_revision` hay không.
    pub fn validate(&self, base_revision: Revision) -> Result<(), ContextBuilderError> {
        if self.through_revision > base_revision {
            return Err(ContextBuilderError::StaleSummary {
                through: self.through_revision.as_u64(),
                base: base_revision.as_u64(),
            });
        }
        if self.source_turn_ids.is_empty() && self.source_event_ids.is_empty() {
            return Err(ContextBuilderError::SummaryWithoutSources);
        }
        if self.prompt_version != HISTORY_SUMMARY_PROMPT_VERSION {
            return Err(ContextBuilderError::SummaryVersionMismatch {
                found: self.prompt_version.clone(),
                expected: HISTORY_SUMMARY_PROMPT_VERSION.to_string(),
            });
        }
        Ok(())
    }
}

impl InitialContext {
    pub fn catalog_items(&self) -> &[CatalogItem] {
        &self.catalog
    }

    pub fn available_budget(&self) -> u32 {
        self.effective_input_budget
    }

    pub fn estimated_prompt_tokens(&self) -> u32 {
        self.estimated_tokens
    }
}

// ============================================================================
// Safe UTF-8 Truncation Helper
// ============================================================================

/// Safely truncates a string at the largest valid UTF-8 character boundary <= max_bytes.
pub fn safe_truncate_str(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    &s[..idx]
}

// ============================================================================
// History Summary (có nguồn)
// ============================================================================

/// Dựng summary hành trình dài từ dữ liệu bất biến theo revision.
///
/// Nguồn là `save_revisions.summary` của từng lượt đã commit (một dòng ngắn do
/// Rust sinh ra, không phải văn xuôi của model) cộng với `events` của chính
/// các lượt đó. Nhờ vậy summary luôn truy ngược được về `turn_id` và
/// `event_id`, và có thể dựng lại bất cứ lúc nào — đúng yêu cầu "summary là
/// cache, không phải authority".
pub fn build_history_summary(
    conn: &Connection,
    base_revision: Revision,
) -> Result<Option<HistorySummary>, ContextBuilderError> {
    let base_rev_i64 = base_revision.as_u64() as i64;

    let mut stmt = conn.prepare(
        "SELECT tc.turn_id, tc.revision_after, sr.summary
         FROM turn_commits tc
         LEFT JOIN save_revisions sr ON sr.revision = tc.revision_after
         WHERE tc.revision_after <= ?1
         ORDER BY tc.turn_id DESC
         LIMIT ?2;",
    )?;

    let rows: Vec<(u64, u64, Option<String>)> = stmt
        .query_map(
            rusqlite::params![base_rev_i64, HISTORY_SUMMARY_MAX_TURNS as i64],
            |row| {
                let turn_id: i64 = row.get(0)?;
                let revision_after: i64 = row.get(1)?;
                let summary: Option<String> = row.get(2)?;
                Ok((turn_id as u64, revision_after as u64, summary))
            },
        )?
        .filter_map(|r| r.ok())
        .collect();

    if rows.is_empty() {
        return Ok(None);
    }

    // `rows` đang xếp mới → cũ; đảo lại để summary đọc theo trình tự thời gian.
    let mut ordered = rows;
    ordered.reverse();

    let mut source_turn_ids = Vec::with_capacity(ordered.len());
    let mut lines = Vec::with_capacity(ordered.len());
    let mut through_revision = Revision::INITIAL;

    for (turn_id, revision_after, summary) in &ordered {
        source_turn_ids.push(*turn_id);
        if let Ok(rev) = Revision::try_from(*revision_after as i64) {
            through_revision = rev;
        }
        let text = summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("(không có tóm tắt)");
        lines.push(format!("- Lượt {turn_id} (rev {revision_after}): {text}"));
    }

    // Sự kiện của đúng các lượt trên — mỗi dòng vẫn giữ `event_id` làm nguồn.
    let mut event_stmt = conn.prepare(
        "SELECT event_id, turn_id, event_type
         FROM events
         WHERE turn_id BETWEEN ?1 AND ?2
         ORDER BY turn_id ASC, ordinal ASC
         LIMIT ?3;",
    )?;
    let first_turn = ordered.first().map(|r| r.0).unwrap_or(0) as i64;
    let last_turn = ordered.last().map(|r| r.0).unwrap_or(0) as i64;
    let event_rows: Vec<(String, i64, String)> = event_stmt
        .query_map(
            rusqlite::params![first_turn, last_turn, HISTORY_SUMMARY_MAX_EVENTS as i64],
            |row| {
                let event_id: String = row.get(0)?;
                let turn_id: i64 = row.get(1)?;
                let event_type: String = row.get(2)?;
                Ok((event_id, turn_id, event_type))
            },
        )?
        .filter_map(|r| r.ok())
        .collect();

    let mut source_event_ids = Vec::with_capacity(event_rows.len());
    let mut event_lines = Vec::with_capacity(event_rows.len());
    for (event_id, turn_id, event_type) in &event_rows {
        source_event_ids.push(event_id.clone());
        event_lines.push(format!("- [{event_id}] lượt {turn_id}: {event_type}"));
    }

    let mut text = String::from("## TÓM TẮT HÀNH TRÌNH (có nguồn)\n");
    text.push_str(&format!(
        "Tính đến revision {}. Tóm tắt là cache dựng lại được, không thay thế trạng thái hiện tại.\n",
        through_revision.as_u64()
    ));
    text.push_str("\n### Các lượt đã qua\n");
    for line in &lines {
        text.push_str(line);
        text.push('\n');
    }
    if !event_lines.is_empty() {
        text.push_str("\n### Sự kiện đã ghi nhận\n");
        for line in &event_lines {
            text.push_str(line);
            text.push('\n');
        }
    }

    Ok(Some(HistorySummary {
        through_revision,
        source_turn_ids,
        source_event_ids,
        prompt_version: HISTORY_SUMMARY_PROMPT_VERSION.to_string(),
        text,
    }))
}

/// Render summary thành một message system kèm dòng nguồn để model không coi
/// nó là sự thật hiện tại.
fn render_history_summary(summary: &HistorySummary) -> String {
    format!(
        "{}\n\n[Nguồn: through_revision={}, turns={:?}, events={}]\n",
        summary.text,
        summary.through_revision.as_u64(),
        summary.source_turn_ids,
        summary.source_event_ids.len()
    )
}

// ============================================================================
// Context Builder
// ============================================================================

pub struct ContextBuilder<'a> {
    pub snapshot: &'a WorldSnapshot,
    pub request_id: &'a RequestId,
    pub base_revision: Revision,
    pub validated_input: Option<&'a ValidatedPlayerInput>,
    pub limits: ContextBudgetLimits,
    pub max_payload_bytes: usize,
    pub recent_history: Vec<ChatMessage>,
    /// Summary hành trình dài kèm nguồn do tầng gọi truyền vào (T35).
    pub history_summary: Option<HistorySummary>,
    /// Kỹ năng đã học của nhân vật chính. Bảng năng lực không nằm trong
    /// [`WorldSnapshot`] nên tầng gọi (đang giữ `Connection`) phải đọc rồi truyền vào
    /// bằng [`Self::with_skills`]. Rỗng = bản lưu chưa có dữ liệu năng lực.
    pub player_skills: Vec<String>,
    /// Mốc thời gian game mà lượt này **bắt buộc** dùng cho
    /// `proposed_outcomes.elapsed_game_ms`. Rust chốt (0 ms cho lượt kể chuyện thuần,
    /// hoặc tổng thời gian vừa mô phỏng), model chỉ chép lại. Mẫu schema từng ghi cứng
    /// `60000` nên model chép đúng con số đó và lượt nào cũng bị verifier từ chối
    /// (NHAT-KY 147).
    ///
    /// Khi [`Self::elapsed_band`] là `Some`, con số này chỉ còn là **gợi ý mặc định**;
    /// model được chọn trong dải và Rust kẹp (NHAT-KY 181).
    pub elapsed_hint_ms: u64,
    /// Dải thời gian model **được phép** chọn cho lượt này. `None` = Rust đã chốt một
    /// con số duy nhất và model chỉ chép lại (đường resolver tất định, hoặc kế hoạch đã
    /// duyệt sinh ra phút thật).
    ///
    /// Vì sao cần dải: trước bản này lượt kể chuyện cộng phẳng 15 phút bất kể lời kể dài
    /// ngắn, nên một cuộc chạy trốn qua đêm chỉ nhích đồng hồ 1 phút và lời kể tả đêm
    /// đen lúc 6 giờ sáng (NHAT-KY 181).
    pub elapsed_band: Option<crate::domain::turn_elapsed_band::ElapsedBand>,
    /// Tri thức truy hồi (RAG) liên quan tới câu người chơi vừa gõ. Tầng gọi đang giữ
    /// `Connection` phải truy vấn rồi truyền vào bằng [`Self::with_knowledge_hits`];
    /// builder không tự truy vấn để `build_offline`/`build_from_snapshot` giữ nguyên
    /// hành vi cũ (rỗng ⇒ không chèn khối nào vào prompt).
    pub knowledge_hits: Vec<crate::engine::knowledge::KnowledgeHit>,
    /// Danh mục vật phẩm đọc từ DB tại revision của snapshot. Chỉ dùng để in tên/mô tả
    /// trong khối "Túi đồ / Cửa hàng" của prompt — không tham gia resolve.
    pub item_catalog: crate::domain::item::ItemCatalog,
    /// Offer cửa hàng **tại địa điểm người chơi đang đứng**. Tầng gọi đang giữ
    /// `Connection` phải lọc rồi truyền vào bằng [`Self::with_offers`]; rỗng ⇒ prompt
    /// giữ nguyên từng byte so với trước khi có tính năng này.
    pub shop_offers: Vec<crate::domain::item::ShopOffer>,
}

impl<'a> ContextBuilder<'a> {
    pub fn new(
        snapshot: &'a WorldSnapshot,
        request_id: &'a RequestId,
        base_revision: Revision,
    ) -> Self {
        Self {
            snapshot,
            request_id,
            base_revision,
            validated_input: None,
            limits: ContextBudgetLimits::default(),
            max_payload_bytes: MAX_CONTEXT_PAYLOAD_BYTES,
            recent_history: Vec::new(),
            history_summary: None,
            player_skills: Vec::new(),
            elapsed_hint_ms: 0,
            elapsed_band: None,
            knowledge_hits: Vec::new(),
            item_catalog: crate::domain::item::ItemCatalog::default(),
            shop_offers: Vec::new(),
        }
    }

    /// Gắn summary hành trình dài đã dựng sẵn. Summary sai nguồn hoặc cũ hơn
    /// `base_revision` sẽ bị loại ở `assemble_context`, không làm hỏng lượt.
    pub fn with_history_summary(mut self, summary: Option<HistorySummary>) -> Self {
        self.history_summary = summary;
        self
    }

    pub fn with_input(mut self, input: &'a ValidatedPlayerInput) -> Self {
        self.validated_input = Some(input);
        self
    }

    pub fn with_limits(mut self, limits: ContextBudgetLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn with_history(mut self, history: Vec<ChatMessage>) -> Self {
        self.recent_history = history;
        self
    }

    /// Gắn danh sách kỹ năng đã học (tên hiển thị) để model biết nhân vật biết gì.
    pub fn with_skills(mut self, skills: Vec<String>) -> Self {
        self.player_skills = skills;
        self
    }

    /// Gắn mốc thời gian game mà lượt này bắt buộc dùng (xem
    /// [`Self::elapsed_hint_ms`]).
    pub fn with_elapsed_hint(mut self, elapsed_hint_ms: u64) -> Self {
        self.elapsed_hint_ms = elapsed_hint_ms;
        self
    }

    /// Cho model quyền chọn mốc thời gian trong một dải thay vì chép một con số
    /// (xem [`Self::elapsed_band`]). Đi kèm [`Self::with_elapsed_hint`] để mốc mặc định
    /// vẫn là con số của lượt này.
    pub fn with_elapsed_band(
        mut self,
        elapsed_band: Option<crate::domain::turn_elapsed_band::ElapsedBand>,
    ) -> Self {
        self.elapsed_band = elapsed_band;
        self
    }

    /// Gắn tri thức truy hồi từ RAG. Rỗng ⇒ prompt giữ nguyên từng byte so với trước
    /// khi có tính năng này (đường offline và các test cũ không đổi).
    pub fn with_knowledge_hits(
        mut self,
        hits: Vec<crate::engine::knowledge::KnowledgeHit>,
    ) -> Self {
        self.knowledge_hits = hits;
        self
    }

    /// Gắn danh mục vật phẩm và offer cửa hàng tại chỗ người chơi đứng, để prompt có
    /// khối "Túi đồ / Cửa hàng" bằng tên thật thay vì ID trần.
    pub fn with_catalog_and_offers(
        mut self,
        item_catalog: crate::domain::item::ItemCatalog,
        shop_offers: Vec<crate::domain::item::ShopOffer>,
    ) -> Self {
        self.item_catalog = item_catalog;
        self.shop_offers = shop_offers;
        self
    }

    /// Builds the complete initial conversation context using the database for past narrative blocks.
    pub fn build(&self, conn: &Connection) -> Result<InitialContext, ContextBuilderError> {
        let db_history = self.query_db_history(conn)?;
        self.assemble_context(db_history)
    }

    /// Builds context directly from WorldSnapshot without requiring an active database connection.
    pub fn build_from_snapshot(
        &self,
        _player_id: &EntityId,
        validated_input: &ValidatedPlayerInput,
    ) -> Result<InitialContext, ContextBuilderError> {
        let mut builder = ContextBuilder::new(self.snapshot, self.request_id, self.base_revision)
            .with_limits(self.limits.clone())
            .with_input(validated_input)
            .with_skills(self.player_skills.clone())
            .with_elapsed_hint(self.elapsed_hint_ms)
            .with_elapsed_band(self.elapsed_band);
        builder.recent_history = self.recent_history.clone();
        builder.history_summary = self.history_summary.clone();
        builder.knowledge_hits = self.knowledge_hits.clone();
        builder.item_catalog = self.item_catalog.clone();
        builder.shop_offers = self.shop_offers.clone();
        builder.build_offline()
    }

    /// Offline assembly using only in-memory snapshot and explicit recent_history.
    pub fn build_offline(&self) -> Result<InitialContext, ContextBuilderError> {
        self.assemble_context(self.recent_history.clone())
    }

    fn query_db_history(
        &self,
        conn: &Connection,
    ) -> Result<Vec<(u64, ChatMessage)>, ContextBuilderError> {
        // Query recent turn commits up to base_revision
        let mut stmt = conn.prepare(
            "SELECT turn_id FROM turn_commits WHERE revision_before <= ?1 ORDER BY turn_id DESC LIMIT 10;",
        )?;

        let base_rev_i64 = self.base_revision.as_u64() as i64;
        let turn_ids: Vec<u64> = stmt
            .query_map([base_rev_i64], |row| {
                let tid: i64 = row.get(0)?;
                Ok(tid as u64)
            })?
            .filter_map(|r| r.ok())
            .collect();

        let mut history_entries = Vec::new();

        // Query narrative blocks for each turn in chronological order
        for &turn_id in turn_ids.iter().rev() {
            // NHAT-KY 142 — nạp cả lời người chơi, không chỉ lời kể.
            //
            // Bản trước chỉ đưa model phần kể lại của các lượt trước, nên với model thì
            // mỗi lượt là một khối văn xuôi liền mạch không ai gõ gì: nó thấy câu chuyện
            // "đã kể hết" và có xu hướng dựng lại từ đầu thay vì nối tiếp. Thiếu cặp
            // `<người chơi gõ> → <thế giới đáp>` thì model cũng không biết hành động nào
            // vừa gây ra hậu quả nào, nên không giữ được nhân quả giữa các lượt.
            if let Some(player_text) = self.load_player_message(conn, turn_id)? {
                history_entries.push((turn_id, ChatMessage::user(player_text)));
            }

            let mut block_stmt = conn.prepare(
                "SELECT block_id, kind, text, reader_visibility, epistemic_status, known_by_entities_json
                 FROM narrative_blocks WHERE turn_id = ?1 ORDER BY ordinal ASC;",
            )?;

            let blocks_iter = block_stmt.query_map([turn_id as i64], |row| {
                let id: String = row.get(0)?;
                let kind_str: String = row.get(1)?;
                let text: String = row.get(2)?;
                let vis_str: String = row.get(3)?;
                let _epi_str: String = row.get(4)?;
                let known_json: String = row.get(5)?;
                Ok((id, kind_str, text, vis_str, known_json))
            })?;

            let mut turn_text = String::new();

            for b in blocks_iter.flatten() {
                let (_, kind_str, text, vis_str, known_json) = b;

                // GL12 Visibility Filtering:
                // 1. If restricted, player must be in known_by_entities
                if vis_str == "restricted" {
                    let known: Result<BTreeSet<String>, _> = serde_json::from_str(&known_json);
                    if let Ok(set) = known
                        && !set.contains(self.snapshot.player_character_id.as_str())
                    {
                        continue;
                    }
                }

                // 2. If omniscient, exclude from player character-limited view
                if vis_str == "omniscient" {
                    continue;
                }

                // 3. Skip NPC thoughts
                if kind_str == "thought" {
                    continue;
                }

                if !turn_text.is_empty() {
                    turn_text.push('\n');
                }
                turn_text.push_str(&text);
            }

            if !turn_text.is_empty() {
                history_entries.push((turn_id, ChatMessage::assistant(turn_text)));
            }
        }

        Ok(history_entries)
    }

    /// Đọc câu người chơi đã gõ cho một lượt, nếu có.
    ///
    /// Bảng `messages` được ghi ở bước 6 của [`crate::storage::turn_commit`], nhưng bản
    /// ghi **chỉ tồn tại khi văn bản không rỗng**; lượt do hệ thống sinh (mở đầu, tiến
    /// trình) không có dòng `role = 'player'` nào. Vì vậy `None` là trạng thái bình
    /// thường, không phải lỗi.
    fn load_player_message(
        &self,
        conn: &Connection,
        turn_id: u64,
    ) -> Result<Option<String>, ContextBuilderError> {
        let mut stmt = conn.prepare(
            "SELECT content FROM messages
             WHERE turn_id = ?1 AND role = 'player'
             ORDER BY message_id LIMIT 1;",
        )?;
        let mut rows = stmt.query([turn_id as i64])?;
        let text = match rows.next()? {
            Some(row) => row.get::<_, String>(0)?,
            None => return Ok(None),
        };
        // Lời người chơi là dữ liệu thô: cắt khoảng trắng và bỏ dòng rỗng để model không
        // thấy một lượt "trống" rồi tự bịa ra hành động thay người chơi.
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        Ok(Some(trimmed.to_string()))
    }

    fn assemble_context<H>(&self, raw_history: H) -> Result<InitialContext, ContextBuilderError>
    where
        H: HistoryInput,
    {
        let effective_budget = self.limits.effective_input_budget();

        // 1. Build Protocol v2 System Instructions + Baseline State + Scene + Catalog
        let (system_prompt, catalog) = self.build_system_prompt_and_catalog();

        let system_tokens = TokenBudgetCalculator::estimate_tokens_vietnamese(&system_prompt);

        // 2. Determine Player Input
        let user_text = if let Some(inp) = self.validated_input {
            inp.text_normalized.clone()
        } else {
            String::new()
        };
        let user_tokens = TokenBudgetCalculator::estimate_tokens_vietnamese(&user_text);

        let mandatory_tokens = system_tokens + user_tokens;
        if mandatory_tokens > effective_budget {
            return Err(ContextBuilderError::ContextLengthExceeded {
                total: mandatory_tokens,
                budget: effective_budget,
            });
        }

        let history_budget = effective_budget.saturating_sub(mandatory_tokens);

        // 3. History truncation against token budget
        let (history_messages, events_truncated, earliest_turn) =
            raw_history.truncate_to_budget(history_budget);

        // 3b. Summary hành trình dài có nguồn: chỉ nhận bản hợp lệ, sai nguồn
        //     hoặc cũ hơn `base_revision` thì bỏ hẳn để không đưa lore giả vào.
        let accepted_summary = self
            .history_summary
            .clone()
            .filter(|s| s.validate(self.base_revision).is_ok());

        // 4. Assemble candidate message list: System -> Summary -> History -> Current User Input
        let mut messages = Vec::with_capacity(3 + history_messages.len());
        messages.push(ChatMessage::system(system_prompt.clone()));
        if let Some(summary) = &accepted_summary {
            messages.push(ChatMessage::system(render_history_summary(summary)));
        }
        for msg in &history_messages {
            messages.push(msg.clone());
        }
        if !user_text.is_empty() {
            // Guarantee current input appears only once at the end
            messages.push(ChatMessage::user(user_text.clone()));
        }

        // 5. Enforce 32 KiB Payload Ceiling (32,768 bytes)
        let mut total_bytes: usize = messages.iter().map(|m| m.content.len()).sum();
        let mut truncated = events_truncated;

        // Summary (nếu có) nằm ngay sau system prompt nên phần lịch sử bắt đầu
        // ở index 2; cắt lịch sử trước, chỉ cắt summary khi vẫn còn vượt hạn mức.
        let history_start = if accepted_summary.is_some() { 2 } else { 1 };

        if total_bytes > self.max_payload_bytes {
            // Drop history messages from oldest to newest
            while total_bytes > self.max_payload_bytes && messages.len() > history_start + 1 {
                let removed = messages.remove(history_start);
                total_bytes = total_bytes.saturating_sub(removed.content.len());
                truncated = true;
            }

            // If still over 32 KiB, safe truncate system prompt elastic sections
            if total_bytes > self.max_payload_bytes {
                let overage = total_bytes - self.max_payload_bytes;
                let target_len = system_prompt.len().saturating_sub(overage);
                let trimmed_system = safe_truncate_str(&system_prompt, target_len).to_string();
                messages[0] = ChatMessage::system(trimmed_system);
                total_bytes = messages.iter().map(|m| m.content.len()).sum();
            }
        }

        let total_tokens: u32 = messages
            .iter()
            .map(|m| TokenBudgetCalculator::estimate_tokens_vietnamese(&m.content))
            .sum();

        Ok(InitialContext {
            system_prompt,
            messages,
            catalog,
            effective_input_budget: effective_budget,
            estimated_tokens: total_tokens,
            total_bytes,
            events_truncated: truncated,
            earliest_turn,
            history_summary: accepted_summary,
        })
    }

    fn build_system_prompt_and_catalog(&self) -> (String, Vec<CatalogItem>) {
        let mut prompt = String::with_capacity(4096);

        // Header and Core Protocol v2 Instructions
        prompt.push_str(
            "# GIAO THỨC TRÒ CHƠI TU TIÊN (PROTOCOL v2)\n\
             Bạn là **Thiên Đạo** — ý chí của trời đất trong thế giới tu chân này, KHÔNG phải \
             một trợ lý nhiệt tình đi phục vụ người chơi.\n\n",
        );
        // Vai trò đối kháng (NHAT-KY 142). Trước đây prompt chỉ nói "hãy điều phối diễn
        // biến theo đúng luật lệ": một câu trung tính như thế khiến model cư xử như trợ
        // lý — người chơi xin tu luyện là được tu luyện, xin giết người là giết xong
        // không tốn gì. Người chơi phàn nàn truyện "quá bó buộc" và "không có rào cản".
        // Thiên Đạo phải là **đối kháng có lý do**: không ban phát, không tha, nhưng
        // cũng không trừng phạt mù — mỗi cản trở đều mọc ra từ chính hành động vừa rồi.
        prompt.push_str(crate::engine::heaven_persona::persona_block());
        prompt.push_str(
            "LUẬT BẤT BIẾN:\n\
             1. Không bịa đặt chỉ số đã qua mặt đất, không đổi loại yêu cầu.\n\
             2. Phản hồi bằng một JSON duy nhất (need_files, need_simulation hoặc final_result). \
             Mỗi khoá trong một object chỉ xuất hiện ĐÚNG MỘT LẦN — không viết lại `type` hay \
             `loop_flag` ở cuối object; khoá lặp làm cả phản hồi bị từ chối.\n\
             3. Nếu cần đọc thêm tài liệu, gọi lệnh need_files với file_id trong danh mục.\n\
             4. Khi được yêu cầu trả need_simulation, dùng đúng hình dạng sau — đủ 6 khoá, \
             plan.nodes KHÔNG được rỗng (mỗi node mang một intent cụ thể trong danh sách này):\n\
             {\"protocol_version\":2,\"type\":\"need_simulation\",\"request_id\":\"<request_id>\",\
             \"loop_flag\":\"<loop_flag>\",\"plan\":{\"goal\":\"<mục tiêu>\",\"nodes\":[{\"id\":\"n1\",\
             \"actor_id\":\"<actor_id>\",\"intent\":{\"type\":\"move\",\"to_location_id\":\"<địa điểm>\"},\
             \"depends_on\":[]}]},\"reason\":\"<lý do>\"}\n\n",
        );
        // Danh sách intent **sinh từ enum**, không viết tay: bản viết tay trước đây có
        // `practice` — một biến thể không tồn tại — và kế hoạch của model chết ngay ở
        // `build_plan_graph` (NHAT-KY 136).
        prompt.push_str(&format!(
            "   Các intent hợp lệ (trường `type`, đúng chữ): {}.\n\
             Không có intent `practice`: tịnh khí dùng `cultivate` (kèm `duration_ms`), \
             đột phá dùng `attempt_breakthrough` (không kèm trường nào).\n\n",
            crate::domain::action::action_intent_wire_tags_vi(),
        ));
        // Luật 5: mẫu `final_result` đầy đủ. Thiếu nó, model phải đoán 15 trường và
        // từng trượt `blocks`/`action_result.status` (NHAT-KY 109).
        // `elapsed_game_ms` in ra **số thật của lượt này**, không phải ví dụ: mẫu ghi
        // cứng 60000 từng khiến model chép 60000 ở mọi lượt và bị verifier từ chối tới
        // chết lượt (NHAT-KY 147).
        //
        // Hai chế độ, và câu chữ phải khác nhau:
        // - Không có dải: Rust đã biết chính xác lượt này trôi bao lâu ⇒ model chỉ chép.
        // - Có dải: Rust không mô phỏng được ⇒ model **chọn** theo lời kể, Rust kẹp biên.
        //   Nếu vẫn bắt model chép một con số cố định thì đồng hồ lại đứng im (NHAT-KY
        //   181 — đúng lỗi người chơi báo).
        let elapsed_clause = match self.elapsed_band {
            None => format!(
                "mốc thời gian nằm trong `proposed_outcomes.elapsed_game_ms` và lượt này \
                 BẮT BUỘC bằng {}",
                self.elapsed_hint_ms
            ),
            Some(band) => format!(
                "mốc thời gian nằm trong `proposed_outcomes.elapsed_game_ms`, tính bằng \
                 mili-giây và ngươi TỰ CHỌN theo lời kể trong dải {} (mặc định {} ms nếu \
                 không chắc). Đồng hồ phải khớp lời kể: một cuộc chạy trốn qua đêm là vài \
                 giờ, không phải vài phút",
                band.describe_vi(),
                self.elapsed_hint_ms
            ),
        };
        prompt.push_str(&format!(
            "5. Khi chốt lượt, trả `final_result` với **đủ** các trường như mẫu sau \
             (`action_result` chỉ có `status` và `summary`; {elapsed_clause}). \
             `state_updates` trong mẫu là `[]` chỉ vì lượt mẫu không đổi chỉ số nào — \
             khi lượt của ngươi có thay đổi thật thì điền mục vào đó theo luật 7:\n{}\n\n",
            crate::engine::turn_runner::final_result_schema_example(
                self.request_id.as_str(),
                "<loop_flag>",
                self.snapshot.revision.as_u64(),
                self.elapsed_hint_ms,
            ),
        ));
        // Luật 6: độ dài chương. Thiếu nó model trả đúng schema nhưng mỗi lượt một câu
        // (NHAT-KY 114) — hình dạng đúng mà người đọc không biết chuyện gì đang xảy ra.
        prompt.push_str(&format!(
            "6. {}\n\n",
            crate::policy::NarrativeLength::default().instruction_vi()
        ));
        // Luật 7: thẩm quyền tường thuật trên 3 chỉ số sinh mệnh.
        //
        // Thiếu luật này thì cơ chế `narrative_authority_for` **không bao giờ chạy**: nó
        // chỉ đọc những gì model đặt vào `state_updates`, mà trước đây luật 5 cấm model
        // thêm gì ngoài mẫu (`"state_updates": []`) và không câu nào nói model **được**
        // đề xuất `hp`/`qi`/`stamina`. Người chơi tự đâm vào ngực, Thiên Đạo kể "máu trào
        // ra", còn thanh máu đứng yên — đúng lỗi người dùng báo. Trần và sàn do Rust cắt
        // (`narrative_effect_resolver`), nên cho model đề xuất không phá bất biến #6: nó
        // vẫn chỉ *đề xuất*, Rust mới là bên ghi.
        prompt.push_str(
            "7. CHỈ SỐ SINH MỆNH — ngươi ĐƯỢC đề xuất thay đổi `hp`/`qi`/`stamina` của \
             nhân vật chính khi lời kể của ngươi có nghĩa là chỉ số đó phải đổi (bị đâm, \
             trúng độc, ngã, kiệt sức, uống đan dược…). Đặt chúng vào `state_updates` đúng \
             hình dạng mẫu của luật 5:\n\
             {\"type\":\"stat_delta\",\"source_plan_node_id\":\"<id node trong plan>\",\
             \"character_id\":\"<actor_id>\",\"stat\":\"hp\",\"delta\":-12}\n\
             Ba luật con, không được phá:\n\
             a) `stat` chỉ được là `hp`, `qi` hoặc `stamina`. Muốn đổi chỉ số khác (cảnh \
             giới, thuộc tính gốc, kinh nghiệm) thì dùng đúng intent của nó — không nhét vào \
             `stat_delta`.\n\
             b) MỖI mục `stat_delta` phải ứng với một node **có thật** trong `plan.nodes`, \
             và `source_plan_node_id` phải đúng id đó. Node không có trong plan ⇒ cả lượt bị bỏ. \
             Node này chỉ là cái neo cho sổ sách, không phải hành động của nhân vật, nên khai \
             bằng `wait` (không cần ID nào, không thể sai):\n\
             {\"id\":\"n2\",\"actor_id\":\"<actor_id>\",\"intent\":{\"type\":\"wait\",\
             \"duration_ms\":0},\"depends_on\":[]}\n\
             rồi trỏ `source_plan_node_id` về `\"n2\"`. Đừng dùng `apply_effect` cho việc này: \
             nó đòi `effect_def_id` và `target_id` hợp lệ, và nó ghi hiệu ứng trạng thái thật \
             chứ không chỉ trừ máu.\n\
             c) Chỉ nhắm vào nhân vật chính. Máu của NPC do giao chiến tất định quyết định, \
             không do lời kể.\n\
             d) Gộp lại: mỗi chỉ số chỉ nên có **một** mục trong `state_updates` của lượt. Muốn \
             trừ 12 máu thì ghi một mục `-12`, đừng ghi hai mục `-6`.\n\
             e) Sàn là **0**, không phải 1. Vì thế `delta` chỉ có tác dụng khi nó nằm trong \
             khoảng hiện tại: người chơi đang 18/37 máu, trần lượt là 22 (60% của 37), sàn là 0 \
             — xin -500 cũng chỉ ra -18. Máu về **0** thì nhân vật **bất tỉnh** (gục tại chỗ, \
             chưa chết) và tự hồi dần theo thời gian truyện; ngươi KHÔNG tự ý kể là đã chết, \
             cũng không cần xin hồi máu. Trạng thái chết hẳn là chuyện của trạng thái sinh \
             mệnh, không phải của một lần trừ máu.\n\
             Rust sẽ cắt trần (không quá 60% chỉ số tối đa mỗi lượt) và kẹp sàn (không âm). \
             Con số ngươi ghi là **ý định**, không phải kết quả: nếu ngươi xin -500 máu mà \
             trần chỉ cho -22 thì sổ ghi -22. Vì thế hãy xin con số hợp lý với mức độ thương \
             tích ngươi vừa kể; và nếu ngươi kể mất máu thì **phải** có mục `stat_delta` \
             tương ứng, nếu không lời kể và sổ sách lệch nhau và lượt bị trả lại.\n\
             f) Đừng tự khai hồi máu để né hậu quả. Hồi phục do **đồng hồ** quyết định \
             (Rust tự cộng mỗi lượt theo thời gian truyện trôi), không do ngươi ban ơn. Nếu \
             người chơi nghỉ ngơi/uống đan dược thì cứ kể đúng chuyện đó — Rust sẽ cộng phần \
             hồi phục thật của lượt.\n\n",
        );

        // Character Baseline State
        if let Some(player) = self
            .snapshot
            .characters
            .get(&self.snapshot.player_character_id)
        {
            prompt.push_str("## TRẠNG THÁI NHÂN VẬT CHÍNH\n");
            // ID phải đứng cạnh tên: model từng trả `actor_id: "Lâm Phong"` (tên hiển
            // thị) vì prompt chỉ có tên, khiến mọi plan node bị từ chối (NHAT-KY 108).
            prompt.push_str(&format!(
                "- Họ tên: {} (actor_id: {})\n",
                player.name, self.snapshot.player_character_id
            ));
            // Mốc thời gian **bắt buộc** phải có trong prompt.
            //
            // Trước bản này `format_clock` không có một call site nào trong tệp này: model
            // chỉ thấy `game_time_ms` trần trong vài chỗ, không biết "bây giờ là mấy giờ",
            // nên đồng hồ ghi `Ngày 1 lúc 06h00` mà lời kể mở đầu bằng sương đen đặc quánh
            // và màn đêm — người chơi báo đúng lỗi đó. Tên buổi (`buổi sáng`) ràng buộc
            // ánh sáng mạnh hơn giờ số, nên in cả hai.
            prompt.push_str(&format!(
                "- Thời điểm hiện tại: {}\n",
                crate::domain::game_clock::format_clock_with_part_of_day(
                    self.snapshot.game_time_ms
                )
            ));
            // Mốc **sau** lượt này: để model biết hành động của nó kéo dài bao lâu trước khi
            // viết cảnh, thay vì tả một cuộc chạy trốn dài rồi để đồng hồ nhích 1 phút.
            match self.elapsed_band {
                None => prompt.push_str(&format!(
                    "- Hết lượt này: {} (đồng hồ trôi {} — viết cảnh cho khớp khoảng thời \
                     gian này)\n",
                    crate::domain::game_clock::format_clock_with_part_of_day(
                        self.snapshot
                            .game_time_ms
                            .saturating_add(self.elapsed_hint_ms)
                    ),
                    crate::domain::breakthrough_timing::format_span_vi(self.elapsed_hint_ms)
                )),
                // Có dải ⇒ ngươi tự chọn độ dài, nên đừng in một mốc "hết lượt" cụ thể
                // (model sẽ chép nó). In khoảng để lời kể và đồng hồ cùng khớp.
                Some(band) => prompt.push_str(&format!(
                    "- Lượt này kéo dài trong khoảng {} (ngươi tự chọn theo lời kể). Nếu trôi \
                     qua mốc nửa đêm thì sang ngày mới.\n",
                    band.describe_vi()
                )),
            }
            // `realm_name` trong DB là tên cảnh giới trần ("Luyện Khí"), không mang tầng.
            // In đúng nhãn `realm_table` để model tả "Luyện Khí tầng 5" thay vì "Luyện Khí"
            // chung chung, và để kẻ thù thiên đạo hiện đúng tầng 1:1 (NHAT-KY 149).
            prompt.push_str(&format!(
                "- Cảnh giới: {}\n",
                crate::domain::realm_table::label_for_realm_id(
                    &player.cultivation.realm_id,
                    player.cultivation.stage
                )
            ));
            prompt.push_str(&format!(
                "- Sinh lực (HP): {}/{}\n",
                player.stats.hp, player.stats.max_hp
            ));
            prompt.push_str(&format!(
                "- Linh lực (Qi): {}/{}\n",
                player.stats.qi, player.stats.max_qi
            ));
            prompt.push_str(&format!(
                "- Thể lực (Stamina): {}/{}\n",
                player.stats.stamina, player.stats.max_stamina
            ));
            // Bốn thuộc tính gốc + điểm chưa tiêu: model cần thấy chúng để mô tả đúng thế
            // mạnh/yếu của nhân vật (cộng STR thì cận chiến khác cộng ENE thì giữ phi kiếm
            // lâu), và để gợi ý "còn N điểm chưa dùng" khi người chơi lên cấp.
            prompt.push_str(&format!(
                "- Thuộc tính: Sức mạnh (STR) {} · Nhanh nhẹn (AGI) {} · Thể chất (VIT) {} · \
                 Năng lượng (ENE) {}\n",
                player.stats.strength,
                player.stats.agility,
                player.stats.vitality,
                player.stats.energy
            ));
            if player.stats.unspent_points > 0 {
                prompt.push_str(&format!(
                    "- Điểm thuộc tính chưa dùng: {} (người chơi tự cộng ở panel trạng thái)\n",
                    player.stats.unspent_points
                ));
            }
            // Dòng trạng thái hiện tại: model phải biết nhân vật đang trúng độc / bị thương
            // để không kể "ung dung bước đi" trong khi người chơi thấy "Trọng thương".
            let status_line = crate::domain::status_effects_line::describe_player(
                player,
                self.snapshot.game_time_ms,
            );
            prompt.push_str(&format!("- Trạng thái hiện tại: {status_line}\n"));
            if player.is_heaven_enemy {
                prompt.push_str(
                    "- **KẺ THÙ THIÊN ĐẠO**: cảnh giới bị khoá vĩnh viễn ở Luyện Khí (tầng \
                     bằng cấp tu luyện, không có trần), không thể dùng pháp môn từ Trúc Cơ trở \
                     lên. Thiên đạo luôn tìm cách cản phá.\n",
                );
            }
            // Tuổi đứng cạnh tên để model không tự bịa tuổi khác (NHAT-KY 146).
            if let Some(age) = player.age_at_creation {
                prompt.push_str(&format!("- Tuổi: {age}\n"));
            }
            if self.player_skills.is_empty() {
                prompt.push_str("- Kỹ năng: (chưa học được pháp môn nào)\n");
            } else {
                prompt.push_str(&format!("- Kỹ năng: {}\n", self.player_skills.join(", ")));
            }

            // Current Scene Location
            //
            // `Mô tả:` là bối cảnh **đã thiết lập** — nó được nhồi lại ở MỌI lượt, nằm
            // ngay trong cửa sổ ngữ cảnh gần nhất. Đó chính là nguồn khiến model tưởng
            // đây là thứ mới cần tả và mở lượt nào cũng bằng một đoạn tả lại đúng cái
            // sân, cái lu, vệt nắng cũ. Gắn nhãn rõ để model đọc nó như dữ kiện tra cứu,
            // không phải chất liệu để kể lại.
            if let Some(loc) = self.snapshot.locations.get(&player.location_id) {
                prompt.push_str(&format!(
                    "- Vị trí hiện tại: {} (location_id: {}) (Mức nguy hiểm: {})\n  \
                     Bối cảnh đã biết (KHÔNG tả lại, KHÔNG nhắc tới trừ khi nó vừa thay \
                     đổi): {}\n",
                    loc.name, player.location_id, loc.danger_level, loc.description
                ));
            }

            // NPCs in Scene (with GL12 filtering: use KnownLifeStatus)
            prompt.push_str("\n## CÁC NHÂN VẬT TRONG CẢNH HIỆN TẠI\n");
            let mut npcs_found = false;
            for (cid, ch) in &self.snapshot.characters {
                if cid != &self.snapshot.player_character_id && ch.location_id == player.location_id
                {
                    npcs_found = true;
                    // Player witnesses the character directly in scene
                    let known_status = match ch.actual_life_state {
                        ActualLifeState::Alive => KnownLifeStatus::Alive,
                        ActualLifeState::Unconscious => KnownLifeStatus::Unknown,
                        ActualLifeState::Dead => KnownLifeStatus::ConfirmedDead,
                    };
                    prompt.push_str(&format!(
                        "- {} (ID: {}) - Trạng thái: {:?} - Cảnh giới: {}\n",
                        ch.name,
                        cid,
                        known_status,
                        crate::domain::realm_table::label_for_realm_id(
                            &ch.cultivation.realm_id,
                            ch.cultivation.stage
                        )
                    ));
                }
            }
            if !npcs_found {
                prompt.push_str("(Không có nhân vật nào khác trong cảnh này)\n");
            }

            // Connected Pathways / Edges
            prompt.push_str("\n## LỐI ĐI KẾT NỐI\n");
            let mut edges_found = false;
            for edge in &self.snapshot.edges {
                if edge.from == player.location_id {
                    edges_found = true;
                    let target_name = self
                        .snapshot
                        .locations
                        .get(&edge.to)
                        .map(|l| l.name.as_str())
                        .unwrap_or("Khu vực chưa rõ");
                    prompt.push_str(&format!(
                        "- Tới: {} (location_id: {}) (Đi mất khoảng {})\n",
                        target_name,
                        edge.to,
                        crate::domain::breakthrough_timing::format_span_vi(edge.travel_time_ms)
                    ));
                } else if edge.is_bidirectional && edge.to == player.location_id {
                    edges_found = true;
                    let target_name = self
                        .snapshot
                        .locations
                        .get(&edge.from)
                        .map(|l| l.name.as_str())
                        .unwrap_or("Khu vực chưa rõ");
                    prompt.push_str(&format!(
                        "- Tới: {} (location_id: {}) (Đi mất khoảng {})\n",
                        target_name,
                        edge.from,
                        crate::domain::breakthrough_timing::format_span_vi(edge.travel_time_ms)
                    ));
                }
            }
            if !edges_found {
                prompt.push_str("(Không có lối đi mở rộng từ vị trí này)\n");
            }

            // Túi đồ + cửa hàng tại chỗ. Trước bản vá này prompt chỉ có ID vật phẩm trần
            // nên model không biết người chơi đang giữ gì, không biết ở đây bán gì, và
            // không bao giờ kể được cảnh mua bán (F3).
            prompt.push_str(&self.render_inventory_and_shop(player));
        }

        // Tri thức truy hồi (RAG) đứng ngay trước luật ID: model đọc phần "đã biết" rồi
        // tới phần "cách gọi tên", và catalog tài liệu ở cuối vẫn là nơi tra cứu đầy đủ.
        prompt.push_str(&crate::engine::knowledge::describe_hits_for_prompt(
            &self.knowledge_hits,
        ));

        // Luật ID phải đứng cuối khối ngữ cảnh thế giới, ngay trước catalog: model
        // hay chép tên hiển thị vào `actor_id`/`to_location_id`. Rust chỉ nhận ID.
        prompt.push_str(
            "\n## QUY TẮC ID (BẮT BUỘC)\n\
             - `actor_id` trong plan node phải là giá trị `actor_id`/`ID` in ở trên \
             (ví dụ nhân vật chính), KHÔNG phải họ tên hiển thị.\n\
             - `to_location_id`/`target_id` phải là `location_id`/`ID` in ở trên, \
             KHÔNG phải tên địa điểm hay tên nhân vật.\n\
             - Kế hoạch dùng sai ID sẽ bị Rust từ chối.\n",
        );

        // Build Document Catalog (filtered to Player Scene / non-secret documents)
        prompt.push_str("\n## DANH MỤC TÀI LIỆU KHẢ DỤNG (CATALOG)\n");
        let mut catalog = Vec::new();
        let mut seen_summaries = BTreeSet::new();

        for (path, content) in &self.snapshot.documents {
            // GL12 Visibility Filtering: Secret or GM documents are excluded
            if path.starts_with("world/secret/") || path.starts_with("world/gm/") {
                continue;
            }

            let title = path
                .rsplit_once('/')
                .map(|(_, f)| f)
                .unwrap_or(path)
                .trim_end_matches(".md")
                .to_string();

            // Extract 1-line summary
            let summary = content
                .lines()
                .find(|l| !l.trim().is_empty() && !l.starts_with('#'))
                .unwrap_or("Tài liệu thông tin thế giới")
                .trim()
                .to_string();

            // Deduplication: Avoid redundant summaries for README & AGENT
            if path.starts_with("world/rag/") && seen_summaries.contains(&summary) {
                continue;
            }
            seen_summaries.insert(summary.clone());

            let item = CatalogItem {
                file_id: path.clone(),
                path: path.clone(),
                title,
                summary: summary.clone(),
                revision: self.snapshot.revision.as_u64(),
                byte_size: content.len(),
                visibility: ReaderVisibility::PlayerScene,
            };

            prompt.push_str(&format!(
                "- [{}] {} ({} bytes, rev {}): {}\n",
                item.file_id, item.path, item.byte_size, item.revision, item.summary
            ));

            catalog.push(item);
        }

        (prompt, catalog)
    }

    /// Tên hiển thị tiếng Việt của mã tiền tệ; mã lạ thì giữ nguyên để không che dữ liệu.
    fn currency_label(&self, code: &str) -> String {
        if code == crate::domain::item::DEFAULT_CURRENCY {
            "Linh thạch".to_string()
        } else {
            code.to_string()
        }
    }

    /// Khối "Túi đồ / Cửa hàng" của prompt. Rỗng khi snapshot không có túi đồ, không có
    /// tiền và cũng không có offer nào — nhờ vậy các test cũ (snapshot tối giản) giữ
    /// nguyên prompt từng byte.
    fn render_inventory_and_shop(&self, player: &crate::domain::character::Character) -> String {
        let has_bag = self.snapshot.inventory.values().any(|q| *q > 0);
        let has_coin = self.snapshot.wallet.values().any(|b| *b != 0);
        if !has_bag && !has_coin && self.shop_offers.is_empty() {
            return String::new();
        }

        let mut out = String::new();
        out.push_str("\n## TÚI ĐỒ VÀ CỬA HÀNG\n");

        // Tiền: model cần con số thật để kể "móc ra ba khối linh thạch" thay vì bịa.
        if has_coin {
            let mut purses: Vec<String> = self
                .snapshot
                .wallet
                .iter()
                .filter(|(_, b)| **b != 0)
                .map(|(code, balance)| format!("{} {}", self.currency_label(code), balance))
                .collect();
            purses.sort();
            out.push_str(&format!("- Tiền trong người: {}\n", purses.join(", ")));
        } else {
            out.push_str("- Tiền trong người: (không có đồng nào)\n");
        }

        // Túi đồ: in tên thật + mô tả + số lượng. ID vẫn kèm để model trỏ đúng khi
        // người chơi nói "dùng đan này" và router cần `item_def_id`.
        if has_bag {
            out.push_str("- Vật phẩm đang giữ:\n");
            let mut rows: Vec<(String, u32, &crate::domain::item::ItemDefinition)> = self
                .snapshot
                .inventory
                .iter()
                .filter(|(_, qty)| **qty > 0)
                .filter_map(|(id, qty)| {
                    self.item_catalog
                        .definitions
                        .get(id)
                        .map(|def| (id.as_str().to_string(), *qty, def))
                })
                .collect();
            rows.sort_by(|a, b| a.0.cmp(&b.0));
            for (id, qty, def) in &rows {
                let effect = item_effect_summary_vi(def);
                out.push_str(&format!(
                    "  - {} ×{} (item_def_id: {}) [{}]{}: {}\n",
                    def.name,
                    qty,
                    id,
                    item_category_label_vi(def.category),
                    effect,
                    def.description
                ));
            }
            // Vật phẩm có trong túi nhưng chưa có định nghĩa: vẫn phải hiện, nếu không
            // model sẽ kể như nó không tồn tại.
            for (id, qty) in &self.snapshot.inventory {
                if *qty == 0 || self.item_catalog.definitions.contains_key(id) {
                    continue;
                }
                out.push_str(&format!(
                    "  - {} ×{} (item_def_id: {}) [chưa rõ loại]\n",
                    id.as_str(),
                    qty,
                    id.as_str()
                ));
            }
        } else {
            out.push_str("- Vật phẩm đang giữ: (túi trống)\n");
        }

        // Cửa hàng tại chỗ: chỉ offer ở đúng địa điểm người chơi đứng đã được tầng gọi lọc.
        if self.shop_offers.is_empty() {
            out.push_str("- Cửa hàng tại đây: (không có ai mua bán ở chỗ này)\n");
        } else {
            out.push_str("- Cửa hàng tại đây:\n");
            let mut offers: Vec<&crate::domain::item::ShopOffer> =
                self.shop_offers.iter().collect();
            offers.sort_by(|a, b| a.offer_id.cmp(&b.offer_id));
            for offer in offers {
                let name = self
                    .item_catalog
                    .definitions
                    .get(&offer.item_def_id)
                    .map(|d| d.name.as_str())
                    .unwrap_or(offer.item_def_id.as_str());
                if offer.is_sell_to_player {
                    out.push_str(&format!(
                        "  - BÁN {} với giá {} {} (offer_id: {}, item_def_id: {}, còn {})\n",
                        name,
                        offer.unit_price,
                        self.currency_label(crate::domain::item::DEFAULT_CURRENCY),
                        offer.offer_id,
                        offer.item_def_id,
                        offer.stock
                    ));
                } else {
                    out.push_str(&format!(
                        "  - THU MUA {} với giá {} {} (offer_id: {}, item_def_id: {})\n",
                        name,
                        offer.unit_price,
                        self.currency_label(crate::domain::item::DEFAULT_CURRENCY),
                        offer.offer_id,
                        offer.item_def_id
                    ));
                }
            }
            out.push_str(
                "  Khi người chơi mua/bán, kết quả do Rust tất định; ngươi chỉ kể lại \
                 đúng món và đúng giá ở trên, không tự đặt giá khác.\n",
            );
        }

        // Nhắc ràng buộc: tên hiển thị không phải ID.
        out.push_str(&format!(
            "  (Nhân vật chính đứng tại location_id: {})\n",
            player.location_id
        ));
        out
    }
}

/// Nhãn tiếng Việt cho loại vật phẩm, cùng bảng với panel Trạng thái.
fn item_category_label_vi(category: crate::domain::item::ItemCategory) -> &'static str {
    use crate::domain::item::ItemCategory;
    match category {
        ItemCategory::Consumable => "Đan dược",
        ItemCategory::Weapon => "Vũ khí",
        ItemCategory::Armor => "Giáp",
        ItemCategory::Artifact => "Pháp bảo",
        ItemCategory::Material => "Nguyên liệu",
        ItemCategory::Quest => "Nhiệm vụ",
    }
}

/// Mô tả ngắn tác dụng định lượng của một vật phẩm, để model không phải suy từ chữ.
fn item_effect_summary_vi(def: &crate::domain::item::ItemDefinition) -> String {
    let mut parts: Vec<String> = Vec::new();
    if def.heal_hp > 0 {
        parts.push(format!("hồi {} sinh lực", def.heal_hp));
    }
    if def.heal_qi > 0 {
        parts.push(format!("hồi {} linh khí", def.heal_qi));
    }
    // `qi_cost` là chi phí bị trừ khi dùng, không phải phần thưởng.
    if def.qi_cost > 0 {
        parts.push(format!("tốn {} linh khí", def.qi_cost));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" — {}", parts.join(", "))
    }
}

// ============================================================================
// History Input Trait & Implementations
// ============================================================================

pub trait HistoryInput {
    fn truncate_to_budget(self, token_budget: u32) -> (Vec<ChatMessage>, bool, Option<u64>);
}

impl HistoryInput for Vec<ChatMessage> {
    fn truncate_to_budget(self, token_budget: u32) -> (Vec<ChatMessage>, bool, Option<u64>) {
        if self.is_empty() {
            return (Vec::new(), false, None);
        }

        let mut total_tokens = 0;
        let mut keep = Vec::new();
        let mut truncated = false;

        // Traverse backwards from newest to oldest
        for msg in self.into_iter().rev() {
            let t = TokenBudgetCalculator::estimate_tokens_vietnamese(&msg.content);
            if total_tokens + t <= token_budget {
                total_tokens += t;
                keep.push(msg);
            } else {
                truncated = true;
            }
        }

        keep.reverse();
        (keep, truncated, None)
    }
}

impl HistoryInput for Vec<(u64, ChatMessage)> {
    fn truncate_to_budget(self, token_budget: u32) -> (Vec<ChatMessage>, bool, Option<u64>) {
        if self.is_empty() {
            return (Vec::new(), false, None);
        }

        // Gom các message của **cùng một lượt** thành một đơn vị trước khi cắt.
        //
        // Mỗi lượt có hai message: lời người chơi gõ (`user`) rồi lời kể của Thiên Đạo
        // (`assistant`). Cắt rời từng message thì ngân sách hay đứt đúng giữa cặp, để lại
        // một đoạn kể không có ai gõ ra nó — model đọc xong tưởng truyện tự diễn và lại
        // dựng lại từ đầu. Giữ nguyên cặp thì mỗi lượt giữ được nhân quả của chính nó.
        let mut turns: Vec<(u64, Vec<ChatMessage>)> = Vec::new();
        for (turn_id, msg) in self {
            match turns.last_mut() {
                Some((last_id, msgs)) if *last_id == turn_id => msgs.push(msg),
                _ => turns.push((turn_id, vec![msg])),
            }
        }

        let mut total_tokens = 0;
        let mut keep: Vec<(u64, Vec<ChatMessage>)> = Vec::new();
        let mut truncated = false;

        // Traverse backwards from newest to oldest, keeping whole turns
        for (turn_id, msgs) in turns.into_iter().rev() {
            let t: u32 = msgs
                .iter()
                .map(|m| TokenBudgetCalculator::estimate_tokens_vietnamese(&m.content))
                .sum();
            if total_tokens + t <= token_budget {
                total_tokens += t;
                keep.push((turn_id, msgs));
            } else {
                truncated = true;
            }
        }

        keep.reverse();
        let earliest_turn = keep.first().map(|(turn_id, _)| *turn_id);
        let msgs = keep.into_iter().flat_map(|(_, msgs)| msgs).collect();
        (msgs, truncated, earliest_turn)
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::character::{Character, CharacterRole, CharacterStats, CultivationStage};
    use crate::domain::ids::{LocationId, SaveId};
    use crate::domain::world::{Location, LocationEdge};
    use std::collections::BTreeMap;

    pub(super) fn sample_snapshot() -> WorldSnapshot {
        let player_id = EntityId::new("player_han_lap").unwrap();
        let loc1 = LocationId::new("loc_outer_gate").unwrap();
        let loc2 = LocationId::new("loc_courtyard").unwrap();

        let mut characters = BTreeMap::new();
        characters.insert(
            player_id.clone(),
            Character {
                id: player_id.clone(),
                name: "Hàn Lập".to_string(),
                role: CharacterRole::Player,
                age_at_creation: Some(18),
                birth_game_time_ms: None,
                actual_life_state: ActualLifeState::Alive,
                location_id: loc1.clone(),
                level: 1,
                cultivation: CultivationStage {
                    realm_id: "qi_refining".to_string(),
                    realm_name: "Luyện Khí Kỳ".to_string(),
                    stage: 1,
                },
                stats: CharacterStats {
                    hp: 100,
                    max_hp: 100,
                    qi: 50,
                    max_qi: 50,
                    stamina: 80,
                    max_stamina: 80,
                    attack: 10,
                    defense: 5,
                    accuracy: 90,
                    evasion: 10,
                    cultivation_progress: 0,
                    strength: 0,
                    agility: 0,
                    vitality: 0,
                    energy: 0,
                    unspent_points: 0,
                },
                status_effects: BTreeMap::new(),
                is_heaven_enemy: false,
            },
        );

        // Off-screen dead NPC
        let npc_id = EntityId::new("npc_offscreen_victim").unwrap();
        characters.insert(
            npc_id.clone(),
            Character {
                id: npc_id,
                name: "Trương Thiết".to_string(),
                role: CharacterRole::Npc,
                age_at_creation: Some(19),
                birth_game_time_ms: None,
                actual_life_state: ActualLifeState::Dead, // Off-screen dead!
                location_id: loc2.clone(),                // Different location!
                level: 1,
                cultivation: CultivationStage {
                    realm_id: "qi_refining".to_string(),
                    realm_name: "Luyện Khí Kỳ".to_string(),
                    stage: 1,
                },
                stats: CharacterStats {
                    hp: 0,
                    max_hp: 100,
                    qi: 0,
                    max_qi: 50,
                    stamina: 0,
                    max_stamina: 80,
                    attack: 10,
                    defense: 5,
                    accuracy: 90,
                    evasion: 10,
                    cultivation_progress: 0,
                    strength: 0,
                    agility: 0,
                    vitality: 0,
                    energy: 0,
                    unspent_points: 0,
                },
                status_effects: BTreeMap::new(),
                is_heaven_enemy: false,
            },
        );

        let mut locations = BTreeMap::new();
        locations.insert(
            loc1.clone(),
            Location {
                id: loc1.clone(),
                name: "Sơn Môn".to_string(),
                description: "Cổng vào Thất Huyền Môn".to_string(),
                danger_level: 0,
            },
        );
        locations.insert(
            loc2.clone(),
            Location {
                id: loc2.clone(),
                name: "Ngoại Viện".to_string(),
                description: "Sân luyện võ ngoại môn".to_string(),
                danger_level: 1,
            },
        );

        let edges = vec![LocationEdge {
            from: loc1,
            to: loc2,
            travel_time_ms: 5000,
            is_bidirectional: true,
            description: Some("Con đường lát đá".to_string()),
        }];

        let mut documents = BTreeMap::new();
        documents.insert(
            "world/player/status.md".to_string(),
            "# Trạng thái\nThông tin cơ bản về Hàn Lập.".to_string(),
        );
        documents.insert(
            "world/secret/gm_notes.md".to_string(),
            "# Tuyệt Mật\nKế hoạch bí mật của Mặc Đại Phu.".to_string(),
        );

        WorldSnapshot {
            save_id: SaveId::new("save_1").unwrap(),
            revision: Revision::new(1),
            requested_revision: Revision::new(1),
            game_time_ms: 0,
            world_seed: 0,
            turn_counter: 1,
            player_character_id: player_id,
            characters,
            locations,
            edges,
            documents,
            inventory: BTreeMap::new(),
            wallet: BTreeMap::new(),
            relationships: Vec::new(),
            quests: Vec::new(),
        }
    }

    #[test]
    fn test_context_builder_effective_input_budget_calculation() {
        let limits = ContextBudgetLimits {
            max_context_tokens: 32_768,
            output_reserve_tokens: 4_096,
            simulation_reserve_tokens: 2_048,
            tool_overhead_tokens: 512,
            safety_margin_tokens: 1_024,
        };
        assert_eq!(limits.effective_input_budget(), 25_088);
    }

    #[test]
    fn test_context_builder_vietnamese_token_estimation() {
        let text = "Tu tiên giả coi trọng đại đạo, một lòng hướng thiện.";
        let tokens = TokenBudgetCalculator::estimate_tokens_vietnamese(text);
        assert_eq!(tokens, 20);
    }

    #[test]
    fn test_context_builder_secret_actual_life_state_never_leaked() {
        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let builder = ContextBuilder::new(&snapshot, &req_id, Revision::new(1));

        let ctx = builder.build_offline().unwrap();

        // The off-screen NPC is Dead, but should NEVER leak into scene context
        assert!(!ctx.system_prompt.contains("Trương Thiết"));
        assert!(!ctx.system_prompt.to_lowercase().contains("dead"));
    }

    #[test]
    fn test_context_builder_reader_visibility_filtering() {
        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let builder = ContextBuilder::new(&snapshot, &req_id, Revision::new(1));

        let ctx = builder.build_offline().unwrap();

        // Secret document must NOT be in catalog
        assert!(!ctx.catalog.iter().any(|c| c.path.contains("secret")));
        // Player document must be in catalog
        assert!(
            ctx.catalog
                .iter()
                .any(|c| c.path == "world/player/status.md")
        );
    }

    #[test]
    fn test_context_builder_32kib_payload_ceiling() {
        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let mut builder = ContextBuilder::new(&snapshot, &req_id, Revision::new(1));

        // Inject large history (40 KiB)
        let mut big_history = Vec::new();
        for i in 0..10 {
            big_history.push(ChatMessage::assistant(format!(
                "Lượt {}: {}",
                i,
                "a".repeat(4000)
            )));
        }
        builder = builder.with_history(big_history);

        let ctx = builder.build_offline().unwrap();
        assert!(ctx.total_bytes <= MAX_CONTEXT_PAYLOAD_BYTES);
        assert!(ctx.events_truncated);
    }

    #[test]
    fn test_safe_truncate_str_multibyte_utf8() {
        let text = "Tu tiên giới có nhiều đan dược thần kỳ!";
        // Slicing at arbitrary byte must never panic
        for cut in 1..=text.len() {
            let sliced = safe_truncate_str(text, cut);
            assert!(std::str::from_utf8(sliced.as_bytes()).is_ok());
            assert!(sliced.len() <= cut);
        }
    }

    // ========================================================================
    // Summary hành trình dài có nguồn (T35)
    // ========================================================================

    fn summary_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE turn_commits (
                 turn_id INTEGER PRIMARY KEY,
                 revision_before INTEGER NOT NULL,
                 revision_after INTEGER NOT NULL
             );
             CREATE TABLE save_revisions (
                 revision INTEGER PRIMARY KEY,
                 summary TEXT
             );
             CREATE TABLE events (
                 event_id TEXT PRIMARY KEY,
                 turn_id INTEGER NOT NULL,
                 ordinal INTEGER NOT NULL,
                 event_type TEXT NOT NULL
             );",
        )
        .unwrap();
        conn
    }

    fn seed_summary_db(conn: &Connection) {
        for turn in 1..=3i64 {
            conn.execute(
                "INSERT INTO turn_commits (turn_id, revision_before, revision_after)
                 VALUES (?1, ?2, ?3);",
                rusqlite::params![turn, turn, turn + 1],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO save_revisions (revision, summary) VALUES (?1, ?2);",
                rusqlite::params![turn + 1, format!("Tóm tắt lượt {turn}")],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (event_id, turn_id, ordinal, event_type)
                 VALUES (?1, ?2, 0, 'move');",
                rusqlite::params![format!("ev_{turn}"), turn],
            )
            .unwrap();
        }
    }

    fn valid_summary() -> HistorySummary {
        HistorySummary {
            through_revision: Revision::new(4),
            source_turn_ids: vec![1, 2, 3],
            source_event_ids: vec!["ev_1".to_string()],
            prompt_version: HISTORY_SUMMARY_PROMPT_VERSION.to_string(),
            text: "## TÓM TẮT HÀNH TRÌNH\nHàn Lập rời cổng tông môn.".to_string(),
        }
    }

    #[test]
    fn build_history_summary_keeps_sources() {
        let conn = summary_db();
        seed_summary_db(&conn);

        let summary = build_history_summary(&conn, Revision::new(4))
            .unwrap()
            .expect("phải dựng được summary");

        assert_eq!(summary.through_revision, Revision::new(4));
        assert_eq!(summary.source_turn_ids, vec![1, 2, 3]);
        assert_eq!(summary.source_event_ids, vec!["ev_1", "ev_2", "ev_3"]);
        assert_eq!(summary.prompt_version, HISTORY_SUMMARY_PROMPT_VERSION);
        assert!(summary.text.contains("Tóm tắt lượt 1"));
        assert!(summary.text.contains("Tóm tắt lượt 3"));
        assert!(summary.validate(Revision::new(4)).is_ok());
    }

    #[test]
    fn build_history_summary_returns_none_without_turns() {
        let conn = summary_db();
        assert!(
            build_history_summary(&conn, Revision::new(4))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn build_history_summary_respects_base_revision() {
        let conn = summary_db();
        seed_summary_db(&conn);

        // Chỉ lượt 1 (revision_after = 2) nằm trong phạm vi.
        let summary = build_history_summary(&conn, Revision::new(2))
            .unwrap()
            .expect("phải dựng được summary");

        assert_eq!(summary.through_revision, Revision::new(2));
        assert_eq!(summary.source_turn_ids, vec![1]);
        assert_eq!(summary.source_event_ids, vec!["ev_1"]);
    }

    #[test]
    fn valid_summary_is_injected_into_context() {
        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let builder = ContextBuilder::new(&snapshot, &req_id, Revision::new(4))
            .with_history_summary(Some(valid_summary()));

        let ctx = builder.build_offline().unwrap();
        let summary = ctx.history_summary.expect("summary phải được giữ lại");
        assert_eq!(summary.through_revision, Revision::new(4));

        let injected = ctx
            .messages
            .iter()
            .any(|m| m.content.contains("TÓM TẮT HÀNH TRÌNH"));
        assert!(injected, "summary phải xuất hiện trong messages");
        let has_provenance = ctx
            .messages
            .iter()
            .any(|m| m.content.contains("through_revision=4"));
        assert!(has_provenance, "summary phải kèm dòng nguồn");
    }

    #[test]
    fn stale_summary_is_dropped() {
        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let mut summary = valid_summary();
        summary.through_revision = Revision::new(9);

        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(4))
            .with_history_summary(Some(summary))
            .build_offline()
            .unwrap();

        assert!(ctx.history_summary.is_none());
        assert!(
            !ctx.messages
                .iter()
                .any(|m| m.content.contains("TÓM TẮT HÀNH TRÌNH"))
        );
    }

    #[test]
    fn sourceless_summary_is_dropped() {
        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let mut summary = valid_summary();
        summary.source_turn_ids.clear();
        summary.source_event_ids.clear();

        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(4))
            .with_history_summary(Some(summary))
            .build_offline()
            .unwrap();

        assert!(ctx.history_summary.is_none());
        assert!(
            !ctx.messages
                .iter()
                .any(|m| m.content.contains("TÓM TẮT HÀNH TRÌNH"))
        );
    }

    #[test]
    fn wrong_prompt_version_summary_is_dropped() {
        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let mut summary = valid_summary();
        summary.prompt_version = "history_summary_v0".to_string();

        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(4))
            .with_history_summary(Some(summary))
            .build_offline()
            .unwrap();

        assert!(ctx.history_summary.is_none());
    }

    #[test]
    fn summary_survives_payload_trimming() {
        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let mut big_history = Vec::new();
        for i in 0..10 {
            big_history.push(ChatMessage::assistant(format!(
                "Lượt {}: {}",
                i,
                "a".repeat(4000)
            )));
        }

        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(4))
            .with_history(big_history)
            .with_history_summary(Some(valid_summary()))
            .build_offline()
            .unwrap();

        assert!(ctx.total_bytes <= MAX_CONTEXT_PAYLOAD_BYTES);
        assert!(ctx.events_truncated);
        assert!(
            ctx.messages
                .iter()
                .any(|m| m.content.contains("TÓM TẮT HÀNH TRÌNH")),
            "summary phải sống sót qua bước cắt lịch sử"
        );
    }
}

#[cfg(test)]
mod prompt_schema_tests {
    use super::ContextBuilder;
    use super::tests::sample_snapshot;
    use super::*;
    use crate::ai::protocol::AgentWireMessage;
    use crate::ai::strict_json::parse_strict_json;
    use crate::domain::ids::RequestId;
    use crate::domain::ids::Revision;

    /// Bất biến chống tái phát NHAT-KY 107: ví dụ `need_simulation` trong system
    /// prompt **phải** parse được thành `AgentWireMessage::NeedSimulation`.
    #[test]
    fn need_simulation_example_in_system_prompt_parses() {
        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .build_offline()
            .unwrap();

        let start = ctx
            .system_prompt
            .find("{\"protocol_version\":2,\"type\":\"need_simulation\"")
            .expect("system prompt phải có ví dụ need_simulation");
        let rest = &ctx.system_prompt[start..];
        let end = rest
            .find("}\n")
            .expect("ví dụ need_simulation phải đóng bằng }");
        let example = &rest[..end + 1];

        let parsed = parse_strict_json(example);
        assert!(
            matches!(parsed, Ok(AgentWireMessage::NeedSimulation { .. })),
            "ví dụ need_simulation trong prompt không parse được: {parsed:?}\nví dụ: {example}"
        );
    }

    /// Bất biến chống tái phát NHAT-KY 109: mẫu `final_result` trong system prompt
    /// **phải** parse được thành `AgentWireMessage::FinalResult`.
    #[test]
    fn final_result_example_in_system_prompt_parses() {
        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .build_offline()
            .unwrap();

        let start = ctx
            .system_prompt
            .find("\"action_result\":")
            .expect("system prompt phải có mẫu final_result");
        // Object ngoài cùng: đi ngược từ marker, `{` nào làm bộ đếm về 0 là mở ngoặc
        // của mẫu (các `{` nằm trong chuỗi/đối tượng con đều đóng trước đó).
        let prefix: Vec<char> = ctx.system_prompt[..start].chars().collect();
        let mut depth = 0i32;
        let mut obj_start = None;
        for i in (0..prefix.len()).rev() {
            match prefix[i] {
                '}' => depth += 1,
                '{' => {
                    if depth == 0 {
                        obj_start = Some(i);
                        break;
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
        let obj_char = obj_start.expect("mở ngoặc");
        let obj_start = prefix[..obj_char]
            .iter()
            .map(|c| c.len_utf8())
            .sum::<usize>();
        let mut depth = 0i32;
        let mut end = None;
        for (i, ch) in ctx.system_prompt[obj_start..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(obj_start + i + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let example = &ctx.system_prompt[obj_start..end.expect("đóng ngoặc")];
        let parsed = parse_strict_json(example);
        assert!(
            matches!(parsed, Ok(AgentWireMessage::FinalResult(_))),
            "mẫu final_result trong prompt không parse được: {parsed:?}\nví dụ: {example}"
        );
    }

    /// NHAT-KY 114: mẫu trong system prompt phải là hình dạng **một chương** — nhiều
    /// block, nhiều loại. Mẫu một block từng làm model kể mỗi lượt 170–330 ký tự.
    #[test]
    fn system_prompt_example_is_a_multi_block_chapter() {
        use crate::domain::outcome::NarrativeBlockKind;

        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .build_offline()
            .unwrap();

        let marker = "\"action_result\":";
        let start = ctx
            .system_prompt
            .find(marker)
            .expect("system prompt phải có mẫu final_result");
        let chars: Vec<char> = ctx.system_prompt[..start].chars().collect();
        let mut depth = 0i32;
        let mut obj_start = None;
        for i in (0..chars.len()).rev() {
            match chars[i] {
                '}' => depth += 1,
                '{' => {
                    if depth == 0 {
                        obj_start = Some(i);
                        break;
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
        let obj_start: usize = chars[..obj_start.expect("mở ngoặc")]
            .iter()
            .map(|c| c.len_utf8())
            .sum();
        let mut depth = 0i32;
        let mut end = None;
        for (i, ch) in ctx.system_prompt[obj_start..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(obj_start + i + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let example = &ctx.system_prompt[obj_start..end.expect("đóng ngoặc")];
        let proposal = match parse_strict_json(example) {
            Ok(AgentWireMessage::FinalResult(p)) => p,
            other => panic!("mẫu final_result không parse được: {other:?}"),
        };

        let min_blocks = crate::policy::NarrativeLength::default().min_blocks();
        assert!(
            proposal.blocks.len() >= min_blocks,
            "mẫu chỉ có {} block, cần ≥ {}: model sẽ chép đúng số này",
            proposal.blocks.len(),
            min_blocks
        );
        let mut kinds: Vec<NarrativeBlockKind> = proposal.blocks.iter().map(|b| b.kind).collect();
        kinds.sort();
        kinds.dedup();
        assert!(
            kinds.len() >= 4,
            "mẫu phải trưng ra ≥ 4 loại block, đang có {kinds:?}"
        );
        assert!(
            kinds.contains(&NarrativeBlockKind::Dialogue),
            "mẫu thiếu thoại — model sẽ không viết lời nói"
        );
        assert!(
            kinds.contains(&NarrativeBlockKind::Scene),
            "mẫu thiếu tả cảnh — model sẽ không mở cảnh"
        );
        // Không còn câu tự giới hạn độ dài trong mẫu.
        assert!(
            !example.contains("1–3 câu"),
            "mẫu vẫn còn câu giới hạn '1–3 câu'"
        );
    }

    /// Luật 6 phải có mặt ngay trong system prompt (không chỉ trong mẫu).
    #[test]
    fn system_prompt_states_turn_length_rule() {
        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .build_offline()
            .unwrap();

        let length = crate::policy::NarrativeLength::default();
        let rule = length.instruction_vi();
        assert!(
            ctx.system_prompt.contains("6. "),
            "thiếu luật 6 trong system prompt"
        );
        assert!(
            ctx.system_prompt.contains(rule.trim()),
            "luật 6 không dán đúng câu chỉ dẫn độ dài"
        );
        assert!(
            ctx.system_prompt.contains(&length.min_chars().to_string()),
            "luật độ dài phải nêu sàn ký tự thật của mức đang dùng"
        );
        // Mặc định là lượt nối tiếp, nên prompt phải cấm kể lại — đây là lỗi người chơi
        // thấy rõ nhất: mỗi lần nhập lại render lại toàn bộ câu chuyện (NHAT-KY 142).
        assert!(
            ctx.system_prompt.contains("KHÔNG kể lại bối cảnh"),
            "luật độ dài thiếu lệnh cấm kể lại"
        );
    }

    /// Mốc thời gian phải có mặt **trong prompt**, kèm tên buổi.
    ///
    /// Hồi quy cho lỗi người chơi báo: đồng hồ ghi `Ngày 1 lúc 06h00` mà lời kể mở đầu là
    /// "sương đen đặc quánh", và một cuộc chạy trốn chỉ nhích 06h00 → 06h01. Nguyên nhân
    /// trực tiếp là `format_clock` không có call site nào trong tệp này, nên model viết
    /// cảnh mà không hề biết bây giờ là mấy giờ. Test này khoá cả bốn mảnh: mốc hiện tại,
    /// mốc kết thúc lượt, tên buổi, và dải thời lượng khi Rust không tự mô phỏng được.
    #[test]
    fn system_prompt_states_the_current_clock_and_the_turn_span() {
        use crate::domain::turn_elapsed_band::NARRATIVE_BAND;

        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();

        let fixed = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .with_elapsed_hint(3_600_000)
            .build_offline()
            .unwrap();
        assert!(
            fixed
                .system_prompt
                .contains("Thời điểm hiện tại: Ngày 1 lúc 06h00"),
            "thiếu mốc hiện tại trong prompt:\n{}",
            fixed.system_prompt
        );
        assert!(
            fixed.system_prompt.contains("buổi sáng"),
            "mốc thời gian phải kèm tên buổi để lời kể khớp ánh sáng"
        );
        assert!(
            fixed
                .system_prompt
                .contains("Hết lượt này: Ngày 1 lúc 07h00"),
            "khi Rust biết chính xác thời lượng, prompt phải in mốc kết thúc lượt"
        );

        let banded = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .with_elapsed_hint(NARRATIVE_BAND.default_ms)
            .with_elapsed_band(Some(NARRATIVE_BAND))
            .build_offline()
            .unwrap();
        assert!(
            banded.system_prompt.contains(&NARRATIVE_BAND.describe_vi()),
            "có dải thì prompt phải nêu dải để model tự chọn thời lượng"
        );
        assert!(
            !banded.system_prompt.contains("Hết lượt này: "),
            "có dải thì không được in mốc kết thúc cố định — model sẽ chép nó"
        );
    }

    /// Luật 7 — quyền đề xuất `hp`/`qi`/`stamina` — phải có mặt trong system prompt.
    ///
    /// Đây là hồi quy cho lỗi người dùng báo lần cuối: "thử tự sát trong game thì dù mô tả
    /// có mất máu nhưng thanh trạng thái không thay đổi". Phía Rust đã đúng và có test
    /// (`test_narrative_stat_delta_drops_player_hp`), nhưng model **không bao giờ** đưa
    /// `stat_delta` vào `state_updates` vì không câu nào trong prompt cho phép — mẫu lại
    /// in `"state_updates": []` nên càng khẳng định "luôn để rỗng". Thiếu ba mảnh dưới
    /// đây thì cơ chế `narrative_authority_for` chết lặng và thanh máu đứng yên.
    #[test]
    fn system_prompt_grants_narrative_vital_authority() {
        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .build_offline()
            .unwrap();

        // 1) Luật phải tồn tại và nêu rõ đây là quyền của model.
        assert!(
            ctx.system_prompt.contains("CHỈ SỐ SINH MỆNH"),
            "thiếu luật 7 về thẩm quyền chỉ số sinh mệnh"
        );
        // 2) Hình dạng wire phải dán nguyên văn — model chép mẫu, không suy ra schema.
        assert!(
            ctx.system_prompt.contains("\"type\":\"stat_delta\""),
            "luật 7 thiếu hình dạng wire của `stat_delta`"
        );
        assert!(
            ctx.system_prompt.contains("\"stat\":\"hp\""),
            "luật 7 thiếu ví dụ chỉ số `hp`"
        );
        // 3) Hệ quả nếu bỏ qua: lời kể mất máu mà không có mục tương ứng ⇒ lượt bị trả lại.
        assert!(
            ctx.system_prompt.contains("phải") && ctx.system_prompt.contains("lệch nhau"),
            "luật 7 không nói rõ bỏ sót `stat_delta` làm lời kể và sổ sách lệch nhau"
        );
        // 4) Mẫu schema in `"state_updates":[]` (serde compact) — nhưng ngay cạnh mẫu phải
        //    có câu giải thích rằng rỗng chỉ vì lượt mẫu không đổi chỉ số, không phải luật.
        //    Nếu không, chính mẫu dạy model "luôn để rỗng", đúng cái đã làm thanh máu đứng yên.
        let empty_hint = ctx.system_prompt.matches("\"state_updates\":[]").count();
        assert_eq!(
            empty_hint, 1,
            "mẫu `final_result` chỉ được để `state_updates` rỗng ở đúng một chỗ; \
             chỗ khác sẽ dạy model rằng mảng này luôn rỗng"
        );
        assert!(
            ctx.system_prompt
                .contains("chỉ vì lượt mẫu không đổi chỉ số nào"),
            "mẫu `state_updates: []` phải được giải thích ngay cạnh nó"
        );
    }

    /// System prompt phải mở bằng vai **Thiên Đạo** đối kháng, không phải một game
    /// master trung tính. Thiếu khối này thì model quay lại hành vi trợ lý: người chơi
    /// xin gì được nấy, không rào cản, không cái giá (NHAT-KY 142).
    #[test]
    fn system_prompt_carries_the_heaven_persona() {
        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .build_offline()
            .unwrap();

        assert!(
            ctx.system_prompt.contains("VAI TRÒ: THIÊN ĐẠO"),
            "thiếu khối vai trò Thiên Đạo"
        );
        // Khối vai trò phải đứng trước luật bất biến, để model đọc tính cách trước khi
        // đọc thủ tục JSON.
        let persona = ctx.system_prompt.find("VAI TRÒ: THIÊN ĐẠO").unwrap();
        let rules = ctx.system_prompt.find("LUẬT BẤT BIẾN").unwrap();
        assert!(
            persona < rules,
            "khối vai trò phải đứng trước luật bất biến"
        );
        for needle in [
            "KHÔNG bao giờ để nhân vật chính đạt được",
            "KHÔNG có hành động nào miễn phí",
            "PHẢI đổi cục diện",
        ] {
            assert!(
                ctx.system_prompt.contains(needle),
                "thiếu luật đối kháng '{needle}' trong system prompt"
            );
        }
    }

    // ========================================================================
    // Tri thức truy hồi (RAG) — NHAT-KY 153
    // ========================================================================

    /// Khối tri thức phải nằm **trước** luật ID, và rỗng thì prompt không đổi byte nào.
    /// Ràng buộc thứ hai là điều kiện để mọi test cũ (đường offline) vẫn so sánh đúng.
    #[test]
    fn knowledge_hits_render_before_the_id_rules() {
        use crate::engine::knowledge::{EpistemicStatus, KnowledgeHit, KnowledgeSource};

        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();

        let baseline = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .build_offline()
            .unwrap();
        let with_empty = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .with_knowledge_hits(Vec::new())
            .build_offline()
            .unwrap();
        assert_eq!(
            baseline.system_prompt, with_empty.system_prompt,
            "không có hit thì prompt phải giữ nguyên từng byte"
        );

        let hit = KnowledgeHit {
            source: KnowledgeSource::Document,
            record_id: "doc_1".to_string(),
            revision: 1,
            title: "world/rag/thi_tran.md".to_string(),
            snippet: "Thanh Phong Trấn là một thị trấn nhỏ ở biên giới".to_string(),
            epistemic_status: EpistemicStatus::Fact,
            score: 1.5,
        };
        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .with_knowledge_hits(vec![hit])
            .build_offline()
            .unwrap();

        let block = ctx
            .system_prompt
            .find("TRI THỨC LIÊN QUAN")
            .expect("thiếu khối tri thức truy hồi");
        let rules = ctx.system_prompt.find("QUY TẮC ID").expect("thiếu luật ID");
        assert!(
            block < rules,
            "khối tri thức phải đứng trước luật ID để catalog vẫn ở cuối"
        );
        assert!(ctx.system_prompt.contains("Thanh Phong Trấn"));
    }

    /// `build_from_snapshot` dựng lại builder theo từng trường; quên chép hit thì đường
    /// tái dựng (dùng khi replay) lặng lẽ mất ngữ cảnh RAG.
    #[test]
    fn knowledge_hits_survive_builder_round_trip() {
        use crate::engine::knowledge::{EpistemicStatus, KnowledgeHit, KnowledgeSource};

        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let input = crate::policy::input::validate_and_normalize_input("nhìn quanh", &[], None)
            .expect("validated input");
        let hit = KnowledgeHit {
            source: KnowledgeSource::Event,
            record_id: "evt_1".to_string(),
            revision: 1,
            title: "character_moved".to_string(),
            snippet: "player_1 đi tới loc_cho".to_string(),
            epistemic_status: EpistemicStatus::Fact,
            score: 0.9,
        };
        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .with_knowledge_hits(vec![hit])
            .build_from_snapshot(&snapshot.player_character_id, &input)
            .unwrap();
        assert!(
            ctx.system_prompt.contains("player_1 đi tới loc_cho"),
            "hit bị mất khi dựng lại builder"
        );
    }

    // ========================================================================
    // Lịch sử có lời người chơi (NHAT-KY 142)
    // ========================================================================

    /// DB tối thiểu đủ cho `query_db_history`: lượt, block kể, và lời người chơi.
    fn history_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE turn_commits (
                 turn_id INTEGER PRIMARY KEY,
                 revision_before INTEGER NOT NULL,
                 revision_after INTEGER NOT NULL
             );
             CREATE TABLE narrative_blocks (
                 block_id TEXT NOT NULL,
                 turn_id INTEGER NOT NULL,
                 ordinal INTEGER NOT NULL,
                 kind TEXT NOT NULL,
                 text TEXT NOT NULL,
                 reader_visibility TEXT NOT NULL,
                 epistemic_status TEXT NOT NULL,
                 known_by_entities_json TEXT NOT NULL
             );
             CREATE TABLE messages (
                 message_id TEXT PRIMARY KEY,
                 turn_id INTEGER NOT NULL,
                 role TEXT NOT NULL,
                 content TEXT NOT NULL,
                 created_at TEXT
             );",
        )
        .unwrap();
        conn
    }

    fn seed_history_turn(conn: &Connection, turn: i64, player: &str, narration: &str) {
        conn.execute(
            "INSERT INTO turn_commits (turn_id, revision_before, revision_after)
             VALUES (?1, ?2, ?3);",
            rusqlite::params![turn, turn, turn + 1],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (message_id, turn_id, role, content)
             VALUES (?1, ?2, 'player', ?3);",
            rusqlite::params![format!("msg_{turn}_player"), turn, player],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO narrative_blocks
             (block_id, turn_id, ordinal, kind, text, reader_visibility, epistemic_status,
              known_by_entities_json)
             VALUES (?1, ?2, 0, 'scene', ?3, 'player_scene', 'objective', '[]');",
            rusqlite::params![format!("blk_{turn}"), turn, narration],
        )
        .unwrap();
    }

    /// Lịch sử gửi model phải là **cặp** `user` → `assistant`, không chỉ lời kể.
    ///
    /// Thiếu lời người chơi thì model chỉ thấy văn xuôi liền mạch, không biết hành động
    /// nào sinh ra hậu quả nào, và có xu hướng dựng lại câu chuyện thay vì nối tiếp.
    #[test]
    fn history_interleaves_player_input_with_narration() {
        let conn = history_db();
        seed_history_turn(&conn, 1, "xin chào", "Gió lùa qua khe đá.");
        seed_history_turn(&conn, 2, "Ta bước ra cửa", "Cánh cửa kẽo kẹt mở.");

        let mut snap = sample_snapshot();
        snap.revision = Revision::new(3);
        snap.requested_revision = Revision::new(3);
        let req_id = RequestId::new("req_1").unwrap();
        let ctx = ContextBuilder::new(&snap, &req_id, Revision::new(3))
            .build(&conn)
            .unwrap();

        let history: Vec<&ChatMessage> = ctx
            .messages
            .iter()
            .filter(|m| !matches!(m.role, crate::ai::provider::ChatRole::System))
            .collect();
        assert_eq!(
            history.len(),
            4,
            "mỗi lượt phải đóng góp một cặp user+assistant, đang có {}",
            history.len()
        );
        let roles: Vec<_> = history.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![
                crate::ai::provider::ChatRole::User,
                crate::ai::provider::ChatRole::Assistant,
                crate::ai::provider::ChatRole::User,
                crate::ai::provider::ChatRole::Assistant,
            ],
            "thứ tự phải là user→assistant theo từng lượt"
        );
        assert_eq!(history[0].content.trim(), "xin chào");
        assert!(history[1].content.contains("Gió lùa qua khe đá"));
        assert_eq!(history[2].content.trim(), "Ta bước ra cửa");
        assert!(history[3].content.contains("Cánh cửa kẽo kẹt"));
    }

    /// Lượt không có lời người chơi (do hệ thống sinh) vẫn phải vào lịch sử, chỉ là
    /// không có dòng `user` — không được làm rơi cả lượt kể.
    #[test]
    fn history_keeps_narration_when_turn_has_no_player_message() {
        let conn = history_db();
        conn.execute(
            "INSERT INTO turn_commits (turn_id, revision_before, revision_after)
             VALUES (1, 1, 2);",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO narrative_blocks
             (block_id, turn_id, ordinal, kind, text, reader_visibility, epistemic_status,
              known_by_entities_json)
             VALUES ('blk_1', 1, 0, 'scene', 'Mở đầu do hệ thống dựng.', 'player_scene',
                     'objective', '[]');",
            [],
        )
        .unwrap();

        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(2))
            .build(&conn)
            .unwrap();

        let history: Vec<&ChatMessage> = ctx
            .messages
            .iter()
            .filter(|m| !matches!(m.role, crate::ai::provider::ChatRole::System))
            .collect();
        assert_eq!(history.len(), 1, "lượt không lời phải có đúng một message");
        assert_eq!(history[0].role, crate::ai::provider::ChatRole::Assistant);
        assert!(history[0].content.contains("Mở đầu do hệ thống dựng"));
    }

    /// Ngân sách token cắt **nguyên cặp** lượt, không để lại lời kể mồ côi.
    #[test]
    fn budget_truncation_never_splits_a_turn() {
        let mut history: Vec<(u64, ChatMessage)> = Vec::new();
        for turn in 1..=3u64 {
            history.push((
                turn,
                ChatMessage::user(format!("lượt {turn} người chơi gõ một câu khá dài")),
            ));
            history.push((
                turn,
                ChatMessage::assistant(format!("lượt {turn} Thiên Đạo kể lại khá dài")),
            ));
        }
        // Ngân sách đủ cho một lượt nhưng không đủ hai: cắt phải rơi đúng ranh giới lượt.
        let one_turn = TokenBudgetCalculator::estimate_tokens_vietnamese(
            "lượt 3 người chơi gõ một câu khá dài",
        ) + TokenBudgetCalculator::estimate_tokens_vietnamese(
            "lượt 3 Thiên Đạo kể lại khá dài",
        );
        let (kept, truncated, earliest) = history.truncate_to_budget(one_turn);
        assert!(truncated, "ngân sách hẹp mà không báo cắt");
        assert_eq!(earliest, Some(3), "lượt giữ lại sớm nhất phải là lượt 3");
        assert_eq!(
            kept.len(),
            2,
            "cắt giữa cặp lượt: còn {} message",
            kept.len()
        );
        assert_eq!(kept[0].role, crate::ai::provider::ChatRole::User);
        assert_eq!(kept[1].role, crate::ai::provider::ChatRole::Assistant);
        assert!(kept[0].content.contains("lượt 3"));
    }

    // ========================================================================
    // F3 — khối Túi đồ / Cửa hàng
    // ========================================================================

    /// Prompt phải cho model thấy tên thật, số lượng, số dư và giá — nếu chỉ có ID trần
    /// thì model bịa ra món khác hoặc tự đặt giá, khiến bản kể lệch với commit tất định.
    #[test]
    fn inventory_and_shop_block_shows_names_quantities_and_prices() {
        use crate::domain::ids::{ItemDefId, LocationId};
        use crate::domain::item::{ItemCatalog, ItemCategory, ShopOffer};

        let mut snapshot = sample_snapshot();
        let pill = ItemDefId::new("item_hoi_linh_dan").unwrap();
        snapshot.inventory.insert(pill.clone(), 3);
        snapshot.wallet.insert("linh_thach".to_string(), 120);

        let catalog = ItemCatalog::tu_tien_default();
        assert!(
            catalog.definitions.contains_key(&pill),
            "fixture phải có đan hồi linh khí"
        );

        let here = LocationId::new("loc_outer_gate").unwrap();
        let player_id = snapshot.player_character_id.clone();
        let offers = vec![
            ShopOffer {
                offer_id: "offer_test_buy".to_string(),
                location_id: here.clone(),
                seller_id: player_id.clone(),
                item_def_id: pill.clone(),
                unit_price: 30,
                stock: 7,
                is_sell_to_player: true,
            },
            ShopOffer {
                offer_id: "offer_test_sell".to_string(),
                location_id: here,
                seller_id: player_id,
                item_def_id: pill.clone(),
                unit_price: 9,
                stock: 0,
                is_sell_to_player: false,
            },
        ];

        let req_id = RequestId::new("req_1").unwrap();
        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .with_catalog_and_offers(catalog.clone(), offers)
            .build_offline()
            .unwrap();
        let prompt = &ctx.system_prompt;

        assert!(prompt.contains("TÚI ĐỒ VÀ CỬA HÀNG"), "thiếu khối túi đồ");
        assert!(
            prompt.contains("Linh thạch 120"),
            "thiếu số dư tiền: {prompt}"
        );
        let pill_name = &catalog.definitions[&pill].name;
        assert!(prompt.contains(pill_name), "thiếu tên vật phẩm trong túi");
        assert!(
            prompt.contains(&format!("×{}", 3)),
            "thiếu số lượng vật phẩm"
        );
        assert!(
            prompt.contains("BÁN"),
            "thiếu offer cửa hàng bán cho người chơi"
        );
        assert!(prompt.contains("THU MUA"), "thiếu offer thu mua");
        assert!(prompt.contains("giá 30 Linh thạch"), "sai giá bán");
        assert!(prompt.contains("giá 9 Linh thạch"), "sai giá thu mua");
        assert_eq!(
            catalog.definitions[&pill].category,
            ItemCategory::Consumable
        );
    }

    /// Snapshot rỗng (mọi test cũ) phải không sinh thêm byte nào: nếu khối này tự in
    /// "túi trống" vô điều kiện thì mọi fixture so sánh prompt sẽ vỡ.
    #[test]
    fn inventory_and_shop_block_is_absent_when_empty() {
        let snapshot = sample_snapshot();
        let req_id = RequestId::new("req_1").unwrap();
        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .build_offline()
            .unwrap();
        assert!(
            !ctx.system_prompt.contains("TÚI ĐỒ VÀ CỬA HÀNG"),
            "snapshot không có gì mà vẫn in khối túi đồ"
        );
    }

    /// Offer ở địa điểm khác đã bị tầng gọi lọc; builder chỉ in cái nhận được, và khi
    /// danh sách rỗng nhưng có túi đồ thì phải nói rõ "không ai mua bán" thay vì bỏ im.
    #[test]
    fn inventory_block_reports_no_shop_when_offer_list_is_empty() {
        use crate::domain::ids::ItemDefId;

        let mut snapshot = sample_snapshot();
        snapshot
            .inventory
            .insert(ItemDefId::new("item_hoi_linh_dan").unwrap(), 1);

        let req_id = RequestId::new("req_1").unwrap();
        let ctx = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .with_catalog_and_offers(crate::domain::item::ItemCatalog::tu_tien_default(), vec![])
            .build_offline()
            .unwrap();
        assert!(ctx.system_prompt.contains("TÚI ĐỒ VÀ CỬA HÀNG"));
        assert!(
            ctx.system_prompt.contains("không có ai mua bán"),
            "thiếu câu báo không có cửa hàng"
        );
    }

    /// `build_from_snapshot` chép tay từng trường; quên chép catalog/offer thì đường
    /// tái dựng lặng lẽ mất khối túi đồ.
    #[test]
    fn catalog_and_offers_survive_builder_round_trip() {
        use crate::domain::ids::{ItemDefId, LocationId};
        use crate::domain::item::ShopOffer;

        let mut snapshot = sample_snapshot();
        snapshot
            .inventory
            .insert(ItemDefId::new("item_hoi_linh_dan").unwrap(), 2);

        let req_id = RequestId::new("req_1").unwrap();
        let offers = vec![ShopOffer {
            offer_id: "offer_round_trip".to_string(),
            location_id: LocationId::new("loc_outer_gate").unwrap(),
            seller_id: snapshot.player_character_id.clone(),
            item_def_id: ItemDefId::new("item_hoi_linh_dan").unwrap(),
            unit_price: 30,
            stock: 7,
            is_sell_to_player: true,
        }];
        let builder = ContextBuilder::new(&snapshot, &req_id, Revision::new(1))
            .with_catalog_and_offers(crate::domain::item::ItemCatalog::tu_tien_default(), offers);

        let input =
            crate::policy::input::validate_and_normalize_input("nhìn quanh", &[], None).unwrap();
        let rebuilt = builder
            .build_from_snapshot(&snapshot.player_character_id.clone(), &input)
            .unwrap();
        assert!(rebuilt.system_prompt.contains("TÚI ĐỒ VÀ CỬA HÀNG"));
        assert!(rebuilt.system_prompt.contains("offer_round_trip"));
    }
}
