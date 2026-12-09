//! Nghiệm thu T51 — tuỳ chọn cục bộ có mô hình xem trước Apply/Cancel.
//!
//! Ba phạm vi được kiểm tách biệt tuyệt đối:
//! 1. **máy** — [`LocalPreferences`] chỉ nằm ở `config/preferences.toml`;
//! 2. **save** — [`SaveScopedPreferences`] đi cùng một save, không bao giờ vào tệp tuỳ chọn;
//! 3. **bí mật** — khoá API chỉ ở OS keyring, không bao giờ xuất hiện trong TOML.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use egui::{Context, FontFamily, FontId, Pos2, RawInput, Rect, ThemePreference, Vec2};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use your_truyen::ai::streaming::StreamMode;
use your_truyen::domain::difficulty::DifficultyPreset;
use your_truyen::domain::ids::SaveId;
use your_truyen::domain::world::NarrationPerspective;
use your_truyen::platform::appearance::{AppearanceService, FontSlotsConfig, ThemeChoice};
use your_truyen::platform::embedded_fonts::{
    EMBEDDED_DEFAULT_FONT_NAME, EMBEDDED_FONT_COUNT, EMBEDDED_REGULAR_FONT_ID,
    embedded_font_assets, is_embedded_font_enabled,
};
use your_truyen::platform::paths::AppPaths;
use your_truyen::platform::preferences::{
    CredentialScope, InputPreferences, LayoutPresetChoice, LocalPreferences, PREFERENCES_FILE_NAME,
    PREFERENCES_POLICY_VERSION, PreferenceGroup, Preferences, PreferencesEditor, PreferencesError,
    SaveScopedPreferences, SplitterPreferences, UiPreferences, load_local_preferences,
    load_preferences, preferences_path, preferences_path_for_paths, save_local_preferences,
    save_preferences, to_toml_string, validate_preferences,
};
use your_truyen::platform::preferences::{PreferenceDiff, ThemeMode};
use your_truyen::storage::archive::{ArchiveError, verify_archive};
use your_truyen::ui::editor_history::{ComposerSnapshot, ComposerUndoStack};
use your_truyen::ui::layout::{LayoutState, NarrowPanelTab};
use your_truyen::ui::presets::{LayoutPresetId, SplitterRatios};

fn scratch_dir() -> tempfile::TempDir {
    tempfile::tempdir().expect("không tạo được thư mục tạm")
}

/// Một bộ tuỳ chọn mà **mọi** trường đều khác mặc định, để vòng lưu/đọc chứng minh
/// không trường nào bị rơi.
fn fully_populated_local() -> LocalPreferences {
    LocalPreferences {
        theme: ThemeChoice::Dark,
        layout_preset: LayoutPresetChoice::WideSidebars,
        stream_mode: StreamMode::Off,
        applied_stream_mode: StreamMode::On,
        selected_model: Some("claude-sonnet-4".to_string()),
        check_updates_on_startup: false,
        skipped_update_version: Some("0.3.1".to_string()),
        show_advanced_logs: true,
        splitter: SplitterPreferences {
            left: 0.30,
            right: 0.28,
            left_status: 0.40,
        },
        fonts: FontSlotsConfig {
            story_font: Some("SVN-Avenir Next".to_string()),
            composer_font: Some("SVN-Avenir Next".to_string()),
            ui_font: Some("SVN-Avenir Next".to_string()),
            log_font: Some("SVN-Avenir Next".to_string()),
            story_size_pt: 17.5,
            ui_size_pt: 13.0,
            log_size_pt: 12.0,
            story_line_height_multiplier: 1.6,
        },
        input: InputPreferences {
            enter_sends: false,
            keep_draft_on_send: true,
            show_timestamps: false,
            autosave_draft: false,
        },
    }
}

fn no_save_db_touched(dir: &Path) -> bool {
    // T51: đọc/ghi tuỳ chọn cục bộ không được đụng tới bất kỳ tệp save nào.
    !dir.join("world.sqlite").exists() && !dir.join("save").exists()
}

// ---------------------------------------------------------------------------
// Khởi động lại vẫn giữ nguyên lựa chọn chính xác từng trường
// ---------------------------------------------------------------------------

#[test]
fn preferences_t51_restart_preserves_every_field() {
    let dir = scratch_dir();
    let path = preferences_path(dir.path());
    let original = fully_populated_local();

    save_local_preferences(&path, &original).expect("không lưu được tuỳ chọn");
    let loaded = load_local_preferences(&path);

    assert_eq!(loaded, original, "mọi trường phải sống sót vòng lưu/đọc");
    assert_eq!(loaded.theme, original.theme);
    assert_eq!(loaded.layout_preset, original.layout_preset);
    assert_eq!(loaded.stream_mode, original.stream_mode);
    assert_eq!(loaded.applied_stream_mode, original.applied_stream_mode);
    assert_eq!(loaded.selected_model, original.selected_model);
    assert_eq!(
        loaded.check_updates_on_startup,
        original.check_updates_on_startup
    );
    assert_eq!(
        loaded.skipped_update_version,
        original.skipped_update_version
    );
    assert_eq!(loaded.show_advanced_logs, original.show_advanced_logs);
    assert_eq!(loaded.splitter, original.splitter);
    assert_eq!(loaded.fonts, original.fonts);
    assert_eq!(loaded.input, original.input);
    assert_eq!(path.file_name().unwrap(), PREFERENCES_FILE_NAME);
    assert!(no_save_db_touched(dir.path()));
}

