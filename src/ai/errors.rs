use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AiAdapterError {
    #[error("Transport error: {0}")]
    Transport(String),

    #[error("API error: {0}")]
    Api(String),

    #[error("Network error: {0}")]
    Network(String),

    #[error("Serialization error: {0}")]
    Serialization(String),

    #[error("Request timed out")]
    Timeout,

    #[error("Rate limited (HTTP 429): {0}")]
    RateLimited(String),

    #[error("Unauthorized (HTTP 401): invalid or missing API key")]
    Unauthorized,

    #[error("Forbidden (HTTP 403): access denied")]
    Forbidden,

    #[error("Context length exceeded: {0}")]
    ContextLengthExceeded(String),

    #[error("Configuration error: {0}")]
    Configuration(String),

    #[error("Model not found: {0}")]
    ModelNotFound(String),

    #[error("Malformed response from model: {0}")]
    MalformedResponse(String),

    #[error("Response body exceeded size limit ({0} bytes)")]
    ResponseTooLarge(usize),

    #[error("Operation cancelled by user or deadline")]
    Cancelled,
}

impl AiAdapterError {
    /// Mô tả **an toàn để hiển thị** cho người chơi: chỉ nêu loại sự cố, không bao
    /// giờ chèn nội dung thô của provider.
    ///
    /// Vì sao không dùng `Display`: mọi biến thể đều bọc thông điệp gốc của provider
    /// (`{0}`), mà body lỗi 401/403 thường chứa nguyên văn khoá API. Chuỗi này là
    /// nguồn duy nhất đi vào `UserFacingError::network` và `attempt_journal`, nên nó
    /// phải **không** chứa `sk-`, không chứa `api key`, và không chứa body provider.
    pub fn user_facing_reason(&self) -> &'static str {
        match self {
            Self::Transport(_) | Self::Network(_) => "không kết nối được tới máy chủ AI",
            Self::Api(_) => "máy chủ AI báo lỗi khi xử lý yêu cầu",
            Self::Serialization(_) => "không đọc được dữ liệu máy chủ AI trả về",
            Self::Timeout => "máy chủ AI phản hồi quá lâu",
            Self::RateLimited(_) => "máy chủ AI đang giới hạn số yêu cầu, hãy thử lại sau",
            Self::Unauthorized => "khoá truy cập AI không hợp lệ hoặc đã bị thu hồi",
            Self::Forbidden => "tài khoản AI không có quyền dùng mô hình này",
            Self::ContextLengthExceeded(_) => "ngữ cảnh gửi đi vượt quá giới hạn của mô hình",
            Self::Configuration(_) => "cấu hình nhà cung cấp AI chưa đúng",
            Self::ModelNotFound(_) => "không tìm thấy mô hình đã chọn",
            Self::MalformedResponse(_) => "mô hình trả về dữ liệu không đúng định dạng",
            Self::ResponseTooLarge(_) => "phản hồi của mô hình vượt quá giới hạn kích thước",
            Self::Cancelled => "yêu cầu đã bị huỷ",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Không biến thể nào được để lộ khoá hay nhắc tới "api key" qua chuỗi hiển thị.
    #[test]
    fn user_facing_reason_never_leaks_credentials() {
        let leaked_key = "sk-live-leakcheck0123456789abcdef";
        let samples = [
            AiAdapterError::Transport(format!("Authorization: Bearer {leaked_key}")),
            AiAdapterError::Api(format!("401 Unauthorized: invalid api key {leaked_key}")),
            AiAdapterError::Network(format!("dns fail {leaked_key}")),
            AiAdapterError::Serialization(String::new()),
            AiAdapterError::Timeout,
            AiAdapterError::RateLimited(String::new()),
            AiAdapterError::Unauthorized,
            AiAdapterError::Forbidden,
            AiAdapterError::ContextLengthExceeded(String::new()),
            AiAdapterError::Configuration(String::new()),
            AiAdapterError::ModelNotFound(String::new()),
            AiAdapterError::MalformedResponse(String::new()),
            AiAdapterError::ResponseTooLarge(1),
            AiAdapterError::Cancelled,
        ];
        for sample in &samples {
            let text = sample.user_facing_reason().to_lowercase();
            assert!(!text.contains("sk-"), "lộ tiền tố khoá: {text}");
            assert!(!text.contains("api key"), "lộ chi tiết khoá: {text}");
            assert!(!text.contains("bearer"), "lộ header: {text}");
            assert!(!text.is_empty(), "thiếu mô tả cho {sample:?}");
        }
    }
}
