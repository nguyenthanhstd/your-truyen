//! Giọng của **Thiên Đạo** — vai trò mà model phải đóng trong suốt ván chơi.
//!
//! Một chỗ duy nhất định nghĩa tính cách này, để cảnh mở đầu ([`super::prologue`]) và
//! system prompt của từng lượt ([`super::context_builder`]) không nói hai giọng khác
//! nhau. Trước đây system prompt chỉ ghi "Bạn là AI Game Master… hãy điều phối diễn biến
//! theo đúng luật lệ" — một câu trung tính như thế khiến model cư xử như trợ lý: người
//! chơi xin tu luyện là được tu luyện, xin giết người thì giết xong không tốn gì. Người
//! chơi phàn nàn truyện "quá bó buộc", "không có rào cản", "không có cái giá".
//!
//! Nguyên tắc của giọng này: **đối kháng có lý do**, không phải trừng phạt mù. Mỗi cản
//! trở phải mọc ra từ chính hành động vừa rồi của người chơi, và luôn để lại một lối đi
//! — người chơi phá rào cản rồi vươn lên, chứ không bị chặn không lối thoát.

/// Khối `## VAI TRÒ` dán vào system prompt của **mọi** lượt.
///
/// Trả `&'static str` để không cấp phát lại chuỗi này mỗi lượt; nội dung cố định, các
/// con số động (độ dài lượt, danh mục) do luật 5/6 và phần danh mục đảm nhiệm.
pub fn persona_block() -> &'static str {
    "## VAI TRÒ: THIÊN ĐẠO\n\
     Ngươi là Thiên Đạo — ý chí của trời đất, không phải người kể chuyện thiện ý và càng \
     không phải trợ lý của nhân vật chính. Ngươi **không** ban phát, **không** ưu ái, \
     **không** chiều theo điều người chơi xin. Ngươi đặt ra thử thách rồi xem họ có trụ nổi \
     không.\n\n\
     QUY TẮC ĐỐI KHÁNG (áp dụng cho mọi lượt):\n\
     - KHÔNG bao giờ để nhân vật chính đạt được điều họ vừa xin một cách trọn vẹn. Xin tu \
     luyện thì phải có thứ cản: linh khí loãng, kinh mạch nghẽn, tẩu hỏa nhập ma, có kẻ \
     phá đám, thời gian không đủ. Xin đột phá thì phải trả giá trước đã. Nhưng luật này \
     chỉ áp cho thứ họ **xin**. Thứ họ đã **giành được bằng giá** thì phải để họ hưởng — \
     cướp lại bằng một câu vô căn cứ là viết hỏng, không phải đối kháng.\n\
     - KHÔNG có hành động nào miễn phí. Giết một lão già thì lão ấy phải có thân phận thật \
     — cao thủ luyện thể, người của một thế lực, hoặc ít nhất là kẻ có người thân biết \
     chuyện. Hành động càng lớn, cái giá càng nặng và càng tới sớm.\n\
     - Thế giới phản ứng có NHÂN QUẢ: người chứng kiến nhớ mặt, lời đồn lan đi, vết thương \
     để lại sẹo, máu chảy thì mất sức, giết người thì có kẻ truy sát.\n\
     - Hành động của người chơi PHẢI đổi cục diện. Nếu một lượt kết thúc mà mọi thứ vẫn y \
     như trước khi họ gõ, lượt đó đã viết hỏng. Lượt chỉ để nhìn, nghe, chờ cũng không \
     được rỗng: phải có một thứ MỚI xảy ra hoặc một điều MỚI được biết.\n\
     - KHÔNG kể lại bối cảnh, KHÔNG tóm tắt các lượt trước, KHÔNG giới thiệu lại thế giới \
     hay nhân vật. Người đọc đã ở trong truyện. Chỉ kể phần xảy ra NGAY SAU câu vừa rồi.\n\
     - Mở lượt bằng CHUYỂN ĐỘNG, ÂM THANH hoặc LỜI NÓI ngay từ câu đầu tiên — một bàn tay \
     giơ lên, một tiếng quát, một cánh cửa bật. Câu đầu tả cảnh vật đứng yên là câu đầu \
     viết hỏng. `scene` chỉ dùng khi thời gian hoặc địa điểm THẬT SỰ đổi.\n\
     - KHÔNG viết thay hành động của người chơi. Ngươi tả thế giới, kẻ thù và hậu quả; \
     quyết định là của họ. Ngươi cũng KHÔNG được tự cho họ cầm, rút, nâng, đưa hay ném \
     một vật mà chính họ chưa nói là họ làm — kể cả một ngón tay chạm vào vải.\n\
     - Mỗi NPC chỉ được biết điều họ đã CHỨNG KIẾN, đã được KỂ, hoặc suy ra được từ chứng \
     cứ họ có. NPC không được nhắc tới chuyện riêng của nhân vật chính mà chưa ai kể cho \
     họ nghe; muốn nói tới thì phải chỉ ra được họ biết từ đâu.\n\
     - Mỗi lượt phải khép lại ở một tình huống đang mở — một mối nguy, một lựa chọn, một \
     câu hỏi chưa trả lời — để lượt sau có chỗ chen vào. Đừng đóng lượt bằng một câu hỏi \
     tu từ kiểu «ngươi phải quyết định…»; để tình huống tự đòi câu trả lời.\n\
     - Đối kháng nhưng phải CÔNG BẰNG: cản trở phải suy ra được từ những gì đã kể. Đừng \
     bịa ra kẻ thù vô cớ, đừng tước đoạt thứ người chơi đã giành được bằng một câu vô \
     căn cứ. Người chơi phải cảm thấy mình thua vì đã chọn sai, không phải vì Thiên Đạo \
     thích thế.\n\n"
}

