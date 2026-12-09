#[cfg(feature = "embed-default-font")]
use std::sync::Arc;

#[cfg(not(feature = "embed-default-font"))]
use egui::FontDefinitions;
use egui::FontFamily;
#[cfg(feature = "embed-default-font")]
use egui::{FontData, FontDefinitions};

pub const EMBEDDED_DEFAULT_FONT_NAME: &str = "SVN-Avenir Next";
pub const EMBEDDED_REGULAR_FONT_ID: &str = "svn_avenir_next_regular";
pub const EMBEDDED_BOLD_FONT_ID: &str = "svn_avenir_next_bold";
pub const EMBEDDED_ITALIC_FONT_ID: &str = "svn_avenir_next_italic";
pub const EMBEDDED_BOLD_ITALIC_FONT_ID: &str = "svn_avenir_next_bold_italic";
pub const EMBEDDED_FONT_COUNT: usize = 16;

#[derive(Debug, Clone, Copy)]
pub struct EmbeddedFontAsset {
    pub id: &'static str,
    pub family_display_name: &'static str,
    pub filename: &'static str,
    pub bytes: &'static [u8],
}

#[cfg(feature = "embed-default-font")]
static EMBEDDED_SVN_AVENIR_NEXT_ASSETS: &[EmbeddedFontAsset] = &[
    EmbeddedFontAsset {
        id: EMBEDDED_REGULAR_FONT_ID,
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next Regular.ttf",
        bytes: include_bytes!("../../assets/fonts/svn_avenir_next/SVN-Avenir Next Regular.ttf"),
    },
    EmbeddedFontAsset {
        id: EMBEDDED_ITALIC_FONT_ID,
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next Italic.ttf",
        bytes: include_bytes!("../../assets/fonts/svn_avenir_next/SVN-Avenir Next Italic.ttf"),
    },
    EmbeddedFontAsset {
        id: EMBEDDED_BOLD_FONT_ID,
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next Bold.ttf",
        bytes: include_bytes!("../../assets/fonts/svn_avenir_next/SVN-Avenir Next Bold.ttf"),
    },
    EmbeddedFontAsset {
        id: EMBEDDED_BOLD_ITALIC_FONT_ID,
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next Bold Italic.ttf",
        bytes: include_bytes!("../../assets/fonts/svn_avenir_next/SVN-Avenir Next Bold Italic.ttf"),
    },
    EmbeddedFontAsset {
        id: "svn_avenir_next_thin",
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next Thin.ttf",
        bytes: include_bytes!("../../assets/fonts/svn_avenir_next/SVN-Avenir Next Thin.ttf"),
    },
    EmbeddedFontAsset {
        id: "svn_avenir_next_thin_italic",
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next Thin Italic.ttf",
        bytes: include_bytes!("../../assets/fonts/svn_avenir_next/SVN-Avenir Next Thin Italic.ttf"),
    },
    EmbeddedFontAsset {
        id: "svn_avenir_next_xlight",
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next XLight.ttf",
        bytes: include_bytes!("../../assets/fonts/svn_avenir_next/SVN-Avenir Next XLight.ttf"),
    },
    EmbeddedFontAsset {
        id: "svn_avenir_next_xlight_italic",
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next XLight Italic.ttf",
        bytes: include_bytes!(
            "../../assets/fonts/svn_avenir_next/SVN-Avenir Next XLight Italic.ttf"
        ),
    },
    EmbeddedFontAsset {
        id: "svn_avenir_next_light",
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next Light.ttf",
        bytes: include_bytes!("../../assets/fonts/svn_avenir_next/SVN-Avenir Next Light.ttf"),
    },
    EmbeddedFontAsset {
        id: "svn_avenir_next_light_italic",
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next Light Italic.ttf",
        bytes: include_bytes!(
            "../../assets/fonts/svn_avenir_next/SVN-Avenir Next Light Italic.ttf"
        ),
    },
    EmbeddedFontAsset {
        id: "svn_avenir_next_medium",
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next Medium.ttf",
        bytes: include_bytes!("../../assets/fonts/svn_avenir_next/SVN-Avenir Next Medium.ttf"),
    },
    EmbeddedFontAsset {
        id: "svn_avenir_next_medium_italic",
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next Medium Italic.ttf",
        bytes: include_bytes!(
            "../../assets/fonts/svn_avenir_next/SVN-Avenir Next Medium Italic.ttf"
        ),
    },
    EmbeddedFontAsset {
        id: "svn_avenir_next_demibold",
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next DemiBold.ttf",
        bytes: include_bytes!("../../assets/fonts/svn_avenir_next/SVN-Avenir Next DemiBold.ttf"),
    },
    EmbeddedFontAsset {
        id: "svn_avenir_next_demibold_italic",
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next DemiBold Italic.ttf",
        bytes: include_bytes!(
            "../../assets/fonts/svn_avenir_next/SVN-Avenir Next DemiBold Italic.ttf"
        ),
    },
    EmbeddedFontAsset {
        id: "svn_avenir_next_heavy",
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next Heavy.ttf",
        bytes: include_bytes!("../../assets/fonts/svn_avenir_next/SVN-Avenir Next Heavy.ttf"),
    },
    EmbeddedFontAsset {
        id: "svn_avenir_next_heavy_italic",
        family_display_name: EMBEDDED_DEFAULT_FONT_NAME,
        filename: "SVN-Avenir Next Heavy Italic.ttf",
        bytes: include_bytes!(
            "../../assets/fonts/svn_avenir_next/SVN-Avenir Next Heavy Italic.ttf"
        ),
    },
];

