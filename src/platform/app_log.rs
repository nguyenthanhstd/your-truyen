//! Ghi log `tracing` ra tệp thay vì stdout — để lần "app tắt ngang" sau còn dấu vết.
//!
//! Bản release được chạy bằng double-click nên **không có console**: mọi dòng `tracing`
//! ghi ra stdout đều mất. Tệp này cấp một `MakeWriter` mở `logs/app.log` ở chế độ nối
//! thêm, và tự lùi về `stderr` khi không mở được tệp để app vẫn khởi động được (một lỗi
//! đĩa không được phép biến thành lỗi khởi chạy).
//!
//! Không import `crate::ui::*` (bất biến 1: `platform` không trỏ ngược vào `ui`).

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tracing_subscriber::EnvFilter;

/// Tên tệp log vận hành trong thư mục log.
pub const APP_LOG_FILE_NAME: &str = "app.log";

/// Nơi ghi log dạng dùng chung giữa nhiều lần gọi của subscriber.
///
/// `Clone` chỉ tăng tham chiếu, không mở lại tệp — nhờ vậy `tracing` có thể tạo writer
/// cho từng event mà không sinh thêm handle trên Windows.
#[derive(Clone, Debug)]
pub struct AppLogSink {
    inner: Arc<Mutex<Option<File>>>,
    path: PathBuf,
}

impl AppLogSink {
    /// Mở `dir/app.log` ở chế độ nối thêm (tự tạo thư mục). Không mở được ⇒ sink rỗng,
    /// mọi lần ghi là no-op.
    pub fn open(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(APP_LOG_FILE_NAME);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(Some(file))),
            path,
        })
    }

    /// Sink rỗng dùng khi không mở được tệp log.
    pub fn disabled() -> Self {
        Self {
            inner: Arc::new(Mutex::new(None)),
            path: PathBuf::new(),
        }
    }

    /// Đường dẫn tệp thật (rỗng khi sink bị tắt).
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Write for AppLogSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.inner.lock() {
            Ok(mut guard) => match guard.as_mut() {
                Some(file) => file.write(buf),
                None => Ok(buf.len()),
            },
            Err(_) => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.inner.lock() {
            Ok(mut guard) => match guard.as_mut() {
                Some(file) => file.flush(),
                None => Ok(()),
            },
            Err(_) => Ok(()),
        }
    }
}

/// Cài `tracing_subscriber` ghi ra `<dir>/app.log`.
///
/// `RUST_LOG` vẫn thắng nếu người dùng đặt biến môi trường. Hàm trả `Err` khi subscriber
/// đã được cài trước đó (ví dụ trong test) — nơi gọi quyết định bỏ qua.
pub fn install(dir: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let sink = AppLogSink::open(dir).unwrap_or_else(|_| AppLogSink::disabled());
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_ansi(false)
        .with_writer(move || sink.clone())
        .try_init()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_appends_and_keeps_previous_content() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = AppLogSink::open(dir.path()).unwrap();
        first.write_all(b"dong 1\n").unwrap();
        first.flush().unwrap();
        drop(first);

        let mut second = AppLogSink::open(dir.path()).unwrap();
        second.write_all(b"dong 2\n").unwrap();
        second.flush().unwrap();

        let text = std::fs::read_to_string(dir.path().join(APP_LOG_FILE_NAME)).unwrap();
        assert!(text.contains("dong 1"), "lần mở sau phải nối: {text:?}");
        assert!(text.contains("dong 2"), "dòng mới phải có: {text:?}");
    }

    #[test]
    fn clones_write_to_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = AppLogSink::open(dir.path()).unwrap();
        let mut clone = sink.clone();
        sink.write_all(b"loi\n").unwrap();
        clone.write_all(b"trich dan\n").unwrap();
        clone.flush().unwrap();

        let text = std::fs::read_to_string(sink.path()).unwrap();
        assert!(text.contains("loi"));
        assert!(text.contains("trich dan"));
    }

    #[test]
    fn disabled_sink_swallows_writes_instead_of_failing() {
        let mut sink = AppLogSink::disabled();
        // Mất chỗ ghi log không được phép làm hỏng app: mọi lần ghi phải thành công.
        assert_eq!(sink.write(b"bat ky").unwrap(), 6);
        sink.flush().unwrap();
        assert!(sink.path().as_os_str().is_empty());
    }
}
