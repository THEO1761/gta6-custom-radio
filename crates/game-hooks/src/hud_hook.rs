//! Lock-free native RAGE HUD metadata (`fwLocalisedString::GetString`, `fwLocalisedString::Resolve`,
//! `CText_GetByHash`, `GetRadioTrackTitleHash`, `GetRadioTrackArtistHash`, and inner `audRadioTrack`
//! title/artist hash builders), locale fallback, mode flash, and bounded `256x256` cover cache hooks.

use core::cell::UnsafeCell;
use core::ffi::{c_char, c_void, CStr};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use minhook::MinHook;
use radio_core::config::PlaybackMode;
use radio_core::cover::CoverImage;
use radio_core::metadata::TrackMeta;

pub use crate::audio_hook::HookError;
use crate::sigscan::{
    find_unique_in_spans, is_readable_range, module_from_memory, read_copy, text_readable_spans,
    Signature,
};
use crate::stations::StationUiEntry;
use crate::stock_skip::joaat_lower;

const MAX_CUSTOM_SLOTS: usize = 2;
const FIELD_BUF_BYTES: usize = 256;
const RING_SLOTS: usize = 32;
const MAX_SLOT_COVER_BYTES: usize = 2 * 1024 * 1024;
const NO_ACTIVE_SLOT: usize = usize::MAX;

const LOCALISED_STRING_PTR_OFFSET: usize = 0x10;
const LOCALISED_STRING_HASH_OFFSET: usize = 0x28;
const LOCALISED_STRING_FLAGS_OFFSET: usize = 0x2F;
const INNER_TRACK_HASH_CALL_OFFSET: usize = 0x86;
const RESOLVE_TTDB_WRAP_CALL_OFFSET: usize = 0x7B;
const SCALEFORM_LOADER_TEX_MGR_OFFSET: usize = 0x18;
const SCALEFORM_MOVIE_ID_OFFSET: usize = 0x10;
const INVALID_TXD_SLOT: u32 = 0x003F_FFFF;
const UI_TTDB_REQ_STATE_OFFSET: usize = 0x10;
const UI_TTDB_REQ_HASH_OFFSET: usize = 0x18;
const UI_TTDB_REQ_STATE_UNLOADED: u32 = 0;
const UI_TTDB_REQ_STATE_LOADING: u32 = 1;
const UI_TTDB_REQ_STATE_READY: u32 = 2;

/// Native RAGE 9 Scaleform rich-text opening tag selecting GTA VI's condensed `$font7` typeface
/// for Latin/digit runs inside CJK radio HUD strings (identical to stock Chinese GXT2 entries such
/// as `"非洲乐行~fo|FontName=$font7~FM~fo~"` and `"~fo|FontName=$font7~V~fo~摇滚"`).
pub const NATIVE_LATIN_FONT_OPEN: &str = "~fo|FontName=$font7~";

/// Native RAGE 9 Scaleform rich-text closing tag restoring the surrounding font after `$font7`.
pub const NATIVE_LATIN_FONT_CLOSE: &str = "~fo~";

/// `DXGI_FORMAT_R8G8B8A8_UNORM` (`28` / `0x1C`), matching RAGE 9's downloaded UI RGBA8 textures
/// (`0x0249BFFD` in v1.0.2.1) and [`CoverImage::rgba`] byte order.
pub const DXGI_FORMAT_R8G8B8A8_UNORM: u8 = 28;

/// Collision-free 64-bit base sentinel TTDB hashes for custom slot cover icons (`slot 0..2`).
/// Low 32 bits carry the non-zero cover upload generation so Scaleform invalidates its cache on reload.
pub const CUSTOM_COVER_HASH_BASES: [u64; MAX_CUSTOM_SLOTS] =
    [0xC057_C001_0000_0000, 0xC057_C002_0000_0000];

/// Upper 32-bit prefix mask distinguishing custom cover TTDB hashes from stock `ttdb_ui.ttpf` entries.
pub const CUSTOM_COVER_HASH_MASK: u64 = 0xFFFF_FFFF_0000_0000;

/// Collision-free base sentinel GXT2 hashes for custom slot track titles (`slot 0..2`).
/// Low 8 bits rotate on each display update so RAGE UI label caches invalidate immediately.
pub const CUSTOM_TITLE_HASHES: [u32; MAX_CUSTOM_SLOTS] = [0xC057_1000, 0xC057_2000];

/// Collision-free base sentinel GXT2 hashes for custom slot track artists (`slot 0..2`).
/// Plain artist uses `+0x000..+0x0FF`, active timed banner uses `+0x100..+0x1FF`.
pub const CUSTOM_ARTIST_HASHES: [u32; MAX_CUSTOM_SLOTS] = [0xC057_1100, 0xC057_2100];

/// Collision-free base sentinel GXT2 hashes for custom slot big-font station names (`slot 0..2`).
/// Low 8 bits rotate on each display update so RAGE UI station-name caches invalidate immediately.
pub const CUSTOM_STATION_HASHES: [u32; MAX_CUSTOM_SLOTS] = [0xC057_1300, 0xC057_2300];

/// Stable ASCII GXT2 label keys used if `StationUiEntry.field_08` stores a `*const c_char` text key.
const CUSTOM_STATION_KEYS: [&CStr; MAX_CUSTOM_SLOTS] = [c"CRADIO_STN_0", c"CRADIO_STN_1"];

/// Precomputed JOAAT hashes of [`CUSTOM_STATION_KEYS`].
const CUSTOM_STATION_KEY_HASHES: [u32; MAX_CUSTOM_SLOTS] =
    [joaat_lower("CRADIO_STN_0"), joaat_lower("CRADIO_STN_1")];

/// Native sentinel written to `out_info + 0x04` by `0x02462970` when a station is absent from
/// `[g_RadioStationManager + 0x08]`.
pub const STATION_UI_NOT_FOUND_SENTINEL: u32 = 0xA4CB_4487;

/// Transient status banner tag displayed on configuration / playlist hot-reload.
pub const RELOAD_BANNER_TAG: &str = "[已重载]";

/// Default status banner flash duration in milliseconds (`2.5 s`).
pub const BANNER_DURATION_MS: u64 = 2_500;

/// Verified clean-room `.text` signature for `fwLocalisedString::GetString` (`0x015047C0` in v1.0.2.1).
pub const SIG_LOCALISED_STRING_GET: Signature = Signature {
    bytes: &[
        0x56, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x89, 0xD3, 0x48, 0x89, 0xCE, 0xE8, 0x00, 0x00, 0x00,
        0x00, 0xF6, 0x46, 0x2F, 0x04, 0x75, 0x04, 0x31, 0xC9, 0xEB, 0x1C, 0x48, 0x83, 0x7E, 0x10,
        0x00, 0x74,
    ],
    mask: b"xxxxxxxxxxxx????xxxxxxxxxxxxxxxx",
    known_rva_v1021: 0x0150_47C0,
};

/// Verified clean-room `.text` signature for `fwLocalisedString::Resolve` (`0x00C3F3E0` in v1.0.2.1),
/// called directly by the `fwLocalisedString` constructor (`0x037571BB`) for UI / radio bar labels.
pub const SIG_LOCALISED_STRING_RESOLVE: Signature = Signature {
    bytes: &[
        0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x50, 0x48, 0x89, 0xCE, 0x48, 0x8B,
        0x49, 0x10, 0x48, 0x89, 0xD7, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x84, 0xC0, 0x0F, 0x85, 0xFD,
        0x00, 0x00, 0x00, 0x8B, 0x4E, 0x20,
    ],
    mask: b"xxxxxxxxxxxxxxxxxxxxx????xxxxxxxxxxx",
    known_rva_v1021: 0x00C3_F3E0,
};

/// Verified clean-room `.text` signature for `CText_GetByHash` (`0x0375D280` in v1.0.2.1),
/// the global RAGE GXT2 lookup used alongside `fwLocalisedString::Resolve`.
pub const SIG_CTEXT_GET_BY_HASH: Signature = Signature {
    bytes: &[
        0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x40, 0x45, 0x31, 0xC9, 0x31, 0xF6, 0xE8, 0x00, 0x00,
        0x00, 0x00, 0x48, 0x85, 0xC0, 0x74, 0x29, 0x48, 0x8D, 0x5C, 0x24, 0x20, 0x48, 0x89, 0xC7,
        0x48, 0x89,
    ],
    mask: b"xxxxxxxxxxxxx????xxxxxxxxxxxxxxx",
    known_rva_v1021: 0x0375_D280,
};

/// Verified clean-room `.text` signature for the `call GetRadioTrackTitleHash` site (`0x04BF3A3E`
/// in v1.0.2.1), whose `E8 rel32` target resolves to `GetRadioTrackTitleHash` (`0x04C0BBD0`).
pub const SIG_CALL_GET_TRACK_TITLE_HASH: Signature = Signature {
    bytes: &[
        0xE8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x8B, 0x4E, 0x08, 0x48, 0x98, 0x48, 0x89, 0x01, 0x48,
        0x89, 0xF9, 0x48, 0x83, 0xC4, 0x38, 0x5F, 0x5E, 0xE9, 0x00, 0x00, 0x00, 0x00, 0x48, 0x8B,
        0x06, 0x48, 0xB9, 0x9A, 0x0B, 0x2B, 0xBC, 0x3D, 0x15, 0x98, 0x26, 0x48, 0x89, 0x08,
    ],
    mask: b"x????xxxxxxxxxxxxxxxxxxx????xxxxxxxxxxxxxxxx",
    known_rva_v1021: 0x04BF_3A3E,
};

/// Verified clean-room `.text` signature for the `call GetRadioTrackArtistHash` site (`0x04BF39DE`
/// in v1.0.2.1), whose `E8 rel32` target resolves to `GetRadioTrackArtistHash` (`0x04C0BD00`).
pub const SIG_CALL_GET_TRACK_ARTIST_HASH: Signature = Signature {
    bytes: &[
        0xE8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x8B, 0x4E, 0x08, 0x48, 0x98, 0x48, 0x89, 0x01, 0x48,
        0x89, 0xF9, 0x48, 0x83, 0xC4, 0x38, 0x5F, 0x5E, 0xE9, 0x00, 0x00, 0x00, 0x00, 0x48, 0x8B,
        0x06, 0x48, 0xB9, 0xCA, 0xE9, 0x1C, 0x4D, 0xBA, 0xE0, 0x61, 0x45, 0x48, 0x89, 0x08,
    ],
    mask: b"x????xxxxxxxxxxxxxxxxxxx????xxxxxxxxxxxxxxxx",
    known_rva_v1021: 0x04BF_39DE,
};

/// Verified clean-room `.text` signature for the `call GetStationUiInfo` site (`0x04BF4A17` in
/// v1.0.2.1, native `0x677FF584DDFB6EF5`), whose `E8 rel32` target resolves to `0x04C07E20`.
pub const SIG_CALL_GET_STATION_UI_INFO: Signature = Signature {
    bytes: &[
        0xE8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x89, 0xF9, 0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E, 0xE9,
        0x00, 0x00, 0x00, 0x00, 0x48, 0x8B, 0x06, 0x48, 0xB9, 0xF5, 0x6E, 0xFB, 0xDD, 0x84, 0xF5,
        0x7F, 0x67, 0x48, 0x89, 0x08,
    ],
    mask: b"x????xxxxxxxxxx????xxxxxxxxxxxxxxxx",
    known_rva_v1021: 0x04BF_4A17,
};

/// Verified clean-room `.text` signature for the self-locking read-only GXT2 lookup helper
/// (`0x010FBF80` in v1.0.2.1: `fn(hash: u32, return_empty_if_missing: u8) -> *const c_char`).
pub const SIG_GET_TEXT_BY_HASH_LOCKED: Signature = Signature {
    bytes: &[
        0x48, 0x83, 0xEC, 0x28, 0x41, 0x89, 0xD0, 0x89, 0xCA, 0x48, 0x8D, 0x4C, 0x24, 0x20, 0x48,
        0xB8, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x48, 0x89, 0x01, 0xE8, 0x00, 0x00,
        0x00, 0x00, 0x90, 0x48, 0x83, 0xC4, 0x28, 0xC3,
    ],
    mask: b"xxxxxxxxxxxxxxxxxxxxxxxxxxxx????xxxxxx",
    known_rva_v1021: 0x010F_BF80,
};

/// Verified clean-room `.text` signature for Scaleform's `ResolveTtdbTexture` (`0x04037A10` in
/// v1.0.2.1), which resolves a 64-bit `ttdb_ui` hash (`StationUiEntry.field_08` when `field_10 == 0`)
/// into a Scaleform image resource via `WrapGrcTextureForScaleform` (`+0x7B` -> `0x04036F20`).
pub const SIG_RESOLVE_TTDB_TEXTURE: Signature = Signature {
    bytes: &[
        0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x58, 0x48, 0x89, 0xCF, 0x4C, 0x89, 0xC1,
        0x4D, 0x89, 0xCE, 0x4C, 0x89, 0xC6, 0x48, 0x89, 0xD3, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x48,
        0x85, 0xC0, 0x74, 0x60, 0x0F, 0xB7, 0x40, 0x06, 0x48, 0x8B, 0x0D, 0x00, 0x00, 0x00, 0x00,
        0xC1, 0xE0, 0x04,
    ],
    mask: b"xxxxxxxxxxxxxxxxxxxxxxxxx????xxxxxxxxxxxx????xxx",
    known_rva_v1021: 0x0403_7A10,
};

/// Verified clean-room `.text` signature for the `call DoesTtdbTextureExist` site (`0x044BDCC4`
/// in v1.0.2.1, native `0xD1ACB47F05307118`), whose `E8 rel32` target resolves to `0x044F7000`.
pub const SIG_CALL_DOES_TTDB_EXIST: Signature = Signature {
    bytes: &[
        0xE8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x8B, 0x4E, 0x08, 0x0F, 0xB6, 0xC0, 0x48, 0x89, 0x01,
        0x48, 0x89, 0xF9, 0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E, 0xE9, 0x00, 0x00, 0x00, 0x00, 0x48,
        0x8B, 0x06, 0x48, 0xB9, 0x18, 0x71, 0x30, 0x05, 0x7F, 0xB4, 0xAC, 0xD1, 0x48, 0x89, 0x08,
    ],
    mask: b"x????xxxxxxxxxxxxxxxxxxxx????xxxxxxxxxxxxxxxx",
    known_rva_v1021: 0x044B_DCC4,
};

/// Verified clean-room `.text` signature for `InitGrcTextureDesc` (`0x0501F4A0` in v1.0.2.1),
/// a pure leaf initializer populating RAGE 9's 14-byte `grcTextureDesc`.
pub const SIG_INIT_GRC_TEXTURE_DESC: Signature = Signature {
    bytes: &[
        0x56, 0x53, 0x44, 0x0F, 0xB7, 0x5C, 0x24, 0x50, 0x8A, 0x44, 0x24, 0x40, 0x44, 0x8A, 0x54,
        0x24, 0x58, 0x8A, 0x5C, 0x24, 0x38, 0x40, 0x8A, 0x74, 0x24, 0x48, 0x66, 0x44, 0x89, 0x01,
        0x44, 0x0F, 0xB6, 0xC2, 0x66, 0x44, 0x89, 0x49, 0x02, 0x88, 0x41, 0x09, 0x40, 0x88,
    ],
    mask: b"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
    known_rva_v1021: 0x0501_F4A0,
};

/// Verified clean-room `.text` signature for `CreateGrcTexture` (`0x0034BEB0` in v1.0.2.1),
/// which allocates GPU tiled memory, tiles linear CPU pixels, and builds the D3D12 SRV descriptor.
pub const SIG_CREATE_GRC_TEXTURE: Signature = Signature {
    bytes: &[
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC,
        0x68, 0x49, 0x89, 0xCC, 0x48, 0x89, 0xD1, 0x44, 0x89, 0xCB, 0x45, 0x89, 0xC7, 0x48, 0x89,
        0xD7, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x84, 0xC0, 0x0F, 0x84, 0xEC, 0x01, 0x00, 0x00,
    ],
    mask: b"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx????xxxxxxxx",
    known_rva_v1021: 0x0034_BEB0,
};

