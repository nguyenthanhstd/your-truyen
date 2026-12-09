//! Assembler luồng streaming có giới hạn (T47).
//!
//! Vì sao phải là module thuần, không I/O: bất biến 4 & 5 của dự án cấm commit hay
//! thực thi tool từ một fragment JSON. Toàn bộ luật "gom đủ rồi mới công bố" được gói
//! trong tệp này để adapter HTTP chỉ còn một việc là đẩy từng packet vào
//! [`StreamAssembler`]; nhờ vậy bypass giới hạn byte/deadline/cancel hoặc chạy tool
//! theo args phân mảnh là chuyện không thể xảy ra ở tầng transport.
//!
//! Ba ràng buộc cứng:
//! 1. `arguments` của tool call chỉ được đọc khi buffer đã tự đóng (JSON hợp lệ và
//!    stream đã báo hoàn tất) — không bao giờ công bố args dở dang.
//! 2. EOF không có `finish_reason` là `StreamEnd::Incomplete`, tuyệt đối không thành
//!    final hợp lệ.
//! 3. Không có retry lồng trong assembler. Lỗi là trạng thái cuối; ngân sách retry
//!    duy nhất nằm ở `policy/limits` + adapter (T28).

use std::collections::BTreeMap;
use std::str::FromStr;
use std::time::Instant;

use serde::Deserialize;
use thiserror::Error;

/// Trần thời gian mặc định của một lượt nhận stream (180 giây, khớp cổng T75).
pub const DEFAULT_STREAM_DEADLINE_MS: u64 = 180_000;

/// Trần byte mặc định cho nội dung gom được từ một stream (4 MiB).
pub const DEFAULT_STREAM_MAX_BYTES: usize = 4 * 1024 * 1024;

// ============================================================================
// Chế độ stream Auto/Bật/Tắt
// ============================================================================

/// Mong muốn của người dùng về streaming; **khác** với capability
/// `supports_streaming` do probe xác nhận (`.plan/07` mục 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamMode {
    #[default]
    Auto,
    On,
    Off,
}

impl StreamMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            StreamMode::Auto => "auto",
            StreamMode::On => "on",
            StreamMode::Off => "off",
        }
    }

    /// Quyết định dùng stream hay response đầy đủ cho lượt kế tiếp.
    ///
    /// `On` trên endpoint không hỗ trợ vẫn trả `On` để tầng gọi báo lỗi rõ cho người
    /// dùng — đặc tả `.plan/15` mục 4 cấm âm thầm gửi lại (tốn thêm call).
    pub fn decide(&self, provider_supports_streaming: bool) -> StreamDecision {
        match self {
            StreamMode::Auto => {
                if provider_supports_streaming {
                    StreamDecision::On
                } else {
                    StreamDecision::Off
                }
            }
            StreamMode::On => StreamDecision::On,
            StreamMode::Off => StreamDecision::Off,
        }
    }

    /// Ghi cờ `stream` vào body request đã dựng sẵn và trả quyết định tương ứng.
    pub fn apply_to_request_body(
        &self,
        body: &mut serde_json::Map<String, serde_json::Value>,
        provider_supports_streaming: bool,
    ) -> StreamDecision {
        let decision = self.decide(provider_supports_streaming);
        if decision == StreamDecision::On {
            body.insert("stream".to_string(), serde_json::Value::Bool(true));
            // `include_usage` để cộng token vào call budget; nhiều provider bỏ qua cờ này.
            body.insert(
                "stream_options".to_string(),
                serde_json::json!({ "include_usage": true }),
            );
        } else {
            body.remove("stream");
            body.remove("stream_options");
        }
        decision
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamDecision {
    On,
    Off,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("Giá trị stream_mode không hợp lệ: '{0}' (chỉ nhận auto/on/off)")]
pub struct StreamModeParseError(pub String);

impl FromStr for StreamMode {
    type Err = StreamModeParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(StreamMode::Auto),
            "on" | "bat" | "bật" => Ok(StreamMode::On),
            "off" | "tat" | "tắt" => Ok(StreamMode::Off),
            other => Err(StreamModeParseError(other.to_string())),
        }
    }
}

// ============================================================================
// Giới hạn
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamLimits {
    /// Đồng hồ bắt đầu tính từ byte đầu tiên, không phải từ lúc tạo assembler.
    pub deadline_ms: u64,
    /// Tổng byte nội dung gom được (text + name/id/arguments của tool call).
    /// Khung SSE (`data: `, `\n\n`) không tính vì không được lưu lại.
    pub max_bytes: usize,
}

impl Default for StreamLimits {
    fn default() -> Self {
        Self {
            deadline_ms: DEFAULT_STREAM_DEADLINE_MS,
            max_bytes: DEFAULT_STREAM_MAX_BYTES,
        }
    }
}

impl StreamLimits {
    pub fn new(deadline_ms: u64, max_bytes: usize) -> Self {
        Self {
            deadline_ms,
            max_bytes,
        }
        .sanitized()
    }

