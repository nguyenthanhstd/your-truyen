# PLAN — Thiết kế & Lộ trình cộng đồng cho Your Truyện

Tài liệu này là bản tóm tắt thiết kế cốt lõi và các hướng mở rộng của **Your Truyện** để người đóng góp mới có thể nắm nhanh kiến trúc, luật chơi và tiếp tục cải thiện dự án mà không cần đọc hàng chục đặc tả nội bộ.

---

## 1. Tầm nhìn & Nguyên tắc cốt lõi

**Your Truyện** là game nhập vai bằng văn bản (hiện có bộ luật mẫu Tu Tiên) nơi người chơi hành động tự do bằng ngôn ngữ tự nhiên, còn AI làm Game Master. Để game chơi dài không bị "mất trí nhớ", không bị AI bịa chỉ số và không hỏng bản lưu, toàn bộ dự án bám theo 6 nguyên tắc sau:

1. **Rust là nguồn sự thật duy nhất (Single Authority):** AI kể chuyện và đề xuất hành động/thay đổi; Rust kiểm tra điều kiện, kẹp trần/sàn chỉ số, tính RNG tất định và chỉ ghi trạng thái hợp lệ vào SQLite. Truyện kể không bao giờ tự ý ghi đè dữ liệu.
2. **Không commit hợp lệ = thế giới không đổi:** Mọi thay đổi trong một lượt đi qua một SQLite transaction (`BEGIN IMMEDIATE`). Nếu mất mạng, hủy lượt, JSON lỗi hoặc vi phạm luật, bản lưu vẫn nguyên vẹn ở revision cũ.
3. **Không phụ thuộc hội thoại trên server AI:** Ngữ cảnh mỗi lượt được dựng lại từ SQLite theo ngân sách token (trạng thái hiện tại + scene memory + RAG/tài liệu dẫn hướng). Người chơi có thể đóng app, đổi model hoặc đổi nhà cung cấp bất cứ lúc nào.
4. **Không rò rỉ tri thức (`KnownLifeStatus`):** Những gì hiển thị cho người chơi (màu sống/chết của NPC, tin đồn/đầu mối, kết quả tìm kiếm) được tính thuần theo góc nhìn và quan sát mà nhân vật chính được phép biết tại nhánh/revision đang mở.
5. **Tách biệt rạch ròi theo tầng:** Phụ thuộc chỉ đi một chiều `domain <- policy / storage / ai <- engine <- ui`.
   - `src/domain/` thuần logic: **không** I/O, **không** HTTP, **không** GUI, ưu tiên `BTreeMap`/`BTreeSet` để kết quả tất định.
   - `src/ui/` chỉ đọc ViewModel/DTO và gửi `UiCommand` qua `UiBridge`; không giữ kết nối SQLite và không gọi AI trực tiếp.
6. **An toàn bí mật & dữ liệu cá nhân:** API key chỉ nằm trong OS Keyring hoặc biến môi trường — không bao giờ lưu plaintext vào TOML, SQLite hay file xuất `.yourtruyen.zip`.

---

## 2. Kiến trúc hệ thống

```text
┌──────────────────────────────────────────────────────────┐
│                     UI (egui / eframe)                   │
│   Chat · Composer (IME/Undo) · Status · Inventory · Modals│
└──────────────────────────┬───────────────────────────────┘
                           │ UiCommand / UiEvent (generation-tagged)
┌──────────────────────────▼───────────────────────────────┐
│                    Engine Coordinator                    │
│  Intent Router · Context Builder · Turn Runner · Verifier│
│  Timeline Scheduler · Prologue · Bootstrap               │
└───────┬──────────────────┬──────────────────┬────────────┘
        │                  │                  │
┌───────▼───────┐  ┌───────▼────────┐  ┌──────▼───────────┐
│    Domain     │  │   AI Adapter   │  │     Storage      │
│ Pure rules &  │  │ OpenAI-compat  │  │ SQLite (WAL)     │
│ deterministic │  │ Strict JSON    │  │ 23 migrations    │
│ resolvers/RNG │  │ Narrow norm.   │  │ Snapshot/Rewind  │
│ (0 I/O)       │  │ SSE + Budget   │  │ ZIP & FTS5       │
└───────────────┘  └────────────────┘  └──────────────────┘
```

