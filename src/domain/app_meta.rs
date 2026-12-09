//! Metadata ứng dụng, thông tin tác giả và so sánh phiên bản cập nhật (T69).
//!
//! Module này **thuần dữ liệu**: không I/O, không GUI, không HTTP. Nhờ vậy hộp thoại
//! Giới thiệu, thanh Status Bar và bộ kiểm tra cập nhật dùng chung đúng một nguồn chuỗi
//! thương hiệu (`crate::APP_ID`, `crate::APP_NAME`, `crate::WINDOW_TITLE`) và cùng một
//! quyết định `UpdateDecision` tất định, kiểm thử được mà không cần mạng.
//!
//! Ba bất biến được cưỡng chế ở đây:
//!
//! * **Chỉ thông báo**: `decide_update` không bao giờ tải tệp, không bao giờ ghi đè
//!   binary; nó chỉ trả về "có bản mới hơn" hay không.
//! * **Không hạ cấp / không báo sai**: chỉ `release.version > current` mới sinh
//!   `NewerAvailable`; bản bằng hoặc cũ hơn không kích hoạt thông báo nào.
//! * **Tôn trọng người chơi**: phiên bản đã bỏ qua và công tắc tự động kiểm tra đều
//!   chặn thông báo, nhưng kiểm tra thủ công vẫn thấy bản mới.

use semver::Version;
use serde::Deserialize;
use thiserror::Error;

use crate::{APP_ID, APP_NAME, WINDOW_TITLE};

/// Phiên bản ứng dụng đang chạy (lấy từ `Cargo.toml`).
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Tên tác giả / nhà phát triển hiển thị trong hộp thoại Giới thiệu.
pub const AUTHOR_NAME: &str = "NT Studio";

/// Tên studio. Hiện trùng tác giả nhưng tách hằng để sau này đổi nhà phát hành.
pub const STUDIO_NAME: &str = AUTHOR_NAME;

/// Mô tả ngắn gọn về trò chơi (tiếng Việt có dấu).
pub const PROJECT_DESCRIPTION_VI: &str =
    "Game nhập vai AI bằng văn bản, viết thuần Rust, chạy trên Windows, macOS và Linux.";

/// Dòng bản quyền hiển thị ở chân hộp thoại Giới thiệu.
pub const COPYRIGHT_NOTICE: &str = "© 2026 NT Studio. Bảo lưu mọi quyền.";

/// Tên giấy phép của dự án.
pub const LICENSE_NAME: &str = "MIT";

/// Liên kết văn bản giấy phép.
pub const LICENSE_URL: &str = "https://opensource.org/license/mit";

/// Thông báo giấy phép ngắn gọn.
pub const LICENSE_NOTICE_VI: &str = "Phát hành theo giấy phép MIT: bạn được dùng, sửa và chia sẻ \
     miễn phí, miễn giữ nguyên thông báo bản quyền và giấy phép này.";

/// Ghi công thư viện bên thứ ba (chỉ nêu tên, không nêu phiên bản để khỏi lệch).
pub const THIRD_PARTY_NOTICE_VI: &str =
    "Trò chơi dùng egui/eframe, SQLite (rusqlite), reqwest, semver, serde và tokio.";

/// Trang chủ dự án.
pub const HOMEPAGE_URL: &str = "https://github.com/nguyenthanhstd/your-truyen";

/// Kho mã nguồn.
pub const SOURCE_URL: &str = "https://github.com/nguyenthanhstd/your-truyen";

/// Danh sách bản phát hành.
pub const RELEASES_URL: &str = "https://github.com/nguyenthanhstd/your-truyen/releases";

/// Trang báo lỗi / góp ý.
pub const ISSUES_URL: &str = "https://github.com/nguyenthanhstd/your-truyen/issues";

/// Manifest JSON tự phát hành.
pub const UPDATE_MANIFEST_URL: &str =
    "https://github.com/nguyenthanhstd/your-truyen/releases/latest/download/update_manifest.json";

