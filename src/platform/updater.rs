//! Kiểm tra cập nhật (T69) — tầng I/O duy nhất của tính năng, **không** egui.
//!
//! Ba bất biến được cưỡng chế ngay trong module này:
//!
//! 1. **Chỉ đọc và chỉ thông báo.** Mọi hàm ở đây GET một tài liệu JSON nhỏ; không
//!    tải tệp chạy, không ghi đè tệp, không đụng save hay preferences.
//! 2. **Lỗi mạng là chuyện nhỏ.** DNS hỏng, timeout, 5xx, JSON méo, body quá lớn —
//!    tất cả trả `Err(UpdateError)` với [`UpdateError::is_benign`] bằng `true`, nên
//!    bên gọi chỉ cần bỏ qua rồi chơi tiếp.
//! 3. **Không treo UI.** Mỗi request bị chặn bởi timeout ngắn, trần byte và
//!    [`CancellationToken`]; [`UpdateCheckJob`] chạy trên OS thread riêng với runtime
//!    Tokio `current_thread` nên thread vẽ của egui không bao giờ chờ mạng.
//!
//! Quyết định "có bản mới hay không" **không** nằm ở đây — nó là hàm thuần
//! [`crate::domain::app_meta::decide_update`]. Module này chỉ lo lấy dữ liệu.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use semver::Version;
use tokio_util::sync::CancellationToken;

use crate::domain::app_meta::{
    AppMeta, ReleaseInfo, UPDATE_TIMEOUT_SECS, UpdateDecision, UpdateError, decide_manual_update,
    decide_update, parse_github_release_json, parse_update_manifest_json, parse_version_token,
};

/// Trần byte cho mọi phản hồi kiểm tra cập nhật.
///
/// Manifest và payload GitHub Releases chỉ vài KiB; 512 KiB là mức rộng rãi nhưng
/// vẫn chặn được server trả tệp khổng lồ để làm treo bộ nhớ.
pub const MAX_UPDATE_BODY_BYTES: usize = 512 * 1024;

/// Tên OS thread chạy kiểm tra cập nhật.
pub const UPDATE_THREAD_NAME: &str = "your-truyen-update-check";

/// Số lần chuyển hướng tối đa còn được đi theo.
pub const MAX_REDIRECT_HOPS: usize = 3;

/// Nguồn công bố phiên bản.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateSource {
    /// Manifest JSON tự phát hành (`update_manifest_url`).
    #[default]
    Manifest,
    /// GitHub Releases API (`/repos/{owner}/{repo}/releases/latest`).
    GithubReleases,
}

impl UpdateSource {
    pub const ALL: [Self; 2] = [Self::Manifest, Self::GithubReleases];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manifest => "manifest",
            Self::GithubReleases => "github_releases",
        }
    }

    pub const fn label_vi(self) -> &'static str {
        match self {
            Self::Manifest => "Manifest phát hành",
            Self::GithubReleases => "GitHub Releases",
        }
    }
}

/// Phản hồi tối thiểu mà tầng kiểm tra cập nhật cần từ một cổng mạng.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateHttpResponse {
    pub status: u16,
    pub body: String,
}

impl UpdateHttpResponse {
    pub fn ok(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            body: body.into(),
        }
    }
}

/// Future của một lần GET, bọc sẵn để không cần thêm `async_trait`.
pub type UpdateTransportFuture<'a> =
    Pin<Box<dyn Future<Output = Result<UpdateHttpResponse, UpdateError>> + Send + 'a>>;

/// Cổng mạng của tính năng kiểm tra cập nhật.
///
/// Tồn tại để test không bao giờ chạm mạng thật và để sau này đổi transport (proxy
/// nội bộ, offline cache) mà không sửa logic quyết định.
pub trait UpdateTransport: Send + Sync {
    fn fetch(&self, url: &str, cancel: &CancellationToken) -> UpdateTransportFuture<'_>;
}