### Một số thiết kế kỹ thuật đáng chú ý
- **Migration Append-Only (`migrations/0001..0023.sql`):** Không sửa migration cũ đã phát hành; khi thêm bảng/cột mới, tạo file migration tiếp theo, tăng `CURRENT_SCHEMA_VERSION` trong `src/storage/migrations.rs` và giữ tương thích ngược cho bản lưu cũ (có tự sao lưu `pre_migration/`).
- **Sidecar `user_notes.sqlite`:** Ghi chú cá nhân, dấu trang, báo AI hiểu sai, sổ tay bí ẩn được lưu tách khỏi `world.sqlite` nên không làm tăng `save_meta.revision` và không bị lẫn vào file `.yourtruyen.zip` khi xuất mặc định.
- **Gói màn chơi `.yourtruyen.zip`:** Xuất từ bản staging đã xóa raw AI trace và chạy `VACUUM INTO` để sạch vật lý; khi nhập luôn tạo một bản lưu mới, không bao giờ ghi đè save hiện có.
- **Độ phản hồi UI (`UiBridge` + `UiWaker`):** Engine chạy bất đồng bộ trên Tokio runtime riêng, gắn `generation` cho mọi event để chặn dữ liệu trễ từ save/nhánh cũ.

---

## 3. Gameplay & Giao thức AI (Single Agent Loop — JSON v2)

### Hệ thống gameplay hiện có
- **Khởi tạo thế giới:** Tạo thế giới mới từ mẫu hoặc mô tả tự do (AI dựng bản nháp -> kiểm chứng tính liên thông bản đồ -> commit bản lưu revision 1).
- **Giải quyết hành động tất định (Resolvers):** Di chuyển theo cạnh bản đồ và thời gian hành trình, mua/bán & tiêu hao vật phẩm, chiến đấu (đòn đánh/phản công/rút lui theo RNG tất định), tu luyện theo đường cong cấp độ, đột phá cảnh giới theo bảng cảnh giới, hồi phục sinh lực/linh khí/thể lực theo thời gian truyện và cơ chế bất tỉnh/tỉnh lại.
- **Nhiệm vụ, NPC & Quan hệ:** Quan hệ có hướng (thân thiện/tin cậy), khế ước/vai trò đồng hành, trạng thái sống/chết theo nhận thức người xem (`KnownLifeStatus`).
- **Độ khó & Vùng nguy hiểm:** 5 preset độ khó theo từng save; vùng an toàn / hỗn hợp / nguy hiểm với cơ hội chạm trán và bẫy môi trường.
- **Đồng hồ & Dòng thời gian (`TimelineScheduler`):** Mốc thời gian truyện 24h (`Ngày X lúc HHhMM`) đồng bộ vào prompt; hỗ trợ lập kế hoạch nhiều actor và cổng duyệt kế hoạch phối hợp (`AwaitingPlanApproval` tạm dừng bộ đếm timeout).
- **Chơi truyện dài:** Thử lại / phân nhánh từ revision trước, cây nhánh, tóm tắt khi quay lại save, dấu trang, sổ tay bí ẩn, xuất truyện Markdown.

### Luồng xử lý một lượt (Single Agent Loop)
1. **Kiểm tra đầu vào & Idempotency:** Chuẩn hóa input (`policy/input`), phân loại loại yêu cầu (`Gameplay | Hypothetical | OutOfStory`), kiểm tra trùng `request_id` + fingerprint trước khi kiểm `expected_base_revision`.
2. **Định tuyến ý định (`intent_router`):** Nhận diện các hành động tất định (di chuyển, dùng đồ, mua/bán, tu luyện, đột phá, tấn công/tương tác NPC...) để Rust tính trước hiệu lực chính thức hoặc chuyển sang mô phỏng.
3. **Vòng lặp gọi AI có kiểm soát (`loop_controller`):**
   - Mỗi vòng mang `loop_flag`, số vòng, chế độ và ngân sách còn lại (`max_rounds`, `max_http_attempts`, `turn_token_budget`).
   - AI có thể trả về:
     - `need_files`: xin đọc thêm tài liệu ngữ cảnh từ `ContextFileStore` (giới hạn kích thước, kiểm SHA-256 & UTF-8).
     - `need_simulation`: gửi kế hoạch hành động để Rust khóa plan hash, chạy `TimelineScheduler` & RNG rồi trả kết quả chính thức.
     - `final_result`: trả về các block truyện có phân loại (`scene`, `action`, `dialogue`, `thought`, `system`...) kèm đề xuất cập nhật trạng thái trong **cùng một JSON cuối** (không gọi thêm lượt kể chuyện riêng).
