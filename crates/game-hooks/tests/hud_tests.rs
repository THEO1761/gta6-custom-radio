use core::ffi::{c_char, CStr};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

static HOOK_TEST_LOCK: Mutex<()> = Mutex::new(());

use game_hooks::audio_hook::HookError;
use game_hooks::hud_hook::{
    apply_native_latin_font_tags, custom_cover_ttdb_hash, custom_slot_from_cover_hash,
    detect_system_cjk_support, format_artist_with_banner, format_hud_field_bounded,
    is_cjk_code_page, is_cjk_lang_id, mode_banner_tag, monotonic_now_ms,
    probe_station_ui_entries_with, sanitize_for_locale, HudMetadataHook, StationUiNameField,
    StationUiProbeReport, BANNER_DURATION_MS, CUSTOM_ARTIST_HASHES, CUSTOM_COVER_HASH_BASES,
    CUSTOM_STATION_HASHES, CUSTOM_TITLE_HASHES, DXGI_FORMAT_R8G8B8A8_UNORM,
    NATIVE_LATIN_FONT_CLOSE, NATIVE_LATIN_FONT_OPEN, RELOAD_BANNER_TAG, SIG_CALL_DOES_TTDB_EXIST,
    SIG_CALL_GET_STATION_UI_INFO, SIG_CALL_GET_TRACK_ARTIST_HASH, SIG_CALL_GET_TRACK_TITLE_HASH,
    SIG_CREATE_GRC_TEXTURE, SIG_CTEXT_GET_BY_HASH, SIG_DEFERRED_RELEASE_GRC_TEXTURE,
    SIG_GET_TEXT_BY_HASH_LOCKED, SIG_GET_TTDB_DIMENSIONS, SIG_INIT_GRC_TEXTURE_DESC,
    SIG_LOCALISED_STRING_GET, SIG_LOCALISED_STRING_RESOLVE, SIG_RESOLVE_TTDB_TEXTURE,
    SIG_TTDB_LOOKUP, SIG_UI_TTDB_POLL_LOAD, SIG_UI_TTDB_RELEASE, SIG_UI_TTDB_START_LOAD,
    STATION_UI_NOT_FOUND_SENTINEL,
};
use game_hooks::sigscan::{count_matches, parse_pe64_sections, scan_bytes};
use game_hooks::stations::StationUiEntry;
use game_hooks::stock_skip::joaat_lower;
use radio_core::config::{PlaybackMode, StationConfig};
use radio_core::cover::{load_or_generate_cover, CoverImage, COVER_SIZE};
use radio_core::metadata::TrackMeta;

fn build_synthetic_pe64_image(size: usize, sections: &[(&[u8; 8], u32, u32, u32)]) -> Vec<u8> {
    let mut buf = vec![0u8; size];
    buf[0..2].copy_from_slice(b"MZ");
    let e_lfanew = 0x80usize;
    buf[0x3C..0x40].copy_from_slice(&(e_lfanew as u32).to_le_bytes());

    buf[e_lfanew..e_lfanew + 4].copy_from_slice(b"PE\0\0");
    buf[e_lfanew + 4..e_lfanew + 6].copy_from_slice(&0x8664u16.to_le_bytes());
    buf[e_lfanew + 6..e_lfanew + 8].copy_from_slice(&(sections.len() as u16).to_le_bytes());
    let opt_size = 240u16;
    buf[e_lfanew + 20..e_lfanew + 22].copy_from_slice(&opt_size.to_le_bytes());

    let opt = e_lfanew + 24;
    buf[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes());
    buf[opt + 56..opt + 60].copy_from_slice(&(size as u32).to_le_bytes());
    buf[opt + 60..opt + 64].copy_from_slice(&0x400u32.to_le_bytes());

    let sec_table = opt + opt_size as usize;
    for (idx, (name, va, vs, chars)) in sections.iter().enumerate() {
        let off = sec_table + idx * 40;
        buf[off..off + 8].copy_from_slice(*name);
        buf[off + 8..off + 12].copy_from_slice(&vs.to_le_bytes());
        buf[off + 12..off + 16].copy_from_slice(&va.to_le_bytes());
        buf[off + 16..off + 20].copy_from_slice(&vs.to_le_bytes());
        buf[off + 20..off + 24].copy_from_slice(&va.to_le_bytes());
        buf[off + 36..off + 40].copy_from_slice(&chars.to_le_bytes());
    }
    buf
}

#[repr(C)]
struct SyntheticLocalisedString {
    _pad0: [u8; 0x10],
    cached_utf8: *const c_char,
    _pad1: [u8; 0x10],
    hash: u32,
    _pad2: [u8; 3],
    flags: u8,
}

impl SyntheticLocalisedString {
    fn new(cached_utf8: *const c_char, hash: u32, flags: u8) -> Self {
        Self {
            _pad0: [0; 0x10],
            cached_utf8,
            _pad1: [0; 0x10],
            hash,
            _pad2: [0; 3],
            flags,
        }
    }
}

#[test]
fn test_locale_fallback_replaces_unrenderable_cjk() {
    assert_eq!(
        sanitize_for_locale("夜行电音 - 梦旅", true),
        "夜行电音 - 梦旅"
    );
    assert_eq!(sanitize_for_locale("自定义电台 1", true), "自定义电台 1");
    assert_eq!(sanitize_for_locale("夜行\0电音\x07\n", true), "夜行电音");

    let degraded_full_cjk = sanitize_for_locale("夜行电音 - 梦旅", false);
    assert!(!degraded_full_cjk.is_empty());
    assert!(!degraded_full_cjk.contains('□'));
    assert!(!degraded_full_cjk.contains('\u{FFFD}'));
    assert!(degraded_full_cjk.is_ascii());

    let degraded_mixed = sanitize_for_locale("Aimer - 残響散歌", false);
    assert!(degraded_mixed.starts_with("Aimer - "));
    assert!(!degraded_mixed.contains('□'));
    assert!(!degraded_mixed.contains('\u{FFFD}'));
    assert!(degraded_mixed.is_ascii());

    let degraded_station_num = sanitize_for_locale("自定义电台 1", false);
    assert!(!degraded_station_num.is_empty());
    assert!(degraded_station_num.contains('1'));
    assert!(!degraded_station_num.contains('□'));

    assert_eq!(sanitize_for_locale("Café Tacvba", false), "Café Tacvba");
    assert_eq!(
        sanitize_for_locale("[单曲循环] Artist", false),
        "[Repeat] Artist"
    );
    assert_eq!(sanitize_for_locale("", false), "");

    // Multi-artist ideographic comma (`、`) and fullwidth punctuation must never degrade to `?`!
    assert_eq!(
        sanitize_for_locale("The Weeknd、JENNIE、Lily-Rose Depp", true),
        "The Weeknd, JENNIE, Lily-Rose Depp"
    );
    assert_eq!(
        sanitize_for_locale("The Weeknd、JENNIE、Lily-Rose Depp", false),
        "The Weeknd, JENNIE, Lily-Rose Depp"
    );
    assert_eq!(
        sanitize_for_locale("周杰伦、费玉清", true),
        "周杰伦, 费玉清"
    );
    assert_eq!(
        sanitize_for_locale("Artist A，Artist B／Artist C（Live）", false),
        "Artist A, Artist B / Artist C(Live)"
    );
    assert_eq!(sanitize_for_locale("A\u{200B}B\u{FEFF}C", true), "ABC");

    assert!(is_cjk_code_page(936));
    assert!(is_cjk_code_page(950));
    assert!(is_cjk_code_page(932));
    assert!(is_cjk_code_page(949));
    assert!(is_cjk_code_page(54936));
    assert!(!is_cjk_code_page(1252));
}

#[test]
fn test_status_banner_formats_and_expires_after_2500ms() {
    assert_eq!(mode_banner_tag(PlaybackMode::Sequential), "[顺序]");
    assert_eq!(mode_banner_tag(PlaybackMode::Shuffle), "[随机]");
    assert_eq!(mode_banner_tag(PlaybackMode::RepeatOne), "[单曲循环]");
    assert_eq!(RELOAD_BANNER_TAG, "[已重载]");
    assert_eq!(BANNER_DURATION_MS, 2_500);

    let tag = mode_banner_tag(PlaybackMode::RepeatOne);
    assert_eq!(
        format_artist_with_banner("Artist", Some((tag, 3_500)), 1_000),
        "[单曲循环] Artist"
    );
    assert_eq!(
        format_artist_with_banner("Artist", Some((tag, 3_500)), 3_500),
        "[单曲循环] Artist"
    );
    assert_eq!(
        format_artist_with_banner("Artist", Some((tag, 3_500)), 3_501),
        "Artist"
    );
    assert_eq!(
        format_artist_with_banner("  ", Some((RELOAD_BANNER_TAG, 5_000)), 2_500),
        "[已重载]"
    );
    assert_eq!(
        format_artist_with_banner("Artist", Some(("   ", 5_000)), 2_500),
        "Artist"
    );
    assert_eq!(format_artist_with_banner("Artist", None, 2_500), "Artist");
}

