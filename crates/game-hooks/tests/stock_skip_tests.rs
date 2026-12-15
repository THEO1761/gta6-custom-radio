use core::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Mutex;

use game_hooks::audio_hook::HookError;
use game_hooks::sigscan::{count_matches, parse_pe64_sections, scan_bytes};
use game_hooks::stations::{ResolvedGlobals, StationTableHook};
use game_hooks::stock_skip::{
    classify_station_hash, compute_next_track_delta_secs, is_talk_station_hash, SkipOutcome,
    StockSkipController, StockStationKind, SIG_RADIO_ADD_TIME_OFFSET, SIG_RADIO_GET_CURRENT_TRACK,
    SIG_RADIO_SEEK_TRACK_TIME, SIG_TRACK_GET_DURATION, SIG_TRACK_GET_POSITION, TALK_STATION_HASHES,
};
use input_mapper::RadioAction;

static MOCK_LOCK: Mutex<()> = Mutex::new(());

static ADD_CALLS: AtomicUsize = AtomicUsize::new(0);
static SEEK_CALLS: AtomicUsize = AtomicUsize::new(0);
static GET_TRACK_CALLS: AtomicUsize = AtomicUsize::new(0);
static GET_DUR_CALLS: AtomicUsize = AtomicUsize::new(0);
static GET_POS_CALLS: AtomicUsize = AtomicUsize::new(0);

static LAST_STATION_PTR: AtomicUsize = AtomicUsize::new(0);
static LAST_DELTA_BITS: AtomicU64 = AtomicU64::new(0);
static LAST_SEEK_BITS: AtomicU64 = AtomicU64::new(0);

static MOCK_TRACK_PTR: AtomicUsize = AtomicUsize::new(0);
static MOCK_DUR_BITS: AtomicU64 = AtomicU64::new(0);
static MOCK_POS_BITS: AtomicU64 = AtomicU64::new(0);
static MOCK_ADD_RET: AtomicU8 = AtomicU8::new(1);
static MOCK_SEEK_RET: AtomicU8 = AtomicU8::new(1);

fn reset_mocks() {
    ADD_CALLS.store(0, Ordering::SeqCst);
    SEEK_CALLS.store(0, Ordering::SeqCst);
    GET_TRACK_CALLS.store(0, Ordering::SeqCst);
    GET_DUR_CALLS.store(0, Ordering::SeqCst);
    GET_POS_CALLS.store(0, Ordering::SeqCst);
    LAST_STATION_PTR.store(0, Ordering::SeqCst);
    LAST_DELTA_BITS.store(0, Ordering::SeqCst);
    LAST_SEEK_BITS.store(0, Ordering::SeqCst);
    MOCK_TRACK_PTR.store(0, Ordering::SeqCst);
    MOCK_DUR_BITS.store(180.0f64.to_bits(), Ordering::SeqCst);
    MOCK_POS_BITS.store(45.0f64.to_bits(), Ordering::SeqCst);
    MOCK_ADD_RET.store(1, Ordering::SeqCst);
    MOCK_SEEK_RET.store(1, Ordering::SeqCst);
}

unsafe extern "C" fn mock_add_time_offset(station: *mut u8, delta_seconds: f64) -> u8 {
    ADD_CALLS.fetch_add(1, Ordering::SeqCst);
    LAST_STATION_PTR.store(station as usize, Ordering::SeqCst);
    LAST_DELTA_BITS.store(delta_seconds.to_bits(), Ordering::SeqCst);
    MOCK_ADD_RET.load(Ordering::SeqCst)
}

unsafe extern "C" fn mock_seek_track_time(station: *mut u8, target_seconds: f64) -> u8 {
    SEEK_CALLS.fetch_add(1, Ordering::SeqCst);
    LAST_STATION_PTR.store(station as usize, Ordering::SeqCst);
    LAST_SEEK_BITS.store(target_seconds.to_bits(), Ordering::SeqCst);
    MOCK_SEEK_RET.load(Ordering::SeqCst)
}

