use std::sync::Arc;
use std::time::Duration;

use async_openai::Client;
use async_openai::config::OpenAIConfig;
use async_openai::error::OpenAIError;
use async_openai::middleware::ReqwestService;
use async_openai::types::chat::{
    ChatCompletionRequestAssistantMessage, ChatCompletionRequestAssistantMessageContent,
    ChatCompletionRequestMessage, ChatCompletionRequestSystemMessage,
    ChatCompletionRequestSystemMessageContent, ChatCompletionRequestToolMessage,
    ChatCompletionRequestToolMessageContent, ChatCompletionRequestUserMessage,
    ChatCompletionRequestUserMessageContent, CreateChatCompletionRequest,
    CreateChatCompletionRequestArgs, ResponseFormat,
};
use tokio_util::sync::CancellationToken;

use crate::ai::errors::AiAdapterError;
use crate::ai::provider::{
    AgentRequest, AiProvider, BoxFuture, ChatMessage, ChatRole, ModelInfo, ProbeReport,
    ProviderCapabilities, ProviderProfileConfig, RawModelResponse, ResponseFormatPreference,
    StreamProgress, normalize_base_url,
};
use crate::policy::limits::MAX_HTTP_ATTEMPTS;

pub struct OpenAiCompatibleAdapter {
    profile: ProviderProfileConfig,
    client: Client<OpenAIConfig>,
    timeout_duration: Duration,
    max_retries: u32,
    max_http_attempts: u32,
    /// Giữ lại bản đã chuẩn hoá của base URL để discovery dùng đúng endpoint.
    base_url: String,
    /// Chỉ phục vụ `discover_models`; không lộ ra ngoài, không log.
    api_key: String,
    /// Client riêng cho discovery: không retry, không theo redirect chéo origin để
    /// API key không bị gửi sang host khác (`.plan/07` §8).
    discovery_client: reqwest::Client,
}

impl OpenAiCompatibleAdapter {
    pub fn new(profile: ProviderProfileConfig, api_key: String) -> Result<Self, AiAdapterError> {
        let base_url = normalize_base_url(&profile.base_url)?;
        let config = OpenAIConfig::new()
            .with_api_key(api_key.clone())
            .with_api_base(base_url.clone());

        let timeout_secs = profile.timeout_seconds.unwrap_or(180);
        let max_retries = profile.max_retries.unwrap_or(3);
        // Quota cứng: không bao giờ vượt MAX_HTTP_ATTEMPTS dù profile cấu hình cao hơn.
        let max_http_attempts = profile
            .max_http_attempts
            .unwrap_or(MAX_HTTP_ATTEMPTS)
            .clamp(1, MAX_HTTP_ATTEMPTS);
        // SDK mặc định bọc transport trong `OpenAIRetryLayer` (3 retry) nên tổng
        // attempt sẽ bị nhân lên và vượt quota. Ta thay bằng transport thuần,
        // không retry: toàn bộ retry do vòng lặp bên dưới điều phối.
        let client = Client::with_config(config)
            .with_http_service(ReqwestService::new(reqwest::Client::new()));
        let discovery_client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| AiAdapterError::Configuration(e.to_string()))?;