#[test]
fn test_localised_string_get_signature_unique_in_local_binary() {
    let Some(exe_path) = std::env::var_os("GTA6_GAME_EXE").map(std::path::PathBuf::from) else {
        return;
    };
    if !exe_path.is_file() {
        return;
    }

    let mut file = File::open(exe_path).expect("failed to open local game_scarlett_master.exe");
    let mut header = vec![0u8; 4096];
    file.read_exact(&mut header).expect("read PE header");
    let sections = parse_pe64_sections(&header).expect("parse PE64 sections");
    let text = sections
        .iter()
        .find(|s| s.name == ".text")
        .expect("missing .text");

    let mut text_bytes = vec![0u8; text.virtual_size as usize];
    file.seek(SeekFrom::Start(text.raw_offset as u64))
        .expect("seek .text");
    file.read_exact(&mut text_bytes).expect("read .text");

    assert_eq!(
        count_matches(&text_bytes, &SIG_LOCALISED_STRING_GET),
        1,
        "SIG_LOCALISED_STRING_GET must match exactly once in .text"
    );
    let off = scan_bytes(&text_bytes, &SIG_LOCALISED_STRING_GET).expect("sig match missing");
    let rva = text.virtual_address as u64 + off as u64;
    assert_eq!(rva, 0x0150_47C0);
    assert_eq!(SIG_LOCALISED_STRING_GET.known_rva_v1021 as u64, 0x0150_47C0);

    assert_eq!(
        count_matches(&text_bytes, &SIG_LOCALISED_STRING_RESOLVE),
        1,
        "SIG_LOCALISED_STRING_RESOLVE must match exactly once in .text"
    );
    let resolve_off =
        scan_bytes(&text_bytes, &SIG_LOCALISED_STRING_RESOLVE).expect("resolve sig missing");
    assert_eq!(
        text.virtual_address as u64 + resolve_off as u64,
        0x00C3_F3E0
    );

    assert_eq!(
        count_matches(&text_bytes, &SIG_CTEXT_GET_BY_HASH),
        1,
        "SIG_CTEXT_GET_BY_HASH must match exactly once in .text"
    );
    let ctext_off = scan_bytes(&text_bytes, &SIG_CTEXT_GET_BY_HASH).expect("ctext sig missing");
    assert_eq!(text.virtual_address as u64 + ctext_off as u64, 0x0375_D280);

    assert_eq!(
        count_matches(&text_bytes, &SIG_CALL_GET_TRACK_TITLE_HASH),
        1,
        "SIG_CALL_GET_TRACK_TITLE_HASH must match exactly once in .text"
    );
    let title_call_off =
        scan_bytes(&text_bytes, &SIG_CALL_GET_TRACK_TITLE_HASH).expect("title call sig missing");
    let title_call_rva = text.virtual_address as u64 + title_call_off as u64;
    assert_eq!(title_call_rva, 0x04BF_3A3E);
    let title_rel = i32::from_le_bytes(
        text_bytes[title_call_off + 1..title_call_off + 5]
            .try_into()
            .unwrap(),
    );
    assert_eq!(
        (title_call_rva as i64 + 5 + title_rel as i64) as u64,
        0x04C0_BBD0
    );

    assert_eq!(
        count_matches(&text_bytes, &SIG_CALL_GET_TRACK_ARTIST_HASH),
        1,
        "SIG_CALL_GET_TRACK_ARTIST_HASH must match exactly once in .text"
    );
    let artist_call_off =
        scan_bytes(&text_bytes, &SIG_CALL_GET_TRACK_ARTIST_HASH).expect("artist call sig missing");
    let artist_call_rva = text.virtual_address as u64 + artist_call_off as u64;
    assert_eq!(artist_call_rva, 0x04BF_39DE);
    let artist_rel = i32::from_le_bytes(
        text_bytes[artist_call_off + 1..artist_call_off + 5]
            .try_into()
            .unwrap(),
    );
    assert_eq!(
        (artist_call_rva as i64 + 5 + artist_rel as i64) as u64,
        0x04C0_BD00
    );

    assert_eq!(
        count_matches(&text_bytes, &SIG_CALL_GET_STATION_UI_INFO),
        1,
        "SIG_CALL_GET_STATION_UI_INFO must match exactly once in .text"
    );
    let ui_call_off =
        scan_bytes(&text_bytes, &SIG_CALL_GET_STATION_UI_INFO).expect("station ui call missing");
    let ui_call_rva = text.virtual_address as u64 + ui_call_off as u64;
    assert_eq!(ui_call_rva, 0x04BF_4A17);
    let ui_rel = i32::from_le_bytes(
        text_bytes[ui_call_off + 1..ui_call_off + 5]
            .try_into()
            .unwrap(),
    );
    assert_eq!((ui_call_rva as i64 + 5 + ui_rel as i64) as u64, 0x04C0_7E20);

    assert_eq!(
        count_matches(&text_bytes, &SIG_GET_TEXT_BY_HASH_LOCKED),
        1,
        "SIG_GET_TEXT_BY_HASH_LOCKED must match exactly once in .text"
    );
    let text_locked_off =
        scan_bytes(&text_bytes, &SIG_GET_TEXT_BY_HASH_LOCKED).expect("locked text lookup missing");
    assert_eq!(
        text.virtual_address as u64 + text_locked_off as u64,
        0x010F_BF80
    );

    assert_eq!(
        count_matches(&text_bytes, &SIG_RESOLVE_TTDB_TEXTURE),
        1,
        "SIG_RESOLVE_TTDB_TEXTURE must match exactly once in .text"
    );
    let resolve_ttdb_off =
        scan_bytes(&text_bytes, &SIG_RESOLVE_TTDB_TEXTURE).expect("resolve ttdb sig missing");
    let resolve_ttdb_rva = text.virtual_address as u64 + resolve_ttdb_off as u64;
    assert_eq!(resolve_ttdb_rva, 0x0403_7A10);
    assert_eq!(text_bytes[resolve_ttdb_off + 0x7B], 0xE8);
    let wrap_rel = i32::from_le_bytes(
        text_bytes[resolve_ttdb_off + 0x7C..resolve_ttdb_off + 0x80]
            .try_into()
            .unwrap(),
    );
    assert_eq!(
        (resolve_ttdb_rva as i64 + 0x7B + 5 + wrap_rel as i64) as u64,
        0x0403_6F20
    );

    assert_eq!(
        count_matches(&text_bytes, &SIG_CALL_DOES_TTDB_EXIST),
        1,
        "SIG_CALL_DOES_TTDB_EXIST must match exactly once in .text"
    );
    let does_ttdb_call_off =
        scan_bytes(&text_bytes, &SIG_CALL_DOES_TTDB_EXIST).expect("does ttdb call missing");
    let does_ttdb_call_rva = text.virtual_address as u64 + does_ttdb_call_off as u64;
    assert_eq!(does_ttdb_call_rva, 0x044B_DCC4);
    let does_ttdb_rel = i32::from_le_bytes(
        text_bytes[does_ttdb_call_off + 1..does_ttdb_call_off + 5]
            .try_into()
            .unwrap(),
    );
    assert_eq!(
        (does_ttdb_call_rva as i64 + 5 + does_ttdb_rel as i64) as u64,
        0x044F_7000
    );

    assert_eq!(
        count_matches(&text_bytes, &SIG_INIT_GRC_TEXTURE_DESC),
        1,
        "SIG_INIT_GRC_TEXTURE_DESC must match exactly once in .text"
    );
    let init_desc_off =
        scan_bytes(&text_bytes, &SIG_INIT_GRC_TEXTURE_DESC).expect("init grc desc missing");
    assert_eq!(
        text.virtual_address as u64 + init_desc_off as u64,
        0x0501_F4A0
    );

    assert_eq!(
        count_matches(&text_bytes, &SIG_CREATE_GRC_TEXTURE),
        1,
        "SIG_CREATE_GRC_TEXTURE must match exactly once in .text"
    );
    let create_tex_off =
        scan_bytes(&text_bytes, &SIG_CREATE_GRC_TEXTURE).expect("create grc tex missing");
    assert_eq!(
        text.virtual_address as u64 + create_tex_off as u64,
        0x0034_BEB0
    );

    assert_eq!(
        count_matches(&text_bytes, &SIG_DEFERRED_RELEASE_GRC_TEXTURE),
        1,
        "SIG_DEFERRED_RELEASE_GRC_TEXTURE must match exactly once in .text"
    );
    let release_tex_off = scan_bytes(&text_bytes, &SIG_DEFERRED_RELEASE_GRC_TEXTURE)
        .expect("deferred release grc tex missing");
    assert_eq!(
        text.virtual_address as u64 + release_tex_off as u64,
        0x00BF_B010
    );

    assert_eq!(
        count_matches(&text_bytes, &SIG_UI_TTDB_START_LOAD),
        1,
        "SIG_UI_TTDB_START_LOAD must match exactly once in .text"
    );
    let ui_start_off =
        scan_bytes(&text_bytes, &SIG_UI_TTDB_START_LOAD).expect("ui ttdb start sig missing");
    assert_eq!(
        text.virtual_address as u64 + ui_start_off as u64,
        0x0196_9970
    );

    assert_eq!(
        count_matches(&text_bytes, &SIG_UI_TTDB_POLL_LOAD),
        1,
        "SIG_UI_TTDB_POLL_LOAD must match exactly once in .text"
    );
    let ui_poll_off =
        scan_bytes(&text_bytes, &SIG_UI_TTDB_POLL_LOAD).expect("ui ttdb poll sig missing");
    assert_eq!(
        text.virtual_address as u64 + ui_poll_off as u64,
        0x0031_F9F0
    );

    assert_eq!(
        count_matches(&text_bytes, &SIG_UI_TTDB_RELEASE),
        1,
        "SIG_UI_TTDB_RELEASE must match exactly once in .text"
    );
    let ui_rel_off =
        scan_bytes(&text_bytes, &SIG_UI_TTDB_RELEASE).expect("ui ttdb release sig missing");
    assert_eq!(text.virtual_address as u64 + ui_rel_off as u64, 0x022F_0AF0);

    assert_eq!(
        count_matches(&text_bytes, &SIG_GET_TTDB_DIMENSIONS),
        1,
        "SIG_GET_TTDB_DIMENSIONS must match exactly once in .text"
    );
    let dims_off =
        scan_bytes(&text_bytes, &SIG_GET_TTDB_DIMENSIONS).expect("ttdb dims sig missing");
    assert_eq!(text.virtual_address as u64 + dims_off as u64, 0x015B_E960);

    assert_eq!(
        count_matches(&text_bytes, &SIG_TTDB_LOOKUP),
        1,
        "SIG_TTDB_LOOKUP must match exactly once in .text"
    );
    let lookup_off = scan_bytes(&text_bytes, &SIG_TTDB_LOOKUP).expect("ttdb lookup sig missing");
    assert_eq!(text.virtual_address as u64 + lookup_off as u64, 0x04F6_6960);
}

#[test]
fn test_hud_hook_signature_mismatch_returns_error() {
    let blank = vec![0u8; 0x3000];
    let err = match HudMetadataHook::install(blank.as_ptr() as usize, blank.len()) {
        Ok(_) => panic!("expected SignatureMismatch on blank module"),
        Err(err) => err,
    };
    assert!(
        matches!(err, HookError::SignatureMismatch(_)),
        "expected SignatureMismatch, got {err:?}"
    );

    let pe_without_sig =
        build_synthetic_pe64_image(0x3000, &[(b".text\0\0\0", 0x1000, 0x1000, 0x6000_0020)]);
    let err2 =
        match HudMetadataHook::install(pe_without_sig.as_ptr() as usize, pe_without_sig.len()) {
            Ok(_) => panic!("expected SignatureMismatch on blank PE .text"),
            Err(err) => err,
        };
    assert!(matches!(err2, HookError::SignatureMismatch(_)));
}

