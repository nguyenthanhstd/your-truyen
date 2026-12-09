//! Tuỳ chọn cục bộ của máy (T51) — `config/preferences.toml` + mô hình xem trước Apply/Cancel.
//!
//! T51 bắt buộc tách tuyệt đối ba phạm vi để không có gì rò rỉ giữa chúng:
//!
//! | Phạm vi | Kiểu | Nơi lưu hợp lệ |
//! |---|---|---|
//! | Cục bộ theo máy | [`LocalPreferences`] | `config/preferences.toml` — **không** vào `.yourtruyen.zip`, **không** vào `world.sqlite` |
//! | Theo save | [`SaveScopedPreferences`] | tầng lưu trữ ghi vào `world.sqlite` (chủ sở hữu khác); module này chỉ cấp kiểu + JSON |
//! | Bí mật | [`CredentialScope`] | chỉ OS keyring qua [`crate::platform::credentials`] |
//!
//! Vì sao phải có editor riêng: đổi cấu hình chỉ có hiệu lực khi người chơi bấm Áp dụng.
//! `cancel` trả về đúng giá trị đã áp gần nhất, `diff` nói rõ trường nào đổi để hộp
//! thoại xem trước không phải tự so sánh, và đổi chế độ stream **chỉ** áp cho lượt kế
//! tiếp (`.plan/15` mục 4) chứ không đổi giữa lượt đang chạy.
//!
//! Tệp này cố tình không import `crate::ui::*`: bất biến 1 quy định chiều phụ thuộc một
//! chiều `domain <- policy/storage/ai <- engine <- ui`, nên tầng `platform` không được
//! trỏ ngược vào `ui`. Bố cục vì thế dùng bản mô tả riêng [`LayoutPresetChoice`] +
//! [`SplitterPreferences`]; tầng UI đối chiếu qua `as_str`/`from_str_name`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ai::streaming::StreamMode;
use crate::domain::difficulty::DifficultyPreset;
use crate::domain::world::NarrationPerspective;
use crate::platform::appearance::{FontSlotsConfig, ThemeChoice};
use crate::platform::paths::AppPaths;

/// Tên tệp tuỳ chọn cục bộ trong `AppPaths::config_dir()`.
pub const PREFERENCES_FILE_NAME: &str = "preferences.toml";

/// Phiên bản chính sách tuỳ chọn cục bộ, ghi kèm trong tệp để lần đọc sau biết
/// cách diễn giải. Tăng khi ý nghĩa trường đổi (không phải khi thêm trường mới —
/// khoá lạ đã được bỏ qua).
pub const PREFERENCES_POLICY_VERSION: &str = "preferences_v1";

/// Mảnh tên khoá bị cấm xuất hiện trong `preferences.toml` (xem [`CredentialScope`]).
const FORBIDDEN_KEY_FRAGMENTS: [&str; 6] = [
    "apikey",
    "token",
    "secret",
    "password",
    "credential",
    "bearer",
];

/// Đường dẫn tệp tuỳ chọn cục bộ của máy.
pub fn preferences_path_for_paths(paths: &AppPaths) -> PathBuf {
    preferences_path(paths.config_dir())
}

/// Đường dẫn tệp tuỳ chọn cục bộ trong thư mục cấu hình `base_dir`
/// (thường là [`AppPaths::config_dir`]).
pub fn preferences_path(base_dir: &Path) -> PathBuf {
    base_dir.join(PREFERENCES_FILE_NAME)
}

// ============================================================================
// Phạm vi 1 — tuỳ chọn cục bộ theo máy
// ============================================================================

/// Preset bố cục người chơi chọn (T49), bản `serde` của `ui::presets::LayoutPresetId`.
///
/// Giữ ở đây thay vì import `ui` để chiều phụ thuộc không bị đảo; nhãn tiếng Việt và
/// tỷ lệ gốc khớp 1-1 với `src/ui/presets.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutPresetChoice {
    #[default]
    Balanced,
    ReadingFocus,
    WideSidebars,
    CompactNarrow,
}

impl LayoutPresetChoice {
    pub const ALL: [Self; 4] = [
        Self::Balanced,
        Self::ReadingFocus,
        Self::WideSidebars,
        Self::CompactNarrow,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::ReadingFocus => "reading_focus",
            Self::WideSidebars => "wide_sidebars",
            Self::CompactNarrow => "compact_narrow",
        }
    }

    pub fn label_vi(self) -> &'static str {
        match self {
            Self::Balanced => "Cân bằng 25/50/25",
            Self::ReadingFocus => "Tập trung đọc truyện",
            Self::WideSidebars => "Panel bên rộng",
            Self::CompactNarrow => "Gọn cho màn hẹp",
        }
    }

    /// Nhận khoá lưu trữ (`reading_focus`) hoặc nhãn tiếng Việt để tệp người dùng sửa
    /// tay vẫn đọc được.
    pub fn from_str_name(name: &str) -> Option<Self> {
        match name.trim() {
            "balanced" | "Cân bằng" | "Cân bằng 25/50/25" => Some(Self::Balanced),
            "reading_focus" | "Tập trung đọc truyện" => Some(Self::ReadingFocus),
            "wide_sidebars" | "Panel bên rộng" => Some(Self::WideSidebars),
            "compact_narrow" | "Gọn cho màn hẹp" => Some(Self::CompactNarrow),
            _ => None,
        }
    }

    /// Tỷ lệ splitter gốc của preset (khớp `LayoutPresetId::spec()`).
    pub fn default_splitter(self) -> SplitterPreferences {
        match self {
            Self::Balanced => SplitterPreferences {
                left: 0.25,
                right: 0.25,
                left_status: 0.50,
            },
            Self::ReadingFocus => SplitterPreferences {
                left: 0.16,
                right: 0.14,
                left_status: 0.55,
            },
            Self::WideSidebars => SplitterPreferences {
                left: 0.32,
                right: 0.30,
                left_status: 0.45,
            },
            Self::CompactNarrow => SplitterPreferences {
                left: 0.18,
                right: 0.0,
                left_status: 0.50,
            },
        }
    }
}

impl std::fmt::Display for LayoutPresetChoice {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Tỷ lệ splitter người chơi đã kéo, ghi nhớ giữa các lần mở ứng dụng.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SplitterPreferences {
    pub left: f32,
    pub right: f32,
    pub left_status: f32,
}

impl Default for SplitterPreferences {
    fn default() -> Self {
        LayoutPresetChoice::default().default_splitter()
    }
}

impl SplitterPreferences {
    /// Kẹp về khoảng dùng được; giá trị hỏng (`NaN`, âm, tổng quá lớn) trả về mặc định
    /// thay vì làm sập bố cục.
    pub fn sanitized(self) -> Self {
        if !self.is_finite() {
            return Self::default();
        }
        let left = self.left.clamp(0.0, 0.9);
        let right = self.right.clamp(0.0, 0.9);
        if left + right > 0.86 {
            return Self::default();
        }
        Self {
            left,
            right,
            left_status: self.left_status.clamp(0.0, 1.0),
        }
    }