/// GitHub Releases API cho bản phát hành mới nhất.
pub const GITHUB_RELEASES_LATEST_API_URL: &str =
    "https://api.github.com/repos/nguyenthanhstd/your-truyen/releases/latest";

/// Phiên bản protocol JSON mà ứng dụng hiểu.
pub const PROTOCOL_VERSION: u32 = 2;

/// Schema save tối thiểu mà bản này còn đọc được (so với `CURRENT_SCHEMA_VERSION`).
pub const MIN_COMPATIBLE_SAVE_SCHEMA: u32 = 1;

/// Phiên bản bộ luật mặc định khi tạo thế giới mới.
pub const DEFAULT_RULES_VERSION: &str = "rules_v1";

/// Trần byte cho phản hồi kiểm tra cập nhật (chặn máy chủ trả payload phình to).
pub const UPDATE_BODY_CAP_BYTES: usize = 256 * 1024;

/// Thời gian chờ tối đa cho một lần kiểm tra cập nhật, tính bằng giây.
pub const UPDATE_TIMEOUT_SECS: u64 = 10;

/// Khoảng cách tối thiểu giữa hai lần tự kiểm tra khi mở ứng dụng (24 giờ).
pub const UPDATE_STARTUP_MIN_INTERVAL_SECS: u64 = 24 * 60 * 60;

/// Kênh phát hành. Kênh ổn định bỏ qua bản prerelease.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
}

impl UpdateChannel {
    /// Toàn bộ kênh — dùng cho UI lẫn test.
    pub const ALL: [Self; 2] = [Self::Stable, Self::Beta];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }

    /// Kênh ổn định chỉ nhận bản không có hậu tố prerelease (`1.2.0`), kênh beta nhận tất.
    pub fn accepts(self, version: &Version) -> bool {
        match self {
            Self::Stable => version.pre.is_empty(),
            Self::Beta => true,
        }
    }
}

/// Kênh mặc định của bản phát hành.
pub const DEFAULT_UPDATE_CHANNEL: UpdateChannel = UpdateChannel::Stable;

/// Thông tin một bản phát hành đọc từ manifest hoặc GitHub Releases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: Version,
    pub notes_vi: String,
    pub download_url: String,
    pub published_at: Option<String>,
}

impl ReleaseInfo {
    pub fn new(
        version: Version,
        notes_vi: impl Into<String>,
        download_url: impl Into<String>,
        published_at: Option<String>,
    ) -> Self {
        Self {
            version,
            notes_vi: notes_vi.into(),
            download_url: download_url.into(),
            published_at,
        }
    }

    /// `true` khi trang tải dùng `https://` — đúng luật `.plan/05` mục 10.
    pub fn download_url_is_secure(&self) -> bool {
        is_https_url(&self.download_url)
    }

    /// Nhãn phiên bản dạng `v1.2.3`.
    pub fn version_label(&self) -> String {
        format!("v{}", self.version)
    }

    /// Ngày phát hành để hiển thị, đã rút gọn về `YYYY-MM-DD` nếu có.
    pub fn published_label(&self) -> Option<String> {
        let raw = self.published_at.as_deref()?.trim();
        if raw.is_empty() {
            return None;
        }
        match raw.find('T') {
            Some(idx) => Some(raw[..idx].to_string()),
            None => Some(raw.to_string()),
        }
    }
}

/// Quyết định sau khi so sánh bản đang chạy với bản công bố.
///
/// Không có biến thể nào tải hay cài đặt gì — đây là hợp đồng notify-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateDecision {
    /// Đang dùng đúng bản mới nhất (hoặc bản công bố bị lọc theo kênh).
    UpToDate,
    /// Có bản mới hơn và người chơi chưa bỏ qua.
    NewerAvailable(ReleaseInfo),
    /// Bản mới hơn nhưng trùng `skipped_update_version`.
    Skipped,
    /// Người chơi đã tắt tự kiểm tra lúc khởi động.
    CheckDisabled,
    /// Bản công bố cũ hơn bản đang chạy.
    OlderOrEqual,
    /// Không đọc được số phiên bản để so sánh.
    UnparseableVersion,
}