#[test]
fn test_minhook_detour_localised_string_ring_buffer_banner_expiry_and_cjk_truncation() {
    use windows_sys::Win32::System::Memory::{
        VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE,
    };

    let _serial = HOOK_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let image_size = 0x3000usize;
    let pe_template =
        build_synthetic_pe64_image(image_size, &[(b".text\0\0\0", 0x1000, 0x1000, 0x6000_0020)]);

    let base = unsafe {
        VirtualAlloc(
            core::ptr::null(),
            image_size,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_EXECUTE_READWRITE,
        )
    } as usize;
    assert_ne!(base, 0);

    let fn_rva = 0x1200usize;
    unsafe {
        let code = core::slice::from_raw_parts_mut(base as *mut u8, image_size);
        code.copy_from_slice(&pe_template);

        // Place SIG_LOCALISED_STRING_GET at .text+0x200 (RVA 0x1200)
        code[fn_rva..fn_rva + SIG_LOCALISED_STRING_GET.bytes.len()]
            .copy_from_slice(SIG_LOCALISED_STRING_GET.bytes);

        // Helper target for `call rel32` at +0x0B..+0x10 -> points to `ret` at fn_rva + 0x80
        let helper_rva = fn_rva + 0x80;
        let rel = (helper_rva as isize) - ((fn_rva + 0x10) as isize);
        code[fn_rva + 0x0C..fn_rva + 0x10].copy_from_slice(&(rel as i32).to_le_bytes());
        code[helper_rva] = 0xC3;

        // `jz` disp8 at +0x20 -> 0x00 (jumps/falls through to +0x21)
        code[fn_rva + 0x20] = 0x00;

        // Epilogue returning `*(this + 0x10)` at both +0x21 (flags&4 != 0) and +0x36 (flags&4 == 0)
        let epilogue = [
            0x48, 0x8B, 0x46, 0x10, 0x48, 0x83, 0xC4, 0x28, 0x5B, 0x5E, 0xC3,
        ];
        code[fn_rva + 0x21..fn_rva + 0x21 + epilogue.len()].copy_from_slice(&epilogue);
        code[fn_rva + 0x36..fn_rva + 0x36 + epilogue.len()].copy_from_slice(&epilogue);
    }

    let hook = HudMetadataHook::install(base, image_size)
        .expect("HudMetadataHook::install on synthetic RWX PE64 should succeed");

    // Re-scanning the already-patched target returns SignatureMismatch; installing on a fresh
    // unpatched PE64 while already installed returns DetourFailed cleanly without disturbing `hook`.
    assert!(matches!(
        HudMetadataHook::install(base, image_size),
        Err(HookError::SignatureMismatch(_))
    ));
    let mut second_pe = pe_template.clone();
    second_pe[fn_rva..fn_rva + SIG_LOCALISED_STRING_GET.bytes.len()]
        .copy_from_slice(SIG_LOCALISED_STRING_GET.bytes);
    assert!(matches!(
        HudMetadataHook::install(second_pe.as_ptr() as usize, second_pe.len()),
        Err(HookError::DetourFailed(_))
    ));

    hook.set_cjk_supported(true);
    hook.bind_slot_hashes(0, 0x914C_61B6, Some(0x1111_2222), Some(0x3333_4444));
    hook.bind_slot_hashes(1, 0x8F99_89F8, Some(0x5555_6666), Some(0x7777_8888));

    let get_string_fn: unsafe extern "C" fn(*mut u8, u8) -> *const c_char =
        unsafe { core::mem::transmute(base + fn_rva) };

    let stock_fallback = b"Stock Label\0";
    let mut stock_obj =
        SyntheticLocalisedString::new(stock_fallback.as_ptr().cast(), 0xDEAD_BEEF, 0);
    let mut stock_cached_obj =
        SyntheticLocalisedString::new(stock_fallback.as_ptr().cast(), 0xDEAD_BEEF, 4);
    let mut literal_obj =
        SyntheticLocalisedString::new(stock_fallback.as_ptr().cast(), 0x914C_61B6, 1);
    let mut zero_hash_obj = SyntheticLocalisedString::new(stock_fallback.as_ptr().cast(), 0, 0);

    let mut slot0_station =
        SyntheticLocalisedString::new(stock_fallback.as_ptr().cast(), 0x914C_61B6, 0);
    let mut slot0_title =
        SyntheticLocalisedString::new(stock_fallback.as_ptr().cast(), 0x1111_2222, 0);
    let mut slot0_artist =
        SyntheticLocalisedString::new(stock_fallback.as_ptr().cast(), 0x3333_4444, 0);
    let mut slot1_station =
        SyntheticLocalisedString::new(stock_fallback.as_ptr().cast(), 0x8F99_89F8, 0);

    // Before update_slot_display, bound hashes still pass through cleanly.
    unsafe {
        let p = get_string_fn(
            (&mut slot0_station as *mut SyntheticLocalisedString).cast(),
            0,
        );
        assert_eq!(CStr::from_ptr(p).to_str().unwrap(), "Stock Label");
        assert!(get_string_fn(core::ptr::null_mut(), 0).is_null());
    }

    // Update slot 0 with CJK metadata and a short-lived 60ms banner.
    let meta0 = TrackMeta {
        title: "梦旅".to_owned(),
        artist: "夜行艺术家".to_owned(),
    };
    let expiry = monotonic_now_ms() + 60;
    hook.update_slot_display(
        0,
        "夜行电台",
        &meta0,
        Some((mode_banner_tag(PlaybackMode::RepeatOne), expiry)),
    );

    let meta1 = TrackMeta {
        title: "Midnight Drive".to_owned(),
        artist: "Neon Echo".to_owned(),
    };
    hook.update_slot_display(1, "Vice Synth", &meta1, None);

    unsafe {
        // Non-custom / cached-flag / literal / zero-hash pass through to original
        let p_stock = get_string_fn((&mut stock_obj as *mut SyntheticLocalisedString).cast(), 0);
        assert_eq!(CStr::from_ptr(p_stock).to_str().unwrap(), "Stock Label");
        let p_cached = get_string_fn(
            (&mut stock_cached_obj as *mut SyntheticLocalisedString).cast(),
            0,
        );
        assert_eq!(CStr::from_ptr(p_cached).to_str().unwrap(), "Stock Label");
        let p_lit = get_string_fn(
            (&mut literal_obj as *mut SyntheticLocalisedString).cast(),
            0,
        );
        assert_eq!(CStr::from_ptr(p_lit).to_str().unwrap(), "Stock Label");
        let p_zero = get_string_fn(
            (&mut zero_hash_obj as *mut SyntheticLocalisedString).cast(),
            0,
        );
        assert_eq!(CStr::from_ptr(p_zero).to_str().unwrap(), "Stock Label");

        // Slot 0 & Slot 1 return custom UTF-8 C-strings
        let p_st0 = get_string_fn(
            (&mut slot0_station as *mut SyntheticLocalisedString).cast(),
            0,
        );
        let p_t0 = get_string_fn(
            (&mut slot0_title as *mut SyntheticLocalisedString).cast(),
            0,
        );
        let p_a0 = get_string_fn(
            (&mut slot0_artist as *mut SyntheticLocalisedString).cast(),
            0,
        );
        let p_st1 = get_string_fn(
            (&mut slot1_station as *mut SyntheticLocalisedString).cast(),
            0,
        );

        assert_eq!(CStr::from_ptr(p_st0).to_str().unwrap(), "夜行电台");
        assert_eq!(CStr::from_ptr(p_t0).to_str().unwrap(), "梦旅");
        assert_eq!(
            CStr::from_ptr(p_a0).to_str().unwrap(),
            "[单曲循环] 夜行艺术家"
        );
        assert_eq!(
            CStr::from_ptr(p_st1).to_str().unwrap(),
            "~fo|FontName=$font7~Vice Synth~fo~"
        );
    }

    // Wait past banner expiry -> UI detour automatically drops banner without another update call.
    thread::sleep(Duration::from_millis(80));
    unsafe {
        let p_a0_after = get_string_fn(
            (&mut slot0_artist as *mut SyntheticLocalisedString).cast(),
            0,
        );
        assert_eq!(CStr::from_ptr(p_a0_after).to_str().unwrap(), "夜行艺术家");
    }

    // Ring buffer pointer stability + multi-byte UTF-8 boundary truncation safety (255 max payload bytes).
    // `"~fo|FontName=$font7~A~fo~"` (25 bytes) + 76 * `"夜"` (228 bytes) = 253 bytes.
    let long_cjk = format!("A{}", "夜".repeat(100));
    let long_meta = TrackMeta {
        title: long_cjk,
        artist: "Artist".to_owned(),
    };
    hook.update_slot_display(0, "Station A", &long_meta, None);
    let ptr_title_1 = unsafe {
        get_string_fn(
            (&mut slot0_title as *mut SyntheticLocalisedString).cast(),
            0,
        )
    };
    let str_title_1 = unsafe { CStr::from_ptr(ptr_title_1).to_str() }
        .expect("truncated CJK title must remain valid NUL-terminated UTF-8");
    assert_eq!(str_title_1.len(), 253);
    assert!(str_title_1.starts_with("~fo|FontName=$font7~A~fo~夜"));

    // Rotate once more -> previous pointer stays immutable and distinct while ring rotates.
    hook.update_slot_display(
        0,
        "Station B",
        &TrackMeta {
            title: "Next Song".to_owned(),
            artist: "Artist".to_owned(),
        },
        None,
    );
    let ptr_title_2 = unsafe {
        get_string_fn(
            (&mut slot0_title as *mut SyntheticLocalisedString).cast(),
            0,
        )
    };
    assert_ne!(ptr_title_1, ptr_title_2);
    unsafe {
        assert_eq!(CStr::from_ptr(ptr_title_1).to_str().unwrap().len(), 253);
        assert_eq!(
            CStr::from_ptr(ptr_title_2).to_str().unwrap(),
            "~fo|FontName=$font7~Next Song~fo~"
        );
    }

    // Switch locale to non-CJK -> immediately re-sanitizes populated slots and applies to new updates.
    hook.set_cjk_supported(false);
    unsafe {
        let p_st0_live = get_string_fn(
            (&mut slot0_station as *mut SyntheticLocalisedString).cast(),
            0,
        );
        assert_eq!(CStr::from_ptr(p_st0_live).to_str().unwrap(), "Station B");
    }
    hook.update_slot_display(
        0,
        "夜行电台",
        &meta0,
        Some((
            mode_banner_tag(PlaybackMode::Shuffle),
            monotonic_now_ms() + 2_500,
        )),
    );
    unsafe {
        let p_st0 = get_string_fn(
            (&mut slot0_station as *mut SyntheticLocalisedString).cast(),
            0,
        );
        let p_a0 = get_string_fn(
            (&mut slot0_artist as *mut SyntheticLocalisedString).cast(),
            0,
        );
        let st0_str = CStr::from_ptr(p_st0).to_str().unwrap();
        let a0_str = CStr::from_ptr(p_a0).to_str().unwrap();
        assert!(st0_str.is_ascii());
        assert!(!st0_str.contains('□'));
        assert!(a0_str.starts_with("[Shuf] "));
        assert!(a0_str.is_ascii());
    }

    // Re-enabling CJK restores original UTF-8 strings from cached input without another update call.
    hook.set_cjk_supported(true);
    unsafe {
        let p_st0_restored = get_string_fn(
            (&mut slot0_station as *mut SyntheticLocalisedString).cast(),
            0,
        );
        let p_a0_restored = get_string_fn(
            (&mut slot0_artist as *mut SyntheticLocalisedString).cast(),
            0,
        );
        assert_eq!(CStr::from_ptr(p_st0_restored).to_str().unwrap(), "夜行电台");
        assert_eq!(
            CStr::from_ptr(p_a0_restored).to_str().unwrap(),
            "[随机] 夜行艺术家"
        );
    }

    drop(hook);

    // After Drop, original function works directly and re-install succeeds cleanly.
    unsafe {
        let p = get_string_fn(
            (&mut slot0_station as *mut SyntheticLocalisedString).cast(),
            0,
        );
        assert_eq!(CStr::from_ptr(p).to_str().unwrap(), "Stock Label");
    }
    let hook2 = HudMetadataHook::install(base, image_size)
        .expect("re-install after Drop must succeed cleanly");
    drop(hook2);

    unsafe {
        VirtualFree(base as *mut core::ffi::c_void, 0, MEM_RELEASE);
    }
}

#[test]
fn test_cover_cache_tracks_generations_and_stays_under_8mb_budget() {
    use windows_sys::Win32::System::Memory::{
        VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE,
    };

    let _serial = HOOK_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let image_size = 0x3000usize;
    let pe_template =
        build_synthetic_pe64_image(image_size, &[(b".text\0\0\0", 0x1000, 0x1000, 0x6000_0020)]);
    let base = unsafe {
        VirtualAlloc(
            core::ptr::null(),
            image_size,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_EXECUTE_READWRITE,
        )
    } as usize;
    assert_ne!(base, 0);

    unsafe {
        let code = core::slice::from_raw_parts_mut(base as *mut u8, image_size);
        code.copy_from_slice(&pe_template);
        code[0x1200..0x1200 + SIG_LOCALISED_STRING_GET.bytes.len()]
            .copy_from_slice(SIG_LOCALISED_STRING_GET.bytes);
    }

    let hook = HudMetadataHook::install(base, image_size).expect("install hud hook");
    assert_eq!(hook.cached_cover_generation(0), 0);
    assert_eq!(hook.cached_cover_generation(1), 0);
    assert_eq!(hook.cached_cover_generation(2), 0);

    let station0 = StationConfig {
        id: "night_drive".to_owned(),
        name: "Night Drive".to_owned(),
        ..StationConfig::default()
    };
    let station1 = StationConfig {
        id: "vice_synth".to_owned(),
        name: "Vice Synth".to_owned(),
        ..StationConfig::default()
    };
    let temp_root = std::env::temp_dir().join("gta6_hud_nonexistent_root");
    let cover0 = load_or_generate_cover(&station0, &temp_root);
    let cover1 = load_or_generate_cover(&station1, &temp_root);
    assert_eq!(cover0.width, COVER_SIZE);
    assert_eq!(cover0.height, COVER_SIZE);
    assert_eq!(cover0.rgba.len(), 256 * 256 * 4);

    hook.upload_slot_cover(0, &cover0);
    assert_eq!(hook.cached_cover_generation(0), 1);
    assert_eq!(hook.cached_cover_generation(1), 0);

    hook.upload_slot_cover(1, &cover1);
    assert_eq!(hook.cached_cover_generation(1), 1);

    // Re-uploading slot 0 increments generation again while keeping RAM strictly < 8 MB (512 KB total)
    hook.upload_slot_cover(0, &cover1);
    assert_eq!(hook.cached_cover_generation(0), 2);
    assert_eq!(hook.cached_cover_bytes(), 2 * 256 * 256 * 4);
    assert!(hook.cached_cover_bytes() < 8 * 1024 * 1024);

    // Out-of-range slot and corrupt/oversized covers are safely ignored.
    hook.upload_slot_cover(2, &cover0);
    let corrupt_cover = CoverImage {
        width: 256,
        height: 256,
        rgba: vec![0; 128],
    };
    hook.upload_slot_cover(0, &corrupt_cover);
    assert_eq!(hook.cached_cover_generation(0), 2);

    let oversized_cover = CoverImage {
        width: 2048,
        height: 2048,
        rgba: vec![0; 2048 * 2048 * 4],
    };
    hook.upload_slot_cover(1, &oversized_cover);
    assert_eq!(hook.cached_cover_generation(1), 1);

    drop(hook);
    unsafe {
        VirtualFree(base as *mut core::ffi::c_void, 0, MEM_RELEASE);
    }
}

fn alloc_synthetic_hook_image() -> (usize, usize, usize) {
    use windows_sys::Win32::System::Memory::{
        VirtualAlloc, MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE,
    };

    let image_size = 0x3000usize;
    let pe_template =
        build_synthetic_pe64_image(image_size, &[(b".text\0\0\0", 0x1000, 0x1000, 0x6000_0020)]);
    let base = unsafe {
        VirtualAlloc(
            core::ptr::null(),
            image_size,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_EXECUTE_READWRITE,
        )
    } as usize;
    assert_ne!(base, 0);

    let fn_rva = 0x1200usize;
    unsafe {
        let code = core::slice::from_raw_parts_mut(base as *mut u8, image_size);
        code.copy_from_slice(&pe_template);
        code[fn_rva..fn_rva + SIG_LOCALISED_STRING_GET.bytes.len()]
            .copy_from_slice(SIG_LOCALISED_STRING_GET.bytes);

        let helper_rva = fn_rva + 0x80;
        let rel = (helper_rva as isize) - ((fn_rva + 0x10) as isize);
        code[fn_rva + 0x0C..fn_rva + 0x10].copy_from_slice(&(rel as i32).to_le_bytes());
        code[helper_rva] = 0xC3;
        code[fn_rva + 0x20] = 0x00;

        let epilogue = [
            0x48, 0x8B, 0x46, 0x10, 0x48, 0x83, 0xC4, 0x28, 0x5B, 0x5E, 0xC3,
        ];
        code[fn_rva + 0x21..fn_rva + 0x21 + epilogue.len()].copy_from_slice(&epilogue);
        code[fn_rva + 0x36..fn_rva + 0x36 + epilogue.len()].copy_from_slice(&epilogue);
    }

    (base, image_size, fn_rva)
}

#[test]
fn test_is_cjk_lang_id_and_system_locale_detection() {
    use windows_sys::Win32::System::Memory::{VirtualFree, MEM_RELEASE};

    assert!(is_cjk_lang_id(0x0804)); // zh-CN
    assert!(is_cjk_lang_id(0x0404)); // zh-TW
    assert!(is_cjk_lang_id(0x0411)); // ja-JP
    assert!(is_cjk_lang_id(0x0412)); // ko-KR
    assert!(!is_cjk_lang_id(0x0409)); // en-US
    assert!(!is_cjk_lang_id(0x0407)); // de-DE

    let system_cjk = detect_system_cjk_support();
    let _serial = HOOK_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (base, image_size, fn_rva) = alloc_synthetic_hook_image();
    let hook = HudMetadataHook::install(base, image_size).expect("install hud hook");
    hook.bind_slot_hashes(0, 0x914C_61B6, None, None);

    let meta = TrackMeta {
        title: "Track".to_owned(),
        artist: "Artist".to_owned(),
    };
    hook.update_slot_display(0, "夜行电音", &meta, None);

    let get_string_fn: unsafe extern "C" fn(*mut u8, u8) -> *const c_char =
        unsafe { core::mem::transmute(base + fn_rva) };
    let fallback = b"Stock\0";
    let mut obj = SyntheticLocalisedString::new(fallback.as_ptr().cast(), 0x914C_61B6, 0);
    let actual = unsafe {
        CStr::from_ptr(get_string_fn(
            (&mut obj as *mut SyntheticLocalisedString).cast(),
            0,
        ))
        .to_str()
        .unwrap()
        .to_owned()
    };
    assert_eq!(actual, sanitize_for_locale("夜行电音", system_cjk));

    drop(hook);
    unsafe {
        VirtualFree(base as *mut core::ffi::c_void, 0, MEM_RELEASE);
    }
}

