//! Cảnh mở đầu (prologue) của một bản lưu — **sinh ra tất định**, không ghi vào DB.
//!
//! Vì sao không phải một lượt thật: `narrative_blocks.turn_id` có khoá ngoại tới
//! `turn_commits`, mà `turn_commits.request_id` lại khoá ngoại tới `requests`. Muốn có
//! một lượt mở đầu thật thì phải chèn chuỗi `requests` → `turn_commits` → `messages` →
//! `narrative_blocks`, tức là **tăng `turn_counter`**, đẩy `save_revisions` lên thêm một
//! revision và làm lệch mọi thứ đọc theo lượt (`read_transcript_page`, tóm tắt lịch sử,
//! rewind). Cảnh mở đầu là phần *dẫn truyện bất biến* của bản lưu, nên nó được dựng lại
//! mỗi lần nạp save từ chính dữ liệu đã có: tên thế giới, lore, ngôi kể, nhân vật chính,
//! địa điểm xuất phát và NPC đang ở đó.
//!
//! Hàm ở đây **thuần**: không I/O, không đọc DB, để test được bằng dữ liệu dựng tay.

use crate::domain::character::CharacterRole;
use crate::domain::outcome::NarrativeBlockKind;
use crate::domain::world::{NarrationPerspective, WorldSnapshot};
use crate::engine::view_models::NarrativeBlockView;

/// Những sự thật tối thiểu mà cảnh mở đầu cần, đã tách khỏi `WorldSnapshot` để test
/// không phải dựng cả một snapshot đầy đủ.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpeningFacts {
    pub player_name: String,
    pub location_name: String,
    pub location_description: String,
    pub danger_level: u32,
    /// Nhãn cảnh giới hiện tại, ví dụ "Luyện Khí tầng 1". Rỗng nghĩa là chưa rõ.
    pub realm_label: String,
    /// Tên NPC đang ở cùng địa điểm với người chơi (đã sắp xếp, tối đa 3).
    pub companions: Vec<String>,
}

