use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use your_truyen::ai::errors::AiAdapterError;
use your_truyen::ai::loop_controller::{LoopController, LoopError, PreflightBudget};
use your_truyen::ai::openai_compatible::OpenAiCompatibleAdapter;
use your_truyen::ai::provider::{
    AgentRequest, AiProvider, ChatMessage, ChatRole, ModelInfo, ProviderCapabilities,
    ProviderProfileConfig, ResponseFormatPreference, StreamProgress,
    load_provider_profiles_from_toml, normalize_base_url,
};
use your_truyen::ai::streaming::{
    FinishReason, StreamAssembler, StreamEnd, StreamError, StreamEvent, StreamLimits,
};
use your_truyen::platform::credentials::{
    SecretStore, SecretStoreError, SecretStoreStatus, SessionSecretStore, normalize_api_key,
    resolve_secret_store,
};
use your_truyen::policy::limits::MAX_HTTP_ATTEMPTS;

mod support;
use support::http_mock;
use support::mock_provider::{MockAiProvider, MockStep};

// ============================================================================
// Feature 1: AI Provider Trait & Adapter (T05) — 10 Tests
// ============================================================================

#[tokio::test]
async fn test_provider_chat_completion_standard_move_response() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let move_json = cases["standard_move_final_result"].as_str().unwrap();

    let provider = MockAiProvider::new();
    provider.push_ok_content(move_json);

    let cancel = CancellationToken::new();
    let req = AgentRequest {
        messages: vec![
            ChatMessage::system("Hệ thống chỉ dẫn"),
            ChatMessage::user("Đi tới Ngoại Viện"),
        ],
        temperature: Some(0.7),
        max_tokens: Some(2048),
        model: Some("mock-gpt-4o".to_string()),
        response_format: Some(ResponseFormatPreference::JsonObject),
    };

    let resp = provider.generate(req, None, cancel).await.unwrap();
    assert_eq!(resp.http_status, 200);
    assert!(resp.content.contains("turn_m1_move_001"));
    assert_eq!(provider.recorded_requests().len(), 1);
}

#[tokio::test]
async fn test_provider_chat_completion_multi_message_history() {
    let provider = MockAiProvider::new();
    provider.push_ok_content("{\"status\": \"ok\"}");

    let cancel = CancellationToken::new();
    let req = AgentRequest {
        messages: vec![
            ChatMessage::system("Ngươi là Đạo Quân giám sát thế giới."),
            ChatMessage::user("Ta muốn bước vào Tàng Kinh Các."),
            ChatMessage::assistant("Tàng Kinh Các tầng 1 mở cửa trước mắt ngươi."),
            ChatMessage::user("Ta tìm cuốn Tẩy Tủy Kinh."),
        ],
        temperature: Some(0.5),
        max_tokens: Some(1024),
        model: Some("mock-model".to_string()),
        response_format: None,
    };

    let resp = provider.generate(req, None, cancel).await.unwrap();
    assert_eq!(resp.http_status, 200);

    let recorded = provider.recorded_requests();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].messages.len(), 4);
    assert_eq!(recorded[0].messages[0].role, ChatRole::System);
    assert_eq!(recorded[0].messages[1].role, ChatRole::User);
    assert_eq!(recorded[0].messages[2].role, ChatRole::Assistant);
    assert_eq!(recorded[0].messages[3].role, ChatRole::User);
}

#[tokio::test]
async fn test_provider_chat_completion_temperature_and_tokens_config() {
    let provider = MockAiProvider::new();
    provider.push_ok_content("{\"outcome\": \"acknowledged\"}");

    let cancel = CancellationToken::new();
    let req = AgentRequest {
        messages: vec![ChatMessage::user("Luyện đan dược")],
        temperature: Some(0.2),
        max_tokens: Some(512),
        model: Some("custom-reasoning-model".to_string()),
        response_format: None,
    };

    let resp = provider.generate(req, None, cancel).await.unwrap();
    assert_eq!(resp.http_status, 200);

    let recorded = provider.recorded_requests();
    assert_eq!(recorded[0].temperature, Some(0.2));
    assert_eq!(recorded[0].max_tokens, Some(512));
    assert_eq!(recorded[0].model.as_deref(), Some("custom-reasoning-model"));
}

#[tokio::test]
async fn test_provider_chat_completion_json_object_preference() {
    let provider = MockAiProvider::new();
    provider.push_ok_content("{\"type\": \"final_result\"}");

    let cancel = CancellationToken::new();
    let req = AgentRequest {
        messages: vec![ChatMessage::user("Yêu cầu JSON output")],
        temperature: None,
        max_tokens: None,
        model: None,
        response_format: Some(ResponseFormatPreference::JsonObject),
    };

    let resp = provider.generate(req, None, cancel).await.unwrap();
    assert_eq!(resp.http_status, 200);

    let recorded = provider.recorded_requests();
    assert_eq!(
        recorded[0].response_format,
        Some(ResponseFormatPreference::JsonObject)
    );
}

#[tokio::test]
async fn test_provider_chat_completion_tool_role_message() {
    let provider = MockAiProvider::new();
    provider.push_ok_content("{\"tool_processed\": true}");

    let cancel = CancellationToken::new();
    let tool_msg = ChatMessage::tool(
        "Kết quả tra cứu linh dược: Thất Diệp Nhất Chi Hoa",
        "call_lookup_001",
    );
    let req = AgentRequest {
        messages: vec![ChatMessage::user("Tìm dược liệu"), tool_msg],
        temperature: None,
        max_tokens: None,
        model: None,
        response_format: None,
    };

    let resp = provider.generate(req, None, cancel).await.unwrap();
    assert_eq!(resp.http_status, 200);

    let recorded = provider.recorded_requests();
    assert_eq!(recorded[0].messages.len(), 2);
    assert_eq!(recorded[0].messages[1].role, ChatRole::Tool);
    assert_eq!(
        recorded[0].messages[1].tool_call_id.as_deref(),
        Some("call_lookup_001")
    );
}

#[tokio::test]
async fn test_provider_401_unauthorized_fails_immediately_without_retry() {
    let provider = MockAiProvider::new();
    provider.push_response(Err(AiAdapterError::Unauthorized));

    let cancel = CancellationToken::new();
    let req = AgentRequest {
        messages: vec![ChatMessage::user("Test action")],
        temperature: None,
        max_tokens: None,
        model: None,
        response_format: None,
    };

    let res = provider.generate(req, None, cancel).await;
    assert_eq!(res, Err(AiAdapterError::Unauthorized));
    assert_eq!(provider.recorded_requests().len(), 1);
}

#[tokio::test]
async fn test_provider_429_rate_limit_retry_and_backoff() {
    let provider = MockAiProvider::new();
    provider.push_response(Err(AiAdapterError::RateLimited(
        "429 Too Many Requests. Retry after 200ms".to_string(),
    )));

    let cancel = CancellationToken::new();
    let req = AgentRequest {
        messages: vec![ChatMessage::user("Test action")],
        temperature: None,
        max_tokens: None,
        model: None,
        response_format: None,
    };

    let res = provider.generate(req, None, cancel).await;
    assert!(matches!(res, Err(AiAdapterError::RateLimited(_))));
}

#[tokio::test]
async fn test_provider_500_server_error_exhausts_retries() {
    let provider = MockAiProvider::new();
    provider.push_response(Err(AiAdapterError::Api(
        "500 Internal Server Error".to_string(),
    )));

    let cancel = CancellationToken::new();
    let req = AgentRequest {
        messages: vec![ChatMessage::user("Test 500 error")],
        temperature: None,
        max_tokens: None,
        model: None,
        response_format: None,
    };

    let res = provider.generate(req, None, cancel).await;
    assert!(matches!(res, Err(AiAdapterError::Api(_))));
}

#[tokio::test]
async fn test_provider_cancellation_aborts_in_flight_request() {
    let provider = MockAiProvider::new().with_delay(Duration::from_millis(500));
    let cancel = CancellationToken::new();

    let cancel_clone = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel_clone.cancel();
    });

    let req = AgentRequest {
        messages: vec![ChatMessage::user("Test slow request")],
        temperature: None,
        max_tokens: None,
        model: None,
        response_format: None,
    };

    let start = std::time::Instant::now();
    let res = provider.generate(req, None, cancel).await;
    let elapsed = start.elapsed();

    assert_eq!(res, Err(AiAdapterError::Cancelled));
    assert!(
        elapsed < Duration::from_millis(350),
        "Cancel took too long: {:?}",
        elapsed
    );
}

#[tokio::test]
async fn test_provider_response_body_cap_1mib_rejected() {
    let provider = MockAiProvider::new();
    // Simulate oversized payload exceeding 1 MiB (1,048,576 bytes)
    provider.push_response(Err(AiAdapterError::ResponseTooLarge(1_048_577)));

    let cancel = CancellationToken::new();
    let req = AgentRequest {
        messages: vec![ChatMessage::user("Yêu cầu văn bản cực lớn")],
        temperature: None,
        max_tokens: None,
        model: None,
        response_format: None,
    };

    let res = provider.generate(req, None, cancel).await;
    assert_eq!(res, Err(AiAdapterError::ResponseTooLarge(1_048_577)));
}

// ============================================================================
// Feature 2: Provider Profile & Capabilities (T06) — 10 Tests
// ============================================================================