    fn is_finite(self) -> bool {
        self.left.is_finite() && self.right.is_finite() && self.left_status.is_finite()
    }
}

/// Tuỳ chọn nhập liệu của ô soạn thảo (`.plan/15` mục 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputPreferences {
    /// `true`: Enter gửi lượt; `false`: Enter xuống dòng, gửi bằng `Primary+Enter`.
    pub enter_sends: bool,
    /// Giữ lại bản nháp trong ô soạn sau khi gửi thành công.
    pub keep_draft_on_send: bool,
    pub show_timestamps: bool,
    /// Tự lưu bản nháp xuống đĩa khi đóng ứng dụng.
    pub autosave_draft: bool,
}

impl Default for InputPreferences {
    fn default() -> Self {
        Self {
            enter_sends: true,
            keep_draft_on_send: false,
            show_timestamps: true,
            autosave_draft: true,
        }
    }
}

/// Tuỳ chọn cục bộ theo **máy** — chỉ nằm ở `config/preferences.toml`.
///
/// Cấu trúc này **không có** trường bí mật nào (xem [`CredentialScope`]) và **không
/// chứa** trường thuộc phạm vi save (xem [`SaveScopedPreferences`]); cả hai điều kiện
/// được kiểm bằng test cấu trúc trong `tests/appearance_preferences.rs`.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalPreferences {
    pub theme: ThemeChoice,
    pub layout_preset: LayoutPresetChoice,
    /// Chế độ stream người chơi đã chọn — có hiệu lực từ lượt kế tiếp.
    pub stream_mode: StreamMode,
    /// Chế độ stream đang áp cho lượt hiện tại; chỉ đổi ở ranh giới lượt.
    pub applied_stream_mode: StreamMode,
    pub selected_model: Option<String>,
    pub check_updates_on_startup: bool,
    pub skipped_update_version: Option<String>,
    /// Hiện nhật ký chi tiết (prompt, token, đường dẫn tệp) trong panel log.
    pub show_advanced_logs: bool,
    pub splitter: SplitterPreferences,
    pub fonts: FontSlotsConfig,
    pub input: InputPreferences,
}

impl Default for LocalPreferences {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::System,
            layout_preset: LayoutPresetChoice::default(),
            stream_mode: StreamMode::default(),
            applied_stream_mode: StreamMode::default(),
            selected_model: None,
            check_updates_on_startup: true,
            skipped_update_version: None,
            show_advanced_logs: false,
            splitter: SplitterPreferences::default(),
            fonts: FontSlotsConfig::default(),
            input: InputPreferences::default(),
        }
    }
}

impl LocalPreferences {
    /// Chế độ stream dùng cho **lượt kế tiếp** (giá trị người chơi vừa chọn).
    pub fn stream_mode_for_next_turn(&self) -> StreamMode {
        self.stream_mode
    }

    /// Chế độ stream của lượt **đang** chạy — không đổi giữa lượt.
    pub fn stream_mode_in_flight(&self) -> StreamMode {
        self.applied_stream_mode
    }

    /// Gọi đúng một lần ở ranh giới lượt, ngay trước khi gửi request mới: nâng lựa chọn
    /// đã lưu thành giá trị đang áp và trả về giá trị đó.
    pub fn promote_stream_mode(&mut self) -> StreamMode {
        self.applied_stream_mode = self.stream_mode;
        self.applied_stream_mode
    }

    /// Chuẩn hoá dữ liệu đọc từ đĩa: splitter ngoài biên, cỡ chữ vô lý, chuỗi rỗng.
    pub fn sanitized(mut self) -> Self {
        self.splitter = self.splitter.sanitized();
        self.fonts = sanitize_fonts(self.fonts);
        self.selected_model = sanitize_optional_text(self.selected_model);
        self.skipped_update_version = sanitize_optional_text(self.skipped_update_version);
        self
    }
}

fn sanitize_optional_text(value: Option<String>) -> Option<String> {
    value
        .map(|raw| raw.trim().to_string())
        .filter(|trimmed| !trimmed.is_empty())
}

fn sanitize_fonts(fonts: FontSlotsConfig) -> FontSlotsConfig {
    let defaults = FontSlotsConfig::default();
    FontSlotsConfig {
        story_font: sanitize_optional_text(fonts.story_font),
        composer_font: sanitize_optional_text(fonts.composer_font),
        ui_font: sanitize_optional_text(fonts.ui_font),
        log_font: sanitize_optional_text(fonts.log_font),
        story_size_pt: clamp_pt(fonts.story_size_pt, defaults.story_size_pt),
        ui_size_pt: clamp_pt(fonts.ui_size_pt, defaults.ui_size_pt),
        log_size_pt: clamp_pt(fonts.log_size_pt, defaults.log_size_pt),
        story_line_height_multiplier: clamp_line_height(
            fonts.story_line_height_multiplier,
            defaults.story_line_height_multiplier,
        ),
    }
}

fn clamp_pt(value: f32, fallback: f32) -> f32 {
    if !value.is_finite() {
        return fallback;
    }
    value.clamp(6.0, 48.0)
}

fn clamp_line_height(value: f32, fallback: f32) -> f32 {
    if !value.is_finite() {
        return fallback;
    }
    value.clamp(1.0, 3.0)
}

// ============================================================================
// Phạm vi 2 — tuỳ chọn gắn với một save
// ============================================================================

/// Tuỳ chọn thuộc **một save cụ thể** (độ khó, góc nhìn kể).
///
/// Module này chỉ định nghĩa kiểu và (de)serialisation; việc ghi vào `world.sqlite`
/// thuộc `src/storage/management_commit.rs` (chủ sở hữu khác). Tuyệt đối không đặt
/// kiểu này vào [`LocalPreferences`] hay vào `preferences.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SaveScopedPreferences {
    pub difficulty_preset: DifficultyPreset,
    pub perspective: NarrationPerspective,
}

impl SaveScopedPreferences {
    pub fn new(difficulty_preset: DifficultyPreset, perspective: NarrationPerspective) -> Self {
        Self {
            difficulty_preset,
            perspective,
        }
    }

