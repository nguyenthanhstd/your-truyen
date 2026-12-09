//! Hồ sơ nhà cung cấp AI người chơi nhập trong **Cài đặt → AI**.
//!
//! Tách khỏi `live_provider` (chỉ đọc) và khỏi UI để kiểm tra được thuần: dựng
//! [`ProviderProfileConfig`] chuẩn từ chữ người chơi gõ, chấp nhận `base_url` có
//! hay không có `/v1`, và **từ chối** mọi thứ nhìn giống khoá API — khoá chỉ được
//! gửi vào kho khoá hệ điều hành, không bao giờ vào `providers.toml` (`.plan/15`).
//!
//! Từ `NHAT-KY` 115 tệp này còn giữ **trần output token** và **timeout** người chơi
//! khai: trước đây `build()` gán cứng `ProviderCapabilities::default()` nên không có
//! đường nào nâng trần, và timeout 60 giây cắt ngang mọi chương dài.

use crate::ai::provider::{ProviderCapabilities, ProviderProfileConfig, normalize_base_url};
use crate::policy::limits::{MAX_CONFIGURABLE_OUTPUT_TOKENS, MIN_CONFIGURABLE_OUTPUT_TOKENS};

/// Timeout mặc định (giây) cho một lần gọi model.
///
/// 60 giây là mức cũ: đủ cho một câu tóm tắt, cắt ngang một chương 8 000 ký tự. 180
/// giây là deadline lượt theo `.plan/06`, nên đặt mặc định ở đây để không tự bóp chết
/// chương dài vừa mở.
pub const DEFAULT_PROVIDER_TIMEOUT_SECS: u64 = 180;
/// Sàn timeout: dưới mức này chỉ kịp một câu.
pub const MIN_PROVIDER_TIMEOUT_SECS: u64 = 30;
/// Trần timeout: cao hơn nữa thì nên xem lại mạng, không phải chờ lâu hơn.
pub const MAX_PROVIDER_TIMEOUT_SECS: u64 = 600;

/// Mã lỗi người chơi thấy khi hồ sơ không dựng được.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileDraftError {
    /// Tên trường có lỗi, khớp nhãn trong UI.
    pub field: &'static str,
    /// Lời nhắc ngắn (tiếng Việt) không chứa nội dung người chơi gõ.
    pub reason: String,
}

impl std::fmt::Display for ProfileDraftError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.field, self.reason)
    }
}

/// Hồ sơ thô người chơi đang gõ trong cửa sổ Cài đặt. Không chứa khoá API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderDraft {
    pub provider_id: String,
    pub name: String,
    pub base_url: String,
    pub default_model: String,
    /// Trần token output xin cho mỗi lần gọi model.
    pub max_output_tokens: u32,
    /// Timeout một lần gọi model, tính bằng giây.
    pub timeout_seconds: u64,
}

impl Default for ProviderDraft {
    fn default() -> Self {
        let caps = ProviderCapabilities::default();
        Self {
            provider_id: String::new(),
            name: String::new(),
            base_url: String::new(),
            default_model: String::new(),
            max_output_tokens: caps.max_output_tokens,
            timeout_seconds: DEFAULT_PROVIDER_TIMEOUT_SECS,
        }
    }
}

impl ProviderDraft {
    /// Dựng hồ sơ đầy đủ từ chữ người chơi gõ.
    ///
    /// Trần output và timeout lấy **đúng số người chơi nhập** (đã kẹp vào khoảng hợp
    /// lệ), không gán cứng mặc định: đó là đường duy nhất để người chơi đổi được độ
    /// dài tối đa một lượt gọi.
    pub fn build(&self) -> Result<ProviderProfileConfig, ProfileDraftError> {
        let provider_id = self.provider_id.trim();
        validate_provider_id(provider_id)?;
        let name = self.name.trim();
        if name.is_empty() {
            return Err(ProfileDraftError {
                field: "Tên hiển thị",
                reason: "không được để trống".to_string(),
            });
        }
        let base_url = normalize_base_url(&self.base_url).map_err(|_| ProfileDraftError {
            field: "Base URL",
            reason: "phải bắt đầu bằng http:// hoặc https://".to_string(),
        })?;
        let default_model = self.default_model.trim();
        if default_model.is_empty() {
            return Err(ProfileDraftError {
                field: "Model mặc định",
                reason: "không được để trống".to_string(),
            });
        }
        if !(MIN_CONFIGURABLE_OUTPUT_TOKENS..=MAX_CONFIGURABLE_OUTPUT_TOKENS)
            .contains(&self.max_output_tokens)
        {
            return Err(ProfileDraftError {
                field: "Trần output token",
                reason: format!(
                    "phải trong khoảng {MIN_CONFIGURABLE_OUTPUT_TOKENS}–{MAX_CONFIGURABLE_OUTPUT_TOKENS} \
                     (dưới sàn không vào nổi một chương, trên trần chỉ tốn tiền cho JSON)"
                ),
            });
        }
        if !(MIN_PROVIDER_TIMEOUT_SECS..=MAX_PROVIDER_TIMEOUT_SECS).contains(&self.timeout_seconds)
        {
            return Err(ProfileDraftError {
                field: "Timeout (giây)",
                reason: format!(
                    "phải trong khoảng {MIN_PROVIDER_TIMEOUT_SECS}–{MAX_PROVIDER_TIMEOUT_SECS}"
                ),
            });
        }
        let capabilities = ProviderCapabilities {
            max_output_tokens: self.max_output_tokens,
            ..ProviderCapabilities::default()
        };
        Ok(ProviderProfileConfig {
            provider_id: provider_id.to_string(),
            name: name.to_string(),
            base_url,
            default_model: default_model.to_string(),
            capabilities,
            opt_in_json_normalizer: true,
            timeout_seconds: Some(self.timeout_seconds),
            max_retries: Some(3),
            max_http_attempts: None,
        })
    }

