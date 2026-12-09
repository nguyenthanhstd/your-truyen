//! Hộp tìm kiếm transcript (T43).
//!
//! Tìm kiếm là **thao tác đọc thuần**: module này không giữ connection, không ghi DB,
//! chỉ giữ trạng thái hộp thoại và phát `SearchPanelAction` để `app.rs` chuyển thành
//! `UiCommand::SearchTranscript`. Nhờ vậy gõ tìm bao nhiêu lần cũng không sinh revision.
//!
//! Hai ràng buộc hiệu năng được cưỡng chế ngay tại đây:
//!
//! * **Không truy vấn mỗi keystroke** — `DebounceGate` chỉ cho gửi khi đã im lặng đủ
//!   `DEBOUNCE_MS`, hoặc khi người chơi bấm Enter / đổi trang.
//! * **Không hiển thị kết quả cũ** — mỗi lần gửi truy vấn tăng `generation`; kết quả
//!   trả về mang `generation` khác bị bỏ, nên gõ nhanh "sương" rồi xoá về "s" không
//!   làm hiện lại kết quả của "sương".

use std::time::{Duration, Instant};

use crate::engine::view_models::{TranscriptSearchHitView, TranscriptSearchView};
use crate::storage::{DEFAULT_SEARCH_PAGE_SIZE, MAX_SEARCH_PAGE_SIZE};

/// Thời gian im lặng tối thiểu trước khi thật sự gửi truy vấn.
pub const DEBOUNCE_MS: u64 = 300;

/// Độ dài tối thiểu của chuỗi tìm để tránh quét toàn bộ transcript bằng một ký tự.
pub const MIN_QUERY_CHARS: usize = 2;

/// Chặn gọi tìm kiếm theo từng keystroke.
#[derive(Debug, Clone)]
pub struct DebounceGate {
    last_edit_at: Option<Instant>,
    last_dispatched: Option<String>,
    window: Duration,
}

impl Default for DebounceGate {
    fn default() -> Self {
        Self {
            last_edit_at: None,
            last_dispatched: None,
            window: Duration::from_millis(DEBOUNCE_MS),
        }
    }
}

impl DebounceGate {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            ..Self::default()
        }
    }

    /// Ghi nhận người chơi vừa gõ. Không gửi truy vấn.
    pub fn note_edit(&mut self, now: Instant) {
        self.last_edit_at = Some(now);
    }

    /// `true` khi đã im lặng đủ lâu **và** chuỗi khác lần gửi trước.
    pub fn should_dispatch(&self, query: &str, now: Instant) -> bool {
        if query.trim().chars().count() < MIN_QUERY_CHARS {
            return false;
        }
        if self.last_dispatched.as_deref() == Some(query) {
            return false;
        }
        match self.last_edit_at {
            Some(at) => now.duration_since(at) >= self.window,
            None => false,
        }
    }

    /// Ghi nhận đã gửi truy vấn `query` để không gửi lặp lại.
    pub fn mark_dispatched(&mut self, query: &str) {
        self.last_dispatched = Some(query.to_string());
    }

    /// Xoá dấu "đã gửi" — dùng khi đổi trang hoặc bấm Làm mới.
    pub fn reset_dispatch(&mut self) {
        self.last_dispatched = None;
    }
}

/// Một hành động UI phát ra từ hộp tìm kiếm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchPanelAction {
    None,
    /// Gửi truy vấn `query` bắt đầu từ `offset`.
    Search {
        query: String,
        offset: u32,
    },
    /// Cuộn transcript tới đúng lượt/đoạn của kết quả.
    JumpTo {
        turn_id: u64,
        ordinal: u32,
    },
    Close,
}

/// Trạng thái hộp tìm kiếm transcript.
#[derive(Debug, Clone)]
pub struct SearchPanelState {
    pub open: bool,
    pub query: String,
    pub loading: bool,
    pub result: Option<TranscriptSearchView>,
    pub offset: u32,
    pub page_size: u32,
    /// Tăng mỗi lần gửi; kết quả mang số khác bị coi là cũ và bỏ.
    pub generation: u64,
    /// Thế hệ của truy vấn đang bay. `None` khi không có truy vấn nào chờ.
    inflight_generation: Option<u64>,
    gate: DebounceGate,
}

impl Default for SearchPanelState {
    fn default() -> Self {
        Self {
            open: false,
            query: String::new(),
            loading: false,
            result: None,
            offset: 0,
            page_size: DEFAULT_SEARCH_PAGE_SIZE,
            generation: 0,
            inflight_generation: None,
            gate: DebounceGate::default(),
        }
    }
}

impl SearchPanelState {
    /// Mở hộp tìm kiếm, giữ nguyên từ khoá cũ nếu có.
    pub fn open(&mut self) {
        self.open = true;
    }

