//! Ghi vết panic ra tệp để lần "ứng dụng tự tắt ngang" sau còn bằng chứng.
//!
//! Khi chơi thật, người dùng báo app **đứng rồi biến mất** nhưng không có log nào
//! (không WER, không CrashDump, `pending_plans` rỗng, mọi turn đều `committed`).
//! Nguyên nhân: `main.rs` không cài panic hook và `tracing` chỉ ghi ra stdout — bản
//! release chạy bằng double-click thì stdout không đi đâu cả, nên một `panic!` trong
//! worker thread/UI thread biến mất không dấu vết (NHAT-KY 181).
//!
//! Tệp này **không** chứa mã GUI và không import `crate::ui::*` (bất biến 1): nó chỉ
//! nhận một đường dẫn thư mục, tạo `<dir>/panic.log` và nối thêm một khối văn bản.
//! Ghi lỗi không bao giờ panic tiếp — nếu đĩa hỏng thì im lặng bỏ qua, vì hook panic
//! mà panic lại sẽ làm tiến trình abort ngay giữa lúc đang cần thông tin nhất.

use std::io::Write;
use std::path::{Path, PathBuf};

/// Tên tệp vết panic trong thư mục log.
pub const PANIC_LOG_FILE_NAME: &str = "panic.log";

/// Đường dẫn tệp vết panic trong `dir`.
pub fn panic_log_path(dir: &Path) -> PathBuf {
    dir.join(PANIC_LOG_FILE_NAME)
}

/// Nối một khối văn bản vào `<dir>/panic.log`, tự tạo thư mục nếu chưa có.
///
/// Trả về đường dẫn đã ghi, hoặc lỗi I/O để nơi gọi quyết định im lặng hay không.
pub fn append_panic_record(dir: &Path, record: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = panic_log_path(dir);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    file.write_all(record.as_bytes())?;
    file.write_all(b"\n")?;
    file.flush()?;
    Ok(path)
}

/// Dựng nội dung một khối vết panic từ thông tin hook nhận được.
///
/// Tách khỏi [`install`] để test được mà không cần chạm vào hook toàn cục.
pub fn format_panic_record(
    location: Option<&str>,
    thread_name: Option<&str>,
    payload: &str,
    at_unix_secs: u64,
) -> String {
    format!(
        "=== panic @ unix {at_unix_secs} ===\n\
         thread: {}\n\
         location: {}\n\
         payload: {}\n",
        thread_name.unwrap_or("<không tên>"),
        location.unwrap_or("<không rõ>"),
        payload
    )
}

/// Cài panic hook ghi thêm vào `<log_dir>/panic.log` rồi gọi hook mặc định.
///
/// Gọi **một lần** ở đầu `main`. `log_dir` thường là
/// `AppPaths::logs_dir()`; hàm tự tạo thư mục khi cần.
pub fn install(log_dir: PathBuf) {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()));
        let thread_name = std::thread::current().name().map(str::to_string);
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<payload không phải chuỗi>".to_string()
        };
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let record = format_panic_record(location.as_deref(), thread_name.as_deref(), &payload, at);
        let _ = append_panic_record(&log_dir, &record);
        default_hook(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_log_path_joins_file_name() {
        let dir = Path::new("C:/tmp/logs");
        assert_eq!(panic_log_path(dir), PathBuf::from("C:/tmp/logs/panic.log"));
    }

    #[test]
    fn format_record_keeps_every_field_and_marks_unknowns() {
        let text = format_panic_record(
            Some("src/engine/turn_runner.rs:42:9"),
            Some("worker"),
            "index out of bounds",
            1_767_225_600,
        );
        assert!(text.contains("unix 1767225600"));
        assert!(text.contains("thread: worker"));
        assert!(text.contains("src/engine/turn_runner.rs:42:9"));
        assert!(text.contains("payload: index out of bounds"));

        let bare = format_panic_record(None, None, "boom", 0);
        assert!(bare.contains("thread: <không tên>"));
        assert!(bare.contains("location: <không rõ>"));
        assert!(bare.contains("payload: boom"));
    }

    #[test]
    fn append_creates_directory_and_appends_across_calls() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("nested").join("logs");
        // Ghi hai lần để chắc chắn tệp được **nối**, không bị ghi đè.
        append_panic_record(&logs, "lần 1").unwrap();
        let path = append_panic_record(&logs, "lần 2").unwrap();
        assert_eq!(path, panic_log_path(&logs));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("lần 1"), "bản ghi cũ phải còn: {text:?}");
        assert!(text.contains("lần 2"), "bản ghi mới phải có: {text:?}");
    }
}