/// Verified clean-room `.text` signature for `DeferredReleaseGrcTexture` (`0x00BFB010` in v1.0.2.1),
/// which enqueues a `grcTexture*` onto RAGE 9's thread-safe GPU-frame-synced deferred release ring.
pub const SIG_DEFERRED_RELEASE_GRC_TEXTURE: Signature = Signature {
    bytes: &[
        0x56, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xCE, 0x48, 0x8D, 0x0D, 0x00, 0x00, 0x00, 0x00,
        0xE8, 0x00, 0x00, 0x00, 0x00, 0x8B, 0x05, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xC0, 0x25, 0xFF,
        0x0F, 0x00, 0x00, 0x3B, 0x05, 0x00, 0x00, 0x00, 0x00, 0x74, 0x24,
    ],
    mask: b"xxxxxxxxxxx????x????xx????xxxxxxxxx????xx",
    known_rva_v1021: 0x00BF_B010,
};

/// Verified clean-room `.text` signature for `uiTtdbTextureRequest::StartLoad` (`0x01969970` in
/// v1.0.2.1, `vtable[+0x18]` of `0x1461AE070`), which checks `TtdbLookup([this+0x18])` and sets
/// `[this+0x10] = 1` (`LOADING`) or `3` (`FAILED`).
pub const SIG_UI_TTDB_START_LOAD: Signature = Signature {
    bytes: &[
        0x56, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xCE, 0x48, 0x8B, 0x49, 0x18, 0xE8, 0x00, 0x00,
        0x00, 0x00, 0x48, 0x85, 0xC0, 0x74, 0x1B, 0x48, 0x8B, 0x4E, 0x18, 0xE8, 0x00, 0x00, 0x00,
        0x00, 0xBA, 0x01, 0x00, 0x00, 0x00, 0x48, 0x89, 0xF1, 0x48, 0x83, 0xC4, 0x20, 0x5E, 0xE9,
        0x00, 0x00, 0x00, 0x00,
    ],
    mask: b"xxxxxxxxxxxxx????xxxxxxxxxx????xxxxxxxxxxxxxx????",
    known_rva_v1021: 0x0196_9970,
};

/// Verified clean-room `.text` signature for `uiTtdbTextureRequest::PollLoad` (`0x0031F9F0` in
/// v1.0.2.1, `vtable[+0x20]` of `0x1461AE070`), which polls TTDB residency and sets `[this+0x10] = 2`
/// (`READY`) so Scaleform proceeds to `ResolveTtdbTexture`.
pub const SIG_UI_TTDB_POLL_LOAD: Signature = Signature {
    bytes: &[
        0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30, 0x48, 0x89, 0xCE, 0x48, 0x8B, 0x49, 0x18, 0x48,
        0x8D, 0x54, 0x24, 0x2C, 0xC7, 0x02, 0x00, 0x00, 0x00, 0x80, 0xE8, 0x00, 0x00, 0x00, 0x00,
        0x84, 0xC0, 0x74, 0x29, 0x48, 0x8D, 0x7C, 0x24, 0x2C, 0x8B, 0x0F, 0xE8, 0x00, 0x00, 0x00,
        0x00, 0x48, 0x89, 0xF9, 0x89, 0xC3, 0xE8, 0x00, 0x00, 0x00, 0x00,
    ],
    mask: b"xxxxxxxxxxxxxxxxxxxxxxxxxx????xxxxxxxxxxxx????xxxxxx????",
    known_rva_v1021: 0x0031_F9F0,
};

/// Verified clean-room `.text` signature for `uiTtdbTextureRequest::Release` (`0x022F0AF0` in
/// v1.0.2.1, `vtable[+0x30]` of `0x1461AE070`), which unpins the TTDB hash and resets `[this+0x10] = 0`.
pub const SIG_UI_TTDB_RELEASE: Signature = Signature {
    bytes: &[
        0x56, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xCE, 0x48, 0x8B, 0x49, 0x18, 0xE8, 0x00, 0x00,
        0x00, 0x00, 0x48, 0x89, 0xF1, 0x31, 0xD2, 0x48, 0x83, 0xC4, 0x20, 0x5E, 0xE9, 0x00, 0x00,
        0x00, 0x00,
    ],
    mask: b"xxxxxxxxxxxxx????xxxxxxxxxxx????",
    known_rva_v1021: 0x022F_0AF0,
};

/// Verified clean-room `.text` signature for `GetTtdbDimensions` (`0x015BE960` in v1.0.2.1),
/// which writes `(width_f32, height_f32)` for UI image layout (`0x015BE764`).
pub const SIG_GET_TTDB_DIMENSIONS: Signature = Signature {
    bytes: &[
        0x56, 0x48, 0x83, 0xEC, 0x20, 0x48, 0xC7, 0x01, 0x00, 0x00, 0x00, 0x00, 0x48, 0x85, 0xD2,
        0x74, 0x55, 0x48, 0x89, 0xCE, 0x48, 0x89, 0xD1, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x85,
        0xC0, 0x74, 0x45, 0x0F, 0xB7, 0x50, 0x06, 0x48, 0x8B, 0x0D, 0x00, 0x00, 0x00, 0x00, 0xC1,
        0xE2, 0x04, 0x44, 0x8B, 0x44, 0x11, 0x0C, 0x0F, 0xB6, 0x4C, 0x11, 0x0E, 0x44, 0x38, 0xC1,
        0x44, 0x0F, 0x42, 0xC1,
    ],
    mask: b"xxxxxxxxxxxxxxxxxxxxxxxx????xxxxxxxxxxxx????xxxxxxxxxxxxxxxxxxxx",
    known_rva_v1021: 0x015B_E960,
};

/// Verified clean-room `.text` signature for `TtdbLookup` (`0x04F66960` in v1.0.2.1),
/// used by UI data-model setters (`0x013FA460`), batch validators (`0x044F14C0`), and existence checks.
pub const SIG_TTDB_LOOKUP: Signature = Signature {
    bytes: &[
        0x56, 0x48, 0x83, 0xEC, 0x20, 0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0x00, 0x00, 0x00, 0x48,
        0x89, 0xCE, 0x48, 0x8B, 0x00, 0x83, 0xB8, 0x20, 0x0B, 0x00, 0x00, 0x00, 0x75, 0x1E, 0xE8,
        0x00, 0x00, 0x00, 0x00, 0x48, 0x89, 0xF1, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x89, 0xC6,
        0xE8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x89, 0xF0, 0x48, 0x83, 0xC4, 0x20, 0x5E, 0xC3,
    ],
    mask: b"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx????xxxx????xxxx????xxxxxxxxx",
    known_rva_v1021: 0x04F6_6960,
};

#[repr(C, align(16))]
struct GrcTextureDataParams {
    linear_pixels: *const u8,
    linear_size: u64,
    tiled_pixels: *const u8,
    tiled_size: u64,
    flags_u32: u32,
    flag_u8: u8,
    _pad: [u8; 3],
}

type LocalisedStringGetFn = unsafe extern "C" fn(*mut u8, u8) -> *const c_char;
type LocalisedStringResolveFn = unsafe extern "C" fn(*mut u8, *const c_char);
type CTextGetByHashFn = unsafe extern "C" fn(*mut u64, u32, u8) -> *const c_char;
type GetTrackHashFn = unsafe extern "C" fn(*const c_void) -> u32;
type TrackHashInnerFn = unsafe extern "C" fn(*mut u32, *const c_void);
type GetStationUiInfoFn = unsafe extern "C" fn(u32, *mut u8);
type GetTextByHashLockedFn = unsafe extern "C" fn(u32, u8) -> *const c_char;
type ResolveTtdbTextureFn =
    unsafe extern "C" fn(*mut c_void, *mut c_void, u64, *const [f32; 4]) -> *mut c_void;
type WrapGrcTextureForScaleformFn = unsafe extern "C" fn(
    *mut c_void,
    *mut c_void,
    u32,
    u32,
    u32,
    u64,
    *const [f32; 4],
) -> *mut c_void;
type DoesTtdbExistFn = unsafe extern "C" fn(u64) -> u8;
type InitGrcTextureDescFn = unsafe extern "C" fn(*mut [u8; 16], u8, u32, u32, u32, u8, u8, u32, u8);
type CreateGrcTextureFn = unsafe extern "C" fn(
    *const c_char,
    *const [u8; 16],
    u8,
    u32,
    *const GrcTextureDataParams,
    u32,
    u8,
    *const [u8; 16],
    *const u32,
    *mut c_void,
) -> *mut c_void;
type DeferredReleaseGrcTextureFn = unsafe extern "C" fn(*mut c_void);
type UiTtdbReqFn = unsafe extern "C" fn(*mut u8);
type GetTtdbDimensionsFn = unsafe extern "C" fn(*mut [f32; 2], u64);
type TtdbLookupFn = unsafe extern "C" fn(u64) -> *const c_void;

#[repr(C, align(16))]
struct DummyTtdbEntry([u64; 8]);

static DUMMY_TTDB_ENTRY: DummyTtdbEntry = DummyTtdbEntry([0; 8]);

/// Builds the rotating 64-bit custom cover TTDB hash for `slot` (`0..2`) and non-zero `cover_gen`.
pub fn custom_cover_ttdb_hash(slot: usize, cover_gen: u64) -> Option<u64> {
    let &base = CUSTOM_COVER_HASH_BASES.get(slot)?;
    if cover_gen == 0 {
        return None;
    }
    let low = (cover_gen & 0xFFFF_FFFF).max(1);
    Some(base | low)
}

/// Returns the custom slot index (`0..2`) if `hash` belongs to our synthetic custom cover hash space.
pub fn custom_slot_from_cover_hash(hash: u64) -> Option<usize> {
    let low = hash & 0xFFFF_FFFF;
    if low == 0 {
        return None;
    }
    let prefix = hash & CUSTOM_COVER_HASH_MASK;
    CUSTOM_COVER_HASH_BASES
        .iter()
        .position(|&base| base == prefix)
}

/// Detected location of the big-font station display-name field inside native `StationUiEntry`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum StationUiNameField {
    #[default]
    None = 0,
    Field00 = 1,
    Field04 = 2,
    Field08Lo = 3,
    Field08Hi = 4,
    Field08CstrKey = 5,
    Field08CstrRaw = 6,
    Field10 = 7,
}

impl StationUiNameField {
    fn from_u8(val: u8) -> Self {
        match val {
            1 => Self::Field00,
            2 => Self::Field04,
            3 => Self::Field08Lo,
            4 => Self::Field08Hi,
            5 => Self::Field08CstrKey,
            6 => Self::Field08CstrRaw,
            7 => Self::Field10,
            _ => Self::None,
        }
    }
}

/// Diagnostic probe summary of a single stock `StationUiEntry` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationUiEntryProbe {
    pub entry: StationUiEntry,
    pub field_00_text: Option<String>,
    pub field_04_text: Option<String>,
    pub field_08_cstr: Option<String>,
    pub field_08_cstr_text: Option<String>,
    pub field_08_lo_text: Option<String>,
    pub field_08_hi_text: Option<String>,
    pub field_10_text: Option<String>,
}

/// Startup probe report across all native stock `StationUiEntry` rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StationUiProbeReport {
    pub detected_name_field: StationUiNameField,
    pub modal_field_04: u32,
    pub modal_field_08_lo: u32,
    pub modal_field_08_hi: u32,
    pub rows: Vec<StationUiEntryProbe>,
}

/// Returns the transient HUD status tag for `mode`.
pub fn mode_banner_tag(mode: PlaybackMode) -> &'static str {
    match mode {
        PlaybackMode::Sequential => "[顺序]",
        PlaybackMode::Shuffle => "[随机]",
        PlaybackMode::RepeatOne => "[单曲循环]",
    }
}

/// Returns `true` when Win32 `LANGID` primary language (`lang_id & 0x03FF`) is CJK:
/// Chinese (`0x04`), Japanese (`0x11`), or Korean (`0x12`).
pub fn is_cjk_lang_id(lang_id: u16) -> bool {
    matches!(lang_id & 0x03FF, 0x04 | 0x11 | 0x12)
}

/// Returns `true` when a Windows ANSI code page (`GetACP`) is CJK:
/// Simplified Chinese (`936`, `54936`), Traditional Chinese (`950`), Japanese (`932`), or Korean (`949`).
pub fn is_cjk_code_page(code_page: u32) -> bool {
    matches!(code_page, 932 | 936 | 949 | 950 | 54936)
}

/// Queries Windows UI languages, system/user locales, and ANSI code page (`GetACP`) to detect CJK support.
///
/// Checking all five signals handles common setups where Windows UI is English (`0x0409`) while
/// system locale / non-Unicode code page is Simplified Chinese (`0x0804` / `CP936`) and GTA VI runs in Chinese.
pub fn detect_system_cjk_support() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::{
            GetACP, GetSystemDefaultLangID, GetSystemDefaultUILanguage, GetUserDefaultLangID,
            GetUserDefaultUILanguage,
        };
        // SAFETY: All five Win32 globalization queries take no arguments and are thread-safe.
        unsafe {
            is_cjk_lang_id(GetUserDefaultUILanguage())
                || is_cjk_lang_id(GetSystemDefaultUILanguage())
                || is_cjk_lang_id(GetUserDefaultLangID())
                || is_cjk_lang_id(GetSystemDefaultLangID())
                || is_cjk_code_page(GetACP())
        }
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Returns process-local monotonic milliseconds (`>= 1`) for banner expiration timing.
pub fn monotonic_now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let start = START.get_or_init(Instant::now);
    (start.elapsed().as_millis() as u64).saturating_add(1)
}