impl OpeningFacts {
    /// Rút ra từ snapshot tại revision đang đọc. Thiếu dữ liệu thì dùng nhãn trung tính
    /// thay vì bịa — cảnh mở đầu không được nói sai về thế giới.
    pub fn from_snapshot(snapshot: &WorldSnapshot) -> Self {
        let player = snapshot.characters.get(&snapshot.player_character_id);
        let player_name = player
            .map(|c| c.name.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Kẻ vô danh".to_string());
        let location = player.and_then(|c| snapshot.locations.get(&c.location_id));
        let location_name = location
            .map(|l| l.name.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "một nơi không tên".to_string());
        let realm_label = player
            .map(|c| {
                let realm = c.cultivation.realm_name.trim();
                if realm.is_empty() {
                    String::new()
                } else if c.cultivation.stage == 0 {
                    realm.to_string()
                } else {
                    format!("{} tầng {}", realm, c.cultivation.stage)
                }
            })
            .unwrap_or_default();

        let mut companions: Vec<String> = player
            .map(|c| {
                snapshot
                    .characters
                    .values()
                    .filter(|other| other.id != c.id && other.role == CharacterRole::Npc)
                    .filter(|other| other.location_id == c.location_id)
                    .map(|other| other.name.trim().to_string())
                    .filter(|name| !name.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        companions.sort();
        companions.dedup();
        companions.truncate(3);

        Self {
            player_name,
            location_name,
            location_description: location
                .map(|l| l.description.trim().to_string())
                .unwrap_or_default(),
            danger_level: location.map(|l| l.danger_level).unwrap_or(0),
            realm_label,
            companions,
        }
    }

    /// Neo cảnh mở đầu vào **chỗ đã thức dậy** thay vì chỗ đang đứng.
    ///
    /// Danh tính (tên, cảnh giới) đổi được trong lúc chơi nên lấy từ `self`; còn địa
    /// điểm, mô tả, mức nguy hiểm và NPC chứng kiến lấy từ `start` — facts của revision
    /// khởi tạo. Không có bước này thì mỗi lần `load_save` câu "tỉnh dậy giữa <địa điểm>"
    /// lại trôi theo chân người chơi, tới mức nói sai cả nơi xuất phát (F17).
    pub fn anchored_at(&self, start: &Self) -> Self {
        Self {
            player_name: self.player_name.clone(),
            realm_label: self.realm_label.clone(),
            location_name: start.location_name.clone(),
            location_description: start.location_description.clone(),
            danger_level: start.danger_level,
            companions: start.companions.clone(),
        }
    }
}

/// Các thiết lập của bản lưu mà cảnh mở đầu đọc được. Đây **không** phải
/// [`crate::domain::world::WorldSettings`] vì cảnh mở đầu còn cần `lore_summary` — một
/// khoá `world_settings` không nằm trong struct miền.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpeningContext {
    pub world_name: String,
    pub lore_summary: String,
    pub tone: String,
    pub perspective: NarrationPerspective,
}

impl Default for OpeningContext {
    fn default() -> Self {
        Self {
            world_name: "Thế Giới Tu Tiên Mặc Định".to_string(),
            lore_summary: String::new(),
            tone: "xianxia".to_string(),
            perspective: NarrationPerspective::SecondPersonLimited,
        }
    }
}

impl OpeningContext {
    /// Dựng từ bảng `world_settings` đã đọc thành map. Khoá thiếu thì lấy mặc định, riêng
    /// `narration_perspective` lạ thì rơi về ngôi thứ hai hạn tri (mặc định của dự án).
    pub fn from_settings_map(settings: &std::collections::BTreeMap<String, String>) -> Self {
        let defaults = Self::default();
        let read = |key: &str| {
            settings
                .get(key)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        Self {
            world_name: read("world_name").unwrap_or(defaults.world_name),
            lore_summary: read("lore_summary").unwrap_or_default(),
            tone: read("tone").unwrap_or(defaults.tone),
            perspective: read("narration_perspective")
                .and_then(|raw| NarrationPerspective::from_setting_str(&raw))
                .unwrap_or(defaults.perspective),
        }
    }
}

/// Cảnh mở đầu đã dựng sẵn để UI vẽ ở đầu transcript.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpeningScene {
    pub title: String,
    pub world_name: String,
    pub player_name: String,
    pub location_name: String,
    pub blocks: Vec<NarrativeBlockView>,
    /// Câu móc cuối cảnh — UI có thể dùng cho nhãn gợi ý ở khung nhập.
    pub hook: String,
}

/// Đại từ/danh xưng theo ngôi kể. Giữ ở một chỗ để mọi câu trong cảnh mở đầu nhất quán.
struct Voice {
    /// Chủ ngữ chỉ nhân vật chính: "Ngươi" (ngôi 2) hoặc tên nhân vật (ngôi 3).
    actor: String,
    /// Dạng dùng giữa câu khi nói với nhân vật: "ngươi" hoặc tên.
    addressee: String,
    /// Sở hữu: "của ngươi" hoặc "của <tên>".
    possessive: String,
    second_person: bool,
}

impl Voice {
    fn new(facts: &OpeningFacts, perspective: NarrationPerspective) -> Self {
        match perspective {
            NarrationPerspective::SecondPersonLimited => Self {
                actor: "Ngươi".to_string(),
                addressee: "ngươi".to_string(),
                possessive: "của ngươi".to_string(),
                second_person: true,
            },
            NarrationPerspective::ThirdPersonLimited
            | NarrationPerspective::ThirdPersonOmniscient => Self {
                actor: facts.player_name.clone(),
                addressee: facts.player_name.clone(),
                possessive: format!("của {}", facts.player_name),
                second_person: false,
            },
        }
    }

    /// "Ngươi" viết hoa ở đầu câu cho ngôi 2, tên riêng cho ngôi 3.
    fn sentence_start(&self) -> &str {
        &self.actor
    }
}

fn block(ordinal: usize, kind: NarrativeBlockKind, text: String) -> NarrativeBlockView {
    NarrativeBlockView {
        id: format!("opening_{ordinal}"),
        kind,
        speaker_label: None,
        channel: None,
        text,
    }
}

fn dialogue(ordinal: usize, speaker: &str, text: String) -> NarrativeBlockView {
    NarrativeBlockView {
        id: format!("opening_{ordinal}"),
        kind: NarrativeBlockKind::Dialogue,
        speaker_label: Some(speaker.to_string()),
        channel: None,
        text,
    }
}

fn danger_flavour(danger_level: u32) -> &'static str {
    match danger_level {
        0..=1 => "Nơi này tạm yên ổn, nhưng ở đây chẳng có gì yên ổn mãi.",
        2..=3 => "Không khí có mùi của thứ gì đó đang rình rập, chờ kẻ sơ hở.",
        _ => {
            "Sát khí dày tới mức da thịt nhói lên — nơi này có thể nuốt chửng kẻ yếu trong một nhịp thở."
        }
    }
}

/// Dựng cảnh mở đầu. Hàm thuần: cùng đầu vào luôn ra cùng đầu ra, không đọc thời gian
/// hay RNG, nên hai lần nạp cùng một bản lưu cho ra đúng một cảnh.
pub fn build_opening_scene(facts: &OpeningFacts, ctx: &OpeningContext) -> OpeningScene {
    let voice = Voice::new(facts, ctx.perspective);
    let mut blocks = Vec::new();

    // 1. Thức tỉnh — móc cảm xúc đầu tiên, luôn nêu tên địa điểm. Chủ ngữ đã theo ngôi
    //    kể nên câu này dùng chung được cho cả hai trường phái.
    blocks.push(block(
        0,
        NarrativeBlockKind::Scene,
        format!(
            "{} tỉnh dậy giữa {}. Đầu đau như có tiếng chuông đồng đập bên trong hộp sọ. \
             Ký ức cuối cùng {} là một mảng tối nhoè, và thứ duy nhất còn rõ ràng là tiếng \
             tim đập thình thịch trong lồng ngực.",
            voice.sentence_start(),
            facts.location_name,
            voice.possessive
        ),
    ));

    // 2. Bối cảnh thế giới (lore người chơi đã nhập khi tạo save).
    let lore = ctx.lore_summary.trim();
    if !lore.is_empty() {
        blocks.push(block(
            blocks.len(),
            NarrativeBlockKind::Scene,
            lore.to_string(),
        ));
    }

    // 3. Địa điểm xuất phát: mô tả + mức nguy hiểm.
    let mut place = format!("{}.", facts.location_name);
    if !facts.location_description.is_empty() {
        place.push(' ');
        place.push_str(&facts.location_description);
        if !facts.location_description.ends_with(['.', '!', '?']) {
            place.push('.');
        }
    }
    place.push(' ');
    place.push_str(danger_flavour(facts.danger_level));
    blocks.push(block(blocks.len(), NarrativeBlockKind::Scene, place));

    // 4. Trạng thái bản thân — neo người chơi vào cơ thể và cảnh giới hiện tại.
    let body = if voice.second_person {
        let realm = if facts.realm_label.is_empty() {
            String::new()
        } else {
            format!(
                " Cảnh giới hiện tại chỉ là {}, thấp tới mức ngươi cảm nhận được sự chênh \
                 lệch giữa mình và thế giới này.",
                facts.realm_label
            )
        };
        format!(
            "Ngươi không biết mình đã nằm đây bao lâu. Cơ thể {} rã rời, cổ họng khô rát, \
             nhưng linh khí trong không khí vẫn luôn ở đó — mỏng, lạnh, và chờ được nắm lấy.{}",
            voice.possessive, realm
        )
    } else {
        let realm = if facts.realm_label.is_empty() {
            String::new()
        } else {
            format!(
                " Cảnh giới hiện tại chỉ là {}, thấp tới mức sự chênh lệch giữa {} và thế \
                 giới này hiện ra quá rõ.",
                facts.realm_label, facts.player_name
            )
        };
        format!(
            "Không ai biết {} đã nằm đây bao lâu. Cơ thể {} rã rời, cổ họng khô rát, nhưng \
             linh khí trong không khí vẫn luôn ở đó — mỏng, lạnh, và chờ được nắm lấy.{}",
            facts.player_name, voice.possessive, realm
        )
    };
    blocks.push(block(blocks.len(), NarrativeBlockKind::Thought, body));

    // 5. Thiên Đạo lên tiếng: đặt luật chơi ngay từ câu đầu, để người chơi hiểu thế giới
    //    này không chiều họ. Đây là giọng *đối kháng có lý do*, không phải trừng phạt mù.
    //    Câu chào lấy từ `heaven_persona` để cảnh mở đầu và system prompt của từng lượt
    //    không nói hai giọng khác nhau (NHAT-KY 142).
    let heaven = super::heaven_persona::opening_greeting(&facts.player_name, &voice.addressee);
    blocks.push(dialogue(blocks.len(), "Thiên Đạo", heaven));

    // 6. Ai đang ở quanh đây — neo người chơi vào quan hệ xã hội của địa điểm.
    let surroundings = if facts.companions.is_empty() {
        format!(
            "Chung quanh {} không một bóng người. Chỉ có tiếng gió lùa qua khe đá và mùi đất \
             ẩm. Không ai sẽ tới cứu {}.",
            facts.location_name, voice.addressee
        )
    } else {
        let names = match facts.companions.len() {
            1 => facts.companions[0].clone(),
            n => format!(
                "{} và {}",
                facts.companions[..n - 1].join(", "),
                facts.companions[n - 1]
            ),
        };
        format!(
            "Không xa chỗ {} nằm có {}. Chưa ai để ý tới {}, hoặc họ đang giả vờ không để ý — \
             cả hai khả năng đều không tốt cho {}.",
            voice.addressee, names, voice.addressee, voice.addressee
        )
    };
    blocks.push(block(blocks.len(), NarrativeBlockKind::Scene, surroundings));

    // 7. Móc hành động — nối thẳng vào khung nhập.
    let hook = if voice.second_person {
        "Giờ ngươi làm gì tiếp theo?".to_string()
    } else {
        format!("Giờ {} làm gì tiếp theo?", facts.player_name)
    };
    blocks.push(block(
        blocks.len(),
        NarrativeBlockKind::System,
        format!(
            "{} Nhập hành động ở khung bên dưới rồi nhấn Ctrl+Enter (hoặc nút Gửi).",
            hook
        ),
    ));

    OpeningScene {
        title: format!("Mở đầu — {}", ctx.world_name),
        world_name: ctx.world_name.clone(),
        player_name: facts.player_name.clone(),
        location_name: facts.location_name.clone(),
        blocks,
        hook,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> OpeningFacts {
        OpeningFacts {
            player_name: "Hàn Lập".to_string(),
            location_name: "Thanh Phong Trấn".to_string(),
            location_description: "Một thị trấn nhỏ nằm sát chân núi, sương mù quanh năm."
                .to_string(),
            danger_level: 2,
            realm_label: "Luyện Khí tầng 1".to_string(),
            companions: vec!["Lão Trần".to_string()],
        }
    }

    fn ctx(perspective: NarrationPerspective) -> OpeningContext {
        OpeningContext {
            world_name: "Thanh Vân Giới".to_string(),
            lore_summary: "Ba nghìn năm trước, một trận đại chiến đã xoá sổ cả một tông môn."
                .to_string(),
            tone: "xianxia".to_string(),
            perspective,
        }
    }

    fn concat(scene: &OpeningScene) -> String {
        scene
            .blocks
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn scene_names_the_player_and_the_start_location() {
        let scene = build_opening_scene(&facts(), &ctx(NarrationPerspective::SecondPersonLimited));
        let all = concat(&scene);
        assert!(
            all.contains("Hàn Lập"),
            "cảnh mở đầu phải nêu tên người chơi"
        );
        assert!(
            all.contains("Thanh Phong Trấn"),
            "cảnh mở đầu phải nêu địa điểm xuất phát"
        );
        assert!(
            all.contains("Lão Trần"),
            "cảnh mở đầu phải nêu NPC đang ở cùng địa điểm"
        );
        assert!(scene.title.contains("Thanh Vân Giới"));
    }

    #[test]
    fn scene_switches_pronouns_with_perspective() {
        let second = build_opening_scene(&facts(), &ctx(NarrationPerspective::SecondPersonLimited));
        assert!(second.hook.contains("ngươi"));
        assert!(!concat(&second).is_empty());

        let third = build_opening_scene(&facts(), &ctx(NarrationPerspective::ThirdPersonLimited));
        let third_text = concat(&third);
        assert!(
            third.hook.contains("Hàn Lập"),
            "ngôi thứ ba phải gọi tên thay vì 'ngươi'"
        );
        assert!(
            !third_text.contains("Ngươi"),
            "ngôi thứ ba không được dùng đại từ ngôi hai"
        );
    }

    #[test]
    fn scene_is_deterministic_and_has_a_heaven_dao_voice() {
        let a = build_opening_scene(&facts(), &ctx(NarrationPerspective::SecondPersonLimited));
        let b = build_opening_scene(&facts(), &ctx(NarrationPerspective::SecondPersonLimited));
        assert_eq!(a, b, "cảnh mở đầu phải tất định");

        let heaven = a
            .blocks
            .iter()
            .find(|b| b.speaker_label.as_deref() == Some("Thiên Đạo"))
            .expect("phải có lời Thiên Đạo đặt luật chơi ngay từ đầu");
        assert_eq!(heaven.kind, NarrativeBlockKind::Dialogue);

        let last = a.blocks.last().expect("cảnh mở đầu không được rỗng");
        assert_eq!(last.kind, NarrativeBlockKind::System);
        assert!(last.text.contains("làm gì tiếp theo"));
    }

    #[test]
    fn scene_survives_a_snapshot_with_no_npcs_or_lore() {
        let mut bare = facts();
        bare.companions.clear();
        bare.realm_label.clear();
        bare.location_description.clear();
        let scene = build_opening_scene(
            &bare,
            &OpeningContext {
                lore_summary: "   ".to_string(),
                ..ctx(NarrationPerspective::SecondPersonLimited)
            },
        );
        let all = concat(&scene);
        assert!(all.contains("không một bóng người"));
        assert!(!all.contains("  "), "không được để khoảng trắng đôi: {all}");
    }

    #[test]
    fn settings_map_defaults_are_used_for_missing_keys() {
        let mut map = std::collections::BTreeMap::new();
        map.insert("world_name".to_string(), "  ".to_string());
        map.insert(
            "narration_perspective".to_string(),
            "third_person_omniscient".to_string(),
        );
        let parsed = OpeningContext::from_settings_map(&map);
        assert_eq!(
            parsed.perspective,
            NarrationPerspective::ThirdPersonOmniscient
        );
        assert!(!parsed.world_name.trim().is_empty());

        let fallback = OpeningContext::from_settings_map(&std::collections::BTreeMap::new());
        assert_eq!(
            fallback.perspective,
            NarrationPerspective::SecondPersonLimited
        );
    }

    /// F17: người chơi đi khỏi chỗ xuất phát rồi nạp lại save — cảnh mở đầu phải vẫn
    /// kể chỗ **đã thức dậy**, không phải chỗ đang đứng.
    #[test]
    fn anchored_facts_keep_the_waking_place_when_the_player_has_moved() {
        let start = facts();
        let mut moved = facts();
        moved.location_name = "Mê Vụ Lâm".to_string();
        moved.location_description = "Rừng sương mù.".to_string();
        moved.danger_level = 3;
        moved.companions = vec!["Yêu Thú".to_string()];
        moved.player_name = "Lâm Phong".to_string();
        moved.realm_label = "Luyện Khí tầng 4".to_string();

        let anchored = moved.anchored_at(&start);
        assert_eq!(
            anchored.location_name, "Thanh Phong Trấn",
            "địa điểm phải neo vào chỗ thức dậy"
        );
        assert_eq!(anchored.danger_level, 2);
        assert_eq!(anchored.companions, vec!["Lão Trần".to_string()]);
        assert_eq!(
            anchored.player_name, "Lâm Phong",
            "danh tính vẫn lấy bản hiện tại"
        );
        assert_eq!(anchored.realm_label, "Luyện Khí tầng 4");

        let scene = build_opening_scene(&anchored, &ctx(NarrationPerspective::SecondPersonLimited));
        let all = concat(&scene);
        assert!(all.contains("Thanh Phong Trấn"));
        assert!(
            !all.contains("Mê Vụ Lâm"),
            "không được nói sai nơi xuất phát"
        );
    }
}