        Ok(Self {
            profile,
            client,
            timeout_duration: Duration::from_secs(timeout_secs),
            max_retries,
            max_http_attempts,
            base_url,
            api_key,
            discovery_client,
        })
    }

    /// Base URL đã chuẩn hoá (có `/v1`) — dùng cho discovery và log.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Tải danh sách model một lần, không retry.
    ///
    /// Tách khỏi trait [`AiProvider`] là cố ý: discovery không được tự động chọn
    /// model, không được retry (mỗi retry là một lần gọi tính tiền) và không nằm
    /// trong luồng sinh văn bản.
    pub async fn discover_models(
        &self,
        cancel: &CancellationToken,
    ) -> crate::ai::models::ModelDiscoveryState {
        crate::ai::models::fetch_models(
            &self.base_url,
            &self.api_key,
            &self.discovery_client,
            self.timeout_duration,
            cancel,
        )
        .await
    }

    /// Trần cứng số lần gọi HTTP cho một dispatch (gồm retry transport).
    pub fn max_http_attempts(&self) -> u32 {
        self.max_http_attempts
    }

    /// Gọi `/models` một lần và dịch `ModelDiscoveryState` sang lỗi adapter.
    ///
    /// Dùng chung `discovery_client` (không retry, không redirect) với discovery
    /// nên `probe`/`list_models` không bao giờ gọi mạng hai lần.
    async fn discover_model_list(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Vec<crate::ai::models::DiscoveredModel>, AiAdapterError> {
        use crate::ai::models::ModelDiscoveryState;

        match self.discover_models(cancel).await {
            ModelDiscoveryState::Loaded { models, .. } => Ok(models),
            ModelDiscoveryState::Idle | ModelDiscoveryState::Loading => Err(
                AiAdapterError::Configuration("discovery chưa hoàn tất".to_string()),
            ),
            ModelDiscoveryState::Failed { message_vi, .. } => {
                // Phân loại từ thông điệp đã cố ý viết cho người đọc, vì
                // `fetch_models` chỉ trả chuỗi (không lẫn khoá API hay body provider).
                if message_vi.contains("(401)") {
                    Err(AiAdapterError::Unauthorized)
                } else if message_vi.contains("(403)") {
                    Err(AiAdapterError::Forbidden)
                } else if message_vi.contains("(429)") {
                    Err(AiAdapterError::RateLimited(message_vi))
                } else if message_vi.contains("404") {
                    Err(AiAdapterError::Api(message_vi))
                } else if message_vi.contains("quá thời gian chờ") || message_vi.contains("quá lâu")
                {
                    Err(AiAdapterError::Timeout)
                } else if message_vi.contains("Không kết nối được") {
                    Err(AiAdapterError::Network(message_vi))
                } else {
                    Err(AiAdapterError::Serialization(message_vi))
                }
            }
        }
    }

    fn map_openai_error(&self, err: OpenAIError) -> AiAdapterError {
        match err {
            OpenAIError::ApiError(api_err_resp) => {
                if api_err_resp.status_code == reqwest::StatusCode::UNAUTHORIZED {
                    return AiAdapterError::Unauthorized;
                }
                if api_err_resp.status_code == reqwest::StatusCode::TOO_MANY_REQUESTS {
                    return AiAdapterError::RateLimited(api_err_resp.api_error.message);
                }
                let msg = api_err_resp.api_error.message;
                if msg.contains("401")
                    || api_err_resp.api_error.code.as_deref() == Some("invalid_api_key")
                {
                    AiAdapterError::Unauthorized
                } else if msg.contains("429")
                    || api_err_resp.api_error.code.as_deref() == Some("rate_limit_exceeded")
                {
                    AiAdapterError::RateLimited(msg)
                } else if msg.contains("context_length_exceeded")
                    || msg.contains("maximum context length")
                {
                    AiAdapterError::ContextLengthExceeded(msg)
                } else if msg.contains("model_not_found") || msg.contains("The model") {
                    AiAdapterError::ModelNotFound(msg)
                } else {
                    AiAdapterError::Transport(msg)
                }
            }
            OpenAIError::Reqwest(req_err) => {
                if let Some(status) = req_err.status() {
                    if status == reqwest::StatusCode::UNAUTHORIZED {
                        return AiAdapterError::Unauthorized;
                    }
                    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                        return AiAdapterError::RateLimited(req_err.to_string());
                    }
                }
                if req_err.is_timeout() {
                    return AiAdapterError::Timeout;
                }
                AiAdapterError::Transport(req_err.to_string())
            }
            other => AiAdapterError::Transport(other.to_string()),
        }
    }

    fn convert_message(msg: &ChatMessage) -> Result<ChatCompletionRequestMessage, AiAdapterError> {
        match msg.role {
            ChatRole::System => Ok(ChatCompletionRequestMessage::System(
                ChatCompletionRequestSystemMessage {
                    content: ChatCompletionRequestSystemMessageContent::Text(msg.content.clone()),
                    name: msg.name.clone(),
                },
            )),
            ChatRole::User => Ok(ChatCompletionRequestMessage::User(
                ChatCompletionRequestUserMessage {
                    content: ChatCompletionRequestUserMessageContent::Text(msg.content.clone()),
                    name: msg.name.clone(),
                },
            )),
            ChatRole::Assistant => Ok(ChatCompletionRequestMessage::Assistant(
                #[allow(deprecated)]
                ChatCompletionRequestAssistantMessage {
                    content: Some(ChatCompletionRequestAssistantMessageContent::Text(
                        msg.content.clone(),
                    )),
                    name: msg.name.clone(),
                    refusal: None,
                    audio: None,
                    tool_calls: None,
                    function_call: None,
                },
            )),
            ChatRole::Tool => {
                let tool_call_id = msg.tool_call_id.clone().ok_or_else(|| {
                    AiAdapterError::Configuration(
                        "Tool message must have a tool_call_id".to_string(),
                    )
                })?;
                Ok(ChatCompletionRequestMessage::Tool(
                    ChatCompletionRequestToolMessage {
                        content: ChatCompletionRequestToolMessageContent::Text(msg.content.clone()),
                        tool_call_id,
                    },
                ))
            }
        }
    }

    fn build_request(
        &self,
        request: &AgentRequest,
    ) -> Result<CreateChatCompletionRequest, AiAdapterError> {
        let model = request
            .model
            .clone()
            .unwrap_or_else(|| self.profile.default_model.clone());

        let messages: Result<Vec<ChatCompletionRequestMessage>, AiAdapterError> =
            request.messages.iter().map(Self::convert_message).collect();
        let messages = messages?;

        let mut builder = CreateChatCompletionRequestArgs::default();
        builder.model(model).messages(messages);

        if let Some(temp) = request.temperature {
            builder.temperature(temp);
        }

        if let Some(max_tokens) = request.max_tokens {
            builder.max_completion_tokens(max_tokens);
        }

        if self.profile.capabilities.supports_json_schema {
            match &request.response_format {
                Some(ResponseFormatPreference::JsonObject) => {
                    builder.response_format(ResponseFormat::JsonObject);
                }
                Some(ResponseFormatPreference::JsonSchema { .. }) => {
                    // Standard JsonObject fallback if SDK does not configure full schema struct
                    builder.response_format(ResponseFormat::JsonObject);
                }
                _ => {}
            }
        }

        builder
            .build()
            .map_err(|e| AiAdapterError::Configuration(e.to_string()))
    }
}

