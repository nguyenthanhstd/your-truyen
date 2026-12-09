//! Cửa sổ **Cài đặt** (T45 + T50 + T51 + T53).
//!
//! Cửa sổ này là **bản xem trước**: mọi thay đổi nằm trong bản nháp
//! ([`PreferencesEditor`]), chỉ khi người chơi bấm `Áp dụng` mới phát
//! [`SettingsAction::Apply`] để `app.rs` ghi xuống đĩa. `Hủy` khôi phục bản nháp từ
//! ảnh chụp đã áp gần nhất nên `is_dirty()` trở lại `false`.
//!
//! Hai nhóm tuỳ chọn **thuộc phạm vi save** là độ khó và hồ sơ nhân vật: chúng
//! **không** nằm trong `LocalPreferences` (xem `SaveScopedPreferences`), nên cửa sổ
//! giữ bản nháp riêng và chỉ trả về qua [`SettingsAction::DifficultyChanged`].
//! Không nhánh nào tự ghi đĩa hay tự gọi AI.

use eframe::egui;

use crate::ai::streaming::StreamMode;
use crate::domain::character_profile::{CharacterProfile, MeasurementMm, ProfileError, WeightGram};
use crate::domain::difficulty::DifficultyPreset;
use crate::platform::appearance::{AppearanceService, FontSlotsConfig, ThemeChoice};
use crate::platform::preferences::{
    LocalPreferences, PreferenceDiff, PreferenceGroup, PreferencesEditor, ThemeMode,
};
use crate::ui::editor_history::FocusedEditorKind;

/// Định danh ổn định cho `egui` memory và cho test.
pub const SETTINGS_WINDOW_ID: &str = "settings_window";
/// Tiêu đề cửa sổ.
pub const SETTINGS_WINDOW_TITLE: &str = "Cài đặt";

/// Khoá ổn định của bốn tab.
pub const SETTINGS_TAB_APPEARANCE: &str = "appearance";
pub const SETTINGS_TAB_AI: &str = "ai";
pub const SETTINGS_TAB_DIFFICULTY: &str = "difficulty";
pub const SETTINGS_TAB_PROFILE: &str = "profile";

/// Nhãn tab.
pub const LABEL_TAB_APPEARANCE: &str = "Giao diện";
pub const LABEL_TAB_AI: &str = "AI & mức độ chơi";
pub const LABEL_TAB_DIFFICULTY: &str = "Mức độ chơi";
pub const LABEL_TAB_GENERAL: &str = "Cài đặt chung";

/// Nhãn nút và nhãn nhóm.
pub const LABEL_APPLY: &str = "Áp dụng";
pub const LABEL_CANCEL: &str = "Hủy";
pub const LABEL_RESET_DEFAULTS: &str = "Khôi phục mặc định";
pub const LABEL_RESET_ALL: &str = "Tất cả";
pub const LABEL_UNSAVED: &str = "Có thay đổi chưa áp dụng";

/// Nhãn bốn slot phông chữ (T50).
pub const LABEL_STORY_FONT: &str = "Phông truyện";
pub const LABEL_COMPOSER_FONT: &str = "Phông nhập liệu";
pub const LABEL_UI_FONT: &str = "Phông giao diện";
pub const LABEL_LOG_FONT: &str = "Phông log";
pub const LABEL_DEFAULT_FONT: &str = "Phông nhúng mặc định";
pub const LABEL_FONT_SCALE: &str = "Cỡ chữ";

/// Khoá ổn định của bốn slot phông chữ — cũng là `slot` trong
/// [`SettingsAction::FontSlotChanged`].
pub const FONT_SLOT_STORY: &str = "story_font";
pub const FONT_SLOT_COMPOSER: &str = "composer_font";
pub const FONT_SLOT_UI: &str = "ui_font";
pub const FONT_SLOT_LOG: &str = "log_font";

/// Bảng `(khoá slot, nhãn hiển thị)` theo đúng thứ tự vẽ.
pub const FONT_SLOTS: [(&str, &str); 4] = [
    (FONT_SLOT_STORY, LABEL_STORY_FONT),
    (FONT_SLOT_COMPOSER, LABEL_COMPOSER_FONT),
    (FONT_SLOT_UI, LABEL_UI_FONT),
    (FONT_SLOT_LOG, LABEL_LOG_FONT),
];

/// Khoảng hợp lệ của tỷ lệ cỡ chữ, khớp `UiPreferences::FONT_SCALE_RANGE`.
pub const FONT_SCALE_RANGE: std::ops::RangeInclusive<u16> = 75..=200;

/// Nhãn nhóm độ khó và hồ sơ (thuộc phạm vi save, không phải `PreferenceGroup`).
pub const GROUP_DIFFICULTY: &str = "Mức độ chơi";
pub const GROUP_PROFILE: &str = "Hồ sơ nhân vật";

const LABEL_STREAM_MODE: &str = "Chế độ truyền dữ liệu";
const LABEL_MODEL: &str = "Mã model";
const LABEL_MODEL_HINT: &str = "Để trống để tầng AI tự chọn";
const LABEL_CHECK_UPDATES_STARTUP: &str = "Tự kiểm tra cập nhật khi khởi động";
const LABEL_OPEN_UPDATE_DIALOG: &str = "Kiểm tra cập nhật…";
const LABEL_NO_PROFILE: &str =
    "Chưa chọn nhân vật nào — hồ sơ chỉ sửa được khi đang mở một bàn chơi.";
const LABEL_PROFILE_NAME: &str = "Tên nhân vật";
const LABEL_PROFILE_HEIGHT: &str = "Chiều cao (cm)";
const LABEL_PROFILE_WEIGHT: &str = "Cân nặng (kg)";
const LABEL_PROFILE_PHYSIQUE: &str = "Thể chất";
const LABEL_PROFILE_PERSONALITY: &str = "Tính cách";
const LABEL_PROFILE_ORIGIN: &str = "Xuất thân";
const LABEL_PROFILE_BACKGROUND: &str = "Lai lịch";

const STREAM_MODE_LABELS: [(StreamMode, &str); 3] = [
    (StreamMode::Auto, "Tự động"),
    (StreamMode::On, "Bật"),
    (StreamMode::Off, "Tắt"),
];

/// Tab đang mở trong cửa sổ cài đặt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    Appearance,
    Ai,
    Difficulty,
    Profile,
}