#[test]
fn preferences_t51_flat_model_round_trip() {
    let dir = scratch_dir();
    let path = preferences_path(dir.path());
    let original = Preferences {
        ui: UiPreferences {
            theme: ThemeMode::Light,
            font_family: "SVN-Avenir Next".to_string(),
            font_scale_percent: 150,
            stream_mode: "off".to_string(),
            model_selector: "gpt-5".to_string(),
            show_advanced_logs: true,
        },
        policy_version: PREFERENCES_POLICY_VERSION.to_string(),
    };

    save_preferences(&path, &original).expect("không lưu được tuỳ chọn");
    let loaded = load_preferences(&path).expect("không đọc được tuỳ chọn");

    assert_eq!(loaded, original);
    assert!(loaded.is_current_policy());
}

// ---------------------------------------------------------------------------
// Cấu hình hỏng → mặc định, không lỗi, không đụng save
// ---------------------------------------------------------------------------

#[test]
fn preferences_t51_corrupt_config_falls_back_without_error() {
    let dir = scratch_dir();
    let path = preferences_path(dir.path());
    std::fs::write(&path, "ui = { font_scale_percent = ][ hỏng hoàn toàn").expect("không ghi được");

    let local = load_local_preferences(&path);
    assert_eq!(
        local,
        LocalPreferences::default(),
        "TOML hỏng phải trả mặc định"
    );

    let flat = load_preferences(&path).expect("hỏng cũng không được nổi lỗi");
    assert_eq!(flat, Preferences::default());
    assert!(no_save_db_touched(dir.path()), "không được chạm vào save");
}

#[test]
fn preferences_t51_missing_and_unreadable_config_use_defaults() {
    let dir = scratch_dir();
    let missing = preferences_path(dir.path());

    assert_eq!(
        load_local_preferences(&missing),
        LocalPreferences::default()
    );
    assert_eq!(
        load_preferences(&missing).expect("thiếu tệp không được lỗi"),
        Preferences::default()
    );

    // Tệp rỗng và tệp chỉ có khoảng trắng cũng phải rơi về mặc định.
    std::fs::write(&missing, "   \n\t\n").expect("không ghi được");
    assert_eq!(
        load_local_preferences(&missing),
        LocalPreferences::default()
    );
    assert_eq!(
        load_preferences(&missing).expect("tệp rỗng không được lỗi"),
        Preferences::default()
    );
}

#[test]
fn preferences_t51_unknown_keys_are_tolerated() {
    let dir = scratch_dir();
    let path = preferences_path(dir.path());
    std::fs::write(
        &path,
        concat!(
            "policy_version = \"preferences_v1\"\n",
            "theme = \"dark\"\n",
            "khoa_tuong_lai = 7\n",
            "[fonts]\n",
            "story_size_pt = 16.0\n",
            "[bang_la]\n",
            "x = [1, 2, 3]\n",
        ),
    )
    .expect("không ghi được tệp");

    let loaded = load_local_preferences(&path);
    assert_eq!(
        loaded.theme,
        ThemeChoice::Dark,
        "khoá lạ không được làm hỏng phần hợp lệ"
    );
    assert_eq!(loaded.fonts.story_size_pt, 16.0);

    std::fs::write(
        &path,
        concat!(
            "policy_version = \"preferences_v1\"\n",
            "bang_la = 1\n",
            "[ui]\n",
            "theme = \"dark\"\n",
            "font_scale_percent = 130\n",
        ),
    )
    .expect("không ghi được tệp");
    let flat = load_preferences(&path).expect("khoá lạ phải được bỏ qua");
    assert_eq!(flat.ui.font_scale_percent, 130);
    assert_eq!(flat.ui.theme, ThemeMode::Dark);
}

// ---------------------------------------------------------------------------
// Đổi stream chỉ áp cho lượt kế tiếp
// ---------------------------------------------------------------------------

#[test]
fn preferences_t51_stream_change_applies_next_turn_only() {
    let mut prefs = LocalPreferences::default();
    assert_eq!(prefs.stream_mode_in_flight(), StreamMode::Auto);

    // Người chơi đổi giữa lượt: lượt đang chạy vẫn giữ giá trị cũ.
    prefs.stream_mode = StreamMode::Off;
    assert_eq!(
        prefs.stream_mode_in_flight(),
        StreamMode::Auto,
        "đổi giữa lượt không được ảnh hưởng lượt đang chạy"
    );
    assert_eq!(prefs.stream_mode_for_next_turn(), StreamMode::Off);

    // Ranh giới lượt: nâng lên rồi mới quan sát được.
    assert_eq!(prefs.promote_stream_mode(), StreamMode::Off);
    assert_eq!(prefs.stream_mode_in_flight(), StreamMode::Off);
}

#[test]
fn preferences_t51_stream_change_survives_restart_as_next_turn_value() {
    let dir = scratch_dir();
    let path = preferences_path(dir.path());
    let prefs = LocalPreferences {
        stream_mode: StreamMode::On,
        applied_stream_mode: StreamMode::Auto,
        ..LocalPreferences::default()
    };

    save_local_preferences(&path, &prefs).expect("không lưu được tuỳ chọn");
    let loaded = load_local_preferences(&path);

    assert_eq!(loaded.stream_mode_for_next_turn(), StreamMode::On);
    assert_eq!(
        loaded.stream_mode_in_flight(),
        StreamMode::Auto,
        "giá trị đang áp của lượt trước không được tự đổi khi khởi động lại"
    );
}