4. **Parse nghiêm ngặt & Kiểm chứng (`strict_json` → `json_normalizer` → `final_verifier`):**
   - Từ chối duplicate keys, JSON cụt hoặc trailing data. Chỉ bật bộ chuẩn hóa hẹp (gỡ BOM / markdown fence / escape xuống dòng trong trường văn bản) khi cấu hình cho phép.
   - Đối chiếu 1-1 giữa hiệu lực Rust đã chốt và `state_updates` model khai báo; kiểm tra câu chữ không mâu thuẫn với các chỉ số bị kẹp trần/sàn.
5. **Commit nguyên tử:** Lưu snapshot `rewind_base` (ngoài transaction), ghi đồng thời trạng thái mới theo revision, `timeline_events` và narrative blocks trong 1 transaction.

---

## 4. Hiện trạng & Các hướng cộng đồng có thể cải thiện

### Đã hoạt động ổn định
- Lõi domain, 23 SQLite migrations, toàn bộ hệ thống test tự động (unit + integration + contract + recovery + archive).
- Giao diện desktop `egui/eframe` trên Windows (đã chạy thực tế & đóng gói).
- Adapter OpenAI-compatible + SSE streaming + keyring bảo mật.

### Những hạng mục rất phù hợp để cộng đồng đóng góp
1. **Kiểm thử & tinh chỉnh Linux / macOS:**
   - Hiện mới chạy build + test headless trên CI cho Linux/macOS; rất cần cộng đồng test GUI thực tế, IME tiếng Việt (IBus/Fcitx5/macOS Vietnamese IME), phím tắt `Command` trên macOS và DPI 150%–200%.
2. **Thay thế bộ font mặc định sang font mã nguồn mở (Open Font License):**
   - Bộ font nhúng hiện tại trong `assets/fonts/svn_avenir_next/` là bản Việt hóa của font thương mại. Rất nên chuyển sang một họ font hỗ trợ tiếng Việt đẹp có giấy phép OFL (ví dụ *Be Vietnam Pro*, *Noto Sans*, *Inter*) để dự án sạch 100% về mặt bản quyền phân phối.
3. **Quản lý nhiều hồ sơ AI (Multi-profile switcher):**
   - Hiện ứng dụng đọc hồ sơ đầu tiên trong `providers.toml`; có thể mở rộng UI cho phép chuyển nhanh giữa nhiều provider/model (ví dụ model rẻ cho vòng đọc tệp và model mạnh cho lượt chính, hoặc chuyển nhanh giữa local Ollama và cloud API).
4. **Mở rộng bộ luật & chủ đề thế giới (`content/templates/`):**
   - Thiết kế hiện tại tách được rule pack theo tệp `rules.toml`; cộng đồng có thể tạo thêm các bộ luật ngoài Tu Tiên (Kiếm Hiệp, Huyền Huyễn phương Tây, Sci-Fi, Sinh tồn...) hoặc bổ sung hệ thống kỹ năng/chế đan/luyện khí sâu hơn.
5. **Cân bằng gameplay & tối ưu prompt:**
   - Tinh chỉnh đường cong tu luyện, chiến đấu nhiều phe, hệ thống kinh tế/nhiệm vụ động, và hỗ trợ đa ngôn ngữ (i18n ngoài tiếng Việt).
6. **Cải thiện trải nghiệm UI/UX & Trợ năng (Accessibility):**
   - Gắn nhãn trợ năng đầy đủ cho `accesskit`, chế độ High Contrast, hoàn thiện form tùy biến hồ sơ nhân vật chi tiết hơn, và bộ cài đặt (installer) / ký số (code signing) khi phát hành chính thức.

---

## 5. Gợi ý bắt đầu nhanh cho Contributor

- Muốn sửa **luật chơi / chỉ số / cân bằng**: bắt đầu từ `src/domain/` và `content/templates/tu_tien_co_ban/rules.toml`.
- Muốn sửa **prompt / vòng lặp AI / tương thích nhà cung cấp**: xem `src/ai/`, `src/engine/turn_runner.rs`, `src/engine/context_builder.rs`, `src/engine/heaven_persona.rs`.
- Muốn sửa **lưu trữ / migration / xuất nhập ZIP**: xem `src/storage/` và `migrations/`.
- Muốn sửa **giao diện**: xem `src/ui/` (entry chính ở `src/ui/app.rs` và `src/ui/layout.rs`).

Mọi đóng góp nên giữ nguyên tắc **một file đảm nhiệm một việc hẹp**, có test đi kèm và chạy qua đủ 4 cổng Rust (`fmt`, `check`, `clippy -D warnings`, `test --locked`).
