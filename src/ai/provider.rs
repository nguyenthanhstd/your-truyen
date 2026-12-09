use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::ai::errors::AiAdapterError;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ProviderCapabilities {
    pub max_context_tokens: u32,
    pub max_output_tokens: u32,
    pub supports_json_schema: bool,
    pub supports_tools: bool,
    pub supports_streaming: bool,
}

impl Default for ProviderCapabilities {
    fn default() -> Self {
        Self {
            max_context_tokens: 128_000,
            // Một nguồn duy nhất với `PreflightBudget`: trần output mặc định phải đủ cho
            // một chương (xem `policy::narrative_length`), không phải 4 096 như bản cũ
            // khiến mẫu `final_result` dài bị cắt giữa JSON.
            max_output_tokens: crate::policy::limits::DEFAULT_MAX_OUTPUT_TOKENS,
            supports_json_schema: true,
            supports_tools: true,
            supports_streaming: true,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ProviderProfileConfig {
    pub provider_id: String,
    pub name: String,
    pub base_url: String,
    pub default_model: String,
    #[serde(default)]
    pub capabilities: ProviderCapabilities,
    #[serde(default)]
    pub opt_in_json_normalizer: bool,
    pub timeout_seconds: Option<u64>,
    pub max_retries: Option<u32>,
    /// Trần cứng số lần gọi HTTP cho một dispatch, gồm cả retry transport.
    /// Mặc định `MAX_HTTP_ATTEMPTS` (8) theo `.plan/06` và `.plan/07`.
    pub max_http_attempts: Option<u32>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: String,
    pub display_name: Option<String>,
    pub context_window: Option<u32>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ProbeReport {
    pub provider_id: String,
    pub reachable: bool,
    pub model_count: usize,
    pub default_model_found: bool,
    pub message: String,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
            name: None,
            tool_call_id: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
            name: None,
            tool_call_id: None,
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
            name: None,
            tool_call_id: None,
        }
    }

    pub fn tool(content: impl Into<String>, tool_call_id: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Tool,
            content: content.into(),
            name: None,
            tool_call_id: Some(tool_call_id.into()),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseFormatPreference {
    Text,
    JsonObject,
    JsonSchema {
        name: String,
        schema: serde_json::Value,
    },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct AgentRequest {
    pub messages: Vec<ChatMessage>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub model: Option<String>,
    pub response_format: Option<ResponseFormatPreference>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamProgress {
    pub delta: String,
    pub accumulated_chars: usize,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct RawModelResponse {
    pub content: String,
    pub model: String,
    pub finish_reason: Option<String>,
    pub prompt_tokens: Option<u32>,
    pub completion_tokens: Option<u32>,
    pub total_tokens: Option<u32>,
    pub http_status: u16,
    /// Số lần gọi HTTP thực tế đã dùng cho dispatch này, gồm cả retry transport.
    #[serde(default)]
    pub http_attempts: u32,
}

pub trait AiProvider: Send + Sync {
    fn capabilities(&self) -> &ProviderCapabilities;

    /// Lượt duyệt lại toàn cảnh (S3b) có được phép chạy với provider này hay không.
    ///
    /// Provider thật luôn cho phép. Provider giả lập trong test mặc định **tắt** để một
    /// kịch bản `responses`/`steps` đã nạp sẵn không bị tiêu mất một phần tử vào lời gọi
    /// duyệt — test nào muốn kiểm chứng lượt duyệt thì tự bật.
    fn supports_self_review(&self) -> bool {
        true
    }

    fn probe<'a>(
        &'a self,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ProbeReport, AiAdapterError>>;

    fn list_models<'a>(
        &'a self,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<ModelInfo>, AiAdapterError>>;

    fn generate<'a>(
        &'a self,
        request: AgentRequest,
        on_progress: Option<Arc<dyn Fn(StreamProgress) + Send + Sync>>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RawModelResponse, AiAdapterError>>;
}

/// Helper struct for TOML files containing a list of provider configurations.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProviderCatalog {
    #[serde(default)]
    pub providers: Vec<ProviderProfileConfig>,
}

pub fn load_provider_profiles_from_toml(
    toml_str: &str,
) -> Result<Vec<ProviderProfileConfig>, toml::de::Error> {
    let catalog: ProviderCatalog = toml::from_str(toml_str)?;
    Ok(catalog.providers)
}

/// Normalizes an AI provider base URL so that it has the correct scheme and single `/v1` endpoint.
/// Prevents accidental `/v1/v1` duplication.
pub fn normalize_base_url(raw: &str) -> Result<String, AiAdapterError> {
    let trimmed = raw.trim();
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err(AiAdapterError::Configuration(
            "Base URL must start with http:// or https://".to_string(),
        ));
    }

    let without_trailing_slashes = trimmed.trim_end_matches('/');
    if without_trailing_slashes.ends_with("/v1") {
        Ok(without_trailing_slashes.to_string())
    } else {
        Ok(format!("{}/v1", without_trailing_slashes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_load_provider_profiles_from_toml() {
        let toml_data = include_str!("../../tests/fixtures/providers.toml");
        let profiles = load_provider_profiles_from_toml(toml_data).unwrap();
        assert_eq!(profiles.len(), 2);

        let p1 = &profiles[0];
        assert_eq!(p1.provider_id, "mock-openai");
        assert!(p1.capabilities.supports_json_schema);
        assert!(p1.capabilities.supports_tools);
        assert_eq!(p1.capabilities.max_context_tokens, 128000);

        let p2 = &profiles[1];
        assert_eq!(p2.provider_id, "text-only-provider");
        assert!(!p2.capabilities.supports_json_schema);
        assert!(!p2.capabilities.supports_tools);
    }

    #[test]
    fn test_normalize_base_url() {
        assert_eq!(
            normalize_base_url("https://api.openai.com/v1").unwrap(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            normalize_base_url("https://api.openai.com/v1/").unwrap(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            normalize_base_url("https://api.openai.com").unwrap(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            normalize_base_url("https://api.openai.com/").unwrap(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            normalize_base_url("http://localhost:11434/v1").unwrap(),
            "http://localhost:11434/v1"
        );
        assert!(normalize_base_url("ftp://localhost:11434").is_err());
        assert!(normalize_base_url("invalid-url").is_err());
    }
}