unsafe extern "C" fn mock_get_current_track(station: *mut u8) -> *mut u8 {
    GET_TRACK_CALLS.fetch_add(1, Ordering::SeqCst);
    LAST_STATION_PTR.store(station as usize, Ordering::SeqCst);
    MOCK_TRACK_PTR.load(Ordering::SeqCst) as *mut u8
}

unsafe extern "C" fn mock_track_get_duration(_track: *mut u8) -> f64 {
    GET_DUR_CALLS.fetch_add(1, Ordering::SeqCst);
    f64::from_bits(MOCK_DUR_BITS.load(Ordering::SeqCst))
}

unsafe extern "C" fn mock_track_get_position(_track: *mut u8) -> f64 {
    GET_POS_CALLS.fetch_add(1, Ordering::SeqCst);
    f64::from_bits(MOCK_POS_BITS.load(Ordering::SeqCst))
}

fn mock_controller() -> StockSkipController {
    // SAFETY: All 5 mock callbacks are valid `extern "C"` functions matching the RAGE x64 ABI.
    unsafe {
        StockSkipController::from_raw_fns(
            mock_add_time_offset,
            mock_seek_track_time,
            mock_get_current_track,
            mock_track_get_duration,
            mock_track_get_position,
        )
    }
}

fn ref_joaat_lower(name: &str) -> u32 {
    let mut hash: u32 = 0;
    for b in name.bytes() {
        let lower = b.to_ascii_lowercase();
        hash = hash.wrapping_add(u32::from(lower));
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash = hash.wrapping_add(hash << 15);
    hash
}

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

#[test]
fn test_talk_stations_wktt_and_wipe_ignore_next_prev() {
    let _guard = MOCK_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    reset_mocks();

    let expected_talk_hashes = [
        0xCBCA_9AA8,
        0x8AA1_5692,
        ref_joaat_lower("WKTT"),
        ref_joaat_lower("RADIO_WKTT"),
        ref_joaat_lower("THE_WIPE"),
        ref_joaat_lower("RADIO_THE_WIPE"),
    ];
    for hash in expected_talk_hashes {
        assert!(
            TALK_STATION_HASHES.contains(&hash),
            "TALK_STATION_HASHES missing 0x{hash:08x}"
        );
        assert!(is_talk_station_hash(hash));
        assert_eq!(classify_station_hash(hash, None), StockStationKind::Talk);
    }

    assert!(!is_talk_station_hash(0x1234_5678));
    assert_eq!(
        classify_station_hash(0x1234_5678, None),
        StockStationKind::Music
    );

    let ctrl = mock_controller();
    let hooks = StationTableHook::default();
    let mut fake_station = [0u8; 64];
    let station_ptr = fake_station.as_mut_ptr() as usize;

    for hash in expected_talk_hashes {
        let kind = ctrl.classify_station(hash, &hooks);
        assert_eq!(kind, StockStationKind::Talk);
        assert_eq!(
            ctrl.handle_action(kind, RadioAction::NextTrack, Some(station_ptr)),
            SkipOutcome::IgnoredTalkStation
        );
        assert_eq!(
            ctrl.handle_action(kind, RadioAction::PrevTrack, Some(station_ptr)),
            SkipOutcome::IgnoredTalkStation
        );
        assert_eq!(
            ctrl.handle_action(kind, RadioAction::PauseResume, Some(station_ptr)),
            SkipOutcome::Unhandled
        );
    }

    assert_eq!(ADD_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(SEEK_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(GET_TRACK_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(GET_DUR_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(GET_POS_CALLS.load(Ordering::SeqCst), 0);
}

#[test]
fn test_stock_music_next_invokes_native_and_prev_falls_back_cleanly() {
    let _guard = MOCK_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    reset_mocks();

    let ctrl = mock_controller();
    let hooks = StationTableHook::default();
    let music_hash = 0x55AA_1122u32;
    let kind = ctrl.classify_station(music_hash, &hooks);
    assert_eq!(kind, StockStationKind::Music);

    let mut fake_station = [0u8; 64];
    let mut fake_track = [0u8; 64];
    let station_ptr = fake_station.as_mut_ptr() as usize;
    let track_ptr = fake_track.as_mut_ptr() as usize;

    MOCK_TRACK_PTR.store(track_ptr, Ordering::SeqCst);
    MOCK_DUR_BITS.store(200.0f64.to_bits(), Ordering::SeqCst);
    MOCK_POS_BITS.store(50.0f64.to_bits(), Ordering::SeqCst);

    // NextTrack queries track duration/pos and invokes AddTimeOffset(station, 200 - 50 + 1 = 151.0).
    let outcome = ctrl.handle_action(kind, RadioAction::NextTrack, Some(station_ptr));
    assert_eq!(outcome, SkipOutcome::DispatchedNativeNext);
    assert_eq!(GET_TRACK_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(GET_DUR_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(GET_POS_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(ADD_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(LAST_STATION_PTR.load(Ordering::SeqCst), station_ptr);
    let delta = f64::from_bits(LAST_DELTA_BITS.load(Ordering::SeqCst));
    assert!((delta - 151.0).abs() < 1e-6);

    // NextTrack with null current track falls back to 300.0s advance.
    MOCK_TRACK_PTR.store(0, Ordering::SeqCst);
    let outcome_null_track = ctrl.handle_action(kind, RadioAction::NextTrack, Some(station_ptr));
    assert_eq!(outcome_null_track, SkipOutcome::DispatchedNativeNext);
    assert_eq!(ADD_CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(GET_DUR_CALLS.load(Ordering::SeqCst), 1);
    let delta_null = f64::from_bits(LAST_DELTA_BITS.load(Ordering::SeqCst));
    assert!((delta_null - 300.0).abs() < 1e-6);

    // NextTrack when native AddTimeOffset returns 0 -> Unhandled.
    MOCK_ADD_RET.store(0, Ordering::SeqCst);
    assert_eq!(
        ctrl.handle_action(kind, RadioAction::NextTrack, Some(station_ptr)),
        SkipOutcome::Unhandled
    );

    // PrevTrack calls SeekToTrackTime(station, 0.0) and returns FallbackRestartTrack when != 0.
    let prev_outcome = ctrl.handle_action(kind, RadioAction::PrevTrack, Some(station_ptr));
    assert_eq!(prev_outcome, SkipOutcome::FallbackRestartTrack);
    assert_eq!(SEEK_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(LAST_STATION_PTR.load(Ordering::SeqCst), station_ptr);
    let seek_pos = f64::from_bits(LAST_SEEK_BITS.load(Ordering::SeqCst));
    assert!(seek_pos.abs() < 1e-9);

    // PrevTrack when SeekToTrackTime returns 0 -> Unhandled.
    MOCK_SEEK_RET.store(0, Ordering::SeqCst);
    assert_eq!(
        ctrl.handle_action(kind, RadioAction::PrevTrack, Some(station_ptr)),
        SkipOutcome::Unhandled
    );

    // Invalid/missing station pointers & non-skip actions return Unhandled safely.
    assert_eq!(
        ctrl.handle_action(kind, RadioAction::NextTrack, None),
        SkipOutcome::Unhandled
    );
    assert_eq!(
        ctrl.handle_action(kind, RadioAction::PrevTrack, Some(0x1000)),
        SkipOutcome::Unhandled
    );
    assert_eq!(
        ctrl.handle_action(kind, RadioAction::PauseResume, Some(station_ptr)),
        SkipOutcome::Unhandled
    );
    assert_eq!(
        ctrl.handle_action(kind, RadioAction::CycleMode, Some(station_ptr)),
        SkipOutcome::Unhandled
    );
}

#[test]
fn test_unmapped_and_sentinel_pointers_fail_safely() {
    let _guard = MOCK_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    reset_mocks();

    let ctrl = mock_controller();

    // Unmapped user address (0x2_0000) and kernel/sentinel address (usize::MAX) must be rejected
    // before invoking any native callback.
    for bad_station in [Some(0x2_0000), Some(usize::MAX)] {
        assert_eq!(
            ctrl.handle_action(StockStationKind::Music, RadioAction::NextTrack, bad_station),
            SkipOutcome::Unhandled
        );
        assert_eq!(
            ctrl.handle_action(StockStationKind::Music, RadioAction::PrevTrack, bad_station),
            SkipOutcome::Unhandled
        );
    }
    assert_eq!(ADD_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(SEEK_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(GET_TRACK_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(GET_DUR_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(GET_POS_CALLS.load(Ordering::SeqCst), 0);

    // Valid station pointer whose GetCurrentTrack returns an unreadable/sentinel track pointer
    // must fall back to 300.0 without calling GetDuration or GetPosition.
    let mut dummy_station = [0u8; 64];
    let station_ptr = dummy_station.as_mut_ptr() as usize;
    for bad_track in [0x2_0000usize, usize::MAX] {
        MOCK_TRACK_PTR.store(bad_track, Ordering::SeqCst);
        let outcome = ctrl.handle_action(
            StockStationKind::Music,
            RadioAction::NextTrack,
            Some(station_ptr),
        );
        assert_eq!(outcome, SkipOutcome::DispatchedNativeNext);
        let delta = f64::from_bits(LAST_DELTA_BITS.load(Ordering::SeqCst));
        assert!((delta - 300.0).abs() < 1e-6);
    }
    assert_eq!(GET_TRACK_CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(GET_DUR_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(GET_POS_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(ADD_CALLS.load(Ordering::SeqCst), 2);
}

#[test]
fn test_custom_slot_returns_unhandled_for_stock_skip() {
    let _guard = MOCK_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    reset_mocks();

    let mut image = vec![0u8; 0x2000];
    let mgr_ptr_rva = 0x100usize;
    let mut mgr_buf = vec![0u8; 0x1000];
    let mut station_bufs = vec![vec![0u8; 0x400]; 25];
    let mut settings_bufs = vec![vec![0u8; 64]; 25];

    for i in 0..25usize {
        let (flags, hash, wheel_order, tracklists) = match i {
            22 => (0x0000_0006u32, 0x914C_61B6u32, 17_000u32, 1u32),
            23 => (0x0000_0012u32, 0x8F99_89F8u32, 22_000u32, 1u32),
            24 => (0x0000_0012u32, 0x5A9B_F03Cu32, 23_000u32, 1u32),
            _ => (0x0000_0002u32, 0x1000_0000 + i as u32, i as u32 * 100, 1u32),
        };
        settings_bufs[i][0x01..0x05].copy_from_slice(&flags.to_le_bytes());
        settings_bufs[i][0x08..0x0C].copy_from_slice(&hash.to_le_bytes());
        settings_bufs[i][0x0C..0x10].copy_from_slice(&wheel_order.to_le_bytes());
        settings_bufs[i][0x3C..0x40].copy_from_slice(&tracklists.to_le_bytes());
        let set_ptr = settings_bufs[i].as_ptr() as usize;
        station_bufs[i][0x360..0x368].copy_from_slice(&set_ptr.to_le_bytes());
        let st_ptr = station_bufs[i].as_ptr() as usize;
        mgr_buf[0x40 + i * 8..0x48 + i * 8].copy_from_slice(&st_ptr.to_le_bytes());
    }
    mgr_buf[0x840..0x844].copy_from_slice(&25i32.to_le_bytes());
    mgr_buf[0x964..0x968].copy_from_slice(&22i32.to_le_bytes());
    let mgr_ptr = mgr_buf.as_ptr() as usize;
    image[mgr_ptr_rva..mgr_ptr_rva + 8].copy_from_slice(&mgr_ptr.to_le_bytes());

    let resolved = ResolvedGlobals {
        game_base: image.as_ptr() as usize,
        image_size: image.len(),
        radio_init_class_rva: 0,
        radio_mgr_init_rva: 0,
        radio_submix_init_rva: 0,
        radio_stations_fmt_rva: 0,
        radio_mgr_ptr_rva: mgr_ptr_rva as u32,
        submix_reg_rva: 0,
        mixer_device_ptr_rva: 0,
        radio_m_fmt_rva: 0,
    };

    let mut station_hook = StationTableHook::new(Some(resolved.clone()));
    let activated = station_hook
        .activate_custom_slots(&resolved, 2)
        .expect("activate 2 custom slots");
    assert_eq!(activated.slots.len(), 2);

    let ctrl = mock_controller();
    // Unlocked hidden station idx=22 remains a stock Music station (not hijacked).
    assert_eq!(
        ctrl.classify_station(0x914C_61B6, &station_hook),
        StockStationKind::Music
    );
    let kind0 = ctrl.classify_station(0x8F99_89F8, &station_hook);
    let kind1 = ctrl.classify_station(0x5A9B_F03C, &station_hook);
    assert_eq!(kind0, StockStationKind::Custom(0));
    assert_eq!(kind1, StockStationKind::Custom(1));

    let st23_ptr = station_bufs[23].as_ptr() as usize;
    assert_eq!(
        ctrl.handle_action(kind0, RadioAction::NextTrack, Some(st23_ptr)),
        SkipOutcome::Unhandled
    );
    assert_eq!(
        ctrl.handle_action(kind1, RadioAction::PrevTrack, Some(st23_ptr)),
        SkipOutcome::Unhandled
    );
    assert_eq!(ADD_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(SEEK_CALLS.load(Ordering::SeqCst), 0);

    activated.restore();
}

#[test]
fn test_compute_next_track_delta_clamps_and_handles_nan() {
    assert!((compute_next_track_delta_secs(180.0, 45.0) - 136.0).abs() < 1e-9);
    assert!((compute_next_track_delta_secs(180.0, 180.0) - 1.0).abs() < 1e-9);
    assert!((compute_next_track_delta_secs(180.0, 210.0) - 1.0).abs() < 1e-9);
    assert!((compute_next_track_delta_secs(1200.0, 10.0) - 600.0).abs() < 1e-9);

    assert!((compute_next_track_delta_secs(f64::NAN, 10.0) - 300.0).abs() < 1e-9);
    assert!((compute_next_track_delta_secs(180.0, f64::NAN) - 300.0).abs() < 1e-9);
    assert!((compute_next_track_delta_secs(f64::INFINITY, 10.0) - 300.0).abs() < 1e-9);
    assert!((compute_next_track_delta_secs(180.0, f64::INFINITY) - 300.0).abs() < 1e-9);
    assert!((compute_next_track_delta_secs(0.0, 0.0) - 300.0).abs() < 1e-9);
    assert!((compute_next_track_delta_secs(-10.0, 0.0) - 300.0).abs() < 1e-9);
    assert!((compute_next_track_delta_secs(180.0, -1.0) - 300.0).abs() < 1e-9);
}

#[test]
fn test_stock_skip_install_and_active_tuned_station_info() {
    let mut image =
        build_synthetic_pe64_image(0x4000, &[(b".text\0\0\0", 0x1000, 0x2000, 0x6000_0020)]);
    assert!(matches!(
        StockSkipController::install(image.as_ptr() as usize, image.len()),
        Err(HookError::SignatureMismatch(_))
    ));

    let offsets = [0x1000usize, 0x1200, 0x1400, 0x1600, 0x1800];
    let sigs = [
        &SIG_RADIO_ADD_TIME_OFFSET,
        &SIG_RADIO_SEEK_TRACK_TIME,
        &SIG_RADIO_GET_CURRENT_TRACK,
        &SIG_TRACK_GET_DURATION,
        &SIG_TRACK_GET_POSITION,
    ];
    for (&off, sig) in offsets.iter().zip(sigs.iter()) {
        image[off..off + sig.bytes.len()].copy_from_slice(sig.bytes);
    }

    let installed = StockSkipController::install(image.as_ptr() as usize, image.len())
        .expect("StockSkipController::install on synthetic PE64 with all 5 signatures");
    let _ = installed;

    // Missing any 1 signature must fail cleanly with SignatureMismatch.
    image[0x1800] ^= 0xFF;
    assert!(matches!(
        StockSkipController::install(image.as_ptr() as usize, image.len()),
        Err(HookError::SignatureMismatch(_))
    ));

    // Verify active_tuned_station_info reads first non-null hardware slot safely.
    let mut data_img = vec![0u8; 0x200];
    let mgr_ptr_rva = 0x80usize;
    let mut mgr_buf = vec![0u8; 0x1000];
    let mut station_buf = vec![0u8; 0x400];
    let mut settings_buf = [0u8; 64];
    settings_buf[0x08..0x0C].copy_from_slice(&0xCBCA_9AA8u32.to_le_bytes());
    let settings_ptr = settings_buf.as_ptr() as usize;
    station_buf[0x360..0x368].copy_from_slice(&settings_ptr.to_le_bytes());
    let station_ptr = station_buf.as_ptr() as usize;
    let mgr_ptr = mgr_buf.as_ptr() as usize;
    data_img[mgr_ptr_rva..mgr_ptr_rva + 8].copy_from_slice(&mgr_ptr.to_le_bytes());

    let resolved = ResolvedGlobals {
        game_base: data_img.as_ptr() as usize,
        image_size: data_img.len(),
        radio_init_class_rva: 0,
        radio_mgr_init_rva: 0,
        radio_submix_init_rva: 0,
        radio_stations_fmt_rva: 0,
        radio_mgr_ptr_rva: mgr_ptr_rva as u32,
        submix_reg_rva: 0,
        mixer_device_ptr_rva: 0,
        radio_m_fmt_rva: 0,
    };

    let hook = StationTableHook::new(Some(resolved));
    assert_eq!(hook.active_tuned_station_info(), None);

    // Put invalid low pointer in slot 0 and valid station pointer in slot 2.
    mgr_buf[0x980..0x988].copy_from_slice(&0x100usize.to_le_bytes());
    mgr_buf[0x980 + 2 * 0x10..0x980 + 2 * 0x10 + 8].copy_from_slice(&station_ptr.to_le_bytes());
    assert_eq!(
        hook.active_tuned_station_info(),
        Some((station_ptr, 0xCBCA_9AA8))
    );
}

#[test]
fn test_stock_skip_signatures_match_uniquely_on_local_binary() {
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

    for (name, sig, expected_rva) in [
        (
            "SIG_RADIO_ADD_TIME_OFFSET",
            &SIG_RADIO_ADD_TIME_OFFSET,
            0x0243_D2D0u64,
        ),
        (
            "SIG_RADIO_SEEK_TRACK_TIME",
            &SIG_RADIO_SEEK_TRACK_TIME,
            0x0246_0B30u64,
        ),
        (
            "SIG_RADIO_GET_CURRENT_TRACK",
            &SIG_RADIO_GET_CURRENT_TRACK,
            0x0510_3000u64,
        ),
        (
            "SIG_TRACK_GET_DURATION",
            &SIG_TRACK_GET_DURATION,
            0x04FC_4550u64,
        ),
        (
            "SIG_TRACK_GET_POSITION",
            &SIG_TRACK_GET_POSITION,
            0x051D_3B90u64,
        ),
    ] {
        assert_eq!(
            count_matches(&text_bytes, sig),
            1,
            "{name} must match exactly once in .text"
        );
        let off = scan_bytes(&text_bytes, sig).expect("sig match missing");
        let rva = text.virtual_address as u64 + off as u64;
        assert_eq!(rva, expected_rva, "{name} RVA mismatch");
        assert_eq!(sig.known_rva_v1021 as u64, expected_rva);
    }
}
