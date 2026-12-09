# Đóng gói Linux — Your Truyện - NT Studio Text Game

Tài liệu này mô tả cách tạo gói chạy được trên Linux từ mã nguồn crate `your_truyen`.

## 1. Yêu cầu máy build

| Thành phần | Yêu cầu | Ghi chú |
|---|---|---|
| OS build | Linux x86_64 (glibc), có session X11 **hoặc** Wayland | Runner CI: `ubuntu-latest` |
| Rust | `rustup` + toolchain theo `rust-toolchain.toml` (`channel = "1.99.1"`, components `rustfmt`, `clippy`) | Không tự nâng channel |
| C compiler | `cc`/`gcc` + `pkg-config` | `rusqlite` (`bundled`) và `aws-lc-sys` cần |
| CMake | `cmake` ≥ 3.20 | `aws-lc-sys` (kéo theo qua `rustls` trong cây `reqwest`) |
| Clang | `clang` + `libclang-dev` | `bindgen` của `aws-lc-sys` cần `libclang` |

### Thư viện hệ thống bắt buộc

`eframe 0.37`/`egui 0.37` dùng `winit` + `wgpu`. Trên Ubuntu/Debian:

```bash
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  libwayland-dev \
  libxkbcommon-dev \
  libxcb-render0-dev \
  libxcb-shape0-dev \
  libxcb-xfixes0-dev \
  libfontconfig1-dev \
  cmake clang libclang-dev
```

Trên Fedora:

```bash
sudo dnf install -y wayland-devel libxkbcommon-devel libxcb-devel \
  fontconfig-devel cmake clang clang-devel
```

> **Về `libgtk-3-dev`:** `README.md` của repo có liệt kê gói này. Đó là danh sách an toàn
> cho mọi app `eframe`, nhưng **crate này không thực sự link GTK**: `Cargo.lock` không có
> `gtk`/`glib`, và `eframe 0.37` ở đây dùng `wgpu` + `winit` với backend `x11`/`wayland`.
> Cài thêm `libgtk-3-dev` không gây hại; bỏ qua nó cũng build được.
>
> `libxkbcommon` và `fontconfig` được nạp động (`dlopen` qua `xkbcommon-dl` /
> `fontconfig-dlopen`) lúc chạy, nên chúng cần có **ở máy chạy**; các gói `-dev` chỉ cần ở
> máy build để `pkg-config`/linker thoả mãn. `wayland-protocols`/`wayland-scanner` là
> pure-Rust nên không cần binary C của `wayland-scanner`.

## 2. Chạy build gói

Từ thư mục gốc repo:

```bash
cd /path/to/your-truyen
chmod +x packaging/linux/build.sh
./packaging/linux/build.sh
```

Script chạy với `set -euo pipefail`, thực hiện:

1. Đọc `version` từ `Cargo.toml` (nguồn duy nhất của số phiên bản).
2. **Fail loudly** nếu `assets/fonts/svn_avenir_next/` thiếu hoặc không có **đúng 16** file `.ttf`.
3. `cargo build --release --locked` (`--locked` để không âm thầm đổi `Cargo.lock`).
4. **Fail loudly** nếu `target/release/your_truyen` không tồn tại.
5. Stage `AppDir`-style vào `dist/linux/YourTruyen/`, `chmod +x`, ghi `SHA256SUMS.txt`,
   nén thành `dist/linux/your_truyen-linux-x86_64.tar.gz`.

## 3. Nội dung gói

```text
dist/linux/
├── YourTruyen/
│   ├── your_truyen                   ← binary thật ([[bin]] name = "your_truyen"), mode 0755
│   ├── AppRun                        ← wrapper `exec` sang binary
│   ├── your_truyen.desktop           ← desktop entry (không có Icon= vì repo chưa có icon)
│   ├── fonts/*.ttf                   ← 16 file SVN-Avenir Next
│   ├── README.md                     ← README của repo
│   ├── LICENSE                       ← CHỈ khi repo thực sự có file LICENSE*
│   ├── PACKAGING-NOTES.txt           ← prerequisite + license + trạng thái ký
│   └── SHA256SUMS.txt
└── your_truyen-linux-x86_64.tar.gz
```