// ---------------------------------------------------------------------------
// Tách phạm vi: không bí mật, không trường thuộc save
// ---------------------------------------------------------------------------

#[test]
fn preferences_t51_toml_excludes_credentials_and_save_scoped_fields() {
    let body = to_toml_string(&fully_populated_local()).expect("không sinh được TOML");
    let lowered = body.to_ascii_lowercase();

    for forbidden in ["api_key", "apikey", "token", "secret", "password", "bearer"] {
        assert!(
            !lowered.contains(forbidden),
            "TOML tuỳ chọn không được chứa `{forbidden}`:\n{body}"
        );
    }
    for save_scoped in ["difficulty_preset", "perspective", "narration"] {
        assert!(
            !lowered.contains(save_scoped),
            "trường thuộc phạm vi save `{save_scoped}` không được rò vào tệp tuỳ chọn:\n{body}"
        );
    }
    CredentialScope::assert_no_credentials_in(&fully_populated_local())
        .expect("không có khoá bí mật nào trong tuỳ chọn máy");
}

#[test]
fn preferences_t51_save_scoped_preferences_are_serialisable_but_separate() {
    let scoped = SaveScopedPreferences::new(
        DifficultyPreset::Hard,
        NarrationPerspective::ThirdPersonLimited,
    );
    let json = scoped.to_json().expect("không chuyển được sang JSON");
    let restored = SaveScopedPreferences::from_json(&json).expect("không đọc lại được JSON");

    assert_eq!(restored, scoped);
    assert!(json.contains("hard"));
    CredentialScope::assert_no_credentials_in(&LocalPreferences::default())
        .expect("mặc định không có bí mật");
}

// ---------------------------------------------------------------------------
// Mô hình xem trước Apply/Cancel
// ---------------------------------------------------------------------------

#[test]
fn preferences_t51_cancel_restores_last_applied_values() {
    let saved = fully_populated_local();
    let mut editor = PreferencesEditor::new(saved.clone());
    assert!(!editor.is_dirty());

    editor.draft_mut().theme = ThemeChoice::Light;
    editor.draft_mut().fonts.story_size_pt = 22.0;
    editor.draft_mut().input.enter_sends = true;
    assert!(editor.is_dirty(), "bản nháp khác bản đã áp phải là dirty");

    let restored = editor.cancel();
    assert_eq!(restored, saved);
    assert_eq!(editor.draft(), &saved);
    assert!(!editor.is_dirty(), "huỷ xong phải sạch");
}

#[test]
fn preferences_t51_apply_returns_value_to_persist() {
    let dir = scratch_dir();
    let path = preferences_path(dir.path());
    let mut editor = PreferencesEditor::new(LocalPreferences::default());
    editor.draft_mut().theme = ThemeChoice::Dark;
    editor.draft_mut().layout_preset = LayoutPresetChoice::ReadingFocus;

    let applied = editor.apply();
    assert!(!editor.is_dirty());
    assert_eq!(editor.saved(), &applied);

    save_local_preferences(&path, &applied).expect("không lưu được tuỳ chọn đã áp");
    let reloaded = load_local_preferences(&path);
    assert_eq!(reloaded.theme, ThemeChoice::Dark);
    assert_eq!(reloaded.layout_preset, LayoutPresetChoice::ReadingFocus);
}

#[test]
fn preferences_t51_diff_reports_only_changed_fields() {
    let mut editor = PreferencesEditor::new(LocalPreferences::default());
    assert!(editor.diff().is_empty(), "chưa sửa gì thì không có diff");

    editor.draft_mut().theme = ThemeChoice::Dark;
    editor.draft_mut().fonts.log_size_pt = 16.0;

    let diff: Vec<PreferenceDiff> = editor.diff();
    let fields: Vec<&str> = diff.iter().map(|entry| entry.field).collect();
    assert_eq!(fields, vec!["theme", "fonts.log_size_pt"]);
    assert_eq!(diff[0].after, "Tối");
    assert_eq!(diff[1].after, "16.000");

    // Sửa tiếp một trường rồi trả về giá trị cũ ⇒ trường đó biến khỏi diff.
    editor.draft_mut().fonts.log_size_pt = LocalPreferences::default().fonts.log_size_pt;
    let fields: Vec<&str> = editor.diff().iter().map(|entry| entry.field).collect();
    assert_eq!(fields, vec!["theme"]);
}

#[test]
fn preferences_t51_group_reset_only_touches_that_group() {
    let mut editor = PreferencesEditor::new(fully_populated_local());

    editor.reset_group(PreferenceGroup::Theme);
    assert_eq!(editor.draft().theme, LocalPreferences::default().theme);
    assert_eq!(
        editor.draft().fonts,
        fully_populated_local().fonts,
        "reset nhóm Giao diện màu không được đụng tới phông chữ"
    );

    editor.reset_group(PreferenceGroup::Layout);
    assert_eq!(
        editor.draft().layout_preset,
        LocalPreferences::default().layout_preset
    );
    assert_eq!(
        editor.draft().splitter,
        LocalPreferences::default().splitter
    );
    assert_eq!(editor.draft().input, fully_populated_local().input);

    editor.reset_group(PreferenceGroup::Fonts);
    assert_eq!(editor.draft().fonts, FontSlotsConfig::default());

    editor.reset_group(PreferenceGroup::Ai);
    assert_eq!(editor.draft().stream_mode, StreamMode::default());
    assert_eq!(editor.draft().selected_model, None);

    editor.reset_group(PreferenceGroup::Input);
    assert_eq!(editor.draft().input, InputPreferences::default());

    editor.reset_group(PreferenceGroup::Updates);
    assert_eq!(
        editor.draft().check_updates_on_startup,
        LocalPreferences::default().check_updates_on_startup
    );
    assert_eq!(editor.draft().skipped_update_version, None);
}

