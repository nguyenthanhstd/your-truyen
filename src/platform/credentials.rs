//! Lưu/đọc/xóa API key trong kho khóa hệ điều hành (T30).
//!
//! Bất biến: **không bao giờ** ghi khóa dạng plaintext vào TOML, SQLite, save hay tệp export.
//! Khi kho khóa thiếu/locked/lỗi, app báo trạng thái rõ và cho phép nhập khóa dùng trong
//! phiên (`SessionSecretStore`) — không âm thầm hạ cấp xuống lưu tệp.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use thiserror::Error;

/// Tên service dùng khi tạo entry trong kho khóa hệ điều hành.
pub const KEYRING_SERVICE_NAME: &str = "your-truyen-nt-studio";

/// Lỗi của kho khóa. Không chứa giá trị khóa để tránh rò rỉ qua log.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SecretStoreError {
    #[error("Không tìm thấy khóa API cho provider '{0}' trong kho khóa")]
    KeyNotFound(String),

    #[error("Kho khóa hệ điều hành đang bị khóa, không khả dụng hoặc bị từ chối truy cập")]
    KeyringUnavailable,

    #[error("Kho khóa lỗi backend: {0}")]
    BackendFailure(String),
}

/// Trạng thái khả dụng của kho khóa, hiển thị được trên UI Cài đặt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretStoreStatus {
    /// Kho khóa hệ điều hành sẵn sàng đọc/ghi.
    Available,
    /// Kho khóa tồn tại nhưng đang bị khóa (ví dụ keychain chưa mở).
    Locked,
    /// Nền tảng không có kho khóa hoặc không khởi tạo được.
    Unavailable,
    /// Lỗi cụ thể từ backend.
    Error(String),
}

impl SecretStoreStatus {
    /// Có dùng được để lưu khóa lâu dài hay không.
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }

    /// Mã ổn định để log/telemetry, không chứa dữ liệu người dùng.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Locked => "locked",
            Self::Unavailable => "unavailable",
            Self::Error(_) => "error",
        }
    }

    /// Thông điệp tiếng Việt cho người chơi.
    pub fn message_vi(&self) -> String {
        match self {
            Self::Available => "Kho khóa hệ điều hành sẵn sàng.".to_string(),
            Self::Locked => {
                "Kho khóa hệ điều hành đang bị khóa. Mở khóa rồi thử lại, hoặc nhập khóa dùng cho phiên này."
                    .to_string()
            }
            Self::Unavailable => {
                "Máy này không có kho khóa hệ điều hành. Khóa chỉ dùng được trong phiên hiện tại."
                    .to_string()
            }
            Self::Error(detail) => format!("Kho khóa lỗi: {detail}"),
        }
    }
}

/// Hợp đồng lưu khóa API theo từng provider id.
pub trait SecretStore: Send + Sync {
    /// Đọc khóa; `Ok(None)` khi chưa từng lưu.
    fn get_api_key(&self, provider_id: &str) -> Result<Option<String>, SecretStoreError>;
    /// Ghi (hoặc ghi đè) khóa; giá trị được trim trước khi lưu.
    fn set_api_key(&self, provider_id: &str, api_key: &str) -> Result<(), SecretStoreError>;
    /// Xóa khóa; trả `true` nếu thực sự có khóa bị xóa.
    fn delete_api_key(&self, provider_id: &str) -> Result<bool, SecretStoreError>;
    /// Trạng thái khả dụng hiện tại của backend.
    fn status(&self) -> SecretStoreStatus;
}

/// Chuẩn hóa khóa trước khi lưu: bỏ khoảng trắng và xuống dòng do copy/paste.
pub fn normalize_api_key(raw: &str) -> &str {
    raw.trim()
}

/// Kho khóa hệ điều hành thật (Windows Credential Manager / macOS Keychain / Secret Service).
#[derive(Debug, Clone)]
pub struct KeyringSecretStore {
    service: String,
}

impl KeyringSecretStore {
    /// Tạo store với tên service mặc định của ứng dụng.
    pub fn new() -> Self {
        Self {
            service: KEYRING_SERVICE_NAME.to_string(),
        }
    }

    /// Tạo store với tên service tùy chỉnh (dùng cho test hoặc bản portable).
    pub fn with_service(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }

