use std::process::ExitCode;

use your_truyen::platform::paths::AppPaths;
use your_truyen::ui::app::YourTruyenApp;

fn main() -> ExitCode {
    let paths = AppPaths::new();
    // Bản release chạy bằng double-click không có console nên `tracing` ghi ra stdout là
    // ghi vào hư không. Chuyển sang `<data_root>/logs/app.log` để lỗi mạng/worker còn
    // đọc được sau khi app đã đóng (NHAT-KY 181).
    let _ = your_truyen::platform::app_log::install(&paths.logs_dir());

    // Một `panic!` ở UI thread hay worker thread sẽ làm tiến trình biến mất mà không để
    // lại dấu vết nào. Ghi vết vào `<data_root>/logs/panic.log` trước khi hook mặc định
    // chạy (NHAT-KY 181).
    your_truyen::platform::panic_log::install(paths.logs_dir());

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([900.0, 600.0])
            .with_title(your_truyen::WINDOW_TITLE),
        ..Default::default()
    };

    if let Err(err) = eframe::run_native(
        your_truyen::APP_NAME,
        native_options,
        Box::new(|cc| Ok(Box::new(YourTruyenApp::new(cc)))),
    ) {
        tracing::error!(error = %err, "Lỗi khởi chạy cửa sổ eframe");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}
