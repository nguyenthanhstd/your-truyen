# Đóng gói macOS — Your Truyện - NT Studio Text Game

Tài liệu này mô tả cách tạo gói `.app` chạy được trên macOS từ mã nguồn crate `your_truyen`.

> ⚠️ **Trạng thái kiểm chứng:** build gói macOS đã được viết và chạy trong CI
> (`macos-latest`), nhưng **chưa được kiểm thử thủ công trên máy macOS thật**.

## 1. Yêu cầu máy build

| Thành phần | Yêu cầu | Ghi chú |
|---|---|---|
| OS build | macOS 11 (Big Sur) trở lên | Runner CI: `macos-latest` (arm64) |
| Xcode | Xcode Command Line Tools (`xcode-select --install`) | Cần `cc`, `clang`, `ld` |
| Rust | `rustup` + toolchain theo `rust-toolchain.toml` (`channel = "1.99.1"`, components `rustfmt`, `clippy`) | Không tự nâng channel |
| CMake | `cmake` ≥ 3.20 (`brew install cmake`) | `aws-lc-sys` (qua `rustls` trong cây `reqwest`) sinh build bằng CMake |
| Arch | `aarch64-apple-darwin` (Apple Silicon) hoặc `x86_64-apple-darwin` (Intel) | Tên file gói tự lấy theo `uname -m` |

Chuẩn bị toolchain:

```bash
xcode-select --install
rustup show active-toolchain   # phải khớp channel trong rust-toolchain.toml
rustup component add rustfmt clippy
```

## 2. Chạy build gói

Từ thư mục gốc repo:

```bash
cd /path/to/your-truyen
chmod +x packaging/macos/build.sh
./packaging/macos/build.sh
```

Script chạy với `set -euo pipefail`, thực hiện:

1. Đọc `version` từ `Cargo.toml` (nguồn duy nhất của số phiên bản).
2. **Fail loudly** nếu `assets/fonts/svn_avenir_next/` thiếu hoặc không có **đúng 16** file `.ttf`.
3. `cargo build --release --locked` (`--locked` để không âm thầm đổi `Cargo.lock`).
4. **Fail loudly** nếu `target/release/your_truyen` không tồn tại.
5. Dựng bundle `dist/macos/Your Truyen.app/Contents/{MacOS,Resources}`, `chmod +x`,
   ghi `Info.plist`, ghi `SHA256SUMS.txt`, nén thành
   `dist/macos/your_truyen-macos-<arch>.tar.gz`.

## 3. Nội dung gói

```text
dist/macos/
├── Your Truyen.app/
│   └── Contents/
│       ├── Info.plist
│       ├── MacOS/
│       │   └── your_truyen              ← binary thật ([[bin]] name = "your_truyen"), mode 0755
│       └── Resources/
│           ├── fonts/*.ttf              ← 16 file SVN-Avenir Next
│           ├── README.md                ← README của repo
│           ├── LICENSE                  ← CHỈ khi repo thực sự có file LICENSE*
│           ├── PACKAGING-NOTES.txt      ← prerequisite + license + trạng thái ký
│           └── SHA256SUMS.txt
└── your_truyen-macos-<arch>.tar.gz
```

### `Info.plist`

Các khoá quan trọng (giá trị lấy đúng từ crate, không tự bịa):

| Khoá | Giá trị | Nguồn |
|---|---|---|
| `CFBundleName` / `CFBundleDisplayName` | `Your Truyện - NT Studio Text Game` | `APP_NAME` trong `src/lib.rs` |
| `CFBundleExecutable` | `your_truyen` | `[[bin]] name` trong `Cargo.toml` |
| `CFBundleIdentifier` | `ntstudio.yourtruyen` | `APP_ID` trong `src/lib.rs` |
| `CFBundleShortVersionString` / `CFBundleVersion` | `0.1.0` | `version` trong `Cargo.toml` |
| `CFBundlePackageType` | `APPL` | hằng số bundle |
| `LSMinimumSystemVersion` | `11.0` | macOS tối thiểu hỗ trợ |
| `NSHighResolutionCapable` | `true` | cần cho DPI/Retina |

### Về font

16 file `.ttf` **đã được nhúng cứng vào binary** bằng `include_bytes!` trong
`src/platform/embedded_fonts.rs` (feature `default = ["embed-default-font"]`,
`EMBEDDED_FONT_COUNT = 16`). Bản copy trong `Contents/Resources/fonts/` là để người đọc
kiểm tra và để phục vụ build `--no-default-features`.