/// Hai địa chỉ công bố phiên bản; tách khỏi [`AppMeta`] để test trỏ vào loopback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateEndpoints {
    pub manifest_url: String,
    pub github_api_url: String,
}

impl UpdateEndpoints {
    /// Lấy địa chỉ chính thức từ metadata ứng dụng.
    pub fn from_meta(meta: &AppMeta) -> Self {
        Self {
            manifest_url: meta.update_manifest_url.to_string(),
            github_api_url: meta.github_releases_api_url.to_string(),
        }
    }

    pub fn for_source(&self, source: UpdateSource) -> &str {
        match source {
            UpdateSource::Manifest => &self.manifest_url,
            UpdateSource::GithubReleases => &self.github_api_url,
        }
    }
}

impl Default for UpdateEndpoints {
    fn default() -> Self {
        Self::from_meta(&AppMeta::CURRENT)
    }
}

/// Yêu cầu một lần kiểm tra cập nhật.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheckRequest {
    /// Phiên bản đang chạy, dạng chuỗi để nhận cả `v0.1.0`.
    pub current_version: String,
    /// Phiên bản người chơi đã bấm "Bỏ qua phiên bản này".
    pub skipped_version: Option<String>,
    /// Giá trị `check_updates_on_startup` trong preferences.
    pub check_on_startup: bool,
    /// `true` khi người chơi chủ động bấm "Kiểm tra cập nhật…".
    pub manual: bool,
    pub source: UpdateSource,
}

impl UpdateCheckRequest {
    /// Lần tự kiểm tra lúc khởi động.
    pub fn startup(current_version: impl Into<String>, skipped_version: Option<String>) -> Self {
        Self {
            current_version: current_version.into(),
            skipped_version,
            check_on_startup: true,
            manual: false,
            source: UpdateSource::Manifest,
        }
    }

    /// Lần tự kiểm tra nhưng người chơi đã tắt trong Cài đặt.
    pub fn startup_disabled(
        current_version: impl Into<String>,
        skipped_version: Option<String>,
    ) -> Self {
        Self {
            check_on_startup: false,
            ..Self::startup(current_version, skipped_version)
        }
    }

    /// Lần kiểm tra thủ công từ menu Trợ giúp: luôn thấy bản mới, kể cả bản đã bỏ qua.
    pub fn manual(current_version: impl Into<String>) -> Self {
        Self {
            current_version: current_version.into(),
            skipped_version: None,
            check_on_startup: true,
            manual: true,
            source: UpdateSource::Manifest,
        }
    }

    pub fn with_source(self, source: UpdateSource) -> Self {
        Self { source, ..self }
    }

    pub fn with_check_on_startup(self, enabled: bool) -> Self {
        Self {
            check_on_startup: enabled,
            ..self
        }
    }

    /// Đọc phiên bản đang chạy; chuỗi hỏng trả `None` thay vì panic.
    pub fn parsed_current_version(&self) -> Option<Version> {
        parse_version_token(&self.current_version).ok()
    }
}

/// Kết quả một lần kiểm tra: quyết định + lỗi (nếu có), không bao giờ panic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheckOutcome {
    pub source: UpdateSource,
    pub decision: UpdateDecision,
    pub error: Option<UpdateError>,
}

impl UpdateCheckOutcome {
    /// Lỗi mạng/JSON: vẫn trả về một outcome bình thường để UI im lặng bỏ qua.
    pub fn from_error(source: UpdateSource, error: UpdateError) -> Self {
        Self {
            source,
            decision: UpdateDecision::UpToDate,
            error: Some(error),
        }
    }

    pub fn from_decision(source: UpdateSource, decision: UpdateDecision) -> Self {
        Self {
            source,
            decision,
            error: None,
        }
    }

    /// Chỉ bản mới hơn chưa bị bỏ qua mới được bật chấm thông báo.
    pub fn should_notify(&self) -> bool {
        self.error.is_none() && self.decision.should_notify()
    }