    pub fn to_json(&self) -> Result<String, PreferencesError> {
        serde_json::to_string(self).map_err(|source| PreferencesError::SaveJson { source })
    }

    pub fn from_json(raw: &str) -> Result<Self, PreferencesError> {
        serde_json::from_str(raw).map_err(|source| PreferencesError::SaveJson { source })
    }
}

// ============================================================================
// Phạm vi 3 — bí mật
// ============================================================================

/// Đánh dấu phạm vi thông tin xác thực: khoá API **chỉ** sống trong OS keyring
/// (`src/platform/credentials.rs`, service `your-truyen-nt-studio`).
///
/// `LocalPreferences` cố tình không có bất kỳ trường bí mật nào, nên việc "quên" ghi
/// khoá vào `preferences.toml` hay vào ZIP là không thể. [`CredentialScope::assert_no_credentials_in`]
/// là cổng chặn bổ sung: nó duyệt chính TOML sắp ghi và báo lỗi nếu ai đó thêm trường
/// có tên giống bí mật.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CredentialScope;

impl CredentialScope {
    /// Ghi chú hiển thị trong hộp thoại cài đặt (`.plan/15`).
    pub const STORAGE_NOTE_VI: &'static str = "Khoá API chỉ lưu trong OS keyring của Windows, không bao giờ ghi vào tệp tuỳ chọn hay tệp save.";

    /// Bảo đảm TOML sinh ra từ `prefs` không có khoá nào giống bí mật.
    pub fn assert_no_credentials_in(prefs: &LocalPreferences) -> Result<(), PreferencesError> {
        let body = to_toml_string(prefs)?;
        let value: toml::Value =
            toml::from_str(&body).map_err(|source| PreferencesError::ParseGenerated { source })?;
        reject_forbidden_keys(&value)
    }
}