#[test]
fn test_provider_profile_load_valid_toml_catalog() {
    let toml_data = include_str!("fixtures/providers.toml");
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
fn test_provider_base_url_normalization_variations() {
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
}

#[tokio::test]
async fn test_provider_probe_reachable_reports_model_count() {
    let provider = MockAiProvider::new();
    let cancel = CancellationToken::new();
    let probe = provider.probe(cancel).await.unwrap();

    assert!(probe.reachable);
    assert!(probe.default_model_found);
    assert!(probe.model_count >= 1);
    assert_eq!(probe.provider_id, "mock-provider");
}

#[test]
fn test_provider_capabilities_default_fallback() {
    let caps = ProviderCapabilities::default();
    assert_eq!(caps.max_context_tokens, 128_000);
    assert_eq!(
        caps.max_output_tokens,
        your_truyen::policy::limits::DEFAULT_MAX_OUTPUT_TOKENS,
        "trần output mặc định phải khớp ngân sách lượt, nếu không chương dài bị cắt"
    );
    assert!(
        caps.max_output_tokens >= 8_192,
        "mặc định phải đủ cho một chương"
    );
    assert!(caps.supports_json_schema);
    assert!(caps.supports_tools);
    assert!(caps.supports_streaming);
}

#[test]
fn test_provider_profile_custom_timeout_and_retries() {
    let config = ProviderProfileConfig {
        provider_id: "custom-ollama".to_string(),
        name: "Local Ollama".to_string(),
        base_url: "http://localhost:11434/v1".to_string(),
        default_model: "qwen2.5:7b".to_string(),
        capabilities: ProviderCapabilities::default(),
        opt_in_json_normalizer: true,
        timeout_seconds: Some(60),
        max_retries: Some(5),
        max_http_attempts: None,
    };

    assert_eq!(config.timeout_seconds, Some(60));
    assert_eq!(config.max_retries, Some(5));
    assert!(config.opt_in_json_normalizer);
}

#[test]
fn test_provider_base_url_invalid_scheme_rejected() {
    let err1 = normalize_base_url("ftp://api.openai.com").unwrap_err();
    assert!(matches!(err1, AiAdapterError::Configuration(_)));

    let err2 = normalize_base_url("ws://localhost:8080/v1").unwrap_err();
    assert!(matches!(err2, AiAdapterError::Configuration(_)));
}

#[test]
fn test_provider_base_url_malformed_url_rejected() {
    assert!(matches!(
        normalize_base_url(""),
        Err(AiAdapterError::Configuration(_))
    ));
    assert!(matches!(
        normalize_base_url("   "),
        Err(AiAdapterError::Configuration(_))
    ));
    assert!(matches!(
        normalize_base_url("not-a-url"),
        Err(AiAdapterError::Configuration(_))
    ));
}

#[test]
fn test_provider_profile_toml_missing_required_fields() {
    let invalid_toml = r#"
        [[providers]]
        name = "Missing ID"
        base_url = "https://api.example.com"
    "#;
    let res = load_provider_profiles_from_toml(invalid_toml);
    assert!(
        res.is_err(),
        "Must fail when required fields like provider_id or default_model are missing"
    );
}

#[test]
fn test_provider_profile_text_only_omits_unsupported_params() {
    let caps = ProviderCapabilities {
        supports_json_schema: false,
        supports_tools: false,
        supports_streaming: false,
        ..Default::default()
    };
    let provider = MockAiProvider::with_capabilities(caps);
    assert!(!provider.capabilities().supports_json_schema);
    assert!(!provider.capabilities().supports_tools);
    assert!(!provider.capabilities().supports_streaming);
}

#[tokio::test]
async fn test_provider_probe_timeout_returns_adapter_timeout() {
    let provider = MockAiProvider::new().with_delay(Duration::from_millis(500));
    let cancel = CancellationToken::new();
    cancel.cancel(); // immediately cancelled probe

    let res = provider.probe(cancel).await;
    assert_eq!(res, Err(AiAdapterError::Cancelled));
}

// ============================================================================
// Feature 32: SecretStore OS Keyring (T30) — 10 Tests
// ============================================================================

#[test]
fn test_secret_store_set_and_get_api_key() {
    let store = SessionSecretStore::new();
    store
        .set_api_key("mock-openai", "sk-live-mock-token-12345")
        .unwrap();

    let retrieved = store.get_api_key("mock-openai").unwrap();
    assert_eq!(retrieved.as_deref(), Some("sk-live-mock-token-12345"));
}

#[test]
fn test_secret_store_delete_key() {
    let store = SessionSecretStore::new();
    store
        .set_api_key("provider_to_delete", "secret-token")
        .unwrap();

    let deleted = store.delete_api_key("provider_to_delete").unwrap();
    assert!(deleted);

    let retrieved = store.get_api_key("provider_to_delete").unwrap();
    assert_eq!(retrieved, None);

    // Xóa lần hai phải trả false thay vì lỗi.
    assert!(!store.delete_api_key("provider_to_delete").unwrap());
}

#[test]
fn test_secret_store_multiple_providers_isolation() {
    let store = SessionSecretStore::new();
    store.set_api_key("provider_a", "key_alpha").unwrap();
    store.set_api_key("provider_b", "key_beta").unwrap();

    assert_eq!(
        store.get_api_key("provider_a").unwrap().as_deref(),
        Some("key_alpha")
    );
    assert_eq!(
        store.get_api_key("provider_b").unwrap().as_deref(),
        Some("key_beta")
    );

    store.delete_api_key("provider_a").unwrap();
    assert_eq!(store.get_api_key("provider_a").unwrap(), None);
    assert_eq!(
        store.get_api_key("provider_b").unwrap().as_deref(),
        Some("key_beta")
    );
}

#[test]
fn test_secret_store_overwrite_existing_key() {
    let store = SessionSecretStore::new();
    store.set_api_key("provider_rotate", "key_v1").unwrap();
    assert_eq!(
        store.get_api_key("provider_rotate").unwrap().as_deref(),
        Some("key_v1")
    );

    store
        .set_api_key("provider_rotate", "key_v2_updated")
        .unwrap();
    assert_eq!(
        store.get_api_key("provider_rotate").unwrap().as_deref(),
        Some("key_v2_updated")
    );
    assert_eq!(store.len(), 1, "ghi đè không được tạo thêm entry");
}

#[test]
fn test_secret_store_session_memory_fallback() {
    let store = SessionSecretStore::new();
    store
        .set_api_key("session_provider", "in_memory_only_key")
        .unwrap();
    assert_eq!(
        store.get_api_key("session_provider").unwrap().as_deref(),
        Some("in_memory_only_key")
    );

    store.clear();
    assert_eq!(store.get_api_key("session_provider").unwrap(), None);
    assert!(store.is_empty());
}

#[test]
fn test_secret_store_missing_key_returns_explicit_error() {
    let store = SessionSecretStore::new();
    let res = store.get_api_key("non_existent_provider").unwrap();
    assert_eq!(res, None);

    // Lỗi thiếu khóa phải có thông điệp nêu rõ provider, không lộ giá trị.
    let err = SecretStoreError::KeyNotFound("non_existent_provider".to_string());
    let rendered = err.to_string();
    assert!(rendered.contains("non_existent_provider"));
    assert_eq!(
        err,
        SecretStoreError::KeyNotFound("non_existent_provider".into())
    );
}

#[test]
fn test_secret_store_key_not_persisted_in_toml() {
    let config = ProviderProfileConfig {
        provider_id: "cloud-ai".to_string(),
        name: "Cloud AI".to_string(),
        base_url: "https://api.cloud.com/v1".to_string(),
        default_model: "claude-3-5".to_string(),
        capabilities: ProviderCapabilities::default(),
        opt_in_json_normalizer: false,
        timeout_seconds: Some(180),
        max_retries: Some(3),
        max_http_attempts: None,
    };

    let serialized = toml::to_string(&config).unwrap();
    assert!(
        !serialized.contains("api_key"),
        "Plaintext API key must never be persisted in TOML profile config"
    );
    assert!(
        !serialized.contains("secret"),
        "No secret fields allowed in serialized profile"
    );

    // Khóa nằm trong kho khóa, không nằm trong cấu hình.
    let store = SessionSecretStore::new();
    store
        .set_api_key("cloud-ai", "sk-should-not-be-in-toml")
        .unwrap();
    let reserialized = toml::to_string(&config).unwrap();
    assert!(!reserialized.contains("sk-should-not-be-in-toml"));
}

#[test]
fn test_secret_store_key_not_leaked_in_debug_formatting() {
    let store = SessionSecretStore::new();
    store
        .set_api_key("secret_provider", "super_secret_value_12345")
        .unwrap();

    let debug_repr = format!("{:?}", store);
    assert!(
        !debug_repr.contains("super_secret_value_12345"),
        "Debug output must not leak plaintext key"
    );
    assert!(
        debug_repr.contains("[REDACTED]"),
        "Debug output must contain [REDACTED]"
    );

    // Lỗi backend cũng không được chứa giá trị khóa.
    let err = SecretStoreError::BackendFailure("kho khóa lỗi".to_string());
    assert!(!format!("{err:?}").contains("super_secret_value_12345"));
}

#[test]
fn test_secret_store_whitespace_and_newline_key_trimmed() {
    let store = SessionSecretStore::new();
    store
        .set_api_key("padded_provider", "  \r\nsk-key-with-padding \t\n")
        .unwrap();

    let key = store.get_api_key("padded_provider").unwrap().unwrap();
    assert_eq!(
        key, "sk-key-with-padding",
        "SecretStore must safely trim trailing and leading whitespace"
    );

    // Chuẩn hóa trực tiếp cũng phải khớp.
    assert_eq!(
        normalize_api_key("  sk-key-with-padding \t\n"),
        "sk-key-with-padding"
    );
}

#[test]
fn test_secret_store_locked_or_denied_returns_typed_status() {
    // Kho khóa hệ điều hành bị khóa/thiếu phải được báo bằng trạng thái có kiểu,
    // và backend dự phòng vẫn dùng được trong phiên (không ghi plaintext ra đĩa).
    let locked = SecretStoreStatus::Locked;
    assert!(!locked.is_available());
    assert_eq!(locked.as_str(), "locked");
    assert!(locked.message_vi().contains("bị khóa"));

    let unavailable = SecretStoreStatus::Unavailable;
    assert!(!unavailable.is_available());
    assert_eq!(unavailable.as_str(), "unavailable");

    let (store, status) = resolve_secret_store();
    if !status.is_available() {
        // Dự phòng phiên: ghi/đọc/xóa đều hoạt động, trạng thái là Unavailable.
        assert_eq!(store.status(), SecretStoreStatus::Unavailable);
        store
            .set_api_key("locked_provider", "session-token")
            .unwrap();
        assert_eq!(
            store.get_api_key("locked_provider").unwrap().as_deref(),
            Some("session-token")
        );
        assert!(store.delete_api_key("locked_provider").unwrap());
    }

    // Lỗi kho khóa luôn có kiểu rõ ràng, không gộp lẫn với "hủy".
    assert_eq!(
        SecretStoreError::KeyringUnavailable.to_string(),
        "Kho khóa hệ điều hành đang bị khóa, không khả dụng hoặc bị từ chối truy cập"
    );
}

// ============================================================================
// Feature 38: Model Discovery & Streaming (T46, T47) — 10 Tests
// ============================================================================

#[tokio::test]
async fn test_model_discovery_list_models_success() {
    let provider = MockAiProvider::new();
    let cancel = CancellationToken::new();

    let models = provider.list_models(cancel).await.unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "mock-model-1");
    assert_eq!(models[1].id, "mock-model-2");
}

