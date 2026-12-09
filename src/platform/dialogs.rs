//! Hộp thoại chọn tệp/thư mục native (`.plan/24` → `src/platform/dialogs.rs`).
//!
//! Lớp này **chỉ** biết dựng yêu cầu chọn tệp rồi trả về đường dẫn; không tự mở ZIP,
//! không tự ghi đĩa và không biết gì về bản lưu. Nhờ vậy `app.rs` không phải import
//! `rfd`, và có thể thay backend bằng [`HeadlessDialogs`] khi test.
//!
//! `rfd` phải gọi trên main thread; mọi hàm ở đây vì thế được gọi trực tiếp từ
//! `egui::Context` update loop, không qua worker.

use std::path::PathBuf;

use crate::domain::ids::SaveId;

/// Đuôi mở rộng của gói màn chơi mang đi được.
pub const ARCHIVE_EXTENSION: &str = "zip";

/// Hậu tố tên tệp gói màn chơi: `<save_id>.yourtruyen.zip`.
pub const ARCHIVE_SUFFIX: &str = ".yourtruyen.zip";

/// Nhãn bộ lọc cho gói màn chơi.
pub const ARCHIVE_FILTER_LABEL: &str = "Gói Your Truyện";

/// Kiểu hộp thoại cần mở.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    /// Chọn một tệp đang có.
    OpenFile,
    /// Chọn đường dẫn để ghi tệp mới.
    SaveFile,
    /// Chọn một thư mục.
    PickFolder,
}

/// Một yêu cầu chọn tệp đã dựng xong, đủ để backend native thi hành.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePickRequest {
    pub kind: DialogKind,
    pub title: String,
    /// Tên tệp gợi ý (chỉ dùng cho [`DialogKind::SaveFile`]).
    pub default_name: Option<String>,
    /// Bộ lọc `(nhãn, đuôi)`; rỗng nghĩa là "mọi tệp".
    pub filters: Vec<(String, String)>,
}

impl FilePickRequest {
    fn new(kind: DialogKind, title: impl Into<String>) -> Self {
        Self {
            kind,
            title: title.into(),
            default_name: None,
            filters: Vec::new(),
        }
    }

    /// Thêm một bộ lọc đuôi tệp (không có dấu chấm).
    pub fn with_filter(mut self, label: impl Into<String>, extension: impl Into<String>) -> Self {
        self.filters.push((label.into(), extension.into()));
        self
    }

    /// Gợi ý tên tệp cho hộp thoại lưu.
    pub fn with_default_name(mut self, name: impl Into<String>) -> Self {
        self.default_name = Some(name.into());
        self
    }
}

/// Backend thi hành việc chọn tệp. `None` nghĩa là người chơi đã bỏ qua.
pub trait DialogBackend: std::fmt::Debug {
    fn pick(&self, request: &FilePickRequest) -> Option<PathBuf>;
}

/// Backend native dùng `rfd`.
#[derive(Debug, Default)]
pub struct NativeDialogs;

impl DialogBackend for NativeDialogs {
    fn pick(&self, request: &FilePickRequest) -> Option<PathBuf> {
        let mut dialog = rfd::FileDialog::new().set_title(&request.title);
        for (label, extension) in &request.filters {
            dialog = dialog.add_filter(label, &[extension.as_str()]);
        }
        if let Some(name) = &request.default_name {
            dialog = dialog.set_file_name(name);
        }
        match request.kind {
            DialogKind::OpenFile => dialog.pick_file(),
            DialogKind::SaveFile => dialog.save_file(),
            DialogKind::PickFolder => dialog.pick_folder(),
        }
    }
}

/// Backend không mở hộp thoại nào — dùng cho test và cho môi trường không có desktop.
#[derive(Debug, Default)]
pub struct HeadlessDialogs;

impl DialogBackend for HeadlessDialogs {
    fn pick(&self, _request: &FilePickRequest) -> Option<PathBuf> {
        None
    }
}