/// Sanitizes HUD display text for the active game font locale.
///
/// - `cjk_supported == true`: preserves UTF-8 CJK text while stripping NUL/control/zero-width
///   characters and normalizing CJK ideographic comma (`、`, commonly used between multiple artists)
///   to `", "` so condensed HUD fonts never draw missing-glyph placeholders.
/// - `cjk_supported == false`: keeps ASCII printable + basic Latin-1 characters, normalizes known
///   CJK mode tags and fullwidth/typographic punctuation (including `、` / `，` -> `", "`), replaces
///   runs of unrenderable non-Latin glyphs with `?`, and falls back to `"Custom Track"` if non-empty
///   input degrades to empty or punctuation-only.
pub fn sanitize_for_locale(text: &str, cjk_supported: bool) -> String {
    if cjk_supported {
        let mut out = String::with_capacity(text.len());
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if is_stripped_control(c) {
                continue;
            }
            if c == '\u{3001}' {
                out.push(',');
                if !matches!(chars.peek(), Some(' ' | '\u{00A0}' | '\u{3000}')) {
                    out.push(' ');
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }

    let cleaned: String = text.chars().filter(|&c| !is_stripped_control(c)).collect();
    if cleaned.trim().is_empty() {
        return String::new();
    }

    let normalized = cleaned
        .replace("[顺序]", "[Seq]")
        .replace("[随机]", "[Shuf]")
        .replace("[单曲循环]", "[Repeat]")
        .replace("[已重载]", "[Reload]");

    let mut out = String::with_capacity(normalized.len());
    let mut had_unrenderable = false;
    let mut prev_question = false;
    let mut has_latin_alnum = false;
    let mut chars = normalized.chars().peekable();

    while let Some(c) = chars.next() {
        if is_stripped_control(c) {
            continue;
        }
        match c {
            '\u{00A0}' | '\u{3000}' => {
                out.push(' ');
                prev_question = false;
            }
            '\u{3001}' | '\u{FF0C}' => {
                out.push(',');
                if !matches!(chars.peek(), Some(' ' | '\u{00A0}' | '\u{3000}')) {
                    out.push(' ');
                }
                prev_question = false;
            }
            '\u{FF1B}' => {
                out.push(';');
                if !matches!(chars.peek(), Some(' ' | '\u{00A0}' | '\u{3000}')) {
                    out.push(' ');
                }
                prev_question = false;
            }
            '\u{FF1A}' => {
                out.push(':');
                if !matches!(chars.peek(), Some(' ' | '\u{00A0}' | '\u{3000}')) {
                    out.push(' ');
                }
                prev_question = false;
            }
            '\u{FF0F}' => {
                out.push_str(" / ");
                prev_question = false;
            }
            '\u{FF08}' => {
                out.push('(');
                prev_question = false;
            }
            '\u{FF09}' => {
                out.push(')');
                prev_question = false;
            }
            '\u{3010}' => {
                out.push('[');
                prev_question = false;
            }
            '\u{3011}' => {
                out.push(']');
                prev_question = false;
            }
            '\u{300A}' => {
                out.push('<');
                prev_question = false;
            }
            '\u{300B}' => {
                out.push('>');
                prev_question = false;
            }
            '\u{FF06}' => {
                out.push('&');
                prev_question = false;
            }
            '\u{FF01}' => {
                out.push('!');
                prev_question = false;
            }
            '\u{FF1F}' => {
                out.push('?');
                prev_question = true;
            }
            '\u{00B7}' | '\u{2022}' | '\u{30FB}' => {
                out.push('.');
                prev_question = false;
            }
            '\u{2013}' | '\u{2014}' | '\u{2015}' => {
                out.push('-');
                prev_question = false;
            }
            '\u{2018}' | '\u{2019}' => {
                out.push('\'');
                prev_question = false;
            }
            '\u{201C}' | '\u{201D}' => {
                out.push('"');
                prev_question = false;
            }
            '\u{2026}' => {
                out.push_str("...");
                prev_question = false;
            }
            ' '..='~' => {
                if c.is_ascii_alphanumeric() {
                    has_latin_alnum = true;
                }
                out.push(c);
                prev_question = false;
            }
            '\u{00A1}'..='\u{00FF}' if c != '\u{00AD}' => {
                if c.is_alphanumeric() {
                    has_latin_alnum = true;
                }
                out.push(c);
                prev_question = false;
            }
            _ => {
                had_unrenderable = true;
                if !prev_question {
                    out.push('?');
                    prev_question = true;
                }
            }
        }
    }

    let trimmed = out.trim();
    if trimmed.is_empty() || (had_unrenderable && !has_latin_alnum) {
        "Custom Track".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Formats `artist` prefixed with an active transient banner tag until `expiry_ms` (inclusive).
pub fn format_artist_with_banner(artist: &str, banner: Option<(&str, u64)>, now_ms: u64) -> String {
    if let Some((tag, expiry_ms)) = banner {
        let tag_trimmed = tag.trim();
        if now_ms <= expiry_ms && !tag_trimmed.is_empty() {
            let artist_trimmed = artist.trim();
            if artist_trimmed.is_empty() {
                return tag_trimmed.to_owned();
            }
            return format!("{tag_trimmed} {artist_trimmed}");
        }
    }
    artist.to_owned()
}

#[inline]
fn is_latin_font_core(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(c, '\u{00C0}'..='\u{00FF}' if c != '\u{00D7}' && c != '\u{00F7}')
}

#[inline]
fn is_latin_font_joiner(c: char) -> bool {
    matches!(c, ' '..='~' if c != '~') || c == '\u{00A0}'
}

#[inline]
fn is_trim_boundary_lead(c: char) -> bool {
    matches!(c, ' ' | '\u{00A0}' | ',' | ';' | ':' | ']' | ')' | '}')
}

#[inline]
fn is_trim_boundary_trail(c: char) -> bool {
    matches!(c, ' ' | '\u{00A0}' | ',' | ';' | ':' | '[' | '(' | '{')
}

fn trim_latin_span_bounds(run: &str) -> (usize, usize) {
    let mut start = 0usize;
    let mut end = run.len();
    loop {
        let prev = (start, end);
        while start < end {
            let Some(c) = run[start..end].chars().next() else {
                break;
            };
            let drop_unmatched_open = match c {
                '(' => !run[start + 1..end].contains(')'),
                '[' => !run[start + 1..end].contains(']'),
                '{' => !run[start + 1..end].contains('}'),
                _ => false,
            };
            if is_trim_boundary_lead(c) || drop_unmatched_open {
                start += c.len_utf8();
            } else {
                break;
            }
        }
        while end > start {
            let Some(c) = run[start..end].chars().next_back() else {
                break;
            };
            let char_len = c.len_utf8();
            let drop_unmatched_close = match c {
                ')' => !run[start..end - char_len].contains('('),
                ']' => !run[start..end - char_len].contains('['),
                '}' => !run[start..end - char_len].contains('{'),
                _ => false,
            };
            if is_trim_boundary_trail(c) || drop_unmatched_close {
                end -= char_len;
            } else {
                break;
            }
        }
        if (start, end) == prev {
            break;
        }
    }
    (start, end)
}

fn collect_font_segments(clean: &str) -> Vec<(bool, &str)> {
    let mut segments: Vec<(bool, &str)> = Vec::new();
    let mut idx = 0usize;
    while idx < clean.len() {
        let ch = clean[idx..].chars().next().unwrap();
        if is_latin_font_core(ch) || is_latin_font_joiner(ch) {
            let run_start = idx;
            let mut has_core = false;
            while idx < clean.len() {
                let c = clean[idx..].chars().next().unwrap();
                if is_latin_font_core(c) {
                    has_core = true;
                    idx += c.len_utf8();
                } else if is_latin_font_joiner(c) {
                    idx += c.len_utf8();
                } else {
                    break;
                }
            }
            let run = &clean[run_start..idx];
            if !has_core {
                segments.push((false, run));
            } else {
                let (w_start, w_end) = trim_latin_span_bounds(run);
                if w_start > 0 {
                    segments.push((false, &run[..w_start]));
                }
                if w_end > w_start && run[w_start..w_end].chars().any(is_latin_font_core) {
                    segments.push((true, &run[w_start..w_end]));
                } else if w_end > w_start {
                    segments.push((false, &run[w_start..w_end]));
                }
                if w_end < run.len() {
                    segments.push((false, &run[w_end..]));
                }
            }
        } else {
            let plain_start = idx;
            while idx < clean.len() {
                let c = clean[idx..].chars().next().unwrap();
                if is_latin_font_core(c) || is_latin_font_joiner(c) {
                    break;
                }
                idx += c.len_utf8();
            }
            segments.push((false, &clean[plain_start..idx]));
        }
    }
    segments
}

/// Wraps Latin/digit runs inside CJK radio HUD text in GTA VI's native condensed `$font7` markup
/// (`~fo|FontName=$font7~...~fo~`), matching stock Chinese GXT2 typography while keeping CJK runs
/// in the native Chinese font.
///
/// When `cjk_supported == false` (non-CJK game builds where `$font7` is already the default radio
/// bar typeface), or when the input already contains RAGE `~fo|` / `~fg~` font tags, returns the
/// string unchanged.
pub fn apply_native_latin_font_tags(text: &str, cjk_supported: bool) -> String {
    format_hud_field_bounded(text, cjk_supported, usize::MAX)
}

/// Applies [`apply_native_latin_font_tags`] while guaranteeing that the output fits within
/// `max_bytes` UTF-8 bytes and never leaves an unclosed or truncated `~fo|FontName=$font7~` tag.
pub fn format_hud_field_bounded(text: &str, cjk_supported: bool, max_bytes: usize) -> String {
    if text.is_empty() || max_bytes == 0 {
        return String::new();
    }
    if !cjk_supported || text.contains("~fo|") || text.contains("~fg~") {
        let mut end = text.len().min(max_bytes);
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].to_owned();
    }

    // Prevent stray literal `~` in user track metadata from opening malformed Scaleform tags.
    let escaped = if text.contains('~') {
        Some(text.replace('~', "-"))
    } else {
        None
    };
    let source = escaped.as_deref().unwrap_or(text);
    let segments = collect_font_segments(source);
    let tag_overhead = NATIVE_LATIN_FONT_OPEN.len() + NATIVE_LATIN_FONT_CLOSE.len();

    let mut out = String::with_capacity(source.len().min(max_bytes));
    for (is_latin, seg) in segments {
        if out.len() >= max_bytes {
            break;
        }
        if !is_latin {
            for c in seg.chars() {
                if out.len().saturating_add(c.len_utf8()) > max_bytes {
                    return out;
                }
                out.push(c);
            }
        } else {
            let Some(first) = seg.chars().next() else {
                continue;
            };
            let min_needed = tag_overhead.saturating_add(first.len_utf8());
            if max_bytes.saturating_sub(out.len()) < min_needed {
                break;
            }
            out.push_str(NATIVE_LATIN_FONT_OPEN);
            let content_limit = max_bytes - NATIVE_LATIN_FONT_CLOSE.len();
            let mut truncated = false;
            for c in seg.chars() {
                if out.len().saturating_add(c.len_utf8()) > content_limit {
                    truncated = true;
                    break;
                }
                out.push(c);
            }
            out.push_str(NATIVE_LATIN_FONT_CLOSE);
            if truncated {
                break;
            }
        }
    }
    out
}

#[inline]
fn resolve_e8_call_target_rva(call_rva: u32, bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 5 || bytes[0] != 0xE8 {
        return None;
    }
    let rel = i32::from_le_bytes(bytes[1..5].try_into().ok()?);
    let target = (call_rva as i64).checked_add(5)?.checked_add(rel as i64)?;
    u32::try_from(target).ok()
}

#[inline]
fn is_stripped_control(c: char) -> bool {
    c == '\0'
        || (c as u32) < 0x20
        || c == '\u{007F}'
        || ('\u{0080}'..='\u{009F}').contains(&c)
        || ('\u{200B}'..='\u{200F}').contains(&c)
        || c == '\u{FEFF}'
}

struct RingSlotBuf(UnsafeCell<[u8; FIELD_BUF_BYTES]>);

// SAFETY: Writers are serialized via `WRITER_STATE` and always write to `(active_idx + 1) % RING_SLOTS`,
// never aliasing the slot currently published via `AtomicUsize::store(..., Release)` to UI readers.
unsafe impl Sync for RingSlotBuf {}

impl RingSlotBuf {
    const fn new() -> Self {
        Self(UnsafeCell::new([0u8; FIELD_BUF_BYTES]))
    }
}

struct Utf8RingField {
    active_idx: AtomicUsize,
    slots: [RingSlotBuf; RING_SLOTS],
}

impl Utf8RingField {
    const fn new() -> Self {
        Self {
            active_idx: AtomicUsize::new(0),
            slots: [const { RingSlotBuf::new() }; RING_SLOTS],
        }
    }

    fn write_str(&self, text: &str) {
        let cur = self.active_idx.load(Ordering::Relaxed) % RING_SLOTS;
        let next = (cur + 1) % RING_SLOTS;
        // SAFETY: `WRITER_STATE` mutex serializes writers, and `next != cur` prevents aliasing any
        // active read slot currently visible to the UI thread.
        let dst = unsafe { &mut *self.slots[next].0.get() };
        encode_utf8_cstr(text, dst);
        self.active_idx.store(next, Ordering::Release);
    }

    #[inline]
    fn current_ptr(&self) -> *const c_char {
        let idx = self.active_idx.load(Ordering::Acquire) % RING_SLOTS;
        self.slots[idx].0.get().cast::<c_char>()
    }
}

fn encode_utf8_cstr(text: &str, dst: &mut [u8; FIELD_BUF_BYTES]) {
    let mut end = text.len().min(FIELD_BUF_BYTES - 1);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let bytes = &text.as_bytes()[..end];
    if let Some(nul_pos) = bytes.iter().position(|&b| b == 0) {
        let mut clean_end = nul_pos;
        while clean_end > 0 && !text.is_char_boundary(clean_end) {
            clean_end -= 1;
        }
        dst[..clean_end].copy_from_slice(&bytes[..clean_end]);
        dst[clean_end..].fill(0);
    } else {
        dst[..end].copy_from_slice(bytes);
        dst[end..].fill(0);
    }
}

struct SlotHashes {
    ready: AtomicBool,
    station: AtomicU32,
    title: AtomicU32,
    artist: AtomicU32,
}

impl SlotHashes {
    const fn new() -> Self {
        Self {
            ready: AtomicBool::new(false),
            station: AtomicU32::new(0),
            title: AtomicU32::new(0),
            artist: AtomicU32::new(0),
        }
    }
}

struct SlotRingBuffers {
    banner_expiry_ms: AtomicU64,
    display_gen: AtomicU32,
    station: Utf8RingField,
    title: Utf8RingField,
    artist_plain: Utf8RingField,
    artist_banner: Utf8RingField,
    cover_gen: AtomicU64,
    /// Packed `(width & 0xFFFF) | ((height & 0xFFFF) << 16)` for lock-free `GetTtdbDimensions`.
    cover_dims: AtomicU32,
}

impl SlotRingBuffers {
    const fn new() -> Self {
        Self {
            banner_expiry_ms: AtomicU64::new(0),
            display_gen: AtomicU32::new(0),
            station: Utf8RingField::new(),
            title: Utf8RingField::new(),
            artist_plain: Utf8RingField::new(),
            artist_banner: Utf8RingField::new(),
            cover_gen: AtomicU64::new(0),
            cover_dims: AtomicU32::new(0),
        }
    }
}

#[derive(Clone)]
struct CachedSlotInput {
    station_name: String,
    meta: TrackMeta,
    banner: Option<(String, u64)>,
}

struct WriterState {
    cjk_supported: bool,
    slots: [Option<CachedSlotInput>; MAX_CUSTOM_SLOTS],
}

impl WriterState {
    const fn new() -> Self {
        Self {
            cjk_supported: true,
            slots: [None, None],
        }
    }
}

struct CoverStageState {
    covers: [Option<CoverImage>; MAX_CUSTOM_SLOTS],
}

impl CoverStageState {
    const fn new() -> Self {
        Self {
            covers: [None, None],
        }
    }
}

struct CoverGpuState {
    /// `(grc_tex_ptr, uploaded_cover_gen)` per custom slot, mutated only on the Scaleform thread
    /// during lazy cover creation/reload and during post-drain hook teardown.
    textures: [(usize, u64); MAX_CUSTOM_SLOTS],
}

impl CoverGpuState {
    const fn new() -> Self {
        Self {
            textures: [(0, 0); MAX_CUSTOM_SLOTS],
        }
    }
}

static HUD_HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);
static HUD_HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);
static COVER_BRIDGE_READY: AtomicBool = AtomicBool::new(false);
static COVER_TTDB_LOADER_READY: AtomicBool = AtomicBool::new(false);
static HUD_DETOUR_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static ORIG_LOCALISED_STRING_GET: AtomicUsize = AtomicUsize::new(0);
static ORIG_LOCALISED_STRING_RESOLVE: AtomicUsize = AtomicUsize::new(0);
static ORIG_CTEXT_GET_BY_HASH: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_TRACK_TITLE_HASH: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_TRACK_ARTIST_HASH: AtomicUsize = AtomicUsize::new(0);
static ORIG_TRACK_TITLE_HASH_INNER: AtomicUsize = AtomicUsize::new(0);
static ORIG_TRACK_ARTIST_HASH_INNER: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_STATION_UI_INFO: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESOLVE_TTDB_TEXTURE: AtomicUsize = AtomicUsize::new(0);
static ORIG_DOES_TTDB_EXIST: AtomicUsize = AtomicUsize::new(0);
static ORIG_UI_TTDB_START_LOAD: AtomicUsize = AtomicUsize::new(0);
static ORIG_UI_TTDB_POLL_LOAD: AtomicUsize = AtomicUsize::new(0);
static ORIG_UI_TTDB_RELEASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_TTDB_DIMENSIONS: AtomicUsize = AtomicUsize::new(0);
static ORIG_TTDB_LOOKUP: AtomicUsize = AtomicUsize::new(0);
static FN_WRAP_GRC_TEXTURE_FOR_SCALEFORM: AtomicUsize = AtomicUsize::new(0);
static FN_INIT_GRC_TEXTURE_DESC: AtomicUsize = AtomicUsize::new(0);
static FN_CREATE_GRC_TEXTURE: AtomicUsize = AtomicUsize::new(0);
static FN_DEFERRED_RELEASE_GRC_TEXTURE: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_CUSTOM_SLOT: AtomicUsize = AtomicUsize::new(NO_ACTIVE_SLOT);
static SLOT_TRACK_PTRS: [AtomicUsize; MAX_CUSTOM_SLOTS] =
    [AtomicUsize::new(0), AtomicUsize::new(0)];
static STATION_UI_NAME_FIELD: AtomicU8 = AtomicU8::new(0);
static STATION_UI_MODAL_FIELD04: AtomicU32 = AtomicU32::new(0);
static STATION_UI_MODAL_FIELD08_LO: AtomicU32 = AtomicU32::new(0);
static STATION_UI_MODAL_FIELD08_HI: AtomicU32 = AtomicU32::new(0);
static RESOLVE_OVERRIDE_HITS: AtomicU64 = AtomicU64::new(0);
static CTEXT_OVERRIDE_HITS: AtomicU64 = AtomicU64::new(0);
static TRACK_HASH_OVERRIDE_HITS: AtomicU64 = AtomicU64::new(0);
static TRACK_INNER_OVERRIDE_HITS: AtomicU64 = AtomicU64::new(0);
static STATION_UI_INFO_HITS: AtomicU64 = AtomicU64::new(0);
static STATION_TEXT_OVERRIDE_HITS: AtomicU64 = AtomicU64::new(0);
static COVER_LOOKUP_HITS: AtomicU64 = AtomicU64::new(0);
static COVER_LOADER_START_HITS: AtomicU64 = AtomicU64::new(0);
static COVER_LOADER_READY_HITS: AtomicU64 = AtomicU64::new(0);
static COVER_DIM_HITS: AtomicU64 = AtomicU64::new(0);
static COVER_RESOLVE_HITS: AtomicU64 = AtomicU64::new(0);
static COVER_UPLOAD_COUNT: AtomicU64 = AtomicU64::new(0);

// Hot 32-byte L1 cache-line lookup table scanned on every text lookup.
static SLOT_HASHES: [SlotHashes; MAX_CUSTOM_SLOTS] = [const { SlotHashes::new() }; 2];
static SLOT_RINGS: [SlotRingBuffers; MAX_CUSTOM_SLOTS] = [const { SlotRingBuffers::new() }; 2];
static WRITER_STATE: Mutex<WriterState> = Mutex::new(WriterState::new());
static COVER_STAGE_STATE: Mutex<CoverStageState> = Mutex::new(CoverStageState::new());
static COVER_GPU_STATE: Mutex<CoverGpuState> = Mutex::new(CoverGpuState::new());

/// Diagnostic hit counters across all HUD metadata override paths.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HudOverrideHits {
    pub resolve_hits: u64,
    pub ctext_hits: u64,
    pub track_inner_hits: u64,
    pub track_outer_hits: u64,
    pub station_ui_info_hits: u64,
    pub station_text_hits: u64,
    pub cover_lookup_hits: u64,
    pub cover_loader_start_hits: u64,
    pub cover_loader_ready_hits: u64,
    pub cover_dim_hits: u64,
    pub cover_resolve_hits: u64,
    pub cover_upload_count: u64,
}

