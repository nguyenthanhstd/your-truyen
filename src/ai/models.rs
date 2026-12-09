//! Tự tải danh sách model từ endpoint OpenAI-compatible (T46).
//!
//! Vì sao tách khỏi `openai_compatible.rs`: phần lớn logic ở đây là *chính sách*
//! discovery — cache theo danh tính endpoint + credential, debounce chống gọi mỗi
//! keystroke, generation để bỏ response cũ, fallback nhập tay. Chính sách đó không
//! phụ thuộc SDK nào nên kiểm thử được thuần bằng dữ liệu, không cần mạng
//! (`.plan/15` §3). Toàn bộ cache là in-memory: không đọc/ghi đĩa ở module này.

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::ai::errors::AiAdapterError;
use crate::ai::provider::normalize_base_url;

/// Discovery **không bao giờ** tự chọn model đầu tiên sau khi tải xong.
///
/// Vì sao phải là hằng số hiển ngữ: chọn hộ model đầu tiên sẽ âm thầm đổi model
/// người chơi đang dùng (và mọi prompt đã build cho model cũ). Mọi caller phải đi
/// qua [`resolve_selection`] — hàm này trả `None` khi người dùng chưa chọn.
pub const DISCOVERY_NEVER_AUTO_SELECTS_FIRST: bool = true;

/// Khoảng cách tối thiểu giữa hai lần gọi discovery ra mạng.
///
/// 400 ms đủ để gõ xong một cụm ký tự mà vẫn cảm giác "tải ngay" khi dán URL.
pub const MIN_FETCH_INTERVAL: Duration = Duration::from_millis(400);

/// Chuỗi nhập phải đổi ít nhất ngần này ký tự mới đáng gọi mạng lại.
pub const MIN_QUERY_DELTA_CHARS: usize = 2;

/// TTL cache mặc định. Hết TTL thì lần mở danh sách sau tự tải lại.
pub const DEFAULT_CACHE_TTL_MS: u64 = 10 * 60 * 1000;

/// Trần kích thước body danh sách model (1 MiB) — cùng chuẩn với guard của adapter.
pub const MAX_MODELS_BODY_BYTES: usize = 1024 * 1024;

/// Thời điểm hiện tại tính bằng mili-giây Unix (0 nếu đồng hồ hệ thống lùi).
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Một model đọc được từ `GET /v1/models`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiscoveredModel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
}

impl DiscoveredModel {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            owned_by: None,
            created: None,
        }
    }
}

/// Khoá cache suy ra từ danh tính endpoint + credential.
///
/// Vì sao không dùng API key thô: cache nằm trong bộ nhớ app và có thể bị dump khi
/// debug; chỉ giữ **fingerprint SHA-256** là đủ phân biệt key mà không lộ bí mật.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModelCacheKey {
    provider_id: String,
    base_url: String,
    api_key_fingerprint: String,
}

impl ModelCacheKey {
    /// Chuẩn hoá base URL trước khi băm để `.../v1` và `.../v1/` dùng chung cache.
    pub fn new(provider_id: &str, base_url: &str, api_key: &str) -> Result<Self, AiAdapterError> {
        let normalized = normalize_base_url(base_url)?;
        Ok(Self {
            provider_id: provider_id.to_string(),
            base_url: normalized,
            api_key_fingerprint: fingerprint_secret(api_key),
        })
    }