#[test]
fn preferences_t51_reset_to_defaults_matches_struct_default_only_after_apply() {
    let mut editor = PreferencesEditor::new(fully_populated_local());
    let before = editor.saved().clone();

    editor.reset_to_defaults();
    assert_eq!(editor.draft(), &LocalPreferences::default());
    assert_eq!(
        editor.saved(),
        &before,
        "reset chỉ đổi bản nháp, chưa áp thì giá trị đã lưu phải nguyên vẹn"
    );

    let applied = editor.apply();
    assert_eq!(
        LocalPreferences {
            applied_stream_mode: StreamMode::default(),
            ..applied.clone()
        },
        LocalPreferences::default(),
        "áp bản nháp mặc định phải cho ra mặc định, trừ chế độ stream đang chạy"
    );
    assert_eq!(
        applied.applied_stream_mode, before.applied_stream_mode,
        "áp bản nháp không được đổi chế độ stream của lượt đang chạy"
    );
}

#[test]
fn preferences_t51_editor_stream_mode_is_next_turn_only() {
    let mut editor = PreferencesEditor::new(LocalPreferences::default());
    editor.draft_mut().stream_mode = StreamMode::Off;

    assert_eq!(
        editor.stream_mode_in_flight(),
        StreamMode::Auto,
        "bản nháp chưa áp không được đổi lượt đang chạy"
    );
    assert_eq!(editor.stream_mode_for_next_turn(), StreamMode::Off);

    let applied = editor.apply();
    assert_eq!(
        applied.applied_stream_mode,
        StreamMode::Auto,
        "áp xong vẫn giữ giá trị đang chạy của lượt hiện tại"
    );
    assert_eq!(applied.stream_mode_for_next_turn(), StreamMode::Off);
}

// ---------------------------------------------------------------------------
// Ghi nguyên tử + kiểm hợp lệ
// ---------------------------------------------------------------------------

#[test]
fn preferences_t51_atomic_write_leaves_no_temporary_file() {
    let dir = scratch_dir();
    let path = preferences_path(dir.path());
    save_local_preferences(&path, &fully_populated_local()).expect("không lưu được tuỳ chọn");
    save_local_preferences(&path, &LocalPreferences::default()).expect("không lưu được tuỳ chọn");

    let names: Vec<String> = std::fs::read_dir(dir.path())
        .expect("không đọc được thư mục")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec![PREFERENCES_FILE_NAME.to_string()],
        "còn rác: {names:?}"
    );
}

#[test]
fn preferences_t51_rejects_font_scale_outside_allowed_range() {
    let path: PathBuf = preferences_path(&std::env::temp_dir()).join("không-ghi.toml");

    for percent in [0_u16, 74, 201, 300, u16::MAX] {
        let prefs = Preferences {
            ui: UiPreferences {
                font_scale_percent: percent,
                ..UiPreferences::default()
            },
            ..Preferences::default()
        };
        assert!(
            validate_preferences(&prefs).is_err(),
            "{percent}% phải bị từ chối"
        );
        assert!(save_preferences(&path, &prefs).is_err());
        assert!(!path.exists(), "không được ghi tệp khi dữ liệu sai");
    }

    for percent in [75_u16, 100, 200] {
        let prefs = Preferences {
            ui: UiPreferences {
                font_scale_percent: percent,
                ..UiPreferences::default()
            },
            ..Preferences::default()
        };
        validate_preferences(&prefs).expect("biên 75..=200 phải hợp lệ");
    }
}

// ===========================================================================
// T50 — Font nhúng SVN-Avenir Next & giao diện (theme)
// ===========================================================================

fn fonts_asset_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("fonts")
        .join("svn_avenir_next")
}

fn family_list(fonts: &egui::FontDefinitions, family: &FontFamily) -> Vec<String> {
    fonts.families.get(family).cloned().unwrap_or_default()
}

fn story_family() -> FontFamily {
    FontFamily::Name("story".into())
}

fn composer_family() -> FontFamily {
    FontFamily::Name("composer".into())
}

fn log_family() -> FontFamily {
    FontFamily::Name("log".into())
}