struct DetourInFlightGuard;

impl DetourInFlightGuard {
    #[inline]
    fn enter() -> Self {
        HUD_DETOUR_IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for DetourInFlightGuard {
    #[inline]
    fn drop(&mut self) {
        HUD_DETOUR_IN_FLIGHT.fetch_sub(1, Ordering::Release);
    }
}

/// Active RAII handle owning the installed `minhook` detours for native HUD radio metadata.
#[derive(Debug)]
pub struct HudMetadataHook {
    localised_target: usize,
    resolve_target: Option<usize>,
    ctext_target: Option<usize>,
    title_hash_target: Option<usize>,
    artist_hash_target: Option<usize>,
    title_inner_target: Option<usize>,
    artist_inner_target: Option<usize>,
    station_ui_info_target: Option<usize>,
    resolve_ttdb_target: Option<usize>,
    does_ttdb_exist_target: Option<usize>,
    ui_ttdb_start_target: Option<usize>,
    ui_ttdb_poll_target: Option<usize>,
    ui_ttdb_release_target: Option<usize>,
    get_ttdb_dims_target: Option<usize>,
    ttdb_lookup_target: Option<usize>,
    text_by_hash_locked_addr: Option<usize>,
}

impl HudMetadataHook {
    /// Parses PE64 `.text` inside `[module_base, module_base + module_size)`, uniquely locates
    /// `SIG_LOCALISED_STRING_GET` (required) plus `SIG_LOCALISED_STRING_RESOLVE`,
    /// `SIG_CTEXT_GET_BY_HASH`, `SIG_CALL_GET_TRACK_TITLE_HASH` (and inner `0x04C0BC70`), and
    /// `SIG_CALL_GET_TRACK_ARTIST_HASH` (and inner `0x04C0BDA0`), installing lock-free `minhook` detours.
    pub fn install(module_base: usize, module_size: usize) -> Result<Self, HookError> {
        let module =
            module_from_memory(module_base, module_size).map_err(HookError::SignatureMismatch)?;
        let spans = text_readable_spans(&module).map_err(HookError::SignatureMismatch)?;
        let matched = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_LOCALISED_STRING_GET,
            "SIG_LOCALISED_STRING_GET",
        )
        .map_err(HookError::SignatureMismatch)?;

        let Some(localised_target) = module.base.checked_add(matched.rva as usize) else {
            return Err(HookError::SignatureMismatch(
                "SIG_LOCALISED_STRING_GET address overflow".to_owned(),
            ));
        };

        let resolve_target = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_LOCALISED_STRING_RESOLVE,
            "SIG_LOCALISED_STRING_RESOLVE",
        )
        .ok()
        .and_then(|m| module.base.checked_add(m.rva as usize));

        let ctext_target = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_CTEXT_GET_BY_HASH,
            "SIG_CTEXT_GET_BY_HASH",
        )
        .ok()
        .and_then(|m| module.base.checked_add(m.rva as usize));

