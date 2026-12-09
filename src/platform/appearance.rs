use std::collections::BTreeMap;
use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily, ThemePreference};
use fontdb::{Database, Style, Weight};

use crate::platform::embedded_fonts::{
    ensure_story_and_composer_families, load_embedded_svn_avenir_next,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeChoice {
    System,
    Light,
    Dark,
}

impl From<ThemeChoice> for ThemePreference {
    fn from(value: ThemeChoice) -> Self {
        match value {
            ThemeChoice::System => Self::System,
            ThemeChoice::Light => Self::Light,
            ThemeChoice::Dark => Self::Dark,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FontSlotsConfig {
    pub story_font: Option<String>,
    pub composer_font: Option<String>,
    pub ui_font: Option<String>,
    pub log_font: Option<String>,
    pub story_size_pt: f32,
    pub ui_size_pt: f32,
    pub log_size_pt: f32,
    pub story_line_height_multiplier: f32,
}

impl Default for FontSlotsConfig {
    fn default() -> Self {
        Self {
            story_font: None,
            composer_font: None,
            ui_font: None,
            log_font: None,
            story_size_pt: 15.0,
            ui_size_pt: 13.5,
            log_size_pt: 12.5,
            story_line_height_multiplier: 1.45,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemFontFamilyInfo {
    pub family: String,
    pub is_monospace: bool,
}

pub struct AppearanceService {
    db: Database,
}

impl Default for AppearanceService {
    fn default() -> Self {
        Self::new()
    }
}

impl AppearanceService {
    pub fn new() -> Self {
        let mut db = Database::new();
        db.load_system_fonts();
        Self { db }
    }

    pub fn list_system_fonts(&self) -> Vec<SystemFontFamilyInfo> {
        let mut families: BTreeMap<String, bool> = BTreeMap::new();
        for face in self.db.faces() {
            if let Some((name, _)) = face.families.first() {
                let entry = families.entry(name.clone()).or_insert(face.monospaced);
                *entry = *entry || face.monospaced;
            }
        }
        families
            .into_iter()
            .map(|(family, is_monospace)| SystemFontFamilyInfo {
                family,
                is_monospace,
            })
            .collect()
    }

    fn load_system_family_bytes(&self, family_name: &str) -> Option<Arc<FontData>> {
        let query = fontdb::Query {
            families: &[fontdb::Family::Name(family_name)],
            weight: Weight::NORMAL,
            stretch: fontdb::Stretch::Normal,
            style: Style::Normal,
        };
        let face_id = self.db.query(&query)?;
        self.db.with_face_data(face_id, |bytes, index| {
            let mut data = FontData::from_owned(bytes.to_vec());
            data.index = index;
            Arc::new(data)
        })
    }

    fn apply_slot_override(
        &self,
        fonts: &mut FontDefinitions,
        slot_family: FontFamily,
        chosen_name: Option<&str>,
    ) {
        let Some(name) = chosen_name.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        let key = format!("sys_{name}");
        if !fonts.font_data.contains_key(&key) {
            let Some(data) = self.load_system_family_bytes(name) else {
                return;
            };
            fonts.font_data.insert(key.clone(), data);
        }
        let list = fonts.families.entry(slot_family).or_default();
        list.retain(|existing| existing != &key);
        list.insert(0, key);
    }

    pub fn build_font_definitions(&self, config: &FontSlotsConfig) -> FontDefinitions {
        let mut fonts = FontDefinitions::default();
        ensure_story_and_composer_families(&mut fonts);
        let _ = load_embedded_svn_avenir_next(&mut fonts);

        self.apply_slot_override(
            &mut fonts,
            FontFamily::Proportional,
            config.ui_font.as_deref(),
        );
        self.apply_slot_override(
            &mut fonts,
            FontFamily::Name("story".into()),
            config.story_font.as_deref(),
        );
        self.apply_slot_override(
            &mut fonts,
            FontFamily::Name("composer".into()),
            config.composer_font.as_deref(),
        );
        self.apply_slot_override(
            &mut fonts,
            FontFamily::Name("log".into()),
            config.log_font.as_deref(),
        );

        fonts
    }

    pub fn apply_to_egui(&self, ctx: &egui::Context, theme: ThemeChoice, config: &FontSlotsConfig) {
        ctx.set_fonts(self.build_font_definitions(config));
        ctx.set_theme(ThemePreference::from(theme));
        // Bảng màu riêng thay mặc định eframe: nền tối trung tính, chữ và viền có độ
        // tương phản đủ đọc (người thử báo bản sáng "màu hơi kỳ, khó nhìn"; xem RULE).
        ctx.style_mut_of(egui::Theme::Dark, |style| {
            style.visuals = build_visuals(egui::Theme::Dark);
        });
        ctx.style_mut_of(egui::Theme::Light, |style| {
            style.visuals = build_visuals(egui::Theme::Light);
        });
    }
}

/// Bảng màu cho **cả** chế độ sáng và tối. Nền, chữ và viền đều nghiêng xám xanh nhẹ,
/// màu nhấn là hổ phách (đèn dầu tu tiên) — cùng một bộ trên hai nền để người chơi
/// đổi sáng/tối không thấy lệch tông.
pub fn build_visuals(theme: egui::Theme) -> egui::Visuals {
    use egui::Color32;
    let dark = theme == egui::Theme::Dark;
    let (bg, panel, extreme, text, weak) = if dark {
        (
            Color32::from_rgb(0x1c, 0x1f, 0x22),
            Color32::from_rgb(0x23, 0x27, 0x2b),
            Color32::from_rgb(0x12, 0x14, 0x16),
            Color32::from_rgb(0xe6, 0xe9, 0xec),
            Color32::from_rgb(0x9a, 0xa4, 0xae),
        )
    } else {
        (
            Color32::from_rgb(0xf7, 0xf6, 0xf2),
            Color32::from_rgb(0xff, 0xff, 0xff),
            Color32::from_rgb(0xea, 0xe7, 0xdf),
            Color32::from_rgb(0x26, 0x2a, 0x2e),
            Color32::from_rgb(0x5b, 0x63, 0x6b),
        )
    };
    let accent = if dark {
        Color32::from_rgb(0xd9, 0xa4, 0x4e)
    } else {
        Color32::from_rgb(0x9a, 0x62, 0x0f)
    };
    // Màu cảnh báo/lỗi lấy từ bảng ngữ nghĩa dùng chung để không lệch với `src/ui/`
    // (NHAT-KY 134: `warn_fg_color` trước đây chỉ một giá trị, đạt 2.67:1 trên nền trắng).
    let palette = if dark {
        crate::platform::theme_palette::ThemePalette::dark()
    } else {
        crate::platform::theme_palette::ThemePalette::light()
    };
    let border = if dark {
        Color32::from_rgb(0x3a, 0x3f, 0x45)
    } else {
        Color32::from_rgb(0xcf, 0xca, 0xbf)
    };
    let shine = |a: u8| {
        if dark {
            Color32::from_white_alpha(a)
        } else {
            Color32::from_black_alpha(a)
        }
    };
    // Màu nhấn pha loãng vào nền panel: đủ thấy là "đang chọn" nhưng vẫn giữ chữ đọc được.
    let tint = |alpha: f32| panel.lerp_to_gamma(accent, alpha);
    // Nền của nút đang nhấn/đang bật: accent làm dịu về phía panel (giữ một phần accent)
    // để chữ `text` đè lên vẫn ≥ 4.5:1 — trước đây là accent nguyên bản + chữ đen/trắng
    // nên `.strong()` bị ép thành đen (bug 1/5/6).
    let accent_muted = |toward_accent: f32| panel.lerp_to_gamma(accent, toward_accent);

    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.override_text_color = Some(text);
    v.panel_fill = panel;
    v.window_fill = panel;
    v.extreme_bg_color = extreme;
    v.faint_bg_color = panel.gamma_multiply(if dark { 1.12 } else { 0.97 });
    v.window_stroke = egui::Stroke::new(1.0, border);
    v.window_shadow = egui::epaint::Shadow {
        offset: [0, 3],
        blur: 10,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 110 } else { 40 }),
    };
    v.popup_shadow = v.window_shadow;
    // `selection.bg_fill` / `selection.stroke` bị egui dùng cho **ba** việc khác nhau:
    // nền vùng bôi đen chữ, màu chữ của vùng bôi đen + chữ của nút `selected`, và viền
    // ô nhập đang focus. Trước đây để `accent.gamma_multiply(0.45)` + `accent` nên chữ
    // bôi đen và nhãn nút đang chọn chỉ đạt ~2.2:1 (bug 5/6, NHAT-KY 138). Nay: nền là
    // accent pha loãng vào panel, chữ/viền là vai trò `highlight` — cả hai đều ≥ 4.5:1.
    v.selection.bg_fill = tint(if dark { 0.20 } else { 0.16 });
    v.selection.stroke = egui::Stroke::new(1.0, palette.highlight);
    v.hyperlink_color = accent;
    v.warn_fg_color = palette.warning;
    v.error_fg_color = palette.danger;

    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.fg_stroke.color = text;
        w.bg_stroke = egui::Stroke::new(1.0, border);
        w.corner_radius = egui::CornerRadius::same(6);
    }
    v.widgets.noninteractive.bg_fill = bg;
    v.widgets.noninteractive.weak_bg_fill = bg;
    v.widgets.noninteractive.fg_stroke.color = weak;
    v.widgets.inactive.bg_fill = bg;
    v.widgets.inactive.weak_bg_fill = bg;
    v.widgets.inactive.fg_stroke.color = text;
    v.widgets.hovered.bg_fill = bg
        .gamma_multiply(if dark { 1.35 } else { 1.0 })
        .linear_multiply(1.0)
        .blend(shine(18));
    v.widgets.hovered.weak_bg_fill = v.widgets.hovered.bg_fill;
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, accent.gamma_multiply(0.8));
    v.widgets.active.bg_fill = accent_muted(if dark { 0.40 } else { 0.35 });
    v.widgets.active.weak_bg_fill = v.widgets.active.bg_fill;
    v.widgets.active.fg_stroke.color = text;
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0, accent);
    v.widgets.open.bg_fill = bg;
    v.widgets.open.weak_bg_fill = bg;
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Color32;

    /// Lỗi B của test 2: `warn_fg_color` chỉ có một giá trị nên đạt 2.67:1 trên nền trắng.
    #[test]
    fn warn_and_error_colours_branch_by_theme() {
        let dark = build_visuals(egui::Theme::Dark);
        let light = build_visuals(egui::Theme::Light);
        assert_ne!(
            dark.warn_fg_color, light.warn_fg_color,
            "màu cảnh báo phải khác nhau giữa hai theme"
        );
        assert_ne!(
            dark.error_fg_color, light.error_fg_color,
            "màu lỗi phải khác nhau giữa hai theme"
        );
    }

    #[test]
    fn visuals_colours_match_the_shared_palette() {
        let dark = build_visuals(egui::Theme::Dark);
        let light = build_visuals(egui::Theme::Light);
        let dark_palette = crate::platform::theme_palette::ThemePalette::dark();
        let light_palette = crate::platform::theme_palette::ThemePalette::light();
        assert_eq!(dark.warn_fg_color, dark_palette.warning);
        assert_eq!(light.warn_fg_color, light_palette.warning);
        assert_eq!(dark.error_fg_color, dark_palette.danger);
        assert_eq!(light.error_fg_color, light_palette.danger);
    }

    #[test]
    fn build_font_definitions_always_populates_four_slots_even_when_override_missing() {
        let service = AppearanceService {
            db: Database::new(),
        };
        let config = FontSlotsConfig {
            story_font: Some("NonExistentFont_12345".to_string()),
            ..Default::default()
        };
        let defs = service.build_font_definitions(&config);
        assert!(defs.families.contains_key(&FontFamily::Proportional));
        assert!(
            defs.families
                .contains_key(&FontFamily::Name("story".into()))
        );
        assert!(
            defs.families
                .contains_key(&FontFamily::Name("composer".into()))
        );
        assert!(defs.families.contains_key(&FontFamily::Name("log".into())));
    }

    fn relative_luminance(color: Color32) -> f32 {
        let channel = |v: u8| {
            let c = f32::from(v) / 255.0;
            if c <= 0.039_28 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
    }

    fn contrast(fg: Color32, bg: Color32) -> f32 {
        let (a, b) = (relative_luminance(fg), relative_luminance(bg));
        let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// Bug 1/5/6: `RichText::strong()` lấy màu từ `widgets.active.text_color()` (egui
    /// `style.rs:1257`), nên khi `widgets.active.fg_stroke.color` bị đặt thành đen thì
    /// **mọi** nhãn `.strong()` (tên nhân vật, "Tiến trình", `npc_1:`) đều đen trên nền tối.
    #[test]
    fn strong_text_stays_readable_on_every_background() {
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            let visuals = build_visuals(theme);
            let strong = visuals.strong_text_color();
            let normal = visuals.text_color();
            for (name, bg) in [
                ("panel_fill", visuals.panel_fill),
                ("window_fill", visuals.window_fill),
                (
                    "noninteractive.bg_fill",
                    visuals.widgets.noninteractive.bg_fill,
                ),
                ("faint_bg_color", visuals.faint_bg_color),
            ] {
                assert!(
                    contrast(strong, bg) >= 4.5,
                    "{theme:?}: chữ .strong() trên {name} chỉ đạt {:.2}:1",
                    contrast(strong, bg)
                );
                assert!(
                    contrast(normal, bg) >= 4.5,
                    "{theme:?}: chữ thường trên {name} chỉ đạt {:.2}:1",
                    contrast(normal, bg)
                );
            }
        }
    }

    /// egui vẽ chữ của nút `selected`/`selectable_label` bằng `selection.stroke.color`
    /// trên nền `selection.bg_fill` (`style.rs:360`, `theme/default_style.rs:49`).
    #[test]
    fn selection_colours_keep_selected_labels_readable() {
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            let visuals = build_visuals(theme);
            let fill = visuals.selection.bg_fill;
            let fg = visuals.selection.stroke.color;
            assert!(
                contrast(fg, fill) >= 4.5,
                "{theme:?}: chữ vùng chọn chỉ đạt {:.2}:1",
                contrast(fg, fill)
            );
            assert!(
                contrast(visuals.text_color(), fill) >= 4.5,
                "{theme:?}: chữ thường trên nền vùng chọn chỉ đạt {:.2}:1",
                contrast(visuals.text_color(), fill)
            );
            // Nền vùng chọn phải khác nền panel để người chơi thấy được là "đang chọn".
            assert_ne!(fill, visuals.panel_fill);
        }
    }

    /// Nút đang nhấn / đang bật dùng `widgets.active.bg_fill` làm nền và
    /// `widgets.active.fg_stroke.color` làm màu chữ.
    #[test]
    fn active_button_colours_are_readable() {
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            let visuals = build_visuals(theme);
            let w = &visuals.widgets.active;
            assert!(
                contrast(w.fg_stroke.color, w.bg_fill) >= 4.5,
                "{theme:?}: chữ nút đang nhấn chỉ đạt {:.2}:1",
                contrast(w.fg_stroke.color, w.bg_fill)
            );
            assert!(
                contrast(w.fg_stroke.color, visuals.panel_fill) >= 4.5,
                "{theme:?}: chữ nút đang nhấn trên panel chỉ đạt {:.2}:1",
                contrast(w.fg_stroke.color, visuals.panel_fill)
            );
        }
    }
}