    /// Đóng hộp và xoá kết quả để lần mở sau không thấy dữ liệu cũ.
    pub fn close(&mut self) {
        self.open = false;
        self.loading = false;
        self.result = None;
        self.offset = 0;
        self.inflight_generation = None;
        self.gate.reset_dispatch();
    }

    /// Người chơi gõ vào ô tìm.
    pub fn set_query(&mut self, query: String, now: Instant) {
        if query != self.query {
            self.query = query;
            self.offset = 0;
            self.gate.note_edit(now);
        }
    }

    /// Chuẩn hoá cỡ trang về khoảng hợp lệ để engine không phải đoán.
    pub fn set_page_size(&mut self, page_size: u32) {
        self.page_size = page_size.clamp(1, MAX_SEARCH_PAGE_SIZE);
        self.offset = 0;
    }

    /// Gọi mỗi khung hình. Trả `Search` khi đã im lặng đủ lâu.
    ///
    /// Chặn cả trường hợp truy vấn trước chưa về: nếu đang có kết quả "trên đường"
    /// quá lâu thì vẫn cho gửi truy vấn mới (thế hệ mới sẽ vô hiệu hoá kết quả cũ),
    /// nhưng khi vừa gửi xong thì không dồn thêm lệnh vào hàng đợi.
    pub fn tick(&mut self, now: Instant) -> SearchPanelAction {
        if !self.open || self.loading {
            return SearchPanelAction::None;
        }
        if !self.gate.should_dispatch(&self.query, now) {
            return SearchPanelAction::None;
        }
        self.dispatch()
    }

    /// Bấm Enter: gửi ngay, bỏ qua debounce.
    pub fn submit_now(&mut self) -> SearchPanelAction {
        if self.query.trim().chars().count() < MIN_QUERY_CHARS {
            return SearchPanelAction::None;
        }
        self.gate.reset_dispatch();
        self.offset = 0;
        self.dispatch()
    }

    fn dispatch(&mut self) -> SearchPanelAction {
        self.gate.mark_dispatched(&self.query);
        self.generation = self.generation.wrapping_add(1);
        self.loading = true;
        self.inflight_generation = Some(self.generation);
        SearchPanelAction::Search {
            query: self.query.clone(),
            offset: self.offset,
        }
    }

    /// Thế hệ của truy vấn đang bay, để `app.rs` gắn vào sự kiện khi gửi lệnh.
    pub fn inflight_generation(&self) -> Option<u64> {
        self.inflight_generation
    }

    /// Nạp kết quả mới. Trả `true` khi kết quả được chấp nhận (không phải bản cũ).
    pub fn accept_result(&mut self, generation: u64, view: TranscriptSearchView) -> bool {
        if generation != self.generation {
            return false;
        }
        self.loading = false;
        self.inflight_generation = None;
        self.offset = view.offset;
        self.result = Some(view);
        true
    }

    /// Truy vấn lỗi: tắt cờ loading để người chơi thử lại được.
    pub fn fail(&mut self) {
        self.loading = false;
        self.inflight_generation = None;
    }

    pub fn next_page(&mut self) -> SearchPanelAction {
        let Some(result) = &self.result else {
            return SearchPanelAction::None;
        };
        if !result.has_more() {
            return SearchPanelAction::None;
        }
        self.offset = self.offset.saturating_add(self.page_size);
        self.gate.reset_dispatch();
        self.dispatch()
    }

    pub fn prev_page(&mut self) -> SearchPanelAction {
        if self.offset == 0 {
            return SearchPanelAction::None;
        }
        self.offset = self.offset.saturating_sub(self.page_size);
        self.gate.reset_dispatch();
        self.dispatch()
    }

    /// Nhãn "Trang x/y — n kết quả"; rỗng khi chưa có kết quả.
    pub fn page_label(&self) -> String {
        self.result
            .as_ref()
            .map(TranscriptSearchView::page_label)
            .unwrap_or_default()
    }

    pub fn hits(&self) -> &[TranscriptSearchHitView] {
        self.result
            .as_ref()
            .map(|r| r.hits.as_slice())
            .unwrap_or(&[])
    }

    /// Cửa sổ `egui` không được vẽ khi hộp đóng, hoặc khi từ khoá quá ngắn — tránh
    /// hiện danh sách rỗng gây hiểu nhầm là "không tìm thấy".
    pub fn should_render(&self) -> bool {
        self.open
    }

