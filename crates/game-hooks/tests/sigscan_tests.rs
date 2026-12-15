use game_hooks::sigscan::{
    count_matches, find_game_module, is_readable_range, parse_pe64_sections, resolve_rip_rel32,
    scan_bytes, MappedGameModule, Signature,
};
use game_hooks::stations::{
    HookStatus, StationTableHook, SIG_RADIO_INIT_CLASS, SIG_RADIO_MGR_INIT, SIG_RADIO_SUBMIX_INIT,
};

fn build_synthetic_pe64_image(size: usize, sections: &[(&[u8; 8], u32, u32, u32)]) -> Vec<u8> {
    let mut buf = vec![0u8; size];
    buf[0..2].copy_from_slice(b"MZ");
    let e_lfanew = 0x80usize;
    buf[0x3C..0x40].copy_from_slice(&(e_lfanew as u32).to_le_bytes());

    // PE\0\0 + COFF FileHeader
    buf[e_lfanew..e_lfanew + 4].copy_from_slice(b"PE\0\0");
    buf[e_lfanew + 4..e_lfanew + 6].copy_from_slice(&0x8664u16.to_le_bytes()); // AMD64
    buf[e_lfanew + 6..e_lfanew + 8].copy_from_slice(&(sections.len() as u16).to_le_bytes());
    let opt_size = 240u16;
    buf[e_lfanew + 20..e_lfanew + 22].copy_from_slice(&opt_size.to_le_bytes());

    // OptionalHeader64
    let opt = e_lfanew + 24;
    buf[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes()); // PE32+
    buf[opt + 56..opt + 60].copy_from_slice(&(size as u32).to_le_bytes()); // SizeOfImage
    buf[opt + 60..opt + 64].copy_from_slice(&0x400u32.to_le_bytes()); // SizeOfHeaders

    // Section headers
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

fn write_rip_disp32(
    buf: &mut [u8],
    insn_rva: usize,
    disp_offset: usize,
    next_insn: usize,
    target_rva: usize,
) {
    let disp = (target_rva as isize) - ((insn_rva + next_insn) as isize);
    let disp32 = i32::try_from(disp).expect("disp32 out of i32 range");
    buf[insn_rva + disp_offset..insn_rva + disp_offset + 4].copy_from_slice(&disp32.to_le_bytes());
}

#[test]
fn test_sigscan_wildcard_match_and_rva_check() {
    let sig = Signature {
        bytes: &[
            0x48, 0x8B, 0x0D, 0x00, 0x00, 0x00, 0x00, 0x48, 0x83, 0xEC, 0x20,
        ],
        mask: b"xxx????xxxx",
        known_rva_v1021: 0x0000_1120,
    };

    let mut image = build_synthetic_pe64_image(
        0x10000,
        &[
            (b".text\0\0\0", 0x1000, 0x1000, 0x6000_0020),
            (b".rdata\0\0", 0x2000, 0x1000, 0x4000_0040),
            (b".data\0\0\0", 0x3000, 0xD000, 0xC000_0040),
        ],
    );

    // Place wildcard pattern inside .text with arbitrary disp32 bytes.
    let pat = [
        0x48, 0x8B, 0x0D, 0xAA, 0xBB, 0xCC, 0xDD, 0x48, 0x83, 0xEC, 0x20,
    ];
    image[0x1120..0x1120 + pat.len()].copy_from_slice(&pat);

    let sections = parse_pe64_sections(&image).expect("PE64 sections should parse");
    assert_eq!(sections.len(), 3);
    assert_eq!(sections[0].name, ".text");
    assert_eq!(sections[0].virtual_address, 0x1000);

    let text_slice = &image[0x1000..0x2000];
    let hit = scan_bytes(text_slice, &sig).expect("pattern should match");
    assert_eq!(hit, 0x120);
    assert_eq!(0x1000 + hit as u32, sig.known_rva_v1021);
    assert_eq!(count_matches(text_slice, &sig), 1);

    // Populate all 3 real signatures + synthetic game structs in memory to verify full probe pipeline.
    let sig1_rva = 0x1200usize;
    let sig2_rva = 0x1300usize;
    let sig3_rva = 0x1400usize;
    let str1_rva = 0x2020usize;
    let str3_rva = 0x2060usize;
    let mgr_ptr_rva = 0x3000usize;
    let mixer_ptr_rva = 0x3008usize;
    let submix_reg_rva = 0x3100usize;

    image[str1_rva..str1_rva + 20].copy_from_slice(b"RADIO_STATIONS_%02u\0");
    image[str3_rva..str3_rva + 11].copy_from_slice(b"Radio_M_%d\0");

    image[sig1_rva..sig1_rva + SIG_RADIO_INIT_CLASS.bytes.len()]
        .copy_from_slice(SIG_RADIO_INIT_CLASS.bytes);
    write_rip_disp32(&mut image, sig1_rva, 16, 20, str1_rva);

    image[sig2_rva..sig2_rva + SIG_RADIO_MGR_INIT.bytes.len()]
        .copy_from_slice(SIG_RADIO_MGR_INIT.bytes);
    write_rip_disp32(&mut image, sig2_rva, 17, 21, mgr_ptr_rva);

    image[sig3_rva..sig3_rva + SIG_RADIO_SUBMIX_INIT.bytes.len()]
        .copy_from_slice(SIG_RADIO_SUBMIX_INIT.bytes);
    write_rip_disp32(&mut image, sig3_rva, 8, 12, submix_reg_rva);
    write_rip_disp32(&mut image, sig3_rva, 18, 22, mixer_ptr_rva);
    write_rip_disp32(&mut image, sig3_rva, 28, 32, str3_rva);

    // Synthetic station manager, 2 stations (1 visible, 1 hidden+ondemand), and submix registry
    let mut mgr_buf = vec![0u8; 0x1000];
    let mut st0_buf = vec![0u8; 0x400];
    let mut st1_buf = vec![0u8; 0x400];
    let mut set0_buf = vec![0u8; 64];
    let mut set1_buf = vec![0u8; 64];

    // settings 0: visible, flags=0x00000000, hash=0x11223344, wheel_order=3
    set0_buf[0x01..0x05].copy_from_slice(&0x0000_0000u32.to_le_bytes());
    set0_buf[0x08..0x0C].copy_from_slice(&0x1122_3344u32.to_le_bytes());
    set0_buf[0x0C..0x10].copy_from_slice(&3u32.to_le_bytes());

    // settings 1: hidden ((flags & 0x0C) == 4) + ondemand ((flags & 0x30) == 0x10) -> 0x14
    set1_buf[0x01..0x05].copy_from_slice(&0x0000_0014u32.to_le_bytes());
    set1_buf[0x08..0x0C].copy_from_slice(&0xAABB_CCDDu32.to_le_bytes());
    set1_buf[0x0C..0x10].copy_from_slice(&99u32.to_le_bytes());

    let set0_ptr = set0_buf.as_ptr() as usize;
    let set1_ptr = set1_buf.as_ptr() as usize;
    st0_buf[0x360..0x368].copy_from_slice(&set0_ptr.to_le_bytes());
    st1_buf[0x360..0x368].copy_from_slice(&set1_ptr.to_le_bytes());

    let st0_ptr = st0_buf.as_ptr() as usize;
    let st1_ptr = st1_buf.as_ptr() as usize;
    mgr_buf[0x40..0x48].copy_from_slice(&st0_ptr.to_le_bytes());
    mgr_buf[0x48..0x50].copy_from_slice(&st1_ptr.to_le_bytes());
    mgr_buf[0x840..0x844].copy_from_slice(&2i32.to_le_bytes());
    mgr_buf[0x964..0x968].copy_from_slice(&1i32.to_le_bytes());
    mgr_buf[0x10..0x14].copy_from_slice(&0xCAFE_BABEu32.to_le_bytes());

    let mgr_ptr = mgr_buf.as_ptr() as usize;
    let mixer_ptr = 0x1234_5678usize;
    image[mgr_ptr_rva..mgr_ptr_rva + 8].copy_from_slice(&mgr_ptr.to_le_bytes());
    image[mixer_ptr_rva..mixer_ptr_rva + 8].copy_from_slice(&mixer_ptr.to_le_bytes());

    // Submix slot 0 & slot 7
    image[submix_reg_rva + 0xBEC8..submix_reg_rva + 0xBECA].copy_from_slice(&11i16.to_le_bytes());
    image[submix_reg_rva + 0xBED8..submix_reg_rva + 0xBEDA].copy_from_slice(&12i16.to_le_bytes());
    image[submix_reg_rva + 0xBEE8..submix_reg_rva + 0xBEEA].copy_from_slice(&13i16.to_le_bytes());
    image[submix_reg_rva + 0xBEF8..submix_reg_rva + 0xBEFA].copy_from_slice(&14i16.to_le_bytes());
    image[submix_reg_rva + 0xBEF8 + 7 * 2..submix_reg_rva + 0xBEF8 + 8 * 2]
        .copy_from_slice(&(-1i16).to_le_bytes());

    let module = MappedGameModule {
        base: image.as_ptr() as usize,
        image_size: image.len(),
        sections,
    };
    let status = StationTableHook::probe_module(&module);
    let resolved = match status {
        HookStatus::Active(r) => r,
        HookStatus::Passthrough(reason) => panic!("expected Active, got Passthrough({reason})"),
    };
    assert_eq!(resolved.radio_init_class_rva, sig1_rva as u32);
    assert_eq!(resolved.radio_mgr_init_rva, sig2_rva as u32);
    assert_eq!(resolved.radio_submix_init_rva, sig3_rva as u32);
    assert_eq!(resolved.radio_mgr_ptr_rva, mgr_ptr_rva as u32);
    assert_eq!(resolved.submix_reg_rva, submix_reg_rva as u32);
    assert_eq!(resolved.mixer_device_ptr_rva, mixer_ptr_rva as u32);

    let snap = StationTableHook::snapshot_stations(&resolved).expect("station snapshot expected");
    assert_eq!(snap.mgr_ptr, mgr_ptr);
    assert_eq!(snap.num_stations, 2);
    assert_eq!(snap.num_visible, 1);
    assert_eq!(snap.stations.len(), 2);
    assert_eq!(snap.stations[0].name_hash, 0x1122_3344);
    assert!(!snap.stations[0].hidden);
    assert!(!snap.stations[0].ondemand);
    assert_eq!(snap.stations[0].wheel_order, 3);
    assert_ne!(snap.stations[0].protect, 0);
    assert_eq!(snap.stations[0].hex64.len(), 128);
    assert_eq!(snap.stations[1].name_hash, 0xAABB_CCDD);
    assert!(snap.stations[1].hidden);
    assert!(snap.stations[1].ondemand);

    let submix = StationTableHook::snapshot_submix_indices(&resolved).expect("submix expected");
    assert_eq!(submix.mixer_ptr, mixer_ptr);
    assert_eq!(submix.slots[0].radio_dj_sc, 11);
    assert_eq!(submix.slots[0].radio_dsp, 12);
    assert_eq!(submix.slots[0].radio_m, 13);
    assert_eq!(submix.slots[0].radio_s, 14);
    assert_eq!(submix.slots[7].radio_s, -1);

    let hdr = StationTableHook::snapshot_mgr_header_u32s(mgr_ptr);
    assert!(hdr.contains(&(0x10, 0xCAFE_BABE)));
    assert!(hdr.contains(&(0x840, 2)));

    let hook = StationTableHook::new(Some(resolved));
    assert_eq!(hook.active_custom_slot(), None);
    assert_eq!(hook.is_custom_station_hash(0x1122_3344), None);

    // Keep synthetic buffers alive through assertions
    drop((set0_buf, set1_buf, st0_buf, st1_buf, mgr_buf, image));
}

#[test]
fn test_sigscan_mismatch_triggers_safe_passthrough() {
    let image = build_synthetic_pe64_image(
        0x4000,
        &[
            (b".text\0\0\0", 0x1000, 0x1000, 0x6000_0020),
            (b".rdata\0\0", 0x2000, 0x1000, 0x4000_0040),
        ],
    );
    let sections = parse_pe64_sections(&image).unwrap();
    let module = MappedGameModule {
        base: image.as_ptr() as usize,
        image_size: image.len(),
        sections,
    };

    let status = StationTableHook::probe_module(&module);
    assert!(
        matches!(status, HookStatus::Passthrough(_)),
        "expected safe Passthrough on blank .text, got {status:?}"
    );

    // Missing sections must also passthrough cleanly.
    let empty_module = MappedGameModule {
        base: image.as_ptr() as usize,
        image_size: image.len(),
        sections: Vec::new(),
    };
    assert!(matches!(
        StationTableHook::probe_module(&empty_module),
        HookStatus::Passthrough(_)
    ));

    // Range checks & process scanner must never crash or false-positive in test process.
    assert!(!is_readable_range(0, 8));
    assert!(!is_readable_range(0x1000, 8));
    assert!(!is_readable_range(usize::MAX - 4, 16));
    assert!(is_readable_range(image.as_ptr() as usize, image.len()));
    assert!(find_game_module().is_none());
}

#[test]
fn test_virtual_protect_boundaries_never_read_guard_or_noaccess() {
    use windows_sys::Win32::System::Memory::{
        VirtualAlloc, VirtualFree, VirtualProtect, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE,
        PAGE_GUARD, PAGE_NOACCESS, PAGE_READWRITE,
    };

    let page_size = 0x1000usize;
    let total_size = page_size * 3;
    let base = unsafe {
        VirtualAlloc(
            core::ptr::null(),
            total_size,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READWRITE,
        )
    } as usize;
    assert_ne!(base, 0, "VirtualAlloc failed");

    // Populate page 0 and page 2 with known u32 values.
    unsafe {
        *(base as *mut u32) = 0x1111_2222;
        *((base + page_size * 2) as *mut u32) = 0x3333_4444;
    }

    // Mark middle page as PAGE_NOACCESS.
    let mut old_prot = 0u32;
    let ok = unsafe {
        VirtualProtect(
            (base + page_size) as *const core::ffi::c_void,
            page_size,
            PAGE_NOACCESS,
            &mut old_prot,
        )
    };
    assert_ne!(ok, 0);

    assert!(is_readable_range(base, page_size));
    assert!(!is_readable_range(base + page_size, page_size));
    assert!(!is_readable_range(base, page_size * 2));
    assert!(is_readable_range(base + page_size * 2, page_size));

    // `snapshot_mgr_header_u32s` across page 0 + NOACCESS page 1 must safely skip page 1 without AV.
    let entries = StationTableHook::snapshot_mgr_header_u32s(base);
    assert!(entries.contains(&(0, 0x1111_2222)));
    assert!(!entries
        .iter()
        .any(|(off, _)| *off >= page_size && *off < page_size * 2));

    // Mark middle page as PAGE_READWRITE | PAGE_GUARD and verify guard pages are also rejected.
    let ok_guard = unsafe {
        VirtualProtect(
            (base + page_size) as *const core::ffi::c_void,
            page_size,
            PAGE_READWRITE | PAGE_GUARD,
            &mut old_prot,
        )
    };
    assert_ne!(ok_guard, 0);
    assert!(!is_readable_range(base + page_size, 4));
    assert!(!is_readable_range(base, total_size));

    unsafe {
        VirtualFree(base as *mut core::ffi::c_void, 0, MEM_RELEASE);
    }
}

#[test]
fn test_rip_rel32_resolution_matches_known_rvas() {
    // Sig 1 at 0x01DFF121 -> disp32 at +16 (0x0497A5F7), next_insn at +20 -> 0x0677972C
    let sig1_real: [u8; 20] = [
        0xC5, 0xFC, 0x28, 0x05, 0x97, 0xCA, 0x35, 0x04, 0x48, 0x8D, 0x5C, 0x24, 0x20, 0x48, 0x8D,
        0x15, 0xF7, 0xA5, 0x97, 0x04,
    ];
    assert_eq!(
        resolve_rip_rel32(&sig1_real, 0x01DF_F121, 16, 20),
        Some(0x0677_972C)
    );

    // Sig 2 at 0x02426B13 -> disp32 at +17 (0x087362D0), next_insn at +21 -> 0x0AB5CDF8
    let sig2_real: [u8; 21] = [
        0xE8, 0x18, 0x65, 0x72, 0x03, 0xE8, 0x93, 0x5D, 0x75, 0x03, 0x48, 0x83, 0xC4, 0x20, 0x48,
        0x8B, 0x0D, 0xD0, 0x62, 0x73, 0x08,
    ];
    assert_eq!(
        resolve_rip_rel32(&sig2_real, 0x0242_6B13, 17, 21),
        Some(0x0AB5_CDF8)
    );

    // Sig 3 at 0x025A8150 -> 3 RIP operands
    let sig3_real: [u8; 32] = [
        0x48, 0x8D, 0x7C, 0x24, 0x38, 0x4C, 0x8D, 0x3D, 0x84, 0x01, 0x48, 0x08, 0x45, 0x31, 0xE4,
        0x4C, 0x8B, 0x2D, 0x22, 0xBF, 0x37, 0x08, 0x48, 0x89, 0xF9, 0x48, 0x8D, 0x15, 0x52, 0xD1,
        0x1D, 0x04,
    ];
    assert_eq!(
        resolve_rip_rel32(&sig3_real, 0x025A_8150, 8, 12),
        Some(0x0AA2_82E0)
    );
    assert_eq!(
        resolve_rip_rel32(&sig3_real, 0x025A_8150, 18, 22),
        Some(0x0A92_4088)
    );
    assert_eq!(
        resolve_rip_rel32(&sig3_real, 0x025A_8150, 28, 32),
        Some(0x0678_52C2)
    );

    // Negative displacement (backwards call: E8 FB FF FF FF -> -5 from next_insn)
    let neg_call = [0xE8, 0xFB, 0xFF, 0xFF, 0xFF];
    assert_eq!(resolve_rip_rel32(&neg_call, 0x1005, 1, 5), Some(0x1005));

    // Truncated slice returns None cleanly.
    assert_eq!(resolve_rip_rel32(&[0xE8, 0x00], 0x1000, 1, 5), None);
}

#[test]
fn test_local_game_binary_signatures_match_uniquely() {
    use std::fs::File;
    use std::io::{Read, Seek, SeekFrom};

    let Some(exe_path) = std::env::var_os("GTA6_GAME_EXE").map(std::path::PathBuf::from) else {
        return;
    };
    if !exe_path.is_file() {
        return;
    }

    let mut file = File::open(exe_path).expect("failed to open local game_scarlett_master.exe");
    let mut header = vec![0u8; 4096];
    file.read_exact(&mut header)
        .expect("failed to read PE header");

    let sections = parse_pe64_sections(&header).expect("PE64 sections should parse");
    let text = sections
        .iter()
        .find(|s| s.name == ".text")
        .expect("missing .text section");
    let rdata = sections
        .iter()
        .find(|s| s.name == ".rdata")
        .expect("missing .rdata section");

    assert_eq!(text.virtual_address, 0x0000_1000);
    assert_eq!(rdata.virtual_address, 0x05F4_1000);

    let mut text_bytes = vec![0u8; text.virtual_size as usize];
    file.seek(SeekFrom::Start(text.raw_offset as u64))
        .expect("seek .text failed");
    file.read_exact(&mut text_bytes).expect("read .text failed");

    let mut rdata_bytes = vec![0u8; rdata.virtual_size as usize];
    file.seek(SeekFrom::Start(rdata.raw_offset as u64))
        .expect("seek .rdata failed");
    file.read_exact(&mut rdata_bytes)
        .expect("read .rdata failed");

    // 1. SIG_RADIO_INIT_CLASS
    assert_eq!(count_matches(&text_bytes, &SIG_RADIO_INIT_CLASS), 1);
    let off1 = scan_bytes(&text_bytes, &SIG_RADIO_INIT_CLASS).unwrap();
    let rva1 = text.virtual_address as u64 + off1 as u64;
    assert_eq!(rva1, SIG_RADIO_INIT_CLASS.known_rva_v1021 as u64);
    let str1_rva = resolve_rip_rel32(&text_bytes[off1..], rva1, 16, 20).unwrap();
    assert_eq!(str1_rva, 0x0677_972C);
    let str1_off = (str1_rva - rdata.virtual_address as u64) as usize;
    assert_eq!(
        &rdata_bytes[str1_off..str1_off + 20],
        b"RADIO_STATIONS_%02u\0"
    );

    // 2. SIG_RADIO_MGR_INIT
    assert_eq!(count_matches(&text_bytes, &SIG_RADIO_MGR_INIT), 1);
    let off2 = scan_bytes(&text_bytes, &SIG_RADIO_MGR_INIT).unwrap();
    let rva2 = text.virtual_address as u64 + off2 as u64;
    assert_eq!(rva2, SIG_RADIO_MGR_INIT.known_rva_v1021 as u64);
    let mgr_ptr_rva = resolve_rip_rel32(&text_bytes[off2..], rva2, 17, 21).unwrap();
    assert_eq!(mgr_ptr_rva, 0x0AB5_CDF8);

    // 3. SIG_RADIO_SUBMIX_INIT
    assert_eq!(count_matches(&text_bytes, &SIG_RADIO_SUBMIX_INIT), 1);
    let off3 = scan_bytes(&text_bytes, &SIG_RADIO_SUBMIX_INIT).unwrap();
    let rva3 = text.virtual_address as u64 + off3 as u64;
    assert_eq!(rva3, SIG_RADIO_SUBMIX_INIT.known_rva_v1021 as u64);
    let submix_reg_rva = resolve_rip_rel32(&text_bytes[off3..], rva3, 8, 12).unwrap();
    let mixer_ptr_rva = resolve_rip_rel32(&text_bytes[off3..], rva3, 18, 22).unwrap();
    let str3_rva = resolve_rip_rel32(&text_bytes[off3..], rva3, 28, 32).unwrap();
    assert_eq!(submix_reg_rva, 0x0AA2_82E0);
    assert_eq!(mixer_ptr_rva, 0x0A92_4088);
    assert_eq!(str3_rva, 0x0678_52C2);
    let str3_off = (str3_rva - rdata.virtual_address as u64) as usize;
    assert_eq!(&rdata_bytes[str3_off..str3_off + 11], b"Radio_M_%d\0");
}

#[test]
fn test_activate_custom_slots_double_activation_poll_and_restore() {
    use game_hooks::stations::ResolvedGlobals;

    let mut image = vec![0u8; 0x2000];
    let mgr_ptr_rva = 0x100usize;

    // Build 26 stations: 0..22 stock visible, 22 hidden slot #0 (0x914c61b6),
    // 23 ondemand with 0 tracklists (must be skipped!), 24 ondemand with 2 tracklists (slot #1),
    // 25 ondemand with 1 tracklist.
    let mut mgr_buf = vec![0u8; 0x1000];
    let mut station_bufs = vec![vec![0u8; 0x400]; 26];
    let mut settings_bufs = vec![vec![0u8; 64]; 26];

    for i in 0..26usize {
        let (flags, hash, wheel_order, tracklists) = match i {
            0..=21 => (
                0xAAAA_A002u32,
                0x1000_0000 + i as u32,
                (i as u32 + 1) * 100,
                1u32,
            ),
            22 => (0xAAAA_A006u32, 0x914C_61B6u32, 17_000u32, 0u32),
            23 => (0xAAAA_A012u32, 0x8888_0000u32, 20_000u32, 0u32), // 0 tracklists -> skip
            24 => (0xAAAA_A012u32, 0x8F99_89F8u32, 22_000u32, 2u32), // valid ondemand slot #1
            _ => (0xAAAA_A012u32, 0x9999_0000u32, 23_000u32, 1u32),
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

    mgr_buf[0x840..0x844].copy_from_slice(&26i32.to_le_bytes());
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

    let mut hook = StationTableHook::new(Some(resolved.clone()));
    let activated = hook
        .activate_custom_slots(&resolved, 2)
        .expect("expected 2 custom slots activated alongside unlocked hidden station");
    assert_eq!(activated.orig_num_visible, 22);
    assert_eq!(activated.slots.len(), 2);

    // Hidden station idx=22 is unlocked cleanly WITHOUT being hijacked as a custom slot.
    let unlocked_hidden = activated
        .unlocked_hidden
        .as_ref()
        .expect("expected hidden station idx=22 unlocked");
    assert_eq!(unlocked_hidden.station_index, 22);
    assert_eq!(unlocked_hidden.name_hash, 0x914C_61B6);
    assert_eq!(unlocked_hidden.orig_flags, 0xAAAA_A006);
    assert_eq!(hook.is_custom_station_hash(0x914C_61B6), None);

    // Custom slots 0 & 1 use independent on-demand slots idx=24 and idx=25 (idx=23 skipped for 0 tracklists).
    assert_eq!(activated.slots[0].custom_slot_idx, 0);
    assert_eq!(activated.slots[0].station_index, 24);
    assert_eq!(activated.slots[0].name_hash, 0x8F99_89F8);
    assert_eq!(activated.slots[0].orig_flags, 0xAAAA_A012);
    assert_eq!(activated.slots[0].orig_wheel_order, 22_000);

    assert_eq!(activated.slots[1].custom_slot_idx, 1);
    assert_eq!(activated.slots[1].station_index, 25);
    assert_eq!(activated.slots[1].name_hash, 0x9999_0000);
    assert_eq!(activated.slots[1].orig_flags, 0xAAAA_A012);
    assert_eq!(activated.slots[1].orig_wheel_order, 23_000);

    // Check RAM modifications
    assert_eq!(
        u32::from_le_bytes(settings_bufs[22][0x01..0x05].try_into().unwrap()),
        0xAAAA_A002
    );
    assert_eq!(
        u32::from_le_bytes(settings_bufs[24][0x01..0x05].try_into().unwrap()),
        0xAAAA_A002
    );
    assert_eq!(
        u32::from_le_bytes(settings_bufs[24][0x0C..0x10].try_into().unwrap()),
        24_000
    );
    assert_eq!(
        u32::from_le_bytes(settings_bufs[25][0x01..0x05].try_into().unwrap()),
        0xAAAA_A002
    );
    assert_eq!(
        u32::from_le_bytes(settings_bufs[25][0x0C..0x10].try_into().unwrap()),
        25_000
    );
    // 22 stock + 1 unlocked hidden + 2 custom = 25 visible stations.
    assert_eq!(
        i32::from_le_bytes(mgr_buf[0x964..0x968].try_into().unwrap()),
        25
    );
    // Stock stations 0..=21 untouched!
    assert_eq!(
        u32::from_le_bytes(settings_bufs[0][0x01..0x05].try_into().unwrap()),
        0xAAAA_A002
    );

    assert_eq!(hook.is_custom_station_hash(0x8F99_89F8), Some(0));
    assert_eq!(hook.is_custom_station_hash(0x9999_0000), Some(1));
    assert_eq!(hook.is_custom_station_hash(0x1000_0000), None);

    // Double-activation must not over-increment num_visible!
    let again = hook
        .activate_custom_slots(&resolved, 2)
        .expect("double activation should succeed idempotently");
    assert_eq!(again.slots.len(), 2);
    assert_eq!(
        i32::from_le_bytes(mgr_buf[0x964..0x968].try_into().unwrap()),
        25
    );

    // Poll hardware slots at mgr + 0x980 + hw_slot * 0x10
    let st22_ptr = station_bufs[22].as_ptr() as usize;
    let st24_ptr = station_bufs[24].as_ptr() as usize;
    let st25_ptr = station_bufs[25].as_ptr() as usize;
    let st0_ptr = station_bufs[0].as_ptr() as usize;
    mgr_buf[0x980 + 2 * 0x10..0x980 + 2 * 0x10 + 8].copy_from_slice(&st22_ptr.to_le_bytes());
    mgr_buf[0x980 + 3 * 0x10..0x980 + 3 * 0x10 + 8].copy_from_slice(&st0_ptr.to_le_bytes());
    mgr_buf[0x980 + 5 * 0x10..0x980 + 5 * 0x10 + 8].copy_from_slice(&st25_ptr.to_le_bytes());
    mgr_buf[0x980 + 6 * 0x10..0x980 + 6 * 0x10 + 8].copy_from_slice(&st24_ptr.to_le_bytes());

    // Unlocked hidden station idx=22 maps to None (stock passthrough!), while idx=24 -> Some(0) and idx=25 -> Some(1).
    let mapping = hook.poll_active_hardware_slots(mgr_ptr, &activated);
    assert_eq!(
        mapping,
        [None, None, None, None, None, Some(1), Some(0), None]
    );
    assert_eq!(hook.active_custom_slot(), Some(1));

    // Clear hw slots -> active_custom_slot returns None
    mgr_buf[0x980..0x980 + 8 * 0x10].fill(0);
    let empty_map = hook.poll_active_hardware_slots(mgr_ptr, &activated);
    assert_eq!(empty_map, [None; 8]);
    assert_eq!(hook.active_custom_slot(), None);

    // Unreadable mgr pointer returns [None; 8] safely
    assert_eq!(
        hook.poll_active_hardware_slots(0x1000, &activated),
        [None; 8]
    );

    // Restore volatile edits
    activated.restore();
    assert_eq!(
        u32::from_le_bytes(settings_bufs[22][0x01..0x05].try_into().unwrap()),
        0xAAAA_A006
    );
    assert_eq!(
        u32::from_le_bytes(settings_bufs[24][0x01..0x05].try_into().unwrap()),
        0xAAAA_A012
    );
    assert_eq!(
        u32::from_le_bytes(settings_bufs[24][0x0C..0x10].try_into().unwrap()),
        22_000
    );
    assert_eq!(
        u32::from_le_bytes(settings_bufs[25][0x01..0x05].try_into().unwrap()),
        0xAAAA_A012
    );
    assert_eq!(
        u32::from_le_bytes(settings_bufs[25][0x0C..0x10].try_into().unwrap()),
        23_000
    );
    assert_eq!(
        i32::from_le_bytes(mgr_buf[0x964..0x968].try_into().unwrap()),
        22
    );
}

#[test]
fn test_activate_custom_slots_never_touches_stock_indices_below_22() {
    use game_hooks::stations::ResolvedGlobals;

    let mut image = vec![0u8; 0x2000];
    let mgr_ptr_rva = 0x100usize;
    let mut mgr_buf = vec![0u8; 0x1000];
    let mut station_bufs = vec![vec![0u8; 0x400]; 10];
    let mut settings_bufs = vec![vec![0u8; 64]; 10];

    // Even if stations at idx < 22 carry hidden/ondemand bits or SLOT0 hash, idx < 22 must never unlock.
    for i in 0..10usize {
        let (flags, hash) = if i == 1 {
            (0xAAAA_A006u32, 0x914C_61B6u32)
        } else {
            (0xAAAA_A012u32, 0x8F99_89F8u32)
        };
        settings_bufs[i][0x01..0x05].copy_from_slice(&flags.to_le_bytes());
        settings_bufs[i][0x08..0x0C].copy_from_slice(&hash.to_le_bytes());
        settings_bufs[i][0x3C..0x40].copy_from_slice(&1u32.to_le_bytes());
        let set_ptr = settings_bufs[i].as_ptr() as usize;
        station_bufs[i][0x360..0x368].copy_from_slice(&set_ptr.to_le_bytes());
        let st_ptr = station_bufs[i].as_ptr() as usize;
        mgr_buf[0x40 + i * 8..0x48 + i * 8].copy_from_slice(&st_ptr.to_le_bytes());
    }
    mgr_buf[0x840..0x844].copy_from_slice(&10i32.to_le_bytes());
    mgr_buf[0x964..0x968].copy_from_slice(&8i32.to_le_bytes());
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

    let mut hook = StationTableHook::new(Some(resolved.clone()));
    assert!(hook.activate_custom_slots(&resolved, 2).is_none());
    assert_eq!(
        i32::from_le_bytes(mgr_buf[0x964..0x968].try_into().unwrap()),
        8
    );
}
