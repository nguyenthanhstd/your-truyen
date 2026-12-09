# Đóng gói Windows — Your Truyện - NT Studio Text Game

Tài liệu này mô tả cách tạo gói chạy được trên Windows từ mã nguồn crate `your_truyen`.

## 1. Yêu cầu máy build

| Thành phần | Yêu cầu | Ghi chú |
|---|---|---|
| OS build | Windows 10 (1809+) hoặc Windows 11, x64 | Runner CI: `windows-latest` |
| Rust | `rustup` + toolchain theo `rust-toolchain.toml` (`channel = "1.99.1"`, components `rustfmt`, `clippy`) | Không tự nâng channel |
| MSVC | Visual Studio Build Tools 2019/2022 với workload **Desktop development with C++** + Windows 10/11 SDK | Cần cho `rusqlite` (`bundled`), `aws-lc-sys` (qua `rustls` trong cây `reqwest`) |
| CMake | CMake ≥ 3.20 trong `PATH` | `aws-lc-sys` sinh build bằng CMake |
| PowerShell | Windows PowerShell 5.1 hoặc PowerShell 7+ | Script dùng cú pháp tương thích cả hai |

Chuẩn bị toolchain:

```powershell
rustup show active-toolchain   # phải khớp channel trong rust-toolchain.toml
rustup component add rustfmt clippy
cargo --version
```

## 2. Chạy build gói

Từ thư mục gốc repo:

```powershell
cd <duong-dan-repo>
powershell -NoProfile -ExecutionPolicy Bypass -File .\packaging\windows\build.ps1
```

Script thực hiện, theo thứ tự:

1. `Set-StrictMode` + `$ErrorActionPreference = 'Stop'` — lỗi nào cũng dừng ngay.
2. Đọc `version` từ `Cargo.toml` (nguồn duy nhất của số phiên bản).
3. **Fail loudly** nếu thư mục `assets\fonts\svn_avenir_next\` thiếu hoặc không có **đúng 16** file `.ttf`.
4. `cargo build --release --locked` (`--locked` để không âm thầm đổi `Cargo.lock`).
5. **Fail loudly** nếu `target\release\your_truyen.exe` không tồn tại.
6. Stage vào `dist\windows\YourTruyen\`, ghi `SHA256SUMS.txt`, nén thành `dist\windows\your_truyen-windows-x86_64.zip`.

## 3. Nội dung gói

```text
dist\windows\
├── YourTruyen\
│   ├── your_truyen.exe              ← binary thật ([b]in name = "your_truyen")
│   ├── fonts\*.ttf                  ← 16 file SVN-Avenir Next
│   ├── README.md                    ← README của repo
│   ├── LICENSE                      ← CHỈ khi repo thực sự có file LICENSE*
│   ├── PACKAGING-NOTES.txt          ← prerequisite + license + trạng thái ký
│   └── SHA256SUMS.txt
└── your_truyen-windows-x86_64.zip
```

### Về font

16 file `.ttf` **đã được nhúng cứng vào binary** bằng `include_bytes!` trong
`src\platform\embedded_fonts.rs` (feature `default = ["embed-default-font"]`,
`EMBEDDED_FONT_COUNT = 16`). Gói vẫn mang theo thư mục `fonts\` vì:

- đó là bản sao người đọc được để kiểm tra/so sánh giấy phép font;
- bản build `cargo build --no-default-features` không có font nhúng và cần file rời.

Nói cách khác: **không cần chép `fonts\` vào cạnh exe để app hiển thị đúng tiếng Việt** — chỉ cần khi build tắt feature mặc định.

### Về `LICENSE`

`src\domain\app_meta.rs` khai báo `LICENSE_NAME = "MIT"` và
`LICENSE_URL = "https://opensource.org/license/mit"`. Script tự động copy tệp `LICENSE`
từ thư mục gốc vào gói phát hành.

## 4. Kiểm tra gói sau khi build

```powershell
Get-ChildItem .\dist\windows -Recurse | Select-Object FullName, Length
(Get-ChildItem .\dist\windows\YourTruyen\fonts -Filter *.ttf).Count   # phải bằng 16
Get-FileHash .\dist\windows\your_truyen-windows-x86_64.zip -Algorithm SHA256
```

Đối chiếu `SHA256SUMS.txt`:

```powershell
cd .\dist\windows\YourTruyen
Get-Content .\SHA256SUMS.txt | ForEach-Object {
    $hash, $path = $_ -split '  ', 2
    $actual = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $hash) { "MISMATCH: $path" } else { "OK: $path" }
}
```

## 5. Chạy thử

```powershell
.\dist\windows\YourTruyen\your_truyen.exe
```

Smoke test tối thiểu (thủ công, CI **không** thay thế được):

- [ ] Cửa sổ mở với tiêu đề `Your Truyện — NT Studio`.
- [ ] Menu `Trợ giúp → Giới thiệu tác giả (About)` hiển thị phiên bản app và schema.
- [ ] Gõ tiếng Việt bằng IME (Telex/VNI) vào ô nhập; ký tự `Ắ ằ ễ ộ ư ỳ` hiển thị đúng font `SVN-Avenir Next`.
- [ ] Đổi DPI hệ thống 100% → 150% → 200%, chữ không vỡ layout.

## 6. Ký số (code signing) — **CHƯA CẤU HÌNH**

Gói sinh ra bởi script này là **unsigned test artifact**:

- Không có chữ ký Authenticode, không có EV/OV certificate, không gọi `signtool.exe`.
- SmartScreen sẽ cảnh báo lần chạy đầu tiên. Đây là hành vi mong đợi, không phải lỗi build.

Khi nào có chứng chỉ, thêm bước ký **sau** `Compress-Archive` và **trước** khi upload
artifact trong `.github\workflows\release.yml` (đã có khối placeholder được đánh dấu rõ
`NOT CONFIGURED`). Cho tới lúc đó, mọi tài liệu phát hành phải ghi rõ "test artifact".

## 7. Ghi chú CI

- Workflow `.github\workflows\ci.yml` job `package` chạy `./packaging/windows/build.ps1`
  trên `windows-latest` và upload `dist\windows\*` bằng `actions/upload-artifact@v4`.
- **Không có API key của nhà cung cấp AI nào trong pipeline PR.** Script đóng gói không
  đọc `providers.toml`, không chạm keyring, không gọi mạng.
- Job `package` có bước kiểm tra chặn mọi file `.sqlite`, `providers.toml`,
  `preferences.toml`, `*.yourtruyen.zip`, `writer.lock` lọt vào artifact — artifact phát
  hành không được chứa dữ liệu cá nhân (T39 nghiệm thu).

## 8. Xử lý sự cố

| Triệu chứng | Nguyên nhân thường gặp | Cách xử lý |
|---|---|---|
| `cargo build` báo thiếu `link.exe` | Chưa cài MSVC Build Tools | Cài workload "Desktop development with C++" |
| `aws-lc-sys` báo thiếu `cmake` | CMake ngoài `PATH` | Cài CMake, mở lại shell |
| `Expected exactly 16 ... found N` | Thiếu/thừa `.ttf` | Khôi phục đủ 16 file trong `assets\fonts\svn_avenir_next\` |
| `Release binary not found` | `[[bin]] name` đổi tên | Cập nhật `$TargetBin` cho khớp `Cargo.toml` |
| `Compress-Archive` lỗi đường dẫn dài | MAX_PATH | Bật LongPathsEnabled hoặc build ở đường dẫn ngắn |