impl SettingsTab {
    pub const ALL: [Self; 4] = [Self::Appearance, Self::Ai, Self::Difficulty, Self::Profile];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Appearance => SETTINGS_TAB_APPEARANCE,
            Self::Ai => SETTINGS_TAB_AI,
            Self::Difficulty => SETTINGS_TAB_DIFFICULTY,
            Self::Profile => SETTINGS_TAB_PROFILE,
        }
    }

    pub fn label_vi(self) -> &'static str {
        match self {
            Self::Appearance => LABEL_TAB_APPEARANCE,
            Self::Ai => LABEL_TAB_AI,
            Self::Difficulty => LABEL_TAB_DIFFICULTY,
            Self::Profile => LABEL_TAB_GENERAL,
        }
    }
}

/// Hành động do cửa sổ cài đặt phát ra. Không nhánh nào tự ghi đĩa.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SettingsAction {
    /// Chốt bản nháp; `app.rs` chịu trách nhiệm ghi `preferences.toml`.
    Apply,
    /// Bỏ bản nháp, khôi phục ảnh chụp đã áp.
    Cancel,
    /// Một nhóm trường (hoặc tất cả) vừa được đưa về mặc định.
    ResetGroup { group: String },
    /// Người chơi đổi bảng màu.
    ThemeChanged(ThemeChoice),
    /// Người chơi đổi phông của một slot; `family = None` là phông nhúng mặc định.
    FontSlotChanged {
        slot: String,
        family: Option<String>,
    },
    /// Người chơi đổi chế độ stream (có hiệu lực từ lượt kế tiếp).
    StreamModeChanged(StreamMode),
    /// Người chơi đổi độ khó — thuộc phạm vi save, không ghi vào `preferences.toml`.
    DifficultyChanged(DifficultyPreset),
    /// Mở hộp kiểm tra cập nhật (T69).
    OpenUpdateDialog,
    /// "Lưu hồ sơ": dựng hồ sơ từ bản nháp rồi giao `app.rs` ghi `providers.toml`,
    /// cất khoá (nếu có) vào kho khoá hệ điều hành và đổi provider đang chạy.
    SaveProviderProfile {
        profile: Box<crate::ai::provider::ProviderProfileConfig>,
        api_key: Option<String>,
    },
    /// "Kiểm tra kết nối": chỉ probe, không ghi đĩa và không đổi provider.
    ProbeProvider {
        profile: Box<crate::ai::provider::ProviderProfileConfig>,
        api_key: String,
    },
    /// Không có gì xảy ra trong khung hình này.
    #[default]
    None,
}

impl SettingsAction {
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}

/// Hành động tương ứng với việc đưa một nhóm về mặc định.
pub fn reset_group_action(group: PreferenceGroup) -> SettingsAction {
    SettingsAction::ResetGroup {
        group: group.label_vi().to_string(),
    }
}

/// Cắt tỷ lệ cỡ chữ về khoảng hợp lệ `75..=200`.
pub fn clamp_font_scale_percent(percent: u16) -> u16 {
    percent.clamp(*FONT_SCALE_RANGE.start(), *FONT_SCALE_RANGE.end())
}

/// Nhãn tiếng Việt của chế độ stream.
pub fn stream_mode_label(mode: StreamMode) -> &'static str {
    STREAM_MODE_LABELS
        .iter()
        .find(|(candidate, _)| *candidate == mode)
        .map(|(_, label)| *label)
        .unwrap_or("Tự động")
}

/// Bản nháp hồ sơ nhân vật: giữ **văn bản thô** để người chơi gõ dở không bị mất,
/// chỉ chuyển sang kiểu miền khi chốt.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProfileDraft {
    pub name: String,
    pub height_cm: String,
    pub weight_kg: String,
    pub physique: String,
    pub personality: String,
    pub origin: String,
    pub background: String,
}

impl ProfileDraft {
    /// Dựng bản nháp từ hồ sơ đã lưu, dùng dấu phẩy thập phân kiểu Việt Nam.
    pub fn from_profile(profile: &CharacterProfile) -> Self {
        Self {
            name: profile.name.clone(),
            height_cm: profile
                .height
                .map(|h| format_measure(h.as_cm(), 1))
                .unwrap_or_default(),
            weight_kg: profile
                .weight
                .map(|w| format_measure(w.as_kg(), 3))
                .unwrap_or_default(),
            physique: profile.physique.clone().unwrap_or_default(),
            personality: profile.personality.clone().unwrap_or_default(),
            origin: profile.origin.clone().unwrap_or_default(),
            background: profile.background.clone(),
        }
    }

    /// `true` khi bản nháp không khác hồ sơ đã lưu.
    pub fn matches_profile(&self, profile: &CharacterProfile) -> bool {
        *self == Self::from_profile(profile)
    }

    /// Chuyển bản nháp thành hồ sơ có kiểu, giữ nguyên `character_id` của `base`.
    ///
    /// Ô trống nghĩa là "chưa nhập" (`None`), khác hẳn `0`. Dấu phẩy thập phân được
    /// chấp nhận nhờ `MeasurementMm::parse_cm` / `WeightGram::parse_kg`.
    pub fn to_profile(&self, base: &CharacterProfile) -> Result<CharacterProfile, ProfileError> {
        let mut profile = base.clone();
        profile.name = self.name.trim().to_string();
        profile.height = parse_optional_cm(&self.height_cm)?;
        profile.weight = parse_optional_kg(&self.weight_kg)?;
        profile.physique = optional_text(&self.physique);
        profile.personality = optional_text(&self.personality);
        profile.origin = optional_text(&self.origin);
        profile.background = self.background.clone();
        Ok(profile)
    }
}

fn parse_optional_cm(raw: &str) -> Result<Option<MeasurementMm>, ProfileError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    MeasurementMm::parse_cm(trimmed).map(Some)
}

fn parse_optional_kg(raw: &str) -> Result<Option<WeightGram>, ProfileError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    WeightGram::parse_kg(trimmed).map(Some)
}