#[test]
fn test_concurrent_ui_reader_and_writer_stress() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::System::Memory::{VirtualFree, MEM_RELEASE};

    let _serial = HOOK_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (base, image_size, fn_rva) = alloc_synthetic_hook_image();
    let hook = HudMetadataHook::install(base, image_size).expect("install hud hook");
    hook.bind_slot_hashes(0, 0x914C_61B6, Some(0x1111_2222), Some(0x3333_4444));
    hook.update_slot_display(
        0,
        "Init Station",
        &TrackMeta {
            title: "Init Title".to_owned(),
            artist: "Init Artist".to_owned(),
        },
        None,
    );

    let done = AtomicBool::new(false);
    let fn_addr = base + fn_rva;

    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let get_string_fn: unsafe extern "C" fn(*mut u8, u8) -> *const c_char =
                    unsafe { core::mem::transmute(fn_addr) };
                let fallback = b"Stock Label\0";
                let mut st =
                    SyntheticLocalisedString::new(fallback.as_ptr().cast(), 0x914C_61B6, 0);
                let mut title =
                    SyntheticLocalisedString::new(fallback.as_ptr().cast(), 0x1111_2222, 0);
                let mut artist =
                    SyntheticLocalisedString::new(fallback.as_ptr().cast(), 0x3333_4444, 0);
                let mut stock =
                    SyntheticLocalisedString::new(fallback.as_ptr().cast(), 0xDEAD_BEEF, 0);

                for _ in 0..2_000 {
                    for ptr in [
                        (&mut st as *mut SyntheticLocalisedString).cast(),
                        (&mut title as *mut SyntheticLocalisedString).cast(),
                        (&mut artist as *mut SyntheticLocalisedString).cast(),
                    ] {
                        let cstr_ptr = unsafe { get_string_fn(ptr, 0) };
                        assert!(!cstr_ptr.is_null());
                        let s = unsafe { CStr::from_ptr(cstr_ptr).to_str() }
                            .expect("concurrent UI read must always yield valid UTF-8");
                        assert!(!s.contains('□'));
                        assert!(!s.contains('\u{FFFD}'));
                    }
                    let stock_ptr = unsafe {
                        get_string_fn((&mut stock as *mut SyntheticLocalisedString).cast(), 0)
                    };
                    assert_eq!(
                        unsafe { CStr::from_ptr(stock_ptr).to_str().unwrap() },
                        "Stock Label"
                    );
                    if done.load(Ordering::Acquire) {
                        break;
                    }
                }
            });
        }

        scope.spawn(|| {
            for idx in 0..200u64 {
                let meta = TrackMeta {
                    title: format!("夜行曲目 #{idx}"),
                    artist: if idx % 3 == 0 {
                        String::new()
                    } else {
                        format!("Artist {idx}")
                    },
                };
                let banner = if idx % 2 == 0 {
                    Some((
                        mode_banner_tag(PlaybackMode::RepeatOne),
                        monotonic_now_ms() + 15,
                    ))
                } else {
                    None
                };
                hook.update_slot_display(0, "自定义电台 1", &meta, banner);
            }
            done.store(true, Ordering::Release);
        });

        scope.spawn(|| {
            for idx in 0..200u64 {
                hook.set_cjk_supported(idx % 2 == 0);
            }
        });
    });

    drop(hook);
    unsafe {
        VirtualFree(base as *mut core::ffi::c_void, 0, MEM_RELEASE);
    }
}

#[test]
fn test_minhook_detour_ctext_and_track_title_artist_hashes() {
    use core::ffi::c_void;
    use windows_sys::Win32::System::Memory::{
        VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE,
    };

    let _serial = HOOK_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let image_size = 0x4000usize;
    let pe_template =
        build_synthetic_pe64_image(image_size, &[(b".text\0\0\0", 0x1000, 0x2000, 0x6000_0020)]);

    let base = unsafe {
        VirtualAlloc(
            core::ptr::null(),
            image_size,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_EXECUTE_READWRITE,
        )
    } as usize;
    assert_ne!(base, 0);

    let loc_rva = 0x1100usize;
    let resolve_rva = 0x1200usize;
    let ctext_rva = 0x1400usize;
    let title_call_rva = 0x1500usize;
    let artist_call_rva = 0x1600usize;
    let title_fn_rva = 0x1800usize;
    let title_inner_rva = 0x18A0usize;
    let artist_fn_rva = 0x1A00usize;
    let artist_inner_rva = 0x1AA0usize;

    unsafe {
        let code = core::slice::from_raw_parts_mut(base as *mut u8, image_size);
        code.copy_from_slice(&pe_template);

        // 1. SIG_LOCALISED_STRING_GET at loc_rva
        code[loc_rva..loc_rva + SIG_LOCALISED_STRING_GET.bytes.len()]
            .copy_from_slice(SIG_LOCALISED_STRING_GET.bytes);
        let loc_helper = loc_rva + 0x80;
        let loc_rel = (loc_helper as isize) - ((loc_rva + 0x10) as isize);
        code[loc_rva + 0x0C..loc_rva + 0x10].copy_from_slice(&(loc_rel as i32).to_le_bytes());
        code[loc_helper] = 0xC3;
        code[loc_rva + 0x20] = 0x00;
        let loc_epilogue = [
            0x48, 0x8B, 0x46, 0x10, 0x48, 0x83, 0xC4, 0x28, 0x5B, 0x5E, 0xC3,
        ];
        code[loc_rva + 0x21..loc_rva + 0x21 + loc_epilogue.len()].copy_from_slice(&loc_epilogue);
        code[loc_rva + 0x36..loc_rva + 0x36 + loc_epilogue.len()].copy_from_slice(&loc_epilogue);

        // 1b. SIG_LOCALISED_STRING_RESOLVE at resolve_rva: calls helper returning al=1 -> jumps to +0x11E epilogue
        code[resolve_rva..resolve_rva + SIG_LOCALISED_STRING_RESOLVE.bytes.len()]
            .copy_from_slice(SIG_LOCALISED_STRING_RESOLVE.bytes);
        let resolve_helper = resolve_rva + 0x80;
        let resolve_rel = (resolve_helper as isize) - ((resolve_rva + 0x19) as isize);
        code[resolve_rva + 0x15..resolve_rva + 0x19]
            .copy_from_slice(&(resolve_rel as i32).to_le_bytes());
        // helper: mov al, 1; ret (stock passthrough marks no change and jumps to +0x11E)
        code[resolve_helper..resolve_helper + 3].copy_from_slice(&[0xB0, 0x01, 0xC3]);
        // Epilogue at resolve_rva + 0x11E (target of `jne +0xFD` from +0x21):
        // add rsp, 0x50; pop rbx; pop rbp; pop rdi; pop rsi; pop r14; ret
        let resolve_ret = [
            0x48, 0x83, 0xC4, 0x50, 0x5B, 0x5D, 0x5F, 0x5E, 0x41, 0x5E, 0xC3,
        ];
        code[resolve_rva + 0x11E..resolve_rva + 0x11E + resolve_ret.len()]
            .copy_from_slice(&resolve_ret);

        // 2. SIG_CTEXT_GET_BY_HASH at ctext_rva: calls helper returning 0 -> returns NULL for stock hashes
        code[ctext_rva..ctext_rva + SIG_CTEXT_GET_BY_HASH.bytes.len()]
            .copy_from_slice(SIG_CTEXT_GET_BY_HASH.bytes);
        let ctext_helper = ctext_rva + 0x80;
        let ctext_rel = (ctext_helper as isize) - ((ctext_rva + 0x11) as isize);
        code[ctext_rva + 0x0D..ctext_rva + 0x11].copy_from_slice(&(ctext_rel as i32).to_le_bytes());
        // helper: xor eax, eax; ret
        code[ctext_helper..ctext_helper + 3].copy_from_slice(&[0x31, 0xC0, 0xC3]);
        // At ctext_rva + 0x3F (target of `jz +0x29` from +0x14): mov rax, rsi; add rsp, 0x40; pop rbx; pop rdi; pop rsi; ret
        let ctext_ret = [
            0x48, 0x89, 0xF0, 0x48, 0x83, 0xC4, 0x40, 0x5B, 0x5F, 0x5E, 0xC3,
        ];
        code[ctext_rva + 0x3F..ctext_rva + 0x3F + ctext_ret.len()].copy_from_slice(&ctext_ret);

        // 3. SIG_CALL_GET_TRACK_TITLE_HASH at title_call_rva -> rel32 to title_fn_rva
        code[title_call_rva..title_call_rva + SIG_CALL_GET_TRACK_TITLE_HASH.bytes.len()]
            .copy_from_slice(SIG_CALL_GET_TRACK_TITLE_HASH.bytes);
        let title_rel = (title_fn_rva as isize) - ((title_call_rva + 5) as isize);
        code[title_call_rva + 1..title_call_rva + 5]
            .copy_from_slice(&(title_rel as i32).to_le_bytes());

        // 4. SIG_CALL_GET_TRACK_ARTIST_HASH at artist_call_rva -> rel32 to artist_fn_rva
        code[artist_call_rva..artist_call_rva + SIG_CALL_GET_TRACK_ARTIST_HASH.bytes.len()]
            .copy_from_slice(SIG_CALL_GET_TRACK_ARTIST_HASH.bytes);
        let artist_rel = (artist_fn_rva as isize) - ((artist_call_rva + 5) as isize);
        code[artist_call_rva + 1..artist_call_rva + 5]
            .copy_from_slice(&(artist_rel as i32).to_le_bytes());

        // Synthetic outer functions (`title_fn_rva` / `artist_fn_rva`):
        // `mov eax, dword ptr [rcx]; nop*12; ret`, plus `E8 rel32` at +0x86 pointing to inner functions!
        let stub_fn: [u8; 16] = [
            0x8B, 0x01, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
            0x90, 0xC3,
        ];
        code[title_fn_rva..title_fn_rva + stub_fn.len()].copy_from_slice(&stub_fn);
        code[title_fn_rva + 0x86] = 0xE8;
        let ti_rel = (title_inner_rva as isize) - ((title_fn_rva + 0x86 + 5) as isize);
        code[title_fn_rva + 0x87..title_fn_rva + 0x8B]
            .copy_from_slice(&(ti_rel as i32).to_le_bytes());

        code[artist_fn_rva..artist_fn_rva + stub_fn.len()].copy_from_slice(&stub_fn);
        code[artist_fn_rva + 0x86] = 0xE8;
        let ai_rel = (artist_inner_rva as isize) - ((artist_fn_rva + 0x86 + 5) as isize);
        code[artist_fn_rva + 0x87..artist_fn_rva + 0x8B]
            .copy_from_slice(&(ai_rel as i32).to_le_bytes());

        // Synthetic inner functions (`fn(out: *mut u32, track: *const c_void)`):
        // Writes stock non-zero hash `0xCAFE_BABE` into `*rcx`: `mov dword ptr [rcx], 0xCAFEBABE; nop*9; ret`
        let inner_stub: [u8; 16] = [
            0xC7, 0x01, 0xBE, 0xBA, 0xFE, 0xCA, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
            0x90, 0xC3,
        ];
        code[title_inner_rva..title_inner_rva + inner_stub.len()].copy_from_slice(&inner_stub);
        code[artist_inner_rva..artist_inner_rva + inner_stub.len()].copy_from_slice(&inner_stub);
    }

    let hook = HudMetadataHook::install(base, image_size)
        .expect("HudMetadataHook::install with all 7 hooks should succeed");
    assert!(hook.has_resolve_hook());
    assert!(hook.has_ctext_hook());
    assert!(hook.has_track_hash_hooks());
    assert!(hook.has_inner_track_hash_hooks());

    hook.set_cjk_supported(true);
    hook.bind_slot_hashes(
        0,
        0x8F99_89F8,
        Some(CUSTOM_TITLE_HASHES[0]),
        Some(CUSTOM_ARTIST_HASHES[0]),
    );
    let meta = TrackMeta {
        title: "晴天".to_owned(),
        artist: "周杰伦".to_owned(),
    };
    let banner = Some((
        mode_banner_tag(PlaybackMode::Shuffle),
        monotonic_now_ms() + 80,
    ));
    hook.update_slot_display(0, "自定义电台 1", &meta, banner);

    let resolve_fn: unsafe extern "C" fn(*mut u8, *const c_char) =
        unsafe { core::mem::transmute(base + resolve_rva) };
    let ctext_fn: unsafe extern "C" fn(*mut u64, u32, u8) -> *const c_char =
        unsafe { core::mem::transmute(base + ctext_rva) };
    let title_hash_fn: unsafe extern "C" fn(*const c_void) -> u32 =
        unsafe { core::mem::transmute(base + title_fn_rva) };
    let artist_hash_fn: unsafe extern "C" fn(*const c_void) -> u32 =
        unsafe { core::mem::transmute(base + artist_fn_rva) };
    let title_inner_fn: unsafe extern "C" fn(*mut u32, *const c_void) =
        unsafe { core::mem::transmute(base + title_inner_rva) };
    let artist_inner_fn: unsafe extern "C" fn(*mut u32, *const c_void) =
        unsafe { core::mem::transmute(base + artist_inner_rva) };

    let mut dummy_slot_key: u64 = 0;
    let zero_handle: u32 = 0;
    let stock_handle: u32 = 0x1234_5678;
    let custom_track_obj: u64 = 0x1111_2222;
    let stock_track_obj: u64 = 0x3333_4444;

    unsafe {
        // 1. fwLocalisedString::Resolve populates `[this+0x10]` and sets `flags |= 4` (clears bit 1)
        // for custom station hash `0x8F99_89F8` while leaving unbound stock hashes untouched!
        let mut loc_station = SyntheticLocalisedString::new(core::ptr::null(), 0x8F99_89F8, 0x02);
        resolve_fn(
            (&mut loc_station as *mut SyntheticLocalisedString).cast(),
            core::ptr::null(),
        );
        assert_eq!(loc_station.flags & 0x06, 0x04);
        assert!(!loc_station.cached_utf8.is_null());
        assert_eq!(
            CStr::from_ptr(loc_station.cached_utf8).to_str().unwrap(),
            "自定义电台 ~fo|FontName=$font7~1~fo~"
        );

        let mut loc_stock = SyntheticLocalisedString::new(core::ptr::null(), 0xDEAD_BEEF, 0x00);
        resolve_fn(
            (&mut loc_stock as *mut SyntheticLocalisedString).cast(),
            core::ptr::null(),
        );
        assert!(loc_stock.cached_utf8.is_null());

        // 2. Inner track hash hooks override ONLY `custom_track_obj` even though orig writes 0xCAFE_BABE!
        hook.set_slot_track_ptr(0, Some((&custom_track_obj as *const u64) as usize));
        let mut out_stock_title: u32 = 0;
        let mut out_stock_artist: u32 = 0;
        title_inner_fn(
            &mut out_stock_title,
            (&stock_track_obj as *const u64).cast(),
        );
        artist_inner_fn(
            &mut out_stock_artist,
            (&stock_track_obj as *const u64).cast(),
        );
        assert_eq!(out_stock_title, 0xCAFE_BABE);
        assert_eq!(out_stock_artist, 0xCAFE_BABE);

        let mut out_custom_title: u32 = 0;
        let mut out_custom_artist: u32 = 0;
        title_inner_fn(
            &mut out_custom_title,
            (&custom_track_obj as *const u64).cast(),
        );
        artist_inner_fn(
            &mut out_custom_artist,
            (&custom_track_obj as *const u64).cast(),
        );
        assert_eq!(out_custom_title & 0xFFFF_FF00, CUSTOM_TITLE_HASHES[0]);
        // Active banner uses +0x100 family (`0xC057_12xx`)!
        assert_eq!(
            out_custom_artist & 0xFFFF_FF00,
            CUSTOM_ARTIST_HASHES[0] + 0x100
        );

        // Resolving those sentinel hashes via fwLocalisedString::Resolve yields live title & artist+banner!
        let mut loc_title =
            SyntheticLocalisedString::new(core::ptr::null(), out_custom_title, 0x00);
        let mut loc_artist =
            SyntheticLocalisedString::new(core::ptr::null(), out_custom_artist, 0x00);
        resolve_fn(
            (&mut loc_title as *mut SyntheticLocalisedString).cast(),
            core::ptr::null(),
        );
        resolve_fn(
            (&mut loc_artist as *mut SyntheticLocalisedString).cast(),
            core::ptr::null(),
        );
        assert_eq!(
            CStr::from_ptr(loc_title.cached_utf8).to_str().unwrap(),
            "晴天"
        );
        assert_eq!(
            CStr::from_ptr(loc_artist.cached_utf8).to_str().unwrap(),
            "[随机] 周杰伦"
        );

        // 3. Switching track rotates sentinel hash so UI hash caches invalidate immediately!
        let meta2 = TrackMeta {
            title: "七里香".to_owned(),
            artist: "周杰伦".to_owned(),
        };
        hook.update_slot_display(0, "自定义电台 1", &meta2, None);
        let mut out_next_title: u32 = 0;
        let mut out_next_artist: u32 = 0;
        title_inner_fn(
            &mut out_next_title,
            (&custom_track_obj as *const u64).cast(),
        );
        artist_inner_fn(
            &mut out_next_artist,
            (&custom_track_obj as *const u64).cast(),
        );
        assert_ne!(out_next_title, out_custom_title);
        assert_ne!(out_next_artist, out_custom_artist);
        assert_eq!(out_next_artist & 0xFFFF_FF00, CUSTOM_ARTIST_HASHES[0]);

        // 4. Outer fallback + CText_GetByHash still work seamlessly.
        let st_ptr = ctext_fn(&mut dummy_slot_key, 0x8F99_89F8, 0);
        assert_eq!(
            CStr::from_ptr(st_ptr).to_str().unwrap(),
            "自定义电台 ~fo|FontName=$font7~1~fo~"
        );
        assert!(ctext_fn(&mut dummy_slot_key, 0xDEAD_BEEF, 0).is_null());

        assert_eq!(title_hash_fn((&zero_handle as *const u32).cast()), 0);
        hook.set_active_custom_slot(Some(0));
        assert_eq!(
            title_hash_fn((&stock_handle as *const u32).cast()),
            0x1234_5678
        );
        let outer_title = title_hash_fn((&zero_handle as *const u32).cast());
        let outer_artist = artist_hash_fn((&zero_handle as *const u32).cast());
        assert_eq!(outer_title, out_next_title);
        assert_eq!(outer_artist, out_next_artist);
        assert_eq!(
            CStr::from_ptr(ctext_fn(&mut dummy_slot_key, outer_title, 0))
                .to_str()
                .unwrap(),
            "七里香"
        );
        assert_eq!(
            CStr::from_ptr(ctext_fn(&mut dummy_slot_key, outer_artist, 0))
                .to_str()
                .unwrap(),
            "周杰伦"
        );
    }

    let hits = hook.override_hit_counts();
    assert_eq!(hits.resolve_hits, 3);
    assert_eq!(hits.ctext_hits, 3);
    assert_eq!(hits.track_inner_hits, 4);
    assert_eq!(hits.track_outer_hits, 2);

    drop(hook);
    unsafe {
        VirtualFree(base as *mut core::ffi::c_void, 0, MEM_RELEASE);
    }
}

