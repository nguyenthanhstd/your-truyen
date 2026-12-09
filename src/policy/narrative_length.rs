//! Chính sách **độ dài một lượt kể**: biến yêu cầu "mỗi lượt ra một chương" thành
//! những con số kiểm được (ký tự, số block, loại block) và **một câu chỉ dẫn** để dán
//! thẳng vào system prompt.
//!
//! Vì sao cần tệp này: ba bản sửa trước (`NHAT-KY` 109/110/112) chỉ lo model trả **đúng
//! hình dạng** JSON nên mẫu `final_result` chỉ có một block ngắn — model chép lại đúng
//! một block, mỗi lượt 170–330 ký tự. Hình dạng đúng mà nội dung rỗng thì người đọc
//! không biết chuyện gì đang xảy ra. Tệp này là nguồn duy nhất cho "bao nhiêu là đủ",
//! để prompt, mẫu JSON và test không lệch nhau.
//!
//! Tệp thuần: 0 I/O, 0 GUI, 0 phụ thuộc ngược lên `engine`/`ui`.

#[cfg(test)]
use crate::policy::limits::{MAX_STORY_BLOCKS_PER_TURN, MAX_STORY_CHARS_PER_TURN};

/// Mức dài mục tiêu của một lượt kể.
///
/// **Mặc định là `Short`** (NHAT-KY 142). Bản trước lấy `Chapter` làm mặc định và đo
/// được hậu quả thật: đòi 8 000–12 000 ký tự mỗi lượt buộc model **kể lại toàn bộ câu
/// chuyện từ đầu** trong mỗi lần người chơi gõ một câu, vì muốn đủ số ký tự thì phải
/// dựng lại bối cảnh đã kể. Người chơi phàn nàn đúng hiện tượng đó. Một lượt trò chuyện
/// phải **nối tiếp** lượt trước, không dựng lại; `Chapter` vẫn còn đó cho những đoạn cao
/// trào cần một hơi dài.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NarrativeLength {
    /// Mặc định: một lượt nối tiếp — đủ để thấy cảnh, hành động, thoại và cái giá.
    #[default]
    Short,
    /// Đoạn cao trào: ít nhất **1/3 chương**, hướng tới **một chương đầy**.
    Chapter,
}

/// Sàn cứng của một lượt "chương": dưới mức này người đọc không biết chuyện gì xảy ra.
pub const CHAPTER_MIN_CHARS: usize = 3_000;
/// Đích thấp của một chương đầy.
pub const CHAPTER_TARGET_MIN_CHARS: usize = 8_000;
/// Đích cao của một chương đầy — vẫn dưới trần `MAX_STORY_CHARS_PER_TURN`.
///
/// Hạ từ 16 000 xuống 12 000 sau khi đo: lượt `b190bda2` trả **10 651 ký tự phản hồi**
/// trong **10 220 token** (cả input), tức tiếng Việt ≈ **2,1 ký tự/token**. Trần output
/// 8 192 token của provider chỉ chở được ~17 000 ký tự phản hồi, mà JSON (blocks, plan,
/// outcomes, gợi ý) đã chiếm ~1 200–1 500 ký tự. Đòi 16 000 ký tự truyện là đòi model
/// vượt trần và bị cắt giữa cảnh — đúng thứ người chơi phàn nàn. 12 000 là mức còn chắc
/// chắn vào được, và vẫn là một chương đầy theo độ dài truyện mạng tiếng Việt.
pub const CHAPTER_TARGET_MAX_CHARS: usize = 12_000;
/// Số block tối thiểu để tả được cảnh, hành động, thoại, suy nghĩ, suy luận.
pub const CHAPTER_MIN_BLOCKS: usize = 12;
/// Số block đích của một chương đầy — vẫn dưới trần `MAX_STORY_BLOCKS_PER_TURN`.
pub const CHAPTER_TARGET_MAX_BLOCKS: usize = 24;
/// Sàn của lượt ngắn có chủ đích.
pub const SHORT_MIN_CHARS: usize = 600;
/// Đích thấp của một lượt nối tiếp.
pub const SHORT_TARGET_MIN_CHARS: usize = 1_200;
/// Đích cao của một lượt nối tiếp.
pub const SHORT_TARGET_MAX_CHARS: usize = 2_500;
/// Số block tối thiểu để một lượt nối tiếp có cảnh, hành động, thoại và cái giá.
pub const SHORT_MIN_BLOCKS: usize = 5;
/// Số block đích của lượt nối tiếp.
pub const SHORT_TARGET_MAX_BLOCKS: usize = 8;
/// Số ký tự mục tiêu cho **một** block của lượt nối tiếp.
pub const SHORT_BLOCK_TARGET_CHARS: usize = 400;