fn optional_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Định dạng số đo: bỏ số 0 thừa ở cuối rồi đổi dấu chấm thành dấu phẩy.
fn format_measure(value: f64, decimals: usize) -> String {
    let mut text = format!("{value:.decimals$}");
    if text.contains('.') {
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    text.replace('.', ",")
}

/// Trạng thái cửa sổ cài đặt: bản nháp + ảnh chụp đã áp cho cả ba phạm vi
/// (máy, save, hồ sơ).
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsWindowState {
    /// Cửa sổ có đang mở không.
    pub open: bool,
    /// Tab đang hiển thị.
    pub tab: SettingsTab,
    editor: PreferencesEditor,
    difficulty: DifficultyPreset,
    difficulty_saved: DifficultyPreset,
    profile_draft: Option<ProfileDraft>,
    profile_saved: Option<CharacterProfile>,
    /// Hồ sơ nhà cung cấp AI đang sửa (T05/T30). Không chứa khoá API.
    provider_draft: crate::platform::provider_profile::ProviderDraft,
    /// Ô khoá API: chỉ giữ trong bộ nhớ UI, xoá ngay sau khi gửi đi lưu/probe.
    provider_api_key: String,
    /// Trạng thái lần "Kiểm tra kết nối" gần nhất + đang chờ engine trả lời.
    provider_status: Option<String>,
    provider_probing: bool,
    system_fonts: Option<Vec<String>>,
    focus: FocusedEditorKind,
    notice: Option<String>,
}

impl Default for SettingsWindowState {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsWindowState {
    pub fn new() -> Self {
        let saved = LocalPreferences::default();
        Self {
            open: false,
            tab: SettingsTab::default(),
            editor: PreferencesEditor::new(saved),
            difficulty: DifficultyPreset::default(),
            difficulty_saved: DifficultyPreset::default(),
            profile_draft: None,
            profile_saved: None,
            provider_draft: Default::default(),
            provider_api_key: String::new(),
            provider_status: None,
            provider_probing: false,
            system_fonts: None,
            focus: FocusedEditorKind::None,
            notice: None,
        }
    }

    /// Mở cửa sổ ở đúng tab yêu cầu (dùng cho mục menu "Cài đặt…").
    pub fn open_at(&mut self, tab: SettingsTab) {
        self.tab = tab;
        self.open = true;
        self.notice = None;
    }

    /// Nạp hồ sơ provider trong `providers.toml` (chỉ đọc) để tab AI hiện đúng cấu hình cũ.
    pub fn set_provider_draft(&mut self, draft: crate::platform::provider_profile::ProviderDraft) {
        self.provider_draft = draft;
    }

    pub fn provider_draft(&self) -> &crate::platform::provider_profile::ProviderDraft {
        &self.provider_draft
    }

    /// Khoá vừa gõ trong ô API key; rỗng nghĩa là "giữ khoá cũ trong kho khoá".
    pub fn provider_api_key(&self) -> &str {
        &self.provider_api_key
    }

    /// Xoá khoá khỏi bộ nhớ UI ngay sau khi đã gửi vào kho khoá hệ điều hành.
    pub fn clear_provider_api_key(&mut self) {
        self.provider_api_key.clear();
    }

    /// Ghi lý do lần Kiểm tra kết nối vừa xong (do `app.rs` chuyển từ sự kiện engine).
    pub fn finish_probe(&mut self, message: String, reachable: bool) {
        self.provider_probing = false;
        self.provider_status = Some(if reachable {
            format!("✔ Kết nối thành công — {message}")
        } else {
            format!("✖ {message}")
        });
    }

    /// Mở cửa sổ với ảnh chụp tuỳ chọn cục bộ hiện tại làm cả bản nháp lẫn mốc so sánh.
    pub fn open_with_draft(&mut self, saved: LocalPreferences) {
        self.editor = PreferencesEditor::new(saved);
        self.open = true;
        self.notice = None;
    }

    /// Nạp độ khó thuộc phạm vi save (không nằm trong `preferences.toml`).
    pub fn set_save_difficulty(&mut self, preset: DifficultyPreset) {
        self.difficulty = preset;
        self.difficulty_saved = preset;
    }

    /// Nạp hồ sơ nhân vật thuộc phạm vi save làm mốc so sánh.
    pub fn set_profile(&mut self, profile: &CharacterProfile) {
        self.profile_draft = Some(ProfileDraft::from_profile(profile));
        self.profile_saved = Some(profile.clone());
    }

    /// Đồng bộ từ nguồn sự thật của ứng dụng khi người chơi chưa sửa gì.
    pub fn sync_from(&mut self, prefs: &LocalPreferences) {
        if self.is_dirty() {
            return;
        }
        if self.editor.saved() != prefs {
            self.editor = PreferencesEditor::new(prefs.clone());
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn close(&mut self) {
        self.open = false;
        self.focus = FocusedEditorKind::None;
    }

    pub fn tab(&self) -> SettingsTab {
        self.tab
    }

    pub fn focus(&self) -> FocusedEditorKind {
        self.focus
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Ảnh chụp đã áp gần nhất.
    pub fn saved(&self) -> &LocalPreferences {
        self.editor.saved()
    }

    pub fn draft(&self) -> &LocalPreferences {
        self.editor.draft()
    }

    pub fn draft_mut(&mut self) -> &mut LocalPreferences {
        self.editor.draft_mut()
    }

    pub fn diff(&self) -> Vec<PreferenceDiff> {
        self.editor.diff()
    }

    pub fn difficulty(&self) -> DifficultyPreset {
        self.difficulty
    }

    pub fn difficulty_saved(&self) -> DifficultyPreset {
        self.difficulty_saved
    }

    pub fn set_difficulty(&mut self, preset: DifficultyPreset) {
        self.difficulty = preset;
    }

    pub fn profile_draft(&self) -> Option<&ProfileDraft> {
        self.profile_draft.as_ref()
    }

    pub fn profile_draft_mut(&mut self) -> Option<&mut ProfileDraft> {
        self.profile_draft.as_mut()
    }

    /// Hồ sơ đã áp gần nhất (mốc để so sánh và để `Hủy` khôi phục).
    pub fn profile_saved(&self) -> Option<&CharacterProfile> {
        self.profile_saved.as_ref()
    }

    /// `true` khi có thay đổi chưa áp ở **bất kỳ** phạm vi nào.
    pub fn is_dirty(&self) -> bool {
        if self.editor.is_dirty() {
            return true;
        }
        if self.difficulty != self.difficulty_saved {
            return true;
        }
        match (&self.profile_draft, &self.profile_saved) {
            (Some(draft), Some(saved)) => !draft.matches_profile(saved),
            (None, None) => false,
            _ => true,
        }
    }

    /// Tỷ lệ cỡ chữ hiện tại suy ra từ cỡ phông truyện của bản nháp.
    pub fn font_scale_percent(&self) -> u16 {
        let base = FontSlotsConfig::default().story_size_pt;
        if base <= 0.0 {
            return 100;
        }
        let scaled = f64::from(self.editor.draft().fonts.story_size_pt) / f64::from(base) * 100.0;
        if !scaled.is_finite() {
            return 100;
        }
        let rounded = scaled.round();
        if rounded <= 0.0 {
            0
        } else if rounded >= f64::from(u16::MAX) {
            u16::MAX
        } else {
            rounded as u16
        }
    }

    /// Đặt tỷ lệ cỡ chữ (đã cắt về `75..=200`) và suy ra cỡ ba phông.
    pub fn set_font_scale_percent(&mut self, percent: u16) {
        let clamped = clamp_font_scale_percent(percent);
        let scale = f32::from(clamped) / 100.0;
        let defaults = FontSlotsConfig::default();
        let fonts = &mut self.editor.draft_mut().fonts;
        fonts.story_size_pt = (defaults.story_size_pt * scale).clamp(6.0, 48.0);
        fonts.ui_size_pt = (defaults.ui_size_pt * scale).clamp(6.0, 48.0);
        fonts.log_size_pt = (defaults.log_size_pt * scale).clamp(6.0, 48.0);
    }

    /// Đưa một nhóm trường về mặc định, chỉ trong bản nháp.
    pub fn reset_group(&mut self, group: PreferenceGroup) {
        self.editor.reset_group(group);
    }

    /// Đưa toàn bộ về mặc định, chỉ trong bản nháp.
    pub fn reset_to_defaults(&mut self) {
        self.editor
            .draft_mut()
            .clone_from(&LocalPreferences::default());
        self.difficulty = DifficultyPreset::default();
        if let Some(saved) = self.profile_saved.clone() {
            self.profile_draft = Some(ProfileDraft::from_profile(&saved));
        }
    }

    /// Chốt bản nháp: trả về tuỳ chọn cục bộ cần ghi xuống đĩa.
    pub fn apply(&mut self) -> LocalPreferences {
        let applied = self.editor.apply();
        self.difficulty_saved = self.difficulty;
        if let (Some(draft), Some(saved)) = (&self.profile_draft, &self.profile_saved) {
            match draft.to_profile(saved) {
                Ok(next) => {
                    self.profile_saved = Some(next);
                    self.notice = None;
                }
                Err(err) => {
                    self.notice = Some(err.to_string());
                }
            }
        }
        applied
    }

    /// Huỷ bản nháp: `is_dirty()` trở lại `false`.
    pub fn cancel(&mut self) -> LocalPreferences {
        let restored = self.editor.cancel();
        self.difficulty = self.difficulty_saved;
        if let Some(saved) = &self.profile_saved {
            self.profile_draft = Some(ProfileDraft::from_profile(saved));
        }
        self.notice = None;
        restored
    }

    fn system_fonts(&mut self, appearance: &AppearanceService) -> &[String] {
        if self.system_fonts.is_none() {
            let mut names: Vec<String> = appearance
                .list_system_fonts()
                .into_iter()
                .map(|info| info.family)
                .collect();
            names.sort();
            names.dedup();
            // Chuỗi rỗng đứng đầu bảng = dùng phông nhúng SVN-Avenir Next.
            names.insert(0, String::new());
            self.system_fonts = Some(names);
        }
        self.system_fonts.as_deref().unwrap_or(&[])
    }
}

/// Vẽ cửa sổ cài đặt. Trả về đúng một hành động mỗi khung hình.
///
/// `prefs` là nguồn sự thật hiện tại của ứng dụng: khi người chơi chưa sửa gì, cửa sổ
/// tự đồng bộ theo `prefs` để thay đổi từ nơi khác không bị bỏ qua.
pub fn render_settings_window(
    ctx: &egui::Context,
    state: &mut SettingsWindowState,
    appearance: &AppearanceService,
    prefs: &LocalPreferences,
) -> SettingsAction {
    state.sync_from(prefs);
    if !state.open {
        state.focus = FocusedEditorKind::None;
        return SettingsAction::None;
    }

    let mut action = SettingsAction::None;
    let mut any_text_focused = false;
    let mut open = state.open;
    egui::Window::new(SETTINGS_WINDOW_TITLE)
        .id(egui::Id::unique(SETTINGS_WINDOW_ID))
        .open(&mut open)
        .resizable(true)
        .collapsible(false)
        .default_width(560.0)
        .show(ctx, |ui| {
            render_tab_bar(ui, state);
            ui.separator();
            egui::ScrollArea::vertical()
                .max_height(380.0)
                .id_salt("settings_body_scroll")
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let next = match state.tab {
                        SettingsTab::Appearance => render_appearance_tab(ui, state, appearance),
                        SettingsTab::Ai => render_ai_tab(ui, state, &mut any_text_focused),
                        SettingsTab::Difficulty => render_difficulty_tab(ui, state),
                        SettingsTab::Profile => {
                            render_profile_tab(ui, state, &mut any_text_focused)
                        }
                    };
                    if action.is_none() {
                        action = next;
                    }
                });
            ui.separator();
            render_footer(ui, state, &mut action);
        });

    state.focus = if any_text_focused {
        FocusedEditorKind::OtherTextInput
    } else {
        FocusedEditorKind::None
    };
    if !open || matches!(action, SettingsAction::Cancel) {
        state.close();
    }
    if !state.open {
        return SettingsAction::None;
    }
    action
}

fn render_tab_bar(ui: &mut egui::Ui, state: &mut SettingsWindowState) {
    ui.horizontal_wrapped(|ui| {
        for tab in SettingsTab::ALL {
            if ui
                .selectable_label(state.tab == tab, tab.label_vi())
                .clicked()
            {
                state.tab = tab;
            }
        }
    });
}

fn render_footer(ui: &mut egui::Ui, state: &mut SettingsWindowState, action: &mut SettingsAction) {
    ui.horizontal_wrapped(|ui| {
        if ui.button(LABEL_APPLY).clicked() {
            state.apply();
            *action = SettingsAction::Apply;
        }
        if ui.button(LABEL_CANCEL).clicked() {
            state.cancel();
            *action = SettingsAction::Cancel;
        }
        ui.separator();
        if ui.button(LABEL_RESET_DEFAULTS).clicked() {
            state.reset_to_defaults();
            *action = SettingsAction::ResetGroup {
                group: LABEL_RESET_ALL.to_string(),
            };
        }
        if state.is_dirty() {
            ui.label(LABEL_UNSAVED);
        }
    });
    if let Some(notice) = state.notice.clone() {
        ui.colored_label(ui.visuals().warn_fg_color, notice);
    }
}

fn render_group_header(
    ui: &mut egui::Ui,
    state: &mut SettingsWindowState,
    group: PreferenceGroup,
) -> Option<SettingsAction> {
    let mut out = None;
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.strong(group.label_vi());
        if ui.small_button(LABEL_RESET_DEFAULTS).clicked() {
            state.reset_group(group);
            out = Some(reset_group_action(group));
        }
    });
    out
}

fn render_appearance_tab(
    ui: &mut egui::Ui,
    state: &mut SettingsWindowState,
    appearance: &AppearanceService,
) -> SettingsAction {
    let mut action = SettingsAction::None;

    if let Some(reset) = render_group_header(ui, state, PreferenceGroup::Theme) {
        action = reset;
    }
    let mut theme = state.draft().theme;
    ui.horizontal_wrapped(|ui| {
        for mode in ThemeMode::ALL {
            let choice = ThemeChoice::from(mode);
            if ui.radio(theme == choice, mode.label_vi()).clicked() && theme != choice {
                theme = choice;
                state.draft_mut().theme = choice;
                action = SettingsAction::ThemeChanged(choice);
            }
        }
    });

    if let Some(reset) = render_group_header(ui, state, PreferenceGroup::Fonts) {
        action = reset;
    }
    let fonts = state.system_fonts(appearance).to_vec();
    for (slot, label) in FONT_SLOTS {
        let mut current = font_slot_value(&state.draft().fonts, slot);
        if render_font_slot(ui, slot, label, &fonts, &mut current) {
            let normalized = current
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty());
            set_font_slot_value(&mut state.draft_mut().fonts, slot, normalized.clone());
            action = SettingsAction::FontSlotChanged {
                slot: slot.to_string(),
                family: normalized,
            };
        }
    }
    ui.horizontal(|ui| {
        ui.label(LABEL_FONT_SCALE);
        let mut percent = state.font_scale_percent();
        if ui
            .add(
                egui::DragValue::new(&mut percent)
                    .range(FONT_SCALE_RANGE)
                    .speed(1.0)
                    .suffix(" %"),
            )
            .changed()
        {
            state.set_font_scale_percent(percent);
        }
        ui.label(format!("{} %", state.font_scale_percent()));
    });

    action
}