impl UpdateDecision {
    /// Chỉ bản mới hơn chưa bị bỏ qua mới được bật chấm thông báo.
    pub fn should_notify(&self) -> bool {
        matches!(self, Self::NewerAvailable(_))
    }

    pub fn available_release(&self) -> Option<&ReleaseInfo> {
        match self {
            Self::NewerAvailable(release) => Some(release),
            _ => None,
        }
    }

    pub fn take_available_release(self) -> Option<ReleaseInfo> {
        match self {
            Self::NewerAvailable(release) => Some(release),
            _ => None,
        }
    }

    /// Câu trạng thái tiếng Việt cho Status Bar / hộp thoại.
    pub fn status_message_vi(&self, current: &Version) -> String {
        match self {
            Self::UpToDate => format!("Bạn đang dùng bản mới nhất (v{current})."),
            Self::NewerAvailable(release) => {
                format!(
                    "Có bản mới v{} (bạn đang dùng v{current}).",
                    release.version
                )
            }
            Self::Skipped => "Bạn đã bỏ qua phiên bản này.".to_string(),
            Self::CheckDisabled => "Tự động kiểm tra cập nhật đang tắt.".to_string(),
            Self::OlderOrEqual => {
                format!("Bản công bố không mới hơn bản đang dùng (v{current}).")
            }
            Self::UnparseableVersion => "Không đọc được số phiên bản để so sánh.".to_string(),
        }
    }
}

/// Lỗi đọc/so sánh dữ liệu cập nhật. Mọi biến thể đều **không nghiêm trọng** với
/// gameplay: bên gọi chỉ cần bỏ qua và chơi tiếp.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum UpdateError {
    #[error("Dữ liệu cập nhật không phải JSON hợp lệ: {0}")]
    MalformedJson(String),

    #[error("Dữ liệu cập nhật thiếu trường bắt buộc '{0}'.")]
    MissingField(&'static str),

    #[error("Chuỗi phiên bản '{0}' không đúng định dạng semver.")]
    InvalidVersion(String),

    #[error("Trang tải bản mới phải dùng https:// (nhận '{0}').")]
    InsecureDownloadUrl(String),

    #[error("Dữ liệu cập nhật vượt quá {limit} byte (nhận {actual} byte).")]
    BodyTooLarge { limit: usize, actual: usize },

    #[error("Máy chủ cập nhật trả mã HTTP {0}.")]
    HttpStatus(u16),

    #[error("Không kết nối được tới máy chủ cập nhật: {0}")]
    Network(String),

    #[error("Kiểm tra cập nhật quá thời gian chờ ({0} giây).")]
    Timeout(u64),

    #[error("Đã huỷ kiểm tra cập nhật.")]
    Cancelled,

    #[error("Địa chỉ kiểm tra cập nhật không hợp lệ: {0}")]
    InvalidEndpoint(String),
}

impl UpdateError {
    /// Mọi lỗi mạng/JSON/bao lớn đều bỏ qua được — không được treo UI, không đổi save.
    pub fn is_benign(&self) -> bool {
        !matches!(self, Self::InvalidEndpoint(_))
    }

    /// Thông điệp ngắn gọn cho Status Bar (kiểm tra thủ công).
    pub fn short_message_vi(&self) -> String {
        match self {
            Self::Timeout(secs) => format!("Kiểm tra cập nhật quá {secs} giây, bỏ qua lần này."),
            Self::Cancelled => "Đã huỷ kiểm tra cập nhật.".to_string(),
            Self::HttpStatus(code) => {
                format!("Máy chủ cập nhật trả mã HTTP {code}, bỏ qua lần này.")
            }
            Self::BodyTooLarge { .. } => "Dữ liệu cập nhật quá lớn, đã bỏ qua.".to_string(),
            Self::MalformedJson(_) | Self::MissingField(_) | Self::InvalidVersion(_) => {
                "Dữ liệu cập nhật không đọc được, bỏ qua lần này.".to_string()
            }
            Self::InsecureDownloadUrl(_) => {
                "Trang tải bản mới không dùng https, đã bỏ qua.".to_string()
            }
            Self::Network(_) => "Không kết nối được máy chủ cập nhật, bỏ qua lần này.".to_string(),
            Self::InvalidEndpoint(_) => "Địa chỉ kiểm tra cập nhật không hợp lệ.".to_string(),
        }
    }
}