    pub fn release(&self) -> Option<&ReleaseInfo> {
        self.decision.available_release()
    }

    /// Câu trạng thái tiếng Việt; lỗi được mô tả ngắn gọn thay vì báo "đã mới nhất".
    pub fn status_message_vi(&self, current: &Version) -> String {
        match &self.error {
            Some(error) => error.short_message_vi(),
            None => self.decision.status_message_vi(current),
        }
    }
}

/// Bộ kiểm tra cập nhật: ghép transport + timeout + trần byte + địa chỉ công bố.
#[derive(Clone)]
pub struct UpdateChecker {
    transport: Arc<dyn UpdateTransport>,
    endpoints: UpdateEndpoints,
    timeout: Duration,
    max_body_bytes: usize,
}

impl std::fmt::Debug for UpdateChecker {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("UpdateChecker")
            .field("endpoints", &self.endpoints)
            .field("timeout", &self.timeout)
            .field("max_body_bytes", &self.max_body_bytes)
            .finish_non_exhaustive()
    }
}

impl UpdateChecker {
    pub fn new(transport: Arc<dyn UpdateTransport>) -> Self {
        Self {
            transport,
            endpoints: UpdateEndpoints::default(),
            timeout: Duration::from_secs(UPDATE_TIMEOUT_SECS),
            max_body_bytes: MAX_UPDATE_BODY_BYTES,
        }
    }