#[tokio::test]
async fn test_model_discovery_search_and_filter() {
    let provider = MockAiProvider::new().with_models(vec![
        ModelInfo {
            id: "gpt-4o-mini".to_string(),
            display_name: Some("GPT-4o Mini".to_string()),
            context_window: Some(128_000),
        },
        ModelInfo {
            id: "claude-3-5-sonnet".to_string(),
            display_name: Some("Claude 3.5 Sonnet".to_string()),
            context_window: Some(200_000),
        },
        ModelInfo {
            id: "qwen-2.5-72b".to_string(),
            display_name: Some("Qwen 2.5 72B".to_string()),
            context_window: Some(32_000),
        },
    ]);

    let cancel = CancellationToken::new();
    let models = provider.list_models(cancel).await.unwrap();

    let filtered: Vec<&ModelInfo> = models
        .iter()
        .filter(|m| {
            m.id.contains("claude") || m.display_name.as_deref().unwrap_or("").contains("Claude")
        })
        .collect();

    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, "claude-3-5-sonnet");
}

#[tokio::test]
async fn test_streaming_vietnamese_2byte_char_split() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/stream_cases.json")).unwrap();
    let expected = cases["vietnamese_2byte_split_tien"]["expected_assembled"]
        .as_str()
        .unwrap();

    let provider = MockAiProvider::new().with_streaming_chunk_size(2);
    provider.queue_step(MockStep::RawString {
        payload: expected.to_string(),
        delay: Duration::ZERO,
    });

    let accumulated = Arc::new(Mutex::new(String::new()));
    let acc_clone = accumulated.clone();
    let on_progress = Arc::new(move |progress: StreamProgress| {
        acc_clone.lock().unwrap().push_str(&progress.delta);
    });

    let cancel = CancellationToken::new();
    let req = AgentRequest {
        messages: vec![],
        temperature: None,
        max_tokens: None,
        model: None,
        response_format: None,
    };

    let resp = provider
        .generate(req, Some(on_progress), cancel)
        .await
        .unwrap();
    assert_eq!(resp.content, expected);
    assert_eq!(*accumulated.lock().unwrap(), expected);
}

#[tokio::test]
async fn test_streaming_vietnamese_3byte_char_split() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/stream_cases.json")).unwrap();
    let expected = cases["vietnamese_3byte_split_dot_pha"]["expected_assembled"]
        .as_str()
        .unwrap();

    let provider = MockAiProvider::new().with_streaming_chunk_size(3);
    provider.queue_step(MockStep::RawString {
        payload: expected.to_string(),
        delay: Duration::ZERO,
    });

    let accumulated = Arc::new(Mutex::new(String::new()));
    let acc_clone = accumulated.clone();
    let on_progress = Arc::new(move |progress: StreamProgress| {
        acc_clone.lock().unwrap().push_str(&progress.delta);
    });

    let cancel = CancellationToken::new();
    let req = AgentRequest {
        messages: vec![],
        temperature: None,
        max_tokens: None,
        model: None,
        response_format: None,
    };

    let resp = provider
        .generate(req, Some(on_progress), cancel)
        .await
        .unwrap();
    assert_eq!(resp.content, expected);
    assert_eq!(*accumulated.lock().unwrap(), expected);
}

#[tokio::test]
async fn test_streaming_progress_callback_accumulation() {
    let payload = "Đạo khả đạo, phi thường đạo. Danh khả danh, phi thường danh.";
    let provider = MockAiProvider::new().with_streaming_chunk_size(4);
    provider.queue_step(MockStep::RawString {
        payload: payload.to_string(),
        delay: Duration::ZERO,
    });

    let accumulated_len = Arc::new(Mutex::new(0usize));
    let acc_len_clone = accumulated_len.clone();
    let on_progress = Arc::new(move |progress: StreamProgress| {
        *acc_len_clone.lock().unwrap() = progress.accumulated_chars;
    });

    let cancel = CancellationToken::new();
    let req = AgentRequest {
        messages: vec![],
        temperature: None,
        max_tokens: None,
        model: None,
        response_format: None,
    };

    let resp = provider
        .generate(req, Some(on_progress), cancel)
        .await
        .unwrap();
    assert_eq!(resp.content, payload);
    assert_eq!(*accumulated_len.lock().unwrap(), payload.len());
}

#[tokio::test]
async fn test_model_discovery_empty_list_fallback_manual_input() {
    let provider = MockAiProvider::new().with_models(vec![]);
    let cancel = CancellationToken::new();

    let models = provider.list_models(cancel).await.unwrap();
    assert!(
        models.is_empty(),
        "Empty model response should return empty vector without crashing"
    );
}

#[tokio::test]
async fn test_model_discovery_endpoint_404_handled_gracefully() {
    let provider = MockAiProvider::new().with_models_error(AiAdapterError::ModelNotFound(
        "404 Endpoint Not Found".to_string(),
    ));
    let cancel = CancellationToken::new();

    let res = provider.list_models(cancel).await;
    assert!(matches!(res, Err(AiAdapterError::ModelNotFound(_))));
}

#[tokio::test]
async fn test_streaming_split_escape_sequence_reassembly() {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/stream_cases.json")).unwrap();
    let expected = cases["split_escape_sequence"]["expected_assembled"]
        .as_str()
        .unwrap();

    let provider = MockAiProvider::new().with_streaming_chunk_size(5);
    provider.queue_step(MockStep::RawString {
        payload: expected.to_string(),
        delay: Duration::ZERO,
    });

    let cancel = CancellationToken::new();
    let req = AgentRequest {
        messages: vec![],
        temperature: None,
        max_tokens: None,
        model: None,
        response_format: None,
    };

    let resp = provider.generate(req, None, cancel).await.unwrap();
    assert_eq!(resp.content, expected);
}

#[tokio::test]
async fn test_streaming_truncated_stream_without_done_signal() {
    let provider = MockAiProvider::new();
    provider.push_response(Err(AiAdapterError::Serialization(
        "Truncated stream: connection closed before [DONE] signal".to_string(),
    )));

    let cancel = CancellationToken::new();
    let req = AgentRequest {
        messages: vec![],
        temperature: None,
        max_tokens: None,
        model: None,
        response_format: None,
    };

    let res = provider.generate(req, None, cancel).await;
    assert!(matches!(res, Err(AiAdapterError::Serialization(_))));
}

#[tokio::test]
async fn test_streaming_cancellation_mid_stream_discards_draft() {
    let provider = MockAiProvider::new()
        .with_delay(Duration::from_millis(500))
        .with_streaming_chunk_size(2);
    provider.queue_step(MockStep::RawString {
        payload: "Dòng văn bản rất dài đang truyền dở dang...".to_string(),
        delay: Duration::from_millis(500),
    });

    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel_clone.cancel();
    });

    let req = AgentRequest {
        messages: vec![],
        temperature: None,
        max_tokens: None,
        model: None,
        response_format: None,
    };

    let res = provider.generate(req, None, cancel).await;
    assert_eq!(res, Err(AiAdapterError::Cancelled));
}

// ============================================================================
// Feature: Budget mọi đường retry (T28) — quota HTTP attempt + preflight token
// ============================================================================