### Về font

16 file `.ttf` **đã được nhúng cứng vào binary** bằng `include_bytes!` trong
`src/platform/embedded_fonts.rs` (feature `default = ["embed-default-font"]`,
`EMBEDDED_FONT_COUNT = 16`). Gói vẫn mang `fonts/` vì:

- đó là bản sao người đọc được để kiểm tra/so sánh giấy phép font;
- bản build `cargo build --no-default-features` không có font nhúng và cần file rời.

### Về `LICENSE`

`src/domain/app_meta.rs` khai báo MIT (`LICENSE_NAME = "MIT"`). Script tự động copy tệp
`LICENSE` từ thư mục gốc vào gói phát hành.

## 4. Kiểm tra gói sau khi build

```bash
tar -tzf dist/linux/your_truyen-linux-x86_64.tar.gz | head -n 40
find dist/linux/YourTruyen/fonts -name '*.ttf' | wc -l      # phải bằng 16
cd dist/linux/YourTruyen && sha256sum -c SHA256SUMS.txt
```

## 5. Chạy thử

```bash
cd dist/linux/YourTruyen
./AppRun          # hoặc ./your_truyen
```

Smoke test tối thiểu (thủ công, CI headless **không** thay thế được — `.plan/11` §6):

- [ ] Cửa sổ mở với tiêu đề `Your Truyện — NT Studio` trên **cả** X11 và Wayland.
- [ ] Menu `Trợ giúp → Giới thiệu tác giả (About)` hiển thị phiên bản app và schema.
- [ ] Gõ tiếng Việt bằng IME (IBus/Bamboo) vào ô nhập; ký tự `Ắ ằ ễ ộ ư ỳ` đúng font `SVN-Avenir Next`.
- [ ] Đổi DPI 100% → 150% → 200% (`GDK_SCALE`/cài đặt desktop), layout không vỡ.

## 6. Ký số (code signing) — **CHƯA CẤU HÌNH**

- Không có chữ ký GPG/`.deb`/`.rpm`, không có AppImage signing, không có repository metadata.
- Gói là **unsigned test artifact**: người dùng tự kiểm tra `SHA256SUMS.txt`.

## 7. Ghi chú CI

- `.github/workflows/ci.yml` job `package` chạy `./packaging/linux/build.sh` trên
  `ubuntu-latest` và upload `dist/linux/*` bằng `actions/upload-artifact@v4`.
- Job `gates` cài đúng danh sách apt ở mục 1 trước khi chạy 4 cổng Rust.
- **Không có API key nhà cung cấp AI nào trong pipeline PR.**
- Job `package` chặn mọi `.sqlite`, `providers.toml`, `preferences.toml`,
  `*.yourtruyen.zip`, `writer.lock` lọt vào artifact.

## 8. Xử lý sự cố

| Triệu chứng | Nguyên nhân thường gặp | Cách xử lý |
|---|---|---|
| `error: failed to run custom build command for wayland-sys` | Thiếu `libwayland-dev` | Cài đủ gói ở mục 1 |
| `Package fontconfig was not found` | Thiếu `libfontconfig1-dev` | Cài rồi `pkg-config --modversion fontconfig` |
| `aws-lc-sys` lỗi `Unable to find libclang` | Thiếu `libclang-dev` | `sudo apt-get install -y clang libclang-dev` |
| Chạy app báo không load được `libxkbcommon.so.0` | Máy chạy thiếu runtime lib | `sudo apt-get install -y libxkbcommon0` |
| `Expected exactly 16 ... found N` | Thiếu/thừa `.ttf` | Khôi phục đủ 16 file font |
| `Release binary not found` | `[[bin]] name` đổi tên | Cập nhật `TARGET_BIN` cho khớp `Cargo.toml` |
| `find ... -printf` báo lỗi | `find` không phải GNU findutils | Cài `findutils` (mặc định có trên Ubuntu/Fedora) |
