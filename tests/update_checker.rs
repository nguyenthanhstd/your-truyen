//! Nghiệm thu T69 — kiểm tra cập nhật **chỉ thông báo** (notify-only).
//!
//! Bộ test này không bao giờ chạm mạng: mọi đường đi qua `UpdateTransport` đều dùng
//! transport giả. Nó khoá đúng các bất biến của T69:
//!
//! * Chỉ phiên bản **mới hơn** mới bật thông báo; bằng hoặc cũ hơn thì im lặng.
//! * Phiên bản đã "Bỏ qua" bị chặn; `check_updates_on_startup == false` chặn cả
//!   request mạng.
//! * JSON hỏng và lỗi mạng đều là lỗi **lành** — bên gọi bỏ qua và chơi tiếp.
//! * Không nhánh nào tải hay ghi đè tệp: quyết định chỉ mang theo metadata.
//! * `open_external_url` từ chối mọi scheme không phải http/https.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use semver::Version;
use tokio_util::sync::CancellationToken;

use your_truyen::domain::app_meta::{
    ReleaseInfo, UpdateDecision, UpdateError, decide_update, parse_version_token,
};
use your_truyen::platform::external_links::{
    ExternalLinkError, open_external_url, validate_external_url,
};
use your_truyen::platform::updater::{
    UpdateCheckOutcome, UpdateCheckRequest, UpdateChecker, UpdateEndpoints, UpdateHttpResponse,
    UpdateSource, UpdateTransport, UpdateTransportFuture,
};

/// Transport giả: trả về một phản hồi cố định và ghi lại mọi URL đã gọi.
struct FakeTransport {
    response: Result<UpdateHttpResponse, UpdateError>,
    calls: Mutex<Vec<String>>,
}