/// Số ký tự mục tiêu cho **một** block của mẫu `final_result`.
///
/// Vì sao có hằng số này: mẫu JSON là thứ model chép nhiều nhất. Bản mẫu 12 block ghi
/// "2–4 câu" cho mỗi block, nên lượt thật `20334a4b` ra đúng **3 954 ký tự / 12 block /
/// 39 câu** — chạm sàn `CHAPTER_MIN_CHARS` nhưng chỉ bằng một nửa đích 8 000, dù cùng
/// prompt có câu "mục tiêu 8 000–16 000 ký tự" (NHAT-KY 119). Đích chương chia cho sàn
/// số block là con số mẫu phải ghi, để câu chỉ dẫn và mẫu không đá nhau.
///
/// Đo lại sau khi mẫu ghi 700: lượt `b190bda2` ra **7 691 ký tự / 12 block** — model
/// viết ~92% con số trong mẫu. 800 × 12 × 0,92 ≈ 8 800, tức nằm trong đích. Chọn 800
/// chứ không 1 000: trần output 8 192 token của provider chỉ chở được ~10 000 ký tự
/// tiếng Việt cộng JSON, nên đòi nhiều hơn sẽ bị cắt giữa cảnh.
pub const CHAPTER_BLOCK_TARGET_CHARS: usize = 800;

/// Độ dài câu tiếng Việt trung bình trong truyện — đo trên lượt `20334a4b`
/// (3 954 ký tự / 39 câu ≈ 101). Chỉ dùng để đổi ký tự ra số câu trong mẫu.
pub const AVG_SENTENCE_CHARS: usize = 100;

impl NarrativeLength {
    /// Số ký tự truyện tối thiểu một lượt phải có.
    pub fn min_chars(&self) -> usize {
        match self {
            NarrativeLength::Short => SHORT_MIN_CHARS,
            NarrativeLength::Chapter => CHAPTER_MIN_CHARS,
        }
    }

    /// Khoảng ký tự nên nhắm tới `(thấp, cao)`.
    pub fn target_chars(&self) -> (usize, usize) {
        match self {
            NarrativeLength::Short => (SHORT_TARGET_MIN_CHARS, SHORT_TARGET_MAX_CHARS),
            NarrativeLength::Chapter => (CHAPTER_TARGET_MIN_CHARS, CHAPTER_TARGET_MAX_CHARS),
        }
    }

    /// Số block tối thiểu.
    pub fn min_blocks(&self) -> usize {
        match self {
            NarrativeLength::Short => SHORT_MIN_BLOCKS,
            NarrativeLength::Chapter => CHAPTER_MIN_BLOCKS,
        }
    }

    /// Số block nên nhắm tới (trần mềm).
    pub fn target_max_blocks(&self) -> usize {
        match self {
            NarrativeLength::Short => SHORT_TARGET_MAX_BLOCKS,
            NarrativeLength::Chapter => CHAPTER_TARGET_MAX_BLOCKS,
        }
    }

    /// Số ký tự mục tiêu cho **một** block của mẫu `final_result` ở mức này.
    ///
    /// Mẫu JSON là thứ model chép nhiều nhất, nên con số này phải là đích chia cho sàn
    /// số block: nhờ vậy câu chỉ dẫn và mẫu không đá nhau (NHAT-KY 114/119).
    pub fn block_target_chars(&self) -> usize {
        match self {
            NarrativeLength::Short => SHORT_BLOCK_TARGET_CHARS,
            NarrativeLength::Chapter => CHAPTER_BLOCK_TARGET_CHARS,
        }
    }

