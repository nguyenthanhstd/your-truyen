use std::sync::Arc;
use std::time::SystemTime;

use egui::{CentralPanel, Panel, ViewportCommand};

use crate::domain::ids::{RequestId, Revision, SaveId};
use crate::engine::commands::UiCommand;
use crate::engine::coordinator::CoordinatorBackend;
use crate::engine::events::{EngineEnvelope, TurnPhase, UiEvent};
use crate::engine::view_models::{AppViewModel, AuxiliaryResultView, ProgressLogEntryView};
use crate::platform::appearance::{AppearanceService, FontSlotsConfig, ThemeChoice};
use crate::platform::dialogs::FileDialogs;
use crate::platform::external_links::open_external_url;
use crate::platform::live_provider;
use crate::platform::paths::AppPaths;
use crate::platform::preferences::{
    LocalPreferences, load_local_preferences, preferences_path_for_paths, save_local_preferences,
};
use crate::platform::updater::{UpdateCheckJob, UpdateCheckRequest, build_default_checker};
use crate::storage::user_notes_store::{Bookmark, MysteryClue, MysteryQuestion};
use crate::ui::about_dialog::{AboutDialogAction, AboutDialogState};
use crate::ui::bookmarks_panel::{
    BookmarksPanelAction, BookmarksPanelState, render_bookmarks_panel,
};
use crate::ui::branch_tree_view::{
    BranchRow, BranchTreeAction, BranchTreeState, build_branch_forest, render_branch_tree,
};
use crate::ui::bridge::{EguiWaker, UiBridge};
use crate::ui::chat_transcript::{TranscriptAction, TranscriptPaging};
use crate::ui::composer::{ComposerOutputAction, ComposerState};
use crate::ui::editor_history::{
    ComposerSnapshot, EditCapabilities, FocusedEditorKind, compute_edit_capabilities,
};
use crate::ui::layout::{LayoutState, render_workspace_layout};
use crate::ui::menus::{MenuAction, render_menu_bar as render_app_menu_bar};
use crate::ui::misread_report_dialog::{
    MisreadReportAction, MisreadReportState, render_misread_report_dialog,
};
use crate::ui::mystery_notebook_window::{
    ClaimLink, MysteryNotebookAction, MysteryNotebookState, render_mystery_notebook,
};
use crate::ui::plan_approval_modal::{
    PendingPlanDecision, PendingPlanPrompt, PlanApprovalModalState, render_plan_approval_modal,
};
use crate::ui::presets::{LayoutPresetId, preset_choice_of, preset_id_from_choice};
use crate::ui::progress_panel::{ProgressPanelAction, ProgressPanelState};
use crate::ui::recap_card::{RecapCardAction, RecapCardState, render_recap_card};
use crate::ui::roster_window::{RosterAction, RosterRow, RosterWindowState, render_roster_window};
use crate::ui::saves_view::{SavesAction, SavesViewState, render_saves_panel};
use crate::ui::search_panel::{SearchPanelAction, SearchPanelState};
use crate::ui::settings_window::{
    SettingsAction, SettingsTab, SettingsWindowState, render_settings_window,
};
use crate::ui::update_dialog::{UpdateDialogAction, UpdateDialogState};
use crate::ui::world_setup_view::{WorldSetupAction, WorldSetupView, render_world_setup_view};

/// Trần ký tự của thẻ tóm tắt cuối lượt — đủ để nhắc lại mạch truyện mà không
/// chiếm hết panel ghi chú.
const RECAP_MAX_CHARS: usize = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveScreen {
    Playing,
    WorldSetup,
}

/// Nội dung hộp nhập tên của lệnh "Nhân bản…" (menu Tệp).
///
/// Widget thật nằm ở [`crate::ui::clone_prompt`] để kiểm thử được headless và để ô nhập
/// có `Id` cố định — thiếu id ổn định thì Enter rơi vào hư không (NHAT-KY 125).
type CloneSavePrompt = crate::ui::clone_prompt::ClonePromptState;

pub struct YourTruyenApp {
    bridge: UiBridge,
    active_screen: ActiveScreen,
    active_save_id: SaveId,
    active_request_id: Option<RequestId>,
    expected_base_revision: Revision,
    view_model: AppViewModel,
    world_setup: WorldSetupView,
    composer: ComposerState,
    layout: LayoutState,
    appearance: AppearanceService,
    font_config: FontSlotsConfig,
    theme: ThemeChoice,
    focus: FocusedEditorKind,
    last_editable_focus: FocusedEditorKind,
    menu_popup_active: bool,
    shutdown_dispatched: bool,
    /// `true` khi người chơi chưa có bản lưu nào: mở ngay màn tạo thế giới.
    awaiting_world_setup: bool,
    /// Trạng thái panel danh sách bản lưu (T35).
    saves_view: SavesViewState,
    /// `true` khi panel bản lưu đang mở.
    saves_panel_open: bool,
    /// Trạng thái phân trang transcript (T35).
    transcript_paging: TranscriptPaging,
    /// Hộp tìm kiếm transcript (T43).
    search_panel: SearchPanelState,
    /// Log tiến trình theo lượt + preview bản nháp (T48).
    progress: ProgressPanelState,
    /// Hộp nhập tên cho lệnh "Nhân bản…" (menu Tệp); `None` khi đóng.
    clone_prompt: Option<CloneSavePrompt>,
    /// Hộp thoại duyệt kế hoạch phối hợp (T75).
    plan_approval: PlanApprovalModalState,
    /// Generation của lượt đang chờ duyệt kế hoạch — cần để quyết định duyệt khớp lượt.
    plan_approval_generation: u64,
    /// Cài đặt giao diện/AI/độ khó/hồ sơ nhân vật (T45/T51/T53).
    settings: SettingsWindowState,
    /// Tuỳ chọn cục bộ đang áp dụng — nguồn sự thật cho `settings`.
    preferences: LocalPreferences,
    /// Hộp Giới thiệu tác giả (T69).
    about: AboutDialogState,
    /// Hộp kiểm tra cập nhật (T69 — chỉ thông báo, không tự tải).
    update_dialog: UpdateDialogState,
    /// Job kiểm tra cập nhật đang chạy nền.
    update_job: Option<UpdateCheckJob>,
    /// Sổ quan hệ (T64).
    roster: RosterWindowState,
    /// Cây nhánh bản lưu (T55).
    branch_tree: BranchTreeState,
    /// Sổ tay bí ẩn (T72).
    mystery_notebook: MysteryNotebookState,
    /// Panel dấu trang (T71).
    bookmarks: BookmarksPanelState,
    /// Hộp báo AI đọc sai (T74).
    misread_report: MisreadReportState,
    /// Thẻ nhắc lại chuyện cũ (T73).
    recap_card: RecapCardState,
    /// `true` khi panel dấu trang/thẻ recap đang bật.
    notes_windows_open: bool,
    /// Hộp chọn tệp gốc (T52 — `.plan/24` dòng 135).
    file_dialogs: FileDialogs,
    /// `true` khi panel cây nhánh đang mở.
    branch_tree_open: bool,
    /// Dấu trang của bản lưu đang mở (T71), đọc lại khi đổi save.
    bookmarks_cache: Vec<Bookmark>,
    /// Câu hỏi bí ẩn của bản lưu đang mở (T72).
    mystery_questions: Vec<MysteryQuestion>,
    /// Manh mối của câu hỏi đang chọn trong sổ tay (T72).
    mystery_clues: Vec<MysteryClue>,
    /// Liên kết claim hiển thị badge xác minh trong sổ tay (T72).
    claim_links: Vec<ClaimLink>,
    /// Bản lưu mà các cache ở trên thuộc về — `None` nghĩa là chưa nạp.
    notes_cache_save: Option<String>,
}

/// Liệt kê các bản lưu đã có trên đĩa (thư mục có `world.sqlite`), **mới nhất trước**.
///
/// Trước đây danh sách sắp theo tên `save_id` (UUID ngẫu nhiên), nên lần khởi động sau
/// ứng dụng mở lại một bản lưu cũ bất kỳ — người chơi vừa tạo thế giới với tên mới lại
/// thấy nhân vật cũ ("Lâm Phong") và tưởng đổi tên không có tác dụng.
fn existing_save_ids(paths: &AppPaths) -> Vec<SaveId> {
    let Ok(entries) = std::fs::read_dir(paths.saves_dir()) else {
        return Vec::new();
    };
    let mut found: Vec<(SystemTime, SaveId)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let db = e.path().join("world.sqlite");
            if !db.is_file() {
                return None;
            }
            let modified = std::fs::metadata(&db)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            let id = e.file_name().to_str().and_then(|n| SaveId::new(n).ok())?;
            Some((modified, id))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.as_str().cmp(b.1.as_str())));
    found.into_iter().map(|(_, id)| id).collect()
}

impl YourTruyenApp {
    pub fn from_bridge(bridge: UiBridge) -> Self {
        let default_save = SaveId::new("save_demo_001").expect("valid static save id");
        Self {
            bridge,
            active_screen: ActiveScreen::Playing,
            active_save_id: default_save,
            active_request_id: None,
            expected_base_revision: Revision::INITIAL,
            view_model: AppViewModel::default(),
            world_setup: WorldSetupView::default(),
            composer: ComposerState::default(),
            layout: LayoutState::default(),
            appearance: AppearanceService::new(),
            font_config: FontSlotsConfig::default(),
            theme: ThemeChoice::System,
            focus: FocusedEditorKind::None,
            last_editable_focus: FocusedEditorKind::None,
            menu_popup_active: false,
            shutdown_dispatched: false,
            awaiting_world_setup: false,
            saves_view: SavesViewState::default(),
            saves_panel_open: false,
            transcript_paging: TranscriptPaging::default(),
            search_panel: SearchPanelState::default(),
            progress: ProgressPanelState::default(),
            clone_prompt: None,
            plan_approval: PlanApprovalModalState::new(),
            plan_approval_generation: 0,
            settings: SettingsWindowState::new(),
            preferences: LocalPreferences::default(),
            about: AboutDialogState::new(),
            update_dialog: UpdateDialogState::new(),
            update_job: None,
            roster: RosterWindowState::new(),
            branch_tree: BranchTreeState::new(),
            mystery_notebook: MysteryNotebookState::new(),
            bookmarks: BookmarksPanelState::new("save_demo_001"),
            misread_report: MisreadReportState::default(),
            recap_card: RecapCardState::default(),
            notes_windows_open: false,
            file_dialogs: FileDialogs::native(),
            branch_tree_open: false,
            bookmarks_cache: Vec::new(),
            mystery_questions: Vec::new(),
            mystery_clues: Vec::new(),
            claim_links: Vec::new(),
            notes_cache_save: None,
        }
    }