/// Metadata bất biến của ứng dụng, dùng chung cho About / Status Bar / Updater.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppMeta {
    pub app_id: &'static str,
    pub display_name: &'static str,
    pub window_title: &'static str,
    pub version: &'static str,
    pub author: &'static str,
    pub studio: &'static str,
    pub description_vi: &'static str,
    pub homepage_url: &'static str,
    pub source_url: &'static str,
    pub releases_url: &'static str,
    pub issues_url: &'static str,
    pub license_name: &'static str,
    pub license_url: &'static str,
    pub copyright: &'static str,
    pub update_manifest_url: &'static str,
    pub github_releases_api_url: &'static str,
    pub protocol_version: u32,
    pub min_save_schema_version: u32,
    pub rules_version: &'static str,
}

impl AppMeta {
    /// Metadata của bản đang chạy — dùng `crate::APP_*` để không lặp chuỗi thương hiệu.
    pub const CURRENT: Self = Self {
        app_id: APP_ID,
        display_name: APP_NAME,
        window_title: WINDOW_TITLE,
        version: APP_VERSION,
        author: AUTHOR_NAME,
        studio: STUDIO_NAME,
        description_vi: PROJECT_DESCRIPTION_VI,
        homepage_url: HOMEPAGE_URL,
        source_url: SOURCE_URL,
        releases_url: RELEASES_URL,
        issues_url: ISSUES_URL,
        license_name: LICENSE_NAME,
        license_url: LICENSE_URL,
        copyright: COPYRIGHT_NOTICE,
        update_manifest_url: UPDATE_MANIFEST_URL,
        github_releases_api_url: GITHUB_RELEASES_LATEST_API_URL,
        protocol_version: PROTOCOL_VERSION,
        min_save_schema_version: MIN_COMPATIBLE_SAVE_SCHEMA,
        rules_version: DEFAULT_RULES_VERSION,
    };

    pub const fn current() -> Self {
        Self::CURRENT
    }

    /// Phiên bản đã parse; hỏng thì trả `InvalidVersion` thay vì panic.
    pub fn parsed_version(&self) -> Result<Version, UpdateError> {
        parse_version_token(self.version)
    }

    /// Nhãn `v0.1.0`.
    pub fn version_label(&self) -> String {
        format!("v{}", self.version)
    }

    /// Dòng thương hiệu: tên đầy đủ kèm mã ứng dụng.
    pub fn brand_line(&self) -> String {
        format!("{} ({})", self.display_name, self.app_id)
    }

    /// Dòng ghi công tác giả / studio.
    pub fn credit_line_vi(&self) -> String {
        format!("Tác giả: {}", self.author)
    }

    /// Nhãn nền tảng: `Windows x86_64`, `macOS aarch64`, `Linux x86_64`…
    pub fn platform_label(&self) -> String {
        platform_label_for(std::env::consts::OS, std::env::consts::ARCH)
    }

    /// Các dòng thông số kỹ thuật hiển thị trong About.
    pub fn technical_info_lines(&self) -> Vec<String> {
        vec![
            format!("Phiên bản: {}", self.version_label()),
            format!("Save Schema: tối thiểu v{}", self.min_save_schema_version),
            format!("Protocol: v{}", self.protocol_version),
            format!("Rule Pack: {}", self.rules_version),
            format!("Nền tảng: {}", self.platform_label()),
        ]
    }

    /// Toàn bộ nội dung nút `[Sao chép thông tin phiên bản]`.
    pub fn version_info_text(&self) -> String {
        let mut lines = vec![
            self.brand_line(),
            self.credit_line_vi(),
            format!("Giấy phép: {}", self.license_name),
        ];
        lines.extend(self.technical_info_lines());
        lines.push(self.copyright.to_string());
        lines.join("\n")
    }