    pub fn provider_id(&self) -> &str {
        &self.provider_id
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Fingerprint dạng hex của API key — an toàn để log.
    pub fn api_key_fingerprint(&self) -> &str {
        &self.api_key_fingerprint
    }
}

/// Băm một chiều phục vụ khoá cache. Không bao giờ trả lại chuỗi gốc.
fn fingerprint_secret(secret: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(secret.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Trạng thái hiển thị của khối "danh sách model".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ModelDiscoveryState {
    #[default]
    Idle,
    Loading,
    Loaded {
        models: Vec<DiscoveredModel>,
        fetched_at_unix_ms: u64,
    },
    Failed {
        message_vi: String,
        can_manual_entry: bool,
    },
}

impl ModelDiscoveryState {
    pub fn loaded(models: Vec<DiscoveredModel>, fetched_at_unix_ms: u64) -> Self {
        Self::Loaded {
            models,
            fetched_at_unix_ms,
        }
    }

    /// Mọi lỗi discovery đều còn đường nhập tay — không có lỗi nào chặn người dùng.
    pub fn failed(message_vi: impl Into<String>) -> Self {
        Self::Failed {
            message_vi: message_vi.into(),
            can_manual_entry: true,
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }

    pub fn models(&self) -> &[DiscoveredModel] {
        match self {
            Self::Loaded { models, .. } => models,
            _ => &[],
        }
    }

    /// Nhập tay còn dùng được khi chưa chọn gì, khi danh sách rỗng, hoặc khi lỗi.
    pub fn manual_entry_allowed(&self) -> bool {
        match self {
            Self::Idle => true,
            Self::Loading => false,
            Self::Loaded { models, .. } => models.is_empty(),
            Self::Failed {
                can_manual_entry, ..
            } => *can_manual_entry,
        }
    }
}

/// Nguồn của một kết quả discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelDiscoverySource {
    Cache,
    Network,
}

/// Kết quả một vòng discovery, kèm generation để caller phát hiện response cũ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDiscoveryOutcome {
    pub source: ModelDiscoverySource,
    pub state: ModelDiscoveryState,
    pub cache_generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEntry {
    models: Vec<DiscoveredModel>,
    fetched_at_unix_ms: u64,
}

/// Cache in-memory danh sách model, có generation chống response đến muộn.
#[derive(Debug)]
pub struct ModelDiscoveryCache {
    entries: BTreeMap<ModelCacheKey, CacheEntry>,
    generation: u64,
    ttl_ms: u64,
}

impl Default for ModelDiscoveryCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ModelDiscoveryCache {
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            generation: 0,
            ttl_ms: DEFAULT_CACHE_TTL_MS,
        }
    }

    pub fn with_ttl_ms(ttl_ms: u64) -> Self {
        Self {
            ttl_ms,
            ..Self::new()
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Trả về bản cache còn hạn (không cần gọi mạng lại).
    pub fn get(&self, key: &ModelCacheKey, now_ms: u64) -> Option<&CacheEntry> {
        let entry = self.entries.get(key)?;
        let fresh = now_ms.saturating_sub(entry.fetched_at_unix_ms) < self.ttl_ms;
        fresh.then_some(entry)
    }

    pub fn insert(&mut self, key: ModelCacheKey, models: Vec<DiscoveredModel>, now_ms: u64) {
        self.entries.insert(
            key,
            CacheEntry {
                models,
                fetched_at_unix_ms: now_ms,
            },
        );
    }

    /// Xoá sạch cache và tăng generation.
    ///
    /// Tăng generation là mấu chốt: response của request đã bắn **trước** thời điểm
    /// đổi key/profile mang generation cũ nên bị [`Self::is_stale_response`] loại.
    pub fn invalidate(&mut self) -> u64 {
        self.entries.clear();
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    /// Đổi API key ⇒ mọi kết quả cũ đều thuộc credential khác.
    pub fn invalidate_for_key_change(&mut self) -> u64 {
        self.invalidate()
    }

    /// Đổi profile/provider/base URL cũng làm danh sách cũ vô nghĩa.
    pub fn invalidate_for_profile_change(&mut self) -> u64 {
        self.invalidate()
    }

    /// Response mang generation cũ hơn generation hiện tại là response rác.
    pub fn is_stale_response(&self, generation: u64) -> bool {
        generation < self.generation
    }
}

/// Cổng debounce: chờ người dùng **im lặng** đủ lâu rồi mới cho bắn request.
///
/// Ghi nhận mốc hoạt động ở mỗi lần chuỗi nhập đổi, nên gõ liên tục (mỗi phím cách
/// nhau vài chục ms) không bao giờ vượt ngưỡng — chỉ khi ngừng gõ mới tải.
#[derive(Debug, Default)]
pub struct DebounceGate {
    last_fetch: Option<Instant>,
    last_query: Option<String>,
    last_activity: Option<Instant>,
    pending_query: Option<String>,
}

impl DebounceGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last_fetch(&self) -> Option<Instant> {
        self.last_fetch
    }

    /// Gọi mỗi khung hình (tick-driven). Chuỗi vừa đổi luôn bị chặn — phải chờ người
    /// dùng im lặng đủ `MIN_FETCH_INTERVAL` rồi mới xét tiếp, nên gõ phím liên tục
    /// không bao giờ bắn request nào.
    pub fn should_trigger(&mut self, query: &str, now: Instant) -> bool {
        if self.pending_query.as_deref() != Some(query) {
            self.pending_query = Some(query.to_string());
            self.last_activity = Some(now);
            return false;
        }
        let Some(last_activity) = self.last_activity else {
            return false;
        };
        if now.saturating_duration_since(last_activity) < MIN_FETCH_INTERVAL {
            return false;
        }
        match self.last_query.as_deref() {
            None => true,
            Some(previous) if previous == query => false,
            Some(previous) => {
                previous.chars().count().abs_diff(query.chars().count()) >= MIN_QUERY_DELTA_CHARS
            }
        }
    }

    /// Bỏ qua debounce cho hành động chủ động của người dùng ("Làm mới", mở cửa sổ).
    pub fn force_trigger(&mut self, query: &str, now: Instant) {
        self.record_fetch(query, now);
    }

    /// Gọi khi **thực sự** bắn request (kể cả đường "Làm mới" bỏ qua debounce).
    pub fn record_fetch(&mut self, query: &str, now: Instant) {
        self.last_fetch = Some(now);
        self.last_query = Some(query.to_string());
        self.pending_query = Some(query.to_string());
    }
}

/// Cổng debounce tối thiểu: chỉ dựa vào thời gian giữa hai lần gọi.
pub fn should_trigger_fetch(query: &str, last_fetch: Option<Instant>, now: Instant) -> bool {
    should_trigger_fetch_after(query, None, last_fetch, now)
}

/// Cổng debounce đầy đủ: cần đủ thời gian chờ **và** chuỗi nhập đổi đủ nhiều.
///
/// Nhờ vậy gõ từng ký tự (mỗi ký tự đổi 1 ký tự) không bao giờ bắn request, còn
/// dán cả URL hoặc bấm "Làm mới" thì vẫn tải ngay.
pub fn should_trigger_fetch_after(
    query: &str,
    previous_query: Option<&str>,
    last_fetch: Option<Instant>,
    now: Instant,
) -> bool {
    if let Some(last) = last_fetch
        && now.saturating_duration_since(last) < MIN_FETCH_INTERVAL
    {
        return false;
    }
    let Some(previous) = previous_query else {
        return true;
    };
    if previous == query {
        return false;
    }
    let delta = previous.chars().count().abs_diff(query.chars().count());
    delta >= MIN_QUERY_DELTA_CHARS
}

/// Một dịch vụ discovery hoàn chỉnh: cache + debounce + trạng thái hiện tại.
#[derive(Debug, Default)]
pub struct ModelDiscoveryService {
    cache: ModelDiscoveryCache,
    debounce: DebounceGate,
    state: ModelDiscoveryState,
}

impl ModelDiscoveryService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cache(&self) -> &ModelDiscoveryCache {
        &self.cache
    }

    pub fn state(&self) -> &ModelDiscoveryState {
        &self.state
    }

    pub fn generation(&self) -> u64 {
        self.cache.generation()
    }

    /// Đổi API key: xoá cache và tăng generation.
    ///
    /// Trả về generation mới để caller so sánh với token của request đang bay.
    pub fn invalidate_for_key_change(&mut self) -> u64 {
        self.state = ModelDiscoveryState::Idle;
        self.cache.invalidate_for_key_change()
    }

    /// Đổi profile/provider/base URL: cùng ngữ nghĩa với đổi key.
    pub fn invalidate_for_profile_change(&mut self) -> u64 {
        self.state = ModelDiscoveryState::Idle;
        self.cache.invalidate_for_profile_change()
    }

    /// Response mang generation cũ hơn hiện tại là response rác.
    pub fn is_stale_response(&self, generation: u64) -> bool {
        self.cache.is_stale_response(generation)
    }

    /// Thử phục vụ từ cache. `None` nghĩa là phải gọi mạng.
    pub fn try_cache(&mut self, key: &ModelCacheKey, now_ms: u64) -> Option<ModelDiscoveryOutcome> {
        let entry = self.cache.get(key, now_ms)?;
        let state = ModelDiscoveryState::loaded(entry.models.clone(), entry.fetched_at_unix_ms);
        self.state = state.clone();
        Some(ModelDiscoveryOutcome {
            source: ModelDiscoverySource::Cache,
            state,
            cache_generation: self.cache.generation(),
        })
    }

    /// Xin phép bắn request. `Some(generation)` là token phải dùng khi hoàn tất.
    pub fn begin_fetch(&mut self, query: &str, now: Instant) -> Option<u64> {
        // Lần tải đầu tiên trong phiên là hành động chủ động (mở Cài đặt / bấm "Làm
        // mới"), không phải hệ quả của việc gõ phím ⇒ bỏ qua debounce.
        let first_ever = self.debounce.last_fetch().is_none();
        if !first_ever && !self.debounce.should_trigger(query, now) {
            return None;
        }
        self.debounce.record_fetch(query, now);
        self.state = ModelDiscoveryState::Loading;
        Some(self.cache.generation())
    }

    /// Ghi nhận kết quả mạng; trả `None` nếu response đã lỗi thời (đổi key/profile).
    pub fn complete_fetch(
        &mut self,
        key: ModelCacheKey,
        generation: u64,
        result: ModelDiscoveryState,
        now_ms: u64,
    ) -> Option<ModelDiscoveryOutcome> {
        if self.cache.is_stale_response(generation) {
            return None;
        }
        if let ModelDiscoveryState::Loaded { models, .. } = &result {
            // Danh sách rỗng vẫn cache: 404/empty phải ổn định, không gọi lại liên tục.
            self.cache.insert(key, models.clone(), now_ms);
        }
        self.state = result.clone();
        Some(ModelDiscoveryOutcome {
            source: ModelDiscoverySource::Network,
            state: result,
            cache_generation: self.cache.generation(),
        })
    }

    /// Người dùng nhập tay tên model: chấp nhận ngay, kể cả khi discovery đã lỗi.
    pub fn accept_manual_entry(&mut self, model_id: &str) -> Option<String> {
        let trimmed = model_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(trimmed.to_string())
    }
}

/// Lọc danh sách theo từ khoá, không phân biệt hoa/thường Unicode (tiếng Việt).
pub fn filter_models(models: &[DiscoveredModel], query: &str) -> Vec<DiscoveredModel> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return models.to_vec();
    }
    models
        .iter()
        .filter(|m| {
            m.id.to_lowercase().contains(&needle)
                || m.owned_by
                    .as_deref()
                    .map(|owner| owner.to_lowercase().contains(&needle))
                    .unwrap_or(false)
        })
        .cloned()
        .collect()
}