    /// 0 là cấu hình vô nghĩa (mọi stream chết ngay), nên kẹp về 1 đơn vị nhỏ nhất
    /// thay vì panic trong đường chạy thật.
    pub fn sanitized(self) -> Self {
        Self {
            deadline_ms: self.deadline_ms.max(1),
            max_bytes: self.max_bytes.max(1),
        }
    }
}

// ============================================================================
// Sự kiện & kết quả
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// Một mảnh nội dung văn bản; transport đã bảo đảm UTF-8 hợp lệ.
    Delta {
        text: String,
    },
    /// Một mảnh của tool/function call; `arguments` là chuỗi thô, chưa được parse.
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name_fragment: Option<String>,
        arguments_fragment: String,
    },
    /// Provider tự đóng một call (một số endpoint gửi marker riêng thay vì `finish_reason`).
    ToolCallDone {
        index: usize,
    },
    Finish {
        reason: FinishReason,
    },
    Error {
        message: String,
    },
}

impl StreamEvent {
    fn payload_bytes(&self) -> usize {
        match self {
            StreamEvent::Delta { text } => text.len(),
            StreamEvent::ToolCallDelta {
                id,
                name_fragment,
                arguments_fragment,
                ..
            } => {
                id.as_ref().map_or(0, String::len)
                    + name_fragment.as_ref().map_or(0, String::len)
                    + arguments_fragment.len()
            }
            StreamEvent::ToolCallDone { .. } | StreamEvent::Finish { .. } => 0,
            StreamEvent::Error { .. } => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    ToolCalls,
    Length,
    ContentFilter,
    Other(String),
}

impl FinishReason {
    pub fn parse(raw: &str) -> Self {
        match raw.trim() {
            "stop" => FinishReason::Stop,
            "tool_calls" | "function_call" => FinishReason::ToolCalls,
            "length" => FinishReason::Length,
            "content_filter" => FinishReason::ContentFilter,
            other => FinishReason::Other(other.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            FinishReason::Stop => "stop",
            FinishReason::ToolCalls => "tool_calls",
            FinishReason::Length => "length",
            FinishReason::ContentFilter => "content_filter",
            FinishReason::Other(other) => other,
        }
    }

    /// Chỉ `stop` và `tool_calls` mới là kết thúc trọn vẹn. `length`/`content_filter`
    /// nghĩa là model bị cắt — không được coi là final hợp lệ.
    pub fn is_success(&self) -> bool {
        matches!(self, FinishReason::Stop | FinishReason::ToolCalls)
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum StreamError {
    #[error("Vượt trần byte của stream: nhận {received} byte, trần {limit} byte")]
    ByteCapExceeded { received: usize, limit: usize },

    #[error("Vượt deadline {deadline_ms} ms của stream")]
    DeadlineExceeded { deadline_ms: u64 },

    #[error("Stream đã bị hủy")]
    Cancelled,

    #[error("Provider báo lỗi giữa stream: {0}")]
    ProviderError(String),

    #[error("Chunk SSE không đọc được: {0}")]
    MalformedChunk(String),

    #[error("Tool call #{index} kết thúc khi arguments chưa phải JSON hoàn chỉnh")]
    IncompleteToolArguments { index: usize },

    #[error("Stream đã ở trạng thái cuối ({cause}); từ chối sự kiện mới")]
    StreamClosed { cause: String },
}

/// Một tool call đã nhận **đủ** arguments; đây là dạng duy nhất được công bố ra ngoài.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedToolCall {
    pub index: usize,
    pub id: String,
    pub name: String,
    pub arguments: String,
}

impl CompletedToolCall {
    /// Parse strict-style arguments; trả `Err` thay vì panic để tầng protocol xử lý.
    pub fn parsed_arguments(&self) -> Result<serde_json::Value, StreamError> {
        serde_json::from_str(&self.arguments)
            .map_err(|err| StreamError::MalformedChunk(err.to_string()))
    }
}

/// Thứ tự xuất hiện của text và tool call, để UI/log dựng lại đúng mạch văn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamPart {
    Text(String),
    ToolCall { index: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssembledStream {
    pub text: String,
    pub parts: Vec<StreamPart>,
    pub tool_calls: Vec<CompletedToolCall>,
    pub finish_reason: FinishReason,
    pub total_bytes: usize,
    pub accepted_events: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEnd {
    /// Đủ `finish_reason` thành công và mọi tool call đã trọn args.
    Complete(AssembledStream),
    /// EOF (hoặc mất kết nối) không có `finish_reason`: không có final hợp lệ.
    Incomplete,
    /// Có `finish_reason` nhưng model bị cắt (`length`, `content_filter`, ...).
    Truncated(FinishReason),
    /// Lỗi đã xảy ra; state chính thức phải giữ nguyên, draft bị bỏ.
    Failed(StreamError),
}

// ============================================================================
// Assembler
// ============================================================================

#[derive(Debug, Clone)]
struct PartialToolCall {
    id: Option<String>,
    name: String,
    arguments: String,
    closed: bool,
}

#[derive(Debug, Clone)]
pub struct StreamAssembler {
    limits: StreamLimits,
    started_at: Option<Instant>,
    total_bytes: usize,
    accepted_events: u64,
    text: String,
    parts: Vec<StreamPart>,
    partial_calls: BTreeMap<usize, PartialToolCall>,
    completed: Vec<CompletedToolCall>,
    finish: Option<FinishReason>,
    terminal: Option<StreamError>,
    cancelled: bool,
    saw_done: bool,
    pending_sse_line: String,
}

impl Default for StreamAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamAssembler {
    pub fn new() -> Self {
        Self::with_limits(StreamLimits::default())
    }

    pub fn with_limits(limits: StreamLimits) -> Self {
        Self {
            limits: limits.sanitized(),
            started_at: None,
            total_bytes: 0,
            accepted_events: 0,
            text: String::new(),
            parts: Vec::new(),
            partial_calls: BTreeMap::new(),
            completed: Vec::new(),
            finish: None,
            terminal: None,
            cancelled: false,
            saw_done: false,
            pending_sse_line: String::new(),
        }
    }

    pub fn limits(&self) -> StreamLimits {
        self.limits
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Đếm số sự kiện **được nhận**. Sự kiện bị từ chối (lỗi/cap/deadline) không làm
    /// con số này tăng — bằng chứng assembler không tự retry.
    pub fn accepted_events(&self) -> u64 {
        self.accepted_events
    }

    pub fn saw_done(&self) -> bool {
        self.saw_done
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn terminal_error(&self) -> Option<&StreamError> {
        self.terminal.as_ref()
    }

    /// Đã nhận `finish_reason` chưa (bất kể thành công hay bị cắt).
    pub fn finish_reason(&self) -> Option<&FinishReason> {
        self.finish.as_ref()
    }

    /// Chỉ trả các call đã trọn arguments. Call đang nhận dở bị ẩn hoàn toàn để tầng
    /// trên không thể chạy tool bằng JSON cụt.
    pub fn completed_tool_calls(&self) -> &[CompletedToolCall] {
        &self.completed
    }

    /// `true` khi deadline tính từ byte đầu tiên đã trôi qua.
    pub fn is_expired(&self, now: Instant) -> bool {
        match self.started_at {
            Some(start) => now
                .checked_duration_since(start)
                .map(|elapsed| elapsed.as_millis() as u64 > self.limits.deadline_ms)
                .unwrap_or(false),
            None => false,
        }
    }

    /// Hủy do người dùng hoặc do đổi save. Mọi `push` sau đó đều bị từ chối.
    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    /// Trả final **chỉ khi** đã có `finish_reason` thành công và mọi args trọn vẹn.
    pub fn assembled_final(&self) -> Option<AssembledStream> {
        if self.cancelled || self.terminal.is_some() {
            return None;
        }
        let reason = self.finish.as_ref()?;
        if !reason.is_success() {
            return None;
        }
        self.build_assembled()
    }

    fn build_assembled(&self) -> Option<AssembledStream> {
        let reason = self.finish.clone()?;
        if self.partial_calls.values().any(|call| !call.closed) {
            return None;
        }
        Some(AssembledStream {
            text: self.text.clone(),
            parts: self.parts.clone(),
            tool_calls: self.completed.clone(),
            finish_reason: reason,
            total_bytes: self.total_bytes,
            accepted_events: self.accepted_events,
        })
    }

    fn closed_reason(&self) -> Option<StreamError> {
        if self.cancelled {
            return Some(StreamError::Cancelled);
        }
        if let Some(err) = &self.terminal {
            return Some(err.clone());
        }
        None
    }

    /// Nạp một sự kiện đã tách khỏi transport.
    ///
    /// Thứ tự kiểm tra: trạng thái cuối → cancel → deadline → trần byte → áp dụng.
    /// Kiểm tra giới hạn **trước** khi ghi vào buffer để một chunk vượt trần không
    /// để lại dữ liệu dở dang, và cũng không cấp quyền commit sớm.
    pub fn push(&mut self, event: StreamEvent, now: Instant) -> Result<(), StreamError> {
        if let Some(err) = self.closed_reason() {
            return Err(StreamError::StreamClosed {
                cause: err.to_string(),
            });
        }
        if self.finish.is_some() {
            return Err(StreamError::StreamClosed {
                cause: "đã nhận finish_reason".to_string(),
            });
        }

        if self.is_expired(now) {
            let err = StreamError::DeadlineExceeded {
                deadline_ms: self.limits.deadline_ms,
            };
            self.terminal = Some(err.clone());
            return Err(err);
        }

        let cost = event.payload_bytes();
        let projected = self.total_bytes.saturating_add(cost);
        if projected > self.limits.max_bytes {
            let err = StreamError::ByteCapExceeded {
                received: projected,
                limit: self.limits.max_bytes,
            };
            self.terminal = Some(err.clone());
            return Err(err);
        }

        if self.started_at.is_none() {
            self.started_at = Some(now);
        }
        self.total_bytes = projected;
        self.accepted_events += 1;

        match event {
            StreamEvent::Delta { text } => self.push_text(text),
            StreamEvent::ToolCallDelta {
                index,
                id,
                name_fragment,
                arguments_fragment,
            } => {
                let call = self
                    .partial_calls
                    .entry(index)
                    .or_insert_with(|| PartialToolCall {
                        id: None,
                        name: String::new(),
                        arguments: String::new(),
                        closed: false,
                    });
                if let Some(id) = id
                    && !id.is_empty()
                {
                    call.id = Some(id);
                }
                if let Some(fragment) = name_fragment {
                    call.name.push_str(&fragment);
                }
                call.arguments.push_str(&arguments_fragment);
                self.push_part(StreamPart::ToolCall { index });
            }
            StreamEvent::ToolCallDone { index } => {
                // Endpoint tự đóng call không miễn trừ luật "args phải trọn": nếu buffer
                // chưa phải JSON hợp lệ thì call bị giữ kín, không công bố nửa vời.
                let complete = self
                    .partial_calls
                    .get(&index)
                    .is_some_and(|call| arguments_are_complete(&call.arguments));
                if complete {
                    if let Some(call) = self.partial_calls.get_mut(&index) {
                        call.closed = true;
                    }
                    self.flush_closed_calls();
                } else {
                    let err = StreamError::IncompleteToolArguments { index };
                    self.terminal = Some(err.clone());
                    return Err(err);
                }
            }
            StreamEvent::Finish { reason } => self.handle_finish(reason),
            StreamEvent::Error { message } => {
                let err = StreamError::ProviderError(message);
                self.terminal = Some(err.clone());
                return Err(err);
            }
        }
        // `handle_finish` có thể phát hiện args cụt; lỗi đó phải nổi lên ngay tại đây để
        // tầng adapter không tưởng là đã nhận đủ.
        match &self.terminal {
            Some(err) => Err(err.clone()),
            None => Ok(()),
        }
    }

    fn push_text(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        self.text.push_str(&text);
        self.push_part(StreamPart::Text(text));
    }

    fn push_part(&mut self, part: StreamPart) {
        match (self.parts.last_mut(), &part) {
            (Some(StreamPart::Text(existing)), StreamPart::Text(more)) => {
                existing.push_str(more);
            }
            (Some(StreamPart::ToolCall { index: last }), StreamPart::ToolCall { index })
                if last == index => {}
            _ => self.parts.push(part),
        }
    }

    fn handle_finish(&mut self, reason: FinishReason) {
        self.finish = Some(reason.clone());
        if !reason.is_success() {
            // Model bị cắt: không đóng call nào để args dở dang không lọt ra ngoài.
            return;
        }
        let mut incomplete = None;
        for (index, call) in self.partial_calls.iter_mut() {
            if call.closed {
                continue;
            }
            if arguments_are_complete(&call.arguments) {
                call.closed = true;
            } else {
                incomplete = Some(*index);
                break;
            }
        }
        if let Some(index) = incomplete {
            self.terminal = Some(StreamError::IncompleteToolArguments { index });
            return;
        }
        self.flush_closed_calls();
    }

    fn flush_closed_calls(&mut self) {
        for (index, call) in &self.partial_calls {
            if !call.closed {
                continue;
            }
            if self.completed.iter().any(|done| done.index == *index) {
                continue;
            }
            self.completed.push(CompletedToolCall {
                index: *index,
                id: call.id.clone().unwrap_or_else(|| format!("call_{index}")),
                name: call.name.clone(),
                arguments: call.arguments.clone(),
            });
        }
        self.completed.sort_by_key(|call| call.index);
    }

    /// Kết thúc luồng do EOF/đóng kết nối. Không nhận thêm input nữa.
    pub fn finish_eof(&mut self) -> StreamEnd {
        if self.cancelled {
            return StreamEnd::Failed(StreamError::Cancelled);
        }
        if let Some(err) = self.terminal.clone() {
            return StreamEnd::Failed(err);
        }
        match self.finish.clone() {
            // `[DONE]` đơn thuần không đủ: thiếu `finish_reason` vẫn là stream cụt.
            None => StreamEnd::Incomplete,
            Some(reason) if !reason.is_success() => StreamEnd::Truncated(reason),
            Some(_) => match self.build_assembled() {
                Some(assembled) => StreamEnd::Complete(assembled),
                None => StreamEnd::Failed(StreamError::IncompleteToolArguments {
                    index: self
                        .partial_calls
                        .iter()
                        .find(|(_, call)| !call.closed)
                        .map(|(index, _)| *index)
                        .unwrap_or(0),
                }),
            },
        }
    }

    /// Đẩy nguyên một buffer mạng vào assembler.
    ///
    /// Đường mạng có thể cắt ở bất kỳ đâu: dòng cuối chưa có `\n` được giữ lại cho
    /// lần sau, và một buffer chứa nhiều dòng `data:` đều được xử lý theo thứ tự.
    /// Trả về số sự kiện đã áp dụng (0 với `[DONE]`/dòng comment).
    pub fn push_sse_buffer(&mut self, raw: &str, now: Instant) -> Result<usize, StreamError> {
        if let Some(err) = self.closed_reason() {
            return Err(StreamError::StreamClosed {
                cause: err.to_string(),
            });
        }
        if self.pending_sse_line.len().saturating_add(raw.len()) > self.limits.max_bytes {
            let err = StreamError::ByteCapExceeded {
                received: self.pending_sse_line.len() + raw.len(),
                limit: self.limits.max_bytes,
            };
            self.terminal = Some(err.clone());
            return Err(err);
        }
        self.pending_sse_line.push_str(raw);

        let mut applied = 0usize;
        while let Some(newline) = self.pending_sse_line.find('\n') {
            let line: String = self.pending_sse_line.drain(..=newline).collect();
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.trim().is_empty() {
                continue;
            }
            let parsed = match parse_sse_line(trimmed) {
                Ok(parsed) => parsed,
                Err(err) => {
                    self.terminal = Some(err.clone());
                    return Err(err);
                }
            };
            if parsed.done {
                // `[DONE]` chỉ là dấu kết thúc khung SSE, KHÔNG phải `finish_reason`.
                self.saw_done = true;
            }
            if self.finish.is_some() {
                // Sau `finish_reason` OpenAI còn gửi chunk usage rỗng; bỏ qua thay vì
                // biến chúng thành lỗi, nhưng không nhận thêm nội dung nào.
                continue;
            }
            for event in parsed.events {
                self.push(event, now)?;
                applied += 1;
            }
        }
        Ok(applied)
    }
}

/// `true` khi chuỗi arguments đã là một JSON value trọn vẹn (hoặc rỗng = call không
/// truyền tham số). Không dùng heuristic đếm ngoặc: `serde_json` mới là nguồn sự thật.
fn arguments_are_complete(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
}

/// Kết quả tách một dòng SSE: các sự kiện áp dụng được và cờ `[DONE]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedSseLine {
    pub events: Vec<StreamEvent>,
    pub done: bool,
}

/// Tách một dòng SSE thành các [`StreamEvent`]. `[DONE]` chỉ bật cờ `done`, không tạo
/// sự kiện nào — thiếu `finish_reason` sau đó vẫn là stream cụt.
pub fn parse_sse_line(line: &str) -> Result<ParsedSseLine, StreamError> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with(':') {
        return Ok(ParsedSseLine::default());
    }
    let payload = match trimmed.strip_prefix("data:") {
        Some(rest) => rest.trim(),
        // `event:`/`id:`/`retry:` không mang nội dung delta.
        None => return Ok(ParsedSseLine::default()),
    };
    if payload.is_empty() {
        return Ok(ParsedSseLine::default());
    }
    if payload == "[DONE]" {
        return Ok(ParsedSseLine {
            events: Vec::new(),
            done: true,
        });
    }

    let chunk: ChunkEnvelope = serde_json::from_str(payload)
        .map_err(|err| StreamError::MalformedChunk(format!("{err}: {}", truncate(payload))))?;
    let mut events = Vec::new();

    if let Some(error) = chunk.error {
        events.push(StreamEvent::Error {
            message: error.message,
        });
        return Ok(ParsedSseLine {
            events,
            done: false,
        });
    }

    for choice in chunk.choices {
        if let Some(delta) = choice.delta {
            for call in delta.tool_calls {
                let function = call.function.unwrap_or_default();
                events.push(StreamEvent::ToolCallDelta {
                    index: call.index.unwrap_or(0),
                    id: call.id,
                    name_fragment: function.name,
                    arguments_fragment: function.arguments.unwrap_or_default(),
                });
            }
            if let Some(content) = delta.content {
                events.push(StreamEvent::Delta { text: content });
            }
        }
        if let Some(raw) = choice.finish_reason
            && !raw.trim().is_empty()
        {
            events.push(StreamEvent::Finish {
                reason: FinishReason::parse(&raw),
            });
        }
    }
    Ok(ParsedSseLine {
        events,
        done: false,
    })
}

fn truncate(payload: &str) -> String {
    const MAX: usize = 120;
    let mut out = String::new();
    for ch in payload.chars().take(MAX) {
        out.push(ch);
    }
    if payload.chars().count() > MAX {
        out.push('…');
    }
    out
}

#[derive(Debug, Deserialize)]
struct ChunkEnvelope {
    #[serde(default)]
    choices: Vec<ChunkChoice>,
    #[serde(default)]
    error: Option<ChunkErrorBody>,
}

#[derive(Debug, Deserialize)]
struct ChunkChoice {
    #[serde(default)]
    delta: Option<ChunkDelta>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChunkDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ChunkToolCall>,
}

#[derive(Debug, Deserialize)]
struct ChunkToolCall {
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<ChunkFunction>,
}

#[derive(Debug, Default, Deserialize)]
struct ChunkFunction {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChunkErrorBody {
    #[serde(default)]
    message: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn base() -> Instant {
        Instant::now()
    }

    fn text(value: &str) -> StreamEvent {
        StreamEvent::Delta {
            text: value.to_string(),
        }
    }

    fn call(index: usize, id: &str, name: &str, args: &str) -> StreamEvent {
        StreamEvent::ToolCallDelta {
            index,
            id: Some(id.to_string()),
            name_fragment: Some(name.to_string()),
            arguments_fragment: args.to_string(),
        }
    }

    fn args_only(index: usize, fragment: &str) -> StreamEvent {
        StreamEvent::ToolCallDelta {
            index,
            id: None,
            name_fragment: None,
            arguments_fragment: fragment.to_string(),
        }
    }

    #[test]
    fn stream_mode_roundtrips_and_defaults_to_auto() {
        assert_eq!(StreamMode::default(), StreamMode::Auto);
        for mode in [StreamMode::Auto, StreamMode::On, StreamMode::Off] {
            assert_eq!(StreamMode::from_str(mode.as_str()).unwrap(), mode);
        }
        assert_eq!(StreamMode::from_str("ON").unwrap(), StreamMode::On);
        assert_eq!(StreamMode::from_str("tắt").unwrap(), StreamMode::Off);
        assert!(StreamMode::from_str("always").is_err());
        assert_eq!(StreamMode::Auto.decide(false), StreamDecision::Off);
        assert_eq!(StreamMode::Auto.decide(true), StreamDecision::On);
        assert_eq!(StreamMode::On.decide(false), StreamDecision::On);
    }

    #[test]
    fn request_body_stream_flag_follows_mode() {
        let mut body = serde_json::Map::new();
        body.insert("model".to_string(), serde_json::json!("gpt-4o-mini"));
        let decision = StreamMode::Off.apply_to_request_body(&mut body, true);
        assert_eq!(decision, StreamDecision::Off);
        assert!(!body.contains_key("stream"));

        let decision = StreamMode::Auto.apply_to_request_body(&mut body, true);
        assert_eq!(decision, StreamDecision::On);
        assert_eq!(body["stream"], serde_json::json!(true));
        assert_eq!(
            body["stream_options"]["include_usage"],
            serde_json::json!(true)
        );
    }

    #[test]
    fn assembles_plain_text_until_finish() {
        let now = base();
        let mut asm = StreamAssembler::new();
        asm.push(text("Trời "), now).unwrap();
        asm.push(text("đã sáng."), now).unwrap();
        assert!(asm.assembled_final().is_none());
        asm.push(
            StreamEvent::Finish {
                reason: FinishReason::Stop,
            },
            now,
        )
        .unwrap();
        let final_stream = asm.assembled_final().unwrap();
        assert_eq!(final_stream.text, "Trời đã sáng.");
        assert_eq!(final_stream.finish_reason, FinishReason::Stop);
        assert!(final_stream.tool_calls.is_empty());
    }

    #[test]
    fn fragmented_json_arguments_are_not_parsed_mid_stream() {
        let now = base();
        let mut asm = StreamAssembler::new();
        asm.push(call(0, "call_a", "need_files", ""), now).unwrap();
        asm.push(args_only(0, "{\"paths\":[\"cont"), now).unwrap();
        assert!(
            asm.completed_tool_calls().is_empty(),
            "args dở dang tuyệt đối không được công bố"
        );
        asm.push(args_only(0, "ent/a.md\"]}"), now).unwrap();
        // Chưa có finish thì vẫn chưa công bố.
        assert!(asm.completed_tool_calls().is_empty());

        asm.push(
            StreamEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
            now,
        )
        .unwrap();
        let calls = asm.completed_tool_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].arguments, "{\"paths\":[\"content/a.md\"]}");
        assert_eq!(
            calls[0].parsed_arguments().unwrap()["paths"][0],
            serde_json::json!("content/a.md")
        );
    }

    #[test]
    fn multiple_interleaved_tool_calls_are_separated_by_index() {
        let now = base();
        let mut asm = StreamAssembler::new();
        asm.push(call(0, "call_a", "need_files", "{\"pa"), now)
            .unwrap();
        asm.push(call(1, "call_b", "need_simulation", "{\"req"), now)
            .unwrap();
        asm.push(args_only(0, "ths\":[]}"), now).unwrap();
        asm.push(args_only(1, "uires_simulation\":true}"), now)
            .unwrap();
        asm.push(
            StreamEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
            now,
        )
        .unwrap();

        let calls = asm.completed_tool_calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].index, 0);
        assert_eq!(calls[0].name, "need_files");
        assert_eq!(calls[0].arguments, "{\"paths\":[]}");
        assert_eq!(calls[1].index, 1);
        assert_eq!(calls[1].id, "call_b");
        assert_eq!(calls[1].name, "need_simulation");
        assert_eq!(calls[1].arguments, "{\"requires_simulation\":true}");
        assert!(calls[1].parsed_arguments().is_ok());
    }

    #[test]
    fn vietnamese_and_emoji_reassemble_byte_exact() {
        let now = base();
        let expected = "Đường tu Tiên — Ắ ằ ễ ộ ư ỳ 🐉";
        let mut asm = StreamAssembler::new();
        for piece in expected.chars().map(|ch| ch.to_string()) {
            asm.push(text(&piece), now).unwrap();
        }
        asm.push(
            StreamEvent::Finish {
                reason: FinishReason::Stop,
            },
            now,
        )
        .unwrap();
        let final_stream = asm.assembled_final().unwrap();
        assert_eq!(final_stream.text, expected);
        assert_eq!(final_stream.text.as_bytes(), expected.as_bytes());
    }

    #[test]
    fn missing_finish_at_eof_is_incomplete() {
        let now = base();
        let mut asm = StreamAssembler::new();
        asm.push(text("{\"protocol_version\": 2,"), now).unwrap();
        assert_eq!(asm.finish_eof(), StreamEnd::Incomplete);
        assert!(asm.assembled_final().is_none());
    }

    #[test]
    fn empty_stream_is_incomplete() {
        let mut asm = StreamAssembler::new();
        assert!(asm.assembled_final().is_none());
        assert_eq!(asm.finish_eof(), StreamEnd::Incomplete);
    }

    #[test]
    fn byte_cap_is_enforced_without_partial_apply() {
        let now = base();
        let mut asm = StreamAssembler::with_limits(StreamLimits::new(1_000, 8));
        asm.push(text("12345"), now).unwrap();
        let err = asm.push(text("6789"), now).unwrap_err();
        assert_eq!(
            err,
            StreamError::ByteCapExceeded {
                received: 9,
                limit: 8
            }
        );
        assert_eq!(
            asm.text(),
            "12345",
            "chunk vượt trần không được ghi một phần"
        );
        assert_eq!(asm.total_bytes(), 5);
        assert_eq!(asm.accepted_events(), 1);
        assert!(matches!(asm.finish_eof(), StreamEnd::Failed(_)));
    }

    #[test]
    fn deadline_counts_from_first_byte() {
        let start = base();
        let mut asm = StreamAssembler::with_limits(StreamLimits::new(1_000, usize::MAX / 2));
        // Chưa có byte nào thì đồng hồ chưa chạy.
        assert!(!asm.is_expired(start + Duration::from_secs(10)));
        asm.push(text("a"), start).unwrap();
        assert!(!asm.is_expired(start + Duration::from_millis(900)));
        assert!(asm.is_expired(start + Duration::from_millis(1_001)));
        let err = asm
            .push(text("b"), start + Duration::from_millis(1_500))
            .unwrap_err();
        assert_eq!(err, StreamError::DeadlineExceeded { deadline_ms: 1_000 });
        assert_eq!(asm.text(), "a");
    }

    #[test]
    fn cancel_is_terminal() {
        let now = base();
        let mut asm = StreamAssembler::new();
        asm.push(text("dở"), now).unwrap();
        asm.cancel();
        let err = asm.push(text("dang"), now).unwrap_err();
        assert!(matches!(err, StreamError::StreamClosed { .. }));
        assert_eq!(asm.finish_eof(), StreamEnd::Failed(StreamError::Cancelled));
        assert!(asm.assembled_final().is_none());
        assert_eq!(asm.accepted_events(), 1);
    }

    #[test]
    fn incomplete_tool_arguments_are_never_surfaced() {
        let now = base();
        let mut asm = StreamAssembler::new();
        asm.push(call(0, "call_a", "need_files", "{\"paths\":[\"cont"), now)
            .unwrap();
        let end = asm.push(
            StreamEvent::Finish {
                reason: FinishReason::Stop,
            },
            now,
        );
        assert_eq!(
            end.unwrap_err(),
            StreamError::IncompleteToolArguments { index: 0 }
        );
        assert!(asm.completed_tool_calls().is_empty());
        assert!(asm.assembled_final().is_none());
        assert!(matches!(
            asm.finish_eof(),
            StreamEnd::Failed(StreamError::IncompleteToolArguments { index: 0 })
        ));
    }

    #[test]
    fn explicit_tool_call_done_surfaces_call_before_finish() {
        let now = base();
        let mut asm = StreamAssembler::new();
        asm.push(call(0, "call_a", "need_files", "{\"paths\":[]}"), now)
            .unwrap();
        asm.push(StreamEvent::ToolCallDone { index: 0 }, now)
            .unwrap();
        assert_eq!(asm.completed_tool_calls().len(), 1);
        assert_eq!(asm.completed_tool_calls()[0].arguments, "{\"paths\":[]}");
        // Nhưng chưa có finish thì vẫn chưa có final.
        assert!(asm.assembled_final().is_none());
    }

    #[test]
    fn error_event_is_terminal_and_never_retries() {
        let now = base();
        let mut asm = StreamAssembler::new();
        asm.push(text("mở đầu"), now).unwrap();
        let err = asm
            .push(
                StreamEvent::Error {
                    message: "upstream 502".to_string(),
                },
                now,
            )
            .unwrap_err();
        assert_eq!(err, StreamError::ProviderError("upstream 502".to_string()));

        let accepted_after_error = asm.accepted_events();
        for _ in 0..3 {
            let again = asm.push(text("thử lại"), now).unwrap_err();
            assert!(matches!(again, StreamError::StreamClosed { .. }));
        }
        assert_eq!(
            asm.accepted_events(),
            accepted_after_error,
            "không được có retry/counter nội bộ nào tăng sau lỗi"
        );
        assert_eq!(asm.text(), "mở đầu");
        assert!(matches!(asm.finish_eof(), StreamEnd::Failed(_)));
    }

    #[test]
    fn finish_reason_length_is_not_success() {
        let now = base();
        let mut asm = StreamAssembler::new();
        asm.push(text("{\"protocol_version\": 2, \"type\": \"fin"), now)
            .unwrap();
        asm.push(
            StreamEvent::Finish {
                reason: FinishReason::Length,
            },
            now,
        )
        .unwrap();
        assert!(asm.assembled_final().is_none());
        assert_eq!(asm.finish_eof(), StreamEnd::Truncated(FinishReason::Length));
    }

    #[test]
    fn text_after_tool_call_keeps_arrival_order() {
        let now = base();
        let mut asm = StreamAssembler::new();
        asm.push(text("Trước "), now).unwrap();
        asm.push(call(0, "call_a", "need_files", "{}"), now)
            .unwrap();
        asm.push(text("sau."), now).unwrap();
        asm.push(
            StreamEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
            now,
        )
        .unwrap();

        let final_stream = asm.assembled_final().unwrap();
        assert_eq!(final_stream.text, "Trước sau.");
        assert_eq!(
            final_stream.parts,
            vec![
                StreamPart::Text("Trước ".to_string()),
                StreamPart::ToolCall { index: 0 },
                StreamPart::Text("sau.".to_string()),
            ]
        );
    }

    #[test]
    fn text_arriving_after_finish_is_rejected() {
        let now = base();
        let mut asm = StreamAssembler::new();
        asm.push(
            StreamEvent::Finish {
                reason: FinishReason::Stop,
            },
            now,
        )
        .unwrap();
        let err = asm.push(text("muộn"), now).unwrap_err();
        assert!(matches!(err, StreamError::StreamClosed { .. }));
        assert_eq!(asm.text(), "");
    }

    #[test]
    fn sse_buffer_handles_split_lines_and_done_marker() {
        let now = base();
        let mut asm = StreamAssembler::new();
        let applied = asm
            .push_sse_buffer("data: {\"choices\":[{\"delta\":{\"content\":\"Đườ", now)
            .unwrap();
        assert_eq!(applied, 0, "dòng chưa kết thúc thì chưa xử lý");
        assert_eq!(asm.text(), "");
        let applied = asm
            .push_sse_buffer(
                "ng \"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                now,
            )
            .unwrap();
        assert_eq!(applied, 2);
        assert!(!asm.saw_done());
        let done = asm.push_sse_buffer("data: [DONE]\n\n", now).unwrap();
        assert_eq!(done, 0);
        assert!(asm.saw_done());
        assert_eq!(asm.assembled_final().unwrap().text, "Đường ");
    }

    // `saw_done` chỉ được ghi trong `push_sse_buffer`; thêm test riêng để chắc
    // `[DONE]` đơn thuần không tạo final.
    #[test]
    fn done_marker_alone_is_not_a_final() {
        let now = base();
        let mut asm = StreamAssembler::new();
        asm.push_sse_buffer(
            "data: {\"choices\":[{\"delta\":{\"content\":\"cụt\"}}]}\n\ndata: [DONE]\n\n",
            now,
        )
        .unwrap();
        assert!(asm.saw_done());
        assert_eq!(asm.finish_eof(), StreamEnd::Incomplete);
    }

    #[test]
    fn malformed_chunk_is_terminal() {
        let now = base();
        let mut asm = StreamAssembler::new();
        let err = asm
            .push_sse_buffer("data: {\"choices\": [not json\n\n", now)
            .unwrap_err();
        assert!(matches!(err, StreamError::MalformedChunk(_)));
        assert!(matches!(
            asm.push_sse_buffer("data: {\"choices\":[]}\n\n", now),
            Err(StreamError::StreamClosed { .. })
        ));
    }
}