impl FakeTransport {
    fn responding(body: &str) -> Arc<Self> {
        Arc::new(Self {
            response: Ok(UpdateHttpResponse::ok(body)),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn failing(error: UpdateError) -> Arc<Self> {
        Arc::new(Self {
            response: Err(error),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn call_count(&self) -> usize {
        self.calls.lock().expect("mutex không độc").len()
    }
}

impl UpdateTransport for FakeTransport {
    fn fetch(&self, url: &str, _cancel: &CancellationToken) -> UpdateTransportFuture<'_> {
        self.calls
            .lock()
            .expect("mutex không độc")
            .push(url.to_string());
        let response = self.response.clone();
        Box::pin(async move { response })
    }
}

fn checker_with(transport: Arc<FakeTransport>) -> UpdateChecker {
    UpdateChecker::new(transport).with_endpoints(UpdateEndpoints {
        manifest_url: "https://updates.example.test/manifest.json".to_string(),
        github_api_url: "https://api.github.test/repos/ntstudio/your_truyen/releases/latest"
            .to_string(),
    })
}

fn manifest_body(version: &str) -> String {
    format!(
        r#"{{"latest_version":"{version}","release_notes":"Sửa lỗi hiển thị phụ đề.","release_url":"https://github.com/ntstudio/your_truyen/releases"}}"#
    )
}

fn github_body(tag: &str) -> String {
    format!(
        r#"{{"tag_name":"{tag}","body":"Bản thử nghiệm.","html_url":"https://github.com/ntstudio/your_truyen/releases/tag/{tag}","published_at":"2026-03-01T10:00:00Z","draft":false}}"#
    )
}

async fn run_check(checker: &UpdateChecker, request: &UpdateCheckRequest) -> UpdateCheckOutcome {
    let cancel = CancellationToken::new();
    checker.check(request, &cancel).await
}

#[tokio::test]
async fn newer_version_only_notifies_without_downloading() {
    let transport = FakeTransport::responding(&manifest_body("0.2.0"));
    let checker = checker_with(Arc::clone(&transport));

    let outcome = run_check(&checker, &UpdateCheckRequest::startup("0.1.0", None)).await;

    assert!(outcome.should_notify(), "phải thông báo bản mới hơn");
    assert!(outcome.error.is_none());
    assert_eq!(transport.call_count(), 1, "chỉ đúng một request mạng");

    let release = outcome.release().expect("phải kèm metadata bản mới");
    assert_eq!(release.version, Version::parse("0.2.0").unwrap());
    assert_eq!(release.notes_vi, "Sửa lỗi hiển thị phụ đề.");
    // Notify-only: chỉ có URL để người chơi tự mở, không có tệp nào được tải.
    assert!(release.download_url_is_secure());
    assert!(
        matches!(outcome.decision, UpdateDecision::NewerAvailable(_)),
        "quyết định phải là NewerAvailable, nhận {:?}",
        outcome.decision
    );
}

#[tokio::test]
async fn equal_version_produces_no_notification() {
    let transport = FakeTransport::responding(&manifest_body("0.1.0"));
    let checker = checker_with(Arc::clone(&transport));

    let outcome = run_check(&checker, &UpdateCheckRequest::startup("0.1.0", None)).await;

    assert!(!outcome.should_notify(), "bằng phiên bản thì im lặng");
    assert_eq!(outcome.decision, UpdateDecision::UpToDate);
    assert!(outcome.release().is_none());
}

#[tokio::test]
async fn older_version_produces_no_notification() {
    let transport = FakeTransport::responding(&manifest_body("0.0.9"));
    let checker = checker_with(Arc::clone(&transport));

    let outcome = run_check(&checker, &UpdateCheckRequest::startup("0.1.0", None)).await;

    assert!(!outcome.should_notify(), "bản cũ hơn thì im lặng");
    assert_eq!(outcome.decision, UpdateDecision::OlderOrEqual);
}

#[tokio::test]
async fn skipped_version_is_suppressed_on_startup() {
    let transport = FakeTransport::responding(&manifest_body("0.2.0"));
    let checker = checker_with(Arc::clone(&transport));

    let outcome = run_check(
        &checker,
        &UpdateCheckRequest::startup("0.1.0", Some("0.2.0".to_string())),
    )
    .await;

    assert!(!outcome.should_notify(), "phiên bản đã bỏ qua phải im lặng");
    assert_eq!(outcome.decision, UpdateDecision::Skipped);
    assert!(outcome.release().is_none());
}

#[tokio::test]
async fn manual_check_still_reports_a_skipped_version() {
    let transport = FakeTransport::responding(&manifest_body("0.2.0"));
    let checker = checker_with(Arc::clone(&transport));

    // Kiểm tra thủ công bỏ qua danh sách "đã bỏ qua": người chơi chủ động hỏi.
    let outcome = run_check(&checker, &UpdateCheckRequest::manual("0.1.0")).await;

    assert!(
        outcome.should_notify(),
        "kiểm tra thủ công luôn thấy bản mới"
    );
    assert_eq!(transport.call_count(), 1);
}

#[tokio::test]
async fn disabled_startup_check_makes_no_network_call() {
    let transport = FakeTransport::responding(&manifest_body("0.2.0"));
    let checker = checker_with(Arc::clone(&transport));

    let outcome = run_check(
        &checker,
        &UpdateCheckRequest::startup_disabled("0.1.0", None),
    )
    .await;

    assert!(!outcome.should_notify());
    assert_eq!(outcome.decision, UpdateDecision::CheckDisabled);
    assert_eq!(
        transport.call_count(),
        0,
        "tắt tự kiểm tra thì không được gọi mạng"
    );
}

#[tokio::test]
async fn malformed_json_is_a_benign_error() {
    let transport = FakeTransport::responding("{đây không phải json");
    let checker = checker_with(Arc::clone(&transport));

    let outcome = run_check(&checker, &UpdateCheckRequest::startup("0.1.0", None)).await;

    assert!(!outcome.should_notify());
    let error = outcome
        .error
        .as_ref()
        .expect("phải giữ lại lỗi để chẩn đoán");
    assert!(
        error.is_benign(),
        "JSON hỏng không được làm hỏng phiên chơi"
    );
    assert!(matches!(error, UpdateError::MalformedJson(_)));
    assert!(!error.short_message_vi().trim().is_empty());
}

#[tokio::test]
async fn network_error_is_a_benign_error() {
    let transport = FakeTransport::failing(UpdateError::Network("mất kết nối".to_string()));
    let checker = checker_with(Arc::clone(&transport));

    let outcome = run_check(&checker, &UpdateCheckRequest::startup("0.1.0", None)).await;

    assert!(!outcome.should_notify(), "lỗi mạng thì phải im lặng");
    assert_eq!(outcome.decision, UpdateDecision::UpToDate);
    let error = outcome.error.as_ref().expect("phải giữ lại lỗi");
    assert!(error.is_benign());
    assert!(matches!(error, UpdateError::Network(_)));
}

#[tokio::test]
async fn http_status_and_body_cap_are_benign() {
    let status_transport = FakeTransport::failing(UpdateError::HttpStatus(503));
    let status_outcome = run_check(
        &checker_with(Arc::clone(&status_transport)),
        &UpdateCheckRequest::startup("0.1.0", None),
    )
    .await;
    assert!(!status_outcome.should_notify());
    assert_eq!(
        status_outcome.error.as_ref().map(|e| e.is_benign()),
        Some(true)
    );

    let big_transport = FakeTransport::responding(&manifest_body("0.2.0"));
    let checker = checker_with(Arc::clone(&big_transport)).with_max_body_bytes(8);
    let big_outcome = run_check(&checker, &UpdateCheckRequest::startup("0.1.0", None)).await;
    assert!(!big_outcome.should_notify());
    assert!(matches!(
        big_outcome.error.as_ref(),
        Some(UpdateError::BodyTooLarge { .. })
    ));
}

#[tokio::test]
async fn github_releases_source_parses_v_prefixed_tag() {
    let transport = FakeTransport::responding(&github_body("v0.3.1"));
    let checker = checker_with(Arc::clone(&transport));

    let outcome = run_check(
        &checker,
        &UpdateCheckRequest::startup("0.1.0", None).with_source(UpdateSource::GithubReleases),
    )
    .await;

    assert!(outcome.should_notify());
    assert_eq!(outcome.source, UpdateSource::GithubReleases);
    let release = outcome.release().expect("phải có bản mới");
    assert_eq!(release.version, Version::parse("0.3.1").unwrap());
    assert_eq!(release.published_label().as_deref(), Some("2026-03-01"));
}

#[test]
fn v_prefixed_version_strings_parse() {
    assert_eq!(
        parse_version_token("v0.2.0").expect("có tiền tố v"),
        Version::parse("0.2.0").unwrap()
    );
    assert_eq!(
        parse_version_token("V1.4.10").expect("tiền tố V hoa"),
        Version::parse("1.4.10").unwrap()
    );
    assert_eq!(
        parse_version_token(" 0.1.0 ").expect("khoảng trắng hai đầu"),
        Version::parse("0.1.0").unwrap()
    );
    assert!(parse_version_token("không-phải-số").is_err());
    assert!(parse_version_token("").is_err());
}

#[test]
fn decide_update_never_notifies_without_a_newer_version() {
    let newer = ReleaseInfo::new(
        Version::parse("0.2.0").unwrap(),
        "Ghi chú",
        "https://example.test/releases",
        None,
    );
    let same = ReleaseInfo::new(
        Version::parse("0.1.0").unwrap(),
        "Ghi chú",
        "https://example.test/releases",
        None,
    );
    let older = ReleaseInfo::new(
        Version::parse("0.0.9").unwrap(),
        "Ghi chú",
        "https://example.test/releases",
        None,
    );
    let current = Version::parse("0.1.0").unwrap();

    assert!(decide_update(&current, &newer, None, true).should_notify());
    assert!(!decide_update(&current, &same, None, true).should_notify());
    assert!(!decide_update(&current, &older, None, true).should_notify());
    assert!(!decide_update(&current, &newer, Some(&newer.version), true).should_notify());
    assert!(!decide_update(&current, &newer, None, false).should_notify());
}

#[test]
fn open_external_url_rejects_non_http_schemes() {
    for url in [
        "file:///C:/Windows/System32/calc.exe",
        "javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        r"C:\Windows\System32\calc.exe",
        "ftp://example.test/file.zip",
        "mailto:someone@example.test",
        "https://example.test/\r\nHost: evil",
        "",
    ] {
        assert!(
            validate_external_url(url).is_err(),
            "phải từ chối URL nguy hiểm: {url:?}"
        );
        let err = open_external_url(url).expect_err("không được mở URL bị từ chối");
        assert!(
            matches!(
                err,
                ExternalLinkError::EmptyUrl
                    | ExternalLinkError::UnsupportedScheme(_)
                    | ExternalLinkError::ControlCharacter
            ),
            "lỗi phải thuộc nhóm từ chối, nhận {err:?} cho {url:?}"
        );
    }

    // Allow-list: chỉ http/https đi qua bước kiểm tra (không thật sự mở trình duyệt
    // trong test, nên chỉ khẳng định validator chấp nhận).
    assert!(validate_external_url("https://github.com/ntstudio/your_truyen").is_ok());
    assert!(validate_external_url("http://localhost:8080/notes").is_ok());
}

#[test]
fn update_timeout_and_body_cap_defaults_are_sane() {
    let checker = UpdateChecker::new(FakeTransport::responding("{}"));
    assert_eq!(checker.timeout(), Duration::from_secs(10));
    assert!(checker.max_body_bytes() >= 64 * 1024);
    assert!(
        checker
            .endpoint(UpdateSource::Manifest)
            .starts_with("https://")
    );
    assert!(
        checker
            .endpoint(UpdateSource::GithubReleases)
            .starts_with("https://")
    );
}