    pub fn with_endpoints(mut self, endpoints: UpdateEndpoints) -> Self {
        self.endpoints = endpoints;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_max_body_bytes(mut self, max_body_bytes: usize) -> Self {
        self.max_body_bytes = max_body_bytes.max(1);
        self
    }

    pub fn endpoints(&self) -> &UpdateEndpoints {
        &self.endpoints
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn max_body_bytes(&self) -> usize {
        self.max_body_bytes
    }

    /// Địa chỉ đang dùng cho `source`.
    pub fn endpoint(&self, source: UpdateSource) -> &str {
        self.endpoints.for_source(source)
    }

    /// GET + parse một nguồn công bố. Không quyết định gì, không thông báo gì.
    pub async fn fetch_release(
        &self,
        source: UpdateSource,
        cancel: &CancellationToken,
    ) -> Result<ReleaseInfo, UpdateError> {
        let url = self.endpoint(source).to_string();
        validate_update_endpoint(&url)?;
        let response = self.transport.fetch(&url, cancel).await?;
        if !(200..300).contains(&response.status) {
            return Err(UpdateError::HttpStatus(response.status));
        }
        if response.body.len() > self.max_body_bytes {
            return Err(UpdateError::BodyTooLarge {
                limit: self.max_body_bytes,
                actual: response.body.len(),
            });
        }
        match source {
            UpdateSource::Manifest => parse_update_manifest_json(&response.body),
            UpdateSource::GithubReleases => parse_github_release_json(&response.body),
        }
    }

    /// Kiểm tra một lần. Mọi lỗi được nuốt thành [`UpdateCheckOutcome`] bình thường.
    pub async fn check(
        &self,
        request: &UpdateCheckRequest,
        cancel: &CancellationToken,
    ) -> UpdateCheckOutcome {
        // Tắt tự kiểm tra thì không tiêu một request mạng nào cả.
        if !request.check_on_startup && !request.manual {
            return UpdateCheckOutcome::from_decision(
                request.source,
                UpdateDecision::CheckDisabled,
            );
        }
        if cancel.is_cancelled() {
            return UpdateCheckOutcome::from_error(request.source, UpdateError::Cancelled);
        }

        if request.parsed_current_version().is_none() {
            return UpdateCheckOutcome::from_decision(
                request.source,
                UpdateDecision::UnparseableVersion,
            );
        }

        let release = match self.fetch_release(request.source, cancel).await {
            Ok(release) => release,
            Err(error) => {
                tracing::debug!(
                    source = request.source.as_str(),
                    benign = error.is_benign(),
                    error = %error,
                    "Kiểm tra cập nhật thất bại, bỏ qua lần này"
                );
                return UpdateCheckOutcome::from_error(request.source, error);
            }
        };

        let current = match request.parsed_current_version() {
            Some(version) => version,
            None => {
                return UpdateCheckOutcome::from_decision(
                    request.source,
                    UpdateDecision::UnparseableVersion,
                );
            }
        };
        // Phiên bản "bỏ qua" hỏng không được phép chặn một thông báo hợp lệ.
        let skipped = request
            .skipped_version
            .as_deref()
            .and_then(|raw| parse_version_token(raw).ok());
        let decision = if request.manual {
            decide_manual_update(&current, &release)
        } else {
            decide_update(&current, &release, skipped.as_ref(), true)
        };
        UpdateCheckOutcome::from_decision(request.source, decision)
    }
}

/// Bộ kiểm tra chính thức dùng transport `reqwest` và địa chỉ của bản đang chạy.
pub fn build_default_checker() -> Result<UpdateChecker, UpdateError> {
    let transport = ReqwestTransport::new(
        Duration::from_secs(UPDATE_TIMEOUT_SECS),
        MAX_UPDATE_BODY_BYTES,
    )?;
    Ok(UpdateChecker::new(Arc::new(transport)))
}

/// Transport thật trên `reqwest`, không theo chuyển hướng khác miền.
#[derive(Debug, Clone)]
pub struct ReqwestTransport {
    client: reqwest::Client,
    timeout: Duration,
    max_body_bytes: usize,
}

impl ReqwestTransport {
    pub fn new(timeout: Duration, max_body_bytes: usize) -> Result<Self, UpdateError> {
        let client = reqwest::Client::builder()
            .user_agent(user_agent())
            .timeout(timeout)
            .connect_timeout(timeout)
            .redirect(same_host_redirect_policy())
            .build()
            .map_err(|err| UpdateError::Network(brief_error_text(&err.to_string())))?;
        Ok(Self {
            client,
            timeout,
            max_body_bytes: max_body_bytes.max(1),
        })
    }
}

impl UpdateTransport for ReqwestTransport {
    fn fetch(&self, url: &str, cancel: &CancellationToken) -> UpdateTransportFuture<'_> {
        let url = url.to_string();
        let cancel = cancel.clone();
        let timeout = self.timeout;
        let max_body_bytes = self.max_body_bytes;
        Box::pin(async move {
            http_get_json(&self.client, &url, timeout, max_body_bytes, &cancel).await
        })
    }
}

/// User-Agent để server phát hành biết ai đang hỏi (không chứa thông tin máy).
fn user_agent() -> String {
    let meta = AppMeta::CURRENT;
    format!("{}/{}", meta.app_id, meta.version)
}

/// Chỉ theo chuyển hướng cùng miền — chặn việc bị đẩy sang host lạ (`.plan/24` §2.4).
fn same_host_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_REDIRECT_HOPS {
            return attempt.error("quá nhiều chuyển hướng");
        }
        let origin = attempt
            .previous()
            .first()
            .and_then(|previous| previous.host_str())
            .map(str::to_ascii_lowercase);
        let next = attempt.url().host_str().map(str::to_ascii_lowercase);
        match (origin, next) {
            (Some(origin), Some(next)) if origin == next => attempt.follow(),
            _ => attempt.error("chuyển hướng khác miền bị chặn"),
        }
    })
}