impl AiProvider for OpenAiCompatibleAdapter {
    fn capabilities(&self) -> &ProviderCapabilities {
        &self.profile.capabilities
    }

    fn probe<'a>(
        &'a self,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ProbeReport, AiAdapterError>> {
        Box::pin(async move {
            // Đọc `/models` bằng parser lỏng của dự án thay vì `async-openai`:
            // `Model` của SDK bắt buộc có `created`, còn spec OpenAI không bắt buộc
            // và nhiều gateway bỏ trường này — dùng SDK thì key hợp lệ vẫn báo lỗi.
            let models = self.discover_model_list(&cancel).await?;
            let model_count = models.len();
            let default_model_found = models.iter().any(|m| m.id == self.profile.default_model);
            Ok(ProbeReport {
                provider_id: self.profile.provider_id.clone(),
                reachable: true,
                model_count,
                default_model_found,
                message: format!(
                    "Found {model_count} models; default model '{}' exists: {default_model_found}",
                    self.profile.default_model
                ),
            })
        })
    }

    fn list_models<'a>(
        &'a self,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<ModelInfo>, AiAdapterError>> {
        Box::pin(async move {
            let models = self.discover_model_list(&cancel).await?;
            Ok(models
                .into_iter()
                .map(|m| ModelInfo {
                    display_name: Some(m.id.clone()),
                    id: m.id,
                    context_window: None,
                })
                .collect())
        })
    }

    fn generate<'a>(
        &'a self,
        request: AgentRequest,
        on_progress: Option<Arc<dyn Fn(StreamProgress) + Send + Sync>>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RawModelResponse, AiAdapterError>> {
        Box::pin(async move {
            let req = self.build_request(&request)?;

            let mut attempts = 0;
            let mut backoff = Duration::from_millis(500);
            // Quota cứng: `max_retries` chỉ là gợi ý của profile, `max_http_attempts`
            // mới là trần thật cho mọi đường retry (gồm retry transport).
            let attempt_cap = self.max_http_attempts.min(self.max_retries.max(1));

            loop {
                if attempts >= attempt_cap {
                    return Err(AiAdapterError::RateLimited(format!(
                        "Đã dùng hết {attempt_cap} HTTP attempt cho một dispatch"
                    )));
                }
                attempts += 1;
                let chat_client = self.client.chat();

                tokio::select! {
                    _ = cancel.cancelled() => return Err(AiAdapterError::Cancelled),
                    res = tokio::time::timeout(self.timeout_duration, chat_client.create(req.clone())) => {
                        match res {
                            Ok(Ok(response)) => {
                                let choice = response.choices.first().ok_or_else(|| {
                                    AiAdapterError::MalformedResponse("Empty choices array from model".to_string())
                                })?;

                                let content = choice.message.content.clone().unwrap_or_default();

                                // Guard 1 MiB body size limit
                                const MAX_BODY_BYTES: usize = 1024 * 1024;
                                if content.len() > MAX_BODY_BYTES {
                                    return Err(AiAdapterError::ResponseTooLarge(content.len()));
                                }

                                if let Some(ref cb) = on_progress {
                                    cb(StreamProgress {
                                        delta: content.clone(),
                                        accumulated_chars: content.len(),
                                    });
                                }

                                let finish_reason = choice.finish_reason.as_ref().map(|f| format!("{:?}", f));
                                let (prompt_tokens, completion_tokens, total_tokens) = match response.usage {
                                    Some(u) => (Some(u.prompt_tokens), Some(u.completion_tokens), Some(u.total_tokens)),
                                    None => (None, None, None),
                                };

                                return Ok(RawModelResponse {
                                    content,
                                    model: response.model,
                                    finish_reason,
                                    prompt_tokens,
                                    completion_tokens,
                                    total_tokens,
                                    http_status: 200,
                                    http_attempts: attempts,
                                });
                            }
                            Ok(Err(err)) => {
                                let mapped = self.map_openai_error(err);
                                match mapped {
                                    // 401 Unauthorized must NEVER be retried
                                    AiAdapterError::Unauthorized => return Err(mapped),
                                    AiAdapterError::RateLimited(_) => {
                                        if attempts >= attempt_cap {
                                            return Err(mapped);
                                        }
                                        tokio::select! {
                                            _ = cancel.cancelled() => return Err(AiAdapterError::Cancelled),
                                            _ = tokio::time::sleep(backoff) => {
                                                backoff *= 2;
                                                continue;
                                            }
                                        }
                                    }
                                    other => {
                                        if attempts >= attempt_cap {
                                            return Err(other);
                                        }
                                        tokio::select! {
                                            _ = cancel.cancelled() => return Err(AiAdapterError::Cancelled),
                                            _ = tokio::time::sleep(backoff) => {
                                                backoff *= 2;
                                                continue;
                                            }
                                        }
                                    }
                                }
                            }
                            Err(_) => {
                                return Err(AiAdapterError::Timeout);
                            }
                        }
                    }
                }
            }
        })
    }
}
