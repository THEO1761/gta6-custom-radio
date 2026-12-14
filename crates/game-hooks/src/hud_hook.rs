//! Lock-free native `fwLocalisedString::GetString` HUD metadata, locale fallback, mode flash,
//! and bounded `256x256` cover cache hooks.

use core::cell::UnsafeCell;
use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use minhook::MinHook;
use radio_core::config::PlaybackMode;
use radio_core::cover::CoverImage;
use radio_core::metadata::TrackMeta;

pub use crate::audio_hook::HookError;
use crate::sigscan::{
    find_unique_in_spans, parse_pe64_sections, readable_spans, text_readable_spans,
    MappedGameModule, Signature,
};

const MAX_CUSTOM_SLOTS: usize = 2;
const FIELD_BUF_BYTES: usize = 256;
const RING_SLOTS: usize = 32;
const MAX_SLOT_COVER_BYTES: usize = 2 * 1024 * 1024;

const LOCALISED_STRING_HASH_OFFSET: usize = 0x28;
const LOCALISED_STRING_FLAGS_OFFSET: usize = 0x2F;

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

type LocalisedStringGetFn = unsafe extern "C" fn(*mut u8, u8) -> *const c_char;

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

/// Queries the OS UI language (`GetUserDefaultUILanguage` on Windows) to detect CJK support.
pub fn detect_system_cjk_support() -> bool {
    #[cfg(windows)]
    {
        // SAFETY: `GetUserDefaultUILanguage` takes no arguments and returns a Win32 `LANGID`.
        let lang_id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        is_cjk_lang_id(lang_id)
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
/// - `cjk_supported == true`: preserves UTF-8 CJK text verbatim while stripping NUL bytes and
///   control characters (`< 0x20`, `0x7F`, C1 controls).
/// - `cjk_supported == false`: keeps ASCII printable + basic Latin-1 characters, normalizes known
///   CJK mode tags and typographic punctuation, replaces runs of unrenderable non-Latin glyphs
///   with `?`, and falls back to `"Custom Track"` if non-empty input degrades to empty or
///   punctuation-only.
pub fn sanitize_for_locale(text: &str, cjk_supported: bool) -> String {
    if cjk_supported {
        return text.chars().filter(|&c| !is_stripped_control(c)).collect();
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

    for c in normalized.chars() {
        if is_stripped_control(c) {
            continue;
        }
        match c {
            '\u{00A0}' | '\u{3000}' => {
                out.push(' ');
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
fn is_stripped_control(c: char) -> bool {
    c == '\0' || (c as u32) < 0x20 || c == '\u{007F}' || ('\u{0080}'..='\u{009F}').contains(&c)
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
    station: Utf8RingField,
    title: Utf8RingField,
    artist_plain: Utf8RingField,
    artist_banner: Utf8RingField,
    cover_gen: AtomicU64,
}

impl SlotRingBuffers {
    const fn new() -> Self {
        Self {
            banner_expiry_ms: AtomicU64::new(0),
            station: Utf8RingField::new(),
            title: Utf8RingField::new(),
            artist_plain: Utf8RingField::new(),
            artist_banner: Utf8RingField::new(),
            cover_gen: AtomicU64::new(0),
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
    covers: [Option<CoverImage>; MAX_CUSTOM_SLOTS],
}

impl WriterState {
    const fn new() -> Self {
        Self {
            cjk_supported: true,
            slots: [None, None],
            covers: [None, None],
        }
    }
}

static HUD_HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);
static HUD_HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);
static HUD_DETOUR_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static ORIG_LOCALISED_STRING_GET: AtomicUsize = AtomicUsize::new(0);

// Hot 32-byte L1 cache-line lookup table scanned on every fwLocalisedString::GetString call.
static SLOT_HASHES: [SlotHashes; MAX_CUSTOM_SLOTS] = [const { SlotHashes::new() }; 2];
static SLOT_RINGS: [SlotRingBuffers; MAX_CUSTOM_SLOTS] = [const { SlotRingBuffers::new() }; 2];
static WRITER_STATE: Mutex<WriterState> = Mutex::new(WriterState::new());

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

/// Active RAII handle owning the installed `minhook` detour on `fwLocalisedString::GetString`.
#[derive(Debug)]
pub struct HudMetadataHook {
    target_addr: usize,
}

impl HudMetadataHook {
    /// Parses PE64 `.text` inside `[module_base, module_base + module_size)`, uniquely locates
    /// `SIG_LOCALISED_STRING_GET`, and installs a lock-free `minhook` detour on
    /// `fwLocalisedString::GetString`.
    pub fn install(module_base: usize, module_size: usize) -> Result<Self, HookError> {
        if module_base < 0x1_0000 || module_size < 0x1000 {
            return Err(HookError::SignatureMismatch(
                "invalid module base or image size".to_owned(),
            ));
        }

        let header_probe_len = module_size.min(0x1_0000);
        let header_spans = readable_spans(module_base, header_probe_len);
        let Some(&(hdr_start, hdr_len)) = header_spans.first() else {
            return Err(HookError::SignatureMismatch(
                "module header is not readable memory".to_owned(),
            ));
        };
        if hdr_start != module_base || hdr_len < 0x40 {
            return Err(HookError::SignatureMismatch(
                "module PE64 header is truncated or unreadable".to_owned(),
            ));
        }

        // SAFETY: `readable_spans` verified `[module_base, module_base + hdr_len)` is committed readable.
        let header_slice =
            unsafe { core::slice::from_raw_parts(module_base as *const u8, hdr_len) };
        let sections = parse_pe64_sections(header_slice).ok_or_else(|| {
            HookError::SignatureMismatch("invalid PE64 header or section table".to_owned())
        })?;

        let module = MappedGameModule {
            base: module_base,
            image_size: module_size,
            sections,
        };
        let spans = text_readable_spans(&module).map_err(HookError::SignatureMismatch)?;
        let matched = find_unique_in_spans(
            &spans,
            module.base,
            &SIG_LOCALISED_STRING_GET,
            "SIG_LOCALISED_STRING_GET",
        )
        .map_err(HookError::SignatureMismatch)?;

        let Some(target_addr) = module.base.checked_add(matched.rva as usize) else {
            return Err(HookError::SignatureMismatch(
                "SIG_LOCALISED_STRING_GET address overflow".to_owned(),
            ));
        };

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

        let orig_addr = match unsafe {
            MinHook::create_hook(
                target_addr as *mut c_void,
                detour_localised_string_get as *const () as *mut c_void,
            )
        } {
            Ok(ptr) => ptr as usize,
            Err(err) => {
                teardown_hud_hook(None);
                return Err(HookError::DetourFailed(format!(
                    "create_hook(fwLocalisedString::GetString) failed: {err:?}"
                )));
            }
        };

        ORIG_LOCALISED_STRING_GET.store(orig_addr, Ordering::Release);
        HUD_HOOK_ACTIVE.store(true, Ordering::Release);

        if let Err(err) = unsafe { MinHook::enable_hook(target_addr as *mut c_void) } {
            teardown_hud_hook(Some(target_addr));
            return Err(HookError::DetourFailed(format!(
                "enable_hook(fwLocalisedString::GetString) failed: {err:?}"
            )));
        }

        Ok(Self { target_addr })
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
    /// Architectural note: On Xbox Scarlett (`game_scarlett_master.exe` under Vodka/Larp D3D12X),
    /// `grcTextureScarlett` uses hardware-tiled memory and our global constraints forbid hooking
    /// DX12 `Present` or Streamline swapchains. Staging covers here with monotonic generation
    /// counters keeps the cache strictly `< 8 MB` and ready for a future safe TXD bridge.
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

        let mut guard = lock_writer_state();
        guard.covers[slot] = Some(cover.clone());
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
        let guard = lock_writer_state();
        guard
            .covers
            .iter()
            .filter_map(|c| c.as_ref().map(|img| img.rgba.len()))
            .sum()
    }
}

impl Drop for HudMetadataHook {
    fn drop(&mut self) {
        teardown_hud_hook(Some(self.target_addr));
    }
}

fn lock_writer_state() -> std::sync::MutexGuard<'static, WriterState> {
    match WRITER_STATE.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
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

    rings.station.write_str(&clean_station);
    rings.title.write_str(&clean_title);
    rings.artist_plain.write_str(&clean_artist);

    if let Some((clean_tag, expiry_ms)) = active_banner {
        let formatted =
            format_artist_with_banner(&clean_artist, Some((&clean_tag, expiry_ms)), now_ms);
        rings.artist_banner.write_str(&formatted);
        rings.banner_expiry_ms.store(expiry_ms, Ordering::Release);
    }

    SLOT_HASHES[slot].ready.store(true, Ordering::Release);
}

fn reset_hud_state() {
    let system_cjk = detect_system_cjk_support();
    let mut guard = lock_writer_state();
    guard.cjk_supported = system_cjk;
    guard.slots = [None, None];
    guard.covers = [None, None];
    for idx in 0..MAX_CUSTOM_SLOTS {
        SLOT_HASHES[idx].ready.store(false, Ordering::Release);
        SLOT_HASHES[idx].station.store(0, Ordering::Release);
        SLOT_HASHES[idx].title.store(0, Ordering::Release);
        SLOT_HASHES[idx].artist.store(0, Ordering::Release);
        SLOT_RINGS[idx].banner_expiry_ms.store(0, Ordering::Release);
        SLOT_RINGS[idx].cover_gen.store(0, Ordering::Release);
    }
}

fn teardown_hud_hook(target_addr: Option<usize>) {
    HUD_HOOK_ACTIVE.store(false, Ordering::Release);

    if let Some(addr) = target_addr {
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
        if let Some(addr) = target_addr {
            unsafe {
                let _ = MinHook::remove_hook(addr as *mut c_void);
            }
        }
        ORIG_LOCALISED_STRING_GET.store(0, Ordering::Release);
        reset_hud_state();
        HUD_HOOK_INSTALLED.store(false, Ordering::Release);
    }
}

#[inline]
fn lookup_override_cstr(hash: u32) -> Option<*const c_char> {
    for (slot, hashes) in SLOT_HASHES.iter().enumerate() {
        if !hashes.ready.load(Ordering::Acquire) {
            continue;
        }
        if hashes.station.load(Ordering::Acquire) == hash {
            return Some(SLOT_RINGS[slot].station.current_ptr());
        }
        if hashes.title.load(Ordering::Acquire) == hash {
            return Some(SLOT_RINGS[slot].title.current_ptr());
        }
        if hashes.artist.load(Ordering::Acquire) == hash {
            let rings = &SLOT_RINGS[slot];
            let expiry = rings.banner_expiry_ms.load(Ordering::Acquire);
            if expiry != 0 && monotonic_now_ms() <= expiry {
                return Some(rings.artist_banner.current_ptr());
            }
            return Some(rings.artist_plain.current_ptr());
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