/// Chọn model đang dùng — **không** tự chọn hộ khi `current` là `None`.
pub fn resolve_selection(current: Option<&str>, models: &[DiscoveredModel]) -> Option<String> {
    let current = current?.trim();
    if current.is_empty() {
        return None;
    }
    models
        .iter()
        .find(|m| m.id == current)
        .map(|m| m.id.clone())
}

/// Ghép base URL với `/models`, chấp nhận cả base chưa có `/v1`.
pub fn models_endpoint(base_url: &str) -> Result<String, AiAdapterError> {
    Ok(format!("{}/models", normalize_base_url(base_url)?))
}

#[derive(serde::Deserialize)]
struct ModelsEnvelope {
    /// Không dùng `#[serde(default)]`: thiếu khoá `data` nghĩa là payload không phải danh
    /// sách model (ví dụ `{"error":{...}}`), phải rơi xuống nhánh báo lỗi bên dưới.
    data: Option<Vec<DiscoveredModel>>,
}

/// Đọc payload `GET /v1/models`; chấp nhận cả envelope `{ "data": [...] }` và mảng trần.
pub fn parse_models_payload(body: &str) -> Result<Vec<DiscoveredModel>, String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if let Ok(envelope) = serde_json::from_str::<ModelsEnvelope>(trimmed)
        && let Some(models) = envelope.data
    {
        return Ok(models);
    }
    if let Ok(models) = serde_json::from_str::<Vec<DiscoveredModel>>(trimmed) {
        return Ok(models);
    }
    let detail = serde_json::from_str::<serde_json::Value>(trimmed)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| "Payload danh sách model không đúng định dạng.".to_string());
    Err(detail)
}