#[test]
fn embedded_font_all_sixteen_ttf_are_present() {
    let dir = fonts_asset_dir();
    let mut names: Vec<String> = fs::read_dir(&dir)
        .expect("không đọc được thư mục font nhúng")
        .map(|entry| {
            entry
                .expect("mục thư mục font không đọc được")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();

    assert_eq!(
        names.len(),
        16,
        "T50 yêu cầu đúng 16 tệp .ttf, nhận được {names:?}"
    );
    for name in &names {
        assert!(
            name.ends_with(".ttf"),
            "tệp font nhúng phải là .ttf: {name}"
        );
    }

    assert!(
        is_embedded_font_enabled(),
        "T50 cần feature `embed-default-font` bật (mặc định của crate)"
    );
    let assets = embedded_font_assets();
    assert_eq!(assets.len(), EMBEDDED_FONT_COUNT);
    assert_eq!(EMBEDDED_FONT_COUNT, 16);
    for asset in assets {
        assert!(
            asset.filename.ends_with(".ttf"),
            "asset nhúng phải là .ttf: {}",
            asset.filename
        );
        assert!(!asset.bytes.is_empty(), "asset rỗng: {}", asset.filename);
        assert!(
            names.contains(&asset.filename.to_string()),
            "asset {} không có trên đĩa",
            asset.filename
        );
        assert_eq!(asset.family_display_name, EMBEDDED_DEFAULT_FONT_NAME);
    }
}

#[test]
fn embedded_font_is_default_when_no_system_font_is_chosen() {
    let service = AppearanceService::new();
    let fonts = service.build_font_definitions(&FontSlotsConfig::default());

    for family in [
        FontFamily::Proportional,
        story_family(),
        composer_family(),
        log_family(),
    ] {
        let list = family_list(&fonts, &family);
        assert!(
            !list.is_empty(),
            "T50: family {family:?} phải luôn có font dù chưa chọn font hệ thống"
        );
    }

    // Font nhúng đứng ĐẦU mỗi danh sách ⇒ tiếng Việt có dấu được ưu tiên tuyệt đối
    // trước mọi font hệ thống/fallback phía sau.
    assert_eq!(
        family_list(&fonts, &FontFamily::Proportional).first(),
        Some(&EMBEDDED_REGULAR_FONT_ID.to_string()),
        "font UI mặc định phải là SVN-Avenir Next nhúng"
    );
    assert_eq!(
        family_list(&fonts, &story_family()).first(),
        Some(&EMBEDDED_REGULAR_FONT_ID.to_string()),
        "font truyện mặc định phải là SVN-Avenir Next nhúng"
    );
    assert_eq!(
        family_list(&fonts, &composer_family()).first(),
        Some(&EMBEDDED_REGULAR_FONT_ID.to_string()),
        "font ô soạn mặc định phải là SVN-Avenir Next nhúng"
    );

    for asset in embedded_font_assets() {
        assert!(
            fonts.font_data.contains_key(asset.id),
            "thiếu font nhúng {} trong font_data",
            asset.id
        );
    }

    // Log giữ monospace: font nhúng không được chèn vào nhánh log.
    let log = family_list(&fonts, &log_family());
    for asset in embedded_font_assets() {
        assert!(
            !log.contains(&asset.id.to_string()),
            "log không được dùng font nhúng {}",
            asset.id
        );
    }
}

#[test]
fn embedded_font_missing_system_font_falls_back_to_embedded() {
    let service = AppearanceService::new();
    let baseline = service.build_font_definitions(&FontSlotsConfig::default());
    let bogus = FontSlotsConfig {
        story_font: Some("DefinitelyNotInstalled_98765".to_string()),
        ..FontSlotsConfig::default()
    };
    let with_bogus = service.build_font_definitions(&bogus);

    assert_eq!(
        family_list(&with_bogus, &story_family()),
        family_list(&baseline, &story_family()),
        "font hệ thống không tồn tại phải rơi về danh sách mặc định, không được rỗng"
    );
    assert!(
        !family_list(&with_bogus, &story_family()).is_empty(),
        "fallback không được trả danh sách rỗng"
    );
    assert_eq!(
        family_list(&with_bogus, &story_family()).first(),
        Some(&EMBEDDED_REGULAR_FONT_ID.to_string())
    );
    assert!(
        !with_bogus
            .font_data
            .contains_key("sys_DefinitelyNotInstalled_98765"),
        "không được ghi font_data cho family không tồn tại"
    );
    assert_eq!(with_bogus.font_data.len(), baseline.font_data.len());
}

#[test]
fn system_font_selection_is_not_the_default_fallback() {
    let service = AppearanceService::new();
    let families = service.list_system_fonts();
    if families.is_empty() {
        // Host headless/CI không có font hệ thống: không thể kiểm chọn font.
        return;
    }
    let chosen = families
        .iter()
        .find(|info| !info.is_monospace)
        .unwrap_or(&families[0]);

    let baseline = service.build_font_definitions(&FontSlotsConfig::default());
    let picked = FontSlotsConfig {
        story_font: Some(chosen.family.clone()),
        ..FontSlotsConfig::default()
    };
    let with_pick = service.build_font_definitions(&picked);

    let key = format!("sys_{}", chosen.family);
    assert_eq!(
        family_list(&with_pick, &story_family()).first(),
        Some(&key),
        "font hệ thống đã chọn phải đứng đầu danh sách family story"
    );
    assert_ne!(
        family_list(&with_pick, &story_family()).first(),
        family_list(&baseline, &story_family()).first(),
        "chọn font hệ thống phải khác mặc định nhúng"
    );
    assert!(
        with_pick.font_data.contains_key(&key),
        "bytes font hệ thống phải được nạp vào font_data"
    );
    assert_eq!(
        family_list(&with_pick, &story_family()).len(),
        family_list(&baseline, &story_family()).len() + 1,
        "chỉ thêm đúng một entry cho font hệ thống"
    );
}

#[test]
fn font_change_does_not_touch_editors() {
    let service = AppearanceService::new();
    let before = service.list_system_fonts();

    let mut stack = ComposerUndoStack::new(ComposerSnapshot::default(), 8);
    let typed = ComposerSnapshot {
        text: "Ta đi về phía bắc.".to_string(),
        ..ComposerSnapshot::default()
    };
    assert!(stack.record(typed.clone()));
    let current_before = stack.current().clone();

    let small = service.build_font_definitions(&FontSlotsConfig::default());
    let large = service.build_font_definitions(&FontSlotsConfig {
        ui_size_pt: 22.0,
        story_size_pt: 26.0,
        log_size_pt: 20.0,
        story_line_height_multiplier: 2.0,
        ..FontSlotsConfig::default()
    });

    // `build_font_definitions` là hàm đọc thuần: gọi hai lần với cấu hình khác nhau
    // không được thay đổi trạng thái service.
    assert_eq!(service.list_system_fonts(), before);
    // Ngăn xếp hoàn tác nằm ở `ui::editor_history`, không nằm trong API appearance,
    // nên đổi font không thể chạm tới nó.
    assert_eq!(stack.current(), &current_before);
    assert!(stack.can_undo());
    assert_eq!(stack.current().text, "Ta đi về phía bắc.");
    assert_eq!(
        small.families.keys().collect::<Vec<_>>(),
        large.families.keys().collect::<Vec<_>>(),
        "cỡ chữ không làm đổi tập family (cỡ do call-site UI áp, xem bug list)"
    );
}

// ===========================================================================
// T51 — Các tiêu chí nghiệm thu còn lại
// ===========================================================================

fn custom_paths(dir: &Path) -> AppPaths {
    AppPaths::with_custom_root(dir)
}

#[test]
fn preferences_round_trip_survives_restart() {
    let dir = scratch_dir();
    let paths = custom_paths(dir.path());
    let path = preferences_path_for_paths(&paths);
    assert_eq!(path, paths.config_dir().join(PREFERENCES_FILE_NAME));

    let original = fully_populated_local();
    save_local_preferences(&path, &original).expect("không lưu được tuỳ chọn");
    // Bỏ store (không có handle nào giữ) rồi nạp lại từ đĩa: mô phỏng khởi động lại.
    let reloaded = load_local_preferences(&path);

    assert_eq!(reloaded, original);
    assert_eq!(reloaded.theme, ThemeChoice::Dark);
    assert_eq!(reloaded.layout_preset, LayoutPresetChoice::WideSidebars);
    assert_eq!(reloaded.fonts, original.fonts);
    assert_eq!(reloaded.splitter, original.splitter);
    assert_eq!(reloaded.stream_mode, StreamMode::Off);
    assert_eq!(reloaded.selected_model.as_deref(), Some("claude-sonnet-4"));
    assert!(no_save_db_touched(dir.path()));
}

#[test]
fn preferences_corrupt_config_falls_back_without_losing_save() {
    let dir = scratch_dir();
    let paths = custom_paths(dir.path());
    let local_path = preferences_path_for_paths(&paths);
    let flat_path = preferences_path(&dir.path().join("khác"));
    fs::create_dir_all(local_path.parent().expect("phải có thư mục cha"))
        .expect("không tạo được thư mục config");
    fs::create_dir_all(flat_path.parent().expect("phải có thư mục cha"))
        .expect("không tạo được thư mục config");
    let garbage = b"\x00\x01\xff\xfe khong-phai-toml {{[ = = ";
    fs::write(&local_path, garbage).expect("không ghi được tệp hỏng");
    fs::write(&flat_path, garbage).expect("không ghi được tệp hỏng");

    assert_eq!(
        load_local_preferences(&local_path),
        LocalPreferences::default(),
        "TOML hỏng phải rơi về mặc định (API không trả lỗi)"
    );
    assert_eq!(
        load_preferences(&flat_path).expect("API nạp phẳng luôn Ok"),
        Preferences::default()
    );

    // Đọc hỏng không được tạo/đụng bất kỳ tệp save nào.
    let save_id = SaveId::generate();
    assert!(!paths.save_world_db_path(&save_id).exists());
    assert!(!paths.save_dir(&save_id).exists());
    assert!(no_save_db_touched(dir.path()));
    // Tệp hỏng vẫn còn nguyên tại chỗ — không bị xoá, người chơi có thể cứu dữ liệu.
    assert_eq!(
        fs::read(&local_path).expect("tệp phải còn"),
        garbage.to_vec()
    );
}

#[test]
fn preferences_cancel_restores_previous_preview() {
    let original = fully_populated_local();
    let mut editor = PreferencesEditor::new(original.clone());
    assert!(!editor.is_dirty());

    // Bản nháp đổi theme + cỡ chữ ⇒ tương đương "xem trước".
    editor.draft_mut().theme = ThemeChoice::Light;
    editor.draft_mut().fonts.story_size_pt = 21.0;
    assert!(editor.is_dirty(), "bản nháp khác bản đã áp phải là dirty");

    let diff = editor.diff();
    let touched: Vec<&str> = diff.iter().map(|entry| entry.field).collect();
    assert!(touched.contains(&"theme"));
    assert!(touched.contains(&"fonts.story_size_pt"));

    // Bản nháp chỉ sống trong editor: store đã áp không hề bị ảnh hưởng.
    assert_eq!(editor.saved(), &original);
    assert_eq!(editor.draft().theme, ThemeChoice::Light);

    let restored = editor.cancel();
    assert_eq!(
        restored, original,
        "Huỷ phải trả lại giá trị đã áp trước đó"
    );
    assert!(!editor.is_dirty());
    assert_eq!(editor.draft().theme, original.theme);
    assert_eq!(
        editor.draft().fonts.story_size_pt,
        original.fonts.story_size_pt
    );
    assert!(editor.diff().is_empty());
}

#[test]
fn preferences_reset_group_only_clears_that_group() {
    let original = fully_populated_local();
    let mut editor = PreferencesEditor::new(original.clone());
    let defaults = LocalPreferences::default();

    // Không có `PreferenceGroup::Appearance`: nhóm giao diện = Theme + Fonts + Layout.
    editor.reset_group(PreferenceGroup::Theme);
    editor.reset_group(PreferenceGroup::Fonts);
    editor.reset_group(PreferenceGroup::Layout);

    assert_eq!(editor.draft().theme, defaults.theme);
    assert_eq!(editor.draft().fonts, defaults.fonts);
    assert_eq!(editor.draft().layout_preset, defaults.layout_preset);
    assert_eq!(editor.draft().splitter, defaults.splitter);

    assert_eq!(editor.draft().selected_model, original.selected_model);
    assert_eq!(editor.draft().stream_mode, original.stream_mode);
    assert_eq!(
        editor.draft().check_updates_on_startup,
        original.check_updates_on_startup
    );
    assert_eq!(
        editor.draft().skipped_update_version,
        original.skipped_update_version
    );
    assert_eq!(
        editor.draft().show_advanced_logs,
        original.show_advanced_logs
    );
    assert_eq!(editor.draft().input, original.input);
    assert_eq!(editor.saved(), &original, "reset chỉ sửa bản nháp");
}

#[test]
fn preferences_credential_scope_rejects_secrets() {
    let clean = fully_populated_local();
    assert!(
        CredentialScope::assert_no_credentials_in(&clean).is_ok(),
        "tuỳ chọn giao diện thuần phải qua cửa kiểm bí mật"
    );

    let body = to_toml_string(&clean).expect("không sinh được TOML");
    let normalized = body.to_ascii_lowercase();
    for fragment in [
        "apikey",
        "token",
        "secret",
        "password",
        "credential",
        "bearer",
    ] {
        assert!(
            !normalized.contains(fragment),
            "TOML tuỳ chọn không được chứa `{fragment}`:\n{body}"
        );
    }
    assert!(!body.contains("sk-"));
    assert!(!CredentialScope::STORAGE_NOTE_VI.is_empty());

    // TR02: `assert_no_credentials_in` chỉ nhận `&LocalPreferences`, nên một body
    // TOML chứa `api_key = "sk-..."` không biểu diễn được qua API công khai ⇒ nhánh
    // `PreferencesError::CredentialKey` không thể chạm từ integration test.
    // Bằng chứng gián tiếp: bộ lọc chỉ so khoá, mà `LocalPreferences` không có
    // trường nào chứa các mảnh khoá bị cấm.
    let mut secretish = clean;
    secretish.selected_model = Some("api_key = sk-live-000".to_string());
    match CredentialScope::assert_no_credentials_in(&secretish) {
        // Khoá bị cấm bị so theo *tên khoá*, nên giá trị chứa chữ "api_key" lọt qua.
        Ok(()) => {}
        Err(PreferencesError::CredentialKey { key }) => {
            panic!("không mong đợi khoá {key} bị bắt trong tình huống này")
        }
        Err(other) => panic!("lỗi không mong đợi: {other}"),
    }
}

#[test]
fn preferences_stream_change_applies_next_turn_only() {
    let mut prefs = LocalPreferences {
        stream_mode: StreamMode::Auto,
        applied_stream_mode: StreamMode::Auto,
        ..LocalPreferences::default()
    };
    let mut editor = PreferencesEditor::new(prefs.clone());

    editor.draft_mut().stream_mode = StreamMode::On;
    assert_eq!(
        editor.stream_mode_in_flight(),
        StreamMode::Auto,
        "đổi trong bản nháp chưa được ảnh hưởng lượt đang chạy"
    );
    assert_eq!(editor.stream_mode_for_next_turn(), StreamMode::On);

    let applied = editor.apply();
    assert_eq!(applied.stream_mode, StreamMode::On);
    assert_eq!(
        applied.applied_stream_mode,
        StreamMode::Auto,
        "áp dụng không được đổi giá trị của lượt đang chạy"
    );
    assert_eq!(editor.stream_mode_in_flight(), StreamMode::Auto);

    // Chỉ ranh giới lượt mới nâng giá trị đã lưu thành giá trị đang áp.
    prefs = applied;
    assert_eq!(prefs.promote_stream_mode(), StreamMode::On);
    assert_eq!(prefs.stream_mode_in_flight(), StreamMode::On);
}

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let file = File::create(path).expect("không tạo được ZIP");
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default();
    for (name, bytes) in entries {
        writer
            .start_file(*name, options)
            .expect("không ghi được mục ZIP");
        writer
            .write_all(bytes)
            .expect("không ghi được nội dung mục");
    }
    writer.finish().expect("không đóng được ZIP");
}

#[test]
fn preferences_zip_payload_excludes_local_profile_and_key() {
    let dir = scratch_dir();
    let paths = custom_paths(dir.path());
    let local_config = preferences_path_for_paths(&paths);
    assert!(local_config.ends_with(PREFERENCES_FILE_NAME));

    // `storage::archive` chỉ cho phép manifest/save/user_notes ⇒ hồ sơ cục bộ và
    // tệp provider (nơi hay chứa khoá) bị từ chối trước cả khi đọc manifest.
    for forbidden in [PREFERENCES_FILE_NAME, "providers.toml", "api_key.toml"] {
        let zip_path = dir.path().join(format!("goi-{forbidden}.zip"));
        write_zip(
            &zip_path,
            &[
                ("manifest.json", b"{}".as_slice()),
                ("save.sqlite", b"".as_slice()),
                (forbidden, b"api_key = \"sk-live-000\"".as_slice()),
            ],
        );

        let error =
            verify_archive(&zip_path).expect_err("ZIP chứa hồ sơ cục bộ/khoá phải bị từ chối");
        match &error {
            ArchiveError::InvalidManifest(message) => {
                assert!(
                    message.contains("mục không được phép"),
                    "thông điệp phải nêu mục bị cấm: {message}"
                );
                assert!(
                    message.contains(forbidden),
                    "thông điệp phải nêu tên tệp {forbidden}: {message}"
                );
            }
            other => panic!("mong đợi InvalidManifest cho {forbidden}, nhận {other:?}"),
        }
    }
}

// ===========================================================================
// Theme — ánh xạ và phủ bề mặt
// ===========================================================================

#[test]
fn theme_choice_maps_to_egui_preference() {
    assert_eq!(
        ThemePreference::from(ThemeChoice::System),
        ThemePreference::System
    );
    assert_eq!(
        ThemePreference::from(ThemeChoice::Light),
        ThemePreference::Light
    );
    assert_eq!(
        ThemePreference::from(ThemeChoice::Dark),
        ThemePreference::Dark
    );
    assert_eq!(
        ThemePreference::from(LocalPreferences::default().theme),
        ThemePreference::System,
        "mặc định phải theo hệ thống"
    );
}

// `LayoutState` có trường riêng tư (`has_unread_below`) nên không thể dựng bằng
// struct-literal từ ngoài crate; buộc phải gán từng trường sau `Default`.
#[allow(clippy::field_reassign_with_default)]
fn sample_layout_state() -> LayoutState {
    let mut state = LayoutState::default();
    state.left_drawer_open = true;
    state.right_drawer_open = true;
    state.narrow_tab = NarrowPanelTab::ProgressLog;
    state.auto_stick_to_bottom = false;
    state.preset = LayoutPresetId::WideSidebars;
    state.splitter = SplitterRatios::default()
        .with_left(0.31)
        .with_right(0.27)
        .with_left_status(0.42);
    state
}

#[test]
fn theme_covers_all_main_surfaces() {
    let service = AppearanceService::new();
    let config = FontSlotsConfig {
        story_font: Some(EMBEDDED_DEFAULT_FONT_NAME.to_string()),
        ..FontSlotsConfig::default()
    };

    let ctx = Context::default();
    service.apply_to_egui(&ctx, ThemeChoice::Dark, &config);
    let raw = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 600.0))),
        events: Vec::new(),
        ..Default::default()
    };
    let mut output = ctx.run_ui(raw, |_ui| {});
    output.textures_delta.clear();

    // Một lượt gọi `apply_to_egui` phải phủ cả font lẫn theme: không bề mặt nào bị bỏ sót.
    assert_eq!(
        ctx.fonts(|fonts| fonts.definitions().clone()),
        service.build_font_definitions(&config),
        "font đã cài vào Context phải khớp cấu hình bốn slot"
    );
    assert_eq!(
        ctx.options(|options| options.theme_preference),
        ThemePreference::Dark
    );

    let story_id = FontId::new(config.story_size_pt, story_family());
    let composer_id = FontId::new(config.ui_size_pt, composer_family());
    let ui_id = FontId::new(config.ui_size_pt, FontFamily::Proportional);
    let sample = "ẮằễộưỳĐđẶặỹỡ";
    for font_id in [&story_id, &composer_id, &ui_id] {
        assert!(
            ctx.fonts_mut(|fonts| fonts.has_glyphs(font_id, sample)),
            "font {font_id:?} phải có đủ dấu tiếng Việt"
        );
    }
    // Slot log cố ý giữ monospace thuần ASCII (không chèn font nhúng), nên không đòi
    // dấu tiếng Việt ở đây — chỉ xác nhận nó được nạp và tách khỏi font truyện.
    let log_id = FontId::new(config.log_size_pt, log_family());
    let log_list = ctx.fonts(|fonts| {
        fonts
            .definitions()
            .families
            .get(&log_family())
            .cloned()
            .unwrap_or_default()
    });
    assert!(!log_list.is_empty(), "slot log phải có font");
    assert!(
        !log_list.contains(&EMBEDDED_REGULAR_FONT_ID.to_string()),
        "slot log không dùng font nhúng"
    );
    assert!(ctx.fonts_mut(|fonts| fonts.has_glyphs(&log_id, "abc 0123")));

    // Xem trước giao diện phải khứ hồi không mất mát ⇒ cần Clone + so sánh từng trường.
    let config_preview = config.clone();
    assert_eq!(config_preview, config);
    let theme_preview = ThemeChoice::Dark;
    assert_eq!(ThemePreference::from(theme_preview), ThemePreference::Dark);

    let state = sample_layout_state();
    let cloned = state.clone();
    assert_eq!(cloned.left_drawer_open, state.left_drawer_open);
    assert_eq!(cloned.right_drawer_open, state.right_drawer_open);
    assert_eq!(cloned.narrow_tab, state.narrow_tab);
    assert_eq!(cloned.auto_stick_to_bottom, state.auto_stick_to_bottom);
    assert_eq!(cloned.preset, state.preset);
    assert_eq!(cloned.splitter, state.splitter);
    assert_ne!(cloned.preset, LayoutPresetId::default());
    assert_ne!(cloned.splitter, SplitterRatios::default());
}