fn reject_forbidden_keys(value: &toml::Value) -> Result<(), PreferencesError> {
    match value {
        toml::Value::Table(table) => {
            for (key, inner) in table {
                let normalized: String = key
                    .chars()
                    .filter(|ch| ch.is_ascii_alphanumeric())
                    .collect::<String>()
                    .to_ascii_lowercase();
                if FORBIDDEN_KEY_FRAGMENTS
                    .iter()
                    .any(|fragment| normalized.contains(fragment))
                {
                    return Err(PreferencesError::CredentialKey { key: key.clone() });
                }
                reject_forbidden_keys(inner)?;
            }
            Ok(())
        }
        toml::Value::Array(items) => {
            for item in items {
                reject_forbidden_keys(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

// ============================================================================
// Lỗi
// ============================================================================

#[derive(Debug, Error)]
pub enum PreferencesError {
    #[error("Không ghi được tệp tuỳ chọn cục bộ tại {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("Không chuyển được tuỳ chọn cục bộ sang TOML: {source}")]
    Serialize {
        #[source]
        source: toml::ser::Error,
    },
    #[error("Không đọc lại được TOML vừa sinh: {source}")]
    ParseGenerated {
        #[source]
        source: toml::de::Error,
    },
    #[error("Không đọc/ghi được tuỳ chọn thuộc save: {source}")]
    SaveJson {
        #[source]
        source: serde_json::Error,
    },
    #[error(
        "Phát hiện trường bí mật `{key}` trong tuỳ chọn cục bộ; khoá API chỉ được lưu trong OS keyring."
    )]
    CredentialKey { key: String },
    #[error("Giá trị tuỳ chọn `{field}` không hợp lệ: {reason}")]
    InvalidValue { field: &'static str, reason: String },
}

// ============================================================================
// Đọc/ghi `preferences.toml`
// ============================================================================

/// Đọc tuỳ chọn cục bộ.
///
/// **Không bao giờ lỗi**: thiếu tệp, tệp rác, TOML hỏng hay giá trị lạ đều trả
/// [`LocalPreferences::default`]. Hàm chỉ đọc đúng một tệp, không mở `world.sqlite`
/// và không sửa bất kỳ save nào (điều kiện nghiệm thu T51). Khoá TOML lạ được bỏ qua.
pub fn load_local_preferences(path: impl AsRef<Path>) -> LocalPreferences {
    let Ok(body) = std::fs::read_to_string(path.as_ref()) else {
        return LocalPreferences::default();
    };
    match toml::from_str::<WirePreferences>(&body) {
        Ok(wire) => LocalPreferences::from(wire).sanitized(),
        Err(_) => LocalPreferences::default(),
    }
}

/// Ghi tuỳ chọn cục bộ theo kiểu **nguyên tử**: ghi tệp tạm cùng thư mục rồi `rename`,
/// nên mất điện giữa chừng không để lại `preferences.toml` bị cắt cụt.
pub fn save_local_preferences(
    path: impl AsRef<Path>,
    prefs: &LocalPreferences,
) -> Result<(), PreferencesError> {
    let path = path.as_ref();
    // Cổng chặn cuối: không bao giờ ghi tệp tuỳ chọn có trường giống bí mật.
    CredentialScope::assert_no_credentials_in(prefs)?;
    let body = to_toml_string(prefs)?;
    write_atomically(path, &body)
}

/// TOML mà `prefs` sẽ sinh ra — dùng cho hộp thoại xem trước và test cấu trúc.
pub fn to_toml_string(prefs: &LocalPreferences) -> Result<String, PreferencesError> {
    toml::to_string(&WirePreferences::from(prefs))
        .map_err(|source| PreferencesError::Serialize { source })
}

pub(crate) fn temp_sibling(path: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| PREFERENCES_FILE_NAME.to_string());
    path.with_file_name(format!(".{name}.{}.{sequence}.tmp", std::process::id()))
}

// ============================================================================
// API rút gọn dùng chung — `UiPreferences` / `Preferences`
// ============================================================================

fn default_policy_version() -> String {
    PREFERENCES_POLICY_VERSION.to_string()
}

/// Cỡ chữ gốc của slot truyện trong [`FontSlotsConfig::default`], dùng làm mốc quy đổi
/// cho [`UiPreferences::font_scale_percent`] (100 % = cỡ gốc).
const BASE_FONT_SIZE_PT: f32 = 15.0;

/// Tuỳ chọn giao diện ở dạng phẳng, dễ gắn vào hộp thoại cài đặt.
///
/// Đây là **bề mặt rút gọn** của [`LocalPreferences`]: mọi trường ở đây đều ánh xạ 1-1
/// sang một trường của `LocalPreferences` (xem [`UiPreferences::apply_to`]), không có
/// trường riêng và tuyệt đối không có bí mật.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPreferences {
    pub theme: ThemeMode,
    /// Tên phông chữ cho slot truyện; rỗng nghĩa là dùng phông nhúng mặc định.
    pub font_family: String,
    /// Tỷ lệ cỡ chữ theo phần trăm, hợp lệ `75..=200`.
    pub font_scale_percent: u16,
    /// Khoá chế độ stream: `auto` / `on` / `off`.
    pub stream_mode: String,
    /// Mã model đang chọn; rỗng nghĩa là để tầng AI tự chọn.
    pub model_selector: String,
    /// Hiện nhật ký chi tiết trong panel log.
    pub show_advanced_logs: bool,
}

impl Default for UiPreferences {
    fn default() -> Self {
        Self {
            theme: ThemeMode::default(),
            font_family: String::new(),
            font_scale_percent: 100,
            stream_mode: StreamMode::default().as_str().to_string(),
            model_selector: String::new(),
            show_advanced_logs: false,
        }
    }
}

impl UiPreferences {
    /// Khoảng hợp lệ của [`Self::font_scale_percent`].
    pub const FONT_SCALE_RANGE: std::ops::RangeInclusive<u16> = 75..=200;

    /// Chế độ stream đã chọn, đã kiểm hợp lệ.
    pub fn stream_mode(&self) -> Result<StreamMode, PreferencesError> {
        self.stream_mode
            .parse::<StreamMode>()
            .map_err(|_| PreferencesError::InvalidValue {
                field: "ui.stream_mode",
                reason: format!(
                    "'{}' không hợp lệ (chỉ nhận auto, on, off)",
                    self.stream_mode
                ),
            })
    }

    /// Ghi đè các trường giao diện của `target`, giữ nguyên phần còn lại.
    ///
    /// Trả lỗi khi `font_scale_percent` ngoài `75..=200` hoặc `stream_mode` không đọc
    /// được; `target` chỉ bị sửa khi mọi giá trị đều hợp lệ.
    pub fn apply_to(&self, target: &mut LocalPreferences) -> Result<(), PreferencesError> {
        validate_font_scale(self.font_scale_percent)?;
        let stream_mode = self.stream_mode()?;
        let fonts = &mut target.fonts;
        let slot = sanitize_optional_text(Some(self.font_family.clone()));
        if let Some(name) = slot {
            fonts.story_font = Some(name.clone());
            fonts.ui_font = Some(name.clone());
            fonts.log_font = Some(name);
        } else {
            fonts.story_font = None;
            fonts.ui_font = None;
            fonts.log_font = None;
        }
        let scale = f32::from(self.font_scale_percent) / 100.0;
        let defaults = FontSlotsConfig::default();
        fonts.story_size_pt = clamp_pt(BASE_FONT_SIZE_PT * scale, defaults.story_size_pt);
        fonts.ui_size_pt = clamp_pt(defaults.ui_size_pt * scale, defaults.ui_size_pt);
        fonts.log_size_pt = clamp_pt(defaults.log_size_pt * scale, defaults.log_size_pt);
        target.theme = ThemeChoice::from(self.theme);
        target.stream_mode = stream_mode;
        target.selected_model = sanitize_optional_text(Some(self.model_selector.clone()));
        target.show_advanced_logs = self.show_advanced_logs;
        Ok(())
    }
}

impl From<&LocalPreferences> for UiPreferences {
    fn from(value: &LocalPreferences) -> Self {
        let scale = if BASE_FONT_SIZE_PT > 0.0 {
            (value.fonts.story_size_pt / BASE_FONT_SIZE_PT * 100.0).round()
        } else {
            100.0
        };
        let percent = if scale.is_finite() {
            scale.clamp(0.0, f32::from(u16::MAX)) as u16
        } else {
            100
        };
        Self {
            theme: ThemeMode::from(value.theme),
            font_family: value.fonts.story_font.clone().unwrap_or_default(),
            font_scale_percent: percent,
            stream_mode: value.stream_mode.as_str().to_string(),
            model_selector: value.selected_model.clone().unwrap_or_default(),
            show_advanced_logs: value.show_advanced_logs,
        }
    }
}

/// Tệp `preferences.toml` ở dạng phẳng: nhóm giao diện + phiên bản chính sách.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub ui: UiPreferences,
    #[serde(default = "default_policy_version")]
    pub policy_version: String,
}

impl Default for Preferences {
    /// Mặc định luôn mang sẵn phiên bản chính sách hiện tại, nên tệp thiếu hoặc hỏng
    /// trả về `Preferences::default()` vẫn được coi là "đúng phiên bản".
    fn default() -> Self {
        Self {
            ui: UiPreferences::default(),
            policy_version: default_policy_version(),
        }
    }
}

impl Preferences {
    /// Bọc [`LocalPreferences`] thành dạng phẳng (giữ nguyên các trường không thuộc
    /// nhóm giao diện ở phía `LocalPreferences`).
    pub fn from_local(value: &LocalPreferences) -> Self {
        Self {
            ui: UiPreferences::from(value),
            policy_version: default_policy_version(),
        }
    }

    /// Áp nhóm giao diện trở lại `target`, giữ nguyên phần save/AI cục bộ khác.
    pub fn apply_to(&self, target: &mut LocalPreferences) -> Result<(), PreferencesError> {
        self.ui.apply_to(target)
    }

    /// Phiên bản chính sách có khớp bản hiện tại không.
    pub fn is_current_policy(&self) -> bool {
        self.policy_version == PREFERENCES_POLICY_VERSION
    }
}

/// Tên thay thế cho [`UiPreferences`] khi hộp thoại cài đặt nói về "tuỳ chọn trình
/// soạn" (khái niệm `FocusedEditorKind` trong `src/ui/editor_history.rs`).
pub type EditorPreferences = UiPreferences;

fn validate_font_scale(percent: u16) -> Result<(), PreferencesError> {
    if UiPreferences::FONT_SCALE_RANGE.contains(&percent) {
        return Ok(());
    }
    Err(PreferencesError::InvalidValue {
        field: "ui.font_scale_percent",
        reason: format!(
            "{percent}% ngoài khoảng cho phép {}–{}%",
            UiPreferences::FONT_SCALE_RANGE.start(),
            UiPreferences::FONT_SCALE_RANGE.end()
        ),
    })
}

/// Kiểm tra tính hợp lệ trước khi ghi: cỡ chữ 75–200 %, chế độ stream đọc được.
pub fn validate_preferences(prefs: &Preferences) -> Result<(), PreferencesError> {
    validate_font_scale(prefs.ui.font_scale_percent)?;
    prefs.ui.stream_mode()?;
    Ok(())
}

/// Đọc `preferences.toml` dạng phẳng.
///
/// Thiếu tệp, tệp rác hay TOML hỏng đều trả [`Preferences::default`] — **không** lỗi,
/// để cấu hình hỏng không bao giờ chặn khởi động và không bao giờ chạm vào save.
/// Khoá TOML lạ được bỏ qua.
pub fn load_preferences(path: &Path) -> Result<Preferences, PreferencesError> {
    let Ok(body) = std::fs::read_to_string(path) else {
        return Ok(Preferences::default());
    };
    if body.trim().is_empty() {
        return Ok(Preferences::default());
    }
    let Ok(flat) = toml::from_str::<Preferences>(&body) else {
        return Ok(Preferences::default());
    };
    Ok(Preferences {
        ui: flat.ui,
        policy_version: if flat.policy_version.trim().is_empty() {
            default_policy_version()
        } else {
            flat.policy_version
        },
    })
}

/// Ghi `preferences.toml` dạng phẳng theo kiểu **nguyên tử** (`*.tmp` rồi `rename`),
/// nên không bao giờ để lại tệp bị cắt cụt hay tệp tạm.
pub fn save_preferences(path: &Path, prefs: &Preferences) -> Result<(), PreferencesError> {
    validate_preferences(prefs)?;
    let mut normalized = prefs.clone();
    if normalized.policy_version.trim().is_empty() {
        normalized.policy_version = default_policy_version();
    }
    let body =
        toml::to_string(&normalized).map_err(|source| PreferencesError::Serialize { source })?;
    write_atomically(path, &body)
}

pub(crate) fn write_atomically(path: &Path, body: &str) -> Result<(), PreferencesError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|source| PreferencesError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let temp_path = temp_sibling(path);
    let write_result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temp_path)?;
        file.write_all(body.as_bytes())?;
        file.sync_all()
    })();
    if let Err(source) = write_result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(PreferencesError::Io {
            path: temp_path,
            source,
        });
    }
    if let Err(source) = std::fs::rename(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(PreferencesError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

// ============================================================================
// Wire (serde) — `ThemeChoice` và `FontSlotsConfig` do module khác sở hữu, không serde
// ============================================================================

/// Giao diện màu người chơi chọn, bản có `serde` của [`ThemeChoice`].
///
/// `ThemeChoice` thuộc `src/platform/appearance.rs` (chủ sở hữu khác) nên không mang
/// `serde`; kiểu này là bản ghi được xuống `preferences.toml` và đổi qua lại 1-1.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    /// Khoá lưu trữ trong `preferences.toml`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// Nhãn hiển thị tiếng Việt cho hộp thoại cài đặt.
    pub fn label_vi(self) -> &'static str {
        match self {
            Self::System => "Theo hệ thống",
            Self::Light => "Sáng",
            Self::Dark => "Tối",
        }
    }

    /// Nhận khoá lưu trữ (`system`) lẫn nhãn tiếng Việt (`Sáng`) để người dùng sửa
    /// tay tệp TOML vẫn đọc được. Không phân biệt hoa thường.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "system" | "auto" | "theo hệ thống" => Some(Self::System),
            "light" | "sáng" | "sang" => Some(Self::Light),
            "dark" | "tối" | "toi" => Some(Self::Dark),
            _ => None,
        }
    }
}