/// Dịch mã lỗi HTTP thành trạng thái vẫn cho nhập tay.
pub fn failure_state_for_status(status: u16, body: &str) -> ModelDiscoveryState {
    let detail = parse_models_payload(body).err().unwrap_or_default();
    let suffix = if detail.is_empty() {
        String::new()
    } else {
        format!(" Chi tiết: {detail}")
    };
    let message = match status {
        401 => "API key không hợp lệ hoặc đã hết hạn (401).".to_string(),
        403 => "API key không có quyền xem danh sách model (403).".to_string(),
        404 => "Endpoint không cung cấp /v1/models (404).".to_string(),
        429 => "Bị giới hạn tần suất khi tải danh sách model (429).".to_string(),
        s if (500..600).contains(&s) => format!("Máy chủ AI lỗi {s} khi trả danh sách model."),
        s => format!("Không tải được danh sách model (HTTP {s})."),
    };
    ModelDiscoveryState::failed(format!(
        "{message}{suffix} Bạn vẫn có thể nhập model thủ công."
    ))
}

/// Gọi `GET {base}/v1/models` **một lần** (không retry) và trả trạng thái hiển thị.
pub async fn fetch_models(
    base_url: &str,
    api_key: &str,
    http: &reqwest::Client,
    timeout: Duration,
    cancel: &CancellationToken,
) -> ModelDiscoveryState {
    let endpoint = match models_endpoint(base_url) {
        Ok(url) => url,
        Err(err) => return ModelDiscoveryState::failed(err.to_string()),
    };

    let request = http
        .get(&endpoint)
        .header(reqwest::header::ACCEPT, "application/json")
        .bearer_auth(api_key);

    let response = tokio::select! {
        _ = cancel.cancelled() => return ModelDiscoveryState::failed("Đã huỷ tải danh sách model."),
        res = tokio::time::timeout(timeout, request.send()) => match res {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                return ModelDiscoveryState::failed(format!(
                    "Không kết nối được tới {endpoint}: {err} Bạn vẫn có thể nhập model thủ công."
                ));
            }
            Err(_) => {
                return ModelDiscoveryState::failed(
                    "Tải danh sách model quá thời gian chờ. Bạn vẫn có thể nhập model thủ công."
                        .to_string(),
                );
            }
        },
    };

    let status = response.status().as_u16();
    let body = tokio::select! {
        _ = cancel.cancelled() => return ModelDiscoveryState::failed("Đã huỷ tải danh sách model."),
        res = tokio::time::timeout(timeout, response.text()) => match res {
            Ok(Ok(text)) => text,
            Ok(Err(err)) => {
                return ModelDiscoveryState::failed(format!(
                    "Đọc phản hồi danh sách model thất bại: {err}"
                ));
            }
            Err(_) => {
                return ModelDiscoveryState::failed(
                    "Đọc phản hồi danh sách model quá thời gian chờ.".to_string(),
                );
            }
        },
    };

    if body.len() > MAX_MODELS_BODY_BYTES {
        return ModelDiscoveryState::failed(
            "Phản hồi danh sách model vượt quá 1 MiB. Bạn vẫn có thể nhập model thủ công."
                .to_string(),
        );
    }

    if !(200..300).contains(&status) {
        return failure_state_for_status(status, &body);
    }

    match parse_models_payload(&body) {
        Ok(models) => ModelDiscoveryState::loaded(models, now_unix_ms()),
        Err(detail) => ModelDiscoveryState::failed(format!(
            "Payload danh sách model hỏng: {detail} Bạn vẫn có thể nhập model thủ công."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_models() -> Vec<DiscoveredModel> {
        vec![
            DiscoveredModel::new("gpt-4o-mini"),
            DiscoveredModel::new("gpt-4o"),
            DiscoveredModel {
                id: "Sương-Mộng".to_string(),
                owned_by: Some("NT Studio".to_string()),
                created: Some(1_700_000_000),
            },
        ]
    }

    #[test]
    fn debounce_never_fires_on_each_keystroke() {
        let mut gate = DebounceGate::new();
        let start = Instant::now();
        let typed = "https://api.example.com/v1";
        let mut fired = 0;

        for (i, _) in typed.char_indices() {
            // Mỗi keystroke cách nhau 60 ms — nhanh hơn MIN_FETCH_INTERVAL.
            let now = start + Duration::from_millis(60 * (i as u64 + 1));
            let prefix = &typed[..=i];
            if gate.should_trigger(prefix, now) {
                gate.record_fetch(prefix, now);
                fired += 1;
            }
        }

        assert_eq!(fired, 0, "gõ phím không được bắn request nào");
        assert!(gate.last_fetch().is_none());
    }

    #[test]
    fn debounce_fires_after_interval_and_query_delta() {
        let start = Instant::now();
        let first = should_trigger_fetch("https://a", None, start);
        assert!(first, "lần đầu luôn được tải");

        // Đủ thời gian nhưng chuỗi chỉ đổi 1 ký tự ⇒ vẫn chưa tải.
        let now = start + Duration::from_millis(500);
        assert!(!should_trigger_fetch_after(
            "https://ab",
            Some("https://a"),
            Some(start),
            now
        ));

        // Đổi đủ lớn ⇒ tải.
        let now = start + Duration::from_millis(900);
        assert!(should_trigger_fetch_after(
            "https://example.com/v1",
            Some("https://ab"),
            Some(start),
            now
        ));
    }

    #[test]
    fn cache_key_never_contains_raw_api_key() {
        let key = ModelCacheKey::new("p1", "https://api.example.com/v1", "sk-super-secret")
            .expect("key hợp lệ");
        assert_ne!(key.api_key_fingerprint(), "sk-super-secret");
        assert_eq!(key.api_key_fingerprint().len(), 64, "phải là hex SHA-256");
        let dumped = format!("{key:?}");
        assert!(
            !dumped.contains("sk-super-secret"),
            "Debug không được lộ key: {dumped}"
        );
    }

    #[test]
    fn cache_hit_avoids_second_network_fetch() {
        let mut service = ModelDiscoveryService::new();
        let key = ModelCacheKey::new("p1", "https://api.example.com/v1", "sk-a").expect("key");
        let now_ms = 1_000;

        assert!(service.try_cache(&key, now_ms).is_none(), "cache còn rỗng");
        let generation = service
            .begin_fetch("https://api.example.com/v1", Instant::now())
            .expect("lần đầu được tải");
        let outcome = service
            .complete_fetch(
                key.clone(),
                generation,
                ModelDiscoveryState::loaded(sample_models(), now_ms),
                now_ms,
            )
            .expect("không lỗi thời");
        assert_eq!(outcome.source, ModelDiscoverySource::Network);

        let cached = service
            .try_cache(&key, now_ms + 10)
            .expect("phải trúng cache");
        assert_eq!(cached.source, ModelDiscoverySource::Cache);
        assert_eq!(cached.state.models().len(), 3);
    }

    #[test]
    fn cache_expires_after_ttl() {
        let mut cache = ModelDiscoveryCache::with_ttl_ms(1_000);
        let key = ModelCacheKey::new("p1", "https://api.example.com", "sk-a").expect("key");
        cache.insert(key.clone(), sample_models(), 0);
        assert!(cache.get(&key, 999).is_some());
        assert!(cache.get(&key, 1_000).is_none(), "quá TTL phải tải lại");
    }

    #[test]
    fn key_change_invalidates_cache_and_bumps_generation() {
        let mut cache = ModelDiscoveryCache::new();
        let key = ModelCacheKey::new("p1", "https://api.example.com", "sk-old").expect("key");
        cache.insert(key.clone(), sample_models(), 100);
        let before = cache.generation();

        let after = cache.invalidate_for_key_change();

        assert_eq!(after, before + 1, "generation phải tăng");
        assert!(cache.is_empty(), "cache phải rỗng sau khi đổi key");
        assert!(cache.get(&key, 101).is_none());
    }

    #[test]
    fn profile_change_bumps_generation_too() {
        let mut cache = ModelDiscoveryCache::new();
        let before = cache.generation();
        cache.insert(
            ModelCacheKey::new("p1", "https://api.example.com", "k").expect("key"),
            sample_models(),
            5,
        );
        assert_eq!(cache.invalidate_for_profile_change(), before + 1);
        assert!(cache.is_empty());
    }

    #[test]
    fn stale_response_is_discarded_after_invalidation() {
        let mut service = ModelDiscoveryService::new();
        let old_key = ModelCacheKey::new("p1", "https://api.example.com", "sk-old").expect("key");
        let generation = service
            .begin_fetch("https://api.example.com", Instant::now())
            .expect("được tải");

        // Người dùng đổi key trong lúc request cũ đang bay.
        service.cache.invalidate_for_key_change();
        assert!(service.cache.is_stale_response(generation));

        let discarded = service.complete_fetch(
            old_key,
            generation,
            ModelDiscoveryState::loaded(sample_models(), 42),
            42,
        );
        assert!(discarded.is_none(), "response cũ phải bị bỏ");
        assert!(
            service.cache().is_empty(),
            "response cũ không được ghi vào cache"
        );
    }

    #[test]
    fn not_found_allows_manual_entry() {
        let state = failure_state_for_status(404, r#"{"error":{"message":"not found"}}"#);
        assert!(state.manual_entry_allowed(), "404 vẫn phải nhập tay được");
        assert!(state.models().is_empty(), "404 không có model nào");
        let ModelDiscoveryState::Failed {
            message_vi,
            can_manual_entry,
        } = &state
        else {
            panic!("mong Failed, nhận {state:?}");
        };
        assert!(message_vi.contains("404"), "message: {message_vi}");
        assert!(message_vi.contains("thủ công"), "message: {message_vi}");
        assert!(*can_manual_entry);
    }

    #[test]
    fn empty_list_allows_manual_entry() {
        let state = ModelDiscoveryState::loaded(Vec::new(), 7);
        assert_eq!(state.models().len(), 0);
        assert!(
            state.manual_entry_allowed(),
            "danh sách rỗng vẫn phải nhập tay được"
        );
    }

    #[test]
    fn manual_entry_survives_failed_discovery() {
        let mut service = ModelDiscoveryService::new();
        let key = ModelCacheKey::new("p1", "https://api.example.com", "sk-a").expect("key");
        let generation = service
            .begin_fetch("https://api.example.com", Instant::now())
            .expect("được tải");
        service
            .complete_fetch(key, generation, failure_state_for_status(500, ""), 10)
            .expect("không lỗi thời");

        assert!(service.state().manual_entry_allowed());
        assert_eq!(
            service.accept_manual_entry("  my-local-model  ").as_deref(),
            Some("my-local-model")
        );
        assert_eq!(service.accept_manual_entry("   "), None);
    }

    #[test]
    fn filter_is_unicode_case_insensitive_with_vietnamese() {
        let models = sample_models();
        let lower = filter_models(&models, "sương");
        assert_eq!(lower.len(), 1);
        assert_eq!(lower[0].id, "Sương-Mộng");

        let upper = filter_models(&models, "SƯƠNG-mộng");
        assert_eq!(upper.len(), 1);
        assert_eq!(upper[0].id, "Sương-Mộng");

        let by_owner = filter_models(&models, "nt studio");
        assert_eq!(by_owner.len(), 1);

        assert_eq!(filter_models(&models, "").len(), 3);
        assert!(filter_models(&models, "khong-co").is_empty());
    }

    #[test]
    fn resolve_selection_never_auto_picks_first_model() {
        let models = sample_models();
        assert_eq!(
            resolve_selection(None, &models),
            None,
            "không được tự chọn model đầu tiên"
        );
        assert_eq!(resolve_selection(Some("   "), &models), None);
        assert_eq!(
            resolve_selection(Some("gpt-4o"), &models).as_deref(),
            Some("gpt-4o")
        );
        assert_eq!(
            resolve_selection(Some("khong-ton-tai"), &models),
            None,
            "model đã mất thì trả None, không lấy index 0"
        );
        // Hằng số hiển ngữ: discovery không bao giờ tự chọn model đầu tiên.
        const { assert!(DISCOVERY_NEVER_AUTO_SELECTS_FIRST) };
    }

    #[test]
    fn payload_parsing_handles_envelope_array_and_garbage() {
        let envelope = parse_models_payload(
            r#"{"object":"list","data":[{"id":"a","owned_by":"nt","created":1},{"id":"b"}]}"#,
        )
        .expect("envelope hợp lệ");
        assert_eq!(envelope.len(), 2);
        assert_eq!(envelope[0].owned_by.as_deref(), Some("nt"));
        assert_eq!(envelope[1].created, None);

        let bare = parse_models_payload(r#"[{"id":"x"}]"#).expect("mảng trần hợp lệ");
        assert_eq!(bare.len(), 1);

        assert!(
            parse_models_payload("")
                .expect("body rỗng = rỗng")
                .is_empty()
        );
        assert!(parse_models_payload("<html>404</html>").is_err());
        assert_eq!(
            parse_models_payload(r#"{"error":{"message":"boom"}}"#).unwrap_err(),
            "boom"
        );
    }

    #[test]
    fn models_endpoint_normalizes_base_url() {
        assert_eq!(
            models_endpoint("https://api.example.com").expect("url"),
            "https://api.example.com/v1/models"
        );
        assert_eq!(
            models_endpoint("https://api.example.com/v1/").expect("url"),
            "https://api.example.com/v1/models"
        );
        assert!(models_endpoint("ftp://api.example.com").is_err());
    }
}
