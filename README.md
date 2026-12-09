# Your Truyện — Text RPG AI (Tu Tiên / Nhập Vai Văn Bản)

Ứng dụng game nhập vai bằng văn bản kết hợp AI làm Game Master, viết thuần **Rust** với giao diện desktop đa nền tảng **`egui` / `eframe` (`0.37.x`)** cho Windows, Linux và macOS (không dùng WebView, không dùng server cục bộ).

> Dự án được mở mã nguồn theo giấy phép **MIT** để cộng đồng cùng chơi thử, đóng góp ý tưởng, hoàn thiện tính năng và phát triển thêm nhiều thế giới / bộ luật mới.
> Xem kiến trúc tổng thể và lộ trình mở tại **[PLAN.md](PLAN.md)**.

---

## Ảnh chụp màn hình

### Chế độ đọc gọn (Giao diện Tối)
![Chế độ đọc gọn — Giao diện Tối](assets/screenshots/gameplay-compact-dark.png)

### Bố cục 3 cột 25/50/25 (Giao diện Tối)
![Bố cục 3 cột 25/50/25 — Giao diện Tối](assets/screenshots/gameplay-balanced-dark.png)

### Bố cục 3 cột 25/50/25 (Giao diện Sáng)
![Bố cục 3 cột 25/50/25 — Giao diện Sáng](assets/screenshots/gameplay-balanced-light.png)

---

## Điểm nổi bật

- **Rust làm nguồn sự thật (Hybrid Authority):** Người chơi nhập hành động tự do bằng tiếng Việt; AI dẫn truyện và đề xuất diễn biến trong khuôn khổ luật, còn **Rust kiểm chứng, tính toán chỉ số, kẹp biên (auto-clamp), quay RNG tất định và commit nguyên tử vào SQLite**.
- **Single Agent Loop (JSON Protocol v2):** Một vòng lặp gọn duy nhất — AI có thể xin đọc thêm ngữ cảnh (`need_files`), yêu cầu mô phỏng/quay RNG (`need_simulation`), rồi trả `final_result` chứa cả đoạn truyện có cấu trúc lẫn dữ liệu đề xuất.
- **Chơi tiếp bền vững & không khóa nhà cung cấp:** Toàn bộ trạng thái thế giới lưu cục bộ trong SQLite (kèm lịch sử revision, snapshot, tua lại / phân nhánh save, xuất/nhập gói `.yourtruyen.zip` và xuất Markdown). Có thể thoát app, đổi model hoặc đổi nhà cung cấp AI bất kỳ lúc nào mà vẫn chơi tiếp liền mạch.
- **Tương thích mọi API chuẩn OpenAI-compatible:** Hỗ trợ cấu hình Base URL, model, tự tải `/v1/models`, streaming SSE, giới hạn ngân sách token/vòng lặp. **API key không bao giờ lưu dạng plaintext trong tệp cấu hình hay bản lưu** — chỉ lưu trong kho khóa hệ điều hành (OS Keyring) hoặc biến môi trường.
- **Giao diện desktop tối ưu cho truyện dài:** Bố cục 3 cột mặc định (25% Trạng thái & Túi đồ · 50% Khung truyện & Soạn thảo · 25% Tiến trình), 4 preset bố cục, theme Sáng/Tối/Theo hệ thống, tìm kiếm tiếng Việt (FTS5), dấu trang, sổ tay đầu mối, cây nhánh save và hỗ trợ gõ tiếng Việt (IME).

---

## Cấu trúc mã nguồn

```text
├── src/
│   ├── domain/      # Kiểu dữ liệu & luật thuần (0 I/O, 0 GUI, 0 HTTP)
│   ├── policy/      # Chuẩn hóa input/output hai chiều, giới hạn & ngân sách
│   ├── storage/     # SQLite, 23 migration append-only, snapshot, rewind, ZIP, FTS5
│   ├── ai/          # Adapter OpenAI-compatible, strict JSON, normalizer, SSE stream, loop controller
│   ├── engine/      # Điều phối lượt chơi, context builder, verifier, timeline, view models
│   ├── platform/    # OS paths, keyring credentials, preferences, font, instance lock, updater
│   └── ui/          # Giao diện egui/eframe (chat, composer, status, settings, dialogs...)
├── migrations/      # 23 file SQL migration append-only
├── content/         # Bộ luật mẫu (tu_tien_co_ban/rules.toml)
├── assets/          # Tài nguyên font mặc định và ảnh chụp minh họa
├── packaging/       # Script đóng gói cho Windows, Linux và macOS
├── tests/           # Unit, contract, recovery, archive & integration tests
└── PLAN.md          # Bản kế hoạch giản lược & định hướng đóng góp cho cộng đồng
```