#[test]
fn test_probe_station_ui_entries_auto_detects_name_field_and_modal_defaults() {
    assert_eq!(core::mem::size_of::<StationUiEntry>(), 24);

    // Case 1: field_04 holds the GXT2 display name hash (even if station_hash also matches, field_04 wins tie)
    let entries_f04 = [
        StationUiEntry {
            station_hash: 0xF399_2334,
            field_04: 0x1111_0001,
            field_08: 0,
            field_10: 0x9999_0001,
            pad_14: 0,
        },
        StationUiEntry {
            station_hash: 0x914C_61B6,
            field_04: 0x1111_0002,
            field_08: 0,
            field_10: 0x9999_0002,
            pad_14: 0,
        },
    ];
    let rep_f04 = probe_station_ui_entries_with(
        &entries_f04,
        |h| match h {
            0xF399_2334 | 0x1111_0001 => Some("非洲乐行FM".to_owned()),
            0x914C_61B6 | 0x1111_0002 => Some("THE VAULT".to_owned()),
            _ => None,
        },
        |_| None,
    );
    assert_eq!(rep_f04.detected_name_field, StationUiNameField::Field04);
    assert_eq!(rep_f04.modal_field_04, 0);

    // Case 2: field_10 holds the GXT2 display name hash while field_04 shares a common modal hash
    let entries_f10 = [
        StationUiEntry {
            station_hash: 0xF399_2334,
            field_04: 0xABCD_1234,
            field_08: 0,
            field_10: 0x2222_0001,
            pad_14: 0,
        },
        StationUiEntry {
            station_hash: 0x914C_61B6,
            field_04: 0xABCD_1234,
            field_08: 0,
            field_10: 0x2222_0002,
            pad_14: 0,
        },
    ];
    let rep_f10 = probe_station_ui_entries_with(
        &entries_f10,
        |h| match h {
            0x2222_0001 => Some("非洲乐行FM".to_owned()),
            0x2222_0002 => Some("THE VAULT".to_owned()),
            _ => None,
        },
        |_| None,
    );
    assert_eq!(rep_f10.detected_name_field, StationUiNameField::Field10);
    assert_eq!(rep_f10.modal_field_04, 0xABCD_1234);

    // Case 3: field_08 is a C-string GXT2 label key
    let entries_cstr = [
        StationUiEntry {
            station_hash: 0xF399_2334,
            field_04: 0x5555_5555,
            field_08: 1,
            field_10: 0,
            pad_14: 0,
        },
        StationUiEntry {
            station_hash: 0x914C_61B6,
            field_04: 0x5555_5555,
            field_08: 2,
            field_10: 0,
            pad_14: 0,
        },
    ];
    let rep_key = probe_station_ui_entries_with(
        &entries_cstr,
        |h| {
            if h == joaat_lower("RADIO_AFRO_BANK") {
                Some("非洲乐行FM".to_owned())
            } else if h == joaat_lower("RADIO_THE_VAULT") {
                Some("THE VAULT".to_owned())
            } else {
                None
            }
        },
        |v| match v {
            1 => Some("RADIO_AFRO_BANK".to_owned()),
            2 => Some("RADIO_THE_VAULT".to_owned()),
            _ => None,
        },
    );
    assert_eq!(
        rep_key.detected_name_field,
        StationUiNameField::Field08CstrKey
    );

    // Case 4: field_08 is raw display text not present in GXT2
    let rep_raw = probe_station_ui_entries_with(
        &entries_cstr,
        |_| None,
        |v| match v {
            1 => Some("Afro Bank FM".to_owned()),
            2 => Some("The Vault".to_owned()),
            _ => None,
        },
    );
    assert_eq!(
        rep_raw.detected_name_field,
        StationUiNameField::Field08CstrRaw
    );

    // Case 5: nothing matches -> None
    let rep_none = probe_station_ui_entries_with(&entries_f04, |_| None, |_| None);
    assert_eq!(rep_none.detected_name_field, StationUiNameField::None);
}

