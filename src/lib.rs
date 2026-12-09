pub mod ai;
pub mod domain;
pub mod engine;
pub mod platform;
pub mod policy;
pub mod storage;
pub mod ui;

pub const APP_ID: &str = "ntstudio.yourtruyen";
pub const APP_NAME: &str = "Your Truyện - NT Studio Text Game";
pub const WINDOW_TITLE: &str = "Your Truyện — NT Studio";

pub const fn embed_default_font_enabled() -> bool {
    cfg!(feature = "embed-default-font")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_identity_constants_are_consistent() {
        assert_eq!(APP_ID, "ntstudio.yourtruyen");
        assert_eq!(APP_NAME, "Your Truyện - NT Studio Text Game");
        assert_eq!(WINDOW_TITLE, "Your Truyện — NT Studio");
        assert!(!env!("CARGO_PKG_VERSION").is_empty());
        assert_eq!(
            embed_default_font_enabled(),
            cfg!(feature = "embed-default-font")
        );
    }
}