fn render_font_slot(
    ui: &mut egui::Ui,
    slot: &str,
    label: &str,
    fonts: &[String],
    current: &mut Option<String>,
) -> bool {
    let mut changed = false;
    let mut selected = current.clone().unwrap_or_default();
    ui.horizontal(|ui| {
        ui.label(label);
        egui::ComboBox::from_id_salt(format!("settings_font_{slot}"))
            .selected_text(if selected.is_empty() {
                LABEL_DEFAULT_FONT
            } else {
                selected.as_str()
            })
            .width(240.0)
            .show_ui(ui, |ui| {
                for name in fonts {
                    let text = if name.is_empty() {
                        LABEL_DEFAULT_FONT.to_string()
                    } else {
                        name.clone()
                    };
                    if ui
                        .selectable_label(selected.as_str() == name.as_str(), text)
                        .clicked()
                    {
                        selected.clone_from(name);
                        changed = true;
                    }
                }
            });
    });
    if changed {
        *current = if selected.is_empty() {
            None
        } else {
            Some(selected)
        };
    }
    changed
}

fn font_slot_value(fonts: &FontSlotsConfig, slot: &str) -> Option<String> {
    match slot {
        FONT_SLOT_STORY => fonts.story_font.clone(),
        FONT_SLOT_COMPOSER => fonts.composer_font.clone(),
        FONT_SLOT_UI => fonts.ui_font.clone(),
        FONT_SLOT_LOG => fonts.log_font.clone(),
        _ => None,
    }
}

