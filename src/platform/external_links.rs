//! Mở liên kết ngoài bằng trình duyệt hệ thống (T69).
//!
//! Mọi URL hiển thị trong hộp thoại Giới thiệu / Cập nhật đều đi qua
//! [`open_external_url`]. Hàm này **luôn** kiểm tra allow-list trước khi chạm tới
//! `std::process::Command`, nên một chuỗi độc hại (`javascript:`, `file:`, `data:`,
//! đường dẫn cục bộ, ký tự điều khiển) không thể biến thành lệnh shell.
//!
//! Không có mã GUI ở đây: UI chỉ gọi hàm và hiển thị lỗi trả về.

use std::process::Command;

use thiserror::Error;

/// Lỗi khi mở liên kết ngoài.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ExternalLinkError {
    #[error("Địa chỉ rỗng, không có gì để mở.")]
    EmptyUrl,

    #[error("Chỉ cho phép liên kết http:// hoặc https:// (nhận '{0}').")]
    UnsupportedScheme(String),

    #[error("Liên kết chứa ký tự điều khiển, đã từ chối vì lý do an toàn.")]
    ControlCharacter,

    #[error("Không mở được trình duyệt: {0}")]
    SpawnFailed(String),
}

/// Kết quả phân loại một chuỗi URL trước khi mở.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlKind {
    Http,
    Https,
}

impl UrlKind {
    pub const fn scheme(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

/// Rút gọn chuỗi trong thông điệp lỗi (không log toàn bộ URL lạ).
fn short(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut out: String = trimmed.chars().take(64).collect();
    if trimmed.chars().nth(64).is_some() {
        out.push('…');
    }
    out
}

/// Kiểm tra URL có thuộc allow-list `http://`/`https://` hay không.
///
/// Từ chối: chuỗi rỗng, thiếu `://`, scheme khác (`file`, `javascript`, `data`,
/// `ftp`, `vbscript`, `ms-settings`…), ký tự điều khiển (kể cả `\n`, `\t`, NUL)
/// và host rỗng.
pub fn validate_external_url(url: &str) -> Result<UrlKind, ExternalLinkError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(ExternalLinkError::EmptyUrl);
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(ExternalLinkError::ControlCharacter);
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        // Bao gồm `javascript:alert(1)`, `file:/C:/Windows`, đường dẫn trần.
        return Err(ExternalLinkError::UnsupportedScheme(short(url)));
    };
    let kind = if scheme.eq_ignore_ascii_case("https") {
        UrlKind::Https
    } else if scheme.eq_ignore_ascii_case("http") {
        UrlKind::Http
    } else {
        return Err(ExternalLinkError::UnsupportedScheme(short(url)));
    };
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .trim();
    if host.is_empty() || host.starts_with('.') {
        return Err(ExternalLinkError::UnsupportedScheme(short(url)));
    }
    Ok(kind)
}

/// `true` khi URL được phép mở.
pub fn is_openable_url(url: &str) -> bool {
    validate_external_url(url).is_ok()
}

/// Lệnh mở trình duyệt mặc định theo hệ điều hành.
///
/// Tách riêng để kiểm thử phần "lệnh gì, tham số nào" mà **không** thật sự mở trình
/// duyệt trong test.
pub fn browser_command_for(os: &str, url: &str) -> (String, Vec<String>) {
    match os {
        "windows" => (
            "cmd".to_string(),
            vec![
                "/C".to_string(),
                // Tham số rỗng đầu tiên để `start` coi chuỗi sau là tiêu đề, không phải lệnh.
                "start".to_string(),
                String::new(),
                url.to_string(),
            ],
        ),
        "macos" => ("open".to_string(), vec![url.to_string()]),
        _ => ("xdg-open".to_string(), vec![url.to_string()]),
    }
}

/// Mở URL bằng trình duyệt mặc định của hệ điều hành.
///
/// Chỉ `http`/`https` được phép; mọi scheme khác bị từ chối **trước khi** tạo tiến
/// trình. Lỗi được trả về dưới dạng [`ExternalLinkError`] để UI hiển thị, không panic.
pub fn open_external_url(url: &str) -> Result<(), ExternalLinkError> {
    validate_external_url(url)?;
    let target = url.trim();
    let (program, args) = browser_command_for(std::env::consts::OS, target);
    spawn_browser(&program, &args)
}

