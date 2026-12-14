use core::ffi::{c_char, CStr};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

static HOOK_TEST_LOCK: Mutex<()> = Mutex::new(());

use game_hooks::audio_hook::HookError;
use game_hooks::hud_hook::{
    detect_system_cjk_support, format_artist_with_banner, is_cjk_lang_id, mode_banner_tag,
    monotonic_now_ms, sanitize_for_locale, HudMetadataHook, BANNER_DURATION_MS, RELOAD_BANNER_TAG,
    SIG_LOCALISED_STRING_GET,
};
use game_hooks::sigscan::{count_matches, parse_pe64_sections, scan_bytes};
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
    let exe_path = Path::new(r"D:\GTA6\GTA6.Xbox.v1.0.2.1-CYBERLEEK\game_scarlett_master.exe");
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
        assert_eq!(CStr::from_ptr(p_st1).to_str().unwrap(), "Vice Synth");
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
    let long_cjk = format!("A{}", "夜".repeat(100)); // 1 + 300 = 301 bytes -> cuts cleanly at 1 + 84*3 = 253 bytes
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
    assert!(str_title_1.starts_with("A夜"));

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
        assert_eq!(CStr::from_ptr(ptr_title_2).to_str().unwrap(), "Next Song");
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