    /// Dựng lại bản nháp từ hồ sơ đã lưu để cửa sổ Cài đặt mở ra thấy đúng cấu hình cũ.
    pub fn from_profile(profile: &ProviderProfileConfig) -> Self {
        let defaults = ProviderCapabilities::default();
        let cap = profile.capabilities.max_output_tokens;
        Self {
            provider_id: profile.provider_id.clone(),
            name: profile.name.clone(),
            base_url: profile.base_url.clone(),
            default_model: profile.default_model.clone(),
            // Hồ sơ cũ không ghi trần (hoặc ghi 0) ⇒ hiện mặc định thay vì 0.
            max_output_tokens: if cap == 0 {
                defaults.max_output_tokens
            } else {
                cap
            },
            timeout_seconds: profile
                .timeout_seconds
                .filter(|s| (MIN_PROVIDER_TIMEOUT_SECS..=MAX_PROVIDER_TIMEOUT_SECS).contains(s))
                .unwrap_or(DEFAULT_PROVIDER_TIMEOUT_SECS),
        }
    }
}

/// Mã provider trở thành tên mục trong kho khoá hệ điều hành và biến môi trường
/// `YOURTRUYEN_API_KEY_<ID>` nên chỉ nhận chữ thường, số, `-`, `_`, `.`.
pub fn validate_provider_id(raw: &str) -> Result<(), ProfileDraftError> {
    if raw.is_empty() {
        return Err(ProfileDraftError {
            field: "Mã nhà cung cấp",
            reason: "không được để trống".to_string(),
        });
    }
    let ok = raw.len() <= 64
        && raw
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'));
    if !ok {
        return Err(ProfileDraftError {
            field: "Mã nhà cung cấp",
            reason: "chỉ dùng chữ thường a-z, số, '-', '_', '.', tối đa 64 ký tự".to_string(),
        });
    }
    Ok(())
}