    /// Các liên kết mở bằng trình duyệt, kèm nhãn tiếng Việt.
    pub fn link_targets(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            ("Trang chủ", self.homepage_url),
            ("Kho mã nguồn", self.source_url),
            ("Trang tải bản phát hành", self.releases_url),
            ("Báo lỗi", self.issues_url),
            ("Giấy phép mã nguồn mở", self.license_url),
        ]
    }
}

/// Nhãn nền tảng thuần hàm — tách ra để test được trên mọi OS.
pub fn platform_label_for(os: &str, arch: &str) -> String {
    let os_label = match os {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    };
    format!("{os_label} {arch}")
}

/// `true` khi chuỗi là URL `https://` có host — dùng chung cho validator và parser.
pub fn is_https_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return false;
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let host_part = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .trim();
    !host_part.is_empty() && !host_part.starts_with('.')
}

/// Loại bỏ tiền tố `v`/`V` rồi parse semver; lỗi trả về thay vì panic.
pub fn parse_version_token(raw: &str) -> Result<Version, UpdateError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return Err(UpdateError::InvalidVersion(short_token(raw)));
    }
    let without_prefix = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed)
        .trim_start();
    if without_prefix.is_empty() {
        return Err(UpdateError::InvalidVersion(short_token(raw)));
    }
    Version::parse(without_prefix).map_err(|_| UpdateError::InvalidVersion(short_token(raw)))
}

/// Rút gọn token trong thông điệp lỗi để log không phình to.
fn short_token(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut out: String = trimmed.chars().take(64).collect();
    if trimmed.chars().nth(64).is_some() {
        out.push('…');
    }
    out
}

/// Quyết định cập nhật khi ứng dụng tự kiểm tra lúc khởi động.
///
/// Chỉ trả `NewerAvailable` khi `release.version > current` **và** người chơi chưa bỏ
/// qua bản đó **và** tự kiểm tra đang bật **và** bản công bố hợp kênh ổn định.
pub fn decide_update(
    current: &Version,
    release: &ReleaseInfo,
    skipped_version: Option<&Version>,
    check_on_startup: bool,
) -> UpdateDecision {
    if !check_on_startup {
        return UpdateDecision::CheckDisabled;
    }
    decide_for_channel(current, release, skipped_version, DEFAULT_UPDATE_CHANNEL)
}

/// Quyết định theo một kênh cụ thể (stable bỏ qua prerelease).
pub fn decide_for_channel(
    current: &Version,
    release: &ReleaseInfo,
    skipped_version: Option<&Version>,
    channel: UpdateChannel,
) -> UpdateDecision {
    if !channel.accepts(&release.version) {
        return UpdateDecision::UpToDate;
    }
    if release.version == *current {
        return UpdateDecision::UpToDate;
    }
    if release.version < *current {
        return UpdateDecision::OlderOrEqual;
    }
    if skipped_version == Some(&release.version) {
        return UpdateDecision::Skipped;
    }
    UpdateDecision::NewerAvailable(release.clone())
}

/// Kiểm tra **thủ công** luôn thấy bản mới hơn, kể cả bản đã bỏ qua (UP02).
pub fn decide_manual_update(current: &Version, release: &ReleaseInfo) -> UpdateDecision {
    decide_for_channel(current, release, None, DEFAULT_UPDATE_CHANNEL)
}

/// Quyết định từ hai chuỗi phiên bản thô; chuỗi hỏng trả `UnparseableVersion`.
pub fn decide_update_from_versions(
    current: &str,
    release: &str,
    skipped_version: Option<&str>,
    check_on_startup: bool,
) -> UpdateDecision {
    let Ok(current) = parse_version_token(current) else {
        return UpdateDecision::UnparseableVersion;
    };
    let Ok(release_version) = parse_version_token(release) else {
        return UpdateDecision::UnparseableVersion;
    };
    let skipped = match skipped_version {
        Some(raw) => match parse_version_token(raw) {
            Ok(version) => Some(version),
            Err(_) => return UpdateDecision::UnparseableVersion,
        },
        None => None,
    };
    let release = ReleaseInfo::new(release_version, String::new(), String::new(), None);
    decide_update(&current, &release, skipped.as_ref(), check_on_startup)
}

