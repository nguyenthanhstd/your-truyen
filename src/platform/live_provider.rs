//! Dựng nhà cung cấp AI thật từ `providers.toml` của người dùng cho bản chạy desktop.
//!
//! Không nằm trong `src/domain/` nên được phép đọc biến môi trường và tệp cấu hình.

use std::path::Path;

use crate::ai::errors::AiAdapterError;
use crate::ai::openai_compatible::OpenAiCompatibleAdapter;
use crate::ai::provider::ProviderCatalog;
use crate::ai::provider::{
    AgentRequest, AiProvider, BoxFuture, ProbeReport, ProviderCapabilities, RawModelResponse,
    StreamProgress,
};
use crate::ai::provider::{ProviderProfileConfig, load_provider_profiles_from_toml};
use crate::platform::credentials;
use crate::platform::preferences::write_atomically;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Tiền tố biến môi trường chứa khóa API, ví dụ `YOURTRUYEN_API_KEY_OPENAI`.
pub const API_KEY_ENV_PREFIX: &str = "YOURTRUYEN_API_KEY_";

/// Đọc profile đầu tiên trong `providers.toml`, nếu có.
pub fn load_first_profile(path: &Path) -> Result<ProviderProfileConfig, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("Không đọc được {}: {e}", path.display()))?;
    load_provider_profiles_from_toml(&raw)
        .map_err(|e| format!("providers.toml không hợp lệ: {e}"))?
        .into_iter()
        .next()
        .ok_or_else(|| "providers.toml không có provider nào".to_string())
}

/// Đọc hồ sơ **đầu tiên** trong `providers.toml` nếu tệp có; thiếu tệp hoặc hỏng thì trả lỗi
/// ngắn để cửa sổ Cài đặt hiện bản nháp trống. Khác [`load_first_profile`], tệp hỏng **không**
/// bị ghi đè cho tới khi người chơi bấm Lưu hồ sơ.
pub fn read_first_profile_or_default(
    path: &Path,
) -> Result<crate::platform::provider_profile::ProviderDraft, String> {
    load_first_profile(path)
        .map(|p| crate::platform::provider_profile::ProviderDraft::from_profile(&p))
}

/// Ghi `providers.toml` theo kiểu nguyên tử: hồ sơ mới thay hồ sơ đầu tiên, **giữ nguyên**
/// các `[[providers]]` còn lại trong tệp (người chơi có thể tự khai nhiều hồ sơ).
///
/// Tệp hỏng thì **từ chối ghi** thay vì xoá cấu hình của người chơi. Không bao giờ ghi khoá
/// API vào đây — khoá đi thẳng vào kho khoá hệ điều hành.
pub fn save_first_profile(path: &Path, profile: &ProviderProfileConfig) -> Result<(), String> {
    let mut rest: Vec<ProviderProfileConfig> = match std::fs::read_to_string(path) {
        Ok(raw) => load_provider_profiles_from_toml(&raw)
            .map_err(|e| format!("providers.toml đang hỏng, chưa ghi đè: {e}"))?
            .into_iter()
            .skip(1)
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("Không đọc được {}: {e}", path.display())),
    };
    rest.retain(|p| p.provider_id != profile.provider_id);
    let mut catalog = ProviderCatalog {
        providers: vec![profile.clone()],
    };
    catalog.providers.extend(rest);
    let header = "# providers.toml — hồ sơ nhà cung cấp AI. KHÔNG chứa API key.\n\
                  # Tệp này được ghi từ Cài đặt → AI & mức độ chơi.\n\n";
    let body = toml::to_string(&catalog)
        .map_err(|e| format!("Không tạo được nội dung providers.toml: {e}"))?;
    write_atomically(path, &format!("{header}{body}"))
        .map_err(|e| format!("Không ghi được {}: {e:?}", path.display()))
}

/// Biến môi trường chứa khóa cho một provider id (`a-b` → `YOURTRUYEN_API_KEY_A_B`).
pub fn api_key_env_name(provider_id: &str) -> String {
    format!(
        "{API_KEY_ENV_PREFIX}{}",
        provider_id.to_ascii_uppercase().replace(['-', '.'], "_")
    )
}

/// Tạo adapter thật từ tệp cấu hình; thiếu tệp hoặc thiếu khóa thì báo lỗi rõ ràng.
///
/// Thứ tự tìm khóa: kho khóa hệ điều hành (T30) → biến môi trường. Không bao giờ đọc
/// khóa từ TOML/SQLite để giữ bất biến "không plaintext fallback".
pub fn build_live_provider(path: &Path) -> Result<Arc<dyn AiProvider>, String> {
    let profile = load_first_profile(path)?;
    let api_key = resolve_api_key(&profile.provider_id)?;
    let adapter = OpenAiCompatibleAdapter::new(profile, api_key)
        .map_err(|e| format!("Cấu hình provider không hợp lệ: {e}"))?;
    Ok(Arc::new(adapter))
}

/// Tìm khóa API cho một provider: kho khóa OS trước, rồi biến môi trường.
pub fn resolve_api_key(provider_id: &str) -> Result<String, String> {
    let (store, status) = credentials::resolve_secret_store();
    if let Ok(Some(key)) = store.get_api_key(provider_id) {
        let trimmed = credentials::normalize_api_key(&key);
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }

    let env_name = api_key_env_name(provider_id);
    if let Ok(value) = std::env::var(&env_name) {
        let trimmed = credentials::normalize_api_key(&value);
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }

    Err(format!(
        "Thiếu khóa API cho provider '{provider_id}'. Nhập trong Cài đặt (kho khóa hệ điều hành: {}) hoặc đặt biến môi trường {env_name}.",
        status.message_vi()
    ))
}

/// Nhà cung cấp dự phòng khi chưa có cấu hình: mọi lượt trả lỗi cấu hình thay vì bịa nội dung.
pub struct UnconfiguredProvider {
    message: String,
}

impl UnconfiguredProvider {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl AiProvider for UnconfiguredProvider {
    fn capabilities(&self) -> &ProviderCapabilities {
        Self::default_capabilities()
    }

    fn probe<'a>(
        &'a self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ProbeReport, AiAdapterError>> {
        let message = self.message.clone();
        Box::pin(async move { Err(AiAdapterError::Configuration(message)) })
    }

    fn list_models<'a>(
        &'a self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<crate::ai::provider::ModelInfo>, AiAdapterError>> {
        let message = self.message.clone();
        Box::pin(async move { Err(AiAdapterError::Configuration(message)) })
    }

    fn generate<'a>(
        &'a self,
        _request: AgentRequest,
        _on_progress: Option<Arc<dyn Fn(StreamProgress) + Send + Sync>>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RawModelResponse, AiAdapterError>> {
        let message = self.message.clone();
        Box::pin(async move { Err(AiAdapterError::Configuration(message)) })
    }
}

impl UnconfiguredProvider {
    fn default_capabilities() -> &'static ProviderCapabilities {
        static CAPS: std::sync::OnceLock<ProviderCapabilities> = std::sync::OnceLock::new();
        CAPS.get_or_init(ProviderCapabilities::default)
    }
}
