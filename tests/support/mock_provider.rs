#![allow(dead_code, unused_imports)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use your_truyen::ai::errors::AiAdapterError;
use your_truyen::ai::provider::{
    AgentRequest, AiProvider, BoxFuture, ModelInfo, ProbeReport, ProviderCapabilities,
    RawModelResponse, StreamProgress,
};

#[derive(Debug, Clone)]
pub enum MockStep {
    /// Trả về JSON v2 need_files yêu cầu danh sách tệp ngữ cảnh
    NeedFiles {
        request_id: String,
        loop_flag: String,
        files: Vec<String>,
        reason: String,
        delay: Duration,
    },
    /// Trả về JSON v2 need_simulation (khi requires_simulation)
    NeedSimulation {
        request_id: String,
        loop_flag: String,
        plan_json: serde_json::Value,
        reason: String,
        delay: Duration,
    },
    /// Trả về JSON v2 final_result hợp lệ cho lượt Move M1
    FinalResultMove {
        request_id: String,
        loop_flag: String,
        base_revision: u64,
        from_location_id: Option<String>,
        to_location_id: String,
        prose: String,
        delay: Duration,
    },
    /// Trả về chuỗi thô tùy chỉnh (kiểm tra BOM, Markdown fence, JSON lỗi, trailing data)
    RawString { payload: String, delay: Duration },
    /// Giả lập lỗi nhà cung cấp (HTTP 401, 403, 429, 500, timeout)
    SimulatedError {
        error_kind: MockErrorKind,
        delay: Duration,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockErrorKind {
    Unauthorized401,
    Forbidden403,
    RateLimit429 { retry_after_ms: u64 },
    ServerError500,
    Timeout,
    ConnectionReset,
    MalformedJsonTruncated,
    Cancelled,
}

impl MockErrorKind {
    pub fn to_adapter_error(self) -> AiAdapterError {
        match self {
            Self::Unauthorized401 => AiAdapterError::Unauthorized,
            Self::Forbidden403 => AiAdapterError::Forbidden,
            Self::RateLimit429 { retry_after_ms } => AiAdapterError::RateLimited(format!(
                "Rate limit exceeded. Retry after {}ms",
                retry_after_ms
            )),
            Self::ServerError500 => AiAdapterError::Api("500 Internal Server Error".to_string()),
            Self::Timeout => AiAdapterError::Timeout,
            Self::ConnectionReset => {
                AiAdapterError::Network("Connection reset by peer".to_string())
            }
            Self::MalformedJsonTruncated => {
                AiAdapterError::Serialization("Unexpected EOF while parsing JSON".to_string())
            }
            Self::Cancelled => AiAdapterError::Cancelled,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RecordedCall {
    pub loop_flag: String,
    pub prompt_summary: String,
    pub timestamp_ms: u64,
}

#[derive(Clone)]
pub struct MockAiProvider {
    capabilities: ProviderCapabilities,
    responses: Arc<Mutex<VecDeque<Result<RawModelResponse, AiAdapterError>>>>,
    steps: Arc<Mutex<VecDeque<MockStep>>>,
    recorded_requests: Arc<Mutex<Vec<AgentRequest>>>,
    recorded_calls: Arc<Mutex<Vec<RecordedCall>>>,
    artificial_delay: Option<Duration>,
    streaming_chunk_size: usize,
    chunk_delay: Duration,
    custom_models: Arc<Mutex<Option<Vec<ModelInfo>>>>,
    custom_models_error: Arc<Mutex<Option<AiAdapterError>>>,
    /// Lượt duyệt lại toàn cảnh (S3b) mặc định tắt: kịch bản test đã nạp sẵn `responses`/
    /// `steps` không được phép bị tiêu mất phần tử vào một lời gọi ngoài agent loop.
    self_review_enabled: bool,
}

impl Default for MockAiProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl MockAiProvider {
    pub fn new() -> Self {
        Self {
            capabilities: ProviderCapabilities::default(),
            responses: Arc::new(Mutex::new(VecDeque::new())),
            steps: Arc::new(Mutex::new(VecDeque::new())),
            recorded_requests: Arc::new(Mutex::new(Vec::new())),
            recorded_calls: Arc::new(Mutex::new(Vec::new())),
            artificial_delay: None,
            streaming_chunk_size: 32,
            chunk_delay: Duration::from_millis(1),
            custom_models: Arc::new(Mutex::new(None)),
            custom_models_error: Arc::new(Mutex::new(None)),
            self_review_enabled: false,
        }
    }

    pub fn with_capabilities(capabilities: ProviderCapabilities) -> Self {
        Self {
            capabilities,
            responses: Arc::new(Mutex::new(VecDeque::new())),
            steps: Arc::new(Mutex::new(VecDeque::new())),
            recorded_requests: Arc::new(Mutex::new(Vec::new())),
            recorded_calls: Arc::new(Mutex::new(Vec::new())),
            artificial_delay: None,
            streaming_chunk_size: 32,
            chunk_delay: Duration::from_millis(1),
            custom_models: Arc::new(Mutex::new(None)),
            custom_models_error: Arc::new(Mutex::new(None)),
            self_review_enabled: false,
        }
    }

    /// Bật lượt duyệt lại toàn cảnh cho kịch bản test này.
    pub fn with_self_review(mut self) -> Self {
        self.self_review_enabled = true;
        self
    }

    pub fn with_models(self, models: Vec<ModelInfo>) -> Self {
        *self.custom_models.lock().unwrap() = Some(models);
        self
    }

    pub fn with_models_error(self, error: AiAdapterError) -> Self {
        *self.custom_models_error.lock().unwrap() = Some(error);
        self
    }

    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.artificial_delay = Some(delay);
        self
    }

    pub fn with_streaming_chunk_size(mut self, chunk_size: usize) -> Self {
        self.streaming_chunk_size = chunk_size.max(1);
        self
    }

    pub fn with_chunk_delay(mut self, delay: Duration) -> Self {
        self.chunk_delay = delay;
        self
    }

    pub fn push_response(&self, response: Result<RawModelResponse, AiAdapterError>) {
        self.responses.lock().unwrap().push_back(response);
    }

    /// Số phản hồi đã push thủ công còn chưa được tiêu thụ.
    pub fn pending_response_count(&self) -> usize {
        self.responses.lock().unwrap().len()
    }

    pub fn push_ok_content(&self, content: impl Into<String>) {
        self.push_response(Ok(RawModelResponse {
            content: content.into(),
            model: "mock-model".to_string(),
            finish_reason: Some("stop".to_string()),
            prompt_tokens: Some(10),
            completion_tokens: Some(20),
            total_tokens: Some(30),
            http_status: 200,
            http_attempts: 1,
        }));
    }

    pub fn queue_step(&self, step: MockStep) {
        self.steps.lock().unwrap().push_back(step);
    }

    /// Nạp kịch bản chuẩn M1 Move 1 call (final ngay tại vòng 1)
    pub fn queue_m1_move_direct(&self, req_id: &str, base_rev: u64, to_loc: &str) {
        self.queue_step(MockStep::FinalResultMove {
            request_id: req_id.to_string(),
            loop_flag: "loop_1".to_string(),
            base_revision: base_rev,
            from_location_id: None,
            to_location_id: to_loc.to_string(),
            prose: format!("Ngươi men theo bậc đá tiến vào {to_loc}."),
            delay: Duration::from_millis(5),
        });
    }

    /// Nạp kịch bản chuẩn M1 Move 1 call với vị trí xuất phát tùy biến
    pub fn queue_m1_move_direct_from(
        &self,
        req_id: &str,
        base_rev: u64,
        from_loc: &str,
        to_loc: &str,
    ) {
        self.queue_step(MockStep::FinalResultMove {
            request_id: req_id.to_string(),
            loop_flag: "loop_1".to_string(),
            base_revision: base_rev,
            from_location_id: Some(from_loc.to_string()),
            to_location_id: to_loc.to_string(),
            prose: format!("Ngươi men theo bậc đá tiến vào {to_loc}."),
            delay: Duration::from_millis(5),
        });
    }

    /// Nạp kịch bản chuẩn M1 Move 3 calls (need_files -> need_files -> final)
    pub fn queue_m1_move_three_rounds(&self, req_id: &str, base_rev: u64, to_loc: &str) {
        self.queue_step(MockStep::NeedFiles {
            request_id: req_id.to_string(),
            loop_flag: "loop_1".to_string(),
            files: vec!["world/player/status.md".to_string()],
            reason: "Xem HP và trạng thái người chơi".to_string(),
            delay: Duration::from_millis(5),
        });
        self.queue_step(MockStep::NeedFiles {
            request_id: req_id.to_string(),
            loop_flag: "loop_2".to_string(),
            files: vec!["world/locations/loc_sect_gate.md".to_string()],
            reason: "Xem lối đi tại Sơn Môn".to_string(),
            delay: Duration::from_millis(5),
        });
        self.queue_step(MockStep::FinalResultMove {
            request_id: req_id.to_string(),
            loop_flag: "loop_3".to_string(),
            base_revision: base_rev,
            from_location_id: None,
            to_location_id: to_loc.to_string(),
            prose: format!("Ngươi men theo bậc đá tiến vào {to_loc}."),
            delay: Duration::from_millis(5),
        });
    }

    pub fn recorded_requests(&self) -> Vec<AgentRequest> {
        self.recorded_requests.lock().unwrap().clone()
    }

    pub fn recorded_calls(&self) -> Vec<RecordedCall> {
        self.recorded_calls.lock().unwrap().clone()
    }

    pub fn recorded_call_count(&self) -> usize {
        self.recorded_calls.lock().unwrap().len()
    }

    pub fn recorded_loop_flags(&self) -> Vec<String> {
        self.recorded_calls
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.loop_flag.clone())
            .collect()
    }

    pub fn render_step_json(step: &MockStep) -> String {
        match step {
            MockStep::NeedFiles {
                request_id,
                loop_flag,
                files,
                reason,
                ..
            } => serde_json::json!({
                "protocol_version": 2,
                "type": "need_files",
                "request_id": request_id,
                "loop_flag": loop_flag,
                "files": files,
                "reason": reason,
            })
            .to_string(),

            MockStep::NeedSimulation {
                request_id,
                loop_flag,
                plan_json,
                reason,
                ..
            } => serde_json::json!({
                "protocol_version": 2,
                "type": "need_simulation",
                "request_id": request_id,
                "loop_flag": loop_flag,
                "plan": plan_json,
                "reason": reason,
            })
            .to_string(),

            MockStep::FinalResultMove {
                request_id,
                loop_flag,
                base_revision,
                from_location_id,
                to_location_id,
                prose,
                ..
            } => {
                let from_loc = from_location_id.as_deref().unwrap_or("loc_sect_gate");
                serde_json::json!({
                    "protocol_version": 2,
                    "type": "final_result",
                    "request_id": request_id,
                    "loop_flag": loop_flag,
                    "base_revision": base_revision,
                    "blocks": [{
                        "id": "b1",
                        "kind": "action",
                        "text": prose,
                        "reader_visibility": "player_scene",
                        "known_by_entity_ids": ["player_1"]
                    }],
                    "action_result": {
                        "status": "success",
                        "summary": format!("Di chuyển tới {to_location_id}")
                    },
                    "plan": {
                        "nodes": [{
                            "id": "n1",
                            "actor_id": "player_1",
                            "intent": { "type": "move", "to_location_id": to_location_id },
                            "depends_on": []
                        }],
                        "goal": "Di chuyển"
                    },
                    "proposed_outcomes": {
                        "elapsed_game_ms": 3000,
                        "nodes": [{ "plan_node_id": "n1", "status": "success" }]
                    },
                    "state_updates": [{
                        "type": "move_character",
                        "source_plan_node_id": "n1",
                        "character_id": "player_1",
                        "from_location_id": from_loc,
                        "to_location_id": to_location_id
                    }],
                    "entities": [],
                    "scene_updates": {},
                    "memory_updates": { "facts": [], "claims": [], "beliefs": [] },
                    "cited_files": ["world/player/status.md"],
                    "simulation_receipt_id": null,
                    "suggested_actions": []
                })
                .to_string()
            }

            MockStep::RawString { payload, .. } => payload.clone(),
            MockStep::SimulatedError { .. } => String::new(),
        }
    }
}

impl AiProvider for MockAiProvider {
    fn capabilities(&self) -> &ProviderCapabilities {
        &self.capabilities
    }

    fn supports_self_review(&self) -> bool {
        self.self_review_enabled
    }

    fn probe<'a>(
        &'a self,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ProbeReport, AiAdapterError>> {
        Box::pin(async move {
            tokio::select! {
                _ = cancel.cancelled() => Err(AiAdapterError::Cancelled),
                _ = async {
                    if let Some(delay) = self.artificial_delay {
                        tokio::time::sleep(delay).await;
                    }
                } => {
                    Ok(ProbeReport {
                        provider_id: "mock-provider".to_string(),
                        reachable: true,
                        model_count: 2,
                        default_model_found: true,
                        message: "Mock probe successful".to_string(),
                    })
                }
            }
        })
    }

    fn list_models<'a>(
        &'a self,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<ModelInfo>, AiAdapterError>> {
        Box::pin(async move {
            tokio::select! {
                _ = cancel.cancelled() => Err(AiAdapterError::Cancelled),
                _ = async {
                    if let Some(delay) = self.artificial_delay {
                        tokio::time::sleep(delay).await;
                    }
                } => {
                    if let Some(err) = self.custom_models_error.lock().unwrap().clone() {
                        return Err(err);
                    }
                    if let Some(models) = self.custom_models.lock().unwrap().clone() {
                        return Ok(models);
                    }
                    Ok(vec![
                        ModelInfo {
                            id: "mock-model-1".to_string(),
                            display_name: Some("Mock Model 1".to_string()),
                            context_window: Some(128_000),
                        },
                        ModelInfo {
                            id: "mock-model-2".to_string(),
                            display_name: Some("Mock Model 2".to_string()),
                            context_window: Some(32_000),
                        },
                    ])
                }
            }
        })
    }

    fn generate<'a>(
        &'a self,
        request: AgentRequest,
        on_progress: Option<Arc<dyn Fn(StreamProgress) + Send + Sync>>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RawModelResponse, AiAdapterError>> {
        Box::pin(async move {
            self.recorded_requests.lock().unwrap().push(request.clone());

            if cancel.is_cancelled() {
                return Err(AiAdapterError::Cancelled);
            }

            // 1. Kiểm tra nếu có responses cũ được push thủ công
            let queued_response = self.responses.lock().unwrap().pop_front();
            if let Some(resp_result) = queued_response {
                tokio::select! {
                    _ = cancel.cancelled() => return Err(AiAdapterError::Cancelled),
                    res = async {
                        if let Some(delay) = self.artificial_delay {
                            tokio::time::sleep(delay).await;
                        }
                        if let Ok(ref raw) = resp_result
                            && let Some(ref cb) = on_progress
                        {
                            cb(StreamProgress {
                                delta: raw.content.clone(),
                                accumulated_chars: raw.content.len(),
                            });
                        }
                        resp_result
                    } => return res,
                }
            }

            // 2. Kiểm tra nếu có steps được queue
            let queued_step = self.steps.lock().unwrap().pop_front();
            if let Some(step) = queued_step {
                let step_delay = match &step {
                    MockStep::NeedFiles { delay, .. } => *delay,
                    MockStep::NeedSimulation { delay, .. } => *delay,
                    MockStep::FinalResultMove { delay, .. } => *delay,
                    MockStep::RawString { delay, .. } => *delay,
                    MockStep::SimulatedError { delay, .. } => *delay,
                };

                let total_delay = match self.artificial_delay {
                    Some(extra) => step_delay + extra,
                    None => step_delay,
                };

                if !total_delay.is_zero() {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(AiAdapterError::Cancelled),
                        _ = tokio::time::sleep(total_delay) => {}
                    }
                }

                if let MockStep::SimulatedError { error_kind, .. } = step {
                    return Err(error_kind.to_adapter_error());
                }

                let loop_flag = match &step {
                    MockStep::NeedFiles { loop_flag, .. } => loop_flag.clone(),
                    MockStep::NeedSimulation { loop_flag, .. } => loop_flag.clone(),
                    MockStep::FinalResultMove { loop_flag, .. } => loop_flag.clone(),
                    _ => "loop_1".to_string(),
                };

                let payload = Self::render_step_json(&step);

                // Giả lập stream an toàn biên UTF-8
                if let Some(ref cb) = on_progress {
                    let chunk_size = self.streaming_chunk_size;
                    let mut current_idx = 0;
                    while current_idx < payload.len() {
                        if cancel.is_cancelled() {
                            return Err(AiAdapterError::Cancelled);
                        }
                        let target_end = (current_idx + chunk_size).min(payload.len());
                        let mut valid_end = target_end;
                        while valid_end > current_idx && !payload.is_char_boundary(valid_end) {
                            valid_end -= 1;
                        }
                        if valid_end == current_idx && current_idx < payload.len() {
                            valid_end = payload[current_idx..]
                                .chars()
                                .next()
                                .map(|c| current_idx + c.len_utf8())
                                .unwrap_or(payload.len());
                        }

                        let chunk = &payload[current_idx..valid_end];
                        cb(StreamProgress {
                            delta: chunk.to_string(),
                            accumulated_chars: valid_end,
                        });
                        current_idx = valid_end;

                        if !self.chunk_delay.is_zero() {
                            tokio::select! {
                                biased;
                                _ = cancel.cancelled() => return Err(AiAdapterError::Cancelled),
                                _ = tokio::time::sleep(self.chunk_delay) => {}
                            }
                        }
                    }
                }

                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);

                self.recorded_calls.lock().unwrap().push(RecordedCall {
                    loop_flag,
                    prompt_summary: payload.chars().take(60).collect(),
                    timestamp_ms: now_ms,
                });

                return Ok(RawModelResponse {
                    content: payload,
                    model: "mock-model".to_string(),
                    finish_reason: Some("stop".to_string()),
                    prompt_tokens: Some(15),
                    completion_tokens: Some(35),
                    total_tokens: Some(50),
                    http_status: 200,
                    http_attempts: 1,
                });
            }

            // Fallback nếu không có step hay response nào
            tokio::select! {
                _ = cancel.cancelled() => Err(AiAdapterError::Cancelled),
                res = async {
                    if let Some(delay) = self.artificial_delay {
                        tokio::time::sleep(delay).await;
                    }
                    Ok(RawModelResponse {
                        content: "{}".to_string(),
                        model: "mock-model".to_string(),
                        finish_reason: Some("stop".to_string()),
                        prompt_tokens: Some(10),
                        completion_tokens: Some(10),
                        total_tokens: Some(20),
                        http_status: 200,
                        http_attempts: 1,
                    })
                } => res,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use your_truyen::ai::provider::ChatMessage;

    #[tokio::test]
    async fn test_mock_provider_queue_m1_move_direct() {
        let provider = MockAiProvider::new();
        provider.queue_m1_move_direct("req_001", 1, "loc_outer_courtyard");

        let cancel = CancellationToken::new();
        let req = AgentRequest {
            messages: vec![ChatMessage::user("Đi tới Ngoại Viện")],
            temperature: None,
            max_tokens: None,
            model: None,
            response_format: None,
        };

        let resp = provider.generate(req, None, cancel).await.unwrap();
        assert_eq!(resp.http_status, 200);
        assert!(resp.content.contains("final_result"));
        assert!(resp.content.contains("loc_outer_courtyard"));
        assert_eq!(provider.recorded_call_count(), 1);
        assert_eq!(provider.recorded_loop_flags(), vec!["loop_1"]);
    }

    #[tokio::test]
    async fn test_mock_provider_three_rounds() {
        let provider = MockAiProvider::new();
        provider.queue_m1_move_three_rounds("req_002", 1, "loc_outer_courtyard");

        let cancel = CancellationToken::new();

        // Round 1 -> need_files
        let req1 = AgentRequest {
            messages: vec![ChatMessage::user("Round 1")],
            temperature: None,
            max_tokens: None,
            model: None,
            response_format: None,
        };
        let r1 = provider.generate(req1, None, cancel.clone()).await.unwrap();
        assert!(r1.content.contains("need_files"));
        assert!(r1.content.contains("world/player/status.md"));

        // Round 2 -> need_files
        let req2 = AgentRequest {
            messages: vec![ChatMessage::user("Round 2")],
            temperature: None,
            max_tokens: None,
            model: None,
            response_format: None,
        };
        let r2 = provider.generate(req2, None, cancel.clone()).await.unwrap();
        assert!(r2.content.contains("need_files"));
        assert!(r2.content.contains("world/locations/loc_sect_gate.md"));

        // Round 3 -> final_result
        let req3 = AgentRequest {
            messages: vec![ChatMessage::user("Round 3")],
            temperature: None,
            max_tokens: None,
            model: None,
            response_format: None,
        };
        let r3 = provider.generate(req3, None, cancel).await.unwrap();
        assert!(r3.content.contains("final_result"));
        assert_eq!(provider.recorded_call_count(), 3);
        assert_eq!(
            provider.recorded_loop_flags(),
            vec!["loop_1", "loop_2", "loop_3"]
        );
    }

    #[tokio::test]
    async fn test_mock_provider_streaming_chunks() {
        let provider = MockAiProvider::new()
            .with_streaming_chunk_size(10)
            .with_chunk_delay(Duration::from_millis(1));
        provider.queue_step(MockStep::RawString {
            payload: "Hello, Tu Tiên World!".to_string(),
            delay: Duration::ZERO,
        });

        let accumulated = Arc::new(Mutex::new(String::new()));
        let acc_clone = accumulated.clone();
        let on_progress = Arc::new(move |p: StreamProgress| {
            acc_clone.lock().unwrap().push_str(&p.delta);
        });

        let cancel = CancellationToken::new();
        let req = AgentRequest {
            messages: vec![ChatMessage::user("Test stream")],
            temperature: None,
            max_tokens: None,
            model: None,
            response_format: None,
        };

        let resp = provider
            .generate(req, Some(on_progress), cancel)
            .await
            .unwrap();
        assert_eq!(resp.content, "Hello, Tu Tiên World!");
        assert_eq!(*accumulated.lock().unwrap(), "Hello, Tu Tiên World!");
    }

    #[tokio::test]
    async fn test_mock_provider_simulated_error_conversion() {
        let provider = MockAiProvider::new();
        provider.queue_step(MockStep::SimulatedError {
            error_kind: MockErrorKind::Forbidden403,
            delay: Duration::ZERO,
        });

        let cancel = CancellationToken::new();
        let req = AgentRequest {
            messages: vec![ChatMessage::user("Test err")],
            temperature: None,
            max_tokens: None,
            model: None,
            response_format: None,
        };

        let err = provider.generate(req, None, cancel).await.unwrap_err();
        assert_eq!(err, AiAdapterError::Forbidden);
    }
}
