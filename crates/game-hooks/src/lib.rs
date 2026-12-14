//! Runtime signature scanning and game audio/wheel/HUD hooks.

pub mod audio_hook;
pub mod hud_hook;
pub mod sigscan;
pub mod stations;
pub mod stock_skip;

pub use audio_hook::HookError;
pub use hud_hook::{
    detect_system_cjk_support, format_artist_with_banner, is_cjk_lang_id, mode_banner_tag,
    monotonic_now_ms, sanitize_for_locale, HudMetadataHook, BANNER_DURATION_MS, RELOAD_BANNER_TAG,
    SIG_LOCALISED_STRING_GET,
};
pub use stock_skip::{
    classify_station_hash, compute_next_track_delta_secs, is_talk_station_hash, joaat_lower,
    SkipOutcome, StockSkipController, StockStationKind, SIG_RADIO_ADD_TIME_OFFSET,
    SIG_RADIO_GET_CURRENT_TRACK, SIG_RADIO_SEEK_TRACK_TIME, SIG_TRACK_GET_DURATION,
    SIG_TRACK_GET_POSITION, TALK_STATION_HASHES,
};