        let title_hash_rva = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_CALL_GET_TRACK_TITLE_HASH,
            "SIG_CALL_GET_TRACK_TITLE_HASH",
        )
        .ok()
        .and_then(|m| resolve_e8_call_target_rva(m.rva, m.bytes));
        let title_hash_target =
            title_hash_rva.and_then(|rva| module.base.checked_add(rva as usize));
        let title_inner_target =
            title_hash_rva.and_then(|rva| resolve_inner_track_hash_target(module.base, rva));

        let artist_hash_rva = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_CALL_GET_TRACK_ARTIST_HASH,
            "SIG_CALL_GET_TRACK_ARTIST_HASH",
        )
        .ok()
        .and_then(|m| resolve_e8_call_target_rva(m.rva, m.bytes));
        let artist_hash_target =
            artist_hash_rva.and_then(|rva| module.base.checked_add(rva as usize));
        let artist_inner_target =
            artist_hash_rva.and_then(|rva| resolve_inner_track_hash_target(module.base, rva));

        let station_ui_info_target = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_CALL_GET_STATION_UI_INFO,
            "SIG_CALL_GET_STATION_UI_INFO",
        )
        .ok()
        .and_then(|m| resolve_e8_call_target_rva(m.rva, m.bytes))
        .and_then(|rva| module.base.checked_add(rva as usize));

        let text_by_hash_locked_addr = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_GET_TEXT_BY_HASH_LOCKED,
            "SIG_GET_TEXT_BY_HASH_LOCKED",
        )
        .ok()
        .and_then(|m| module.base.checked_add(m.rva as usize));

        let resolve_ttdb_rva = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_RESOLVE_TTDB_TEXTURE,
            "SIG_RESOLVE_TTDB_TEXTURE",
        )
        .ok()
        .map(|m| m.rva);
        let resolve_ttdb_target =
            resolve_ttdb_rva.and_then(|rva| module.base.checked_add(rva as usize));
        let wrap_scaleform_tex_addr = resolve_ttdb_rva.and_then(|rva| {
            resolve_relative_call_target(module.base, rva, RESOLVE_TTDB_WRAP_CALL_OFFSET)
        });

        let does_ttdb_exist_target = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_CALL_DOES_TTDB_EXIST,
            "SIG_CALL_DOES_TTDB_EXIST",
        )
        .ok()
        .and_then(|m| resolve_e8_call_target_rva(m.rva, m.bytes))
        .and_then(|rva| module.base.checked_add(rva as usize));

        let init_grc_desc_addr = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_INIT_GRC_TEXTURE_DESC,
            "SIG_INIT_GRC_TEXTURE_DESC",
        )
        .ok()
        .and_then(|m| module.base.checked_add(m.rva as usize));

        let create_grc_tex_addr = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_CREATE_GRC_TEXTURE,
            "SIG_CREATE_GRC_TEXTURE",
        )
        .ok()
        .and_then(|m| module.base.checked_add(m.rva as usize));

        let deferred_release_grc_tex_addr = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_DEFERRED_RELEASE_GRC_TEXTURE,
            "SIG_DEFERRED_RELEASE_GRC_TEXTURE",
        )
        .ok()
        .and_then(|m| module.base.checked_add(m.rva as usize));

        let ui_ttdb_start_target = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_UI_TTDB_START_LOAD,
            "SIG_UI_TTDB_START_LOAD",
        )
        .ok()
        .and_then(|m| module.base.checked_add(m.rva as usize));

        let ui_ttdb_poll_target = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_UI_TTDB_POLL_LOAD,
            "SIG_UI_TTDB_POLL_LOAD",
        )
        .ok()
        .and_then(|m| module.base.checked_add(m.rva as usize));

        let ui_ttdb_release_target = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_UI_TTDB_RELEASE,
            "SIG_UI_TTDB_RELEASE",
        )
        .ok()
        .and_then(|m| module.base.checked_add(m.rva as usize));

        let get_ttdb_dims_target = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_GET_TTDB_DIMENSIONS,
            "SIG_GET_TTDB_DIMENSIONS",
        )
        .ok()
        .and_then(|m| module.base.checked_add(m.rva as usize));

        let ttdb_lookup_target =
            find_unique_in_spans(&spans, module.base, &SIG_TTDB_LOOKUP, "SIG_TTDB_LOOKUP")
                .ok()
                .and_then(|m| module.base.checked_add(m.rva as usize));

        if HUD_HOOK_INSTALLED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(HookError::DetourFailed(
                "hud metadata hook is already installed".to_owned(),
            ));
        }

        reset_hud_state();
        let _ = monotonic_now_ms();

        FN_WRAP_GRC_TEXTURE_FOR_SCALEFORM
            .store(wrap_scaleform_tex_addr.unwrap_or(0), Ordering::Release);
        FN_INIT_GRC_TEXTURE_DESC.store(init_grc_desc_addr.unwrap_or(0), Ordering::Release);
        FN_CREATE_GRC_TEXTURE.store(create_grc_tex_addr.unwrap_or(0), Ordering::Release);
        FN_DEFERRED_RELEASE_GRC_TEXTURE.store(
            deferred_release_grc_tex_addr.unwrap_or(0),
            Ordering::Release,
        );

        let orig_localised = match unsafe {
            MinHook::create_hook(
                localised_target as *mut c_void,
                detour_localised_string_get as *const () as *mut c_void,
            )
        } {
            Ok(ptr) => ptr as usize,
            Err(err) => {
                teardown_hud_hooks(&[]);
                return Err(HookError::DetourFailed(format!(
                    "create_hook(fwLocalisedString::GetString) failed: {err:?}"
                )));
            }
        };
        ORIG_LOCALISED_STRING_GET.store(orig_localised, Ordering::Release);

        let mut installed_targets = vec![localised_target];

        let mut installed_resolve = try_create_optional_hook(
            resolve_target,
            detour_localised_string_resolve as *const () as *mut c_void,
            &ORIG_LOCALISED_STRING_RESOLVE,
            &mut installed_targets,
        );
        let mut installed_ctext = try_create_optional_hook(
            ctext_target,
            detour_ctext_get_by_hash as *const () as *mut c_void,
            &ORIG_CTEXT_GET_BY_HASH,
            &mut installed_targets,
        );
        let mut installed_title = try_create_optional_hook(
            title_hash_target,
            detour_get_track_title_hash as *const () as *mut c_void,
            &ORIG_GET_TRACK_TITLE_HASH,
            &mut installed_targets,
        );
        let mut installed_artist = try_create_optional_hook(
            artist_hash_target,
            detour_get_track_artist_hash as *const () as *mut c_void,
            &ORIG_GET_TRACK_ARTIST_HASH,
            &mut installed_targets,
        );
        let mut installed_title_inner = try_create_optional_hook(
            title_inner_target,
            detour_track_title_hash_inner as *const () as *mut c_void,
            &ORIG_TRACK_TITLE_HASH_INNER,
            &mut installed_targets,
        );
        let mut installed_artist_inner = try_create_optional_hook(
            artist_inner_target,
            detour_track_artist_hash_inner as *const () as *mut c_void,
            &ORIG_TRACK_ARTIST_HASH_INNER,
            &mut installed_targets,
        );
        let mut installed_station_ui = try_create_optional_hook(
            station_ui_info_target,
            detour_get_station_ui_info as *const () as *mut c_void,
            &ORIG_GET_STATION_UI_INFO,
            &mut installed_targets,
        );

        let cover_helpers_ready = wrap_scaleform_tex_addr.is_some()
            && init_grc_desc_addr.is_some()
            && create_grc_tex_addr.is_some();
        let mut installed_resolve_ttdb = if cover_helpers_ready {
            try_create_optional_hook(
                resolve_ttdb_target,
                detour_resolve_ttdb_texture as *const () as *mut c_void,
                &ORIG_RESOLVE_TTDB_TEXTURE,
                &mut installed_targets,
            )
        } else {
            None
        };
        let mut installed_does_ttdb_exist = if installed_resolve_ttdb.is_some() {
            try_create_optional_hook(
                does_ttdb_exist_target,
                detour_does_ttdb_exist as *const () as *mut c_void,
                &ORIG_DOES_TTDB_EXIST,
                &mut installed_targets,
            )
        } else {
            None
        };
        let mut installed_ui_ttdb_start = if installed_resolve_ttdb.is_some() {
            try_create_optional_hook(
                ui_ttdb_start_target,
                detour_ui_ttdb_start_load as *const () as *mut c_void,
                &ORIG_UI_TTDB_START_LOAD,
                &mut installed_targets,
            )
        } else {
            None
        };
        let mut installed_ui_ttdb_poll = if installed_resolve_ttdb.is_some() {
            try_create_optional_hook(
                ui_ttdb_poll_target,
                detour_ui_ttdb_poll_load as *const () as *mut c_void,
                &ORIG_UI_TTDB_POLL_LOAD,
                &mut installed_targets,
            )
        } else {
            None
        };
        let mut installed_ui_ttdb_release = if installed_resolve_ttdb.is_some() {
            try_create_optional_hook(
                ui_ttdb_release_target,
                detour_ui_ttdb_release as *const () as *mut c_void,
                &ORIG_UI_TTDB_RELEASE,
                &mut installed_targets,
            )
        } else {
            None
        };
        let mut installed_get_ttdb_dims = if installed_resolve_ttdb.is_some() {
            try_create_optional_hook(
                get_ttdb_dims_target,
                detour_get_ttdb_dimensions as *const () as *mut c_void,
                &ORIG_GET_TTDB_DIMENSIONS,
                &mut installed_targets,
            )
        } else {
            None
        };
        // Only hook `TtdbLookup` when all three `uiTtdbTextureRequest` detours are present so
        // `StartLoad` never passes a synthetic custom hash into `PinTtdbHash`.
        let loader_group_created = installed_ui_ttdb_start.is_some()
            && installed_ui_ttdb_poll.is_some()
            && installed_ui_ttdb_release.is_some();
        let mut installed_ttdb_lookup = if installed_resolve_ttdb.is_some() && loader_group_created
        {
            try_create_optional_hook(
                ttdb_lookup_target,
                detour_ttdb_lookup as *const () as *mut c_void,
                &ORIG_TTDB_LOOKUP,
                &mut installed_targets,
            )
        } else {
            None
        };

        HUD_HOOK_ACTIVE.store(true, Ordering::Release);

        if let Err(err) = unsafe { MinHook::enable_hook(localised_target as *mut c_void) } {
            teardown_hud_hooks(&installed_targets);
            return Err(HookError::DetourFailed(format!(
                "enable_hook(fwLocalisedString::GetString) failed: {err:?}"
            )));
        }
        try_enable_optional_hook(&mut installed_resolve, &ORIG_LOCALISED_STRING_RESOLVE);
        try_enable_optional_hook(&mut installed_ctext, &ORIG_CTEXT_GET_BY_HASH);
        try_enable_optional_hook(&mut installed_title, &ORIG_GET_TRACK_TITLE_HASH);
        try_enable_optional_hook(&mut installed_artist, &ORIG_GET_TRACK_ARTIST_HASH);
        try_enable_optional_hook(&mut installed_title_inner, &ORIG_TRACK_TITLE_HASH_INNER);
        try_enable_optional_hook(&mut installed_artist_inner, &ORIG_TRACK_ARTIST_HASH_INNER);
        try_enable_optional_hook(&mut installed_station_ui, &ORIG_GET_STATION_UI_INFO);
        try_enable_optional_hook(&mut installed_resolve_ttdb, &ORIG_RESOLVE_TTDB_TEXTURE);
        try_enable_optional_hook(&mut installed_does_ttdb_exist, &ORIG_DOES_TTDB_EXIST);
        try_enable_optional_hook(&mut installed_ui_ttdb_start, &ORIG_UI_TTDB_START_LOAD);
        try_enable_optional_hook(&mut installed_ui_ttdb_poll, &ORIG_UI_TTDB_POLL_LOAD);
        try_enable_optional_hook(&mut installed_ui_ttdb_release, &ORIG_UI_TTDB_RELEASE);
        try_enable_optional_hook(&mut installed_get_ttdb_dims, &ORIG_GET_TTDB_DIMENSIONS);
        try_enable_optional_hook(&mut installed_ttdb_lookup, &ORIG_TTDB_LOOKUP);

        let loader_group_enabled = installed_ui_ttdb_start.is_some()
            && installed_ui_ttdb_poll.is_some()
            && installed_ui_ttdb_release.is_some();
        if installed_resolve_ttdb.is_some() && cover_helpers_ready {
            COVER_BRIDGE_READY.store(true, Ordering::Release);
            if loader_group_enabled {
                COVER_TTDB_LOADER_READY.store(true, Ordering::Release);
            }
        }

        Ok(Self {
            localised_target,
            resolve_target: installed_resolve,
            ctext_target: installed_ctext,
            title_hash_target: installed_title,
            artist_hash_target: installed_artist,
            title_inner_target: installed_title_inner,
            artist_inner_target: installed_artist_inner,
            station_ui_info_target: installed_station_ui,
            resolve_ttdb_target: installed_resolve_ttdb,
            does_ttdb_exist_target: installed_does_ttdb_exist,
            ui_ttdb_start_target: installed_ui_ttdb_start,
            ui_ttdb_poll_target: installed_ui_ttdb_poll,
            ui_ttdb_release_target: installed_ui_ttdb_release,
            get_ttdb_dims_target: installed_get_ttdb_dims,
            ttdb_lookup_target: installed_ttdb_lookup,
            text_by_hash_locked_addr,
        })
    }

    /// Returns whether the native Scaleform TTDB custom cover icon bridge is active.
    pub fn has_cover_bridge(&self) -> bool {
        self.resolve_ttdb_target.is_some() && COVER_BRIDGE_READY.load(Ordering::Acquire)
    }

    /// Returns whether the `DoesTtdbTextureExist` (`0x044F7000`) detour is active.
    pub fn has_does_ttdb_exist_hook(&self) -> bool {
        self.does_ttdb_exist_target.is_some()
    }

    /// Returns whether all three `uiTtdbTextureRequest` lifecycle detours (`StartLoad`, `PollLoad`,
    /// `Release`) are active.
    pub fn has_ttdb_loader_hooks(&self) -> bool {
        self.ui_ttdb_start_target.is_some()
            && self.ui_ttdb_poll_target.is_some()
            && self.ui_ttdb_release_target.is_some()
            && COVER_TTDB_LOADER_READY.load(Ordering::Acquire)
    }

    /// Returns whether the `GetTtdbDimensions` (`0x015BE960`) UI layout detour is active.
    pub fn has_ttdb_dimensions_hook(&self) -> bool {
        self.get_ttdb_dims_target.is_some()
    }

    /// Returns whether the `TtdbLookup` (`0x04F66960`) UI existence-check detour is active.
    pub fn has_ttdb_lookup_hook(&self) -> bool {
        self.ttdb_lookup_target.is_some() && COVER_TTDB_LOADER_READY.load(Ordering::Acquire)
    }

    /// Returns whether the `GetStationUiInfo` (`0x04C07E20`) detour is active.
    pub fn has_station_ui_info_hook(&self) -> bool {
        self.station_ui_info_target.is_some()
    }

    /// Returns whether the self-locking GXT2 text probe helper (`0x010FBF80`) was resolved.
    pub fn has_locked_text_lookup(&self) -> bool {
        self.text_by_hash_locked_addr.is_some()
    }

    /// Returns the currently active `StationUiEntry` display-name field strategy.
    pub fn detected_station_ui_name_field(&self) -> StationUiNameField {
        StationUiNameField::from_u8(STATION_UI_NAME_FIELD.load(Ordering::Acquire))
    }

    /// Probes the stock `StationUiEntry` rows from `[g_RadioStationManager + 0x08]` against the
    /// game's self-locking GXT2 table (`0x010FBF80`) and configures `detour_get_station_ui_info`.
    pub fn configure_station_ui_entries(&self, entries: &[StationUiEntry]) -> StationUiProbeReport {
        let lookup_addr = self.text_by_hash_locked_addr.unwrap_or(0);
        let report = probe_station_ui_entries_with(
            entries,
            |hash| lookup_locked_gxt_text(lookup_addr, hash),
            read_optional_ascii_cstr,
        );
        self.apply_station_ui_probe_config(&report);
        report
    }

    /// Publishes a previously computed [`StationUiProbeReport`] to the lock-free `GetStationUiInfo` detour.
    pub fn apply_station_ui_probe_config(&self, report: &StationUiProbeReport) {
        STATION_UI_MODAL_FIELD04.store(report.modal_field_04, Ordering::Release);
        STATION_UI_MODAL_FIELD08_LO.store(report.modal_field_08_lo, Ordering::Release);
        STATION_UI_MODAL_FIELD08_HI.store(report.modal_field_08_hi, Ordering::Release);
        STATION_UI_NAME_FIELD.store(report.detected_name_field as u8, Ordering::Release);
    }

    /// Returns whether `fwLocalisedString::Resolve` (`0x00C3F3E0`) detour is active.
    pub fn has_resolve_hook(&self) -> bool {
        self.resolve_target.is_some()
    }

    /// Returns whether the global `CText_GetByHash` (`0x0375D280`) detour is active.
    pub fn has_ctext_hook(&self) -> bool {
        self.ctext_target.is_some()
    }

    /// Returns whether both `GetRadioTrackTitleHash` and `GetRadioTrackArtistHash` detours are active.
    pub fn has_track_hash_hooks(&self) -> bool {
        self.title_hash_target.is_some() && self.artist_hash_target.is_some()
    }

    /// Returns whether both inner `audRadioTrack` title/artist hash builder detours (`0x04C0BC70` /
    /// `0x04C0BDA0`) are active.
    pub fn has_inner_track_hash_hooks(&self) -> bool {
        self.title_inner_target.is_some() && self.artist_inner_target.is_some()
    }

    /// Publishes which custom slot (`Some(0..2)`) is currently tuned on the player's radio,
    /// or `None` when tuned to a stock station / Radio OFF.
    pub fn set_active_custom_slot(&self, slot: Option<usize>) {
        let encoded = match slot {
            Some(idx) if idx < MAX_CUSTOM_SLOTS => idx,
            _ => NO_ACTIVE_SLOT,
        };
        ACTIVE_CUSTOM_SLOT.store(encoded, Ordering::Release);
    }

    /// Publishes the native `audRadioTrack*` currently playing on custom slot `0..2` so inner
    /// track title/artist hash detours override that exact station even when it plays a stock track.
    pub fn set_slot_track_ptr(&self, slot: usize, track_ptr: Option<usize>) {
        if let Some(cell) = SLOT_TRACK_PTRS.get(slot) {
            cell.store(track_ptr.unwrap_or(0), Ordering::Release);
        }
    }

    /// Returns diagnostic hit counters across all HUD metadata override hooks.
    pub fn override_hit_counts(&self) -> HudOverrideHits {
        HudOverrideHits {
            resolve_hits: RESOLVE_OVERRIDE_HITS.load(Ordering::Relaxed),
            ctext_hits: CTEXT_OVERRIDE_HITS.load(Ordering::Relaxed),
            track_inner_hits: TRACK_INNER_OVERRIDE_HITS.load(Ordering::Relaxed),
            track_outer_hits: TRACK_HASH_OVERRIDE_HITS.load(Ordering::Relaxed),
            station_ui_info_hits: STATION_UI_INFO_HITS.load(Ordering::Relaxed),
            station_text_hits: STATION_TEXT_OVERRIDE_HITS.load(Ordering::Relaxed),
            cover_lookup_hits: COVER_LOOKUP_HITS.load(Ordering::Relaxed),
            cover_loader_start_hits: COVER_LOADER_START_HITS.load(Ordering::Relaxed),
            cover_loader_ready_hits: COVER_LOADER_READY_HITS.load(Ordering::Relaxed),
            cover_dim_hits: COVER_DIM_HITS.load(Ordering::Relaxed),
            cover_resolve_hits: COVER_RESOLVE_HITS.load(Ordering::Relaxed),
            cover_upload_count: COVER_UPLOAD_COUNT.load(Ordering::Relaxed),
        }
    }

    /// Registers the GXT2 label hashes for custom slot `0..2`.
    pub fn bind_slot_hashes(
        &self,
        slot: usize,
        station_hash: u32,
        title_hash: Option<u32>,
        artist_hash: Option<u32>,
    ) {
        let Some(hashes) = SLOT_HASHES.get(slot) else {
            return;
        };
        hashes.station.store(station_hash, Ordering::Release);
        hashes
            .title
            .store(title_hash.unwrap_or(0), Ordering::Release);
        hashes
            .artist
            .store(artist_hash.unwrap_or(0), Ordering::Release);
    }

    /// Overrides whether the active game font/locale renders UTF-8 CJK glyphs natively.
    pub fn set_cjk_supported(&self, supported: bool) {
        let mut guard = lock_writer_state();
        if guard.cjk_supported != supported {
            guard.cjk_supported = supported;
            for (slot, cached_opt) in guard.slots.iter().enumerate() {
                if let Some(cached) = cached_opt {
                    apply_slot_display(slot, cached, supported);
                }
            }
        }
    }

    /// Formats and publishes station name, track title, and artist (plus optional timed banner)
    /// into lock-free NUL-terminated UTF-8 ring buffers for custom slot `0..2`.
    pub fn update_slot_display(
        &self,
        slot: usize,
        station_name: &str,
        meta: &TrackMeta,
        banner: Option<(&str, u64)>,
    ) {
        if slot >= MAX_CUSTOM_SLOTS {
            return;
        }
        let cached = CachedSlotInput {
            station_name: station_name.to_owned(),
            meta: meta.clone(),
            banner: banner.map(|(tag, expiry)| (tag.to_owned(), expiry)),
        };

        let mut guard = lock_writer_state();
        let cjk_supported = guard.cjk_supported;
        apply_slot_display(slot, &cached, cjk_supported);
        guard.slots[slot] = Some(cached);
    }

    /// Validates and stages a `256x256` RGBA `CoverImage` for custom slot `0..2` in bounded
    /// `< 8 MB` system RAM (`512 KB` for two slots) and increments the cover generation counter.
    ///
    /// On the next Scaleform `ResolveTtdbTexture` lookup for that custom slot's rotating 64-bit
    /// TTDB hash, the game UI thread lazily uploads the staged RGBA8 pixels into a native RAGE 9
    /// `grcTexture` (`CreateGrcTexture`, `DXGI_FORMAT_R8G8B8A8_UNORM`) and wraps it via
    /// `WrapGrcTextureForScaleform` with zero DX12 `Present` / Streamline swapchain hooks.
    pub fn upload_slot_cover(&self, slot: usize, cover: &CoverImage) {
        if slot >= MAX_CUSTOM_SLOTS {
            return;
        }
        let Some(expected_len) = (cover.width as usize)
            .checked_mul(cover.height as usize)
            .and_then(|px| px.checked_mul(4))
        else {
            return;
        };
        if cover.width == 0
            || cover.height == 0
            || cover.rgba.len() != expected_len
            || expected_len > MAX_SLOT_COVER_BYTES
        {
            return;
        }

        let packed_dims = (cover.width & 0xFFFF) | ((cover.height & 0xFFFF) << 16);
        let mut guard = lock_cover_stage_state();
        guard.covers[slot] = Some(cover.clone());
        SLOT_RINGS[slot]
            .cover_dims
            .store(packed_dims, Ordering::Release);
        SLOT_RINGS[slot].cover_gen.fetch_add(1, Ordering::AcqRel);
    }

    /// Returns the monotonic upload generation counter for custom slot `0..2` (`0` if out of range).
    pub fn cached_cover_generation(&self, slot: usize) -> u64 {
        SLOT_RINGS
            .get(slot)
            .map_or(0, |s| s.cover_gen.load(Ordering::Acquire))
    }

    /// Returns total cached RGBA cover byte count across both custom slots.
    pub fn cached_cover_bytes(&self) -> usize {
        let guard = lock_cover_stage_state();
        guard
            .covers
            .iter()
            .filter_map(|c| c.as_ref().map(|img| img.rgba.len()))
            .sum()
    }
}

impl Drop for HudMetadataHook {
    fn drop(&mut self) {
        let mut targets = Vec::with_capacity(15);
        targets.push(self.localised_target);
        if let Some(addr) = self.resolve_target {
            targets.push(addr);
        }
        if let Some(addr) = self.ctext_target {
            targets.push(addr);
        }
        if let Some(addr) = self.title_hash_target {
            targets.push(addr);
        }
        if let Some(addr) = self.artist_hash_target {
            targets.push(addr);
        }
        if let Some(addr) = self.title_inner_target {
            targets.push(addr);
        }
        if let Some(addr) = self.artist_inner_target {
            targets.push(addr);
        }
        if let Some(addr) = self.station_ui_info_target {
            targets.push(addr);
        }
        if let Some(addr) = self.resolve_ttdb_target {
            targets.push(addr);
        }
        if let Some(addr) = self.does_ttdb_exist_target {
            targets.push(addr);
        }
        if let Some(addr) = self.ui_ttdb_start_target {
            targets.push(addr);
        }
        if let Some(addr) = self.ui_ttdb_poll_target {
            targets.push(addr);
        }
        if let Some(addr) = self.ui_ttdb_release_target {
            targets.push(addr);
        }
        if let Some(addr) = self.get_ttdb_dims_target {
            targets.push(addr);
        }
        if let Some(addr) = self.ttdb_lookup_target {
            targets.push(addr);
        }
        teardown_hud_hooks(&targets);
    }
}

fn try_create_optional_hook(
    target: Option<usize>,
    detour: *mut c_void,
    orig_slot: &AtomicUsize,
    installed_targets: &mut Vec<usize>,
) -> Option<usize> {
    let addr = target?;
    match unsafe { MinHook::create_hook(addr as *mut c_void, detour) } {
        Ok(orig) => {
            orig_slot.store(orig as usize, Ordering::Release);
            installed_targets.push(addr);
            Some(addr)
        }
        Err(_) => None,
    }
}

fn try_enable_optional_hook(installed: &mut Option<usize>, orig_slot: &AtomicUsize) {
    if let Some(addr) = *installed {
        if unsafe { MinHook::enable_hook(addr as *mut c_void) }.is_err() {
            unsafe {
                let _ = MinHook::remove_hook(addr as *mut c_void);
            }
            orig_slot.store(0, Ordering::Release);
            *installed = None;
        }
    }
}

fn resolve_relative_call_target(
    module_base: usize,
    fn_rva: u32,
    call_offset: usize,
) -> Option<usize> {
    let call_rva = fn_rva.checked_add(u32::try_from(call_offset).ok()?)?;
    let call_addr = module_base.checked_add(call_rva as usize)?;
    if !is_readable_range(call_addr, 5) {
        return None;
    }
    // SAFETY: `is_readable_range` verified 5 committed readable bytes at `call_addr`.
    let call_bytes = unsafe { core::slice::from_raw_parts(call_addr as *const u8, 5) };
    let target_rva = resolve_e8_call_target_rva(call_rva, call_bytes)?;
    module_base.checked_add(target_rva as usize)
}