fn set_font_slot_value(fonts: &mut FontSlotsConfig, slot: &str, value: Option<String>) {
    match slot {
        FONT_SLOT_STORY => fonts.story_font = value,
        FONT_SLOT_COMPOSER => fonts.composer_font = value,
        FONT_SLOT_UI => fonts.ui_font = value,
        FONT_SLOT_LOG => fonts.log_font = value,
        _ => {}
    }
}

fn render_ai_tab(
    ui: &mut egui::Ui,
    state: &mut SettingsWindowState,
    focused: &mut bool,
) -> SettingsAction {
    let mut action = SettingsAction::None;

    // --- Nhà cung cấp AI (T05/T30) ---
    // Hồ sơ đi vào `providers.toml`; khoá API chỉ đi vào kho khoá hệ điều hành và ô nhập
    // bị xoá ngay khi rời khỏi tay người chơi.
    ui.add_space(6.0);
    ui.strong("Nhà cung cấp AI");
    ui.weak("Hồ sơ lưu vào providers.toml; API key lưu trong kho khoá của hệ điều hành, không bao giờ vào tệp.");
    let mut draft = state.provider_draft.clone();
    let mut provider_changed = false;
    egui::Grid::new("ai_provider_profile_grid")
        .num_columns(2)
        .spacing([10.0, 6.0])
        .show(ui, |ui| {
            for (label, hint, field) in [
                (
                    "Mã nhà cung cấp",
                    "ví dụ openai-compatible, ollama",
                    &mut draft.provider_id,
                ),
                ("Tên hiển thị", "tên bạn tự đặt", &mut draft.name),
                (
                    "Base URL",
                    "https://api.example.com/v1",
                    &mut draft.base_url,
                ),
                (
                    "Model mặc định",
                    "ví dụ model-id của nhà cung cấp",
                    &mut draft.default_model,
                ),
            ] {
                ui.label(label);
                let response = ui.add(
                    egui::TextEdit::singleline(field)
                        .hint_text(hint)
                        .desired_width(300.0),
                );
                *focused |= response.has_focus();
                provider_changed |= response.changed();
                ui.end_row();
            }
            // Độ dài chương do hai số này quyết định: trần output quyết định model viết
            // được bao nhiêu, timeout quyết định có kịp viết xong hay không. Trước đây cả
            // hai bị gán cứng (4 096 token / 60 s) nên chương dài luôn bị cắt.
            ui.label("Trần output token");
            let cap_response = ui.add(
                egui::DragValue::new(&mut draft.max_output_tokens)
                    .range(
                        crate::policy::limits::MIN_CONFIGURABLE_OUTPUT_TOKENS
                            ..=crate::policy::limits::MAX_CONFIGURABLE_OUTPUT_TOKENS,
                    )
                    .speed(64.0),
            );
            *focused |= cap_response.has_focus();
            provider_changed |= cap_response.changed();
            ui.end_row();

            ui.label("Timeout (giây)");
            let timeout_response = ui.add(
                egui::DragValue::new(&mut draft.timeout_seconds)
                    .range(
                        crate::platform::provider_profile::MIN_PROVIDER_TIMEOUT_SECS
                            ..=crate::platform::provider_profile::MAX_PROVIDER_TIMEOUT_SECS,
                    )
                    .speed(5.0),
            );
            *focused |= timeout_response.has_focus();
            provider_changed |= timeout_response.changed();
            ui.end_row();

            ui.label("API key");
            let response = ui.add(
                egui::TextEdit::singleline(&mut state.provider_api_key)
                    .password(true)
                    .hint_text("để trống nếu đã lưu khoá trước đó")
                    .desired_width(300.0),
            );
            *focused |= response.has_focus();
            ui.end_row();
        });
    if provider_changed {
        state.provider_draft = draft;
    }
    ui.weak(format!(
        "Một chương truyện cần trần ≥ {need} token và timeout ≥ {secs} giây; \
         hạ thấp hơn thì model bị cắt giữa cảnh. Trần hiện tại: {cap} token / {timeout} giây.",
        need = crate::policy::limits::DEFAULT_MAX_OUTPUT_TOKENS,
        secs = crate::platform::provider_profile::DEFAULT_PROVIDER_TIMEOUT_SECS,
        cap = state.provider_draft.max_output_tokens,
        timeout = state.provider_draft.timeout_seconds,
    ));
    // Khoá mới (nếu có) được đánh dấu rỗng khi gửi đi: `api_key = None` nghĩa là giữ khoá cũ.
    let typed_key = crate::platform::credentials::normalize_api_key(&state.provider_api_key);
    let key_is_empty = typed_key.is_empty();
    let typed_key = typed_key.to_string();
    let key_for_submit = (!key_is_empty).then(|| typed_key.clone());

    let mut error_text: Option<String> = None;
    ui.horizontal(|ui| {
        let probe_label = if state.provider_probing {
            "Đang kiểm tra…"
        } else {
            "Kiểm tra kết nối"
        };
        let can_probe = !state.provider_probing && !key_is_empty;
        if ui
            .add_enabled(can_probe, egui::Button::new(probe_label))
            .on_hover_text(if key_is_empty {
                "Cần dán API key vào ô trên để thử kết nối."
            } else {
                "Gọi GET /v1/models một lần — không lưu gì, không đổi provider đang chạy."
            })
            .clicked()
        {
            match state.provider_draft.build() {
                Ok(profile) => {
                    state.provider_probing = true;
                    state.provider_status = Some("Đang chờ engine trả lời…".to_string());
                    action = SettingsAction::ProbeProvider {
                        profile: Box::new(profile),
                        api_key: typed_key.clone(),
                    };
                }
                Err(err) => error_text = Some(err.to_string()),
            }
        }
        if ui
            .button("Lưu hồ sơ")
            .on_hover_text(
                "Ghi providers.toml, cất API key vào kho khoá và dùng ngay cho lượt kế tiếp.",
            )
            .clicked()
        {
            match state.provider_draft.build() {
                Ok(profile) => {
                    action = SettingsAction::SaveProviderProfile {
                        profile: Box::new(profile),
                        api_key: key_for_submit.clone(),
                    };
                    // Không giữ khoá trong bộ nhớ UI sau khi đã giao đi; `app.rs` lưu lỗi
                    // thì `providers.toml` vẫn chưa bị động tới.
                    state.provider_api_key.clear();
                    state.provider_status = Some("Đang lưu hồ sơ…".to_string());
                }
                Err(err) => error_text = Some(err.to_string()),
            }
        }
    });
    if let Some(err) = error_text {
        state.provider_status = Some(format!("✖ {err}"));
    }
    if let Some(status) = &state.provider_status {
        ui.weak(status);
    }
    ui.separator();

    if let Some(reset) = render_group_header(ui, state, PreferenceGroup::Ai) {
        action = reset;
    }
    ui.label(LABEL_STREAM_MODE);
    let mut mode = state.draft().stream_mode;
    ui.horizontal_wrapped(|ui| {
        for (candidate, label) in STREAM_MODE_LABELS {
            if ui.radio(mode == candidate, label).clicked() && mode != candidate {
                mode = candidate;
                state.draft_mut().stream_mode = candidate;
                action = SettingsAction::StreamModeChanged(candidate);
            }
        }
    });

    ui.horizontal(|ui| {
        ui.label(LABEL_MODEL);
        let mut model = state.draft().selected_model.clone().unwrap_or_default();
        let response = ui.add(
            egui::TextEdit::singleline(&mut model)
                .hint_text(LABEL_MODEL_HINT)
                .desired_width(260.0),
        );
        *focused |= response.has_focus();
        if response.changed() {
            state.draft_mut().selected_model = optional_text(&model);
        }
    });

    if let Some(reset) = render_group_header(ui, state, PreferenceGroup::Updates) {
        action = reset;
    }
    let mut check_on_startup = state.draft().check_updates_on_startup;
    if ui
        .checkbox(&mut check_on_startup, LABEL_CHECK_UPDATES_STARTUP)
        .changed()
    {
        state.draft_mut().check_updates_on_startup = check_on_startup;
    }
    if ui.button(LABEL_OPEN_UPDATE_DIALOG).clicked() {
        action = SettingsAction::OpenUpdateDialog;
    }

    action
}