impl std::fmt::Display for ThemeMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl From<ThemeChoice> for ThemeMode {
    fn from(value: ThemeChoice) -> Self {
        match value {
            ThemeChoice::System => Self::System,
            ThemeChoice::Light => Self::Light,
            ThemeChoice::Dark => Self::Dark,
        }
    }
}

impl From<ThemeMode> for ThemeChoice {
    fn from(value: ThemeMode) -> Self {
        match value {
            ThemeMode::System => Self::System,
            ThemeMode::Light => Self::Light,
            ThemeMode::Dark => Self::Dark,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct WireFonts {
    #[serde(skip_serializing_if = "Option::is_none")]
    story_font: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    composer_font: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ui_font: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log_font: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    story_size_pt: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ui_size_pt: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log_size_pt: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    story_line_height_multiplier: Option<f32>,
}

impl From<&FontSlotsConfig> for WireFonts {
    fn from(value: &FontSlotsConfig) -> Self {
        Self {
            story_font: value.story_font.clone(),
            composer_font: value.composer_font.clone(),
            ui_font: value.ui_font.clone(),
            log_font: value.log_font.clone(),
            story_size_pt: Some(value.story_size_pt),
            ui_size_pt: Some(value.ui_size_pt),
            log_size_pt: Some(value.log_size_pt),
            story_line_height_multiplier: Some(value.story_line_height_multiplier),
        }
    }
}

impl From<WireFonts> for FontSlotsConfig {
    fn from(value: WireFonts) -> Self {
        let defaults = FontSlotsConfig::default();
        Self {
            story_font: value.story_font,
            composer_font: value.composer_font,
            ui_font: value.ui_font,
            log_font: value.log_font,
            story_size_pt: value.story_size_pt.unwrap_or(defaults.story_size_pt),
            ui_size_pt: value.ui_size_pt.unwrap_or(defaults.ui_size_pt),
            log_size_pt: value.log_size_pt.unwrap_or(defaults.log_size_pt),
            story_line_height_multiplier: value
                .story_line_height_multiplier
                .unwrap_or(defaults.story_line_height_multiplier),
        }
    }
}

fn default_true() -> bool {
    true
}

/// Bản wire của [`LocalPreferences`]: trường vô hướng đứng trước, bảng (`splitter`,
/// `fonts`, `input`) đứng sau để TOML không gặp giá trị nằm sau bảng.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct WirePreferences {
    #[serde(default = "default_policy_version")]
    policy_version: String,
    #[serde(default)]
    theme: ThemeMode,
    #[serde(default)]
    layout_preset: LayoutPresetChoice,
    #[serde(default)]
    stream_mode: StreamMode,
    #[serde(default)]
    applied_stream_mode: StreamMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selected_model: Option<String>,
    #[serde(default = "default_true")]
    check_updates_on_startup: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    skipped_update_version: Option<String>,
    #[serde(default)]
    show_advanced_logs: bool,
    #[serde(default)]
    splitter: SplitterPreferences,
    #[serde(default)]
    fonts: WireFonts,
    #[serde(default)]
    input: InputPreferences,
}

impl From<&LocalPreferences> for WirePreferences {
    fn from(value: &LocalPreferences) -> Self {
        Self {
            policy_version: default_policy_version(),
            theme: ThemeMode::from(value.theme),
            layout_preset: value.layout_preset,
            stream_mode: value.stream_mode,
            applied_stream_mode: value.applied_stream_mode,
            selected_model: value.selected_model.clone(),
            check_updates_on_startup: value.check_updates_on_startup,
            skipped_update_version: value.skipped_update_version.clone(),
            show_advanced_logs: value.show_advanced_logs,
            splitter: value.splitter,
            fonts: WireFonts::from(&value.fonts),
            input: value.input,
        }
    }
}

impl From<WirePreferences> for LocalPreferences {
    fn from(value: WirePreferences) -> Self {
        Self {
            theme: ThemeChoice::from(value.theme),
            layout_preset: value.layout_preset,
            stream_mode: value.stream_mode,
            applied_stream_mode: value.applied_stream_mode,
            selected_model: value.selected_model,
            check_updates_on_startup: value.check_updates_on_startup,
            skipped_update_version: value.skipped_update_version,
            show_advanced_logs: value.show_advanced_logs,
            splitter: value.splitter,
            fonts: FontSlotsConfig::from(value.fonts),
            input: value.input,
        }
    }
}

// ============================================================================
// Editor xem trước Apply/Cancel
// ============================================================================

/// Nhóm trường cho [`PreferencesEditor::reset_group`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreferenceGroup {
    Theme,
    Fonts,
    Layout,
    Ai,
    Input,
    Updates,
}

impl PreferenceGroup {
    pub const ALL: [Self; 6] = [
        Self::Theme,
        Self::Fonts,
        Self::Layout,
        Self::Ai,
        Self::Input,
        Self::Updates,
    ];

