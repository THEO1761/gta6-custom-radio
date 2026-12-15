//! Runtime signature scanning and game audio/wheel/HUD hooks.

pub mod audio_hook;
pub mod hud_hook;
pub mod sigscan;
pub mod stations;
pub mod stock_skip;

pub use audio_hook::HookError;
pub use hud_hook::{
    apply_native_latin_font_tags, custom_cover_ttdb_hash, custom_slot_from_cover_hash,
    detect_system_cjk_support, format_artist_with_banner, format_hud_field_bounded,
    is_cjk_code_page, is_cjk_lang_id, mode_banner_tag, monotonic_now_ms,
    probe_station_ui_entries_with, sanitize_for_locale, HudMetadataHook, StationUiEntryProbe,
    StationUiNameField, StationUiProbeReport, BANNER_DURATION_MS, CUSTOM_ARTIST_HASHES,
    CUSTOM_COVER_HASH_BASES, CUSTOM_COVER_HASH_MASK, CUSTOM_STATION_HASHES, CUSTOM_TITLE_HASHES,
    DXGI_FORMAT_R8G8B8A8_UNORM, NATIVE_LATIN_FONT_CLOSE, NATIVE_LATIN_FONT_OPEN, RELOAD_BANNER_TAG,
    SIG_CALL_DOES_TTDB_EXIST, SIG_CALL_GET_STATION_UI_INFO, SIG_CALL_GET_TRACK_ARTIST_HASH,
    SIG_CALL_GET_TRACK_TITLE_HASH, SIG_CREATE_GRC_TEXTURE, SIG_CTEXT_GET_BY_HASH,
    SIG_DEFERRED_RELEASE_GRC_TEXTURE, SIG_GET_TEXT_BY_HASH_LOCKED, SIG_GET_TTDB_DIMENSIONS,
    SIG_INIT_GRC_TEXTURE_DESC, SIG_LOCALISED_STRING_GET, SIG_LOCALISED_STRING_RESOLVE,
    SIG_RESOLVE_TTDB_TEXTURE, SIG_TTDB_LOOKUP, SIG_UI_TTDB_POLL_LOAD, SIG_UI_TTDB_RELEASE,
    SIG_UI_TTDB_START_LOAD, STATION_UI_NOT_FOUND_SENTINEL,
};
pub use stations::StationUiEntry;
pub use stock_skip::{
    classify_station_hash, compute_next_track_delta_secs, is_talk_station_hash, joaat_lower,
    SkipOutcome, StockSkipController, StockStationKind, SIG_RADIO_ADD_TIME_OFFSET,
    SIG_RADIO_GET_CURRENT_TRACK, SIG_RADIO_SEEK_TRACK_TIME, SIG_TRACK_GET_DURATION,
    SIG_TRACK_GET_POSITION, TALK_STATION_HASHES,
};