/// GET một tài liệu JSON có trần byte, timeout và huỷ được.
async fn http_get_json(
    client: &reqwest::Client,
    url: &str,
    timeout: Duration,
    max_body_bytes: usize,
    cancel: &CancellationToken,
) -> Result<UpdateHttpResponse, UpdateError> {
    let request = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json");

    let mut response = tokio::select! {
        _ = cancel.cancelled() => return Err(UpdateError::Cancelled),
        res = tokio::time::timeout(timeout, request.send()) => match res {
            Ok(Ok(response)) => response,
            Ok(Err(err)) => {
                return Err(UpdateError::Network(brief_error_text(&err.to_string())));
            }
            Err(_) => return Err(UpdateError::Timeout(timeout.as_secs())),
        },
    };

    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        // Không đọc body lỗi: trang 404/500 của server lạ có thể rất lớn.
        return Err(UpdateError::HttpStatus(status));
    }

    let mut buffer: Vec<u8> = Vec::new();
    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => return Err(UpdateError::Cancelled),
            res = tokio::time::timeout(timeout, response.chunk()) => match res {
                Ok(Ok(chunk)) => chunk,
                Ok(Err(err)) => {
                    return Err(UpdateError::Network(brief_error_text(&err.to_string())));
                }
                Err(_) => return Err(UpdateError::Timeout(timeout.as_secs())),
            },
        };
        let Some(chunk) = next else { break };
        let total = buffer.len().saturating_add(chunk.len());
        if total > max_body_bytes {
            return Err(UpdateError::BodyTooLarge {
                limit: max_body_bytes,
                actual: total,
            });
        }
        buffer.extend_from_slice(&chunk);
    }

    let body = String::from_utf8(buffer)
        .map_err(|err| UpdateError::MalformedJson(brief_error_text(&err.to_string())))?;
    Ok(UpdateHttpResponse { status, body })
}

/// Rút ngắn thông điệp lỗi để log không phình to và không chứa payload.
fn brief_error_text(raw: &str) -> String {
    let mut text: String = raw.trim().chars().take(200).collect();
    if raw.trim().chars().nth(200).is_some() {
        text.push('…');
    }
    text
}

/// Cho phép `https://` mọi host, và `http://` **chỉ** trên loopback (mock khi test).
///
/// `http://` ra Internet bị chặn vì manifest là kênh công bố phiên bản: bị sửa trên
/// đường truyền thì kẻ tấn công có thể đẩy người chơi sang trang tải giả.
pub fn validate_update_endpoint(url: &str) -> Result<(), UpdateError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(UpdateError::InvalidEndpoint("địa chỉ rỗng".to_string()));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(UpdateError::InvalidEndpoint(brief_error_text(trimmed)));
    }
    let Some((scheme, _)) = trimmed.split_once("://") else {
        return Err(UpdateError::InvalidEndpoint(brief_error_text(trimmed)));
    };
    let host = endpoint_host(trimmed).unwrap_or_default();
    if host.is_empty() || host.starts_with('.') {
        return Err(UpdateError::InvalidEndpoint(brief_error_text(trimmed)));
    }
    if scheme.eq_ignore_ascii_case("https") {
        return Ok(());
    }
    if scheme.eq_ignore_ascii_case("http") && is_loopback_host(host) {
        return Ok(());
    }
    Err(UpdateError::InvalidEndpoint(brief_error_text(trimmed)))
}

/// Tách host khỏi URL mà không cần thêm crate parser.
fn endpoint_host(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    if let Some(without_open) = authority.strip_prefix('[') {
        return without_open.split(']').next();
    }
    Some(authority.split(':').next().unwrap_or(authority))
}

/// Loopback là thứ duy nhất được phép đi qua `http://`.
pub fn is_loopback_host(host: &str) -> bool {
    let normalized = host.trim().to_ascii_lowercase();
    matches!(normalized.as_str(), "127.0.0.1" | "localhost" | "::1")
        || normalized.ends_with(".localhost")
}