    pub fn label_vi(self) -> &'static str {
        match self {
            Self::Theme => "Giao diện màu",
            Self::Fonts => "Phông chữ",
            Self::Layout => "Bố cục",
            Self::Ai => "Trí tuệ nhân tạo",
            Self::Input => "Nhập liệu",
            Self::Updates => "Cập nhật",
        }
    }
}

/// Một trường thực sự khác giữa `saved` và `draft`, kèm mô tả trước/sau cho hộp thoại
/// xem trước.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreferenceDiff {
    pub field: &'static str,
    pub before: String,
    pub after: String,
}

impl PreferenceDiff {
    pub fn new(field: &'static str, before: impl Into<String>, after: impl Into<String>) -> Self {
        Self {
            field,
            before: before.into(),
            after: after.into(),
        }
    }
}

/// Mô hình **xem trước**: người chơi chỉnh `draft`, xem `diff` rồi Áp dụng hoặc Huỷ.
///
/// `apply` trả về [`LocalPreferences`] để tầng gọi tự ghi đĩa (thường qua
/// [`save_local_preferences`]); module này không tự ghi để test được không cần I/O.
#[derive(Debug, Clone, PartialEq)]
pub struct PreferencesEditor {
    saved: LocalPreferences,
    draft: LocalPreferences,
}

impl PreferencesEditor {
    pub fn new(saved: LocalPreferences) -> Self {
        Self {
            draft: saved.clone(),
            saved,
        }
    }

    /// Giá trị đã áp gần nhất (nguồn sự thật khi người chơi bấm Huỷ).
    pub fn saved(&self) -> &LocalPreferences {
        &self.saved
    }

    pub fn draft(&self) -> &LocalPreferences {
        &self.draft
    }

    /// Bản nháp cho UI chỉnh trực tiếp. UI **không** được sửa `applied_stream_mode`;
    /// `apply` luôn giữ nguyên giá trị đang áp của lượt hiện tại.
    pub fn draft_mut(&mut self) -> &mut LocalPreferences {
        &mut self.draft
    }

    pub fn is_dirty(&self) -> bool {
        self.saved != self.draft
    }

    /// Chốt bản nháp: ghi đè `saved`, trả về giá trị cần lưu xuống đĩa.
    pub fn apply(&mut self) -> LocalPreferences {
        let mut next = self.draft.clone().sanitized();
        next.applied_stream_mode = self.saved.applied_stream_mode;
        self.saved = next.clone();
        self.draft = next.clone();
        next
    }

    /// Huỷ bản nháp, trả về đúng giá trị đã áp gần nhất.
    pub fn cancel(&mut self) -> LocalPreferences {
        self.draft = self.saved.clone();
        self.saved.clone()
    }

    /// Chỉ những trường thực sự đổi, theo thứ tự cố định.
    pub fn diff(&self) -> Vec<PreferenceDiff> {
        let mut changes = Vec::new();
        if self.saved.theme != self.draft.theme {
            changes.push(PreferenceDiff::new(
                "theme",
                theme_label(self.saved.theme),
                theme_label(self.draft.theme),
            ));
        }
        if self.saved.layout_preset != self.draft.layout_preset {
            changes.push(PreferenceDiff::new(
                "layout.preset",
                self.saved.layout_preset.label_vi(),
                self.draft.layout_preset.label_vi(),
            ));
        }
        if self.saved.splitter != self.draft.splitter {
            changes.push(PreferenceDiff::new(
                "layout.splitter",
                format_ratio(self.saved.splitter),
                format_ratio(self.draft.splitter),
            ));
        }
        if self.saved.stream_mode != self.draft.stream_mode {
            changes.push(PreferenceDiff::new(
                "ai.stream_mode",
                self.saved.stream_mode.as_str(),
                self.draft.stream_mode.as_str(),
            ));
        }
        if self.saved.applied_stream_mode != self.draft.applied_stream_mode {
            changes.push(PreferenceDiff::new(
                "ai.applied_stream_mode",
                self.saved.applied_stream_mode.as_str(),
                self.draft.applied_stream_mode.as_str(),
            ));
        }
        if self.saved.selected_model != self.draft.selected_model {
            changes.push(PreferenceDiff::new(
                "ai.selected_model",
                format_optional(&self.saved.selected_model),
                format_optional(&self.draft.selected_model),
            ));
        }
        self.push_font_diffs(&mut changes);
        if self.saved.input != self.draft.input {
            changes.push(PreferenceDiff::new(
                "input.flags",
                format_input(self.saved.input),
                format_input(self.draft.input),
            ));
        }
        if self.saved.check_updates_on_startup != self.draft.check_updates_on_startup {
            changes.push(PreferenceDiff::new(
                "updates.check_on_startup",
                bool_label(self.saved.check_updates_on_startup),
                bool_label(self.draft.check_updates_on_startup),
            ));
        }
        if self.saved.skipped_update_version != self.draft.skipped_update_version {
            changes.push(PreferenceDiff::new(
                "updates.skipped_version",
                format_optional(&self.saved.skipped_update_version),
                format_optional(&self.draft.skipped_update_version),
            ));
        }
        changes
    }