#[test]
fn test_minhook_get_station_ui_info_detour_overrides_custom_station_and_preserves_stock_and_pad14()
{
    use windows_sys::Win32::System::Memory::{
        VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE,
    };

    let _serial = HOOK_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let image_size = 0x5000usize;
    let pe_template =
        build_synthetic_pe64_image(image_size, &[(b".text\0\0\0", 0x1000, 0x3000, 0x6000_0020)]);
    let base = unsafe {
        VirtualAlloc(
            core::ptr::null(),
            image_size,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_EXECUTE_READWRITE,
        )
    } as usize;
    assert_ne!(base, 0);

    let get_str_rva = 0x1200usize;
    let ctext_rva = 0x1400usize;
    let ui_call_rva = 0x1600usize;
    let ui_fn_rva = 0x1800usize;

    unsafe {
        let code = core::slice::from_raw_parts_mut(base as *mut u8, image_size);
        code.copy_from_slice(&pe_template);

        // Required SIG_LOCALISED_STRING_GET stub
        code[get_str_rva..get_str_rva + SIG_LOCALISED_STRING_GET.bytes.len()]
            .copy_from_slice(SIG_LOCALISED_STRING_GET.bytes);
        let helper_rva = get_str_rva + 0x80;
        let rel = (helper_rva as isize) - ((get_str_rva + 0x10) as isize);
        code[get_str_rva + 0x0C..get_str_rva + 0x10].copy_from_slice(&(rel as i32).to_le_bytes());
        code[helper_rva] = 0xC3;

        // SIG_CTEXT_GET_BY_HASH stub returning NULL
        code[ctext_rva..ctext_rva + SIG_CTEXT_GET_BY_HASH.bytes.len()]
            .copy_from_slice(SIG_CTEXT_GET_BY_HASH.bytes);
        let ctext_helper_rva = ctext_rva + 0x80;
        let c_rel = (ctext_helper_rva as isize) - ((ctext_rva + 0x11) as isize);
        code[ctext_rva + 0x0D..ctext_rva + 0x11].copy_from_slice(&(c_rel as i32).to_le_bytes());
        code[ctext_helper_rva..ctext_helper_rva + 3].copy_from_slice(&[0x31, 0xC0, 0xC3]);
        let ctext_ret = [
            0x48, 0x89, 0xF0, 0x48, 0x83, 0xC4, 0x40, 0x5B, 0x5F, 0x5E, 0xC3,
        ];
        code[ctext_rva + 0x3F..ctext_rva + 0x3F + ctext_ret.len()].copy_from_slice(&ctext_ret);

        // SIG_CALL_GET_STATION_UI_INFO call site pointing to `ui_fn_rva`
        code[ui_call_rva..ui_call_rva + SIG_CALL_GET_STATION_UI_INFO.bytes.len()]
            .copy_from_slice(SIG_CALL_GET_STATION_UI_INFO.bytes);
        let ui_rel = (ui_fn_rva as isize) - ((ui_call_rva + 5) as isize);
        code[ui_call_rva + 1..ui_call_rva + 5].copy_from_slice(&(ui_rel as i32).to_le_bytes());

        // Synthetic `GetStationUiInfo(ecx=station_hash, rdx=out_info)` mirroring `0x02462970` not-found path:
        // `mov dword ptr [rdx+4], 0xA4CB4487; nop*8; ret`
        let ui_stub: [u8; 16] = [
            0xC7, 0x42, 0x04, 0x87, 0x44, 0xCB, 0xA4, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
            0x90, 0xC3,
        ];
        code[ui_fn_rva..ui_fn_rva + ui_stub.len()].copy_from_slice(&ui_stub);
    }

    let hook = HudMetadataHook::install(base, image_size).expect("install hud hook");
    assert!(hook.has_station_ui_info_hook());
    assert!(hook.has_ctext_hook());

    hook.set_cjk_supported(true);
    hook.bind_slot_hashes(
        0,
        0x8F99_89F8,
        Some(CUSTOM_TITLE_HASHES[0]),
        Some(CUSTOM_ARTIST_HASHES[0]),
    );
    hook.update_slot_display(
        0,
        "自定义电台 1",
        &TrackMeta {
            title: "Blinding Lights".to_owned(),
            artist: "The Weeknd".to_owned(),
        },
        None,
    );

    let ui_fn: unsafe extern "C" fn(u32, *mut StationUiEntry) =
        unsafe { core::mem::transmute(base + ui_fn_rva) };
    let ctext_fn: unsafe extern "C" fn(*mut u64, u32, u8) -> *const c_char =
        unsafe { core::mem::transmute(base + ctext_rva) };
    let mut slot_key = 0u64;

    // 1. Field04 mode: custom slot gets rotating CUSTOM_STATION_HASHES[0] sentinel, stock untouched, pad_14 untouched!
    hook.apply_station_ui_probe_config(&StationUiProbeReport {
        detected_name_field: StationUiNameField::Field04,
        modal_field_04: 0,
        modal_field_08_lo: 0,
        modal_field_08_hi: 0,
        rows: Vec::new(),
    });
    assert_eq!(
        hook.detected_station_ui_name_field(),
        StationUiNameField::Field04
    );

    let mut stock_out = StationUiEntry {
        pad_14: 0xDEAD_BEEF,
        ..StationUiEntry::default()
    };
    let mut custom_out = StationUiEntry {
        pad_14: 0xDEAD_BEEF,
        ..StationUiEntry::default()
    };
    unsafe {
        ui_fn(0xF399_2334, &mut stock_out);
        assert_eq!(stock_out.field_04, STATION_UI_NOT_FOUND_SENTINEL);
        assert_eq!(stock_out.pad_14, 0xDEAD_BEEF);

        ui_fn(0x8F99_89F8, &mut custom_out);
        assert_eq!(custom_out.station_hash, 0x8F99_89F8);
        assert_eq!(custom_out.field_04 & 0xFFFF_FF00, CUSTOM_STATION_HASHES[0]);
        assert_eq!(custom_out.pad_14, 0xDEAD_BEEF);
        let text_ptr = ctext_fn(&mut slot_key, custom_out.field_04, 0);
        assert_eq!(
            CStr::from_ptr(text_ptr).to_str().unwrap(),
            "自定义电台 ~fo|FontName=$font7~1~fo~"
        );
    }

    // 2. Field10 mode: fills field_10 with sentinel and replaces 0xA4CB4487 in field_04 with modal_field_04
    hook.apply_station_ui_probe_config(&StationUiProbeReport {
        detected_name_field: StationUiNameField::Field10,
        modal_field_04: 0x1234_ABCD,
        modal_field_08_lo: 0,
        modal_field_08_hi: 0,
        rows: Vec::new(),
    });
    let mut custom_f10 = StationUiEntry {
        pad_14: 0xCAFE_1234,
        ..StationUiEntry::default()
    };
    unsafe {
        ui_fn(0x8F99_89F8, &mut custom_f10);
        assert_eq!(custom_f10.field_04, 0x1234_ABCD);
        assert_eq!(custom_f10.field_10 & 0xFFFF_FF00, CUSTOM_STATION_HASHES[0]);
        assert_eq!(custom_f10.pad_14, 0xCAFE_1234);
        let text_ptr = ctext_fn(&mut slot_key, custom_f10.field_10, 0);
        assert_eq!(
            CStr::from_ptr(text_ptr).to_str().unwrap(),
            "自定义电台 ~fo|FontName=$font7~1~fo~"
        );
    }

    // 3. Field08CstrKey mode: points field_08 to ASCII key whose JOAAT resolves via CText_GetByHash
    hook.apply_station_ui_probe_config(&StationUiProbeReport {
        detected_name_field: StationUiNameField::Field08CstrKey,
        modal_field_04: 0,
        modal_field_08_lo: 0,
        modal_field_08_hi: 0,
        rows: Vec::new(),
    });
    let mut custom_key = StationUiEntry::default();
    unsafe {
        ui_fn(0x8F99_89F8, &mut custom_key);
        assert_eq!(custom_key.field_04, 0);
        let key_str = CStr::from_ptr(custom_key.field_08 as usize as *const c_char)
            .to_str()
            .unwrap();
        let text_ptr = ctext_fn(&mut slot_key, joaat_lower(key_str), 0);
        assert_eq!(
            CStr::from_ptr(text_ptr).to_str().unwrap(),
            "自定义电台 ~fo|FontName=$font7~1~fo~"
        );
    }

    let hits = hook.override_hit_counts();
    assert_eq!(hits.station_ui_info_hits, 3);
    assert_eq!(hits.station_text_hits, 3);

    drop(hook);
    unsafe {
        VirtualFree(base as *mut core::ffi::c_void, 0, MEM_RELEASE);
    }
}

#[test]
fn test_custom_cover_ttdb_hash_encoding_and_slot_decoding() {
    assert_eq!(custom_cover_ttdb_hash(0, 0), None);
    assert_eq!(custom_cover_ttdb_hash(1, 0), None);
    assert_eq!(custom_cover_ttdb_hash(2, 1), None);

    let h0_1 = custom_cover_ttdb_hash(0, 1).unwrap();
    let h0_2 = custom_cover_ttdb_hash(0, 2).unwrap();
    let h1_1 = custom_cover_ttdb_hash(1, 1).unwrap();
    assert_ne!(h0_1, h0_2);
    assert_ne!(h0_1, h1_1);
    assert_eq!(custom_slot_from_cover_hash(h0_1), Some(0));
    assert_eq!(custom_slot_from_cover_hash(h0_2), Some(0));
    assert_eq!(custom_slot_from_cover_hash(h1_1), Some(1));

    // Zero low-32 bits and stock `ttdb_ui.ttpf` hashes must never match custom slots.
    assert_eq!(
        custom_slot_from_cover_hash(CUSTOM_COVER_HASH_BASES[0]),
        None
    );
    assert_eq!(custom_slot_from_cover_hash(0), None);
    assert_eq!(custom_slot_from_cover_hash(0xA9F0_C7E3_951A_62E2), None);
    assert_eq!(custom_slot_from_cover_hash(0x718D_C4E9_1203_7335), None);
}