#[derive(Debug, Deserialize)]
struct RawGithubRelease {
    tag_name: Option<String>,
    body: Option<String>,
    html_url: Option<String>,
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
}

/// Đọc payload `GET /repos/{owner}/{repo}/releases/latest`.
pub fn parse_github_release_json(payload: &str) -> Result<ReleaseInfo, UpdateError> {
    let raw: RawGithubRelease =
        serde_json::from_str(payload).map_err(|err| UpdateError::MalformedJson(err.to_string()))?;
    let tag = raw.tag_name.ok_or(UpdateError::MissingField("tag_name"))?;
    let version = parse_version_token(&tag)?;
    let url = raw.html_url.ok_or(UpdateError::MissingField("html_url"))?;
    if raw.draft {
        return Err(UpdateError::MissingField("bản nháp chưa phát hành"));
    }
    if !is_https_url(&url) {
        return Err(UpdateError::InsecureDownloadUrl(short_token(&url)));
    }
    Ok(ReleaseInfo::new(
        version,
        raw.body.unwrap_or_default(),
        url,
        raw.published_at,
    ))
}

#[derive(Debug, Deserialize)]
struct RawManifest {
    latest_version: Option<String>,
    version: Option<String>,
    published_at_utc: Option<String>,
    published_at: Option<String>,
    release_notes: Option<String>,
    notes: Option<String>,
    release_url: Option<String>,
    download_url: Option<String>,
    url: Option<String>,
    #[allow(dead_code)]
    min_compatible_save_schema: Option<u32>,
}