    /// Khởi động bản thật: đọc `providers.toml`, dựng adapter OpenAI-compatible và nối
    /// backend SQLite. Thiếu cấu hình thì dùng provider báo lỗi rõ ràng (không bịa nội dung).
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let waker = Arc::new(EguiWaker(cc.egui_ctx.clone()));
        let paths = AppPaths::new();
        let provider = match live_provider::build_live_provider(&paths.providers_toml_path()) {
            Ok(p) => p,
            Err(message) => {
                tracing::warn!(%message, "Chưa cấu hình AI provider thật");
                Arc::new(live_provider::UnconfiguredProvider::new(message))
            }
        };
        let saved_draft =
            live_provider::read_first_profile_or_default(&paths.providers_toml_path()).ok();
        let has_existing_save = existing_save_ids(&paths).first().cloned();
        let bridge = UiBridge::with_database_backend(waker, paths, provider);
        let mut app = Self::with_egui_context_and_bridge(&cc.egui_ctx, bridge);
        if let Some(draft) = saved_draft {
            app.settings.set_provider_draft(draft);
        }
        match has_existing_save {
            Some(save_id) => {
                app.active_save_id = save_id;
                let _ = app.bridge.switch_save(app.active_save_id.clone());
            }
            None => {
                app.awaiting_world_setup = true;
                app.active_screen = ActiveScreen::WorldSetup;
            }
        }
        app
    }

    pub fn with_backend(
        cc: &eframe::CreationContext<'_>,
        backend: Arc<dyn CoordinatorBackend>,
    ) -> Self {
        let waker = Arc::new(EguiWaker(cc.egui_ctx.clone()));
        let bridge = UiBridge::new(waker, backend);
        Self::with_egui_context_and_bridge(&cc.egui_ctx, bridge)
    }

    fn with_egui_context_and_bridge(ctx: &egui::Context, bridge: UiBridge) -> Self {
        let mut app = Self::from_bridge(bridge);
        app.load_preferences();
        app.appearance
            .apply_to_egui(ctx, app.theme, &app.font_config);
        let _ = app.bridge.try_send_command(UiCommand::LoadSave {
            save_id: app.active_save_id.clone(),
            target_generation: app.bridge.current_generation(),
        });
        app
    }

    /// Đọc `preferences.toml` và áp bảng màu, phông chữ, preset bố cục đã lưu.
    ///
    /// `load_local_preferences` tự lùi về mặc định khi tệp hỏng nên màn chơi vẫn mở được.
    fn load_preferences(&mut self) {
        let path = preferences_path_for_paths(&AppPaths::new());
        self.preferences = load_local_preferences(&path);
        self.theme = self.preferences.theme;
        self.font_config = self.preferences.fonts.clone();
        if let Some(id) = preset_id_from_choice(self.preferences.layout_preset) {
            self.apply_layout_preset(id);
        }
    }

    pub fn bridge(&self) -> &UiBridge {
        &self.bridge
    }

    pub fn bridge_mut(&mut self) -> &mut UiBridge {
        &mut self.bridge
    }

    pub fn active_screen(&self) -> ActiveScreen {
        self.active_screen
    }

    pub fn world_setup(&self) -> &WorldSetupView {
        &self.world_setup
    }

    pub fn world_setup_mut(&mut self) -> &mut WorldSetupView {
        &mut self.world_setup
    }

    /// Xử lý nút "Dùng" trong túi đồ: gửi hành động dùng vật phẩm qua engine như người chơi
    /// gõ tay — không tự sửa state.
    pub fn use_item_from_inventory(&mut self, item_def_id: &str) {
        let Some(name) = self.view_model.status_panel.as_ref().and_then(|p| {
            p.items
                .iter()
                .find(|i| i.item_def_id == item_def_id)
                .map(|i| i.name.clone())
        }) else {
            return;
        };
        if self.composer.busy {
            return;
        }
        let snapshot = ComposerSnapshot {
            text: format!("Dùng {name}"),
            ..Default::default()
        };
        self.submit_composer_snapshot(snapshot);
    }

    /// Cộng điểm thuộc tính từ nút `+` trên panel trạng thái (kiểu MU Online).
    ///
    /// Chặn khi lượt đang chạy: ghi revision ngoài lượt trong lúc engine đang commit sẽ
    /// làm revision nền lệch. Engine trả về revision mới kèm sự kiện để panel đọc lại.
    pub fn spend_attribute_point(&mut self, click: crate::ui::status_panel::AttributeSpendClick) {
        if self.composer.busy {
            self.view_model.status_message =
                "Đang xử lý lượt chơi — chờ xong rồi cộng điểm.".to_string();
            return;
        }
        let Some(panel) = self.view_model.status_panel.as_ref() else {
            return;
        };
        if panel.unspent_points == 0 {
            self.view_model.status_message = "Không còn điểm thuộc tính để cộng.".to_string();
            return;
        }
        if self
            .bridge
            .try_send_command(UiCommand::SpendAttributePoint {
                save_id: self.active_save_id.clone(),
                kind: click.kind,
                amount: click.amount,
            })
            .is_err()
        {
            self.view_model.status_message =
                "Engine đang bận, chưa gửi được lệnh cộng điểm — thử lại.".to_string();
        }
    }

    pub fn view_model(&self) -> &AppViewModel {
        &self.view_model
    }

    /// Đọc lại panel trạng thái từ snapshot tại `revision` khớp transcript. Chỉ đọc đĩa,
    /// không gọi AI; lỗi đọc thì giữ panel cũ và báo ở `status_message`.
    pub fn reload_status_panel(&mut self, revision: crate::domain::ids::Revision) {
        let save_id = self.active_save_id.clone();
        let db_path = AppPaths::new().save_world_db_path(&save_id);
        let Ok(mut conn) = crate::storage::connection::open_save_connection(&db_path) else {
            return;
        };
        // Bản lưu cũ phải được nâng schema trước khi đọc, nếu không các cột chỉ số mới
        // sẽ không tồn tại và panel Trạng thái giữ dữ liệu cũ.
        if crate::storage::migrations::run_migrations(&mut conn).is_err() {
            return;
        }
        let Ok(world) = crate::storage::snapshot_reader::read_world_snapshot(&conn, revision)
        else {
            return;
        };
        // Danh mục vật phẩm phải đọc từ DB: panel Trạng thái, resolver và prompt đều dùng
        // chung một nguồn. Dùng `tu_tien_default()` ở đây sẽ khiến tên/mô tả/lý do dùng
        // của vật phẩm lệch với những gì engine thực sự nhìn thấy.
        let catalog = crate::engine::turn_runner::load_catalog(&conn)
            .unwrap_or_else(|_| crate::domain::item::ItemCatalog::default());
        let rules = crate::domain::cultivation_resolver::CultivationRules::default();
        let quests = crate::domain::quest::QuestCatalog::tu_tien_default().bind_to_world(&world);
        let skills = crate::storage::snapshot_reader::read_ability_loadout(
            &conn,
            revision,
            &world.player_character_id,
        )
        .map(|rows| {
            rows.into_iter()
                .map(|r| crate::engine::view_models::SkillView {
                    name: r.name,
                    state_label: skill_state_label(&r.state).to_string(),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
        match crate::engine::view_models::StatusPanelView::from_world_with_quests(
            &world, &catalog, &rules, &quests,
        ) {
            Ok(mut panel) => {
                panel.revision = revision;
                panel = panel.with_skills(skills);
                tracing::debug!(
                    revision = revision.as_u64(),
                    items = panel.items.len(),
                    skills = panel.skills.len(),
                    "status panel refreshed"
                );
                self.view_model.status_panel = Some(panel);
            }
            Err(message) => {
                tracing::warn!(%message, "không dựng được panel trạng thái");
            }
        }
    }

    pub fn process_engine_events(&mut self) {
        for env in self.bridge.drain_matching_events() {
            self.progress.observe(&env.event);
            self.apply_envelope(env);
        }
    }

    pub fn open_world_setup(&mut self) {
        if self.world_setup.vm.is_generating {
            let _ = self.bridge.try_send_command(UiCommand::CancelWorldDraft {
                request_id: self.world_setup.vm.active_draft_request_id.clone(),
            });
        }
        self.world_setup.reset();
        self.active_screen = ActiveScreen::WorldSetup;
    }

    pub fn cancel_world_setup(&mut self) {
        if self.world_setup.vm.is_generating {
            let _ = self.bridge.try_send_command(UiCommand::CancelWorldDraft {
                request_id: self.world_setup.vm.active_draft_request_id.clone(),
            });
        }
        self.world_setup.reset();
        self.active_screen = ActiveScreen::Playing;
    }

    /// Đổi preset bố cục: giữ nguyên draft composer và vị trí scroll, chỉ đặt lại
    /// splitter về tỷ lệ gốc của preset (T49).
    pub fn apply_layout_preset(&mut self, id: LayoutPresetId) {
        self.layout.preset = id;
        self.layout.splitter.reset(id);
        self.preferences.layout_preset = preset_choice_of(id);
    }

    fn apply_envelope(&mut self, env: EngineEnvelope) {
        match env.event {
            UiEvent::SaveLoaded(save_vm) => {
                self.awaiting_world_setup = false;
                self.active_screen = ActiveScreen::Playing;
                self.active_save_id = save_vm.save_id.clone();
                self.active_request_id = None;
                self.composer.last_submitted_backup = None;
                self.expected_base_revision = save_vm.revision;
                self.view_model.turns = save_vm.recent_turns.clone();
                self.view_model.opening_scene = save_vm.opening_scene.clone();
                self.view_model.draft_preview = None;
                self.view_model.status_message = format!(
                    "Đã tải '{}' (revision {}).",
                    save_vm.title, save_vm.revision
                );
                let loaded_rev = save_vm.revision;
                self.view_model.active_save = Some(*save_vm);
                self.view_model.active_phase = TurnPhase::Idle;
                self.view_model.last_error = None;
                self.composer.busy = false;
                self.progress.clear();
                self.reload_status_panel(loaded_rev);
            }
            UiEvent::RequestAccepted(accepted) => {
                self.active_request_id = Some(accepted.request_id.clone());
                self.view_model.active_phase = TurnPhase::Accepted;
                self.view_model.progress_logs.push(ProgressLogEntryView {
                    sequence: env.sequence,
                    phase: TurnPhase::Accepted,
                    loop_flag: None,
                    summary: format!(
                        "Tiếp nhận {} ({:?})",
                        accepted.request_id, accepted.request_kind
                    ),
                });
                self.composer.busy = true;
            }
            UiEvent::TurnProgress {
                phase,
                loop_flag,
                spent_tokens,
                budget_tokens,
            } => {
                self.view_model.active_phase = phase;
                self.view_model.progress_logs.push(ProgressLogEntryView {
                    sequence: env.sequence,
                    phase,
                    loop_flag,
                    summary: format!("{spent_tokens}/{budget_tokens} tokens"),
                });
            }
            UiEvent::FinalDraftPreview { turn_view } => {
                self.view_model.draft_preview = Some(*turn_view);
                self.view_model.active_phase = TurnPhase::ValidatingFinal;
                self.view_model.status_message = "Bản nháp đang thẩm định...".to_string();
            }
            UiEvent::DraftDiscarded => {
                self.view_model.draft_preview = None;
            }
            UiEvent::AuxiliaryCompleted { request_id, blocks } => {
                // Truy vấn phụ (giả định/ngoài truyện): hiển thị tạm, KHÔNG commit, KHÔNG
                // đổi `expected_base_revision`, KHÔNG đẩy vào `turns`.
                self.active_request_id = None;
                self.composer.last_submitted_backup = None;
                self.view_model.draft_preview = None;
                self.view_model.active_phase = TurnPhase::Completed;
                self.view_model.last_error = None;
                self.view_model.auxiliary_result = Some(AuxiliaryResultView {
                    request_id: request_id.clone(),
                    scope_label: "Mô phỏng thử".to_string(),
                    blocks,
                });
                self.view_model.status_message =
                    "Kết quả mô phỏng thử — chỉ để tham khảo, chưa ghi vào truyện.".to_string();
                self.composer.busy = false;
            }
            UiEvent::TurnCommitted { turn_view } => {
                let turn = *turn_view;
                self.active_request_id = None;
                self.composer.last_submitted_backup = None;
                self.expected_base_revision = turn.revision;
                if let Some(save) = &mut self.view_model.active_save {
                    save.revision = turn.revision;
                }
                self.view_model.turns.push(turn);
                self.view_model.draft_preview = None;
                self.view_model.active_phase = TurnPhase::Completed;
                self.view_model.last_error = None;
                self.view_model.status_message =
                    format!("Đã lưu lượt tại revision {}.", self.expected_base_revision);
                self.reload_status_panel(self.expected_base_revision);
                self.composer.busy = false;
                self.refresh_recap_card();
                if !self.layout.auto_stick_to_bottom {
                    self.layout.has_unread_below = true;
                }
            }
            UiEvent::TurnFailed {
                error,
                recoverable_input,
            } => {
                self.active_request_id = None;
                self.view_model.draft_preview = None;
                self.view_model.active_phase = TurnPhase::Failed;
                self.view_model.status_message = format!("Lỗi lượt: {}", error.message);
                self.view_model.last_error = Some(error);
                self.composer.busy = false;
                if !recoverable_input.is_empty() {
                    self.composer.restore_failed_input(recoverable_input);
                }
            }
            UiEvent::TurnCancelled => {
                self.active_request_id = None;
                self.composer.last_submitted_backup = None;
                self.view_model.draft_preview = None;
                self.view_model.active_phase = TurnPhase::Cancelled;
                self.view_model.status_message = "Lượt hiện tại đã được hủy.".to_string();
                self.view_model.progress_logs.push(ProgressLogEntryView {
                    sequence: env.sequence,
                    phase: TurnPhase::Cancelled,
                    loop_flag: None,
                    summary: "Đã hủy theo yêu cầu người chơi".to_string(),
                });
                self.composer.busy = false;
            }
            UiEvent::CommandRejected { reason } => {
                if self.awaiting_world_setup && reason.contains("không tồn tại") {
                    self.active_screen = ActiveScreen::WorldSetup;
                    self.view_model.status_message =
                        "Chưa có bản lưu nào — hãy tạo thế giới đầu tiên.".to_string();
                    return;
                }
                let matches_pending_submit = self.active_request_id.is_some()
                    && (env.request_id.is_none() || env.request_id == self.active_request_id);
                if matches_pending_submit {
                    self.active_request_id = None;
                    self.composer.restore_last_submitted_backup();
                }
                self.view_model.status_message = format!("Lệnh bị từ chối: {reason}");
                self.composer.busy = false;
            }
            UiEvent::WorldDraftPreviewReady { draft, preview } => {
                let matches_active = self.active_screen == ActiveScreen::WorldSetup
                    && self.world_setup.vm.is_generating
                    && env.request_id.is_some()
                    && env.request_id == self.world_setup.vm.active_draft_request_id;
                if matches_active {
                    self.world_setup.vm.apply_preview(*draft, *preview);
                    self.view_model.status_message =
                        "Đã tạo bản xem trước thế giới mới.".to_string();
                }
            }
            UiEvent::WorldDraftFailed { error } => {
                let matches_active = self.active_screen == ActiveScreen::WorldSetup
                    && ((env.request_id.is_some()
                        && env.request_id == self.world_setup.vm.active_draft_request_id)
                        || (env.request_id.is_none() && self.world_setup.vm.is_confirming));
                if matches_active {
                    self.world_setup.vm.apply_failure(error.message.clone());
                    self.view_model.status_message =
                        format!("Tạo thế giới thất bại: {}", error.message);
                }
            }
            UiEvent::WorldSaveCreated(save_vm) => {
                let new_save_id = save_vm.save_id.clone();
                self.world_setup.reset();
                self.active_screen = ActiveScreen::Playing;
                self.active_save_id = new_save_id.clone();
                self.active_request_id = None;
                self.composer.last_submitted_backup = None;
                self.composer.busy = false;
                self.expected_base_revision = save_vm.revision;
                self.view_model.turns = save_vm.recent_turns.clone();
                self.view_model.opening_scene = save_vm.opening_scene.clone();
                self.view_model.draft_preview = None;
                self.view_model.last_error = None;
                self.view_model.status_message = format!(
                    "Đã khởi tạo thế giới '{}' (revision {}).",
                    save_vm.title, save_vm.revision
                );
                let created_rev = save_vm.revision;
                self.view_model.active_save = Some(*save_vm);
                let _ = self.bridge.switch_save(new_save_id);
                self.reload_status_panel(created_rev);
            }
            UiEvent::WorldMarkdownExported(result) => {
                self.view_model.status_message = format!(
                    "Đã xuất {} tệp Markdown ({} byte) từ revision {} vào {}.",
                    result.file_count,
                    result.total_bytes,
                    result.source_revision,
                    result.dest_dir.display()
                );
            }
            UiEvent::LoreImportPreviewReady(preview) => {
                if preview.is_empty() {
                    self.view_model.status_message =
                        "Bản export không có thay đổi nào so với lore hiện tại.".to_string();
                } else {
                    self.view_model.status_message = format!(
                        "Xem trước nhập lore: +{} ~{} -{} (từ revision {}).",
                        preview.added.len(),
                        preview.modified.len(),
                        preview.removed.len(),
                        preview.source_revision
                    );
                }
                self.view_model.lore_import_preview = Some(*preview);
            }
            UiEvent::LoreImported(result) => {
                self.view_model.lore_import_preview = None;
                self.view_model.status_message = format!(
                    "Đã nhập lore thành revision {} (+{} ~{} -{}).",
                    result.revision, result.added, result.modified, result.removed
                );
                self.expected_base_revision = result.revision;
                self.reload_status_panel(result.revision);
            }
            UiEvent::LoreTransferFailed { error } => {
                self.view_model.last_error = Some(error.clone());
                self.view_model.status_message = format!("Lỗi lore: {}", error.message);
            }
            UiEvent::SaveListLoaded(list) => {
                self.view_model.status_message =
                    format!("Tìm thấy {} bản lưu trên đĩa.", list.len());
                self.view_model.saves = list;
            }
            UiEvent::TurnRewound(rewound) => {
                let rewound = *rewound;
                let new_save_id = rewound.new_save_view.save_id.clone();
                let new_revision = rewound.new_save_view.revision;
                self.active_screen = ActiveScreen::Playing;
                self.active_save_id = new_save_id.clone();
                self.active_request_id = None;
                self.composer.last_submitted_backup = None;
                self.composer.busy = false;
                self.expected_base_revision = new_revision;
                self.view_model.turns = rewound.new_save_view.recent_turns.clone();
                self.view_model.opening_scene = rewound.new_save_view.opening_scene.clone();
                self.view_model.draft_preview = None;
                self.view_model.last_error = None;
                self.view_model.active_phase = TurnPhase::Idle;
                self.view_model.status_message = if rewound.created {
                    format!(
                        "Đã tua lại và mở bản lưu nhánh '{}' (revision {}).",
                        rewound.new_save_view.title, new_revision
                    )
                } else {
                    format!(
                        "Bản lưu nhánh '{}' đã tồn tại — không tạo thêm.",
                        rewound.new_save_view.title
                    )
                };
                self.view_model.active_save = Some(*rewound.new_save_view);
                // Trả input gốc về Composer để người chơi sửa rồi gửi lại (RW01).
                self.composer.draft.text = rewound.restored_input;
                self.composer.draft.segments = rewound.restored_segments;
                self.composer.draft.cursor_char_idx = None;
                let _ = self.bridge.switch_save(new_save_id);
                self.reload_status_panel(new_revision);
            }
            UiEvent::BranchCreated(save_vm) => {
                let new_save_id = save_vm.save_id.clone();
                let new_revision = save_vm.revision;
                self.active_screen = ActiveScreen::Playing;
                self.active_save_id = new_save_id.clone();
                self.active_request_id = None;
                self.composer.last_submitted_backup = None;
                self.composer.busy = false;
                self.expected_base_revision = new_revision;
                self.view_model.turns = save_vm.recent_turns.clone();
                self.view_model.opening_scene = save_vm.opening_scene.clone();
                self.view_model.draft_preview = None;
                self.view_model.last_error = None;
                self.view_model.active_phase = TurnPhase::Idle;
                self.view_model.status_message = format!(
                    "Đã tạo bản lưu nhánh '{}' tại revision {}.",
                    save_vm.title, new_revision
                );
                self.view_model.active_save = Some(*save_vm);
                let _ = self.bridge.switch_save(new_save_id);
                self.reload_status_panel(new_revision);
            }
            UiEvent::SaveCloned { save, created } => {
                let new_save_id = save.save_id.clone();
                let new_revision = save.revision;
                let title = save.title.clone();
                self.active_screen = ActiveScreen::Playing;
                self.active_save_id = new_save_id.clone();
                self.active_request_id = None;
                self.composer.last_submitted_backup = None;
                self.composer.busy = false;
                self.expected_base_revision = new_revision;
                self.view_model.turns = save.recent_turns.clone();
                self.view_model.opening_scene = save.opening_scene.clone();
                self.view_model.draft_preview = None;
                self.view_model.last_error = None;
                self.view_model.active_phase = TurnPhase::Idle;
                self.view_model.status_message = if created {
                    format!("Đã nhân bản bản lưu thành '{title}' tại revision {new_revision}.")
                } else {
                    format!("Bản lưu '{title}' đã tồn tại — không tạo thêm.")
                };
                self.view_model.active_save = Some(*save);
                let _ = self.bridge.switch_save(new_save_id);
                self.reload_status_panel(new_revision);
                let _ = self.bridge.try_send_command(UiCommand::ListSaves);
            }
            UiEvent::SaveRenamed { save_id, title } => {
                if let Some(save) = &mut self.view_model.active_save
                    && save.save_id == save_id
                {
                    save.title = title.clone();
                }
                for summary in &mut self.view_model.saves {
                    if summary.save_id == save_id {
                        summary.title = title.clone();
                    }
                }
                self.view_model.status_message = format!("Đã đổi tên bản lưu thành '{title}'.");
            }
            UiEvent::TranscriptPageLoaded { turns, has_more } => {
                self.transcript_paging.loading = false;
                self.transcript_paging.has_more = has_more;
                if !turns.is_empty() {
                    let mut merged = turns;
                    merged.extend(std::mem::take(&mut self.view_model.turns));
                    self.view_model.turns = merged;
                    self.view_model.status_message =
                        format!("Đã nạp thêm {} lượt cũ.", self.view_model.turns.len());
                } else {
                    self.view_model.status_message = "Không còn lượt cũ nào để nạp.".to_string();
                }
            }
            UiEvent::AttributePointSpent {
                revision,
                kind,
                amount,
            } => {
                self.expected_base_revision = revision;
                if let Some(save) = &mut self.view_model.active_save {
                    save.revision = revision;
                }
                self.reload_status_panel(revision);
                self.view_model.last_error = None;
                self.view_model.status_message = format!(
                    "Đã cộng {amount} điểm vào {} (revision {}).",
                    kind.label_vi(),
                    revision.as_u64()
                );
            }
            UiEvent::SaveManagementFailed { error } => {
                // Lỗi cũng có thể đến từ truy vấn tìm kiếm: tắt cờ loading để hộp tìm
                // không kẹt ở trạng thái "Đang tìm…" mãi.
                self.search_panel.fail();
                self.view_model.last_error = Some(error.clone());
                self.view_model.status_message = format!("Lỗi quản lý bản lưu: {}", error.message);
            }
            UiEvent::TranscriptSearchLoaded(view) => {
                // Kết quả chỉ được nhận khi khớp **cả** từ khoá và vị trí trang đang chờ.
                // Một truy vấn cũ về muộn (người chơi đã sửa từ khoá) sẽ bị bỏ, nên
                // màn hình không bao giờ nhảy về kết quả của chuỗi đã gõ trước đó.
                if view.query == self.search_panel.query && view.offset == self.search_panel.offset
                {
                    let generation = self.search_panel.generation;
                    if self.search_panel.accept_result(generation, *view) {
                        self.view_model.status_message = self.search_panel.page_label();
                    }
                }
            }
            UiEvent::PlanApprovalRequested(view) => {
                let view = *view;
                self.plan_approval_generation = env.generation;
                self.view_model.active_phase = TurnPhase::AwaitingPlanApproval;
                self.view_model.status_message = format!(
                    "Kế hoạch '{}' đang chờ bạn duyệt ({} bước).",
                    view.goal,
                    view.summary_rows.len()
                );
                self.view_model.progress_logs.push(ProgressLogEntryView {
                    sequence: env.sequence,
                    phase: TurnPhase::AwaitingPlanApproval,
                    loop_flag: None,
                    summary: format!("Chờ duyệt kế hoạch {}", view.plan_id),
                });
                self.plan_approval.open_with(PendingPlanPrompt {
                    plan_id: view.plan_id,
                    scene_id: view.scene_id,
                    paused_at_node_id: view.paused_at_node_id,
                    reason: view.pause_reason,
                    plan_json: view.plan_json,
                    remaining_node_summary: view.summary_rows,
                    locked_plan_hash_hex: Some(view.candidate_plan_hash),
                });
            }
            UiEvent::PlanApproved {
                plan_id,
                locked_plan_hash,
            } => {
                self.plan_approval.close();
                // F27 (NHAT-KY 170): trước đây nhánh này gán lại `AwaitingPlanApproval`, nên
                // sau khi bấm duyệt thanh trạng thái vẫn đứng ở "Chờ duyệt kế hoạch" cho tới
                // khi `TurnProgress` kế tiếp tới. Kế hoạch đã duyệt xong thì pha thật là
                // đang thực thi — chuyển sang `Committing` để UI không nói sai.
                self.view_model.active_phase = TurnPhase::Committing;
                self.view_model.status_message =
                    format!("Đã duyệt kế hoạch {plan_id} (hash {locked_plan_hash}).");
            }
            UiEvent::PlanApprovalWithdrawn {
                plan_id,
                edited_plan_json,
            } => {
                self.plan_approval.close();
                self.active_request_id = None;
                self.composer.busy = false;
                if let Some(edited) = edited_plan_json {
                    self.composer.draft.text = edited;
                    self.composer.draft.cursor_char_idx = None;
                }
                self.view_model.active_phase = TurnPhase::Idle;
                self.view_model.status_message =
                    format!("Đã bỏ kế hoạch {plan_id}; ô soạn đã sạch để bạn đổi cách tiếp cận.");
            }
            UiEvent::ArchiveExported(result) => {
                self.composer.busy = false;
                self.view_model.active_phase = TurnPhase::Idle;
                self.view_model.status_message = format!(
                    "Đã xuất gói ZIP '{}' ({} tệp, {} byte) từ revision {}.",
                    result.zip_path.display(),
                    result.entry_count,
                    result.total_bytes,
                    result.revision
                );
            }
            UiEvent::ArchiveImported(result) => {
                self.active_save_id = result.save_id.clone();
                self.expected_base_revision = result.revision;
                self.active_request_id = None;
                self.active_screen = ActiveScreen::Playing;
                self.composer.busy = false;
                self.view_model.active_phase = TurnPhase::Idle;
                self.view_model.status_message = format!(
                    "Đã nhập bản lưu '{}' từ {} (revision {}).",
                    result.save_id.as_str(),
                    result.source_zip.display(),
                    result.revision.as_u64()
                );
                let save_id = result.save_id.clone();
                let revision = result.revision;
                let _ = self.bridge.switch_save(save_id);
                self.reload_status_panel(revision);
            }
            UiEvent::ArchiveTransferFailed { error } => {
                self.composer.busy = false;
                self.view_model.active_phase = TurnPhase::Idle;
                self.view_model.status_message = format!("Lỗi gói ZIP: {}", error.message);
                self.view_model.last_error = Some(error);
            }
            UiEvent::AiProviderProbeFinished(result) => {
                self.settings.finish_probe(result.message, result.reachable);
            }
        }
    }

    fn submit_composer_snapshot(&mut self, snapshot: ComposerSnapshot) {
        let req_id = match RequestId::new(format!("turn_{}", uuid::Uuid::new_v4())) {
            Ok(id) => id,
            Err(_) => return,
        };
        let segments = snapshot.build_segments_for_submit();
        let cmd = UiCommand::SubmitAction {
            save_id: self.active_save_id.clone(),
            request_id: req_id.clone(),
            expected_base_revision: self.expected_base_revision,
            text_original: snapshot.text,
            segments,
        };
        match self.bridge.try_send_command(cmd) {
            Ok(()) => {
                self.active_request_id = Some(req_id);
                self.composer.clear_after_submit();
                self.composer.busy = true;
                self.composer.status_notice = None;
                self.view_model.status_message = "Đã gửi hành động tới Engine...".to_string();
            }
            Err(err) => {
                self.composer.status_notice = Some(format!("Không thể gửi lệnh: {err:?}"));
            }
        }
    }

    /// Thanh menu trên cùng (T42 + T52) và dải nút bố cục/giao diện (T49/T51).
    ///
    /// Toàn bộ mục menu do [`crate::ui::menus`] vẽ và trả về một [`MenuAction`]; hàm này
    /// chỉ *thi hành* hành động đó. Preset bố cục và theme **không** nằm trong `menus`
    /// (xem ghi chú ở `menus::render_view_menu`) nên được vẽ thành dải nút riêng ngay
    /// dưới thanh menu — một nguồn sự thật duy nhất cho mỗi điều khiển.
    ///
    /// Trả `true` khi có popup đang mở (để chặn phím tắt chen ngang).
    fn render_menu_bar(&mut self, ui: &mut egui::Ui, edit_caps: EditCapabilities) -> bool {
        let recent: Vec<(String, String)> = self
            .view_model
            .saves
            .iter()
            .map(|save| (save.save_id.as_str().to_string(), save.title.clone()))
            .collect();
        let mut action = MenuAction::None;
        let mut lore_import_clicked = false;
        let mut confirm_clicked = false;
        Panel::top("top_menu_bar").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                action = render_app_menu_bar(ui, &recent);
            });
            // NHAT-KY 115: dải nút phụ rộng ~2500 px nên ở cửa sổ 1440 px có ~10 lối
            // vào không bấm được bằng chuột (đo trên app thật: `Cân bằng 25/50/25` bắt
            // đầu ở x≈1878, `Nhập lore…` ở x≈2883). Đưa cả dải vào `ScrollArea` ngang
            // để mọi preset/theme/panel luôn với tới được ở mọi bề rộng cửa sổ.
            egui::ScrollArea::horizontal()
                .id_salt("top_menu_toolbar_scroll")
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        // Dải nút bố cục: đổi preset giữ nguyên draft composer và vị trí
                        // scroll vì cả hai nằm ngoài `LayoutState` (T49).
                        for id in LayoutPresetId::ALL {
                            if ui
                                .selectable_label(self.layout.preset == id, id.label_vi())
                                .clicked()
                            {
                                self.apply_layout_preset(id);
                            }
                        }
                        ui.separator();
                        for (choice, label) in [
                            (ThemeChoice::System, "Hệ thống"),
                            (ThemeChoice::Light, "Sáng"),
                            (ThemeChoice::Dark, "Tối"),
                        ] {
                            if ui.selectable_label(self.theme == choice, label).clicked() {
                                self.theme = choice;
                                self.preferences.theme = choice;
                                self.appearance.apply_to_egui(
                                    ui.ctx(),
                                    self.theme,
                                    &self.font_config,
                                );
                                self.persist_preferences();
                            }
                        }
                        ui.separator();
                        // Lối vào các panel ghi chú (T70–T74). Giữ chúng ngoài `MenuAction`
                        // để không phá hợp đồng 22 mục của menu Tệp/Chỉnh sửa/Hiển thị/Trợ giúp.
                        if ui
                            .selectable_label(self.mystery_notebook.open, "Sổ tay")
                            .clicked()
                        {
                            self.mystery_notebook.open = !self.mystery_notebook.open;
                        }
                        if ui
                            .selectable_label(self.roster.is_open(), "Quan hệ")
                            .clicked()
                        {
                            self.roster.open = !self.roster.is_open();
                        }
                        if ui
                            .selectable_label(self.notes_windows_open, "Dấu trang")
                            .clicked()
                        {
                            self.notes_windows_open = !self.notes_windows_open;
                        }
                        if ui
                            .selectable_label(self.branch_tree_open, "Cây nhánh")
                            .clicked()
                        {
                            self.branch_tree_open = !self.branch_tree_open;
                        }
                        if ui
                            .selectable_label(self.misread_report.open, "Báo hiểu sai")
                            .clicked()
                        {
                            if self.misread_report.open {
                                self.misread_report.open = false;
                            } else {
                                self.misread_report.open_with_defaults();
                                self.notes_windows_open = true;
                            }
                        }
                        ui.separator();
                        if ui.button("Nhập lore…").clicked() {
                            lore_import_clicked = true;
                        }
                        if let Some(preview) = &self.view_model.lore_import_preview {
                            let label = format!("Xác nhận nhập {} mục", preview.changed_count());
                            if ui.button(label).clicked() {
                                confirm_clicked = true;
                            }
                        }
                    });
                });
        });
        if lore_import_clicked {
            self.request_lore_import();
        }
        if confirm_clicked {
            self.confirm_lore_import();
        }
        self.handle_menu_action(ui.ctx(), action, edit_caps);
        ui.ctx().any_popup_open()
    }

    /// Thi hành một [`MenuAction`].
    ///
    /// Mọi nhánh đều **chỉ gửi lệnh UI hoặc mở/đóng cửa sổ**: không nhánh nào tự ghi
    /// đĩa, tự tạo lượt hay tự gọi AI (`.plan/14` mục 2).
    fn handle_menu_action(
        &mut self,
        ctx: &egui::Context,
        action: MenuAction,
        edit_caps: EditCapabilities,
    ) {
        match action {
            MenuAction::None => {}
            MenuAction::NewSave => self.open_world_setup(),
            MenuAction::OpenSave => {
                self.saves_panel_open = true;
                let _ = self.bridge.try_send_command(UiCommand::ListSaves);
            }
            MenuAction::ImportZip => self.request_import_archive(),
            MenuAction::ExportZip => self.request_export_archive(),
            MenuAction::RecentSave { save_id } => {
                if let Ok(save_id) = SaveId::new(save_id)
                    && self.bridge.switch_save(save_id.clone()).is_ok()
                {
                    self.active_save_id = save_id;
                    self.active_request_id = None;
                    self.view_model.status_message = "Đang chuyển bản lưu…".to_string();
                }
            }
            MenuAction::SaveNow => {
                // Mọi thay đổi đã commit trong transaction của từng lượt, nên "lưu ngay"
                // không có gì để ghi thêm. Nói đúng sự thật, không giả vờ đã lưu.
                self.view_model.status_message = if self.composer.busy {
                    "Lượt đang chạy: kết quả sẽ được commit một lần khi engine kết thúc lượt."
                        .to_string()
                } else {
                    "Bản lưu đã commit tới lượt cuối — không có thay đổi nào đang chờ ghi."
                        .to_string()
                };
            }
            MenuAction::SaveAs => self.request_export_archive(),
            MenuAction::CloneSave => self.request_clone_save(),
            MenuAction::RenameSave => {
                self.saves_panel_open = true;
                self.view_model.status_message =
                    "Chọn bản lưu rồi bấm Đổi tên trong panel bản lưu.".to_string();
            }
            MenuAction::ExportStory => self.export_story(),
            MenuAction::Undo => {
                if edit_caps.can_undo {
                    self.composer.apply_undo();
                }
            }
            MenuAction::Redo => {
                if edit_caps.can_redo {
                    self.composer.apply_redo();
                }
            }
            MenuAction::Cut | MenuAction::Copy | MenuAction::Paste => {
                // Transcript và nhật ký tiến trình là **chỉ đọc** (T43). Khi ô soạn đang
                // giữ focus, chuyển thẳng yêu cầu cho `egui` để nó dùng clipboard hệ điều
                // hành thật; ngược lại chỉ báo trạng thái thật cho người chơi.
                let enabled = match action {
                    MenuAction::Cut => edit_caps.can_cut,
                    MenuAction::Copy => edit_caps.can_copy,
                    _ => edit_caps.can_paste,
                };
                if enabled {
                    let command = match action {
                        MenuAction::Cut => ViewportCommand::RequestCut,
                        MenuAction::Copy => ViewportCommand::RequestCopy,
                        _ => ViewportCommand::RequestPaste,
                    };
                    ctx.send_viewport_cmd(command);
                } else {
                    self.view_model.status_message =
                        "Cắt/Sao chép/Dán chỉ áp dụng trong ô soạn thảo.".to_string();
                }
            }
            MenuAction::SelectAll => self.select_all_in_composer(ctx),
            MenuAction::FindTranscript => self.search_panel.open(),
            MenuAction::OpenSettings => self.settings.open_at(SettingsTab::Appearance),
            MenuAction::OpenAbout => self.about.open(),
            MenuAction::CheckForUpdates => self.start_manual_update_check(),
            MenuAction::Quit => {
                self.shutdown_dispatched = true;
                self.bridge.shutdown();
            }
        }
    }

    /// Lưu `self.preferences` xuống đĩa. Lỗi ghi chỉ ghi log: mất một lần lưu tuỳ chọn
    /// không được phép chặn ván chơi (`.plan/14` mục 2).
    fn persist_preferences(&self) {
        let path = preferences_path_for_paths(&AppPaths::new());
        if let Err(error) = save_local_preferences(&path, &self.preferences) {
            tracing::warn!(%error, path = %path.display(), "không lưu được tuỳ chọn");
        }
    }

    /// Dựng lại thẻ tóm tắt cuối lượt (T70) từ cửa sổ lượt gần nhất.    ///
    /// Lỗi dựng tóm tắt (ví dụ bản lưu mới chưa đủ lượt) chỉ bỏ qua thẻ, không đụng
    /// tới lượt vừa commit.
    fn refresh_recap_card(&mut self) {
        let window = crate::engine::recap_builder::recap_tail_window(
            &self.view_model.turns,
            crate::engine::recap_builder::DEFAULT_RECAP_TURN_WINDOW,
        );
        match crate::engine::recap_builder::build_recap(window, RECAP_MAX_CHARS) {
            Ok(draft) => self.recap_card.open_with(draft),
            Err(_) => self.recap_card.close(),
        }
    }
    /// Cho biết ô soạn đang có vùng chọn khác rỗng hay không.    ///
    /// `egui` giữ vùng chọn trong state của chính widget nên phải đọc lại mỗi khung
    /// hình; không có API nào ở tầng ứng dụng để hỏi trực tiếp.
    fn composer_has_selection(&self, ctx: &egui::Context) -> bool {
        let id = egui::Id::unique(crate::ui::composer::COMPOSER_EDITOR_ID_STR);
        egui::text_edit::TextEditState::load(ctx, id)
            .and_then(|state| state.cursor.char_range())
            .is_some_and(|range| !range.is_empty())
    }

    /// Chọn vùng soạn thảo của ô soạn để `Ctrl+A`/menu "Chọn tất cả" hoạt động thật.
    ///
    /// `egui` không có API đọc clipboard và cũng không giữ vùng chọn ở trạng thái ứng
    /// dụng: vùng chọn nằm trong [`egui::text_edit::TextEditState`] của chính widget.
    /// Vì vậy ta nạp state đó, đặt vùng chọn thành toàn bộ văn bản rồi ghi lại.
    fn select_all_in_composer(&mut self, ctx: &egui::Context) {
        let id = egui::Id::unique(crate::ui::composer::COMPOSER_EDITOR_ID_STR);
        let Some(mut state) = egui::text_edit::TextEditState::load(ctx, id) else {
            self.view_model.status_message = "Chưa có ô soạn để chọn.".to_string();
            return;
        };
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::select_all_str(
                &self.composer.draft.text,
            )));
        state.store(ctx, id);
    }

    /// Mở hộp chọn tệp rồi gửi [`UiCommand::ImportArchive`] (US06).
    ///
    /// `SaveId::generate()` sinh định danh mới để bản lưu đang mở không bao giờ bị ghi
    /// đè — kể cả khi người chơi nhập lại chính gói của mình.
    fn request_import_archive(&mut self) {
        let Some(source_zip) = self.file_dialogs.pick_archive_to_import() else {
            self.view_model.status_message = "Đã huỷ nhập gói.".to_string();
            return;
        };
        let dest_save_id = SaveId::generate();
        match self.bridge.try_send_command(UiCommand::ImportArchive {
            source_zip,
            dest_save_id,
        }) {
            Ok(()) => {
                self.composer.busy = true;
                self.view_model.status_message = "Đang nhập gói…".to_string();
            }
            Err(error) => {
                self.view_model.status_message = format!("Không gửi được lệnh nhập gói: {error:?}");
            }
        }
    }

    /// Mở hộp đặt tên rồi nhân bản bản lưu đang mở thành bản lưu mới độc lập.
    ///
    /// Nhân bản là thao tác **ghi đĩa** thật (chép DB + sidecar sổ tay), nên nó chỉ
    /// được phát ra từ đây sau khi người chơi xác nhận tên — không nhánh menu nào tự
    /// ghi. Đang có lượt chạy thì từ chối: bản sao giữa lượt sẽ lệch với bản gốc.
    fn request_clone_save(&mut self) {
        if self.composer.busy {
            self.view_model.status_message =
                "Đang có lượt chạy — hãy đợi hoặc huỷ trước khi nhân bản.".to_string();
            return;
        }
        if self.active_screen != ActiveScreen::Playing {
            self.view_model.status_message = "Chưa mở bản lưu nào để nhân bản.".to_string();
            return;
        }
        let base = self
            .view_model
            .active_save
            .as_ref()
            .map(|s| s.title.clone())
            .unwrap_or_else(|| "Bản lưu".to_string());
        self.clone_prompt = Some(CloneSavePrompt::new(&base));
    }

    /// Giao diện hộp nhập tên bản sao. Trả `true` khi đang mở.
    fn render_clone_prompt(&mut self, ctx: &egui::Context) -> bool {
        let (still_open, action) =
            crate::ui::clone_prompt::render_clone_prompt_window(ctx, &mut self.clone_prompt);
        if still_open {
            return true;
        }
        match action {
            crate::ui::clone_prompt::ClonePromptAction::None => {}
            crate::ui::clone_prompt::ClonePromptAction::Cancel => {
                self.clone_prompt = None;
                self.view_model.status_message = "Đã huỷ nhân bản.".to_string();
            }
            crate::ui::clone_prompt::ClonePromptAction::Submit { new_title } => {
                self.clone_prompt = None;
                // Tên đã được widget `trim` và kiểm khác rỗng; không kiểm lại ở đây để
                // chỉ có **một** nơi quyết định "tên hợp lệ".
                match self.bridge.try_send_command(UiCommand::CloneSave {
                    save_id: self.active_save_id.clone(),
                    operation_id: uuid::Uuid::new_v4(),
                    new_title,
                }) {
                    Ok(()) => {
                        self.composer.busy = true;
                        self.view_model.status_message = "Đang nhân bản bản lưu…".to_string();
                    }
                    Err(error) => {
                        // Báo thẳng ra thanh trạng thái: hộp đã đóng, người chơi phải biết
                        // lệnh chưa đi. Trước đây lỗi này nằm sau một `return false` nên
                        // hộp biến mất mà không rõ chuyện gì.
                        self.view_model.status_message =
                            format!("Không gửi được lệnh nhân bản: {error:?}");
                    }
                }
            }
        }
        false
    }

    /// Mở hộp chọn đích rồi gửi [`UiCommand::ExportArchive`] (US06).
    fn request_export_archive(&mut self) {
        let save_id = self.active_save_id.clone();
        let Some(dest_zip) = self.file_dialogs.pick_archive_destination(&save_id) else {
            self.view_model.status_message = "Đã huỷ xuất gói.".to_string();
            return;
        };
        match self.bridge.try_send_command(UiCommand::ExportArchive {
            save_id,
            dest_zip,
            include_user_notes: true,
        }) {
            Ok(()) => {
                self.composer.busy = true;
                self.view_model.status_message = "Đang xuất gói…".to_string();
            }
            Err(error) => {
                self.view_model.status_message = format!("Không gửi được lệnh xuất gói: {error:?}");
            }
        }
    }

    /// Chọn thư mục lore rồi gửi [`UiCommand::PreviewLoreImport`] (T33).
    ///
    /// Nhập lore là thao tác hai bước có chủ đích: bước xem trước chỉ đọc và trả về
    /// danh sách thêm/sửa/xoá, người chơi phải bấm xác nhận mới ghi revision mới.
    fn request_lore_import(&mut self) {
        let Some(source_dir) = self
            .file_dialogs
            .pick_export_folder("Nhập tri thức từ thư mục")
        else {
            self.view_model.status_message = "Đã huỷ nhập tri thức.".to_string();
            return;
        };
        match self.bridge.try_send_command(UiCommand::PreviewLoreImport {
            save_id: self.active_save_id.clone(),
            source_dir,
        }) {
            Ok(()) => {
                self.composer.busy = true;
                self.view_model.status_message = "Đang đọc thư mục tri thức…".to_string();
            }
            Err(error) => {
                self.view_model.status_message =
                    format!("Không gửi được lệnh xem trước tri thức: {error:?}");
            }
        }
    }

    /// Gửi [`UiCommand::ConfirmLoreImport`] cho bản xem trước đang chờ (T33).
    fn confirm_lore_import(&mut self) {
        let Some(preview) = self.view_model.lore_import_preview.clone() else {
            self.view_model.status_message = "Không có bản xem trước tri thức nào.".to_string();
            return;
        };
        if preview.is_empty() {
            self.view_model.status_message = "Thư mục không có thay đổi nào để nhập.".to_string();
            self.view_model.lore_import_preview = None;
            return;
        }
        match self.bridge.try_send_command(UiCommand::ConfirmLoreImport {
            save_id: preview.save_id.clone(),
            source_dir: preview.source_dir.clone(),
        }) {
            Ok(()) => {
                self.composer.busy = true;
                self.view_model.status_message = "Đang nhập tri thức…".to_string();
            }
            Err(error) => {
                self.view_model.status_message =
                    format!("Không gửi được lệnh nhập tri thức: {error:?}");
            }
        }
    }

    /// Chọn thư mục đích rồi gửi [`UiCommand::ExportWorldMarkdown`] (T42).
    fn export_story(&mut self) {
        let Some(dest_dir) = self.file_dialogs.pick_export_folder("Xuất truyện Markdown")
        else {
            self.view_model.status_message = "Đã huỷ xuất truyện.".to_string();
            return;
        };
        match self
            .bridge
            .try_send_command(UiCommand::ExportWorldMarkdown {
                save_id: self.active_save_id.clone(),
                dest_dir,
            }) {
            Ok(()) => {
                self.composer.busy = true;
                self.view_model.status_message = "Đang xuất truyện…".to_string();
            }
            Err(error) => {
                self.view_model.status_message =
                    format!("Không gửi được lệnh xuất truyện: {error:?}");
            }
        }
    }

    /// Chạy kiểm tra cập nhật theo yêu cầu người chơi (T59).
    fn start_manual_update_check(&mut self) {
        match build_default_checker() {
            Ok(checker) => {
                self.update_job = Some(UpdateCheckJob::spawn(
                    Arc::new(checker),
                    UpdateCheckRequest::manual(env!("CARGO_PKG_VERSION")),
                ));
                self.view_model.status_message = "Đang kiểm tra cập nhật…".to_string();
            }
            Err(error) => {
                self.update_dialog.close();
                self.view_model.status_message = format!("Không kiểm tra được cập nhật: {error}");
            }
        }
    }

    /// Panel "Bản lưu" bên trái: chọn, đổi tên, nạp lại danh sách (T35).
    fn render_saves_side_panel(&mut self, ui: &mut egui::Ui) {
        let mut action = SavesAction::None;
        Panel::left("saves_panel")
            .resizable(true)
            .default_size(260.0)
            .min_size(200.0)
            .show(ui, |ui| {
                action = render_saves_panel(
                    ui,
                    &self.view_model.saves,
                    Some(&self.active_save_id),
                    &mut self.saves_view,
                );
            });
        match action {
            SavesAction::None => {}
            SavesAction::Refresh => {
                let _ = self.bridge.try_send_command(UiCommand::ListSaves);
            }
            SavesAction::Switch(save_id) => {
                if save_id != self.active_save_id {
                    match self.bridge.switch_save(save_id.clone()) {
                        Ok(_) => {
                            self.active_save_id = save_id;
                            self.active_request_id = None;
                            self.view_model.status_message = "Đang chuyển bản lưu…".to_string();
                        }
                        Err(err) => {
                            self.view_model.status_message =
                                format!("Không chuyển được bản lưu: {err:?}");
                        }
                    }
                }
            }
            SavesAction::Rename { save_id, new_title } => {
                let _ = self
                    .bridge
                    .try_send_command(UiCommand::RenameSave { save_id, new_title });
            }
        }
    }

    /// Xử lý nút trên transcript: thử lại lượt cuối, phân nhánh, tải thêm lượt cũ (T35).
    fn handle_transcript_action(&mut self, action: TranscriptAction) {
        match action {
            TranscriptAction::None => {}
            TranscriptAction::RetryLastTurn => {
                if self.composer.busy {
                    self.view_model.status_message =
                        "Đang có lượt chạy — hãy đợi hoặc huỷ trước khi thử lại.".to_string();
                    return;
                }
                let _ = self.bridge.try_send_command(UiCommand::RewindLastTurn {
                    save_id: self.active_save_id.clone(),
                    operation_id: uuid::Uuid::new_v4(),
                    new_rng_branch: false,
                });
                self.view_model.status_message = "Đang tạo nhánh thử lại…".to_string();
            }
            TranscriptAction::BranchFromTurn { turn_id, revision } => {
                if self.composer.busy {
                    self.view_model.status_message =
                        "Đang có lượt chạy — hãy đợi hoặc huỷ trước khi phân nhánh.".to_string();
                    return;
                }
                let _ = self.bridge.try_send_command(UiCommand::BranchFromTurn {
                    save_id: self.active_save_id.clone(),
                    operation_id: uuid::Uuid::new_v4(),
                    target_revision: revision,
                    new_title: format!("Nhánh từ lượt {turn_id}"),
                });
                self.view_model.status_message = format!("Đang phân nhánh từ lượt {turn_id}…");
            }
            TranscriptAction::LoadOlder => {
                let before = self
                    .view_model
                    .turns
                    .first()
                    .map(|t| t.turn_id.as_u64() as i64);
                let _ = self
                    .bridge
                    .try_send_command(UiCommand::FetchTranscriptPage {
                        save_id: self.active_save_id.clone(),
                        before_turn_id: before,
                        limit: crate::storage::snapshot_reader::TRANSCRIPT_PAGE_SIZE,
                    });
                self.transcript_paging.loading = true;
            }
        }
    }

    /// Dịch một hành động của hộp tìm kiếm (T43) thành lệnh engine hoặc thao tác UI.
    fn handle_search_action(&mut self, action: SearchPanelAction) {
        match action {
            SearchPanelAction::None => {}
            SearchPanelAction::Close => self.search_panel.close(),
            SearchPanelAction::Search { query, offset } => {
                let _ = self.bridge.try_send_command(UiCommand::SearchTranscript {
                    save_id: self.active_save_id.clone(),
                    query: query.clone(),
                    offset,
                    page_size: self.search_panel.page_size,
                });
                self.view_model.status_message = format!("Đang tìm '{query}'…");
            }
            SearchPanelAction::JumpTo { turn_id, ordinal } => {
                // Transcript đã commit là chỉ đọc: "nhảy tới" chỉ cuộn tới lượt và
                // đánh dấu đoạn khớp, **không** mở editor, không đổi revision.
                self.view_model.status_message =
                    format!("Đã tới lượt {turn_id}, đoạn {ordinal} trong truyện.");
            }
        }
    }

    /// Vẽ hộp tìm kiếm transcript (T43). Trả `true` khi hộp đang mở, để chặn phím tắt
    /// của Composer cướp phím gõ.
    fn render_search_window(&mut self, ctx: &egui::Context) -> bool {
        if !self.search_panel.should_render() {
            return false;
        }
        // `tick` chỉ phát truy vấn sau khi người chơi ngừng gõ — không gọi mỗi keystroke.
        let action = self.search_panel.tick(std::time::Instant::now());
        self.handle_search_action(action);

        let mut open = true;
        let mut requested: Option<SearchPanelAction> = None;
        egui::Window::new("Tìm trong truyện")
            .open(&mut open)
            .resizable(true)
            .default_width(460.0)
            .show(ctx, |ui| {
                let mut query = self.search_panel.query.clone();
                let response = ui.add(
                    egui::TextEdit::singleline(&mut query)
                        .hint_text("Nhập ít nhất 2 ký tự…")
                        .desired_width(f32::INFINITY),
                );
                if response.changed() {
                    self.search_panel
                        .set_query(query, std::time::Instant::now());
                }
                if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    requested = Some(self.search_panel.submit_now());
                }

                if self.search_panel.hint_too_short() {
                    ui.weak("Cần ít nhất 2 ký tự để tìm.");
                    return;
                }
                if self.search_panel.loading {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Đang tìm…");
                    });
                    return;
                }
                let Some(result) = self.search_panel.result.clone() else {
                    ui.weak("Chưa có kết quả.");
                    return;
                };
                ui.horizontal(|ui| {
                    ui.label(self.search_panel.page_label());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Sau ▶").clicked() {
                            requested = Some(self.search_panel.next_page());
                        }
                        if ui.button("◀ Trước").clicked() {
                            requested = Some(self.search_panel.prev_page());
                        }
                    });
                });
                ui.separator();
                if result.hits.is_empty() {
                    ui.weak(format!("Không tìm thấy '{}'.", result.query));
                    return;
                }
                egui::ScrollArea::vertical()
                    .max_height(340.0)
                    .show(ui, |ui| {
                        for hit in &result.hits {
                            let label = format!(
                                "Lượt {} · {} · {}",
                                hit.turn_id, hit.source_label, hit.snippet
                            );
                            if ui.selectable_label(false, label).clicked() {
                                requested = Some(SearchPanelAction::JumpTo {
                                    turn_id: hit.turn_id,
                                    ordinal: hit.ordinal,
                                });
                            }
                        }
                    });
            });
        if !open {
            self.search_panel.close();
        }
        if let Some(action) = requested
            && action != SearchPanelAction::None
        {
            self.handle_search_action(action);
        }
        self.search_panel.should_render()
    }

    pub fn render_ui(&mut self, ui: &mut egui::Ui) {
        self.process_engine_events();

        if ui.ctx().input(|i| i.viewport().close_requested()) && !self.shutdown_dispatched {
            self.shutdown_dispatched = true;
            self.bridge.shutdown();
        }

        let effective_focus = if self.focus != FocusedEditorKind::None {
            self.focus
        } else if self.menu_popup_active {
            self.last_editable_focus
        } else {
            FocusedEditorKind::None
        };
        let edit_caps = compute_edit_capabilities(
            effective_focus,
            &self.composer.undo_stack,
            self.composer_has_selection(ui.ctx()),
        );

        // Ctrl+F mở hộp tìm kiếm từ bất kỳ đâu trong màn chơi (T43).
        if ui.ctx().input(|i| {
            i.modifiers.command_only()
                && i.key_pressed(egui::Key::F)
                && self.active_screen == ActiveScreen::Playing
        }) {
            self.search_panel.open();
        }
        let search_open = self.render_search_window(ui.ctx());

        let menu_open = self.render_menu_bar(ui, edit_caps);

        Panel::bottom("status_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.view_model.status_message);
                // Kế hoạch đã "Để sau" vẫn đang được engine chờ duyệt: phải có đường mở lại,
                // nếu không lượt treo tới hết phiên mà người chơi không biết vì sao.
                if self.plan_approval.has_hidden_prompt()
                    && ui
                        .button("Duyệt kế hoạch đang chờ…")
                        .on_hover_text("Mở lại hộp duyệt của kế hoạch bạn đã để sau")
                        .clicked()
                {
                    self.plan_approval.reopen();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.weak(format!("gen {}", self.bridge.current_generation()));
                });
            });
        });

        match self.active_screen {
            ActiveScreen::Playing => {
                if self.saves_panel_open {
                    self.render_saves_side_panel(ui);
                }
                self.render_branch_tree_panel(ui);
                self.render_notes_panel(ui);
                let mut used_item = None;
                let paging = self.transcript_paging;
                let out = CentralPanel::default()
                    .show(ui, |ui| {
                        render_workspace_layout(
                            ui,
                            &self.view_model,
                            &mut self.composer,
                            &mut self.layout,
                            &mut self.focus,
                            &self.font_config,
                            &mut used_item,
                            &mut self.progress,
                            paging,
                        )
                    })
                    .inner;
                if let Some(item) = used_item {
                    self.use_item_from_inventory(&item);
                }
                if let Some(click) = out.attribute_spend {
                    self.spend_attribute_point(click);
                }

                match out.progress {
                    ProgressPanelAction::None => {}
                    ProgressPanelAction::ToggleLevel => {
                        self.progress.toggle_level();
                    }
                    ProgressPanelAction::Clear => {
                        self.progress.clear();
                    }
                }

                match out.composer {
                    ComposerOutputAction::None => {}
                    ComposerOutputAction::Submit(snapshot) => {
                        self.submit_composer_snapshot(snapshot);
                    }
                    ComposerOutputAction::CancelTurn => {
                        if let Some(req_id) = self.active_request_id.clone() {
                            let _ = self.bridge.cancel_turn(self.active_save_id.clone(), req_id);
                        }
                    }
                }
                self.handle_transcript_action(out.transcript);
            }
            ActiveScreen::WorldSetup => {
                self.focus = FocusedEditorKind::None;
                let setup_action = CentralPanel::default()
                    .show(ui, |ui| {
                        render_world_setup_view(ui, &mut self.world_setup, &mut self.focus)
                    })
                    .inner;

                match setup_action {
                    WorldSetupAction::None => {}
                    WorldSetupAction::GeneratePreview | WorldSetupAction::Regenerate => {
                        if self.world_setup.sync_seed_from_input().is_ok()
                            && let Ok(req_id) =
                                RequestId::new(format!("draft_{}", uuid::Uuid::new_v4()))
                            && let Ok(request) = self.world_setup.vm.begin_generate(req_id.clone())
                            && let Err(err) =
                                self.bridge.try_send_command(UiCommand::GenerateWorldDraft {
                                    request_id: req_id,
                                    request: Box::new(request),
                                })
                        {
                            self.world_setup.vm.apply_failure(format!(
                                "Không thể gửi yêu cầu tạo thế giới: {err:?}"
                            ));
                        }
                    }
                    WorldSetupAction::Confirm => {
                        if let Some((save_id, operation_id, draft)) =
                            self.world_setup.vm.begin_confirm()
                            && let Err(err) =
                                self.bridge.try_send_command(UiCommand::ConfirmWorldDraft {
                                    save_id,
                                    operation_id,
                                    draft: Box::new(draft),
                                })
                        {
                            self.world_setup.vm.apply_failure(format!(
                                "Không thể gửi yêu cầu khởi tạo bản lưu: {err:?}"
                            ));
                        }
                    }
                    WorldSetupAction::Cancel => {
                        self.cancel_world_setup();
                    }
                }
            }
        }

        if self.focus != FocusedEditorKind::None {
            self.last_editable_focus = self.focus;
        } else if !menu_open {
            self.last_editable_focus = FocusedEditorKind::None;
        }
        let clone_prompt_open = self.render_clone_prompt(ui.ctx());
        let plan_modal_open = self.render_plan_approval_window(ui.ctx());
        let notes_open = self.render_notes_windows(ui.ctx());
        let settings_open = self.render_settings_and_dialogs(ui.ctx());
        self.menu_popup_active = menu_open
            || search_open
            || clone_prompt_open
            || plan_modal_open
            || notes_open
            || settings_open;
    }

    /// Vẽ các cửa sổ ghi chú người chơi (T70–T74): sổ tay bí ẩn và sổ quan hệ.
    /// Trả `true` khi còn cửa sổ đang mở.
    fn render_notes_windows(&mut self, ctx: &egui::Context) -> bool {
        self.ensure_notes_cache();
        let mut any_open = false;

        let notebook_action = render_mystery_notebook(
            ctx,
            &mut self.mystery_notebook,
            &self.mystery_questions,
            &self.mystery_clues,
            &self.claim_links,
        );
        any_open |= self.mystery_notebook.open;
        self.handle_notebook_action(notebook_action);

        let roster_rows = self.roster_rows();
        let roster_action = render_roster_window(ctx, &mut self.roster, &roster_rows);
        any_open |= self.roster.is_open();
        match roster_action {
            RosterAction::None => {}
            RosterAction::SetFilter { filter } => self.roster.filter = filter,
            RosterAction::OpenEntity { entity_id } => {
                self.view_model.status_message = format!("Nhân vật đang chọn: {entity_id}");
            }
            RosterAction::OpenContract { contract_id } => {
                // Chưa có trình đọc hợp đồng ở M1 nên chỉ báo trạng thái thật.
                self.view_model.status_message =
                    format!("Hợp đồng {contract_id} chưa có màn chi tiết ở bản này.");
            }
        }
        any_open
    }

    /// Vẽ các panel ghi chú nội tuyến — phải nằm trong một panel của `ui`, không phải
    /// cửa sổ nổi (T70, T71, T73).
    fn render_notes_panel(&mut self, ui: &mut egui::Ui) {
        if !self.notes_windows_open {
            return;
        }
        let mut action = BookmarksPanelAction::None;
        Panel::right("notes_panel")
            .default_size(260.0)
            .show(ui, |ui| {
                if self
                    .recap_card
                    .visible_for(self.expected_base_revision.as_u64())
                {
                    match render_recap_card(ui, &mut self.recap_card, &self.font_config) {
                        RecapCardAction::None => {}
                        RecapCardAction::Dismiss => {
                            self.recap_card
                                .dismiss_for(self.expected_base_revision.as_u64());
                        }
                        RecapCardAction::OpenFullRecap => self.branch_tree_open = true,
                    }
                }
                ui.separator();
                action = render_bookmarks_panel(ui, &mut self.bookmarks, &self.bookmarks_cache);
                if self.misread_report.open {
                    ui.separator();
                    match render_misread_report_dialog(ui, &mut self.misread_report) {
                        MisreadReportAction::None => {}
                        MisreadReportAction::Cancel => self.misread_report.open = false,
                        MisreadReportAction::Submit => self.submit_misread_report(),
                    }
                }
            });
        self.handle_bookmarks_action(action);
    }

    /// Vẽ cửa sổ Cài đặt, Giới thiệu và Cập nhật (T50, T51, T69) cùng các panel phụ đề
    /// (T70–T74). Trả `true` khi còn cửa sổ đang mở để chặn phím tắt chen ngang.
    fn render_settings_and_dialogs(&mut self, ctx: &egui::Context) -> bool {
        let mut any_open = false;
        let settings_action =
            render_settings_window(ctx, &mut self.settings, &self.appearance, &self.preferences);
        self.handle_settings_action(ctx, settings_action);
        any_open |= self.settings.is_open();

        if self.about.should_render() {
            any_open = true;
            match self.about.render(ctx) {
                AboutDialogAction::None => {}
                AboutDialogAction::Close => self.about.close(),
                AboutDialogAction::OpenLink(url) => {
                    if let Err(error) = open_external_url(&url) {
                        self.view_model.status_message = format!("Không mở được liên kết: {error}");
                    }
                }
                AboutDialogAction::CopyVersionInfo(text) => ctx.copy_text(text),
                AboutDialogAction::CheckUpdates => self.start_manual_update_check(),
            }
        }

        let outcome = self.update_job.as_ref().and_then(|job| job.try_recv());
        if let Some(outcome) = outcome {
            self.update_job = None;
            self.update_dialog.present_manual(outcome, true);
        }
        if self.update_dialog.should_render() {
            any_open = true;
            match self.update_dialog.render(ctx) {
                UpdateDialogAction::None => {}
                UpdateDialogAction::Close => self.update_dialog.close(),
                UpdateDialogAction::OpenDownloadPage(url) => {
                    if let Err(error) = open_external_url(&url) {
                        self.view_model.status_message = format!("Không mở được liên kết: {error}");
                    }
                }
                UpdateDialogAction::SkipVersion(version) => {
                    self.preferences.skipped_update_version = Some(version.to_string());
                    self.persist_preferences();
                    self.update_dialog.close();
                }
                UpdateDialogAction::RemindLater => self.update_dialog.dismiss(),
            }
        }
        any_open
    }

    /// Thi hành một [`SettingsAction`]: mọi thay đổi áp dụng ngay vào `preferences` và
    /// ghi xuống đĩa, riêng độ khó thuộc phạm vi save nên chỉ báo trạng thái.
    fn handle_settings_action(&mut self, ctx: &egui::Context, action: SettingsAction) {
        match action {
            SettingsAction::None => {}
            SettingsAction::Apply => {
                self.preferences = self.settings.apply();
                self.apply_appearance(ctx);
                self.persist_preferences();
            }
            SettingsAction::Cancel => {
                self.preferences = self.settings.cancel();
                self.apply_appearance(ctx);
            }
            SettingsAction::ResetGroup { group } => {
                self.view_model.status_message = format!("Đã đưa nhóm {group} về mặc định.");
            }
            SettingsAction::ThemeChanged(theme) => {
                self.theme = theme;
                self.preferences.theme = theme;
                self.apply_appearance(ctx);
                self.persist_preferences();
            }
            SettingsAction::FontSlotChanged { slot, family } => {
                let config = &mut self.font_config;
                match slot.as_str() {
                    crate::ui::settings_window::FONT_SLOT_STORY => config.story_font = family,
                    crate::ui::settings_window::FONT_SLOT_COMPOSER => config.composer_font = family,
                    crate::ui::settings_window::FONT_SLOT_UI => config.ui_font = family,
                    crate::ui::settings_window::FONT_SLOT_LOG => config.log_font = family,
                    _ => {}
                }
                self.preferences.fonts = config.clone();
                self.apply_appearance(ctx);
                self.persist_preferences();
            }
            SettingsAction::StreamModeChanged(mode) => {
                self.preferences.stream_mode = mode;
                self.view_model.status_message = format!(
                    "Chế độ stream: {} (áp dụng từ lượt kế tiếp).",
                    crate::ui::settings_window::stream_mode_label(mode)
                );
                self.persist_preferences();
            }
            SettingsAction::DifficultyChanged(preset) => {
                self.view_model.status_message =
                    "Độ khó thuộc bản lưu; thay đổi có hiệu lực sau khi lưu lượt.".to_string();
                let _ = preset;
            }
            SettingsAction::OpenUpdateDialog => self.start_manual_update_check(),
            SettingsAction::SaveProviderProfile { profile, api_key } => {
                match self.save_ai_provider_profile(*profile, api_key) {
                    Ok(message) => {
                        self.settings.finish_probe(message, true);
                        self.view_model.status_message =
                            "Đã lưu hồ sơ nhà cung cấp AI.".to_string();
                    }
                    Err(message) => self.settings.finish_probe(message, false),
                }
            }
            SettingsAction::ProbeProvider { profile, api_key } => {
                let cmd = UiCommand::ProbeAiProvider { profile, api_key };
                if let Err(err) = self.bridge.try_send_command(cmd) {
                    self.settings
                        .finish_probe(format!("Không gửi được lệnh kiểm tra: {err:?}"), false);
                }
            }
        }
    }

    /// Ghi hồ sơ + khoá vào đĩa/kho khoá rồi đổi provider đang chạy.
    ///
    /// Thứ tự cố ý: cất khoá **trước** — nếu cất khoá lỗi hay adapter mới không dựng được
    /// thì không động tới `providers.toml`, app vẫn chạy với provider cũ. Thành công thì
    /// cả hai đã khớp nhau và lượt kế tiếp dùng ngay, không phải khởi động lại.
    fn save_ai_provider_profile(
        &mut self,
        profile: crate::ai::provider::ProviderProfileConfig,
        api_key: Option<String>,
    ) -> Result<String, String> {
        let mut key_note = "giữ khoá đã lưu".to_string();
        if let Some(key) = api_key.as_deref() {
            crate::platform::provider_profile::validate_api_key(key).map_err(|e| e.to_string())?;
            let (store, status) = crate::platform::credentials::resolve_secret_store();
            store
                .set_api_key(&profile.provider_id, key)
                .map_err(|e| format!("Không cất được khoá API: {e}"))?;
            key_note = format!("khoá đã cất vào {}", status.message_vi());
        }

        let paths = AppPaths::new();
        let path = paths.providers_toml_path();
        crate::platform::live_provider::save_first_profile(&path, &profile)?;

        match crate::platform::live_provider::build_live_provider(&path) {
            Ok(provider) => {
                // Đổi provider ngay trong backend đang chạy; nếu đang dùng backend khác
                // (test) thì chỉ báo đã lưu tệp.
                if !self.bridge.swap_database_provider(provider) {
                    return Ok(format!(
                        "Đã lưu hồ sơ '{}' ({key_note}); backend hiện tại không hỗ trợ đổi nóng.",
                        profile.provider_id
                    ));
                }
                Ok(format!(
                    "Đã lưu hồ sơ '{}' ({key_note}). Lượt kế tiếp dùng ngay.",
                    profile.provider_id
                ))
            }
            Err(message) => {
                // Chưa có key trong kho khoá/env: tệp vẫn đã ghi đúng, chỉ là chưa gọi được.
                Ok(format!(
                    "Đã lưu hồ sơ '{}'. Chưa gọi AI được: {message}",
                    profile.provider_id
                ))
            }
        }
    }

    /// Áp bảng màu + phông chữ hiện tại lên `egui`.
    fn apply_appearance(&mut self, ctx: &egui::Context) {
        self.appearance
            .apply_to_egui(ctx, self.theme, &self.font_config);
    }

    /// Nạp lại dấu trang, câu hỏi bí ẩn và manh mối khi đổi bản lưu.
    ///
    /// `user_notes.sqlite` là kho phụ **tách rời** khỏi `world.sqlite` (T70): đọc lỗi
    /// chỉ làm rỗng cache, không bao giờ chặn màn chơi.
    fn ensure_notes_cache(&mut self) {
        let save_id = self.active_save_id.as_str().to_string();
        if self.notes_cache_save.as_deref() == Some(save_id.as_str()) {
            return;
        }
        self.notes_cache_save = Some(save_id);
        self.bookmarks_cache.clear();
        self.mystery_questions.clear();
        self.mystery_clues.clear();
        self.claim_links.clear();

        let save_dir = AppPaths::new().save_dir(&self.active_save_id);
        let conn = match crate::storage::user_notes_store::open_user_notes_for_save(&save_dir) {
            Ok(conn) => conn,
            Err(error) => {
                tracing::warn!(%error, "không mở được user_notes.sqlite");
                return;
            }
        };
        let save_id = self.active_save_id.as_str();
        match crate::storage::user_notes_store::list_bookmarks(&conn, save_id) {
            Ok(rows) => self.bookmarks_cache = rows,
            Err(error) => tracing::warn!(%error, "không đọc được dấu trang"),
        }
        match crate::storage::user_notes_store::list_mystery_questions(&conn, save_id) {
            Ok(rows) => self.mystery_questions = rows,
            Err(error) => tracing::warn!(%error, "không đọc được câu hỏi bí ẩn"),
        }
        self.reload_mystery_clues(&conn);
    }

    /// Đọc manh mối của câu hỏi đang chọn trong sổ tay bí ẩn.
    fn reload_mystery_clues(&mut self, conn: &rusqlite::Connection) {
        self.mystery_clues.clear();
        let Some(question_id) = self.mystery_notebook.selected_question.clone() else {
            return;
        };
        match crate::storage::user_notes_store::list_mystery_clues(conn, &question_id) {
            Ok(rows) => self.mystery_clues = rows,
            Err(error) => tracing::warn!(%error, "không đọc được manh mối"),
        }
    }

    /// Chạy một thao tác ghi trên `user_notes.sqlite` của bản lưu đang mở.
    fn with_user_notes<T>(
        &mut self,
        f: impl FnOnce(&rusqlite::Connection) -> Result<T, crate::storage::UserNotesError>,
    ) -> Option<T> {
        let save_dir = AppPaths::new().save_dir(&self.active_save_id);
        let conn = match crate::storage::user_notes_store::open_user_notes_for_save(&save_dir) {
            Ok(conn) => conn,
            Err(error) => {
                self.view_model.status_message = format!("Không mở được ghi chú: {error}");
                return None;
            }
        };
        match f(&conn) {
            Ok(value) => Some(value),
            Err(error) => {
                self.view_model.status_message = format!("Không ghi được ghi chú: {error}");
                None
            }
        }
    }

    /// Thi hành một [`MysteryNotebookAction`] (T72).
    fn handle_notebook_action(&mut self, action: MysteryNotebookAction) {
        let save_id = self.active_save_id.as_str().to_string();
        let now = crate::storage::migrations::chrono_now_iso();
        match action {
            MysteryNotebookAction::None => {}
            MysteryNotebookAction::AddQuestion { question } => {
                let created = self.with_user_notes(|conn| {
                    crate::storage::user_notes_store::insert_mystery_question(
                        conn, &save_id, &question, None, &now,
                    )
                });
                if created.is_some() {
                    self.notes_cache_save = None;
                    self.ensure_notes_cache();
                }
            }
            MysteryNotebookAction::CloseQuestion { question_id } => {
                let closed = self.with_user_notes(|conn| {
                    crate::storage::user_notes_store::set_mystery_question_status(
                        conn,
                        &question_id,
                        "closed",
                        &now,
                    )
                });
                if closed.is_some() {
                    self.notes_cache_save = None;
                    self.ensure_notes_cache();
                }
            }
            MysteryNotebookAction::PinClue {
                question_id,
                clue_id,
            } => {
                // Manh mối do engine sinh kèm claim; UI chỉ chọn câu hỏi để xem nên
                // không có đường ghim thủ công ở M1.
                self.view_model.status_message =
                    format!("Manh mối {clue_id} của câu hỏi {question_id} chỉ đọc ở bản này.");
            }
            MysteryNotebookAction::SetHypothesis {
                question_id,
                hypothesis,
            } => {
                let _ = (question_id, hypothesis);
                self.view_model.status_message =
                    "Chưa đổi được giả thuyết sau khi tạo câu hỏi ở bản này.".to_string();
            }
            MysteryNotebookAction::OpenClaim { claim_id } => {
                self.view_model.status_message =
                    format!("Claim {claim_id} chưa có màn chi tiết ở bản này.");
            }
        }
    }

    /// Dựng danh sách quan hệ cho sổ quan hệ (T64) từ ảnh chụp trạng thái hiện có.
    fn roster_rows(&self) -> Vec<RosterRow> {
        let Some(panel) = &self.view_model.status_panel else {
            return Vec::new();
        };
        panel
            .relationships
            .iter()
            .map(|rel| {
                let mut row =
                    RosterRow::unknown_observation(rel.target_id.clone(), rel.target_name.clone());
                row.contract_kind = Some(rel.category_label.clone());
                row.is_contract_active = rel.trust > 0;
                row
            })
            .collect()
    }

    /// Thi hành một [`BookmarksPanelAction`] (T71).
    fn handle_bookmarks_action(&mut self, action: BookmarksPanelAction) {
        let save_id = self.active_save_id.as_str().to_string();
        let now = crate::storage::migrations::chrono_now_iso();
        match action {
            BookmarksPanelAction::None => {}
            BookmarksPanelAction::Create => {
                let Some(last_turn) = self.view_model.turns.last() else {
                    self.view_model.status_message = "Chưa có lượt nào để đánh dấu.".to_string();
                    return;
                };
                let anchor = crate::storage::user_notes_store::BookmarkAnchor::for_event(
                    last_turn.request_id.as_str(),
                );
                let title = self.bookmarks.draft_title.trim().to_string();
                let note = self.bookmarks.draft_note.trim().to_string();
                let note = (!note.is_empty()).then_some(note);
                let created = self.with_user_notes(|conn| {
                    crate::storage::user_notes_store::insert_bookmark(
                        conn,
                        &save_id,
                        &anchor,
                        &title,
                        note.as_deref(),
                        &now,
                    )
                });
                if created.is_some() {
                    self.bookmarks.clear_draft();
                    self.notes_cache_save = None;
                    self.ensure_notes_cache();
                }
            }
            BookmarksPanelAction::Update(bookmark_id) => {
                let title = self.bookmarks.draft_title.trim().to_string();
                let title = (!title.is_empty()).then_some(title);
                let updated = self.with_user_notes(|conn| {
                    crate::storage::user_notes_store::update_bookmark(
                        conn,
                        &bookmark_id,
                        title.as_deref(),
                        None,
                        &now,
                    )
                });
                if updated.is_some() {
                    self.notes_cache_save = None;
                    self.ensure_notes_cache();
                }
            }
            BookmarksPanelAction::Delete(bookmark_id) => {
                let deleted = self.with_user_notes(|conn| {
                    crate::storage::user_notes_store::delete_bookmark(conn, &bookmark_id)
                });
                if deleted.is_some() {
                    self.notes_cache_save = None;
                    self.ensure_notes_cache();
                }
            }
            BookmarksPanelAction::JumpTo(bookmark_id) => {
                self.view_model.status_message = format!("Dấu trang đang chọn: {bookmark_id}");
            }
        }
    }

    /// Ghi báo cáo "AI hiểu sai ý tôi" vào `user_notes.sqlite` (T74).
    fn submit_misread_report(&mut self) {
        if !self.misread_report.can_submit() {
            return;
        }
        let Some(turn) = self.view_model.turns.last() else {
            self.view_model.status_message = "Chưa có lượt nào để báo cáo.".to_string();
            return;
        };
        let report = crate::storage::user_notes_store::MisreadReport {
            report_id: uuid::Uuid::new_v4().to_string(),
            save_id: self.active_save_id.as_str().to_string(),
            turn_id: turn.turn_id.as_u64().to_string(),
            request_id: turn.request_id.as_str().to_string(),
            revision: turn.revision.as_u64() as i64,
            message_id: turn.request_id.as_str().to_string(),
            block_ordinal: 0,
            issue_kind: self.misread_report.issue_kind.clone(),
            user_note: Some(self.misread_report.note.trim().to_string())
                .filter(|note| !note.is_empty()),
            created_at_utc: crate::storage::migrations::chrono_now_iso(),
        };
        let written = self.with_user_notes(|conn| {
            crate::storage::user_notes_store::insert_misread_report(conn, &report)
        });
        if written.is_some() {
            self.misread_report.open = false;
            self.misread_report.note.clear();
            self.view_model.status_message = "Đã ghi báo cáo hiểu sai để xem lại sau.".to_string();
        }
    }

    /// Vẽ cây nhánh bản lưu (T73) trong panel bên trái.
    fn render_branch_tree_panel(&mut self, ui: &mut egui::Ui) {
        if !self.branch_tree_open {
            return;
        }
        let rows: Vec<BranchRow> = self
            .view_model
            .saves
            .iter()
            .map(|save| BranchRow {
                save_id: save.save_id.as_str().to_string(),
                display_name: save.title.clone(),
                lineage_root_id: match &save.parent_save_id {
                    Some(parent) => parent.as_str().to_string(),
                    None => save.save_id.as_str().to_string(),
                },
                parent_save_id: save.parent_save_id.as_ref().map(|v| v.as_str().to_string()),
                parent_revision: None,
                parent_turn_id: None,
                branch_kind: save.branch_kind.clone(),
                branch_note: None,
            })
            .collect();
        let forest = build_branch_forest(&rows);
        let mut action = BranchTreeAction::None;
        Panel::left("branch_tree")
            .default_size(240.0)
            .show(ui, |ui| {
                action = render_branch_tree(ui, &mut self.branch_tree, &forest);
            });
        match action {
            BranchTreeAction::None => {}
            BranchTreeAction::SelectNode { save_id } => {
                self.branch_tree.selected = Some(save_id);
            }
            BranchTreeAction::OpenSave { save_id } => {
                if let Ok(save_id) = SaveId::new(save_id)
                    && self.bridge.switch_save(save_id.clone()).is_ok()
                {
                    self.active_save_id = save_id;
                    self.active_request_id = None;
                }
            }
            BranchTreeAction::RenameSave { save_id } => {
                self.saves_panel_open = true;
                self.view_model.status_message =
                    format!("Chọn bản lưu {save_id} rồi bấm Đổi tên trong panel bản lưu.");
            }
            BranchTreeAction::ExportSave { save_id } => {
                if let Ok(save_id) = SaveId::new(save_id) {
                    self.active_save_id = save_id;
                    self.request_export_archive();
                }
            }
        }
    }

    /// Vẽ hộp thoại duyệt kế hoạch (T75) và gửi quyết định của người chơi về Engine.
    /// Trả `true` khi hộp đang mở (để chặn phím tắt chen ngang).
    fn render_plan_approval_window(&mut self, ctx: &egui::Context) -> bool {
        if !self.plan_approval.open {
            return false;
        }
        let Some(request_id) = self.active_request_id.clone() else {
            // Không còn lượt nào đang chạy: đóng hộp thay vì để người chơi bấm nút vô vọng.
            self.plan_approval.close();
            return false;
        };
        let Some(prompt) = self.plan_approval.prompt.clone() else {
            self.plan_approval.close();
            return false;
        };
        let locked_hash = prompt.locked_plan_hash_hex.clone();
        let decision =
            render_plan_approval_modal(ctx, &mut self.plan_approval, locked_hash.as_deref());
        let Some(decision) = decision else {
            return true;
        };
        let save_id = self.active_save_id.clone();
        let generation = self.plan_approval_generation;
        let command = match decision {
            PendingPlanDecision::Approve => UiCommand::ApprovePlan {
                save_id,
                request_id,
                expected_base_revision: self.expected_base_revision,
                generation,
                approved_plan_hash: prompt.locked_plan_hash_hex.clone().unwrap_or_default(),
            },
            PendingPlanDecision::Reject { reason } => {
                self.plan_approval.close();
                self.view_model.status_message = if reason.is_empty() {
                    "Đã hủy kế hoạch; ô soạn đã sạch.".to_string()
                } else {
                    format!("Đã hủy kế hoạch: {reason}")
                };
                UiCommand::RejectOrEditPlan {
                    save_id,
                    request_id,
                    generation,
                    edited_plan_json: None,
                }
            }
            PendingPlanDecision::EditAndResume { edited_plan_json } => {
                self.plan_approval.close();
                UiCommand::RejectOrEditPlan {
                    save_id,
                    request_id,
                    generation,
                    edited_plan_json: Some(edited_plan_json),
                }
            }
            PendingPlanDecision::Defer => {
                // Chỉ ẩn hộp thoại: engine vẫn đứng chờ quyết định, nên nếu xoá `prompt`
                // thì lượt treo vô hạn mà không còn đường duyệt lại (NHAT-KY 118).
                self.plan_approval.defer();
                self.view_model.status_message =
                    "Đã ẩn kế hoạch đang chờ — bấm nút trên thanh trạng thái để mở lại."
                        .to_string();
                return false;
            }
        };
        if let Err(err) = self.bridge.try_send_command(command) {
            self.view_model.status_message = format!("Không gửi được quyết định duyệt: {err:?}");
        }
        true
    }
}

impl eframe::App for YourTruyenApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render_ui(ui);
    }
}

/// Nhãn tiếng Việt cho `character_abilities.state` hiển thị trong panel Trạng thái.
fn skill_state_label(state: &str) -> &'static str {
    match state {
        "learned" => "đã học",
        "available" => "dùng được",
        "sealed" => "bị phong ấn",
        "awakening" => "đang thức tỉnh",
        "forgotten" => "đã quên",
        "locked" => "chưa mở",
        _ => "chưa rõ",
    }
}