#[test]
fn test_minhook_cover_ttdb_bridge_uploads_caches_hot_reloads_and_releases() {
    use core::ffi::c_void;
    use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
    use windows_sys::Win32::System::Memory::{
        VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE,
    };

    #[repr(C, align(16))]
    struct MockTexDataParams {
        linear_pixels: *const u8,
        linear_size: u64,
        tiled_pixels: *const u8,
        tiled_size: u64,
        flags_u32: u32,
        flag_u8: u8,
        _pad: [u8; 3],
    }

    static INIT_CALLS: AtomicU32 = AtomicU32::new(0);
    static CREATE_CALLS: AtomicU32 = AtomicU32::new(0);
    static WRAP_CALLS: AtomicU32 = AtomicU32::new(0);
    static RELEASE_CALLS: AtomicU32 = AtomicU32::new(0);
    static LAST_RELEASED_PTR: AtomicUsize = AtomicUsize::new(0);
    static LAST_WRAP_TEX_MGR: AtomicUsize = AtomicUsize::new(0);
    static LAST_WRAP_GRC_TEX: AtomicUsize = AtomicUsize::new(0);
    static LAST_WRAP_MOVIE_ID: AtomicU32 = AtomicU32::new(0);
    static LAST_WRAP_TXD_SLOT: AtomicU32 = AtomicU32::new(0);
    static LAST_WRAP_TTDB_HASH: AtomicU64 = AtomicU64::new(u64::MAX);
    static LAST_FIRST_PIXEL_R: AtomicU32 = AtomicU32::new(0);
    static NEXT_FAKE_TEX: AtomicUsize = AtomicUsize::new(0x0001_0000_0010_0000);

    unsafe extern "C" fn mock_init_desc(
        out_desc: *mut [u8; 16],
        format: u8,
        width: u32,
        height: u32,
        mip_levels: u32,
        msaa: u8,
        swizzle: u8,
        depth: u32,
        tex_type: u8,
    ) {
        assert_eq!(format, DXGI_FORMAT_R8G8B8A8_UNORM);
        assert_eq!(width, COVER_SIZE);
        assert_eq!(height, COVER_SIZE);
        assert_eq!(mip_levels, 1);
        assert_eq!(msaa, 0);
        assert_eq!(swizzle, 0xFF);
        assert_eq!(depth, 1);
        assert_eq!(tex_type, 1);
        let d = &mut *out_desc;
        d[0..2].copy_from_slice(&(width as u16).to_le_bytes());
        d[2..4].copy_from_slice(&(height as u16).to_le_bytes());
        d[4..6].copy_from_slice(&(depth as u16).to_le_bytes());
        d[6] = tex_type;
        d[7] = format;
        INIT_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    unsafe extern "C" fn mock_create_tex(
        name: *const c_char,
        desc: *const [u8; 16],
        is_pre_tiled: u8,
        mem_usage: u32,
        data_params: *const MockTexDataParams,
        bind_flags: u32,
        flag_u8: u8,
        zero16: *const [u8; 16],
        extra_flags: *const u32,
        reuse_tex: *mut c_void,
    ) -> *mut c_void {
        assert!(name.is_null());
        assert_eq!((*desc)[7], DXGI_FORMAT_R8G8B8A8_UNORM);
        assert_eq!(is_pre_tiled, 0);
        assert_eq!(mem_usage, 2);
        assert_eq!(bind_flags, 8);
        assert_eq!(flag_u8, 0);
        assert_eq!(*zero16, [0u8; 16]);
        assert!(extra_flags.is_null());
        assert!(reuse_tex.is_null());
        let params = &*data_params;
        assert!(!params.linear_pixels.is_null());
        assert_eq!(params.linear_size, (COVER_SIZE * COVER_SIZE * 4) as u64);
        assert!(params.tiled_pixels.is_null());
        assert_eq!(params.tiled_size, 0);
        LAST_FIRST_PIXEL_R.store(*params.linear_pixels as u32, Ordering::SeqCst);
        CREATE_CALLS.fetch_add(1, Ordering::SeqCst);
        NEXT_FAKE_TEX.fetch_add(0x100, Ordering::SeqCst) as *mut c_void
    }

    unsafe extern "C" fn mock_wrap_scaleform(
        tex_mgr: *mut c_void,
        grc_tex: *mut c_void,
        unused_r8: u32,
        movie_id: u32,
        txd_slot: u32,
        ttdb_hash64: u64,
        rect: *const [f32; 4],
    ) -> *mut c_void {
        assert_eq!(unused_r8, 0);
        assert_eq!(*rect, [0.0, 0.0, 1.0, 1.0]);
        LAST_WRAP_TEX_MGR.store(tex_mgr as usize, Ordering::SeqCst);
        LAST_WRAP_GRC_TEX.store(grc_tex as usize, Ordering::SeqCst);
        LAST_WRAP_MOVIE_ID.store(movie_id, Ordering::SeqCst);
        LAST_WRAP_TXD_SLOT.store(txd_slot, Ordering::SeqCst);
        LAST_WRAP_TTDB_HASH.store(ttdb_hash64, Ordering::SeqCst);
        WRAP_CALLS.fetch_add(1, Ordering::SeqCst);
        ((grc_tex as usize) | 0x8) as *mut c_void
    }

    unsafe extern "C" fn mock_deferred_release(tex: *mut c_void) {
        LAST_RELEASED_PTR.store(tex as usize, Ordering::SeqCst);
        RELEASE_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    fn write_abs_jmp(dst: *mut u8, target: usize) {
        let mut stub = [0u8; 12];
        stub[0] = 0x48;
        stub[1] = 0xB8;
        stub[2..10].copy_from_slice(&(target as u64).to_le_bytes());
        stub[10] = 0xFF;
        stub[11] = 0xE0;
        unsafe {
            core::ptr::copy_nonoverlapping(stub.as_ptr(), dst, stub.len());
        }
    }

    let _serial = HOOK_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    INIT_CALLS.store(0, Ordering::SeqCst);
    CREATE_CALLS.store(0, Ordering::SeqCst);
    WRAP_CALLS.store(0, Ordering::SeqCst);
    RELEASE_CALLS.store(0, Ordering::SeqCst);
    LAST_RELEASED_PTR.store(0, Ordering::SeqCst);
    NEXT_FAKE_TEX.store(0x0001_0000_0010_0000, Ordering::SeqCst);

    let image_size = 0x8000usize;
    let pe_template =
        build_synthetic_pe64_image(image_size, &[(b".text\0\0\0", 0x1000, 0x6000, 0x6000_0020)]);
    let base = unsafe {
        VirtualAlloc(
            core::ptr::null(),
            image_size,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_EXECUTE_READWRITE,
        )
    } as usize;
    assert_ne!(base, 0);

    let get_str_rva = 0x1200usize;
    let ui_call_rva = 0x1500usize;
    let ui_fn_rva = 0x1600usize;
    let resolve_ttdb_rva = 0x1800usize;
    let wrap_fn_rva = 0x1A00usize;
    let does_ttdb_call_rva = 0x1C00usize;
    let does_ttdb_fn_rva = 0x1D00usize;
    let init_desc_rva = 0x1F00usize;
    let create_tex_rva = 0x2100usize;
    let deferred_rel_rva = 0x2300usize;
    let ui_start_rva = 0x2500usize;
    let ui_poll_rva = 0x2700usize;
    let ui_release_rva = 0x2900usize;
    let ttdb_dims_rva = 0x2B00usize;
    let ttdb_lookup_rva = 0x2D00usize;

    unsafe {
        let code = core::slice::from_raw_parts_mut(base as *mut u8, image_size);
        code.copy_from_slice(&pe_template);

        // Required SIG_LOCALISED_STRING_GET
        code[get_str_rva..get_str_rva + SIG_LOCALISED_STRING_GET.bytes.len()]
            .copy_from_slice(SIG_LOCALISED_STRING_GET.bytes);
        let helper_rva = get_str_rva + 0x80;
        let rel = (helper_rva as isize) - ((get_str_rva + 0x10) as isize);
        code[get_str_rva + 0x0C..get_str_rva + 0x10].copy_from_slice(&(rel as i32).to_le_bytes());
        code[helper_rva] = 0xC3;

        // SIG_CALL_GET_STATION_UI_INFO -> ui_fn_rva
        code[ui_call_rva..ui_call_rva + SIG_CALL_GET_STATION_UI_INFO.bytes.len()]
            .copy_from_slice(SIG_CALL_GET_STATION_UI_INFO.bytes);
        let ui_rel = (ui_fn_rva as isize) - ((ui_call_rva + 5) as isize);
        code[ui_call_rva + 1..ui_call_rva + 5].copy_from_slice(&(ui_rel as i32).to_le_bytes());
        let ui_stub: [u8; 16] = [
            0xC7, 0x42, 0x04, 0x87, 0x44, 0xCB, 0xA4, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
            0x90, 0xC3,
        ];
        code[ui_fn_rva..ui_fn_rva + ui_stub.len()].copy_from_slice(&ui_stub);

        // SIG_RESOLVE_TTDB_TEXTURE (stock fallback returns NULL via `xor eax, eax; ret`)
        // Plus `+0x7B` `E8 rel32` targeting `wrap_fn_rva`!
        code[resolve_ttdb_rva..resolve_ttdb_rva + SIG_RESOLVE_TTDB_TEXTURE.bytes.len()]
            .copy_from_slice(SIG_RESOLVE_TTDB_TEXTURE.bytes);
        let ttdb_null_helper_rva = resolve_ttdb_rva + 0x100;
        let ttdb_call_rel = (ttdb_null_helper_rva as isize) - ((resolve_ttdb_rva + 0x1D) as isize);
        code[resolve_ttdb_rva + 0x19..resolve_ttdb_rva + 0x1D]
            .copy_from_slice(&(ttdb_call_rel as i32).to_le_bytes());
        code[ttdb_null_helper_rva..ttdb_null_helper_rva + 3].copy_from_slice(&[0x31, 0xC0, 0xC3]);
        code[resolve_ttdb_rva + 0x7B] = 0xE8;
        let wrap_rel = (wrap_fn_rva as isize) - ((resolve_ttdb_rva + 0x80) as isize);
        code[resolve_ttdb_rva + 0x7C..resolve_ttdb_rva + 0x80]
            .copy_from_slice(&(wrap_rel as i32).to_le_bytes());
        let ttdb_epilogue = [
            0x31, 0xC0, 0x48, 0x83, 0xC4, 0x58, 0x5B, 0x5F, 0x5E, 0x41, 0x5E, 0xC3,
        ];
        code[resolve_ttdb_rva + 0x82..resolve_ttdb_rva + 0x82 + ttdb_epilogue.len()]
            .copy_from_slice(&ttdb_epilogue);

        // SIG_CALL_DOES_TTDB_EXIST -> does_ttdb_fn_rva (stock returns 0)
        code[does_ttdb_call_rva..does_ttdb_call_rva + SIG_CALL_DOES_TTDB_EXIST.bytes.len()]
            .copy_from_slice(SIG_CALL_DOES_TTDB_EXIST.bytes);
        let does_rel = (does_ttdb_fn_rva as isize) - ((does_ttdb_call_rva + 5) as isize);
        code[does_ttdb_call_rva + 1..does_ttdb_call_rva + 5]
            .copy_from_slice(&(does_rel as i32).to_le_bytes());
        let does_stub: [u8; 16] = [
            0x31, 0xC0, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
            0x90, 0xC3,
        ];
        code[does_ttdb_fn_rva..does_ttdb_fn_rva + does_stub.len()].copy_from_slice(&does_stub);

        // Helper signatures
        code[init_desc_rva..init_desc_rva + SIG_INIT_GRC_TEXTURE_DESC.bytes.len()]
            .copy_from_slice(SIG_INIT_GRC_TEXTURE_DESC.bytes);
        code[create_tex_rva..create_tex_rva + SIG_CREATE_GRC_TEXTURE.bytes.len()]
            .copy_from_slice(SIG_CREATE_GRC_TEXTURE.bytes);
        code[deferred_rel_rva..deferred_rel_rva + SIG_DEFERRED_RELEASE_GRC_TEXTURE.bytes.len()]
            .copy_from_slice(SIG_DEFERRED_RELEASE_GRC_TEXTURE.bytes);

        // UI TTDB loader + dimensions + lookup signatures (stock fallbacks write state=3 / noop / 0.0 / NULL)
        // StartLoad: calls `ttdb_null_helper_rva` (returns 0), branches +0x1B to epilogue that sets state=3 and returns.
        code[ui_start_rva..ui_start_rva + SIG_UI_TTDB_START_LOAD.bytes.len()]
            .copy_from_slice(SIG_UI_TTDB_START_LOAD.bytes);
        let start_call_rel = (ttdb_null_helper_rva as isize) - ((ui_start_rva + 0x11) as isize);
        code[ui_start_rva + 0x0D..ui_start_rva + 0x11]
            .copy_from_slice(&(start_call_rel as i32).to_le_bytes());
        let start_fail_stub: [u8; 14] = [
            0xC7, 0x46, 0x10, 0x03, 0x00, 0x00, 0x00, 0x48, 0x83, 0xC4, 0x20, 0x5E, 0xC3, 0x90,
        ];
        code[ui_start_rva + 0x31..ui_start_rva + 0x31 + start_fail_stub.len()]
            .copy_from_slice(&start_fail_stub);

        // PollLoad: calls `ttdb_null_helper_rva` (returns 0), branches +0x29 to clean epilogue.
        code[ui_poll_rva..ui_poll_rva + SIG_UI_TTDB_POLL_LOAD.bytes.len()]
            .copy_from_slice(SIG_UI_TTDB_POLL_LOAD.bytes);
        let poll_call_rel = (ttdb_null_helper_rva as isize) - ((ui_poll_rva + 0x1E) as isize);
        code[ui_poll_rva + 0x1A..ui_poll_rva + 0x1E]
            .copy_from_slice(&(poll_call_rel as i32).to_le_bytes());
        let poll_epilogue: [u8; 8] = [0x48, 0x83, 0xC4, 0x30, 0x5B, 0x5F, 0x5E, 0xC3];
        code[ui_poll_rva + 0x4B..ui_poll_rva + 0x4B + poll_epilogue.len()]
            .copy_from_slice(&poll_epilogue);

        // Release: calls `ttdb_null_helper_rva`, jumps to set-state-0 helper.
        code[ui_release_rva..ui_release_rva + SIG_UI_TTDB_RELEASE.bytes.len()]
            .copy_from_slice(SIG_UI_TTDB_RELEASE.bytes);
        let rel_call_rel = (ttdb_null_helper_rva as isize) - ((ui_release_rva + 0x11) as isize);
        code[ui_release_rva + 0x0D..ui_release_rva + 0x11]
            .copy_from_slice(&(rel_call_rel as i32).to_le_bytes());
        let set_state_rva = ui_release_rva + 0x40;
        let rel_jmp_rel = (set_state_rva as isize) - ((ui_release_rva + 0x20) as isize);
        code[ui_release_rva + 0x1C..ui_release_rva + 0x20]
            .copy_from_slice(&(rel_jmp_rel as i32).to_le_bytes());
        // `mov dword ptr [rcx+0x10], edx; ret`
        code[set_state_rva..set_state_rva + 4].copy_from_slice(&[0x89, 0x51, 0x10, 0xC3]);

        // GetTtdbDimensions: calls `ttdb_null_helper_rva` (returns 0), branches +0x45 to clean epilogue (`out = [0.0, 0.0]`).
        code[ttdb_dims_rva..ttdb_dims_rva + SIG_GET_TTDB_DIMENSIONS.bytes.len()]
            .copy_from_slice(SIG_GET_TTDB_DIMENSIONS.bytes);
        let dims_call_rel = (ttdb_null_helper_rva as isize) - ((ttdb_dims_rva + 0x1C) as isize);
        code[ttdb_dims_rva + 0x18..ttdb_dims_rva + 0x1C]
            .copy_from_slice(&(dims_call_rel as i32).to_le_bytes());
        let dims_epilogue: [u8; 6] = [0x48, 0x83, 0xC4, 0x20, 0x5E, 0xC3];
        code[ttdb_dims_rva + 0x66..ttdb_dims_rva + 0x66 + dims_epilogue.len()]
            .copy_from_slice(&dims_epilogue);

        // TtdbLookup: match SIG_TTDB_LOOKUP (stock path overwritten after install to safe `xor eax, eax; ret` mock).
        code[ttdb_lookup_rva..ttdb_lookup_rva + SIG_TTDB_LOOKUP.bytes.len()]
            .copy_from_slice(SIG_TTDB_LOOKUP.bytes);
    }

    let hook = HudMetadataHook::install(base, image_size).expect("install hud hook");
    assert!(hook.has_station_ui_info_hook());
    assert!(hook.has_cover_bridge());
    assert!(hook.has_does_ttdb_exist_hook());
    assert!(hook.has_ttdb_loader_hooks());
    assert!(hook.has_ttdb_dimensions_hook());
    assert!(hook.has_ttdb_lookup_hook());

    // Redirect the unhooked helper targets to our Rust mocks after signature discovery.
    write_abs_jmp(
        (base + wrap_fn_rva) as *mut u8,
        mock_wrap_scaleform as *const () as usize,
    );
    write_abs_jmp(
        (base + init_desc_rva) as *mut u8,
        mock_init_desc as *const () as usize,
    );
    write_abs_jmp(
        (base + create_tex_rva) as *mut u8,
        mock_create_tex as *const () as usize,
    );
    write_abs_jmp(
        (base + deferred_rel_rva) as *mut u8,
        mock_deferred_release as *const () as usize,
    );

    hook.apply_station_ui_probe_config(&StationUiProbeReport {
        detected_name_field: StationUiNameField::Field04,
        modal_field_04: 0,
        modal_field_08_lo: 0,
        modal_field_08_hi: 0,
        rows: Vec::new(),
    });
    hook.bind_slot_hashes(
        0,
        0x8F99_89F8,
        Some(CUSTOM_TITLE_HASHES[0]),
        Some(CUSTOM_ARTIST_HASHES[0]),
    );
    hook.update_slot_display(
        0,
        "自定义电台 1",
        &TrackMeta {
            title: "Blinding Lights".to_owned(),
            artist: "The Weeknd".to_owned(),
        },
        None,
    );

    // Stage initial cover (pixel R = 0xAA)
    let cover_v1 = CoverImage {
        width: COVER_SIZE,
        height: COVER_SIZE,
        rgba: vec![0xAAu8; (COVER_SIZE * COVER_SIZE * 4) as usize],
    };
    hook.upload_slot_cover(0, &cover_v1);

    let ui_fn: unsafe extern "C" fn(u32, *mut StationUiEntry) =
        unsafe { core::mem::transmute(base + ui_fn_rva) };
    let does_exist_fn: unsafe extern "C" fn(u64) -> u8 =
        unsafe { core::mem::transmute(base + does_ttdb_fn_rva) };
    let resolve_ttdb_fn: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        u64,
        *const [f32; 4],
    ) -> *mut c_void = unsafe { core::mem::transmute(base + resolve_ttdb_rva) };
    let ui_start_fn: unsafe extern "C" fn(*mut u8) =
        unsafe { core::mem::transmute(base + ui_start_rva) };
    let ui_poll_fn: unsafe extern "C" fn(*mut u8) =
        unsafe { core::mem::transmute(base + ui_poll_rva) };
    let ui_release_fn: unsafe extern "C" fn(*mut u8) =
        unsafe { core::mem::transmute(base + ui_release_rva) };
    let ttdb_dims_fn: unsafe extern "C" fn(*mut [f32; 2], u64) =
        unsafe { core::mem::transmute(base + ttdb_dims_rva) };
    let ttdb_lookup_fn: unsafe extern "C" fn(u64) -> *const c_void =
        unsafe { core::mem::transmute(base + ttdb_lookup_rva) };

    let mut loader_buf = [0u8; 0x30];
    let fake_tex_mgr = 0x0001_0000_00AA_BBCCusize;
    loader_buf[0x18..0x20].copy_from_slice(&fake_tex_mgr.to_le_bytes());
    let mut movie_buf = [0u8; 0x20];
    movie_buf[0x10..0x14].copy_from_slice(&0x0042u32.to_le_bytes());
    let rect = [0.0f32, 0.0, 1.0, 1.0];

    let mut ui_out_v1 = StationUiEntry {
        field_10: 0x1234_5678,
        pad_14: 0xDEAD_BEEF,
        ..StationUiEntry::default()
    };
    unsafe {
        ui_fn(0x8F99_89F8, &mut ui_out_v1);
        assert_eq!(ui_out_v1.field_08, custom_cover_ttdb_hash(0, 1).unwrap());
        assert_eq!(ui_out_v1.field_10, 0);
        assert_eq!(ui_out_v1.pad_14, 0xDEAD_BEEF);

        // DoesTtdbExist returns 1 for custom cover hash and 0 for stock hash
        assert_eq!(does_exist_fn(ui_out_v1.field_08), 1);
        assert_eq!(does_exist_fn(0xA9F0_C7E3_951A_62E2), 0);

        // TtdbLookup returns a non-null dummy entry for custom cover hash
        let lookup_ptr = ttdb_lookup_fn(ui_out_v1.field_08);
        assert!(!lookup_ptr.is_null());

        // uiTtdbTextureRequest lifecycle: StartLoad -> state 1 (LOADING), PollLoad -> state 2 (READY), Release -> state 0
        let mut custom_req = [0u8; 0x28];
        custom_req[0x18..0x20].copy_from_slice(&ui_out_v1.field_08.to_le_bytes());
        ui_start_fn(custom_req.as_mut_ptr());
        assert_eq!(
            u32::from_le_bytes(custom_req[0x10..0x14].try_into().unwrap()),
            1
        );
        ui_poll_fn(custom_req.as_mut_ptr());
        assert_eq!(
            u32::from_le_bytes(custom_req[0x10..0x14].try_into().unwrap()),
            2
        );

        // Stock uiTtdbTextureRequest passes through to original (state -> 3 FAILED, PollLoad keeps 3)
        let mut stock_req = [0u8; 0x28];
        stock_req[0x18..0x20].copy_from_slice(&0xA9F0_C7E3_951A_62E2u64.to_le_bytes());
        ui_start_fn(stock_req.as_mut_ptr());
        assert_eq!(
            u32::from_le_bytes(stock_req[0x10..0x14].try_into().unwrap()),
            3
        );
        ui_poll_fn(stock_req.as_mut_ptr());
        assert_eq!(
            u32::from_le_bytes(stock_req[0x10..0x14].try_into().unwrap()),
            3
        );

        // GetTtdbDimensions returns [256.0, 256.0] for custom hash and [0.0, 0.0] for stock fallback
        let mut custom_wh = [-1.0f32; 2];
        ttdb_dims_fn(&mut custom_wh, ui_out_v1.field_08);
        assert_eq!(custom_wh, [COVER_SIZE as f32, COVER_SIZE as f32]);
        let mut stock_wh = [99.0f32; 2];
        ttdb_dims_fn(&mut stock_wh, 0xA9F0_C7E3_951A_62E2);
        assert_eq!(stock_wh, [0.0, 0.0]);

        // Release resets custom request state back to 0 without touching UnpinTtdbHash
        ui_release_fn(custom_req.as_mut_ptr());
        assert_eq!(
            u32::from_le_bytes(custom_req[0x10..0x14].try_into().unwrap()),
            0
        );

        // Stock hash passes through to original (returns NULL)
        assert!(resolve_ttdb_fn(
            loader_buf.as_mut_ptr().cast(),
            movie_buf.as_mut_ptr().cast(),
            0xA9F0_C7E3_951A_62E2,
            &rect
        )
        .is_null());

        // First custom cover lookup uploads once and wraps with txd_slot=0x3FFFFF, ttdb_hash=0
        let img1 = resolve_ttdb_fn(
            loader_buf.as_mut_ptr().cast(),
            movie_buf.as_mut_ptr().cast(),
            ui_out_v1.field_08,
            &rect,
        );
        assert_eq!(img1 as usize, 0x0001_0000_0010_0008);
        assert_eq!(INIT_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(CREATE_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(WRAP_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(LAST_FIRST_PIXEL_R.load(Ordering::SeqCst), 0xAA);
        assert_eq!(LAST_WRAP_TEX_MGR.load(Ordering::SeqCst), fake_tex_mgr);
        assert_eq!(
            LAST_WRAP_GRC_TEX.load(Ordering::SeqCst),
            0x0001_0000_0010_0000
        );
        assert_eq!(LAST_WRAP_MOVIE_ID.load(Ordering::SeqCst), 0x0042);
        assert_eq!(LAST_WRAP_TXD_SLOT.load(Ordering::SeqCst), 0x003F_FFFF);
        assert_eq!(LAST_WRAP_TTDB_HASH.load(Ordering::SeqCst), 0);

        // Repeat lookup with same cover generation reuses cached grcTexture without re-uploading!
        let img1_again = resolve_ttdb_fn(
            loader_buf.as_mut_ptr().cast(),
            movie_buf.as_mut_ptr().cast(),
            ui_out_v1.field_08,
            &rect,
        );
        assert_eq!(img1_again, img1);
        assert_eq!(CREATE_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(WRAP_CALLS.load(Ordering::SeqCst), 2);
        assert_eq!(RELEASE_CALLS.load(Ordering::SeqCst), 0);

        // Hot-reload new cover (pixel R = 0x55): rotates hash, uploads v2, deferred-releases v1!
        let cover_v2 = CoverImage {
            width: COVER_SIZE,
            height: COVER_SIZE,
            rgba: vec![0x55u8; (COVER_SIZE * COVER_SIZE * 4) as usize],
        };
        hook.upload_slot_cover(0, &cover_v2);
        let mut ui_out_v2 = StationUiEntry::default();
        ui_fn(0x8F99_89F8, &mut ui_out_v2);
        assert_eq!(ui_out_v2.field_08, custom_cover_ttdb_hash(0, 2).unwrap());
        assert_ne!(ui_out_v2.field_08, ui_out_v1.field_08);

        let img2 = resolve_ttdb_fn(
            loader_buf.as_mut_ptr().cast(),
            movie_buf.as_mut_ptr().cast(),
            ui_out_v2.field_08,
            &rect,
        );
        assert_eq!(img2 as usize, 0x0001_0000_0010_0108);
        assert_eq!(CREATE_CALLS.load(Ordering::SeqCst), 2);
        assert_eq!(LAST_FIRST_PIXEL_R.load(Ordering::SeqCst), 0x55);
        assert_eq!(RELEASE_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(
            LAST_RELEASED_PTR.load(Ordering::SeqCst),
            0x0001_0000_0010_0000
        );
    }

    let hits = hook.override_hit_counts();
    assert_eq!(hits.cover_lookup_hits, 1);
    assert_eq!(hits.cover_loader_start_hits, 1);
    assert_eq!(hits.cover_loader_ready_hits, 1);
    assert_eq!(hits.cover_dim_hits, 1);
    assert_eq!(hits.cover_upload_count, 2);
    assert_eq!(hits.cover_resolve_hits, 3);

    // Dropping the hook deferred-releases the remaining v2 texture cleanly!
    drop(hook);
    assert_eq!(RELEASE_CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(
        LAST_RELEASED_PTR.load(Ordering::SeqCst),
        0x0001_0000_0010_0100
    );

    unsafe {
        VirtualFree(base as *mut core::ffi::c_void, 0, MEM_RELEASE);
    }
}

#[test]
fn test_native_latin_font7_tags_and_bounded_truncation() {
    // Matches Rockstar's exact stock Chinese GXT2 formatting for Latin/digit runs.
    assert_eq!(
        apply_native_latin_font_tags("非洲乐行FM", true),
        "非洲乐行~fo|FontName=$font7~FM~fo~"
    );
    assert_eq!(
        apply_native_latin_font_tags("V摇滚", true),
        "~fo|FontName=$font7~V~fo~摇滚"
    );
    assert_eq!(
        apply_native_latin_font_tags("VCRR", true),
        "~fo|FontName=$font7~VCRR~fo~"
    );
    assert_eq!(
        apply_native_latin_font_tags("自定义电台 1", true),
        "自定义电台 ~fo|FontName=$font7~1~fo~"
    );
    assert_eq!(
        apply_native_latin_font_tags("Blinding Lights", true),
        "~fo|FontName=$font7~Blinding Lights~fo~"
    );
    assert_eq!(
        apply_native_latin_font_tags("The Weeknd", true),
        "~fo|FontName=$font7~The Weeknd~fo~"
    );
    assert_eq!(
        apply_native_latin_font_tags("N011 & Ayjay Bobo ft. Monochrome", true),
        "~fo|FontName=$font7~N011 & Ayjay Bobo ft. Monochrome~fo~"
    );

    // Pure CJK and CJK banners stay completely untagged in the native Chinese font.
    assert_eq!(
        apply_native_latin_font_tags("乡村民谣电台", true),
        "乡村民谣电台"
    );
    assert_eq!(
        apply_native_latin_font_tags("周杰伦, 费玉清", true),
        "周杰伦, 费玉清"
    );
    assert_eq!(
        apply_native_latin_font_tags("[单曲循环] 夜行艺术家", true),
        "[单曲循环] 夜行艺术家"
    );

    // Mixed CJK + Latin titles, multi-artist lists, and status banners keep boundary punctuation clean.
    assert_eq!(
        apply_native_latin_font_tags("[随机] The Weeknd", true),
        "[随机] ~fo|FontName=$font7~The Weeknd~fo~"
    );
    assert_eq!(
        apply_native_latin_font_tags("[Paused] The Weeknd", true),
        "~fo|FontName=$font7~[Paused] The Weeknd~fo~"
    );
    assert_eq!(
        apply_native_latin_font_tags("[Paused] 周杰伦", true),
        "~fo|FontName=$font7~[Paused]~fo~ 周杰伦"
    );
    assert_eq!(
        apply_native_latin_font_tags("夜曲 (Nocturne)", true),
        "夜曲 ~fo|FontName=$font7~(Nocturne)~fo~"
    );
    assert_eq!(
        apply_native_latin_font_tags("周杰伦, Jay Chou", true),
        "周杰伦, ~fo|FontName=$font7~Jay Chou~fo~"
    );
    assert_eq!(
        apply_native_latin_font_tags("周杰伦 (feat. 费玉清)", true),
        "周杰伦 (~fo|FontName=$font7~feat.~fo~ 费玉清)"
    );
    assert_eq!(
        apply_native_latin_font_tags("Café Tacvba", true),
        "~fo|FontName=$font7~Café Tacvba~fo~"
    );
    // Literal `~` in track metadata is neutralized to `-` so Scaleform markup never breaks.
    assert_eq!(
        apply_native_latin_font_tags("Love ~ Live", true),
        "~fo|FontName=$font7~Love - Live~fo~"
    );
    // Already-tagged strings and non-CJK builds pass through unchanged.
    assert_eq!(
        apply_native_latin_font_tags("大围栏~fo|FontName=$font7~FM~fo~", true),
        "大围栏~fo|FontName=$font7~FM~fo~"
    );
    assert_eq!(
        apply_native_latin_font_tags("Blinding Lights", false),
        "Blinding Lights"
    );

    // Bounded formatting must NEVER exceed max_bytes or leave an unclosed `~fo|FontName=$font7~` tag.
    let long_ascii = "A".repeat(300);
    let bounded = format_hud_field_bounded(&long_ascii, true, 255);
    assert_eq!(bounded.len(), 255);
    assert!(bounded.starts_with(NATIVE_LATIN_FONT_OPEN));
    assert!(bounded.ends_with(NATIVE_LATIN_FONT_CLOSE));
    assert_eq!(bounded.matches(NATIVE_LATIN_FONT_OPEN).count(), 1);
    assert_eq!(bounded.matches(NATIVE_LATIN_FONT_CLOSE).count(), 1);

    // Tight boundary right below tag overhead omits the partial tag rather than emitting broken markup.
    let tight = format_hud_field_bounded("中文ABCDEF", true, 12);
    assert_eq!(tight, "中文");
    assert!(tight.len() <= 12);
}