    fn push_font_diffs(&self, changes: &mut Vec<PreferenceDiff>) {
        let before = &self.saved.fonts;
        let after = &self.draft.fonts;
        let slots = [
            ("fonts.story_font", &before.story_font, &after.story_font),
            (
                "fonts.composer_font",
                &before.composer_font,
                &after.composer_font,
            ),
            ("fonts.ui_font", &before.ui_font, &after.ui_font),
            ("fonts.log_font", &before.log_font, &after.log_font),
        ];
        for (field, old, new) in slots {
            if old != new {
                changes.push(PreferenceDiff::new(
                    field,
                    format_optional(old),
                    format_optional(new),
                ));
            }
        }
        let sizes = [
            (
                "fonts.story_size_pt",
                before.story_size_pt,
                after.story_size_pt,
            ),
            ("fonts.ui_size_pt", before.ui_size_pt, after.ui_size_pt),
            ("fonts.log_size_pt", before.log_size_pt, after.log_size_pt),
            (
                "fonts.story_line_height_multiplier",
                before.story_line_height_multiplier,
                after.story_line_height_multiplier,
            ),
        ];
        for (field, old, new) in sizes {
            if old != new {
                changes.push(PreferenceDiff::new(field, format_f32(old), format_f32(new)));
            }
        }
    }

    /// Đưa một nhóm trong bản nháp về mặc định (chưa áp cho tới khi bấm Áp dụng).
    pub fn reset_group(&mut self, group: PreferenceGroup) {
        let defaults = LocalPreferences::default();
        match group {
            PreferenceGroup::Theme => self.draft.theme = defaults.theme,
            PreferenceGroup::Fonts => self.draft.fonts = defaults.fonts,
            PreferenceGroup::Layout => {
                self.draft.layout_preset = defaults.layout_preset;
                self.draft.splitter = defaults.splitter;
            }
            PreferenceGroup::Ai => {
                self.draft.stream_mode = defaults.stream_mode;
                self.draft.selected_model = defaults.selected_model;
            }
            PreferenceGroup::Input => self.draft.input = defaults.input,
            PreferenceGroup::Updates => {
                self.draft.check_updates_on_startup = defaults.check_updates_on_startup;
                self.draft.skipped_update_version = defaults.skipped_update_version;
            }
        }
    }

    /// Đưa toàn bộ bản nháp về mặc định.
    pub fn reset_to_defaults(&mut self) {
        self.draft = LocalPreferences::default();
    }

    /// Chế độ stream của lượt đang chạy — đọc từ giá trị đã áp, không từ bản nháp.
    pub fn stream_mode_in_flight(&self) -> StreamMode {
        self.saved.stream_mode_in_flight()
    }

    /// Chế độ stream sẽ dùng cho lượt kế tiếp sau khi áp bản nháp.
    pub fn stream_mode_for_next_turn(&self) -> StreamMode {
        self.draft.stream_mode_for_next_turn()
    }
}

fn theme_label(theme: ThemeChoice) -> &'static str {
    match theme {
        ThemeChoice::System => "Theo hệ thống",
        ThemeChoice::Light => "Sáng",
        ThemeChoice::Dark => "Tối",
    }
}

fn bool_label(value: bool) -> &'static str {
    if value { "bật" } else { "tắt" }
}

fn format_optional(value: &Option<String>) -> String {
    match value {
        Some(text) => text.clone(),
        None => "(mặc định)".to_string(),
    }
}

fn format_f32(value: f32) -> String {
    format!("{value:.3}")
}

fn format_ratio(value: SplitterPreferences) -> String {
    format!(
        "trái {:.3} / phải {:.3} / trạng thái {:.3}",
        value.left, value.right, value.left_status
    )
}

fn format_input(value: InputPreferences) -> String {
    format!(
        "Enter gửi: {}; giữ nháp: {}; mốc thời gian: {}; tự lưu nháp: {}",
        bool_label(value.enter_sends),
        bool_label(value.keep_draft_on_send),
        bool_label(value.show_timestamps),
        bool_label(value.autosave_draft),
    )
}