---

## Cài đặt & chạy từ mã nguồn

### Yêu cầu hệ thống

- **Rust toolchain:** Khóa trong `rust-toolchain.toml` (Edition `2024`, MSRV `1.95.0`).
- **Windows (`x86_64-pc-windows-msvc`):** Visual Studio Build Tools (C++ workload), Windows 10/11 SDK và CMake.
- **Linux (`x86_64-unknown-linux-gnu`):**
  ```bash
  sudo apt-get update && sudo apt-get install -y --no-install-recommends \
    libwayland-dev libxkbcommon-dev libxcb-render0-dev libxcb-shape0-dev \
    libxcb-xfixes0-dev libfontconfig1-dev cmake clang libclang-dev
  ```
- **macOS:** Xcode Command Line Tools (`xcode-select --install`) và CMake (`brew install cmake`).

### Lệnh phát triển & kiểm thử

```bash
# Kiểm tra định dạng, biên dịch, lint và toàn bộ test (chạy offline với mock provider)
cargo fmt --all -- --check
cargo check --all-targets --locked
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked

# Chạy ứng dụng desktop
cargo run --bin your_truyen --locked

# Kiểm tra bản dựng không nhúng font mặc định
cargo check --no-default-features --all-targets --locked
```

> **Lưu ý:** Bộ test tự động không cần API key và không gọi mạng ngoài.

---

## Cấu hình nhà cung cấp AI (BYOK — Bring Your Own Key)

Ứng dụng **không đi kèm sẵn API key hay endpoint cố định**. Bạn tự cấu hình bất kỳ dịch vụ **OpenAI-compatible** nào (OpenAI, Ollama chạy máy cá nhân, LM Studio, vLLM, OpenRouter, v.v.):

1. Mở ứng dụng → **Hiển thị → Cài đặt… → Tab AI**.
2. Nhập **Mã nhà cung cấp**, **Tên hiển thị**, **Base URL** (ví dụ `https://api.example.com/v1` hoặc `http://localhost:11434/v1`), **Model mặc định** và **API Key**.
   - Hồ sơ không chứa key được lưu tại `<config_dir>/providers.toml`.
   - API key được lưu an toàn vào **OS Keyring** (Windows Credential Manager / macOS Keychain / Linux Secret Service).
3. Hoặc cấp khóa tạm thời bằng biến môi trường theo định dạng `YOURTRUYEN_API_KEY_<PROVIDER_ID>` (chữ hoa, đổi `-` và `.` thành `_`):
   ```powershell
   # Ví dụ PowerShell với provider_id = "my-provider"
   $env:YOURTRUYEN_API_KEY_MY_PROVIDER = "your-api-key"
   cargo run --bin your_truyen --locked
   ```

### Vị trí lưu dữ liệu cục bộ

- **Windows:** `%APPDATA%\NT Studio\your_truyen\{config,data}`
- **macOS:** `~/Library/Application Support/com.NT-Studio.your_truyen`
- **Linux:** `~/.config/your_truyen` và `~/.local/share/your_truyen`

---

## Đóng gói

Xem hướng dẫn theo từng hệ điều hành tại:
- [packaging/windows/README.md](packaging/windows/README.md)
- [packaging/linux/README.md](packaging/linux/README.md)
- [packaging/macos/README.md](packaging/macos/README.md)

---

## Đóng góp

Mọi Pull Request, Issue báo lỗi, góp ý gameplay hoặc đề xuất cải thiện giao diện đều rất được hoan nghênh! Hãy đọc [PLAN.md](PLAN.md) để nắm các nguyên tắc cốt lõi và danh sách các hạng mục đang mở cho cộng đồng.

Trước khi mở PR, vui lòng đảm bảo 4 lệnh kiểm tra đều xanh:
```bash
cargo fmt --all -- --check
cargo check --all-targets --locked
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked
```

## Giấy phép

Phát hành theo giấy phép [MIT](LICENSE).