/// Khoá API người chơi dán vào có dùng được không (rỗng = không đổi khoá hiện có).
///
/// Chỉ kiểm hình dạng, **không bao giờ** lặp lại nội dung khoá trong thông báo lỗi.
pub fn validate_api_key(raw: &str) -> Result<(), ProfileDraftError> {
    let key = crate::platform::credentials::normalize_api_key(raw);
    if key.is_empty() {
        return Err(ProfileDraftError {
            field: "API key",
            reason: "không được để trống".to_string(),
        });
    }
    if key.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ProfileDraftError {
            field: "API key",
            reason: "chứa khoảng trắng hoặc ký tự điều khiển ở giữa".to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft() -> ProviderDraft {
        ProviderDraft {
            provider_id: "example-provider".to_string(),
            name: "Example Provider".to_string(),
            base_url: "https://api.example.com/v1".to_string(),
            default_model: "example-model".to_string(),
            ..ProviderDraft::default()
        }
    }

    #[test]
    fn build_keeps_the_output_ceiling_the_player_typed() {
        let mut d = draft();
        d.max_output_tokens = 12_000;
        d.timeout_seconds = 240;
        let profile = d.build().unwrap();
        assert_eq!(profile.capabilities.max_output_tokens, 12_000);
        assert_eq!(profile.timeout_seconds, Some(240));
    }

    #[test]
    fn default_draft_is_chapter_ready() {
        let d = ProviderDraft::default();
        assert_eq!(
            d.max_output_tokens,
            ProviderCapabilities::default().max_output_tokens
        );
        assert_eq!(d.timeout_seconds, DEFAULT_PROVIDER_TIMEOUT_SECS);
        assert!(
            d.timeout_seconds >= 120,
            "60 giây từng cắt ngang chương dài"
        );
    }

    #[test]
    fn build_rejects_out_of_range_ceiling_and_timeout() {
        let mut too_small = draft();
        too_small.max_output_tokens = MIN_CONFIGURABLE_OUTPUT_TOKENS - 1;
        assert_eq!(too_small.build().unwrap_err().field, "Trần output token");

        let mut too_big = draft();
        too_big.max_output_tokens = MAX_CONFIGURABLE_OUTPUT_TOKENS + 1;
        assert_eq!(too_big.build().unwrap_err().field, "Trần output token");

        let mut slow = draft();
        slow.timeout_seconds = MAX_PROVIDER_TIMEOUT_SECS + 1;
        assert_eq!(slow.build().unwrap_err().field, "Timeout (giây)");
    }

    #[test]
    fn round_trip_preserves_ceiling_and_timeout() {
        let mut d = draft();
        d.max_output_tokens = 9_000;
        d.timeout_seconds = 300;
        let profile = d.build().unwrap();
        let again = ProviderDraft::from_profile(&profile);
        assert_eq!(again.max_output_tokens, 9_000);
        assert_eq!(again.timeout_seconds, 300);
        assert_eq!(again.build().unwrap(), profile);
    }

    #[test]
    fn build_normalizes_base_url_and_keeps_v1_idempotent() {
        let mut d = draft();
        d.base_url = "https://api.example.com".to_string();
        let profile = d.build().unwrap();
        assert_eq!(profile.base_url, "https://api.example.com/v1");
        let again = ProviderDraft::from_profile(&profile).build().unwrap();
        assert_eq!(again.base_url, "https://api.example.com/v1");
        assert_eq!(again, profile);
    }

    #[test]
    fn build_trims_fields() {
        let mut d = draft();
        d.provider_id = "  local  ".to_string();
        d.name = " Ollama ".to_string();
        d.default_model = " llama3\n".to_string();
        let p = d.build().unwrap();
        assert_eq!(p.provider_id, "local");
        assert_eq!(p.name, "Ollama");
        assert_eq!(p.default_model, "llama3");
    }

    #[test]
    fn build_accepts_local_http_without_v1() {
        let mut d = draft();
        d.base_url = "http://localhost:11434".to_string();
        assert_eq!(d.build().unwrap().base_url, "http://localhost:11434/v1");
    }

    #[test]
    fn build_rejects_bad_fields_without_echoing_input() {
        let mut d = draft();
        d.base_url = "ftp://evil".to_string();
        let err = d.build().unwrap_err();
        assert_eq!(err.field, "Base URL");
        assert!(!err.reason.contains("evil"), "không lặp lại nội dung gõ");

        d = draft();
        d.name = "   ".to_string();
        assert_eq!(d.build().unwrap_err().field, "Tên hiển thị");

        d = draft();
        d.default_model = String::new();
        assert_eq!(d.build().unwrap_err().field, "Model mặc định");
    }

    #[test]
    fn provider_id_charset_is_restrictive() {
        for good in ["a", "openai-compatible", "local_1", "x.y", "0123"] {
            assert!(validate_provider_id(good).is_ok(), "{good}");
        }
        for bad in ["", "OpenAI", "có dấu", "a b", "a/b", "sk-Key"] {
            assert!(validate_provider_id(bad).is_err(), "{bad}");
        }
        assert!(validate_provider_id(&"a".repeat(65)).is_err());
    }

    #[test]
    fn api_key_validation_never_echoes_key() {
        let key = "sk-live-leakcheck0123456789abcdef";
        let err = validate_api_key(&format!("{key}\nsecond-line")).unwrap_err();
        assert_eq!(err.field, "API key");
        assert!(!err.reason.contains("sk-"), "lộ khoá: {err}");
        assert!(validate_api_key("   ").is_err());
        assert!(validate_api_key(&format!("  {key}\r\n")).is_ok());
    }

    #[test]
    fn legacy_profile_without_ceiling_falls_back_to_defaults() {
        let mut profile = draft().build().unwrap();
        profile.capabilities.max_output_tokens = 0;
        profile.timeout_seconds = None;
        let d = ProviderDraft::from_profile(&profile);
        assert_eq!(
            d.max_output_tokens,
            ProviderCapabilities::default().max_output_tokens
        );
        assert_eq!(d.timeout_seconds, DEFAULT_PROVIDER_TIMEOUT_SECS);
        assert!(d.build().is_ok(), "hồ sơ cũ phải mở ra sửa được");
    }
}