### Về `LICENSE`

`src/domain/app_meta.rs` khai báo MIT (`LICENSE_NAME = "MIT"`). Script tự động copy tệp
`LICENSE` từ thư mục gốc vào gói phát hành.

## 4. Kiểm tra gói sau khi build

```bash
plutil -lint "dist/macos/Your Truyen.app/Contents/Info.plist"
find "dist/macos/Your Truyen.app/Contents/Resources/fonts" -name '*.ttf' | wc -l   # 16
cd "dist/macos/Your Truyen.app" && shasum -a 256 -c Contents/Resources/SHA256SUMS.txt
```

## 5. Chạy thử & vượt Gatekeeper

```bash
open "dist/macos/Your Truyen.app"
# hoặc chạy trực tiếp:
"dist/macos/Your Truyen.app/Contents/MacOS/your_truyen"
```

Vì bundle **không được ký và không được notarize**, Gatekeeper sẽ chặn lần mở đầu tiên.
Người dùng cuối có thể cho phép bằng một trong hai cách:

```bash
# cách 1 (khuyến nghị, rõ ràng): chuột phải vào .app → Open → Open
# cách 2: bỏ cờ cách ly tải về
xattr -dr com.apple.quarantine "Your Truyen.app"
```

Smoke test tối thiểu (thủ công — `.plan/11` §6):

- [ ] Cửa sổ mở với tiêu đề `Your Truyện — NT Studio`.
- [ ] Menu `Trợ giúp → Giới thiệu tác giả (About)` hiển thị phiên bản app và schema.
- [ ] Phím tắt dùng `Command` (không phải `Control`); `Command+C/V`, `Command+Z`.
- [ ] Gõ tiếng Việt bằng bộ gõ hệ thống (Telex/VNI) vào ô nhập; ký tự `Ắ ằ ễ ộ ư ỳ` đúng font `SVN-Avenir Next`.
- [ ] Kéo cửa sổ giữa màn hình Retina và màn hình ngoài (DPI khác nhau), chữ không vỡ.

## 6. Ký số / notarization — **CHƯA CẤU HÌNH**

- Không có **Developer ID Application** signature.
- Không có **hardened runtime** (`codesign --options runtime`).
- Không có **notarization** (`xcrun notarytool submit`) và không có ticket staple (`xcrun stapler`).
- Không có `entitlements.plist`.

Đây là **unsigned test artifact**. Khi có Apple Developer Program account, bổ sung 4 bước
trên vào khối placeholder đã được đánh dấu `NOT CONFIGURED` trong
`.github/workflows/release.yml`. Lưu ý: notarization **chỉ chạy được trên runner macOS
thật**, và `codesign` cần certificate + mật khẩu trong `secrets` — hiện tại **không có
secret nào** được cấu hình cho việc này.

## 7. Ghi chú CI

- `.github/workflows/ci.yml` job `package` chạy `./packaging/macos/build.sh` trên
  `macos-latest` và upload `dist/macos/*` bằng `actions/upload-artifact@v4`.
- CI **chỉ chứng minh biên dịch + đóng gói thành công**; nó không phải GUI test
  (T39 nghiệm thu: *không coi cross-compile hay build trong CI là GUI test*).
- **Không có API key nhà cung cấp AI nào trong pipeline PR.**
- Job `package` chặn mọi `.sqlite`, `providers.toml`, `preferences.toml`,
  `*.yourtruyen.zip`, `writer.lock` lọt vào artifact.

## 8. Xử lý sự cố

| Triệu chứng | Nguyên nhân thường gặp | Cách xử lý |
|---|---|---|
| `xcrun: error: invalid active developer path` | Chưa cài CLT | `xcode-select --install` |
| `aws-lc-sys` báo thiếu `cmake` | CMake ngoài `PATH` | `brew install cmake` |
| Gatekeeper: "app is damaged" | Cờ quarantine | `xattr -dr com.apple.quarantine "Your Truyen.app"` |
| `plutil` báo lỗi plist | Thiếu thoát ký tự XML trong tên app | Kiểm tra `DISPLAY_NAME` không chứa `&`/`<` |
| `Expected exactly 16 ... found N` | Thiếu/thừa `.ttf` | Khôi phục đủ 16 file font |
| `Release binary not found` | `[[bin]] name` đổi tên | Cập nhật `TARGET_BIN` cho khớp `Cargo.toml` |