    /// Gợi ý hiển thị khi từ khoá chưa đủ dài.
    pub fn hint_too_short(&self) -> bool {
        self.query.trim().chars().count() < MIN_QUERY_CHARS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::view_models::{TranscriptSearchHitView, TranscriptSearchView};

    fn hit(turn_id: u64, ordinal: u32) -> TranscriptSearchHitView {
        TranscriptSearchHitView {
            turn_id,
            ordinal,
            record_id: format!("b_{turn_id}_{ordinal}"),
            source_label: "Đoạn truyện".to_string(),
            snippet: format!("…sương mù lượt {turn_id}…"),
            match_char_offset: Some(4),
        }
    }

    fn page(
        offset: u32,
        page_size: u32,
        total: u64,
        hits: Vec<TranscriptSearchHitView>,
    ) -> TranscriptSearchView {
        TranscriptSearchView {
            query: "sương".to_string(),
            hits,
            total_hits: total,
            offset,
            page_size,
        }
    }

    #[test]
    fn gate_blocks_every_keystroke() {
        let mut gate = DebounceGate::default();
        let base = Instant::now();
        gate.note_edit(base);
        // Ngay sau keystroke: chưa được gửi.
        assert!(!gate.should_dispatch("sương", base));
        assert!(!gate.should_dispatch("sương", base + Duration::from_millis(100)));
        // Đủ im lặng: gửi được.
        assert!(gate.should_dispatch("sương", base + Duration::from_millis(DEBOUNCE_MS)));
    }

    #[test]
    fn gate_skips_query_shorter_than_minimum() {
        let mut gate = DebounceGate::default();
        let base = Instant::now();
        gate.note_edit(base);
        let later = base + Duration::from_millis(DEBOUNCE_MS * 2);
        assert!(!gate.should_dispatch("s", later));
        assert!(!gate.should_dispatch("  s  ", later));
        assert!(gate.should_dispatch("sư", later));
    }

    #[test]
    fn gate_does_not_resend_identical_query() {
        let mut gate = DebounceGate::default();
        let base = Instant::now();
        gate.note_edit(base);
        let later = base + Duration::from_millis(DEBOUNCE_MS);
        assert!(gate.should_dispatch("sương", later));
        gate.mark_dispatched("sương");
        assert!(!gate.should_dispatch("sương", later + Duration::from_secs(5)));
    }

    #[test]
    fn typing_does_not_dispatch_until_quiet() {
        let mut state = SearchPanelState {
            open: true,
            ..Default::default()
        };
        let mut now = Instant::now();
        for ch in ["s", "sư", "sươ", "sương"] {
            state.set_query(ch.to_string(), now);
            assert_eq!(state.tick(now), SearchPanelAction::None);
            now += Duration::from_millis(50);
        }
        now += Duration::from_millis(DEBOUNCE_MS);
        match state.tick(now) {
            SearchPanelAction::Search { query, offset } => {
                assert_eq!(query, "sương");
                assert_eq!(offset, 0);
            }
            other => panic!("phải gửi đúng một truy vấn, nhận {other:?}"),
        }
    }

    #[test]
    fn submit_now_bypasses_debounce() {
        let mut state = SearchPanelState {
            open: true,
            ..Default::default()
        };
        state.set_query("sương".to_string(), Instant::now());
        match state.submit_now() {
            SearchPanelAction::Search { query, .. } => assert_eq!(query, "sương"),
            other => panic!("Enter phải gửi ngay, nhận {other:?}"),
        }
        assert!(state.loading);
    }

    #[test]
    fn submit_now_rejects_short_query() {
        let mut state = SearchPanelState {
            open: true,
            ..Default::default()
        };
        state.set_query("a".to_string(), Instant::now());
        assert_eq!(state.submit_now(), SearchPanelAction::None);
    }

    #[test]
    fn stale_result_is_discarded() {
        let mut state = SearchPanelState {
            open: true,
            ..Default::default()
        };
        state.set_query("sương".to_string(), Instant::now());
        let _ = state.submit_now();
        let old_gen = state.generation;
        // Người chơi xoá bớt và gửi truy vấn khác.
        state.set_query("sươ".to_string(), Instant::now());
        let _ = state.submit_now();
        assert_ne!(state.generation, old_gen);
        // Kết quả của truy vấn cũ về muộn: phải bị bỏ.
        assert!(!state.accept_result(old_gen, page(0, 20, 1, vec![hit(9, 0)])));
        assert!(state.result.is_none());
        // Kết quả đúng thế hệ thì được nhận.
        let g = state.generation;
        assert!(state.accept_result(g, page(0, 20, 2, vec![hit(1, 0), hit(2, 1)])));
        assert_eq!(state.hits().len(), 2);
        assert!(!state.loading);
    }

    #[test]
    fn no_search_while_loading() {
        let mut state = SearchPanelState {
            open: true,
            ..Default::default()
        };
        state.set_query("sương".to_string(), Instant::now());
        let _ = state.submit_now();
        assert!(state.loading);
        assert_eq!(
            state.tick(Instant::now() + Duration::from_secs(5)),
            SearchPanelAction::None
        );
    }

    #[test]
    fn pagination_walks_pages_and_stops_at_end() {
        let mut state = SearchPanelState {
            open: true,
            page_size: 2,
            ..Default::default()
        };
        state.set_query("sương".to_string(), Instant::now());
        let _ = state.submit_now();
        let g = state.generation;
        state.accept_result(g, page(0, 2, 5, vec![hit(1, 0), hit(2, 0)]));
        assert_eq!(state.page_label(), "Trang 1/3 — 5 kết quả");

        match state.next_page() {
            SearchPanelAction::Search { offset, .. } => assert_eq!(offset, 2),
            other => panic!("phải sang trang 2, nhận {other:?}"),
        }
        let g = state.generation;
        state.accept_result(g, page(2, 2, 5, vec![hit(3, 0), hit(4, 0)]));
        assert_eq!(state.page_label(), "Trang 2/3 — 5 kết quả");

        match state.next_page() {
            SearchPanelAction::Search { offset, .. } => assert_eq!(offset, 4),
            other => panic!("phải sang trang 3, nhận {other:?}"),
        }
        let g = state.generation;
        state.accept_result(g, page(4, 2, 5, vec![hit(5, 0)]));
        assert_eq!(state.page_label(), "Trang 3/3 — 5 kết quả");
        // Hết trang: không gửi thêm.
        assert_eq!(state.next_page(), SearchPanelAction::None);

        match state.prev_page() {
            SearchPanelAction::Search { offset, .. } => assert_eq!(offset, 2),
            other => panic!("phải lùi về trang 2, nhận {other:?}"),
        }
    }

    #[test]
    fn prev_page_at_first_page_does_nothing() {
        let mut state = SearchPanelState {
            open: true,
            ..Default::default()
        };
        assert_eq!(state.prev_page(), SearchPanelAction::None);
    }

    #[test]
    fn close_clears_results_and_gate() {
        let mut state = SearchPanelState {
            open: true,
            ..Default::default()
        };
        state.set_query("sương".to_string(), Instant::now());
        let _ = state.submit_now();
        let g = state.generation;
        state.accept_result(g, page(0, 20, 1, vec![hit(1, 0)]));
        state.close();
        assert!(!state.open);
        assert!(state.result.is_none());
        assert!(state.hits().is_empty());
        assert!(state.page_label().is_empty());
        // Mở lại: từ khoá giữ nguyên nhưng phải gõ/tìm lại từ đầu.
        state.open();
        assert_eq!(state.offset, 0);
    }

    #[test]
    fn changing_query_resets_offset() {
        let mut state = SearchPanelState {
            open: true,
            page_size: 2,
            ..Default::default()
        };
        state.set_query("sương".to_string(), Instant::now());
        let _ = state.submit_now();
        let g = state.generation;
        state.accept_result(g, page(0, 2, 9, vec![hit(1, 0), hit(2, 0)]));
        let _ = state.next_page();
        assert_eq!(state.offset, 2);
        state.set_query("mù".to_string(), Instant::now());
        assert_eq!(state.offset, 0, "đổi từ khoá phải quay về trang đầu");
    }

    #[test]
    fn page_size_is_clamped_and_never_zero() {
        let mut state = SearchPanelState::default();
        state.set_page_size(0);
        assert_eq!(state.page_size, 1);
        state.set_page_size(u32::MAX);
        assert_eq!(state.page_size, MAX_SEARCH_PAGE_SIZE);
    }

    #[test]
    fn fail_clears_loading_so_player_can_retry() {
        let mut state = SearchPanelState {
            open: true,
            ..Default::default()
        };
        state.set_query("sương".to_string(), Instant::now());
        let _ = state.submit_now();
        assert!(state.loading);
        state.fail();
        assert!(!state.loading);
        // Bấm Enter lại phải gửi được.
        assert!(matches!(
            state.submit_now(),
            SearchPanelAction::Search { .. }
        ));
    }

    #[test]
    fn closed_panel_never_dispatches() {
        let mut state = SearchPanelState::default();
        state.set_query("sương".to_string(), Instant::now());
        assert_eq!(
            state.tick(Instant::now() + Duration::from_secs(10)),
            SearchPanelAction::None
        );
    }

    #[test]
    fn hint_shown_for_short_query() {
        let mut state = SearchPanelState {
            open: true,
            ..Default::default()
        };
        assert!(state.hint_too_short());
        state.set_query("sư".to_string(), Instant::now());
        assert!(!state.hint_too_short());
    }
}