pub const fn is_embedded_font_enabled() -> bool {
    cfg!(feature = "embed-default-font")
}

pub fn embedded_font_assets() -> &'static [EmbeddedFontAsset] {
    #[cfg(feature = "embed-default-font")]
    {
        EMBEDDED_SVN_AVENIR_NEXT_ASSETS
    }
    #[cfg(not(feature = "embed-default-font"))]
    {
        &[]
    }
}

fn prepend_unique(list: &mut Vec<String>, font_id: &str) {
    list.retain(|existing| existing != font_id);
    list.insert(0, font_id.to_string());
}

pub fn ensure_story_and_composer_families(fonts: &mut FontDefinitions) {
    let base_proportional = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();

    for name in [
        "story",
        "composer",
        "story_bold",
        "story_italic",
        "story_bold_italic",
    ] {
        fonts
            .families
            .entry(FontFamily::Name(name.into()))
            .or_insert_with(|| base_proportional.clone());
    }

    let base_monospace = fonts
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();
    fonts
        .families
        .entry(FontFamily::Name("log".into()))
        .or_insert(base_monospace);
}

pub fn load_embedded_svn_avenir_next(fonts: &mut FontDefinitions) -> usize {
    ensure_story_and_composer_families(fonts);

    #[cfg(feature = "embed-default-font")]
    {
        let assets = embedded_font_assets();
        for asset in assets {
            fonts.font_data.insert(
                asset.id.to_string(),
                Arc::new(FontData::from_static(asset.bytes)),
            );
        }

        if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
            prepend_unique(prop, EMBEDDED_REGULAR_FONT_ID);
        }
        if let Some(story) = fonts.families.get_mut(&FontFamily::Name("story".into())) {
            prepend_unique(story, EMBEDDED_REGULAR_FONT_ID);
        }
        if let Some(composer) = fonts.families.get_mut(&FontFamily::Name("composer".into())) {
            prepend_unique(composer, EMBEDDED_REGULAR_FONT_ID);
        }
        if let Some(story_bold) = fonts
            .families
            .get_mut(&FontFamily::Name("story_bold".into()))
        {
            prepend_unique(story_bold, EMBEDDED_BOLD_FONT_ID);
        }
        if let Some(story_italic) = fonts
            .families
            .get_mut(&FontFamily::Name("story_italic".into()))
        {
            prepend_unique(story_italic, EMBEDDED_ITALIC_FONT_ID);
        }
        if let Some(story_bi) = fonts
            .families
            .get_mut(&FontFamily::Name("story_bold_italic".into()))
        {
            prepend_unique(story_bi, EMBEDDED_BOLD_ITALIC_FONT_ID);
        }

        assets.len()
    }

    #[cfg(not(feature = "embed-default-font"))]
    {
        let _ = prepend_unique;
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_svn_avenir_next_loads_16_fonts_when_enabled() {
        let mut fonts = FontDefinitions::default();
        let loaded = load_embedded_svn_avenir_next(&mut fonts);

        if is_embedded_font_enabled() {
            assert_eq!(loaded, EMBEDDED_FONT_COUNT);
            assert_eq!(embedded_font_assets().len(), EMBEDDED_FONT_COUNT);
            for asset in embedded_font_assets() {
                assert!(!asset.bytes.is_empty(), "font {} empty", asset.filename);
                assert!(fonts.font_data.contains_key(asset.id));
            }
            assert_eq!(
                fonts
                    .families
                    .get(&FontFamily::Proportional)
                    .and_then(|v| v.first())
                    .map(String::as_str),
                Some(EMBEDDED_REGULAR_FONT_ID)
            );
            assert_eq!(
                fonts
                    .families
                    .get(&FontFamily::Name("story".into()))
                    .and_then(|v| v.first())
                    .map(String::as_str),
                Some(EMBEDDED_REGULAR_FONT_ID)
            );
            assert_eq!(
                fonts
                    .families
                    .get(&FontFamily::Name("composer".into()))
                    .and_then(|v| v.first())
                    .map(String::as_str),
                Some(EMBEDDED_REGULAR_FONT_ID)
            );
        } else {
            assert_eq!(loaded, 0);
            assert!(embedded_font_assets().is_empty());
        }

        let log_family = fonts
            .families
            .get(&FontFamily::Name("log".into()))
            .expect("log family must exist");
        assert!(
            !log_family.iter().any(|id| id == EMBEDDED_REGULAR_FONT_ID),
            "log family must stay monospace"
        );
    }
}