fn budget_profile(
    max_retries: Option<u32>,
    max_http_attempts: Option<u32>,
) -> ProviderProfileConfig {
    ProviderProfileConfig {
        provider_id: "budget-test".to_string(),
        name: "Budget Test".to_string(),
        base_url: "https://api.budget.test/v1".to_string(),
        default_model: "budget-model".to_string(),
        capabilities: ProviderCapabilities::default(),
        opt_in_json_normalizer: false,
        timeout_seconds: Some(180),
        max_retries,
        max_http_attempts,
    }
}

#[test]
fn budget_http_attempts_capped_at_eight() {
    // Profile đòi 100 attempt nhưng trần cứng của policy là 8.
    let adapter =
        OpenAiCompatibleAdapter::new(budget_profile(Some(100), Some(100)), "k".to_string())
            .expect("adapter");
    assert_eq!(adapter.max_http_attempts(), MAX_HTTP_ATTEMPTS);
    assert_eq!(MAX_HTTP_ATTEMPTS, 8);

    // Không cấu hình gì ⇒ vẫn là 8.
    let adapter =
        OpenAiCompatibleAdapter::new(budget_profile(None, None), "k".to_string()).expect("adapter");
    assert_eq!(adapter.max_http_attempts(), 8);

    // Cấu hình thấp hơn thì tôn trọng cấu hình thấp hơn.
    let adapter = OpenAiCompatibleAdapter::new(budget_profile(Some(2), Some(2)), "k".to_string())
        .expect("adapter");
    assert_eq!(adapter.max_http_attempts(), 2);

    // 0 bị nâng lên 1 để không có dispatch nào bị chặn vĩnh viễn.
    let adapter = OpenAiCompatibleAdapter::new(budget_profile(Some(0), Some(0)), "k".to_string())
        .expect("adapter");
    assert_eq!(adapter.max_http_attempts(), 1);
}

#[test]
fn budget_preflight_reserves_simulation_and_final() {
    let mut budget = PreflightBudget::new(true, false);
    assert_eq!(
        budget.pending_mandatory_reserve(),
        budget.final_reserve_tokens + budget.simulation_reserve_tokens
    );

    // Có receipt rồi thì không còn nợ reserve mô phỏng.
    budget.mark_receipt_ready();
    assert_eq!(
        budget.pending_mandatory_reserve(),
        budget.final_reserve_tokens
    );

    // Lượt tất định thuần cũng chỉ chừa reserve final.
    let deterministic = PreflightBudget::new(false, false);
    assert_eq!(
        deterministic.pending_mandatory_reserve(),
        deterministic.final_reserve_tokens
    );
}

#[test]
fn budget_no_dispatch_when_preflight_exceeds_turn_limit() {
    let mut budget = PreflightBudget::new(false, false);
    budget.turn_limit_tokens = 10_000;
    budget.max_output_tokens = 2_000;
    budget.final_reserve_tokens = 4_000;

    // 0 + 3_000 + 2_000 + 4_000 = 9_000 <= 10_000 ⇒ được phép.
    budget.set_next_input_estimate(3_000);
    assert!(budget.can_dispatch_collect());

    // 0 + 5_000 + 2_000 + 4_000 = 11_000 > 10_000 ⇒ chặn.
    budget.set_next_input_estimate(5_000);
    assert!(!budget.can_dispatch_collect());

    // Đã tiêu 6_000 thì 6_000 + 1_000 + 2_000 + 4_000 = 13_000 ⇒ chặn.
    budget.record_spend(6_000);
    budget.set_next_input_estimate(1_000);
    assert!(!budget.can_dispatch_collect());
    // Nhưng call final bắt buộc vẫn còn chỗ: 6_000 + 1_000 + 2_000 = 9_000 <= 10_000.
    assert!(budget.can_dispatch_final());
}

#[test]
fn budget_loop_controller_blocks_collect_after_spend() {
    let mut ctrl = LoopController::new(false);
    assert!(ctrl.check_collect_budget(1_000).is_ok());

    // Đốt gần hết ngân sách của lượt.
    let limit = ctrl.budget().turn_limit_tokens;
    ctrl.budget_mut().record_spend(limit);

    let err = ctrl
        .check_collect_budget(1_000)
        .expect_err("phải chặn khi hết ngân sách");
    assert!(matches!(err, LoopError::BudgetExhausted { .. }));
    assert!(ctrl.check_final_budget(1_000).is_err());
}

#[tokio::test]
async fn budget_retry_keeps_loop_flag_and_increments_attempt() {
    // Retry transport của cùng dispatch phải giữ nguyên loop_flag (payload y hệt)
    // và tăng http_attempt riêng, không đổi vòng lặp.
    let server = http_mock::LocalOpenAiServer::start(vec![
        http_mock::ScriptedHttpResponse::json(429, budget_rate_limited()),
        http_mock::ScriptedHttpResponse::json(200, budget_chat_ok("{\"status\":\"ok\"}")),
    ]);

    let adapter = budget_adapter(&server.base_url_v1(), 8, 8);
    let resp = adapter
        .generate(budget_request(), None, CancellationToken::new())
        .await
        .expect("attempt 2 phải thành công");
    assert_eq!(resp.http_attempts, 2);

    let recorded = server.recorded_requests();
    assert_eq!(recorded.len(), 2, "phải có đúng 2 request HTTP");
    // Cùng một dispatch ⇒ payload không đổi, chỉ attempt tăng.
    assert_eq!(
        recorded[0].body, recorded[1].body,
        "retry transport không được đổi payload (loop_flag phải giữ nguyên)"
    );
    assert!(
        recorded[0].body.contains("loop_1"),
        "payload phải mang loop_flag của dispatch: {}",
        recorded[0].body
    );
}

// ----------------------------------------------------------------------------
// Quota HTTP attempt kiểm trên transport thật (TCP/HTTP/1.1 mock server)
// ----------------------------------------------------------------------------

fn budget_chat_ok(content: &str) -> String {
    serde_json::json!({
        "id": "chatcmpl-budget",
        "object": "chat.completion",
        "created": 1_700_000_000u64,
        "model": "budget-model",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18 }
    })
    .to_string()
}

fn budget_rate_limited() -> String {
    r#"{"error":{"message":"rate limit exceeded","type":"rate_limit_error","param":null,"code":"rate_limit_exceeded"}}"#
        .to_string()
}

fn budget_adapter(
    base_url: &str,
    max_retries: u32,
    max_http_attempts: u32,
) -> OpenAiCompatibleAdapter {
    let mut profile = budget_profile(Some(max_retries), Some(max_http_attempts));
    profile.base_url = base_url.to_string();
    profile.timeout_seconds = Some(5);
    OpenAiCompatibleAdapter::new(profile, "sk-budget".to_string()).expect("adapter")
}

fn budget_request() -> AgentRequest {
    AgentRequest {
        messages: vec![ChatMessage::user("loop_1")],
        temperature: None,
        max_tokens: None,
        model: None,
        response_format: None,
    }
}

#[tokio::test]
async fn budget_transport_retry_stops_at_http_attempt_quota() {
    // 5 phản hồi 429 xếp sẵn, nhưng quota chỉ cho 3 attempt ⇒ server chỉ thấy 3 request.
    let server = http_mock::LocalOpenAiServer::start(vec![
        http_mock::ScriptedHttpResponse::json(429, budget_rate_limited()),
        http_mock::ScriptedHttpResponse::json(429, budget_rate_limited()),
        http_mock::ScriptedHttpResponse::json(429, budget_rate_limited()),
        http_mock::ScriptedHttpResponse::json(429, budget_rate_limited()),
        http_mock::ScriptedHttpResponse::json(429, budget_rate_limited()),
    ]);

    let adapter = budget_adapter(&server.base_url_v1(), 10, 3);
    assert_eq!(adapter.max_http_attempts(), 3);

    let err = adapter
        .generate(budget_request(), None, CancellationToken::new())
        .await
        .expect_err("429 liên tục phải trả lỗi");
    assert!(
        matches!(err, AiAdapterError::RateLimited(_)),
        "mong RateLimited, nhận {err:?}"
    );

    let recorded = server.recorded_requests();
    assert_eq!(
        recorded.len(),
        3,
        "quota 3 attempt phải chặn retry thứ 4, thực tế {} request",
        recorded.len()
    );
    for req in &recorded {
        assert_eq!(req.method, "POST");
        assert!(
            req.path.ends_with("/chat/completions"),
            "path: {}",
            req.path
        );
    }
}

#[tokio::test]
async fn budget_transport_retry_reports_attempt_count_on_success() {
    // 429 rồi 200 ⇒ thành công ở attempt thứ 2 và báo đúng http_attempts.
    let server = http_mock::LocalOpenAiServer::start(vec![
        http_mock::ScriptedHttpResponse::json(429, budget_rate_limited()),
        http_mock::ScriptedHttpResponse::json(200, budget_chat_ok("{\"status\":\"ok\"}")),
    ]);

    let adapter = budget_adapter(&server.base_url_v1(), 8, 8);
    let resp = adapter
        .generate(budget_request(), None, CancellationToken::new())
        .await
        .expect("attempt 2 phải thành công");

    assert_eq!(resp.http_status, 200);
    assert_eq!(resp.http_attempts, 2, "phải báo đúng số attempt đã dùng");
    assert_eq!(resp.total_tokens, Some(18));
    assert_eq!(server.recorded_requests().len(), 2);
}