// ============================================================================
// Test đơn vị — tên bắt đầu bằng `preferences_`
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn preferences_scratch_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("không tạo được thư mục tạm")
    }

    fn preferences_fully_populated_ui() -> UiPreferences {
        UiPreferences {
            theme: ThemeMode::Dark,
            font_family: "SVN-Avenir Next".to_string(),
            font_scale_percent: 125,
            stream_mode: "off".to_string(),
            model_selector: "gpt-5".to_string(),
            show_advanced_logs: true,
        }
    }

    #[test]
    fn preferences_missing_file_returns_default() {
        let dir = preferences_scratch_dir();
        let path = preferences_path(dir.path());
        assert!(!path.exists());
        let loaded = load_preferences(&path).expect("thiếu tệp phải trả mặc định, không lỗi");
        assert_eq!(loaded, Preferences::default());
        assert_eq!(loaded.policy_version, PREFERENCES_POLICY_VERSION);
        assert_eq!(loaded.ui.font_scale_percent, 100);
        assert!(loaded.ui.font_family.is_empty());
    }

    #[test]
    fn preferences_blank_file_returns_default() {
        let dir = preferences_scratch_dir();
        let path = preferences_path(dir.path());
        std::fs::write(&path, "   \n\n").expect("không ghi được tệp rỗng");
        let loaded = load_preferences(&path).expect("tệp rỗng phải trả mặc định");
        assert_eq!(loaded, Preferences::default());
    }

    #[test]
    fn preferences_corrupt_file_falls_back_to_default() {
        let dir = preferences_scratch_dir();
        let path = preferences_path(dir.path());
        std::fs::write(&path, "ui = { font_scale_percent = ][ broken").expect("không ghi được tệp");
        let loaded = load_preferences(&path).expect("TOML hỏng phải trả mặc định, không lỗi");
        assert_eq!(loaded, Preferences::default());
    }

    #[test]
    fn preferences_round_trip_save_load() {
        let dir = preferences_scratch_dir();
        let path = preferences_path(dir.path());
        let original = Preferences {
            ui: preferences_fully_populated_ui(),
            policy_version: PREFERENCES_POLICY_VERSION.to_string(),
        };
        save_preferences(&path, &original).expect("không lưu được tuỳ chọn");
        let loaded = load_preferences(&path).expect("không đọc lại được tuỳ chọn");
        assert_eq!(loaded, original);
    }

    #[test]
    fn preferences_round_trip_keeps_no_credential_keys() {
        let dir = preferences_scratch_dir();
        let path = preferences_path(dir.path());
        let prefs = Preferences {
            ui: preferences_fully_populated_ui(),
            policy_version: PREFERENCES_POLICY_VERSION.to_string(),
        };
        save_preferences(&path, &prefs).expect("không lưu được tuỳ chọn");
        let body = std::fs::read_to_string(&path).expect("không đọc được tệp");
        for forbidden in ["api_key", "apikey", "token", "secret", "password", "bearer"] {
            assert!(
                !body.to_ascii_lowercase().contains(forbidden),
                "TOML tuỳ chọn không được chứa `{forbidden}`:\n{body}"
            );
        }
    }

    #[test]
    fn preferences_tolerates_unknown_keys() {
        let dir = preferences_scratch_dir();
        let path = preferences_path(dir.path());
        std::fs::write(
            &path,
            "policy_version = \"preferences_v1\"\n[ui]\nfont_scale_percent = 130\ntheme = \"dark\"\n[unknown_table]\nkhoa_la = 1\n",
        )
        .expect("không ghi được tệp");
        let loaded = load_preferences(&path).expect("khoá lạ phải được bỏ qua");
        assert_eq!(loaded.ui.font_scale_percent, 130);
        assert_eq!(loaded.ui.theme, ThemeMode::Dark);
    }

    #[test]
    fn preferences_rejects_scale_300() {
        let prefs = Preferences {
            ui: UiPreferences {
                font_scale_percent: 300,
                ..UiPreferences::default()
            },
            ..Preferences::default()
        };
        let error = validate_preferences(&prefs).expect_err("300% phải bị từ chối");
        assert!(
            matches!(error, PreferencesError::InvalidValue { field, .. } if field == "ui.font_scale_percent")
        );
        let message = error.to_string();
        assert!(
            message.contains("300"),
            "thông báo phải nêu giá trị sai: {message}"
        );
    }

    #[test]
    fn preferences_rejects_scale_74() {
        let prefs = Preferences {
            ui: UiPreferences {
                font_scale_percent: 74,
                ..UiPreferences::default()
            },
            ..Preferences::default()
        };
        let error = validate_preferences(&prefs).expect_err("74% phải bị từ chối");
        assert!(matches!(error, PreferencesError::InvalidValue { .. }));
    }

    #[test]
    fn preferences_accepts_scale_boundaries() {
        for percent in [75_u16, 100, 200] {
            let prefs = Preferences {
                ui: UiPreferences {
                    font_scale_percent: percent,
                    ..UiPreferences::default()
                },
                ..Preferences::default()
            };
            validate_preferences(&prefs).expect("biên 75..=200 phải hợp lệ");
        }
    }

    #[test]
    fn preferences_rejects_unknown_stream_mode() {
        let mut prefs = Preferences {
            ui: UiPreferences {
                stream_mode: "thinh_thoang".to_string(),
                ..UiPreferences::default()
            },
            ..Preferences::default()
        };
        assert!(validate_preferences(&prefs).is_err());
        prefs.ui.stream_mode = "on".to_string();
        assert!(validate_preferences(&prefs).is_ok());
    }

    #[test]
    fn preferences_save_refuses_invalid_value() {
        let dir = preferences_scratch_dir();
        let path = preferences_path(dir.path());
        let prefs = Preferences {
            ui: UiPreferences {
                font_scale_percent: 10,
                ..UiPreferences::default()
            },
            ..Preferences::default()
        };
        assert!(save_preferences(&path, &prefs).is_err());
        assert!(!path.exists(), "không được ghi tệp khi dữ liệu sai");
    }

    #[test]
    fn preferences_atomic_write_leaves_no_tmp_file() {
        let dir = preferences_scratch_dir();
        let path = preferences_path(dir.path());
        save_preferences(&path, &Preferences::default()).expect("không lưu được tuỳ chọn");
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .expect("không đọc được thư mục")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "còn tệp tạm: {leftovers:?}");
        assert_eq!(
            std::fs::read_dir(dir.path())
                .expect("không đọc được thư mục")
                .filter_map(|entry| entry.ok())
                .count(),
            1,
            "chỉ được còn đúng preferences.toml"
        );
    }

    #[test]
    fn preferences_overwrite_keeps_single_file() {
        let dir = preferences_scratch_dir();
        let path = preferences_path(dir.path());
        for percent in [80_u16, 90, 100] {
            let prefs = Preferences {
                ui: UiPreferences {
                    font_scale_percent: percent,
                    ..UiPreferences::default()
                },
                ..Preferences::default()
            };
            save_preferences(&path, &prefs).expect("không lưu được tuỳ chọn");
        }
        let loaded = load_preferences(&path).expect("không đọc lại được tuỳ chọn");
        assert_eq!(loaded.ui.font_scale_percent, 100);
    }

    #[test]
    fn preferences_local_stream_mode_applies_next_turn_only() {
        let mut local = LocalPreferences {
            stream_mode: StreamMode::Off,
            ..LocalPreferences::default()
        };
        assert_eq!(
            local.stream_mode_in_flight(),
            StreamMode::Auto,
            "đổi giữa lượt không được ảnh hưởng lượt đang chạy"
        );
        assert_eq!(local.stream_mode_for_next_turn(), StreamMode::Off);
        assert_eq!(local.promote_stream_mode(), StreamMode::Off);
        assert_eq!(local.stream_mode_in_flight(), StreamMode::Off);
    }

    #[test]
    fn preferences_editor_apply_keeps_in_flight_stream_mode() {
        let local = LocalPreferences {
            applied_stream_mode: StreamMode::Auto,
            ..LocalPreferences::default()
        };
        let mut editor = PreferencesEditor::new(local);
        editor.draft_mut().stream_mode = StreamMode::On;
        assert_eq!(editor.stream_mode_in_flight(), StreamMode::Auto);
        assert_eq!(editor.stream_mode_for_next_turn(), StreamMode::On);
        let applied = editor.apply();
        assert_eq!(applied.applied_stream_mode, StreamMode::Auto);
        assert_eq!(editor.saved().applied_stream_mode, StreamMode::Auto);
        assert!(!editor.is_dirty());
    }

    #[test]
    fn preferences_flat_and_local_models_agree() {
        let mut local = LocalPreferences::default();
        let ui = preferences_fully_populated_ui();
        ui.apply_to(&mut local)
            .expect("không áp được tuỳ chọn giao diện");
        let flat = Preferences::from_local(&local);
        assert_eq!(flat.ui, ui);
        assert_eq!(flat.policy_version, PREFERENCES_POLICY_VERSION);
    }
}