/// Cổng vào duy nhất cho hộp thoại chọn tệp của ứng dụng.
#[derive(Debug)]
pub struct FileDialogs {
    backend: Box<dyn DialogBackend>,
}

impl Default for FileDialogs {
    fn default() -> Self {
        Self::native()
    }
}

impl FileDialogs {
    /// Hộp thoại native thật.
    pub fn native() -> Self {
        Self {
            backend: Box::new(NativeDialogs),
        }
    }

    /// Hộp thoại luôn trả `None` — dùng trong test.
    pub fn headless() -> Self {
        Self {
            backend: Box::new(HeadlessDialogs),
        }
    }

    /// Thay backend (test hoặc nền tảng không hỗ trợ).
    pub fn with_backend(backend: Box<dyn DialogBackend>) -> Self {
        Self { backend }
    }

    /// Chọn một gói màn chơi để nhập. Bộ lọc chỉ nhận `.zip` để `archive::import_archive`
    /// không phải từ chối đuôi sai (nó vẫn tự kiểm tra — đây chỉ là lớp thứ nhất).
    pub fn pick_archive_to_import(&self) -> Option<PathBuf> {
        let request = FilePickRequest::new(DialogKind::OpenFile, "Mở gói Your Truyện")
            .with_filter(ARCHIVE_FILTER_LABEL, ARCHIVE_EXTENSION);
        self.backend.pick(&request)
    }

    /// Chọn nơi ghi gói màn chơi; tên gợi ý luôn có hậu tố [`ARCHIVE_SUFFIX`].
    pub fn pick_archive_destination(&self, save_id: &SaveId) -> Option<PathBuf> {
        let request = FilePickRequest::new(DialogKind::SaveFile, "Xuất gói Your Truyện")
            .with_filter(ARCHIVE_FILTER_LABEL, ARCHIVE_EXTENSION)
            .with_default_name(archive_file_name(save_id));
        let picked = self.backend.pick(&request)?;
        Some(ensure_archive_extension(picked))
    }

    /// Chọn thư mục để xuất truyện Markdown / lore.
    pub fn pick_export_folder(&self, title: &str) -> Option<PathBuf> {
        let request = FilePickRequest::new(DialogKind::PickFolder, title);
        self.backend.pick(&request)
    }
}

/// Tên tệp gói mặc định cho một bản lưu.
pub fn archive_file_name(save_id: &SaveId) -> String {
    format!("{}{}", save_id.as_str(), ARCHIVE_SUFFIX)
}