/// Một lần kiểm tra chạy nền: không chiếm thread UI, huỷ được, không panic.
#[derive(Debug)]
pub struct UpdateCheckJob {
    receiver: std::sync::mpsc::Receiver<UpdateCheckOutcome>,
    cancel: CancellationToken,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl UpdateCheckJob {
    /// Chạy `checker.check(&request, ...)` trên OS thread riêng.
    pub fn spawn(checker: Arc<UpdateChecker>, request: UpdateCheckRequest) -> Self {
        let (sender, receiver) = std::sync::mpsc::channel();
        let cancel = CancellationToken::new();
        let thread_cancel = cancel.clone();
        let source = request.source;
        let thread_sender = sender.clone();
        let spawned = std::thread::Builder::new()
            .name(UPDATE_THREAD_NAME.to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(err) => {
                        let _ = thread_sender.send(UpdateCheckOutcome::from_error(
                            source,
                            UpdateError::Network(brief_error_text(&err.to_string())),
                        ));
                        return;
                    }
                };
                let outcome = runtime.block_on(checker.check(&request, &thread_cancel));
                let _ = thread_sender.send(outcome);
            });

        let thread = match spawned {
            Ok(handle) => Some(handle),
            Err(err) => {
                let _ = sender.send(UpdateCheckOutcome::from_error(
                    source,
                    UpdateError::Network(brief_error_text(&err.to_string())),
                ));
                None
            }
        };

        Self {
            receiver,
            cancel,
            thread,
        }
    }

    /// `Some` khi kết quả đã sẵn sàng; không bao giờ chặn.
    pub fn try_recv(&self) -> Option<UpdateCheckOutcome> {
        self.receiver.try_recv().ok()
    }

    /// Chờ tối đa `timeout`; `None` nghĩa là còn đang chạy.
    pub fn wait(&self, timeout: Duration) -> Option<UpdateCheckOutcome> {
        self.receiver.recv_timeout(timeout).ok()
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub fn is_finished(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
    }
}

impl Drop for UpdateCheckJob {
    fn drop(&mut self) {
        // Huỷ trước rồi mới join: `select!` trong `http_get_json` trả về ngay.
        self.cancel.cancel();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    #[derive(Debug, Default)]
    struct FakeTransport {
        scripted: Mutex<VecDeque<Result<UpdateHttpResponse, UpdateError>>>,
        calls: Mutex<Vec<String>>,
    }

    impl FakeTransport {
        fn scripted(items: Vec<Result<UpdateHttpResponse, UpdateError>>) -> Arc<Self> {
            Arc::new(Self {
                scripted: Mutex::new(VecDeque::from(items)),
                calls: Mutex::new(Vec::new()),
            })
        }

        fn call_count(&self) -> usize {
            self.calls.lock().expect("lock calls").len()
        }
    }

    impl UpdateTransport for FakeTransport {
        fn fetch(&self, url: &str, _cancel: &CancellationToken) -> UpdateTransportFuture<'_> {
            self.calls.lock().expect("lock calls").push(url.to_string());
            let next = self
                .scripted
                .lock()
                .expect("lock scripted")
                .pop_front()
                .unwrap_or(Err(UpdateError::Network("không có phản hồi".to_string())));
            Box::pin(async move { next })
        }
    }

    fn manifest_body(version: &str) -> String {
        format!(
            r#"{{"latest_version":"{version}","release_notes":"Sửa lỗi nhỏ","release_url":"https://example.com/releases/{version}"}}"#
        )
    }

    fn checker_with(transport: Arc<FakeTransport>, max_body_bytes: usize) -> UpdateChecker {
        UpdateChecker::new(transport)
            .with_endpoints(UpdateEndpoints {
                manifest_url: "https://example.com/update.json".to_string(),
                github_api_url: "https://api.github.com/repos/ntstudio/your_truyen/releases/latest"
                    .to_string(),
            })
            .with_max_body_bytes(max_body_bytes)
    }

    #[tokio::test]
    async fn disabled_startup_check_never_touches_network() {
        let transport = FakeTransport::scripted(Vec::new());
        let checker = checker_with(Arc::clone(&transport), MAX_UPDATE_BODY_BYTES);
        let request = UpdateCheckRequest::startup_disabled("0.1.0", None);
        let outcome = checker.check(&request, &CancellationToken::new()).await;
        assert_eq!(outcome.decision, UpdateDecision::CheckDisabled);
        assert!(outcome.error.is_none());
        assert!(!outcome.should_notify());
        assert_eq!(transport.call_count(), 0);
    }