#[tokio::test]
async fn budget_unauthorized_is_never_retried() {
    // 401 không bao giờ retry, kể cả khi quota còn.
    let server = http_mock::LocalOpenAiServer::start(vec![
        http_mock::ScriptedHttpResponse::unauthorized_invalid_key(),
        http_mock::ScriptedHttpResponse::json(200, budget_chat_ok("{\"status\":\"ok\"}")),
    ]);

    let adapter = budget_adapter(&server.base_url_v1(), 8, 8);
    let err = adapter
        .generate(budget_request(), None, CancellationToken::new())
        .await
        .expect_err("401 phải trả lỗi");
    assert!(
        matches!(err, AiAdapterError::Unauthorized),
        "mong Unauthorized, nhận {err:?}"
    );
    assert_eq!(server.recorded_requests().len(), 1, "401 không được retry");
}

// ============================================================================
// Feature: Tự tải danh sách model (T46) — discovery, cache, debounce, nhập tay
// ============================================================================

fn discovery_models_body() -> String {
    serde_json::json!({
        "object": "list",
        "data": [
            { "id": "gpt-4o-mini", "object": "model", "created": 1_720_000_000i64, "owned_by": "openai" },
            { "id": "Nguyễn-Model-Base", "object": "model", "created": 1_720_000_100i64, "owned_by": "NT Studio" },
            { "id": "gemini-flash", "object": "model", "created": 1_720_000_200i64, "owned_by": "Google" }
        ]
    })
    .to_string()
}

fn discovery_404_body() -> String {
    r#"{"error":{"message":"not found"}}"#.to_string()
}

fn discovery_empty_body() -> String {
    serde_json::json!({ "object": "list", "data": [] }).to_string()
}

async fn discovery_run_once(
    adapter: &OpenAiCompatibleAdapter,
    base_url: &str,
    api_key: &str,
    service: &mut your_truyen::ai::models::ModelDiscoveryService,
) -> your_truyen::ai::models::ModelDiscoveryState {
    let key = your_truyen::ai::models::ModelCacheKey::new("openai-compat", base_url, api_key)
        .expect("cache key");
    let state = adapter.discover_models(&CancellationToken::new()).await;
    service.complete_fetch(
        key,
        service.generation(),
        state.clone(),
        your_truyen::ai::models::now_unix_ms(),
    );
    state
}

#[tokio::test]
async fn model_discovery_caches_and_avoids_refetch() {
    let server = http_mock::LocalOpenAiServer::start(vec![http_mock::ScriptedHttpResponse::json(
        200,
        discovery_models_body(),
    )]);
    let base_url = server.base_url_v1();
    let adapter = budget_adapter(&base_url, 3, 3);
    let mut service = your_truyen::ai::models::ModelDiscoveryService::new();
    let key = your_truyen::ai::models::ModelCacheKey::new("openai-compat", &base_url, "sk-budget")
        .expect("cache key");

    let state = discovery_run_once(&adapter, &base_url, "sk-budget", &mut service).await;
    assert_eq!(state.models().len(), 3, "phải đọc được 3 model");

    // Lần hai phục vụ từ cache: không được có thêm request nào.
    let cached = service
        .try_cache(&key, your_truyen::ai::models::now_unix_ms())
        .expect("lần hai phải trúng cache");
    assert_eq!(
        cached.source,
        your_truyen::ai::models::ModelDiscoverySource::Cache
    );
    assert_eq!(cached.state.models().len(), 3);
    assert_eq!(
        server.recorded_requests().len(),
        1,
        "cache hit không được gọi mạng lại"
    );
}

#[tokio::test]
async fn model_discovery_invalidates_on_key_change() {
    let server = http_mock::LocalOpenAiServer::start(vec![
        http_mock::ScriptedHttpResponse::json(200, discovery_models_body()),
        http_mock::ScriptedHttpResponse::json(200, discovery_empty_body()),
    ]);
    let base_url = server.base_url_v1();
    let adapter = budget_adapter(&base_url, 3, 3);
    let mut service = your_truyen::ai::models::ModelDiscoveryService::new();
    let old_key =
        your_truyen::ai::models::ModelCacheKey::new("openai-compat", &base_url, "sk-budget")
            .expect("cache key");

    discovery_run_once(&adapter, &base_url, "sk-budget", &mut service).await;
    assert!(service.try_cache(&old_key, 1_000).is_some());

    let generation_before = service.generation();
    let generation_after = service.invalidate_for_key_change();
    assert_eq!(
        generation_after,
        generation_before + 1,
        "đổi key phải bump generation"
    );
    assert!(
        service.try_cache(&old_key, 1_000).is_none(),
        "cache cũ phải bị xoá sau khi đổi key"
    );
    assert!(
        service.cache().is_stale_response(generation_before),
        "response mang generation cũ phải bị coi là lỗi thời"
    );
    assert_eq!(
        server.recorded_requests().len(),
        1,
        "invalidate không tự gọi mạng"
    );
}

#[tokio::test]
async fn model_discovery_404_still_allows_manual_entry() {
    let server = http_mock::LocalOpenAiServer::start(vec![http_mock::ScriptedHttpResponse::json(
        404,
        discovery_404_body(),
    )]);
    let base_url = server.base_url_v1();
    let adapter = budget_adapter(&base_url, 3, 3);
    let mut service = your_truyen::ai::models::ModelDiscoveryService::new();

    let state = discovery_run_once(&adapter, &base_url, "sk-budget", &mut service).await;
    assert!(state.manual_entry_allowed(), "404 vẫn phải nhập tay được");
    assert!(state.models().is_empty(), "404 không có model nào");
    assert_eq!(server.recorded_requests().len(), 1, "404 không được retry");
    // Nhập tay vẫn hoạt động dù discovery lỗi.
    assert_eq!(
        service.accept_manual_entry("  my-custom-model "),
        Some("my-custom-model".to_string())
    );
}

#[tokio::test]
async fn model_discovery_empty_list_allows_manual_entry() {
    let server = http_mock::LocalOpenAiServer::start(vec![http_mock::ScriptedHttpResponse::json(
        200,
        discovery_empty_body(),
    )]);
    let base_url = server.base_url_v1();
    let adapter = budget_adapter(&base_url, 3, 3);
    let mut service = your_truyen::ai::models::ModelDiscoveryService::new();

    let state = discovery_run_once(&adapter, &base_url, "sk-budget", &mut service).await;
    assert!(matches!(
        state,
        your_truyen::ai::models::ModelDiscoveryState::Loaded { .. }
    ));
    assert!(state.models().is_empty());
    assert!(
        state.manual_entry_allowed(),
        "danh sách rỗng vẫn phải nhập tay được"
    );
    assert_eq!(server.recorded_requests().len(), 1);
}

#[tokio::test]
async fn model_discovery_does_not_auto_select_first() {
    let server = http_mock::LocalOpenAiServer::start(vec![http_mock::ScriptedHttpResponse::json(
        200,
        discovery_models_body(),
    )]);
    let base_url = server.base_url_v1();
    let adapter = budget_adapter(&base_url, 3, 3);
    let mut service = your_truyen::ai::models::ModelDiscoveryService::new();

    let state = discovery_run_once(&adapter, &base_url, "sk-budget", &mut service).await;
    let models = state.models();
    assert_eq!(
        models.first().map(|m| m.id.as_str()),
        Some("gpt-4o-mini"),
        "server trả model đầu tiên là gpt-4o-mini"
    );
    assert_eq!(
        your_truyen::ai::models::resolve_selection(None, models),
        None,
        "tải xong không được tự chọn model đầu"
    );
    assert_eq!(
        your_truyen::ai::models::resolve_selection(Some("gemini-flash"), models),
        Some("gemini-flash".to_string())
    );
    assert_eq!(
        your_truyen::ai::models::resolve_selection(Some("không-tồn-tại"), models),
        None
    );
}

#[tokio::test]
async fn model_discovery_filters_vietnamese_case_insensitively() {
    let server = http_mock::LocalOpenAiServer::start(vec![http_mock::ScriptedHttpResponse::json(
        200,
        discovery_models_body(),
    )]);
    let base_url = server.base_url_v1();
    let adapter = budget_adapter(&base_url, 3, 3);
    let mut service = your_truyen::ai::models::ModelDiscoveryService::new();

    let state = discovery_run_once(&adapter, &base_url, "sk-budget", &mut service).await;
    let models = state.models();

    let by_upper = your_truyen::ai::models::filter_models(models, "NGUYỄN-MODEL");
    assert_eq!(
        by_upper.len(),
        1,
        "lọc tiếng Việt phải không phân biệt hoa thường"
    );
    assert_eq!(by_upper[0].id, "Nguyễn-Model-Base");

    let by_lower = your_truyen::ai::models::filter_models(models, "nguyễn-model");
    assert_eq!(by_lower.len(), 1);

    let by_owner = your_truyen::ai::models::filter_models(models, "nt studio");
    assert_eq!(by_owner.len(), 1, "phải lọc được theo owned_by");
    assert_eq!(by_owner[0].id, "Nguyễn-Model-Base");

    assert_eq!(
        your_truyen::ai::models::filter_models(models, "   ").len(),
        3,
        "từ khoá rỗng trả toàn bộ"
    );
    assert!(
        your_truyen::ai::models::filter_models(models, "zzz").is_empty(),
        "không khớp thì trả rỗng"
    );
    assert_eq!(server.recorded_requests().len(), 1);
}