/// Bảo đảm đường dẫn người chơi chọn kết thúc bằng `.zip`.
///
/// Người chơi thường gõ `truyen-cua-toi` mà không thêm đuôi; thêm ở đây giữ cho
/// `archive::export_archive` luôn nhận đuôi hợp lệ và không ghi đè tệp khác.
pub fn ensure_archive_extension(path: PathBuf) -> PathBuf {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case(ARCHIVE_EXTENSION) => path,
        _ => {
            let mut raw = path.into_os_string();
            raw.push(".");
            raw.push(ARCHIVE_EXTENSION);
            PathBuf::from(raw)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save_id() -> SaveId {
        SaveId::new("save_demo_001").expect("valid test save id")
    }

    #[test]
    fn archive_file_name_uses_suffix() {
        assert_eq!(
            archive_file_name(&save_id()),
            "save_demo_001.yourtruyen.zip"
        );
    }

    #[test]
    fn ensure_archive_extension_adds_missing_zip() {
        let out = ensure_archive_extension(PathBuf::from("C:\\tmp\\truyen-cua-toi"));
        assert_eq!(out, PathBuf::from("C:\\tmp\\truyen-cua-toi.zip"));
    }

    #[test]
    fn ensure_archive_extension_keeps_existing_zip_regardless_of_case() {
        for raw in ["a.zip", "a.ZIP", "a.YourTruyen.Zip"] {
            let path = PathBuf::from(raw);
            assert_eq!(ensure_archive_extension(path.clone()), path);
        }
    }

    #[test]
    fn ensure_archive_extension_does_not_double_up_on_other_extensions() {
        let out = ensure_archive_extension(PathBuf::from("a.tar"));
        assert_eq!(out, PathBuf::from("a.tar.zip"));
    }

    #[test]
    fn headless_backend_returns_none_for_every_picker() {
        let dialogs = FileDialogs::headless();
        assert!(dialogs.pick_archive_to_import().is_none());
        assert!(dialogs.pick_archive_destination(&save_id()).is_none());
        assert!(dialogs.pick_export_folder("Xuất truyện").is_none());
    }

    /// Backend giả ghi lại yêu cầu để test kiểm tra nội dung hộp thoại.
    #[derive(Debug, Default)]
    struct RecordingDialogs {
        seen: std::sync::Mutex<Vec<FilePickRequest>>,
    }

    impl DialogBackend for RecordingDialogs {
        fn pick(&self, request: &FilePickRequest) -> Option<PathBuf> {
            self.seen.lock().expect("lock").push(request.clone());
            Some(PathBuf::from("C:\\tmp\\picked"))
        }
    }

    #[test]
    fn import_picker_filters_zip_only() {
        let backend = std::sync::Arc::new(RecordingDialogs::default());
        struct Shared(std::sync::Arc<RecordingDialogs>);
        impl std::fmt::Debug for Shared {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("Shared")
            }
        }
        impl DialogBackend for Shared {
            fn pick(&self, request: &FilePickRequest) -> Option<PathBuf> {
                self.0.pick(request)
            }
        }
        let dialogs = FileDialogs::with_backend(Box::new(Shared(backend.clone())));
        let _ = dialogs.pick_archive_to_import();
        let seen = backend.seen.lock().expect("lock");
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].kind, DialogKind::OpenFile);
        assert_eq!(
            seen[0].filters,
            vec![(ARCHIVE_FILTER_LABEL.to_string(), "zip".to_string())]
        );
    }

    #[test]
    fn destination_picker_suggests_archive_name_and_appends_extension() {
        let backend = std::sync::Arc::new(RecordingDialogs::default());
        struct Shared(std::sync::Arc<RecordingDialogs>);
        impl std::fmt::Debug for Shared {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("Shared")
            }
        }
        impl DialogBackend for Shared {
            fn pick(&self, request: &FilePickRequest) -> Option<PathBuf> {
                self.0.pick(request)
            }
        }
        let dialogs = FileDialogs::with_backend(Box::new(Shared(backend.clone())));
        let out = dialogs
            .pick_archive_destination(&save_id())
            .expect("picked");
        assert_eq!(out, PathBuf::from("C:\\tmp\\picked.zip"));
        let seen = backend.seen.lock().expect("lock");
        assert_eq!(seen[0].kind, DialogKind::SaveFile);
        assert_eq!(
            seen[0].default_name.as_deref(),
            Some("save_demo_001.yourtruyen.zip")
        );
    }

    #[test]
    fn folder_picker_asks_for_a_folder() {
        let backend = std::sync::Arc::new(RecordingDialogs::default());
        struct Shared(std::sync::Arc<RecordingDialogs>);
        impl std::fmt::Debug for Shared {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("Shared")
            }
        }
        impl DialogBackend for Shared {
            fn pick(&self, request: &FilePickRequest) -> Option<PathBuf> {
                self.0.pick(request)
            }
        }
        let dialogs = FileDialogs::with_backend(Box::new(Shared(backend.clone())));
        assert!(dialogs.pick_export_folder("Xuất truyện").is_some());
        let seen = backend.seen.lock().expect("lock");
        assert_eq!(seen[0].kind, DialogKind::PickFolder);
        assert_eq!(seen[0].title, "Xuất truyện");
        assert!(seen[0].filters.is_empty());
    }
}