fn resolve_inner_track_hash_target(module_base: usize, outer_rva: u32) -> Option<usize> {
    resolve_relative_call_target(module_base, outer_rva, INNER_TRACK_HASH_CALL_OFFSET)
}

fn lock_writer_state() -> std::sync::MutexGuard<'static, WriterState> {
    match WRITER_STATE.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn lock_cover_stage_state() -> std::sync::MutexGuard<'static, CoverStageState> {
    match COVER_STAGE_STATE.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn lock_cover_gpu_state() -> std::sync::MutexGuard<'static, CoverGpuState> {
    match COVER_GPU_STATE.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[inline]
fn deferred_release_grc_texture(tex_ptr: usize) {
    if tex_ptr < 0x1_0000 {
        return;
    }
    let release_addr = FN_DEFERRED_RELEASE_GRC_TEXTURE.load(Ordering::Acquire);
    if release_addr < 0x1_0000 {
        return;
    }
    // SAFETY: `release_addr` is verified against `SIG_DEFERRED_RELEASE_GRC_TEXTURE` (`0x00BFB010`),
    // which acquires RAGE's deferred-release ring lock and queues `tex_ptr` for post-GPU-fence `DecRef`.
    let release_fn: DeferredReleaseGrcTextureFn = unsafe { core::mem::transmute(release_addr) };
    unsafe { release_fn(tex_ptr as *mut c_void) };
}

fn release_all_cached_cover_textures() {
    let mut gpu = lock_cover_gpu_state();
    for entry in &mut gpu.textures {
        let old_ptr = entry.0;
        *entry = (0, 0);
        deferred_release_grc_texture(old_ptr);
    }
}

fn apply_slot_display(slot: usize, cached: &CachedSlotInput, cjk_supported: bool) {
    let rings = &SLOT_RINGS[slot];
    let now_ms = monotonic_now_ms();

    let clean_station = sanitize_for_locale(&cached.station_name, cjk_supported);
    let clean_title = sanitize_for_locale(&cached.meta.title, cjk_supported);
    let clean_artist = sanitize_for_locale(&cached.meta.artist, cjk_supported);

    let active_banner = cached.banner.as_ref().and_then(|(tag, expiry_ms)| {
        let clean_tag = sanitize_for_locale(tag, cjk_supported);
        if now_ms <= *expiry_ms && !clean_tag.trim().is_empty() {
            Some((clean_tag, *expiry_ms))
        } else {
            None
        }
    });

    // Clear any stale/expired banner BEFORE publishing new title/artist strings so the UI
    // thread never pairs the new track's title with a previous track's banner.
    if active_banner.is_none() {
        rings.banner_expiry_ms.store(0, Ordering::Release);
    }

    let max_payload = FIELD_BUF_BYTES - 1;
    let formatted_station = format_hud_field_bounded(&clean_station, cjk_supported, max_payload);
    let formatted_title = format_hud_field_bounded(&clean_title, cjk_supported, max_payload);
    let formatted_artist = format_hud_field_bounded(&clean_artist, cjk_supported, max_payload);

    rings.station.write_str(&formatted_station);
    rings.title.write_str(&formatted_title);
    rings.artist_plain.write_str(&formatted_artist);

    if let Some((clean_tag, expiry_ms)) = active_banner {
        let with_banner =
            format_artist_with_banner(&clean_artist, Some((&clean_tag, expiry_ms)), now_ms);
        let formatted_banner = format_hud_field_bounded(&with_banner, cjk_supported, max_payload);
        rings.artist_banner.write_str(&formatted_banner);
        rings.banner_expiry_ms.store(expiry_ms, Ordering::Release);
    }

    rings.display_gen.fetch_add(1, Ordering::Release);
    SLOT_HASHES[slot].ready.store(true, Ordering::Release);
}

fn reset_hud_state() {
    let system_cjk = detect_system_cjk_support();
    let mut guard = lock_writer_state();
    guard.cjk_supported = system_cjk;
    guard.slots = [None, None];
    drop(guard);
    {
        let mut stage = lock_cover_stage_state();
        stage.covers = [None, None];
    }
    {
        let mut gpu = lock_cover_gpu_state();
        gpu.textures = [(0, 0); MAX_CUSTOM_SLOTS];
    }
    COVER_BRIDGE_READY.store(false, Ordering::Release);
    COVER_TTDB_LOADER_READY.store(false, Ordering::Release);
    ACTIVE_CUSTOM_SLOT.store(NO_ACTIVE_SLOT, Ordering::Release);
    STATION_UI_NAME_FIELD.store(StationUiNameField::None as u8, Ordering::Release);
    STATION_UI_MODAL_FIELD04.store(0, Ordering::Release);
    STATION_UI_MODAL_FIELD08_LO.store(0, Ordering::Release);
    STATION_UI_MODAL_FIELD08_HI.store(0, Ordering::Release);
    RESOLVE_OVERRIDE_HITS.store(0, Ordering::Release);
    CTEXT_OVERRIDE_HITS.store(0, Ordering::Release);
    TRACK_HASH_OVERRIDE_HITS.store(0, Ordering::Release);
    TRACK_INNER_OVERRIDE_HITS.store(0, Ordering::Release);
    STATION_UI_INFO_HITS.store(0, Ordering::Release);
    STATION_TEXT_OVERRIDE_HITS.store(0, Ordering::Release);
    COVER_LOOKUP_HITS.store(0, Ordering::Release);
    COVER_LOADER_START_HITS.store(0, Ordering::Release);
    COVER_LOADER_READY_HITS.store(0, Ordering::Release);
    COVER_DIM_HITS.store(0, Ordering::Release);
    COVER_RESOLVE_HITS.store(0, Ordering::Release);
    COVER_UPLOAD_COUNT.store(0, Ordering::Release);
    for idx in 0..MAX_CUSTOM_SLOTS {
        SLOT_TRACK_PTRS[idx].store(0, Ordering::Release);
        SLOT_HASHES[idx].ready.store(false, Ordering::Release);
        SLOT_HASHES[idx].station.store(0, Ordering::Release);
        SLOT_HASHES[idx].title.store(0, Ordering::Release);
        SLOT_HASHES[idx].artist.store(0, Ordering::Release);
        SLOT_RINGS[idx].banner_expiry_ms.store(0, Ordering::Release);
        SLOT_RINGS[idx].display_gen.store(0, Ordering::Release);
        SLOT_RINGS[idx].cover_gen.store(0, Ordering::Release);
        SLOT_RINGS[idx].cover_dims.store(0, Ordering::Release);
    }
}