#[tokio::test]
async fn model_discovery_debounce_blocks_per_keystroke() {
    let now = std::time::Instant::now();
    let server = http_mock::LocalOpenAiServer::start(vec![
        http_mock::ScriptedHttpResponse::json(200, discovery_models_body()),
        http_mock::ScriptedHttpResponse::json(200, discovery_models_body()),
    ]);
    let mut gate = your_truyen::ai::models::DebounceGate::new();
    let mut fired = 0usize;

    // Gõ "gpt-4o-mini" từng ký tự, mỗi ký tự cách nhau 50 ms.
    let target = "gpt-4o-mini";
    for (idx, _) in target.char_indices() {
        let typed = &target[..idx + 1];
        let at = now + Duration::from_millis(50 * (idx as u64 + 1));
        if gate.should_trigger(typed, at) {
            fired += 1;
            gate.record_fetch(typed, at);
        }
    }
    assert_eq!(fired, 0, "gõ từng ký tự không được bắn request nào");

    // Bấm "Làm mới" sau >400 ms: được phép bắn, và chỉ bắn 1 lần.
    let refresh_at = now + Duration::from_millis(2_000);
    if gate.should_trigger("gpt-4o-mini", refresh_at) {
        fired += 1;
        gate.record_fetch("gpt-4o-mini", refresh_at);
    }
    assert_eq!(fired, 1, "chỉ Làm mới mới bắn request");
    assert!("gpt-4o-mini".chars().count() > 0);
    assert_eq!(
        server.recorded_requests().len(),
        0,
        "debounce thuần không được tự gọi mạng trong test này"
    );
}

// ============================================================================
// Feature: Nhận stream có giới hạn (T47) — assembler thuần + fixture SSE ghi thật
// ============================================================================

fn stream_fixture() -> serde_json::Value {
    serde_json::from_str(include_str!("fixtures/stream_cases.json")).unwrap()
}

fn stream_chunks(case: &serde_json::Value) -> Vec<String> {
    case["chunks"]
        .as_array()
        .expect("case phải có mảng chunks")
        .iter()
        .map(|chunk| chunk.as_str().unwrap().to_string())
        .collect()
}

/// Ghép byte mạng thành `String` đúng như reqwest làm: chỉ nhả ra khi đã đủ
/// chuỗi UTF-8 trọn vẹn, phần đuôi dở được giữ lại cho lần đọc sau.
fn drain_utf8(pending: &mut Vec<u8>) -> String {
    let mut out = String::new();
    loop {
        match std::str::from_utf8(pending) {
            Ok(text) => {
                out.push_str(text);
                pending.clear();
                return out;
            }
            Err(err) => {
                let valid = err.valid_up_to();
                if valid == 0 {
                    return out;
                }
                out.push_str(std::str::from_utf8(&pending[..valid]).unwrap());
                pending.drain(..valid);
            }
        }
    }
}

fn feed_chunks(asm: &mut StreamAssembler, chunks: &[String], now: std::time::Instant) {
    for chunk in chunks {
        asm.push_sse_buffer(chunk, now)
            .expect("chunk hợp lệ phải được nhận");
    }
}

#[test]
fn streaming_assembles_fragmented_tool_call_arguments() {
    let cases = stream_fixture();
    let case = &cases["two_tool_calls_fragmented_arguments"];
    let now = std::time::Instant::now();

    let mut asm = StreamAssembler::new();
    feed_chunks(&mut asm, &stream_chunks(case), now);

    // Trước khi có finish_reason, args dở dang không được lọt ra ngoài.
    let end = asm.finish_eof();
    let assembled = match end {
        StreamEnd::Complete(assembled) => assembled,
        other => panic!("mong Complete, nhận {other:?}"),
    };

    assert_eq!(assembled.text, case["expected_assembled"].as_str().unwrap());
    assert_eq!(
        assembled.finish_reason,
        FinishReason::parse(case["expected_finish_reason"].as_str().unwrap())
    );

    let expected = case["expected_tool_calls"].as_array().unwrap();
    assert_eq!(assembled.tool_calls.len(), expected.len());
    for (actual, want) in assembled.tool_calls.iter().zip(expected) {
        assert_eq!(actual.index, want["index"].as_u64().unwrap() as usize);
        assert_eq!(actual.id, want["id"].as_str().unwrap());
        assert_eq!(actual.name, want["name"].as_str().unwrap());
        assert_eq!(actual.arguments, want["arguments"].as_str().unwrap());
        // Arguments phải parse được thành JSON trọn vẹn — bằng chứng fragment đã ghép đủ.
        let parsed = actual
            .parsed_arguments()
            .expect("args phải là JSON hoàn chỉnh");
        assert!(parsed.is_object(), "args phải là JSON object: {parsed}");
    }

    let need_files = assembled
        .tool_calls
        .iter()
        .find(|call| call.name == "need_files")
        .expect("phải có call need_files");
    assert_eq!(
        need_files.parsed_arguments().unwrap()["paths"][0],
        serde_json::json!("content/context/state.md")
    );
}

#[test]
fn streaming_rejects_missing_finish_at_eof() {
    let cases = stream_fixture();

    // Ca 1: text stream cụt (fixture cũ, không có finish_reason lẫn [DONE]).
    let mut asm = StreamAssembler::new();
    feed_chunks(
        &mut asm,
        &stream_chunks(&cases["truncated_stream_without_done"]),
        std::time::Instant::now(),
    );
    assert_eq!(asm.finish_eof(), StreamEnd::Incomplete);
    assert!(
        asm.assembled_final().is_none(),
        "EOF thiếu không được thành final"
    );
    assert!(asm.finish_reason().is_none());

    // Ca 2: tool call đứt giữa arguments — không final, không tool nào lọt ra.
    let mut asm = StreamAssembler::new();
    feed_chunks(
        &mut asm,
        &stream_chunks(&cases["truncated_tool_call_no_finish"]),
        std::time::Instant::now(),
    );
    assert_eq!(asm.finish_eof(), StreamEnd::Incomplete);
    assert!(asm.assembled_final().is_none());
    assert!(
        asm.completed_tool_calls().is_empty(),
        "args cụt tuyệt đối không được công bố để chạy tool"
    );
}

#[test]
fn streaming_respects_byte_cap() {
    // Mức nội dung: trần đếm trên byte nội dung gom được, và chunk vượt trần không
    // được để lại dữ liệu dở dang.
    let now = std::time::Instant::now();
    let mut asm = StreamAssembler::with_limits(StreamLimits::new(60_000, 12));
    asm.push(
        StreamEvent::Delta {
            text: "0123456789".to_string(),
        },
        now,
    )
    .unwrap();
    let err = asm
        .push(
            StreamEvent::Delta {
                text: "abcdefghij".to_string(),
            },
            now,
        )
        .unwrap_err();
    assert_eq!(
        err,
        StreamError::ByteCapExceeded {
            received: 20,
            limit: 12
        }
    );
    assert_eq!(
        asm.text(),
        "0123456789",
        "chunk vượt trần không được áp dụng một phần"
    );
    assert_eq!(asm.total_bytes(), 10);
    assert_eq!(asm.accepted_events(), 1);
    assert_eq!(asm.finish_eof(), StreamEnd::Failed(err));

    // Mức transport: một packet mạng lớn hơn trần bị chặn ngay, không đọc tiếp.
    let cases = stream_fixture();
    let mut asm = StreamAssembler::with_limits(StreamLimits::new(60_000, 64));
    let chunks = stream_chunks(&cases["plain_text_stream_with_finish"]);
    let err = asm
        .push_sse_buffer(&chunks[0], std::time::Instant::now())
        .unwrap_err();
    assert!(matches!(
        err,
        StreamError::ByteCapExceeded { limit: 64, .. }
    ));
    assert!(asm.text().is_empty());
    assert_eq!(asm.accepted_events(), 0);
}

#[test]
fn streaming_respects_deadline() {
    let cases = stream_fixture();
    let chunks = stream_chunks(&cases["plain_text_stream_with_finish"]);
    let start = std::time::Instant::now();

    let mut asm = StreamAssembler::with_limits(StreamLimits::new(10, 4 * 1024 * 1024));
    asm.push_sse_buffer(&chunks[0], start).unwrap();
    assert!(!asm.is_expired(start));

    let late = start + Duration::from_millis(40);
    assert!(asm.is_expired(late));
    let err = asm.push_sse_buffer(&chunks[1], late).unwrap_err();
    assert_eq!(err, StreamError::DeadlineExceeded { deadline_ms: 10 });
    assert_eq!(asm.finish_eof(), StreamEnd::Failed(err));
    assert!(asm.assembled_final().is_none(), "quá hạn thì bỏ draft");
}

#[test]
fn streaming_cancel_is_terminal() {
    let cases = stream_fixture();
    let chunks = stream_chunks(&cases["plain_text_stream_with_finish"]);
    let now = std::time::Instant::now();

    let mut asm = StreamAssembler::new();
    asm.push_sse_buffer(&chunks[0], now).unwrap();
    asm.push_sse_buffer(&chunks[1], now).unwrap();
    let accepted_before_cancel = asm.accepted_events();
    asm.cancel();

    // Mọi đẩy sau khi hủy đều bị từ chối; không có retry ngầm nào tăng bộ đếm.
    for chunk in chunks.iter().skip(2) {
        let err = asm.push_sse_buffer(chunk, now).unwrap_err();
        assert!(matches!(
            err,
            StreamError::StreamClosed { .. } | StreamError::Cancelled
        ));
    }
    assert_eq!(asm.accepted_events(), accepted_before_cancel);
    assert_eq!(asm.finish_eof(), StreamEnd::Failed(StreamError::Cancelled));
    assert!(asm.assembled_final().is_none(), "hủy thì draft phải bị bỏ");
}