fn render_difficulty_tab(ui: &mut egui::Ui, state: &mut SettingsWindowState) -> SettingsAction {
    let mut action = SettingsAction::None;
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.strong(GROUP_DIFFICULTY);
        if ui.small_button(LABEL_RESET_DEFAULTS).clicked() {
            state.set_difficulty(DifficultyPreset::default());
            action = SettingsAction::DifficultyChanged(DifficultyPreset::default());
        }
    });
    let current = state.difficulty();
    for preset in DifficultyPreset::ALL {
        if ui.radio(current == preset, preset.display_name()).clicked() && current != preset {
            state.set_difficulty(preset);
            action = SettingsAction::DifficultyChanged(preset);
        }
        ui.indent(preset.as_setting_key(), |ui| {
            ui.label(format!(
                "Sát thương nhận ×{:.2} · Tu luyện ×{:.2} · Ngân sách ×{:.2}",
                preset.damage_received_multiplier(),
                preset.cultivation_speed_multiplier(),
                preset.resource_budget_multiplier()
            ));
        });
    }
    action
}

fn render_profile_tab(
    ui: &mut egui::Ui,
    state: &mut SettingsWindowState,
    focused: &mut bool,
) -> SettingsAction {
    ui.add_space(6.0);
    ui.strong(GROUP_PROFILE);
    let Some(mut draft) = state.profile_draft.clone() else {
        ui.label(LABEL_NO_PROFILE);
        return SettingsAction::None;
    };

    ui.horizontal(|ui| {
        ui.label(LABEL_PROFILE_NAME);
        let response = ui.add(
            egui::TextEdit::singleline(&mut draft.name)
                .id(egui::Id::unique("settings_profile_name"))
                .desired_width(240.0),
        );
        *focused |= response.has_focus();
    });
    ui.horizontal(|ui| {
        ui.label(LABEL_PROFILE_HEIGHT);
        let response = ui.add(
            egui::TextEdit::singleline(&mut draft.height_cm)
                .id(egui::Id::unique("settings_profile_height"))
                .hint_text("175,5")
                .desired_width(90.0),
        );
        *focused |= response.has_focus();
        ui.label(LABEL_PROFILE_WEIGHT);
        let response = ui.add(
            egui::TextEdit::singleline(&mut draft.weight_kg)
                .id(egui::Id::unique("settings_profile_weight"))
                .hint_text("60,5")
                .desired_width(90.0),
        );
        *focused |= response.has_focus();
    });
    for (label, field) in [
        (LABEL_PROFILE_PHYSIQUE, &mut draft.physique),
        (LABEL_PROFILE_PERSONALITY, &mut draft.personality),
    ] {
        ui.horizontal(|ui| {
            ui.label(label);
            let response = ui.add(
                egui::TextEdit::singleline(field)
                    .id(egui::Id::unique(format!("settings_profile_{label}")))
                    .desired_width(300.0),
            );
            *focused |= response.has_focus();
        });
    }
    ui.horizontal(|ui| {
        ui.label(LABEL_PROFILE_ORIGIN);
        let response = ui.add(
            egui::TextEdit::singleline(&mut draft.origin)
                .id(egui::Id::unique("settings_profile_origin"))
                .desired_width(300.0),
        );
        *focused |= response.has_focus();
    });
    ui.label(LABEL_PROFILE_BACKGROUND);
    let response = ui.add(
        egui::TextEdit::multiline(&mut draft.background)
            .id(egui::Id::unique("settings_profile_background"))
            .desired_rows(3)
            .desired_width(f32::INFINITY),
    );
    *focused |= response.has_focus();

    state.profile_draft = Some(draft);
    SettingsAction::None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ids::EntityId;
    use crate::platform::preferences::LayoutPresetChoice;

    fn sample_profile() -> CharacterProfile {
        let id = EntityId::new("char_linh_phong").expect("mã nhân vật hợp lệ");
        let mut profile = CharacterProfile::new(id, "Lâm Phong");
        profile.height = Some(MeasurementMm::parse_cm("175,5").expect("chiều cao hợp lệ"));
        profile.weight = Some(WeightGram::parse_kg("60,5").expect("cân nặng hợp lệ"));
        profile.physique = Some("Gầy".to_string());
        profile.background = "Đệ tử ngoại môn".to_string();
        profile
    }

    #[test]
    fn settings_window_tab_consts_are_distinct_and_non_empty() {
        let keys = [
            SETTINGS_TAB_APPEARANCE,
            SETTINGS_TAB_AI,
            SETTINGS_TAB_DIFFICULTY,
            SETTINGS_TAB_PROFILE,
        ];
        for key in keys {
            assert!(!key.trim().is_empty());
        }
        for (index, key) in keys.iter().enumerate() {
            for other in keys.iter().skip(index + 1) {
                assert_ne!(key, other, "khoá tab phải khác nhau");
            }
            assert_eq!(SettingsTab::ALL[index].as_str(), *key);
        }
        assert!(!SETTINGS_WINDOW_ID.trim().is_empty());
        assert_eq!(SETTINGS_WINDOW_ID, "settings_window");
    }

    #[test]
    fn settings_window_tab_labels_are_vietnamese() {
        assert_eq!(SettingsTab::Appearance.label_vi(), "Giao diện");
        assert_eq!(SettingsTab::Ai.label_vi(), "AI & mức độ chơi");
        assert_eq!(SettingsTab::Profile.label_vi(), "Cài đặt chung");
        for tab in SettingsTab::ALL {
            assert!(
                !tab.label_vi().is_ascii(),
                "nhãn tab phải có dấu tiếng Việt"
            );
        }
        assert_eq!(LABEL_APPLY, "Áp dụng");
        assert_eq!(LABEL_CANCEL, "Hủy");
        assert_eq!(LABEL_RESET_DEFAULTS, "Khôi phục mặc định");
        assert_eq!(LABEL_LOG_FONT, "Phông log");
    }

    #[test]
    fn settings_window_open_at_switches_tab() {
        let mut state = SettingsWindowState::new();
        assert!(!state.is_open());
        assert_eq!(state.tab(), SettingsTab::Appearance);
        state.open_at(SettingsTab::Difficulty);
        assert!(state.is_open());
        assert_eq!(state.tab(), SettingsTab::Difficulty);
        state.open_at(SettingsTab::Ai);
        assert_eq!(state.tab(), SettingsTab::Ai);
        state.close();
        assert!(!state.is_open());
    }

    #[test]
    fn settings_window_default_action_is_none() {
        assert_eq!(SettingsAction::default(), SettingsAction::None);
        assert!(SettingsAction::default().is_none());
        assert!(!SettingsAction::Apply.is_none());
    }

    #[test]
    fn settings_window_draft_edits_mark_dirty_and_cancel_restores() {
        let mut state = SettingsWindowState::new();
        assert!(!state.is_dirty());
        state.draft_mut().layout_preset = LayoutPresetChoice::ReadingFocus;
        assert!(state.is_dirty());
        assert_eq!(
            state.saved().layout_preset,
            LocalPreferences::default().layout_preset
        );
        state.cancel();
        assert!(!state.is_dirty());
        assert_eq!(state.draft().layout_preset, state.saved().layout_preset);
    }

    #[test]
    fn settings_window_apply_promotes_draft_and_clears_dirty() {
        let mut state = SettingsWindowState::new();
        state.draft_mut().theme = ThemeChoice::Dark;
        assert!(state.is_dirty());
        let applied = state.apply();
        assert_eq!(applied.theme, ThemeChoice::Dark);
        assert!(!state.is_dirty());
        assert_eq!(state.saved().theme, ThemeChoice::Dark);
        assert_eq!(state.draft().theme, ThemeChoice::Dark);
    }

    #[test]
    fn settings_window_reset_group_action_uses_group_label() {
        assert_eq!(
            reset_group_action(PreferenceGroup::Theme),
            SettingsAction::ResetGroup {
                group: "Giao diện màu".to_string()
            }
        );
        assert_eq!(
            reset_group_action(PreferenceGroup::Fonts),
            SettingsAction::ResetGroup {
                group: "Phông chữ".to_string()
            }
        );
        assert_eq!(
            reset_group_action(PreferenceGroup::Updates),
            SettingsAction::ResetGroup {
                group: "Cập nhật".to_string()
            }
        );
    }

    #[test]
    fn settings_window_stream_mode_and_difficulty_actions_carry_real_values() {
        let stream = SettingsAction::StreamModeChanged(StreamMode::Off);
        match stream {
            SettingsAction::StreamModeChanged(mode) => assert_eq!(mode.as_str(), "off"),
            other => panic!("mong đợi StreamModeChanged, nhận {other:?}"),
        }
        assert_eq!(stream_mode_label(StreamMode::Auto), "Tự động");
        assert_eq!(stream_mode_label(StreamMode::On), "Bật");
        assert_eq!(stream_mode_label(StreamMode::Off), "Tắt");

        let mut state = SettingsWindowState::new();
        assert_eq!(state.difficulty(), DifficultyPreset::Normal);
        state.set_difficulty(DifficultyPreset::Hardcore);
        assert!(state.is_dirty());
        state.cancel();
        assert_eq!(state.difficulty(), DifficultyPreset::Normal);
        assert!(!state.is_dirty());
        assert_eq!(
            SettingsAction::DifficultyChanged(DifficultyPreset::Hard),
            SettingsAction::DifficultyChanged(DifficultyPreset::Hard)
        );
    }

    #[test]
    fn settings_window_font_scale_is_clamped_to_preferences_range() {
        let mut state = SettingsWindowState::new();
        assert_eq!(state.font_scale_percent(), 100);
        state.set_font_scale_percent(10);
        assert_eq!(state.font_scale_percent(), 75);
        state.set_font_scale_percent(250);
        assert_eq!(state.font_scale_percent(), 200);
        assert!((state.draft().fonts.story_size_pt - 30.0).abs() < 0.001);
        assert_eq!(clamp_font_scale_percent(0), 75);
        assert_eq!(clamp_font_scale_percent(120), 120);
    }

    #[test]
    fn settings_window_profile_draft_parses_vietnamese_decimal_comma() {
        let base = sample_profile();
        let mut draft = ProfileDraft::from_profile(&base);
        assert_eq!(draft.height_cm, "175,5");
        assert_eq!(draft.weight_kg, "60,5");
        assert!(draft.matches_profile(&base));

        draft.height_cm = "172,3".to_string();
        draft.weight_kg = "58,25".to_string();
        let next = draft.to_profile(&base).expect("hồ sơ hợp lệ");
        assert_eq!(next.height.map(|h| h.as_mm()), Some(1723));
        assert_eq!(next.weight.map(|w| w.as_g()), Some(58_250));
        assert_eq!(next.name, "Lâm Phong");

        draft.height_cm = String::new();
        draft.weight_kg = String::new();
        let cleared = draft.to_profile(&base).expect("ô trống là chưa nhập");
        assert!(
            cleared.height.is_none(),
            "ô trống phải là None, không phải 0"
        );
        assert!(cleared.weight.is_none());

        draft.height_cm = "cao lắm".to_string();
        assert!(draft.to_profile(&base).is_err());
    }

    #[test]
    fn settings_window_font_slot_actions_use_stable_slot_keys() {
        for (slot, label) in FONT_SLOTS {
            assert!(!slot.trim().is_empty());
            assert!(!label.trim().is_empty());
            assert!(
                !label.is_ascii(),
                "nhãn slot phải có dấu tiếng Việt: {label}"
            );
        }
        assert_eq!(FONT_SLOTS.len(), 4);

        let mut fonts = FontSlotsConfig::default();
        for (slot, _) in FONT_SLOTS {
            assert_eq!(font_slot_value(&fonts, slot), None);
            set_font_slot_value(&mut fonts, slot, Some("SVN-Avenir Next".to_string()));
            assert_eq!(
                font_slot_value(&fonts, slot).as_deref(),
                Some("SVN-Avenir Next")
            );
        }
        let action = SettingsAction::FontSlotChanged {
            slot: FONT_SLOT_COMPOSER.to_string(),
            family: None,
        };
        match action {
            SettingsAction::FontSlotChanged { slot, family } => {
                assert_eq!(slot, "composer_font");
                assert_eq!(family, None);
            }
            other => panic!("mong đợi FontSlotChanged, nhận {other:?}"),
        }
    }
}