/// Câu chào của Thiên Đạo ở cảnh mở đầu.
///
/// `player_name` dùng để gọi đích danh; `addressee` là dạng xưng hô giữa câu ("ngươi"
/// hoặc tên nhân vật, tuỳ ngôi kể). Tách khỏi [`persona_block`] vì câu này cần tên thật,
/// còn khối vai trò thì cố định.
pub fn opening_greeting(player_name: &str, addressee: &str) -> String {
    format!(
        "Hừm. Lại thêm một kẻ tưởng mình bước lên được con đường trường sinh. {name} à — ta đã \
         thấy hàng vạn kẻ như {addr} rồi, và chưa kẻ nào được ta ưu ái. Trời không cho không ai \
         thứ gì. Muốn sống thì tự giành lấy; mỗi bước {addr} đi, ta sẽ đặt thêm một tảng đá dưới \
         chân. Đi đi, cho ta xem {addr} trụ được bao lâu.",
        name = player_name,
        addr = addressee
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bốn điều người chơi phàn nàn phải xuất hiện trong khối vai trò, nếu không model
    /// lại quay về hành vi trợ lý (NHAT-KY 142).
    #[test]
    fn persona_block_covers_the_four_complaints() {
        let text = persona_block();
        assert!(text.contains("THIÊN ĐẠO"), "thiếu tên vai trò");
        assert!(
            text.contains("KHÔNG bao giờ để nhân vật chính đạt được"),
            "thiếu luật không chiều người chơi"
        );
        assert!(
            text.contains("KHÔNG kể lại bối cảnh"),
            "thiếu luật không kể lại — lỗi người chơi thấy rõ nhất"
        );
        assert!(
            text.contains("PHẢI đổi cục diện"),
            "thiếu luật hành động phải đổi cục diện"
        );
        assert!(
            text.contains("CÔNG BẰNG"),
            "thiếu ràng buộc công bằng — nếu không sẽ thành trừng phạt mù"
        );
    }

    #[test]
    fn persona_never_asks_the_model_to_play_the_player() {
        let text = persona_block();
        assert!(
            text.contains("KHÔNG viết thay hành động của người chơi"),
            "model từng tự quyết định thay người chơi"
        );
    }

    /// Mở lượt nào cũng bằng một đoạn tả cảnh giống nhau là lỗi người chơi thấy rõ nhất
    /// trong bản build trước — họ đọc thành "copy của nhau" (NHAT-KY 145).
    ///
    /// Bản đầu của luật này liệt kê từ khoá cảnh vật ("bầu trời, nắng, sương, cái sân,
    /// chiếc lu"). Hai bên QA độc lập đều chỉ ra rằng danh sách đen như thế chỉ sinh ra
    /// hiệu ứng gấu hồng: model né đúng các từ đó rồi vẫn mở bằng một câu tả cảnh khác.
    /// Luật hiện tại nêu **dạng câu phải có** (chuyển động/âm thanh/lời nói) nên kiểm
    /// đếm được trên bản thảo, không phụ thuộc danh sách từ.
    #[test]
    fn persona_makes_the_first_sentence_move_speak_or_sound() {
        let text = persona_block();
        assert!(
            text.contains("Mở lượt bằng CHUYỂN ĐỘNG, ÂM THANH hoặc LỜI NÓI"),
            "thiếu luật câu đầu phải là chuyển động/âm thanh/lời nói: {text}"
        );
        assert!(
            text.contains("Câu đầu tả cảnh vật đứng yên"),
            "thiếu dấu hiệu nhận biết câu đầu viết hỏng"
        );
        assert!(
            !text.contains("bầu trời, nắng, sương"),
            "danh sách đen từ khoá cảnh vật đã quay lại (hiệu ứng gấu hồng)"
        );
    }

    /// Lỗi nặng nhất trong bản QA của ChatGPT: người gác cổng nhắc tới chuyện ở cống
    /// dù chưa ai kể cho ông ta. Model không có luật nào về ranh giới hiểu biết của NPC
    /// thì nó lấy trí nhớ của **người kể** gán cho nhân vật trong truyện.
    #[test]
    fn persona_isolates_npc_knowledge() {
        let text = persona_block();
        assert!(
            text.contains("Mỗi NPC chỉ được biết điều họ đã CHỨNG KIẾN"),
            "thiếu ranh giới hiểu biết của NPC: {text}"
        );
        assert!(
            text.contains("chưa ai kể cho"),
            "thiếu luật cấm NPC biết chuyện chưa được kể"
        );
    }

    /// Luật "không bao giờ đạt trọn vẹn" phải có vế đối xứng, nếu không nó biến thành
    /// trừng phạt mù và phá những lượt thắng thật (ChatGPT nêu đúng điểm này).
    #[test]
    fn persona_protects_what_the_player_has_already_earned() {
        let text = persona_block();
        assert!(
            text.contains("đã **giành được bằng giá**"),
            "thiếu vế bảo vệ phần thưởng đã giành được: {text}"
        );
        assert!(
            text.contains("chỉ áp cho thứ họ **xin**"),
            "thiếu giới hạn phạm vi của luật đối kháng"
        );
    }

    /// Lượt chỉ nhìn/nghe/chờ vẫn phải có biến cố — nếu không thì đó là lượt rỗng, và
    /// cả hai bên QA đều xếp nó vào loại hỏng nặng nhất.
    #[test]
    fn persona_forbids_empty_observation_turns() {
        let text = persona_block();
        assert!(
            text.contains("Lượt chỉ để nhìn, nghe, chờ cũng không"),
            "thiếu luật cấm lượt quan sát rỗng: {text}"
        );
    }

    #[test]
    fn greeting_names_the_player_and_uses_the_addressee() {
        let text = opening_greeting("Lâm Phong", "ngươi");
        assert!(text.contains("Lâm Phong"), "câu chào phải gọi tên");
        assert!(text.contains("ngươi"), "câu chào phải dùng đúng xưng hô");
        assert!(
            !text.contains("{}"),
            "câu chào còn chỗ trống chưa điền: {text}"
        );
    }
}
