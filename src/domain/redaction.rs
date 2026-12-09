//! Khử bí mật (API key, token) khỏi chuỗi trước khi chuỗi đó đi vào log, thông điệp
//! lỗi hiển thị cho người chơi hoặc `attempt_journal`.
//!
//! Bất biến:
//! * Mô-đun thuần: không I/O, không GUI, không phụ thuộc crate ngoài.
//! * Chỉ **gỡ** nội dung, không bao giờ ném lỗi hay cắt cụt chuỗi.
//! * Văn bản tiếng Việt thông thường đi qua nguyên vẹn.
//!
//! Vì sao nằm ở `domain`: cả tầng `engine` (ghi `attempt_journal`, dựng
//! `UserFacingError`) lẫn tầng `ui` (panel tiến trình) đều cần hàm này, mà `engine`
//! không được phép trỏ lên `ui`. `domain` là tầng thấp nhất dùng chung cho cả hai.

/// Chuỗi thay thế cho phần nội dung bị gỡ.
pub const REDACTION_MARK: &str = "[đã ẩn]";

/// Độ dài tối thiểu để coi một chuỗi `[A-Za-z0-9+/=_-]` liền mạch là khoá bí mật.
const SECRET_RUN_MIN_CHARS: usize = 24;

/// Từ độ dài này, chuỗi chữ liền mạch chắc chắn không phải từ thật.
const SECRET_RUN_ALPHA_ONLY_CHARS: usize = 32;

fn is_secret_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_')
}

fn starts_with_ignore_ascii_case(chars: &[char], needle: &str) -> bool {
    let mut index = 0;
    for want in needle.chars() {
        match chars.get(index) {
            Some(actual) if actual.eq_ignore_ascii_case(&want) => index += 1,
            _ => return false,
        }
    }
    true
}

/// Vị trí bắt đầu một mẫu khoá bí mật tại `index`, nếu có.
fn secret_marker_len(chars: &[char], index: usize) -> Option<usize> {
    let rest = &chars[index..];
    if starts_with_ignore_ascii_case(rest, "bearer ") {
        Some("bearer ".chars().count())
    } else if starts_with_ignore_ascii_case(rest, "sk-") {
        Some(3)
    } else {
        None
    }
}

/// Kết thúc của chuỗi `[A-Za-z0-9+/=_-]` liền mạch, dừng sớm nếu gặp mẫu khoá bí mật để
/// không nuốt mất `Bearer ` hay `sk-` nằm ngay sau dấu `=`/`:`.
fn secret_run_end(chars: &[char], start: usize) -> usize {
    let mut end = start;
    while end < chars.len() && is_secret_char(chars[end]) {
        if end > start && secret_marker_len(chars, end).is_some() {
            break;
        }
        end += 1;
    }
    end
}

fn looks_like_secret(run: &str) -> bool {
    let len = run.chars().count();
    if len < SECRET_RUN_MIN_CHARS {
        return false;
    }
    len >= SECRET_RUN_ALPHA_ONLY_CHARS || run.chars().any(|c| c.is_ascii_digit())
}

/// Khử bí mật khỏi một chuỗi trước khi đưa vào log hoặc thông điệp lỗi.
///
/// Ba mẫu bị gỡ: header `Bearer <token>`, khoá kiểu `sk-…`, và chuỗi hex/base64 dài
/// liền mạch. Phần bị gỡ được thay bằng [`REDACTION_MARK`].
pub fn redact(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        let rest = &chars[index..];
        if starts_with_ignore_ascii_case(rest, "bearer ") {
            let mut end = index + "bearer ".chars().count();
            while end < chars.len() && chars[end] == ' ' {
                end += 1;
            }
            end = secret_run_end(&chars, end);
            out.push_str("Bearer ");
            out.push_str(REDACTION_MARK);
            index = end.max(index + "bearer ".chars().count());
            continue;
        }
        if starts_with_ignore_ascii_case(rest, "sk-") {
            let end = secret_run_end(&chars, index + 3);
            out.push_str("sk-");
            out.push_str(REDACTION_MARK);
            index = end.max(index + 3);
            continue;
        }
        if is_secret_char(chars[index]) {
            let end = secret_run_end(&chars, index);
            let run: String = chars[index..end].iter().collect();
            if looks_like_secret(&run) {
                out.push_str(REDACTION_MARK);
            } else {
                out.push_str(&run);
            }
            index = end;
            continue;
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_api_keys_bearer_tokens_and_long_runs() {
        let text = "key=sk-live-9f8e7d6c5b4a · header=Bearer abcd1234efgh · \
                    blob=0123456789abcdef0123456789abcdef0123456789abcdef";
        let scrubbed = redact(text);
        assert!(!scrubbed.contains("sk-live-9f8e7d6c5b4a"), "{scrubbed}");
        assert!(!scrubbed.contains("abcd1234efgh"), "{scrubbed}");
        assert!(
            !scrubbed.contains("0123456789abcdef0123456789abcdef"),
            "{scrubbed}"
        );
        assert!(scrubbed.contains(REDACTION_MARK));
        assert!(scrubbed.contains("key=") && scrubbed.contains("header="));
    }

    #[test]
    fn redaction_keeps_normal_vietnamese_text() {
        let text = "Đang đọc 3 tệp ngữ cảnh · revision nền 12";
        assert_eq!(redact(text), text);
    }

    #[test]
    fn redacts_a_bare_sk_key_inside_a_provider_message() {
        let fake_key = "sk-live-faultinject0123456789abcdef";
        let scrubbed = redact(&format!("401 Unauthorized: invalid api key {fake_key}"));
        assert!(!scrubbed.contains(fake_key), "{scrubbed}");
        assert!(!scrubbed.contains("sk-live"), "{scrubbed}");
    }
}