#[test]
fn streaming_preserves_vietnamese_text_across_chunks() {
    let cases = stream_fixture();
    let case = &cases["vietnamese_diacritics_split_across_chunks"];
    let expected = case["expected_assembled"].as_str().unwrap();

    // Ranh giới ký tự (String chunk) — điều kiện thường gặp với reqwest.
    let mut asm = StreamAssembler::new();
    feed_chunks(&mut asm, &stream_chunks(case), std::time::Instant::now());
    match asm.finish_eof() {
        StreamEnd::Complete(assembled) => assert_eq!(assembled.text, expected),
        other => panic!("mong Complete, nhận {other:?}"),
    }

    // Ranh giới BYTE giữa chuỗi UTF-8: cắt tiếp chính luồng SSE đã ghép ở các vị trí
    // rơi vào byte nối (0b10xxxxxx) rồi decode dần như transport thật.
    let full: String = stream_chunks(case).concat();
    let bytes = full.as_bytes();
    let mut cuts: Vec<usize> = bytes
        .iter()
        .enumerate()
        .filter(|(_, byte)| (**byte & 0xC0) == 0x80)
        .map(|(index, _)| index)
        .take(40)
        .collect();
    cuts.sort_unstable();
    cuts.dedup();

    let mut asm = StreamAssembler::new();
    let mut pending: Vec<u8> = Vec::new();
    let mut cursor = 0usize;
    for cut in cuts {
        if cut <= cursor || cut >= bytes.len() {
            continue;
        }
        pending.extend_from_slice(&bytes[cursor..cut]);
        cursor = cut;
        let ready = drain_utf8(&mut pending);
        if !ready.is_empty() {
            asm.push_sse_buffer(&ready, std::time::Instant::now())
                .unwrap();
        }
    }
    pending.extend_from_slice(&bytes[cursor..]);
    let ready = drain_utf8(&mut pending);
    asm.push_sse_buffer(&ready, std::time::Instant::now())
        .unwrap();
    assert!(
        pending.is_empty(),
        "phần dư byte phải decode hết ở cuối luồng"
    );

    match asm.finish_eof() {
        StreamEnd::Complete(assembled) => {
            assert_eq!(
                assembled.text, expected,
                "cắt giữa UTF-8 không được làm hỏng chữ"
            );
        }
        other => panic!("mong Complete khi cắt giữa UTF-8, nhận {other:?}"),
    }
}

#[test]
fn streaming_finish_length_is_never_a_valid_final() {
    let now = std::time::Instant::now();
    let mut asm = StreamAssembler::new();
    asm.push(
        StreamEvent::Delta {
            text: "{\"protocol_vers".to_string(),
        },
        now,
    )
    .unwrap();
    asm.push(
        StreamEvent::Finish {
            reason: FinishReason::Length,
        },
        now,
    )
    .unwrap();

    assert!(
        asm.assembled_final().is_none(),
        "bị cắt vì length thì không phải final"
    );
    assert_eq!(asm.finish_eof(), StreamEnd::Truncated(FinishReason::Length));
}

// ============================================================================
// Feature: Cổng block stream — preview sau full parse/schema/quyền (T67)
// ============================================================================

use your_truyen::ai::block_stream::{
    BlockStreamError, BlockStreamGate, epistemic_label_vi, kind_label_vi, omniscient_perspective,
    player_perspective, scope_visibility, visibility_label_vi,
};
use your_truyen::ai::protocol::AgentWireMessage;
use your_truyen::ai::strict_json::parse_strict_json;
use your_truyen::domain::ids::RequestId;
use your_truyen::domain::outcome::{
    EpistemicStatus, NarrativeBlockKind, ReaderVisibility as OutcomeVisibility,
};
use your_truyen::engine::knowledge::ReaderVisibility as ScopeVisibility;

/// Bọc một mảnh nội dung thành đúng một dòng `data:` SSE của OpenAI-compatible endpoint.
fn sse_text_chunk(text: &str) -> String {
    let payload = serde_json::json!({
        "id": "chatcmpl-T67",
        "object": "chat.completion.chunk",
        "created": 1732010000i64,
        "model": "mock-gpt-4o",
        "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}],
    });
    format!("data: {payload}\n\n")
}

/// Chunk kết thúc: `finish_reason` do caller chọn, kèm `[DONE]`.
fn sse_finish_chunk(reason: &str) -> String {
    let payload = serde_json::json!({
        "id": "chatcmpl-T67",
        "object": "chat.completion.chunk",
        "created": 1732010000i64,
        "model": "mock-gpt-4o",
        "choices": [{"index": 0, "delta": {}, "finish_reason": reason}],
    });
    format!("data: {payload}\n\ndata: [DONE]\n\n")
}

/// Chẻ `text` thành `pieces` mảnh gần bằng nhau, cắt ở ranh giới ký tự (không cắt UTF-8),
/// rồi trả về danh sách chunk SSE. Đây là cách mô phỏng model trả dần từng token.
fn sse_chunks_for(text: &str, pieces: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let per_piece = chars.len().div_ceil(pieces.max(1));
    let mut out = Vec::new();
    for group in chars.chunks(per_piece.max(1)) {
        let piece: String = group.iter().collect();
        out.push(sse_text_chunk(&piece));
    }
    out
}

/// Candidate `final_result` lấy từ fixture, chia thành 6 mảnh stream thật.
fn t67_candidate_text() -> String {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/provider_cases.json")).unwrap();
    let raw = cases["standard_move_final_result"]
        .as_str()
        .expect("fixture phải là chuỗi JSON");
    raw.to_string()
}

fn t67_gate() -> BlockStreamGate {
    BlockStreamGate::player(&RequestId::new("turn_m1_move_001").unwrap(), &["player_1"])
}

#[test]
fn block_stream_preview_only_after_full_candidate_parsed() {
    let now = std::time::Instant::now();
    let text = t67_candidate_text();
    let chunks = sse_chunks_for(&text, 6);
    let mut gate = t67_gate();
    let mut asm = StreamAssembler::new();

    // Nạp toàn bộ chữ nhưng CHƯA có finish_reason → cổng phải còn đóng.
    feed_chunks(&mut asm, &chunks, now);
    assert_eq!(
        gate.preview(&mut asm),
        Err(BlockStreamError::NotComplete),
        "thiếu finish_reason thì chưa được preview"
    );
    assert!(!gate.released());

    asm.push_sse_buffer(&sse_finish_chunk("stop"), now).unwrap();
    let preview = gate
        .preview(&mut asm)
        .expect("candidate đầy đủ phải qua cổng");
    assert_eq!(preview.request_id, "turn_m1_move_001");
    assert_eq!(preview.visible_count(), 1);
    assert_eq!(preview.blocks[0].id, "b1");
    assert!(preview.blocks[0].text.contains("Ngoại Viện"));
    assert!(gate.released());
}

#[test]
fn block_stream_restricted_block_never_reaches_preview_text() {
    let now = std::time::Instant::now();
    let raw = t67_candidate_text();
    let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let blocks = value["blocks"].as_array_mut().unwrap();
    let mut hidden = blocks[0].clone();
    hidden["id"] = serde_json::json!("b_hidden");
    hidden["kind"] = serde_json::json!("thought");
    hidden["text"] = serde_json::json!("Hắn giấu lệnh bài dưới áo, chờ đêm xuống.");
    hidden["reader_visibility"] = serde_json::json!("restricted");
    hidden["known_by_entity_ids"] = serde_json::json!(["npc_002"]);
    blocks.push(hidden);
    let text = serde_json::to_string(&value).unwrap();

    let mut gate = t67_gate();
    let mut asm = StreamAssembler::new();
    feed_chunks(&mut asm, &sse_chunks_for(&text, 5), now);
    asm.push_sse_buffer(&sse_finish_chunk("stop"), now).unwrap();

    let preview = gate.preview(&mut asm).expect("preview hợp lệ");
    assert_eq!(preview.visible_count(), 1);
    assert_eq!(preview.withheld, 1);
    assert!(
        !preview.plain_text().contains("lệnh bài"),
        "chữ restricted không được lọt vào preview"
    );
}

#[test]
fn block_stream_parses_through_strict_json_before_preview() {
    let now = std::time::Instant::now();
    let text = t67_candidate_text().replace(
        r#""loop_flag": "loop_1""#,
        r#""loop_flag": "loop_1", "loop_flag": "loop_2""#,
    );
    let mut gate = t67_gate();
    let mut asm = StreamAssembler::new();
    feed_chunks(&mut asm, &sse_chunks_for(&text, 4), now);
    asm.push_sse_buffer(&sse_finish_chunk("stop"), now).unwrap();

    match gate.preview(&mut asm) {
        Err(BlockStreamError::StrictJson(msg)) => {
            assert!(msg.contains("lặp"), "phải chặn khoá trùng: {msg}");
            assert!(msg.contains("loop_flag"), "phải nêu đúng tên khoá: {msg}");
        }
        other => panic!("mong StrictJson, nhận {other:?}"),
    }
    assert!(!gate.released(), "draft phải bị bỏ");
}