fn teardown_hud_hooks(targets: &[usize]) {
    HUD_HOOK_ACTIVE.store(false, Ordering::Release);
    COVER_BRIDGE_READY.store(false, Ordering::Release);
    COVER_TTDB_LOADER_READY.store(false, Ordering::Release);

    for &addr in targets {
        unsafe {
            let _ = MinHook::disable_hook(addr as *mut c_void);
        }
    }

    for _ in 0..1000 {
        if HUD_DETOUR_IN_FLIGHT.load(Ordering::Acquire) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    for _ in 0..100 {
        if HUD_DETOUR_IN_FLIGHT.load(Ordering::Acquire) == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }

    if HUD_DETOUR_IN_FLIGHT.load(Ordering::Acquire) == 0 {
        release_all_cached_cover_textures();
        for &addr in targets {
            unsafe {
                let _ = MinHook::remove_hook(addr as *mut c_void);
            }
        }
        ORIG_LOCALISED_STRING_GET.store(0, Ordering::Release);
        ORIG_LOCALISED_STRING_RESOLVE.store(0, Ordering::Release);
        ORIG_CTEXT_GET_BY_HASH.store(0, Ordering::Release);
        ORIG_GET_TRACK_TITLE_HASH.store(0, Ordering::Release);
        ORIG_GET_TRACK_ARTIST_HASH.store(0, Ordering::Release);
        ORIG_TRACK_TITLE_HASH_INNER.store(0, Ordering::Release);
        ORIG_TRACK_ARTIST_HASH_INNER.store(0, Ordering::Release);
        ORIG_GET_STATION_UI_INFO.store(0, Ordering::Release);
        ORIG_RESOLVE_TTDB_TEXTURE.store(0, Ordering::Release);
        ORIG_DOES_TTDB_EXIST.store(0, Ordering::Release);
        ORIG_UI_TTDB_START_LOAD.store(0, Ordering::Release);
        ORIG_UI_TTDB_POLL_LOAD.store(0, Ordering::Release);
        ORIG_UI_TTDB_RELEASE.store(0, Ordering::Release);
        ORIG_GET_TTDB_DIMENSIONS.store(0, Ordering::Release);
        ORIG_TTDB_LOOKUP.store(0, Ordering::Release);
        FN_WRAP_GRC_TEXTURE_FOR_SCALEFORM.store(0, Ordering::Release);
        FN_INIT_GRC_TEXTURE_DESC.store(0, Ordering::Release);
        FN_CREATE_GRC_TEXTURE.store(0, Ordering::Release);
        FN_DEFERRED_RELEASE_GRC_TEXTURE.store(0, Ordering::Release);
        reset_hud_state();
        HUD_HOOK_INSTALLED.store(false, Ordering::Release);
    }
}

#[inline]
fn current_station_sentinel_hash(slot: usize) -> u32 {
    let gen = SLOT_RINGS[slot].display_gen.load(Ordering::Acquire) & 0xFF;
    CUSTOM_STATION_HASHES[slot] | gen
}

#[inline]
fn current_title_sentinel_hash(slot: usize) -> u32 {
    let base = SLOT_HASHES[slot].title.load(Ordering::Acquire);
    if base == 0 {
        return 0;
    }
    if (base & 0xFFFF_FF00) == CUSTOM_TITLE_HASHES[slot] {
        let gen = SLOT_RINGS[slot].display_gen.load(Ordering::Acquire) & 0xFF;
        base | gen
    } else {
        base
    }
}

#[inline]
fn current_artist_sentinel_hash(slot: usize) -> u32 {
    let base = SLOT_HASHES[slot].artist.load(Ordering::Acquire);
    if base == 0 {
        return 0;
    }
    if (base & 0xFFFF_FF00) == CUSTOM_ARTIST_HASHES[slot] {
        let rings = &SLOT_RINGS[slot];
        let gen = rings.display_gen.load(Ordering::Acquire) & 0xFF;
        let expiry = rings.banner_expiry_ms.load(Ordering::Acquire);
        let banner_active = expiry != 0 && monotonic_now_ms() <= expiry;
        if banner_active {
            (base + 0x100) | gen
        } else {
            base | gen
        }
    } else {
        base
    }
}

#[inline]
fn lookup_override_cstr(hash: u32) -> Option<*const c_char> {
    for (slot, hashes) in SLOT_HASHES.iter().enumerate() {
        if !hashes.ready.load(Ordering::Acquire) {
            continue;
        }
        let bound_station = hashes.station.load(Ordering::Acquire);
        if (bound_station != 0 && bound_station == hash)
            || (hash & 0xFFFF_FF00) == CUSTOM_STATION_HASHES[slot]
            || hash == CUSTOM_STATION_KEY_HASHES[slot]
        {
            STATION_TEXT_OVERRIDE_HITS.fetch_add(1, Ordering::Relaxed);
            return Some(SLOT_RINGS[slot].station.current_ptr());
        }
        let bound_title = hashes.title.load(Ordering::Acquire);
        if bound_title != 0
            && (bound_title == hash
                || ((bound_title & 0xFFFF_FF00) == CUSTOM_TITLE_HASHES[slot]
                    && (hash & 0xFFFF_FF00) == CUSTOM_TITLE_HASHES[slot]))
        {
            return Some(SLOT_RINGS[slot].title.current_ptr());
        }
        let bound_artist = hashes.artist.load(Ordering::Acquire);
        if bound_artist != 0 {
            let is_sentinel_family = (bound_artist & 0xFFFF_FF00) == CUSTOM_ARTIST_HASHES[slot];
            let matches_artist = bound_artist == hash
                || (is_sentinel_family
                    && ((hash & 0xFFFF_FF00) == CUSTOM_ARTIST_HASHES[slot]
                        || (hash & 0xFFFF_FF00) == (CUSTOM_ARTIST_HASHES[slot] + 0x100)));
            if matches_artist {
                let rings = &SLOT_RINGS[slot];
                let expiry = rings.banner_expiry_ms.load(Ordering::Acquire);
                if expiry != 0 && monotonic_now_ms() <= expiry {
                    return Some(rings.artist_banner.current_ptr());
                }
                return Some(rings.artist_plain.current_ptr());
            }
        }
    }
    None
}

#[inline]
fn find_slot_by_track_ptr(track: *const c_void) -> Option<usize> {
    let addr = track as usize;
    if addr < 0x1_0000 {
        return None;
    }
    for (slot, cell) in SLOT_TRACK_PTRS.iter().enumerate() {
        if cell.load(Ordering::Acquire) == addr && SLOT_HASHES[slot].ready.load(Ordering::Acquire) {
            return Some(slot);
        }
    }
    None
}

#[inline]
fn fallback_empty_or_null(return_empty_if_missing: u8) -> *const c_char {
    if return_empty_if_missing != 0 {
        c"".as_ptr()
    } else {
        core::ptr::null()
    }
}

unsafe extern "C" fn detour_localised_string_get(
    this: *mut u8,
    return_empty_if_missing: u8,
) -> *const c_char {
    let _in_flight = DetourInFlightGuard::enter();

    if (this as usize) < 0x1_0000 {
        return fallback_empty_or_null(return_empty_if_missing);
    }

    if HUD_HOOK_ACTIVE.load(Ordering::Acquire) {
        // SAFETY: `fwLocalisedString::GetString` receives a valid `fwLocalisedString*` (`>= 0x30` bytes).
        // Zero OS syscalls (`VirtualQuery`), zero mutex locks, zero heap allocations on UI thread.
        let flags = unsafe { core::ptr::read_unaligned(this.add(LOCALISED_STRING_FLAGS_OFFSET)) };
        if (flags & 1) == 0 {
            let hash = unsafe {
                core::ptr::read_unaligned(this.add(LOCALISED_STRING_HASH_OFFSET) as *const u32)
            };
            if hash != 0 {
                if let Some(ptr) = lookup_override_cstr(hash) {
                    return ptr;
                }
            }
        }
    }

    let orig_addr = ORIG_LOCALISED_STRING_GET.load(Ordering::Acquire);
    if orig_addr == 0 {
        return fallback_empty_or_null(return_empty_if_missing);
    }
    // SAFETY: `orig_addr` is the valid MinHook trampoline for `fwLocalisedString::GetString`.
    let orig: LocalisedStringGetFn = unsafe { core::mem::transmute(orig_addr) };
    unsafe { orig(this, return_empty_if_missing) }
}

unsafe extern "C" fn detour_localised_string_resolve(this: *mut u8, fallback: *const c_char) {
    let _in_flight = DetourInFlightGuard::enter();

    if (this as usize) >= 0x1_0000 && HUD_HOOK_ACTIVE.load(Ordering::Acquire) {
        // SAFETY: `fwLocalisedString::Resolve` receives a valid `fwLocalisedString*` (`>= 0x30` bytes).
        // When `(flags & 1) == 0`, setting `flags = (flags & !0x02) | 0x04` and writing a static
        // borrowed NUL-terminated UTF-8 pointer to `[this + 0x10]` matches RAGE's native GXT2 fast path.
        let flags = unsafe { core::ptr::read_unaligned(this.add(LOCALISED_STRING_FLAGS_OFFSET)) };
        if (flags & 1) == 0 {
            let hash = unsafe {
                core::ptr::read_unaligned(this.add(LOCALISED_STRING_HASH_OFFSET) as *const u32)
            };
            if hash != 0 {
                if let Some(ptr) = lookup_override_cstr(hash) {
                    RESOLVE_OVERRIDE_HITS.fetch_add(1, Ordering::Relaxed);
                    unsafe {
                        core::ptr::write_unaligned(
                            this.add(LOCALISED_STRING_FLAGS_OFFSET),
                            (flags & !0x02) | 0x04,
                        );
                        core::ptr::write_unaligned(
                            this.add(LOCALISED_STRING_PTR_OFFSET) as *mut *const c_char,
                            ptr,
                        );
                    }
                    return;
                }
            }
        }
    }

    let orig_addr = ORIG_LOCALISED_STRING_RESOLVE.load(Ordering::Acquire);
    if orig_addr == 0 {
        return;
    }
    // SAFETY: `orig_addr` is the valid MinHook trampoline for `fwLocalisedString::Resolve`.
    let orig: LocalisedStringResolveFn = unsafe { core::mem::transmute(orig_addr) };
    unsafe { orig(this, fallback) }
}

unsafe extern "C" fn detour_ctext_get_by_hash(
    slot_key: *mut u64,
    hash: u32,
    raw_flag: u8,
) -> *const c_char {
    let _in_flight = DetourInFlightGuard::enter();

    if hash != 0 && HUD_HOOK_ACTIVE.load(Ordering::Acquire) {
        if let Some(ptr) = lookup_override_cstr(hash) {
            CTEXT_OVERRIDE_HITS.fetch_add(1, Ordering::Relaxed);
            return ptr;
        }
    }

    let orig_addr = ORIG_CTEXT_GET_BY_HASH.load(Ordering::Acquire);
    if orig_addr == 0 {
        return core::ptr::null();
    }
    // SAFETY: `orig_addr` is the valid MinHook trampoline for `CText_GetByHash`.
    let orig: CTextGetByHashFn = unsafe { core::mem::transmute(orig_addr) };
    unsafe { orig(slot_key, hash, raw_flag) }
}

unsafe extern "C" fn detour_track_title_hash_inner(out_hash: *mut u32, track: *const c_void) {
    let _in_flight = DetourInFlightGuard::enter();

    if (out_hash as usize) >= 0x1_0000 && HUD_HOOK_ACTIVE.load(Ordering::Acquire) {
        if let Some(slot) = find_slot_by_track_ptr(track) {
            let sentinel = current_title_sentinel_hash(slot);
            if sentinel != 0 {
                TRACK_INNER_OVERRIDE_HITS.fetch_add(1, Ordering::Relaxed);
                unsafe {
                    core::ptr::write_unaligned(out_hash, sentinel);
                }
                return;
            }
        }
    }

    let orig_addr = ORIG_TRACK_TITLE_HASH_INNER.load(Ordering::Acquire);
    if orig_addr == 0 {
        return;
    }
    // SAFETY: `orig_addr` is the valid MinHook trampoline for `GetTrackTitleHashFromTrack`.
    let orig: TrackHashInnerFn = unsafe { core::mem::transmute(orig_addr) };
    unsafe { orig(out_hash, track) }
}

unsafe extern "C" fn detour_track_artist_hash_inner(out_hash: *mut u32, track: *const c_void) {
    let _in_flight = DetourInFlightGuard::enter();

    if (out_hash as usize) >= 0x1_0000 && HUD_HOOK_ACTIVE.load(Ordering::Acquire) {
        if let Some(slot) = find_slot_by_track_ptr(track) {
            let sentinel = current_artist_sentinel_hash(slot);
            if sentinel != 0 {
                TRACK_INNER_OVERRIDE_HITS.fetch_add(1, Ordering::Relaxed);
                unsafe {
                    core::ptr::write_unaligned(out_hash, sentinel);
                }
                return;
            }
        }
    }

    let orig_addr = ORIG_TRACK_ARTIST_HASH_INNER.load(Ordering::Acquire);
    if orig_addr == 0 {
        return;
    }
    // SAFETY: `orig_addr` is the valid MinHook trampoline for `GetTrackArtistHashFromTrack`.
    let orig: TrackHashInnerFn = unsafe { core::mem::transmute(orig_addr) };
    unsafe { orig(out_hash, track) }
}

unsafe extern "C" fn detour_get_track_title_hash(handle: *const c_void) -> u32 {
    let _in_flight = DetourInFlightGuard::enter();

    let orig_addr = ORIG_GET_TRACK_TITLE_HASH.load(Ordering::Acquire);
    let orig_hash = if orig_addr != 0 {
        // SAFETY: `orig_addr` is the valid MinHook trampoline for `GetRadioTrackTitleHash`.
        let orig: GetTrackHashFn = unsafe { core::mem::transmute(orig_addr) };
        unsafe { orig(handle) }
    } else {
        0
    };

    if orig_hash == 0 && HUD_HOOK_ACTIVE.load(Ordering::Acquire) {
        let slot = ACTIVE_CUSTOM_SLOT.load(Ordering::Acquire);
        if slot < MAX_CUSTOM_SLOTS && SLOT_HASHES[slot].ready.load(Ordering::Acquire) {
            let sentinel = current_title_sentinel_hash(slot);
            if sentinel != 0 {
                TRACK_HASH_OVERRIDE_HITS.fetch_add(1, Ordering::Relaxed);
                return sentinel;
            }
        }
    }

    orig_hash
}

unsafe extern "C" fn detour_get_track_artist_hash(handle: *const c_void) -> u32 {
    let _in_flight = DetourInFlightGuard::enter();

    let orig_addr = ORIG_GET_TRACK_ARTIST_HASH.load(Ordering::Acquire);
    let orig_hash = if orig_addr != 0 {
        // SAFETY: `orig_addr` is the valid MinHook trampoline for `GetRadioTrackArtistHash`.
        let orig: GetTrackHashFn = unsafe { core::mem::transmute(orig_addr) };
        unsafe { orig(handle) }
    } else {
        0
    };

    if orig_hash == 0 && HUD_HOOK_ACTIVE.load(Ordering::Acquire) {
        let slot = ACTIVE_CUSTOM_SLOT.load(Ordering::Acquire);
        if slot < MAX_CUSTOM_SLOTS && SLOT_HASHES[slot].ready.load(Ordering::Acquire) {
            let sentinel = current_artist_sentinel_hash(slot);
            if sentinel != 0 {
                TRACK_HASH_OVERRIDE_HITS.fetch_add(1, Ordering::Relaxed);
                return sentinel;
            }
        }
    }

    orig_hash
}

fn read_utf8_cstr_bounded(ptr: usize, max_len: usize) -> Option<String> {
    if ptr < 0x1_0000 {
        return None;
    }
    let mut buf = Vec::with_capacity(max_len.min(96));
    for idx in 0..max_len {
        let addr = ptr.checked_add(idx)?;
        let byte = read_copy::<u8>(addr)?;
        if byte == 0 {
            break;
        }
        buf.push(byte);
    }
    if buf.is_empty() {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn read_optional_ascii_cstr(val: u64) -> Option<String> {
    let ptr = usize::try_from(val).ok()?;
    let text = read_utf8_cstr_bounded(ptr, 64)?;
    if text.len() >= 2 && text.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        Some(text)
    } else {
        None
    }
}

fn lookup_locked_gxt_text(lookup_addr: usize, hash: u32) -> Option<String> {
    if lookup_addr < 0x1_0000 || hash == 0 {
        return None;
    }
    // SAFETY: `lookup_addr` is verified against `SIG_GET_TEXT_BY_HASH_LOCKED` (`0x010FBF80`),
    // which acquires the global GXT2 mutex internally, calls `CText_GetByHash(slot_key, hash, 0)`,
    // and returns `NULL` when absent.
    let lookup_fn: GetTextByHashLockedFn = unsafe { core::mem::transmute(lookup_addr) };
    let ptr = unsafe { lookup_fn(hash, 0) } as usize;
    read_utf8_cstr_bounded(ptr, 96)
}

fn dominant_shared_u32(values: impl Iterator<Item = u32>, total: usize) -> u32 {
    if total < 2 {
        return 0;
    }
    let mut counts: BTreeMap<u32, usize> = BTreeMap::new();
    for val in values {
        if val != 0 && val != STATION_UI_NOT_FOUND_SENTINEL {
            *counts.entry(val).or_insert(0) += 1;
        }
    }
    counts
        .into_iter()
        .max_by_key(|&(_, cnt)| cnt)
        .filter(|&(_, cnt)| cnt >= 2 && cnt * 2 >= total)
        .map_or(0, |(val, _)| val)
}

/// Pure, testable analyzer for native stock `StationUiEntry` rows that classifies which field
/// holds the big-font station display-name label/hash and extracts shared modal defaults.
pub fn probe_station_ui_entries_with<F, G>(
    entries: &[StationUiEntry],
    mut lookup_text: F,
    mut read_cstr: G,
) -> StationUiProbeReport
where
    F: FnMut(u32) -> Option<String>,
    G: FnMut(u64) -> Option<String>,
{
    let mut rows = Vec::with_capacity(entries.len());
    let mut hits_00 = 0usize;
    let mut hits_04 = 0usize;
    let mut hits_08_lo = 0usize;
    let mut hits_08_hi = 0usize;
    let mut hits_08_cstr_key = 0usize;
    let mut hits_08_cstr_raw = 0usize;
    let mut hits_10 = 0usize;

    for &entry in entries {
        let field_00_text = lookup_text(entry.station_hash);
        let field_04_text = lookup_text(entry.field_04);
        let field_08_cstr = read_cstr(entry.field_08);
        let field_08_cstr_text = field_08_cstr
            .as_deref()
            .and_then(|key| lookup_text(joaat_lower(key)));
        let (field_08_lo_text, field_08_hi_text) = if field_08_cstr.is_none() {
            (
                lookup_text(entry.field_08 as u32),
                lookup_text((entry.field_08 >> 32) as u32),
            )
        } else {
            (None, None)
        };
        let field_10_text = lookup_text(entry.field_10);

        if field_00_text.is_some() {
            hits_00 += 1;
        }
        if field_04_text.is_some() {
            hits_04 += 1;
        }
        if field_08_lo_text.is_some() {
            hits_08_lo += 1;
        }
        if field_08_hi_text.is_some() {
            hits_08_hi += 1;
        }
        if field_08_cstr_text.is_some() {
            hits_08_cstr_key += 1;
        } else if field_08_cstr.is_some() {
            hits_08_cstr_raw += 1;
        }
        if field_10_text.is_some() {
            hits_10 += 1;
        }

        rows.push(StationUiEntryProbe {
            entry,
            field_00_text,
            field_04_text,
            field_08_cstr,
            field_08_cstr_text,
            field_08_lo_text,
            field_08_hi_text,
            field_10_text,
        });
    }

    let min_hits = (entries.len() / 2).max(1);
    // Ordered lowest-to-highest tie-break priority because `Iterator::max_by_key` returns the last maximum.
    let gxt_candidates = [
        (StationUiNameField::Field00, hits_00),
        (StationUiNameField::Field08CstrKey, hits_08_cstr_key),
        (StationUiNameField::Field08Hi, hits_08_hi),
        (StationUiNameField::Field08Lo, hits_08_lo),
        (StationUiNameField::Field10, hits_10),
        (StationUiNameField::Field04, hits_04),
    ];

    let detected_name_field = if entries.is_empty() {
        StationUiNameField::None
    } else if let Some((field, count)) = gxt_candidates.into_iter().max_by_key(|&(_, cnt)| cnt) {
        if count >= min_hits {
            field
        } else if hits_08_cstr_raw >= min_hits {
            StationUiNameField::Field08CstrRaw
        } else {
            StationUiNameField::None
        }
    } else {
        StationUiNameField::None
    };

    let modal_field_04 = dominant_shared_u32(entries.iter().map(|e| e.field_04), entries.len());
    let modal_field_08_lo =
        dominant_shared_u32(entries.iter().map(|e| e.field_08 as u32), entries.len());
    let modal_field_08_hi = dominant_shared_u32(
        entries.iter().map(|e| (e.field_08 >> 32) as u32),
        entries.len(),
    );

    StationUiProbeReport {
        detected_name_field,
        modal_field_04,
        modal_field_08_lo,
        modal_field_08_hi,
        rows,
    }
}

#[inline]
fn find_slot_by_station_hash(station_hash: u32) -> Option<usize> {
    if station_hash == 0 {
        return None;
    }
    for (slot, hashes) in SLOT_HASHES.iter().enumerate() {
        if hashes.ready.load(Ordering::Acquire)
            && hashes.station.load(Ordering::Acquire) == station_hash
        {
            return Some(slot);
        }
    }
    None
}

unsafe extern "C" fn detour_get_station_ui_info(station_hash: u32, out_info: *mut u8) {
    let _in_flight = DetourInFlightGuard::enter();

    let orig_addr = ORIG_GET_STATION_UI_INFO.load(Ordering::Acquire);
    if orig_addr != 0 {
        // SAFETY: `orig_addr` is the valid MinHook trampoline for `GetStationUiInfo`.
        let orig: GetStationUiInfoFn = unsafe { core::mem::transmute(orig_addr) };
        unsafe { orig(station_hash, out_info) };
    }

    if (out_info as usize) < 0x1_0000 || !HUD_HOOK_ACTIVE.load(Ordering::Acquire) {
        return;
    }

    let Some(slot) = find_slot_by_station_hash(station_hash) else {
        return;
    };

    STATION_UI_INFO_HITS.fetch_add(1, Ordering::Relaxed);
    let mode = StationUiNameField::from_u8(STATION_UI_NAME_FIELD.load(Ordering::Acquire));
    let modal_f04 = STATION_UI_MODAL_FIELD04.load(Ordering::Acquire);

    // SAFETY: `GetStationUiInfo` writes only offsets +0x00, +0x04, +0x08 (u64), and +0x10 (u32).
    // Never touch +0x14 because the caller's output struct is 20 bytes (`0x14`) in `0x02462970`.
    unsafe {
        match mode {
            StationUiNameField::Field04 => {
                core::ptr::write_unaligned(out_info as *mut u32, station_hash);
                core::ptr::write_unaligned(
                    out_info.add(0x04) as *mut u32,
                    current_station_sentinel_hash(slot),
                );
                if COVER_BRIDGE_READY.load(Ordering::Acquire) {
                    let cover_gen = SLOT_RINGS[slot].cover_gen.load(Ordering::Acquire);
                    if let Some(cover_hash) = custom_cover_ttdb_hash(slot, cover_gen) {
                        core::ptr::write_unaligned(out_info.add(0x08) as *mut u64, cover_hash);
                        core::ptr::write_unaligned(out_info.add(0x10) as *mut u32, 0u32);
                    }
                }
            }
            StationUiNameField::Field10 => {
                core::ptr::write_unaligned(out_info as *mut u32, station_hash);
                if core::ptr::read_unaligned(out_info.add(0x04) as *const u32)
                    == STATION_UI_NOT_FOUND_SENTINEL
                {
                    core::ptr::write_unaligned(out_info.add(0x04) as *mut u32, modal_f04);
                }
                core::ptr::write_unaligned(
                    out_info.add(0x10) as *mut u32,
                    current_station_sentinel_hash(slot),
                );
            }
            StationUiNameField::Field08Lo => {
                core::ptr::write_unaligned(out_info as *mut u32, station_hash);
                if core::ptr::read_unaligned(out_info.add(0x04) as *const u32)
                    == STATION_UI_NOT_FOUND_SENTINEL
                {
                    core::ptr::write_unaligned(out_info.add(0x04) as *mut u32, modal_f04);
                }
                let hi = STATION_UI_MODAL_FIELD08_HI.load(Ordering::Acquire) as u64;
                let packed = (current_station_sentinel_hash(slot) as u64) | (hi << 32);
                core::ptr::write_unaligned(out_info.add(0x08) as *mut u64, packed);
            }
            StationUiNameField::Field08Hi => {
                core::ptr::write_unaligned(out_info as *mut u32, station_hash);
                if core::ptr::read_unaligned(out_info.add(0x04) as *const u32)
                    == STATION_UI_NOT_FOUND_SENTINEL
                {
                    core::ptr::write_unaligned(out_info.add(0x04) as *mut u32, modal_f04);
                }
                let lo = STATION_UI_MODAL_FIELD08_LO.load(Ordering::Acquire) as u64;
                let packed = lo | ((current_station_sentinel_hash(slot) as u64) << 32);
                core::ptr::write_unaligned(out_info.add(0x08) as *mut u64, packed);
            }
            StationUiNameField::Field08CstrKey => {
                core::ptr::write_unaligned(out_info as *mut u32, station_hash);
                if core::ptr::read_unaligned(out_info.add(0x04) as *const u32)
                    == STATION_UI_NOT_FOUND_SENTINEL
                {
                    core::ptr::write_unaligned(out_info.add(0x04) as *mut u32, modal_f04);
                }
                let key_ptr = CUSTOM_STATION_KEYS[slot].as_ptr() as usize as u64;
                core::ptr::write_unaligned(out_info.add(0x08) as *mut u64, key_ptr);
            }
            StationUiNameField::Field08CstrRaw => {
                core::ptr::write_unaligned(out_info as *mut u32, station_hash);
                if core::ptr::read_unaligned(out_info.add(0x04) as *const u32)
                    == STATION_UI_NOT_FOUND_SENTINEL
                {
                    core::ptr::write_unaligned(out_info.add(0x04) as *mut u32, modal_f04);
                }
                let str_ptr = SLOT_RINGS[slot].station.current_ptr() as usize as u64;
                core::ptr::write_unaligned(out_info.add(0x08) as *mut u64, str_ptr);
            }
            StationUiNameField::Field00 => {
                core::ptr::write_unaligned(out_info as *mut u32, station_hash);
                if modal_f04 != 0
                    && core::ptr::read_unaligned(out_info.add(0x04) as *const u32)
                        == STATION_UI_NOT_FOUND_SENTINEL
                {
                    core::ptr::write_unaligned(out_info.add(0x04) as *mut u32, modal_f04);
                }
            }
            StationUiNameField::None => {}
        }
    }
}

fn ensure_slot_cover_texture(slot: usize) -> Option<*mut c_void> {
    if slot >= MAX_CUSTOM_SLOTS || !SLOT_HASHES[slot].ready.load(Ordering::Acquire) {
        return None;
    }
    let init_desc_addr = FN_INIT_GRC_TEXTURE_DESC.load(Ordering::Acquire);
    let create_tex_addr = FN_CREATE_GRC_TEXTURE.load(Ordering::Acquire);
    if init_desc_addr < 0x1_0000 || create_tex_addr < 0x1_0000 {
        return None;
    }

    let mut gpu = lock_cover_gpu_state();
    let desired_gen = SLOT_RINGS[slot].cover_gen.load(Ordering::Acquire);
    if desired_gen == 0 {
        return None;
    }
    let (cached_ptr, cached_gen) = gpu.textures[slot];
    if cached_ptr >= 0x1_0000 && cached_gen == desired_gen {
        return Some(cached_ptr as *mut c_void);
    }

    // Snapshot staged RGBA pixels outside `CreateGrcTexture` so `upload_slot_cover` never blocks on GPU upload.
    let staged = {
        let stage = lock_cover_stage_state();
        stage.covers[slot].clone()
    };
    let Some(cover) = staged else {
        return (cached_ptr >= 0x1_0000).then_some(cached_ptr as *mut c_void);
    };
    let expected_len = (cover.width as usize)
        .checked_mul(cover.height as usize)
        .and_then(|px| px.checked_mul(4))?;
    if cover.width == 0 || cover.height == 0 || cover.rgba.len() != expected_len {
        return (cached_ptr >= 0x1_0000).then_some(cached_ptr as *mut c_void);
    }

    let mut desc = [0u8; 16];
    // SAFETY: `init_desc_addr` is verified against `SIG_INIT_GRC_TEXTURE_DESC` (`0x0501F4A0`),
    // a pure leaf initializer writing the 14-byte `grcTextureDesc` into `desc`.
    let init_desc: InitGrcTextureDescFn = unsafe { core::mem::transmute(init_desc_addr) };
    unsafe {
        init_desc(
            &mut desc,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            cover.width,
            cover.height,
            1,    // mip_levels
            0,    // msaa / samples
            0xFF, // default swizzle/flag byte
            1,    // depth / array size
            1,    // 2D texture type
        );
    }

    let data_params = GrcTextureDataParams {
        linear_pixels: cover.rgba.as_ptr(),
        linear_size: cover.rgba.len() as u64,
        tiled_pixels: core::ptr::null(),
        tiled_size: 0,
        flags_u32: 0,
        flag_u8: 0,
        _pad: [0; 3],
    };
    let zero16 = [0u8; 16];

    // SAFETY: `create_tex_addr` is verified against `SIG_CREATE_GRC_TEXTURE` (`0x0034BEB0`).
    // Passing `is_pre_tiled = 0`, `mem_usage = 2`, `bind_flags = 8` (SRV), and `linear_pixels`
    // matches `0x019F545A` so RAGE 9 allocates GPU memory, tiles pixels synchronously, creates
    // the D3D12 SRV descriptor, and returns a `grcTexture*` with initial refcount `1`.
    let create_tex: CreateGrcTextureFn = unsafe { core::mem::transmute(create_tex_addr) };
    let new_tex = unsafe {
        create_tex(
            core::ptr::null(),
            &desc,
            0,
            2,
            &data_params,
            8,
            0,
            &zero16,
            core::ptr::null(),
            core::ptr::null_mut(),
        )
    };
    let new_ptr = new_tex as usize;
    if new_ptr < 0x1_0000 {
        return (cached_ptr >= 0x1_0000).then_some(cached_ptr as *mut c_void);
    }

    gpu.textures[slot] = (new_ptr, desired_gen);
    COVER_UPLOAD_COUNT.fetch_add(1, Ordering::Relaxed);
    drop(gpu);

    if cached_ptr >= 0x1_0000 && cached_ptr != new_ptr {
        deferred_release_grc_texture(cached_ptr);
    }

    Some(new_tex)
}

#[inline]
fn custom_cover_hash_ready(hash: u64) -> Option<usize> {
    let slot = custom_slot_from_cover_hash(hash)?;
    if SLOT_HASHES[slot].ready.load(Ordering::Acquire)
        && SLOT_RINGS[slot].cover_gen.load(Ordering::Acquire) > 0
    {
        Some(slot)
    } else {
        None
    }
}

unsafe extern "C" fn detour_does_ttdb_exist(hash: u64) -> u8 {
    let _in_flight = DetourInFlightGuard::enter();

    if HUD_HOOK_ACTIVE.load(Ordering::Acquire)
        && COVER_BRIDGE_READY.load(Ordering::Acquire)
        && custom_cover_hash_ready(hash).is_some()
    {
        return 1;
    }

    let orig_addr = ORIG_DOES_TTDB_EXIST.load(Ordering::Acquire);
    if orig_addr == 0 {
        return 0;
    }
    // SAFETY: `orig_addr` is the valid MinHook trampoline for `DoesTtdbTextureExist`.
    let orig: DoesTtdbExistFn = unsafe { core::mem::transmute(orig_addr) };
    unsafe { orig(hash) }
}

unsafe extern "C" fn detour_ui_ttdb_start_load(req: *mut u8) {
    let _in_flight = DetourInFlightGuard::enter();

    if (req as usize) >= 0x1_0000
        && HUD_HOOK_ACTIVE.load(Ordering::Acquire)
        && COVER_BRIDGE_READY.load(Ordering::Acquire)
    {
        // SAFETY: `uiTtdbTextureRequest` stores the 64-bit TTDB hash at `+0x18` and its
        // streaming state (`1 = LOADING`) at `+0x10`; caller `0x14196992D` checks `state == 1`
        // before immediately invoking `PollLoad` (`vtable[+0x20]`).
        let hash =
            unsafe { core::ptr::read_unaligned(req.add(UI_TTDB_REQ_HASH_OFFSET) as *const u64) };
        if custom_cover_hash_ready(hash).is_some() {
            unsafe {
                core::ptr::write_unaligned(
                    req.add(UI_TTDB_REQ_STATE_OFFSET) as *mut u32,
                    UI_TTDB_REQ_STATE_LOADING,
                );
            }
            COVER_LOADER_START_HITS.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }

    let orig_addr = ORIG_UI_TTDB_START_LOAD.load(Ordering::Acquire);
    if orig_addr == 0 {
        return;
    }
    // SAFETY: `orig_addr` is the valid MinHook trampoline for `uiTtdbTextureRequest::StartLoad`.
    let orig: UiTtdbReqFn = unsafe { core::mem::transmute(orig_addr) };
    unsafe { orig(req) }
}

unsafe extern "C" fn detour_ui_ttdb_poll_load(req: *mut u8) {
    let _in_flight = DetourInFlightGuard::enter();

    if (req as usize) >= 0x1_0000
        && HUD_HOOK_ACTIVE.load(Ordering::Acquire)
        && COVER_BRIDGE_READY.load(Ordering::Acquire)
    {
        // SAFETY: `uiTtdbTextureRequest` stores the 64-bit TTDB hash at `+0x18` and its
        // streaming state (`2 = READY`) at `+0x10`.
        let hash =
            unsafe { core::ptr::read_unaligned(req.add(UI_TTDB_REQ_HASH_OFFSET) as *const u64) };
        if custom_cover_hash_ready(hash).is_some() {
            unsafe {
                core::ptr::write_unaligned(
                    req.add(UI_TTDB_REQ_STATE_OFFSET) as *mut u32,
                    UI_TTDB_REQ_STATE_READY,
                );
            }
            COVER_LOADER_READY_HITS.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }

    let orig_addr = ORIG_UI_TTDB_POLL_LOAD.load(Ordering::Acquire);
    if orig_addr == 0 {
        return;
    }
    // SAFETY: `orig_addr` is the valid MinHook trampoline for `uiTtdbTextureRequest::PollLoad`.
    let orig: UiTtdbReqFn = unsafe { core::mem::transmute(orig_addr) };
    unsafe { orig(req) }
}

unsafe extern "C" fn detour_ui_ttdb_release(req: *mut u8) {
    let _in_flight = DetourInFlightGuard::enter();

    if (req as usize) >= 0x1_0000 && HUD_HOOK_ACTIVE.load(Ordering::Acquire) {
        // SAFETY: Any synthetic custom cover hash must bypass `UnpinTtdbHash` (`0x1419E9F70`) and
        // simply reset `[req + 0x10] = 0` (`UNLOADED`).
        let hash =
            unsafe { core::ptr::read_unaligned(req.add(UI_TTDB_REQ_HASH_OFFSET) as *const u64) };
        if custom_slot_from_cover_hash(hash).is_some() {
            unsafe {
                core::ptr::write_unaligned(
                    req.add(UI_TTDB_REQ_STATE_OFFSET) as *mut u32,
                    UI_TTDB_REQ_STATE_UNLOADED,
                );
            }
            return;
        }
    }

    let orig_addr = ORIG_UI_TTDB_RELEASE.load(Ordering::Acquire);
    if orig_addr == 0 {
        return;
    }
    // SAFETY: `orig_addr` is the valid MinHook trampoline for `uiTtdbTextureRequest::Release`.
    let orig: UiTtdbReqFn = unsafe { core::mem::transmute(orig_addr) };
    unsafe { orig(req) }
}

unsafe extern "C" fn detour_get_ttdb_dimensions(out_wh: *mut [f32; 2], ttdb_hash: u64) {
    let _in_flight = DetourInFlightGuard::enter();

    if (out_wh as usize) >= 0x1_0000
        && HUD_HOOK_ACTIVE.load(Ordering::Acquire)
        && COVER_BRIDGE_READY.load(Ordering::Acquire)
    {
        if let Some(slot) = custom_cover_hash_ready(ttdb_hash) {
            let packed = SLOT_RINGS[slot].cover_dims.load(Ordering::Acquire);
            if packed != 0 {
                let width = (packed & 0xFFFF) as f32;
                let height = (packed >> 16) as f32;
                // SAFETY: `GetTtdbDimensions` receives a caller-owned `[f32; 2]` buffer in `rcx`.
                unsafe {
                    core::ptr::write_unaligned(out_wh, [width, height]);
                }
                COVER_DIM_HITS.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
    }

    let orig_addr = ORIG_GET_TTDB_DIMENSIONS.load(Ordering::Acquire);
    if orig_addr == 0 {
        if (out_wh as usize) >= 0x1_0000 {
            unsafe {
                core::ptr::write_unaligned(out_wh, [0.0, 0.0]);
            }
        }
        return;
    }
    // SAFETY: `orig_addr` is the valid MinHook trampoline for `GetTtdbDimensions`.
    let orig: GetTtdbDimensionsFn = unsafe { core::mem::transmute(orig_addr) };
    unsafe { orig(out_wh, ttdb_hash) }
}

unsafe extern "C" fn detour_ttdb_lookup(ttdb_hash: u64) -> *const c_void {
    let _in_flight = DetourInFlightGuard::enter();

    if HUD_HOOK_ACTIVE.load(Ordering::Acquire)
        && COVER_BRIDGE_READY.load(Ordering::Acquire)
        && COVER_TTDB_LOADER_READY.load(Ordering::Acquire)
        && custom_cover_hash_ready(ttdb_hash).is_some()
    {
        COVER_LOOKUP_HITS.fetch_add(1, Ordering::Relaxed);
        return (&raw const DUMMY_TTDB_ENTRY).cast::<c_void>();
    }

    let orig_addr = ORIG_TTDB_LOOKUP.load(Ordering::Acquire);
    if orig_addr == 0 {
        return core::ptr::null();
    }
    // SAFETY: `orig_addr` is the valid MinHook trampoline for `TtdbLookup`.
    let orig: TtdbLookupFn = unsafe { core::mem::transmute(orig_addr) };
    unsafe { orig(ttdb_hash) }
}

unsafe extern "C" fn detour_resolve_ttdb_texture(
    loader: *mut c_void,
    movie: *mut c_void,
    ttdb_hash: u64,
    rect: *const [f32; 4],
) -> *mut c_void {
    let _in_flight = DetourInFlightGuard::enter();

    if HUD_HOOK_ACTIVE.load(Ordering::Acquire) && COVER_BRIDGE_READY.load(Ordering::Acquire) {
        if let Some(slot) = custom_slot_from_cover_hash(ttdb_hash) {
            let wrap_addr = FN_WRAP_GRC_TEXTURE_FOR_SCALEFORM.load(Ordering::Acquire);
            if wrap_addr >= 0x1_0000
                && (loader as usize) >= 0x1_0000
                && (movie as usize) >= 0x1_0000
                && (rect as usize) >= 0x1_0000
            {
                if let Some(grc_tex) = ensure_slot_cover_texture(slot) {
                    // SAFETY: Matches `ResolveTtdbTexture` (`0x04037A60..0x04037A8B`):
                    // `tex_mgr = *(loader + 0x18)`, `movie_id = *(movie + 0x10)`, and passing
                    // `txd_slot = 0x003FFFFF` + `ttdb_hash64 = 0` routes `WrapGrcTextureForScaleform`
                    // through the plain refcounted `0x01767B70` Scaleform texture constructor
                    // (`grcTexture::AddRef`, zero TXD/TTDB streaming side-effects).
                    let tex_mgr = unsafe {
                        core::ptr::read_unaligned(
                            (loader as *const u8).add(SCALEFORM_LOADER_TEX_MGR_OFFSET)
                                as *const *mut c_void,
                        )
                    };
                    let movie_id = unsafe {
                        core::ptr::read_unaligned(
                            (movie as *const u8).add(SCALEFORM_MOVIE_ID_OFFSET) as *const u32,
                        )
                    };
                    let local_rect = unsafe { core::ptr::read_unaligned(rect) };
                    if (tex_mgr as usize) >= 0x1_0000 {
                        let wrap_fn: WrapGrcTextureForScaleformFn =
                            unsafe { core::mem::transmute(wrap_addr) };
                        let wrapped = unsafe {
                            wrap_fn(
                                tex_mgr,
                                grc_tex,
                                0,
                                movie_id,
                                INVALID_TXD_SLOT,
                                0,
                                &local_rect,
                            )
                        };
                        if !wrapped.is_null() {
                            COVER_RESOLVE_HITS.fetch_add(1, Ordering::Relaxed);
                            return wrapped;
                        }
                    }
                }
            }
            return core::ptr::null_mut();
        }
    }

    let orig_addr = ORIG_RESOLVE_TTDB_TEXTURE.load(Ordering::Acquire);
    if orig_addr == 0 {
        return core::ptr::null_mut();
    }
    // SAFETY: `orig_addr` is the valid MinHook trampoline for `ResolveTtdbTexture`.
    let orig: ResolveTtdbTextureFn = unsafe { core::mem::transmute(orig_addr) };
    unsafe { orig(loader, movie, ttdb_hash, rect) }
}