    /// `true` nếu `(chars, blocks)` đạt sàn của mức này — dùng cho test và log,
    /// **không** dùng để từ chối lượt (model trả ngắn vẫn commit, chỉ bị ghi nhận).
    pub fn is_satisfied_by(&self, chars: usize, blocks: usize) -> bool {
        chars >= self.min_chars() && blocks >= self.min_blocks()
    }

    /// Câu chỉ dẫn tiếng Việt dán vào system prompt (luật 6) **và** vào mẫu
    /// `final_result`. Mọi con số đều lấy từ hằng số ở trên, không viết tay.
    pub fn instruction_vi(&self) -> String {
        let (low, high) = self.target_chars();
        match self {
            NarrativeLength::Chapter => format!(
                "ĐỘ DÀI MỖI LƯỢT — BẮT BUỘC: `final_result` của lượt này là MỘT CHƯƠNG truyện \
                 của phần xảy ra NGAY SAU câu vừa rồi, không phải một dòng tóm tắt và cũng \
                 không phải bản kể lại từ đầu. Mục tiêu {low}–{high} ký tự truyện, \
                 {min}–{max} block. Sàn tuyệt đối là {floor} ký tự (1/3 chương) và {min} block; \
                 dưới mức đó lượt bị coi là kể thiếu. Mở chương bằng `action`: phản ứng đầu tiên \
                 của thế giới với câu vừa rồi. Block `scene` CHỈ dùng khi thời gian hoặc địa \
                 điểm THẬT SỰ đổi; nếu vẫn ở chỗ cũ thì KHÔNG mở lượt bằng một block `scene` tả \
                 lại trời, nắng, sân, hay đồ vật đã tả ở lượt trước. `dialogue` cho lời thoại \
                 (kèm `speaker_id`), `thought` cho nội tâm nhân vật chính, `inference` cho điều nhân \
                 vật suy ra được. Không lặp lại nguyên văn lời người chơi, không kể lại lượt \
                 trước, không cắt giữa cảnh: kết block cuối ở một điểm dừng tự nhiên. Nhịp câu \
                 phải so le: câu dài nhất phải dài gấp ba lần câu ngắn nhất và phải có ít nhất \
                 một câu từ bảy chữ trở xuống — câu nào cũng dài bằng nhau là dấu hiệu viết cho \
                 đủ chữ. Nếu hành động kéo dài nhiều ngày, đừng kể lần lượt từng ngày: chọn MỘT \
                 cảnh chính đắt nhất rồi nối thời gian bằng một câu.",
                low = low,
                high = high,
                min = self.min_blocks(),
                max = self.target_max_blocks(),
                floor = self.min_chars(),
            ),
            NarrativeLength::Short => format!(
                "ĐỘ DÀI MỖI LƯỢT — BẮT BUỘC: đây là MỘT LƯỢT NỐI TIẾP, không phải mở lại \
                 truyện. Kể đúng phần xảy ra NGAY SAU câu vừa rồi: mục tiêu {low}–{high} ký tự, \
                 {min}–{max} block, sàn {floor} ký tự. TUYỆT ĐỐI KHÔNG kể lại bối cảnh, không \
                 tóm tắt các lượt trước, không giới thiệu lại nhân vật hay thế giới — người đọc \
                 đã ở trong đó rồi. Mở lượt bằng `action`: phản ứng đầu tiên của thế giới với \
                 hành động vừa gõ — KHÔNG mở bằng block `scene`. Block `scene` CHỈ dùng khi thời \
                 gian hoặc địa điểm THẬT SỰ đổi; ở yên một chỗ thì đừng tả lại trời, nắng, sân, \
                 đồ vật. Sau đó dùng `dialogue` cho lời thoại (kèm `speaker_id`), `thought` cho nội \
                 tâm nhân vật chính, `inference` cho điều nhân vật suy ra. Bắt \
                 buộc có ít nhất một block `action` cho thấy hành động người chơi vừa gõ đã đổi \
                 cục diện, và ít nhất một block cho thấy CÁI GIÁ hoặc phản ứng của thế giới. Kết \
                 thúc bằng một tình huống đang mở, để lượt sau có chỗ đi tiếp. Nhịp câu phải so \
                 le: câu dài nhất phải dài gấp ba lần câu ngắn nhất và phải có ít nhất một câu \
                 từ bảy chữ trở xuống. Nếu hành động kéo dài nhiều ngày, chọn MỘT cảnh chính \
                 đắt nhất rồi nối thời gian bằng một câu, đừng kể lần lượt từng ngày.",
                low = low,
                high = high,
                min = self.min_blocks(),
                max = self.target_max_blocks(),
                floor = self.min_chars(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chapter_target_stays_under_output_limits() {
        let (_, high) = NarrativeLength::Chapter.target_chars();
        assert!(
            high <= MAX_STORY_CHARS_PER_TURN,
            "đích ký tự vượt trần lượt"
        );
        assert!(
            NarrativeLength::Chapter.target_max_blocks() <= MAX_STORY_BLOCKS_PER_TURN,
            "đích số block vượt trần lượt"
        );
        assert!(NarrativeLength::Chapter.min_chars() < high);
        assert!(NarrativeLength::Short.min_chars() < NarrativeLength::Chapter.min_chars());
    }

    #[test]
    fn default_is_short_continuation_turn() {
        // NHAT-KY 142: mặc định phải là lượt nối tiếp. `Chapter` đòi 8 000–12 000 ký tự
        // mỗi lượt, mà muốn đủ số đó thì model buộc phải dựng lại bối cảnh đã kể — đúng
        // hiện tượng "mỗi lần nhập lại render lại toàn bộ câu chuyện".
        assert_eq!(NarrativeLength::default(), NarrativeLength::Short);
        assert!(NarrativeLength::default().min_chars() < CHAPTER_MIN_CHARS);
        assert!(NarrativeLength::default().target_chars().1 <= SHORT_TARGET_MAX_CHARS);
    }

    #[test]
    fn short_instruction_forbids_recounting_past_turns() {
        let text = NarrativeLength::Short.instruction_vi();
        assert!(text.contains("NỐI TIẾP"), "thiếu luật nối tiếp: {text}");
        assert!(
            text.contains("KHÔNG kể lại"),
            "thiếu luật cấm kể lại: {text}"
        );
        assert!(
            text.contains(&SHORT_MIN_BLOCKS.to_string()),
            "thiếu sàn block trong chỉ dẫn"
        );
        assert!(
            text.contains("cái giá") || text.contains("CÁI GIÁ"),
            "thiếu luật về cái giá phải trả"
        );
    }

    /// Tên khoá trong chỉ dẫn phải khớp **đúng** tên trường wire.
    ///
    /// Bản cũ ghi `kèm `speaker`` — một trường không tồn tại: `NarrativeBlockProposal`
    /// (`ai/protocol.rs`) chỉ có `speaker_id`. Model chép đúng chữ trong prompt rồi bị
    /// verifier từ chối vì "thiếu trường", đúng loại lỗi mù đã gặp ở NHAT-KY 109.
    #[test]
    fn dialogue_asks_for_the_real_speaker_field() {
        for length in [NarrativeLength::Short, NarrativeLength::Chapter] {
            let text = length.instruction_vi();
            assert!(
                text.contains("kèm `speaker_id`"),
                "{length:?}: thiếu tên khoá `speaker_id`: {text}"
            );
            assert!(
                !text.contains("(kèm `speaker`)"),
                "{length:?}: còn tên khoá `speaker` cũ (không tồn tại trên wire): {text}"
            );
        }
    }

    /// Nhịp câu phải so le. Hai bên QA độc lập cùng đo được tỉ lệ câu dài/ngắn chỉ
    /// 1,5–1,8× ở 17/30 lượt: câu nào cũng dài bằng nhau, đọc thành văn bản hành chính.
    #[test]
    fn instruction_demands_varied_sentence_rhythm() {
        for length in [NarrativeLength::Short, NarrativeLength::Chapter] {
            let text = length.instruction_vi();
            assert!(
                text.contains("Nhịp câu phải so le"),
                "{length:?}: thiếu luật nhịp câu: {text}"
            );
            assert!(
                text.contains("gấp ba lần"),
                "{length:?}: thiếu tỉ lệ câu dài/ngắn kiểm được"
            );
            assert!(
                text.contains("bảy chữ trở xuống"),
                "{length:?}: thiếu yêu cầu có câu ngắn"
            );
        }
    }

    #[test]
    fn instruction_asks_for_one_focal_scene_on_long_waits() {
        let text = NarrativeLength::Short.instruction_vi();
        assert!(
            text.contains("MỘT cảnh chính"),
            "thiếu luật chọn một cảnh chính khi hành động kéo dài nhiều ngày: {text}"
        );
    }

    #[test]
    fn block_target_matches_the_turn_budget() {
        // Mẫu `final_result` phải là đích chia cho sàn số block, nếu không câu chỉ dẫn
        // và mẫu sẽ đá nhau (NHAT-KY 114/119).
        for length in [NarrativeLength::Short, NarrativeLength::Chapter] {
            let projected = length.block_target_chars() * length.min_blocks();
            assert!(
                projected >= length.target_chars().0,
                "{length:?}: {projected} ký tự mẫu không đạt đích {}",
                length.target_chars().0
            );
        }
    }

    /// `scene` phải còn trong chỉ dẫn (test `instruction_quotes_the_real_numbers` cần),
    /// nhưng **không** được là loại block được chỉ định để MỞ lượt: mở bằng `scene` là
    /// nguồn gốc hiện tượng "lượt nào cũng có một đoạn tả cảnh giống nhau" (NHAT-KY 145).
    #[test]
    fn continuation_turn_opens_with_action_not_scene() {
        for length in [NarrativeLength::Short, NarrativeLength::Chapter] {
            let text = length.instruction_vi();
            assert!(
                text.contains("bằng `action`"),
                "{length:?}: thiếu chỉ dẫn mở lượt bằng `action`: {text}"
            );
            assert!(
                text.contains("THẬT SỰ đổi"),
                "{length:?}: thiếu ràng buộc `scene` chỉ dùng khi cảnh đổi: {text}"
            );
            assert!(
                text.contains("scene"),
                "{length:?}: từ khoá `scene` bị xoá mất — `instruction_quotes_the_real_numbers` sẽ hỏng"
            );
            // Chỉ dẫn mở lượt phải đứng TRƯỚC mọi chỗ nhắc `scene` khác, để model thấy
            // "mở bằng action" trước khi thấy tên block cảnh.
            let open_at = text.find("bằng `action`").unwrap();
            let scene_at = text.find("`scene`").unwrap();
            assert!(
                open_at < scene_at,
                "{length:?}: `scene` xuất hiện trước chỉ dẫn mở lượt bằng `action`"
            );
        }
    }

    #[test]
    fn instruction_quotes_the_real_numbers() {
        let text = NarrativeLength::Chapter.instruction_vi();
        for needle in [
            &CHAPTER_TARGET_MIN_CHARS.to_string(),
            &CHAPTER_TARGET_MAX_CHARS.to_string(),
            &CHAPTER_MIN_CHARS.to_string(),
            &CHAPTER_MIN_BLOCKS.to_string(),
        ] {
            assert!(
                text.contains(needle.as_str()),
                "thiếu số {needle} trong chỉ dẫn"
            );
        }
        // Nhắc đúng tên các loại block có trong `NarrativeBlockKind`.
        for kind in ["scene", "action", "dialogue", "thought", "inference"] {
            assert!(text.contains(kind), "thiếu loại block {kind}");
        }
    }

    #[test]
    fn satisfaction_floor_holds() {
        assert!(NarrativeLength::Chapter.is_satisfied_by(CHAPTER_MIN_CHARS, CHAPTER_MIN_BLOCKS));
        assert!(
            !NarrativeLength::Chapter.is_satisfied_by(CHAPTER_MIN_CHARS - 1, CHAPTER_MIN_BLOCKS)
        );
        assert!(
            !NarrativeLength::Chapter.is_satisfied_by(CHAPTER_MIN_CHARS, CHAPTER_MIN_BLOCKS - 1)
        );
    }
}