fn spawn_browser(program: &str, args: &[String]) -> Result<(), ExternalLinkError> {
    let mut command = Command::new(program);
    command.args(args);
    // Không kế thừa stdin: trình duyệt không được chiếm console của game.
    command.stdin(std::process::Stdio::null());
    command
        .spawn()
        .map(|_child| ())
        .map_err(|err| ExternalLinkError::SpawnFailed(err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_http_and_https() {
        assert_eq!(
            validate_external_url("https://github.com/ntstudio/your_truyen"),
            Ok(UrlKind::Https)
        );
        assert_eq!(
            validate_external_url("HTTPS://example.com/path?x=1#y"),
            Ok(UrlKind::Https)
        );
        assert_eq!(
            validate_external_url("  http://127.0.0.1:8080/health  "),
            Ok(UrlKind::Http)
        );
        assert_eq!(UrlKind::Https.scheme(), "https");
        assert!(is_openable_url("https://example.com"));
    }

    #[test]
    fn rejects_dangerous_schemes() {
        for raw in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "file:///C:/Windows/System32/cmd.exe",
            "file:/C:/Windows",
            "ftp://example.com/x",
            "vbscript:msgbox(1)",
            "ms-settings:privacy",
        ] {
            assert!(
                matches!(
                    validate_external_url(raw),
                    Err(ExternalLinkError::UnsupportedScheme(_))
                ),
                "phải từ chối: {raw}"
            );
        }
    }

    #[test]
    fn rejects_bare_paths_and_empty() {
        for raw in [
            "",
            "   ",
            "C:\\Windows\\System32\\cmd.exe",
            "example.com/download",
            "./relative.html",
            "https://",
            "https:///path-without-host",
        ] {
            assert!(validate_external_url(raw).is_err(), "phải từ chối: {raw:?}");
        }
        assert_eq!(validate_external_url(""), Err(ExternalLinkError::EmptyUrl));
    }

    #[test]
    fn rejects_control_characters() {
        assert_eq!(
            validate_external_url("https://example.com/a\nrm -rf /"),
            Err(ExternalLinkError::ControlCharacter)
        );
        assert_eq!(
            validate_external_url("https://example.com/\u{0000}"),
            Err(ExternalLinkError::ControlCharacter)
        );
        assert_eq!(
            validate_external_url("https://example.com/\u{001b}[31m"),
            Err(ExternalLinkError::ControlCharacter)
        );
    }

    #[test]
    fn command_shape_is_correct_per_os() {
        let url = "https://github.com/ntstudio/your_truyen";

        let (program, args) = browser_command_for("windows", url);
        assert_eq!(program, "cmd");
        assert_eq!(args, vec!["/C", "start", "", url]);

        let (program, args) = browser_command_for("macos", url);
        assert_eq!(program, "open");
        assert_eq!(args, vec![url]);

        let (program, args) = browser_command_for("linux", url);
        assert_eq!(program, "xdg-open");
        assert_eq!(args, vec![url]);
    }

    #[test]
    fn open_rejects_before_spawning() {
        // Không bao giờ chạm tới Command: validator chặn trước.
        assert!(matches!(
            open_external_url("javascript:alert(1)"),
            Err(ExternalLinkError::UnsupportedScheme(_))
        ));
        assert!(matches!(
            open_external_url(""),
            Err(ExternalLinkError::EmptyUrl)
        ));
        assert!(matches!(
            open_external_url("file:///C:/Windows"),
            Err(ExternalLinkError::UnsupportedScheme(_))
        ));
    }

    #[test]
    fn all_app_meta_links_pass_the_allow_list() {
        for (_label, url) in crate::domain::app_meta::AppMeta::current().link_targets() {
            assert!(is_openable_url(url), "liên kết phải mở được: {url}");
        }
    }
}