    /// Tên service đang dùng.
    pub fn service(&self) -> &str {
        &self.service
    }

    fn entry(&self, provider_id: &str) -> Result<keyring::Entry, SecretStoreError> {
        keyring::Entry::new(&self.service, provider_id).map_err(map_keyring_error)
    }
}

impl Default for KeyringSecretStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Ánh xạ lỗi `keyring` sang lỗi miền ứng dụng, không kèm dữ liệu khóa.
fn map_keyring_error(err: keyring::Error) -> SecretStoreError {
    match err {
        keyring::Error::NoEntry => SecretStoreError::KeyNotFound(String::new()),
        keyring::Error::NoStorageAccess(_) | keyring::Error::NoDefaultStore => {
            SecretStoreError::KeyringUnavailable
        }
        other => SecretStoreError::BackendFailure(other.to_string()),
    }
}

impl SecretStore for KeyringSecretStore {
    fn get_api_key(&self, provider_id: &str) -> Result<Option<String>, SecretStoreError> {
        let entry = self.entry(provider_id)?;
        match entry.get_password() {
            Ok(password) => Ok(Some(password)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(map_keyring_error(err)),
        }
    }

    fn set_api_key(&self, provider_id: &str, api_key: &str) -> Result<(), SecretStoreError> {
        let entry = self.entry(provider_id)?;
        entry
            .set_password(normalize_api_key(api_key))
            .map_err(map_keyring_error)
    }

    fn delete_api_key(&self, provider_id: &str) -> Result<bool, SecretStoreError> {
        let entry = self.entry(provider_id)?;
        match entry.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(err) => Err(map_keyring_error(err)),
        }
    }

    fn status(&self) -> SecretStoreStatus {
        match keyring::Entry::store_status() {
            Ok(()) => SecretStoreStatus::Available,
            Err(keyring::Error::NoStorageAccess(_)) => SecretStoreStatus::Locked,
            Err(keyring::Error::NoDefaultStore) => SecretStoreStatus::Unavailable,
            Err(err) => SecretStoreStatus::Error(err.to_string()),
        }
    }
}

/// Kho khóa chỉ sống trong phiên chạy: dùng khi kho hệ điều hành thiếu/locked.
///
/// Không ghi ra đĩa nên không vi phạm bất biến "không plaintext fallback".
#[derive(Clone, Default)]
pub struct SessionSecretStore {
    storage: Arc<Mutex<BTreeMap<String, String>>>,
}

impl SessionSecretStore {
    /// Tạo kho rỗng.
    pub fn new() -> Self {
        Self::default()
    }

    /// Xóa toàn bộ khóa trong phiên (dùng khi đăng xuất/đổi profile).
    pub fn clear(&self) {
        if let Ok(mut map) = self.storage.lock() {
            map.clear();
        }
    }

    /// Số khóa đang giữ trong phiên.
    pub fn len(&self) -> usize {
        self.storage.lock().map(|m| m.len()).unwrap_or(0)
    }

    /// Không còn khóa nào trong phiên.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl SecretStore for SessionSecretStore {
    fn get_api_key(&self, provider_id: &str) -> Result<Option<String>, SecretStoreError> {
        let map = self
            .storage
            .lock()
            .map_err(|_| SecretStoreError::BackendFailure("kho phiên bị poison".to_string()))?;
        Ok(map.get(provider_id).cloned())
    }

    fn set_api_key(&self, provider_id: &str, api_key: &str) -> Result<(), SecretStoreError> {
        let mut map = self
            .storage
            .lock()
            .map_err(|_| SecretStoreError::BackendFailure("kho phiên bị poison".to_string()))?;
        map.insert(
            provider_id.to_string(),
            normalize_api_key(api_key).to_string(),
        );
        Ok(())
    }

    fn delete_api_key(&self, provider_id: &str) -> Result<bool, SecretStoreError> {
        let mut map = self
            .storage
            .lock()
            .map_err(|_| SecretStoreError::BackendFailure("kho phiên bị poison".to_string()))?;
        Ok(map.remove(provider_id).is_some())
    }

    fn status(&self) -> SecretStoreStatus {
        SecretStoreStatus::Unavailable
    }
}