    #[tokio::test]
    async fn newer_manifest_notifies_while_equal_version_stays_silent() {
        let transport = FakeTransport::scripted(vec![
            Ok(UpdateHttpResponse::ok(manifest_body("0.2.0"))),
            Ok(UpdateHttpResponse::ok(manifest_body("0.1.0"))),
        ]);
        let checker = checker_with(Arc::clone(&transport), MAX_UPDATE_BODY_BYTES);
        let cancel = CancellationToken::new();

        let newer = checker
            .check(&UpdateCheckRequest::startup("0.1.0", None), &cancel)
            .await;
        assert!(newer.should_notify());
        assert_eq!(
            newer.release().map(|release| release.version.to_string()),
            Some("0.2.0".to_string())
        );

        let equal = checker
            .check(&UpdateCheckRequest::startup("0.1.0", None), &cancel)
            .await;
        assert!(!equal.should_notify());
        assert_eq!(equal.decision, UpdateDecision::UpToDate);
    }

    #[tokio::test]
    async fn oversized_body_is_rejected_without_panicking() {
        let transport = FakeTransport::scripted(vec![Ok(UpdateHttpResponse::ok("x".repeat(2048)))]);
        let checker = checker_with(Arc::clone(&transport), 64);
        let outcome = checker
            .check(
                &UpdateCheckRequest::startup("0.1.0", None),
                &CancellationToken::new(),
            )
            .await;
        assert!(outcome.error.is_some());
        assert!(outcome.error.as_ref().expect("phải có lỗi").is_benign());
        assert!(!outcome.should_notify());
    }

    #[tokio::test]
    async fn network_error_and_bad_status_are_benign() {
        let transport = FakeTransport::scripted(vec![
            Err(UpdateError::Network("DNS hỏng".to_string())),
            Ok(UpdateHttpResponse {
                status: 503,
                body: String::new(),
            }),
        ]);
        let checker = checker_with(Arc::clone(&transport), MAX_UPDATE_BODY_BYTES);
        let cancel = CancellationToken::new();

        for _ in 0..2 {
            let outcome = checker
                .check(&UpdateCheckRequest::startup("0.1.0", None), &cancel)
                .await;
            assert!(!outcome.should_notify());
            let error = outcome.error.expect("phải có lỗi");
            assert!(error.is_benign());
        }
    }

    #[test]
    fn endpoint_validation_allows_https_and_loopback_http_only() {
        assert!(validate_update_endpoint("https://example.com/update.json").is_ok());
        assert!(validate_update_endpoint("https://api.github.com/x").is_ok());
        assert!(validate_update_endpoint("http://127.0.0.1:8080/update.json").is_ok());
        assert!(validate_update_endpoint("http://localhost:8080/update.json").is_ok());
        assert!(validate_update_endpoint("http://example.com/update.json").is_err());
        assert!(validate_update_endpoint("ftp://example.com/update.json").is_err());
        assert!(validate_update_endpoint("file:///C:/update.json").is_err());
        assert!(validate_update_endpoint("").is_err());
        assert!(validate_update_endpoint("https://example.com/\u{0}").is_err());
        assert!(is_loopback_host("LOCALHOST"));
    }

    #[test]
    fn background_job_reports_result_and_cancels_cleanly() {
        let transport =
            FakeTransport::scripted(vec![Ok(UpdateHttpResponse::ok(manifest_body("9.9.9")))]);
        let checker = Arc::new(checker_with(transport, MAX_UPDATE_BODY_BYTES));
        let job = UpdateCheckJob::spawn(
            checker,
            UpdateCheckRequest::startup("0.1.0", None).with_source(UpdateSource::Manifest),
        );
        let outcome = job
            .wait(Duration::from_secs(5))
            .expect("phải có kết quả trong 5 giây");
        assert!(outcome.should_notify());
        job.cancel();
        assert!(job.is_cancelled());
    }
}