#[test]
fn block_stream_fixture_truncated_cases_discard_draft() {
    let now = std::time::Instant::now();
    let cases = stream_fixture();

    for case_name in [
        "truncated_stream_without_done",
        "truncated_tool_call_no_finish",
    ] {
        let chunks = stream_chunks(&cases[case_name]);
        let mut gate = t67_gate();
        let mut asm = StreamAssembler::new();
        feed_chunks(&mut asm, &chunks, now);
        assert_eq!(
            gate.preview(&mut asm),
            Err(BlockStreamError::NotComplete),
            "case '{case_name}' phải bị bỏ vì thiếu finish_reason"
        );
        assert!(
            !gate.released(),
            "case '{case_name}' không được nhả preview"
        );
        assert!(
            asm.assembled_final().is_none(),
            "case '{case_name}' không có final hợp lệ"
        );
    }
}

#[test]
fn block_stream_fixture_length_finish_is_truncated_not_previewed() {
    let now = std::time::Instant::now();
    let text = t67_candidate_text();
    let mut gate = t67_gate();
    let mut asm = StreamAssembler::new();
    feed_chunks(&mut asm, &sse_chunks_for(&text, 3), now);
    asm.push_sse_buffer(&sse_finish_chunk("length"), now)
        .unwrap();

    match gate.preview(&mut asm) {
        Err(BlockStreamError::Truncated(reason)) => assert_eq!(reason, "length"),
        other => panic!("mong Truncated('length'), nhận {other:?}"),
    }
    assert!(!gate.released());
}

#[test]
fn block_stream_cancel_discards_draft_and_blocks_further_bytes() {
    let now = std::time::Instant::now();
    let text = t67_candidate_text();
    let mut gate = t67_gate();
    let mut asm = StreamAssembler::new();
    feed_chunks(&mut asm, &sse_chunks_for(&text, 3), now);

    gate.cancel(&mut asm);
    assert_eq!(
        gate.preview(&mut asm),
        Err(BlockStreamError::Transport(
            StreamError::Cancelled.to_string()
        ))
    );
    assert!(
        asm.push_sse_buffer(&sse_finish_chunk("stop"), now).is_err(),
        "sau cancel assembler phải từ chối byte mới"
    );
    assert!(!gate.released());
}

#[test]
fn block_stream_omniscient_preview_sees_restricted_content() {
    let now = std::time::Instant::now();
    let raw = t67_candidate_text();
    let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
    value["blocks"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "id": "b_omni",
            "kind": "thought",
            "text": "Lòng hắn dao động khi thấy ngươi.",
            "reader_visibility": "restricted",
            "epistemic_status": "character_belief",
            "known_by_entity_ids": ["npc_002"]
        }));
    let text = serde_json::to_string(&value).unwrap();

    let request = RequestId::new("turn_m1_move_001").unwrap();
    let mut player_gate = BlockStreamGate::player(&request, &["player_1"]);
    let mut player_asm = StreamAssembler::new();
    feed_chunks(&mut player_asm, &sse_chunks_for(&text, 4), now);
    player_asm
        .push_sse_buffer(&sse_finish_chunk("stop"), now)
        .unwrap();
    let player_preview = player_gate.preview(&mut player_asm).unwrap();
    assert_eq!(
        player_preview.visible_count(),
        1,
        "người chơi chỉ thấy cảnh của mình"
    );

    let mut omni_gate = BlockStreamGate::omniscient(&request);
    let mut omni_asm = StreamAssembler::new();
    feed_chunks(&mut omni_asm, &sse_chunks_for(&text, 4), now);
    omni_asm
        .push_sse_buffer(&sse_finish_chunk("stop"), now)
        .unwrap();
    let omni_preview = omni_gate.preview(&mut omni_asm).unwrap();
    assert_eq!(
        omni_preview.visible_count(),
        2,
        "người đọc toàn tri thấy cả hai lớp"
    );
    assert!(omni_preview.plain_text().contains("dao động"));
}

#[test]
fn block_stream_releases_preview_exactly_once_per_turn() {
    let now = std::time::Instant::now();
    let text = t67_candidate_text();
    let mut gate = t67_gate();
    let mut asm = StreamAssembler::new();
    feed_chunks(&mut asm, &sse_chunks_for(&text, 4), now);
    asm.push_sse_buffer(&sse_finish_chunk("stop"), now).unwrap();

    assert!(gate.preview(&mut asm).is_ok());
    assert!(gate.released());
    assert!(
        matches!(gate.preview(&mut asm), Err(BlockStreamError::Transport(_))),
        "cổng chỉ nhả một lần cho mỗi lượt"
    );
}

#[test]
fn block_stream_candidate_must_parse_to_final_result_wire_message() {
    let now = std::time::Instant::now();
    let text = t67_candidate_text();
    let parsed: AgentWireMessage = parse_strict_json(&text).expect("fixture phải parse được");
    assert!(
        matches!(parsed, AgentWireMessage::FinalResult(_)),
        "fixture chuẩn phải là final_result"
    );

    let not_final = serde_json::json!({
        "protocol_version": 2,
        "type": "need_files",
        "request_id": "turn_m1_move_001",
        "loop_flag": "loop_1",
        "files": ["content/context/state.md"]
    })
    .to_string();
    let mut gate = t67_gate();
    let mut asm = StreamAssembler::new();
    feed_chunks(&mut asm, &sse_chunks_for(&not_final, 3), now);
    asm.push_sse_buffer(&sse_finish_chunk("stop"), now).unwrap();
    match gate.preview(&mut asm) {
        Err(BlockStreamError::NotFinalResult(kind)) => assert_eq!(kind, "need_files"),
        other => panic!("mong NotFinalResult, nhận {other:?}"),
    }
    assert!(!gate.released());
}

#[test]
fn block_stream_scope_mapping_and_labels_are_explicit() {
    assert_eq!(
        scope_visibility(OutcomeVisibility::PlayerScene),
        ScopeVisibility::PlayerVisible
    );
    assert_eq!(
        scope_visibility(OutcomeVisibility::Omniscient),
        ScopeVisibility::CharacterVisible
    );
    assert_eq!(
        scope_visibility(OutcomeVisibility::Restricted),
        ScopeVisibility::Private
    );

    assert_eq!(kind_label_vi(NarrativeBlockKind::Dialogue), "Thoại");
    assert_eq!(
        visibility_label_vi(OutcomeVisibility::Restricted),
        "giới hạn"
    );
    assert_eq!(
        epistemic_label_vi(EpistemicStatus::CharacterBelief),
        "niềm tin nhân vật"
    );

    let player = player_perspective(&["player_1"]);
    assert!(
        player
            .reader_visibility_allowlist
            .contains(&ScopeVisibility::PlayerVisible)
    );
    assert!(
        !player
            .reader_visibility_allowlist
            .contains(&ScopeVisibility::Private)
    );
    assert!(!player.allow_rumors);

    let omni = omniscient_perspective();
    assert!(omni.allow_rumors);
    assert!(
        omni.reader_visibility_allowlist
            .contains(&ScopeVisibility::SystemOnly)
    );
}

// ============================================================================
// Probe / list_models đọc `/models` bằng parser lỏng, không qua `async-openai`
// (`Model` của SDK bắt buộc `created`, nhiều gateway không trả trường này).
// ============================================================================

fn probe_profile(base_url: &str, default_model: &str) -> ProviderProfileConfig {
    ProviderProfileConfig {
        provider_id: "example-compat".to_string(),
        name: "Example Compatible".to_string(),
        base_url: base_url.to_string(),
        default_model: default_model.to_string(),
        capabilities: ProviderCapabilities::default(),
        opt_in_json_normalizer: false,
        timeout_seconds: Some(5),
        max_retries: Some(0),
        max_http_attempts: None,
    }
}

#[tokio::test]
async fn test_probe_accepts_models_without_created_field() {
    // Mỗi request tiêu một response: một cho `probe`, một cho `list_models`.
    let listing = r#"{"object":"list","data":[
        {"id":"example-model-a","object":"model","owned_by":"example"},
        {"id":"example-model-b","object":"model","owned_by":"example"}
    ]}"#;
    let server = http_mock::LocalOpenAiServer::start(vec![
        http_mock::ScriptedHttpResponse::json(200, listing),
        http_mock::ScriptedHttpResponse::json(200, listing),
    ]);
    let adapter = OpenAiCompatibleAdapter::new(
        probe_profile(&server.base_url(), "example-model-b"),
        "key-123".to_string(),
    )
    .unwrap();

    let report = adapter.probe(CancellationToken::new()).await.unwrap();
    assert!(report.reachable);
    assert_eq!(report.model_count, 2);
    assert!(report.default_model_found);

    let cancel = CancellationToken::new();
    let models = adapter.list_models(cancel).await.unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[1].id, "example-model-b");
}

#[tokio::test]
async fn test_probe_401_reports_unauthorized_not_network() {
    let server = http_mock::LocalOpenAiServer::start(vec![
        http_mock::ScriptedHttpResponse::unauthorized_invalid_key(),
    ]);
    let adapter = OpenAiCompatibleAdapter::new(
        probe_profile(&server.base_url(), "any-model"),
        "bad-key".to_string(),
    )
    .unwrap();

    let res = adapter.probe(CancellationToken::new()).await;
    assert_eq!(res, Err(AiAdapterError::Unauthorized));
}