/// `Debug` tự viết để khóa luôn bị che, không lộ qua log/panic message.
impl fmt::Debug for SessionSecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted: BTreeMap<String, &'static str> = self
            .storage
            .lock()
            .map(|map| map.keys().map(|k| (k.clone(), "[REDACTED]")).collect())
            .unwrap_or_default();
        f.debug_struct("SessionSecretStore")
            .field("keys", &redacted)
            .finish()
    }
}

/// Chọn backend phù hợp: kho hệ điều hành nếu dùng được, ngược lại kho phiên.
///
/// Trả kèm trạng thái để UI hiển thị đúng lý do (thiếu/locked/lỗi).
pub fn resolve_secret_store() -> (Arc<dyn SecretStore>, SecretStoreStatus) {
    let keyring = KeyringSecretStore::new();
    let status = keyring.status();
    if status.is_available() {
        (Arc::new(keyring), status)
    } else {
        (Arc::new(SessionSecretStore::new()), status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_trims_whitespace_and_newlines() {
        assert_eq!(normalize_api_key("  \r\nsk-abc \t\n"), "sk-abc");
        assert_eq!(normalize_api_key(""), "");
    }

    #[test]
    fn session_store_roundtrip_and_delete() {
        let store = SessionSecretStore::new();
        assert_eq!(store.get_api_key("p1").unwrap(), None);
        store.set_api_key("p1", "  sk-1  ").unwrap();
        assert_eq!(store.get_api_key("p1").unwrap().as_deref(), Some("sk-1"));
        assert!(store.delete_api_key("p1").unwrap());
        assert!(!store.delete_api_key("p1").unwrap());
        assert_eq!(store.get_api_key("p1").unwrap(), None);
    }

    #[test]
    fn session_store_isolates_providers() {
        let store = SessionSecretStore::new();
        store.set_api_key("a", "key_a").unwrap();
        store.set_api_key("b", "key_b").unwrap();
        assert_eq!(store.get_api_key("a").unwrap().as_deref(), Some("key_a"));
        assert_eq!(store.get_api_key("b").unwrap().as_deref(), Some("key_b"));
        assert_eq!(store.len(), 2);
        store.clear();
        assert!(store.is_empty());
    }

    #[test]
    fn session_store_debug_redacts_secret() {
        let store = SessionSecretStore::new();
        store.set_api_key("p", "super-secret-value").unwrap();
        let rendered = format!("{store:?}");
        assert!(!rendered.contains("super-secret-value"));
        assert!(rendered.contains("[REDACTED]"));
    }

    #[test]
    fn session_store_status_is_unavailable() {
        let store = SessionSecretStore::new();
        assert_eq!(store.status(), SecretStoreStatus::Unavailable);
        assert!(!store.status().is_available());
    }

    #[test]
    fn status_codes_and_messages_are_stable() {
        assert_eq!(SecretStoreStatus::Available.as_str(), "available");
        assert_eq!(SecretStoreStatus::Locked.as_str(), "locked");
        assert_eq!(SecretStoreStatus::Unavailable.as_str(), "unavailable");
        assert_eq!(SecretStoreStatus::Error("x".into()).as_str(), "error");
        assert!(SecretStoreStatus::Available.is_available());
        assert!(!SecretStoreStatus::Locked.is_available());
        assert!(SecretStoreStatus::Locked.message_vi().contains("bị khóa"));
        assert!(
            SecretStoreStatus::Error("boom".into())
                .message_vi()
                .contains("boom")
        );
    }

    #[test]
    fn resolve_secret_store_returns_usable_backend() {
        let (store, status) = resolve_secret_store();
        // Dù máy có kho khóa hay không, backend trả về phải dùng được.
        let probe = store.get_api_key("__probe_provider__");
        match status {
            SecretStoreStatus::Available => {
                assert!(matches!(
                    probe,
                    Ok(None) | Err(SecretStoreError::KeyNotFound(_))
                ));
            }
            _ => assert_eq!(probe.unwrap(), None),
        }
    }

    #[test]
    fn keyring_store_reports_service_name() {
        let store = KeyringSecretStore::with_service("test-service");
        assert_eq!(store.service(), "test-service");
        assert_eq!(KeyringSecretStore::new().service(), KEYRING_SERVICE_NAME);
    }
}