/// Đọc manifest JSON tự phát hành (`.plan/05` mục 10).
///
/// Chấp nhận cả khóa chuẩn (`latest_version`/`release_notes`/`release_url`) và khóa
/// ngắn (`version`/`notes`/`download_url`/`url`) để manifest cũ không vỡ.
pub fn parse_update_manifest_json(payload: &str) -> Result<ReleaseInfo, UpdateError> {
    let raw: RawManifest =
        serde_json::from_str(payload).map_err(|err| UpdateError::MalformedJson(err.to_string()))?;
    let version_raw = raw
        .latest_version
        .or(raw.version)
        .ok_or(UpdateError::MissingField("latest_version"))?;
    let version = parse_version_token(&version_raw)?;
    let url = raw
        .release_url
        .or(raw.download_url)
        .or(raw.url)
        .ok_or(UpdateError::MissingField("release_url"))?;
    if !is_https_url(&url) {
        return Err(UpdateError::InsecureDownloadUrl(short_token(&url)));
    }
    Ok(ReleaseInfo::new(
        version,
        raw.release_notes.or(raw.notes).unwrap_or_default(),
        url,
        raw.published_at_utc.or(raw.published_at),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(version: &str) -> ReleaseInfo {
        ReleaseInfo::new(
            Version::parse(version).expect("semver hợp lệ"),
            "Ghi chú",
            "https://example.com/releases",
            None,
        )
    }

    #[test]
    fn app_meta_reuses_crate_identity_constants() {
        let meta = AppMeta::current();
        assert_eq!(meta.app_id, crate::APP_ID);
        assert_eq!(meta.display_name, crate::APP_NAME);
        assert_eq!(meta.window_title, crate::WINDOW_TITLE);
        assert_eq!(meta.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(meta.author, "NT Studio");
        assert_eq!(meta.studio, meta.author);
    }

    #[test]
    fn brand_urls_share_one_repository() {
        for url in [
            HOMEPAGE_URL,
            SOURCE_URL,
            RELEASES_URL,
            ISSUES_URL,
            UPDATE_MANIFEST_URL,
        ] {
            assert!(is_https_url(url), "phải là https: {url}");
        }
        assert!(RELEASES_URL.starts_with(HOMEPAGE_URL));
        assert!(GITHUB_RELEASES_LATEST_API_URL.starts_with("https://api.github.com/repos/"));
        assert!(LICENSE_NOTICE_VI.contains("MIT"));
    }

    #[test]
    fn version_info_text_lists_versions_and_author() {
        let meta = AppMeta::current();
        let text = meta.version_info_text();
        assert!(text.contains(crate::APP_NAME));
        assert!(text.contains("NT Studio"));
        assert!(text.contains(&meta.version_label()));
        assert!(text.contains("Protocol: v2"));
        assert!(text.contains("Rule Pack: rules_v1"));
    }

    #[test]
    fn only_newer_release_notifies() {
        let current = Version::parse("0.1.0").unwrap();
        let newer = release("0.2.0");
        assert!(decide_update(&current, &newer, None, true).should_notify());

        let same = release("0.1.0");
        assert_eq!(
            decide_update(&current, &same, None, true),
            UpdateDecision::UpToDate
        );

        let older = release("0.0.9");
        assert_eq!(
            decide_update(&current, &older, None, true),
            UpdateDecision::OlderOrEqual
        );
    }

    #[test]
    fn skipped_and_disabled_suppress_but_manual_still_sees() {
        let current = Version::parse("0.1.0").unwrap();
        let release = release("0.2.0");
        assert_eq!(
            decide_update(&current, &release, Some(&release.version), true),
            UpdateDecision::Skipped
        );
        assert_eq!(
            decide_update(&current, &release, None, false),
            UpdateDecision::CheckDisabled
        );
        assert_eq!(
            decide_manual_update(&current, &release),
            UpdateDecision::NewerAvailable(release)
        );
    }

    #[test]
    fn stable_channel_ignores_prerelease() {
        let current = Version::parse("0.1.0").unwrap();
        let beta = release("0.2.0-beta.1");
        assert_eq!(
            decide_for_channel(&current, &beta, None, UpdateChannel::Stable),
            UpdateDecision::UpToDate
        );
        assert!(decide_for_channel(&current, &beta, None, UpdateChannel::Beta).should_notify());
        assert_eq!(UpdateChannel::Stable.as_str(), "stable");
    }

    #[test]
    fn version_token_accepts_v_prefix_and_trims() {
        assert_eq!(
            parse_version_token("  v1.2.3  ").unwrap(),
            Version::parse("1.2.3").unwrap()
        );
        assert_eq!(parse_version_token("V2.0.0"), Ok(Version::new(2, 0, 0)));
        assert!(parse_version_token("").is_err());
        assert!(parse_version_token("v").is_err());
        assert!(parse_version_token("không-phải-số").is_err());
        assert!(parse_version_token("1.2.3\u{0007}").is_err());
    }

    #[test]
    fn unparseable_versions_are_reported_not_panicked() {
        assert_eq!(
            decide_update_from_versions("abc", "1.0.0", None, true),
            UpdateDecision::UnparseableVersion
        );
        assert_eq!(
            decide_update_from_versions("0.1.0", "xyz", None, true),
            UpdateDecision::UnparseableVersion
        );
        assert_eq!(
            decide_update_from_versions("0.1.0", "v0.2.0", Some("1.0"), true),
            UpdateDecision::UnparseableVersion
        );
        assert!(
            decide_update_from_versions("0.1.0", "v0.2.0", None, true).should_notify(),
            "phải parse được tag có tiền tố v"
        );
    }

    #[test]
    fn github_release_json_parses_tag_body_and_url() {
        let payload = r#"{
            "tag_name": "v0.3.0",
            "body": "- Thêm cảnh giới Trúc Cơ\n- Sửa lỗi tìm kiếm",
            "html_url": "https://github.com/ntstudio/your_truyen/releases/tag/v0.3.0",
            "published_at": "2026-12-01T00:00:00Z",
            "draft": false
        }"#;
        let info = parse_github_release_json(payload).expect("payload hợp lệ");
        assert_eq!(info.version, Version::new(0, 3, 0));
        assert!(info.notes_vi.contains("Trúc Cơ"));
        assert!(info.download_url_is_secure());
        assert_eq!(info.published_label().as_deref(), Some("2026-12-01"));
    }

    #[test]
    fn github_release_json_rejects_bad_payloads() {
        assert!(matches!(
            parse_github_release_json("not json"),
            Err(UpdateError::MalformedJson(_))
        ));
        assert!(matches!(
            parse_github_release_json(r#"{"html_url":"https://x/y"}"#),
            Err(UpdateError::MissingField("tag_name"))
        ));
        assert!(matches!(
            parse_github_release_json(
                r#"{"tag_name":"v1.0.0","html_url":"http://insecure.example/x"}"#
            ),
            Err(UpdateError::InsecureDownloadUrl(_))
        ));
        assert!(matches!(
            parse_github_release_json(
                r#"{"tag_name":"v1.0.0","html_url":"https://x/y","draft":true}"#
            ),
            Err(UpdateError::MissingField(_))
        ));
    }

    #[test]
    fn manifest_json_accepts_long_and_short_keys() {
        let canonical = r#"{
            "latest_version": "0.2.0",
            "published_at_utc": "2026-12-01T00:00:00Z",
            "release_notes": "- Bổ sung cảnh giới Trúc Cơ",
            "release_url": "https://github.com/ntstudio/your_truyen/releases/tag/v0.2.0",
            "min_compatible_save_schema": 1
        }"#;
        let info = parse_update_manifest_json(canonical).expect("manifest chuẩn");
        assert_eq!(info.version, Version::new(0, 2, 0));
        assert!(info.notes_vi.contains("Trúc Cơ"));

        let short = r#"{"version":"v0.4.0","notes":"Sửa lỗi","url":"https://example.com/dl"}"#;
        let info = parse_update_manifest_json(short).expect("manifest khóa ngắn");
        assert_eq!(info.version, Version::new(0, 4, 0));
        assert_eq!(info.notes_vi, "Sửa lỗi");
        assert_eq!(info.download_url, "https://example.com/dl");

        assert!(matches!(
            parse_update_manifest_json(r#"{"latest_version":"0.2.0"}"#),
            Err(UpdateError::MissingField("release_url"))
        ));
        assert!(matches!(
            parse_update_manifest_json(r#"{"release_url":"https://x/y"}"#),
            Err(UpdateError::MissingField("latest_version"))
        ));
    }

    #[test]
    fn every_update_error_is_benign_except_bad_endpoint() {
        assert!(UpdateError::Network("mất mạng".into()).is_benign());
        assert!(UpdateError::Timeout(10).is_benign());
        assert!(UpdateError::Cancelled.is_benign());
        assert!(UpdateError::HttpStatus(503).is_benign());
        assert!(
            UpdateError::BodyTooLarge {
                limit: 1,
                actual: 2
            }
            .is_benign()
        );
        assert!(!UpdateError::InvalidEndpoint("ftp://x".into()).is_benign());
        assert!(UpdateError::Timeout(10).short_message_vi().contains("10"));
    }

    #[test]
    fn platform_label_is_human_readable() {
        assert_eq!(platform_label_for("windows", "x86_64"), "Windows x86_64");
        assert_eq!(platform_label_for("macos", "aarch64"), "macOS aarch64");
        assert_eq!(platform_label_for("linux", "x86_64"), "Linux x86_64");
    }

    #[test]
    fn https_helper_rejects_other_schemes_and_bare_paths() {
        assert!(is_https_url("https://example.com/a?b=c"));
        assert!(!is_https_url("http://example.com"));
        assert!(!is_https_url("javascript:alert(1)"));
        assert!(!is_https_url("file:///C:/Windows"));
        assert!(!is_https_url("https://"));
        assert!(!is_https_url("example.com/a"));
        assert!(!is_https_url(""));
    }

    #[test]
    fn link_targets_are_all_https_with_vietnamese_labels() {
        for (label, url) in AppMeta::current().link_targets() {
            assert!(is_https_url(url), "liên kết phải là https: {url}");
            assert!(!label.trim().is_empty());
        }
    }
}
