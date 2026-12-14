//! Runtime signature scanning and game audio/wheel/HUD hooks.

pub mod audio_hook;
pub mod hud_hook;
pub mod sigscan;
pub mod stations;

pub use audio_hook::HookError;
pub use hud_hook::{
    format_artist_with_banner, mode_banner_tag, monotonic_now_ms, sanitize_for_locale,
    HudMetadataHook, BANNER_DURATION_MS, RELOAD_BANNER_TAG, SIG_LOCALISED_STRING_GET,
};
