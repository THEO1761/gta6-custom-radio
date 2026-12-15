use std::f32::consts::TAU;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use game_hooks::audio_hook::{
    are_planar_buffers_disjoint, mix_or_passthrough, HookError, RadioAudioHook,
    SIG_ALLOC_SUBMIX_BUFFERS, SIG_MIX_SUBMIX_OUTPUTS, SIG_SUBMIX_MIX,
};
use game_hooks::sigscan::{count_matches, parse_pe64_sections, scan_bytes, MappedGameModule};
use radio_core::decoder::AudioPipeline;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "gta6_audio_hook_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_stereo_wav_48k(path: &Path, frames: usize, amp_left: f32, amp_right: f32) {
    let sample_rate = 48_000u32;
    let mut pcm = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f32 / sample_rate as f32;
        let s_l = ((TAU * 440.0 * t).sin() * amp_left * 32767.0)
            .round()
            .clamp(-32768.0, 32767.0) as i16;
        let s_r = ((TAU * 660.0 * t).sin() * amp_right * 32767.0)
            .round()
            .clamp(-32768.0, 32767.0) as i16;
        pcm.push(s_l);
        pcm.push(s_r);
    }

    let data_len = (pcm.len() * 2) as u32;
    let riff_len = 36u32 + data_len;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&riff_len.to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    bytes.extend_from_slice(&4u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for s in pcm {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    fs::write(path, bytes).expect("write wav");
}

#[test]
fn test_pcm_mix_helper_passthrough_for_stock_station_and_substitutes_custom_slot() {
    let dir = TempDir::new("mix_helper");
    let wav0 = dir.join("slot0.wav");
    let wav1 = dir.join("slot1.wav");
    write_stereo_wav_48k(&wav0, 9_600, 0.8, 0.4);
    write_stereo_wav_48k(&wav1, 9_600, 0.2, 0.9);

    let (pipe0, cons0) = AudioPipeline::spawn();
    let (pipe1, cons1) = AudioPipeline::spawn();
    pipe0.load_track(Some(wav0));
    pipe1.load_track(Some(wav1));

    // Give decoder threads a brief moment to push initial frames past the 20 ms fade-in.
    let mut consumers = [Some(cons0), Some(cons1)];
    let mut left = [0.25f32; 256];
    let mut right = [-0.5f32; 256];

    // 1. Stock station (None) and out-of-range / missing slot must passthrough untouched.
    assert!(!mix_or_passthrough(
        None,
        &mut consumers,
        &mut left,
        &mut right
    ));
    assert!(left.iter().all(|&x| (x - 0.25).abs() < f32::EPSILON));
    assert!(right.iter().all(|&x| (x + 0.5).abs() < f32::EPSILON));

    assert!(!mix_or_passthrough(
        Some(2),
        &mut consumers,
        &mut left,
        &mut right
    ));
    assert!(left.iter().all(|&x| (x - 0.25).abs() < f32::EPSILON));

    // 2. Custom slot 0 substitutes PCM into out_left/out_right after decoder produces audio.
    let start = Instant::now();
    let mut peak_l = 0.0f32;
    let mut peak_r = 0.0f32;
    while start.elapsed() < Duration::from_secs(3) {
        assert!(mix_or_passthrough(
            Some(0),
            &mut consumers,
            &mut left,
            &mut right
        ));
        peak_l = left.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        peak_r = right.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        if peak_l > 0.5 {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        peak_l > 0.5,
        "expected slot 0 left channel peak > 0.5, got {peak_l}"
    );
    assert!(
        peak_r > 0.2 && peak_r < 0.55,
        "expected slot 0 right peak ~0.4, got {peak_r}"
    );

    // 3. Custom slot 1 independently substitutes its own track.
    let start1 = Instant::now();
    let mut peak1_r = 0.0f32;
    while start1.elapsed() < Duration::from_secs(3) {
        assert!(mix_or_passthrough(
            Some(1),
            &mut consumers,
            &mut left,
            &mut right
        ));
        peak1_r = right.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
        if peak1_r > 0.6 {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        peak1_r > 0.6,
        "expected slot 1 right channel peak > 0.6, got {peak1_r}"
    );

    // 4. Empty consumer slot returns false without touching buffers.
    consumers[1] = None;
    left.fill(0.125);
    right.fill(-0.25);
    assert!(!mix_or_passthrough(
        Some(1),
        &mut consumers,
        &mut left,
        &mut right
    ));
    assert!(left.iter().all(|&x| (x - 0.125).abs() < f32::EPSILON));
    assert!(right.iter().all(|&x| (x + 0.25).abs() < f32::EPSILON));
}

#[test]
fn test_audio_signatures_unique_in_local_binary() {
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
        ("SIG_SUBMIX_MIX", &SIG_SUBMIX_MIX, 0x04E5_9680u64),
        (
            "SIG_MIX_SUBMIX_OUTPUTS",
            &SIG_MIX_SUBMIX_OUTPUTS,
            0x04E5_9960u64,
        ),
        (
            "SIG_ALLOC_SUBMIX_BUFFERS",
            &SIG_ALLOC_SUBMIX_BUFFERS,
            0x0180_E770u64,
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

#[test]
fn test_audio_hook_signature_mismatch_returns_error() {
    let blank = vec![0u8; 0x3000];
    let module = MappedGameModule {
        base: blank.as_ptr() as usize,
        image_size: blank.len(),
        sections: Vec::new(),
    };
    let err = match RadioAudioHook::install(&module, &[], [None, None]) {
        Ok(_) => panic!("expected SignatureMismatch on blank module"),
        Err(err) => err,
    };
    assert!(
        matches!(err, HookError::SignatureMismatch(_)),
        "expected SignatureMismatch, got {err:?}"
    );
}

#[test]
fn test_minhook_detours_mute_radio_m_and_inject_radio_s() {
    use game_hooks::sigscan::PeSection;
    use windows_sys::Win32::System::Memory::{
        VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE,
    };

    let dir = TempDir::new("minhook_live_stub");
    let wav0 = dir.join("custom0.wav");
    write_stereo_wav_48k(&wav0, 9_600, 0.75, 0.5);

    let (pipe0, cons0) = AudioPipeline::spawn();
    pipe0.load_track(Some(wav0));

    // Wait briefly so decoder fills the ring buffer before invoking the simulated mixer callback.
    thread::sleep(Duration::from_millis(80));

    let image_size = 0x3000usize;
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

        // .text at 0x1000..0x2000
        let mix_rva = 0x1000usize;
        code[mix_rva..mix_rva + 16].copy_from_slice(SIG_SUBMIX_MIX.bytes);
        code[mix_rva + 16..mix_rva + 23]
            .copy_from_slice(&[0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E, 0xC3]);

        let out_rva = 0x1200usize;
        code[out_rva..out_rva + 24].copy_from_slice(SIG_MIX_SUBMIX_OUTPUTS.bytes);
        // Complete `48 81` -> `add rsp, 0xA0; pop rbx; pop rdi; pop rsi; ret` at +22 and at jne target +33
        let out_epilogue = [
            0x48, 0x81, 0xC4, 0xA0, 0x00, 0x00, 0x00, 0x5B, 0x5F, 0x5E, 0xC3,
        ];
        code[out_rva + 22..out_rva + 22 + out_epilogue.len()].copy_from_slice(&out_epilogue);
        code[out_rva + 33..out_rva + 33 + out_epilogue.len()].copy_from_slice(&out_epilogue);

        let alloc_rva = 0x1400usize;
        code[alloc_rva..alloc_rva + 16].copy_from_slice(SIG_ALLOC_SUBMIX_BUFFERS.bytes);
        let alloc_epilogue = [0x48, 0x83, 0xC4, 0x20, 0x5B, 0x5F, 0x5E, 0xC3];
        code[alloc_rva + 16..alloc_rva + 16 + alloc_epilogue.len()]
            .copy_from_slice(&alloc_epilogue);
        code[alloc_rva + 0x50..alloc_rva + 0x50 + alloc_epilogue.len()]
            .copy_from_slice(&alloc_epilogue);
    }

    let module = MappedGameModule {
        base,
        image_size,
        sections: vec![PeSection {
            name: ".text".to_owned(),
            virtual_address: 0x1000,
            virtual_size: 0x1000,
            raw_offset: 0x1000,
            raw_size: 0x1000,
            characteristics: 0x6000_0020,
        }],
    };

    // hw_slot 3 -> Radio_M=31, Radio_S=32
    let submix_slots = [(3usize, 29i16, 30i16, 31i16, 32i16)];
    let hook = RadioAudioHook::install(&module, &submix_slots, [Some(cons0), None])
        .expect("MinHook install on synthetic RWX .text should succeed");

    // Map hw_slot 3 to custom_slot 0
    hook.update_hw_slot_mapping([None, None, None, Some(0), None, None, None, None]);

    // Build synthetic Radio_M (id=31) and Radio_S (id=32) submixes
    let mut radio_m_buf = vec![0u8; 0x900];
    let mut radio_s_buf = vec![0u8; 0x900];
    let mut m_ch0 = vec![0.42f32; 256];
    let mut s_left = vec![0.99f32; 256];
    let mut s_right = vec![-0.99f32; 256];

    // Radio_M: num_channels=1, submix_id=31, has_mix_buffers=1, ptr0=&m_ch0
    radio_m_buf[0x7D0..0x7D4].copy_from_slice(&1u32.to_le_bytes());
    radio_m_buf[0x7D4..0x7D8].copy_from_slice(&31u32.to_le_bytes());
    radio_m_buf[0x802] = 1;
    radio_m_buf[0x670..0x678].copy_from_slice(&(m_ch0.as_mut_ptr() as usize).to_le_bytes());

    // Radio_S: num_channels=2, submix_id=32, silent_frames=9, is_silent=1, has_inputs=0, has_mix_buffers=1
    radio_s_buf[0x7D0..0x7D4].copy_from_slice(&2u32.to_le_bytes());
    radio_s_buf[0x7D4..0x7D8].copy_from_slice(&32u32.to_le_bytes());
    radio_s_buf[0x7F0..0x7F4].copy_from_slice(&9u32.to_le_bytes());
    radio_s_buf[0x802] = 1;
    radio_s_buf[0x80A] = 1;
    radio_s_buf[0x80C] = 0;
    radio_s_buf[0x670..0x678].copy_from_slice(&(s_left.as_mut_ptr() as usize).to_le_bytes());
    radio_s_buf[0x678..0x680].copy_from_slice(&(s_right.as_mut_ptr() as usize).to_le_bytes());

    let submix_mix_fn: unsafe extern "system" fn(*mut u8) =
        unsafe { core::mem::transmute(base + 0x1000) };
    let mix_outputs_fn: unsafe extern "system" fn(*mut u8) =
        unsafe { core::mem::transmute(base + 0x1200) };

    // Invoke hooked functions!
    unsafe {
        submix_mix_fn(radio_s_buf.as_mut_ptr());
        mix_outputs_fn(radio_m_buf.as_mut_ptr());
        mix_outputs_fn(radio_s_buf.as_mut_ptr());
    }

    // Verify Radio_S wake flags were cleared/set by detour_submix_mix
    assert_eq!(
        u32::from_le_bytes(radio_s_buf[0x7F0..0x7F4].try_into().unwrap()),
        0
    );
    assert_eq!(radio_s_buf[0x80A], 0);
    assert_eq!(radio_s_buf[0x80C], 1);

    // Verify Radio_M was muted to 0.0
    assert!(m_ch0.iter().all(|&s| s == 0.0));

    // Verify Radio_S received injected audio and incremented frame count
    assert_eq!(hook.injected_frame_count(), 1);
    let peak_s_l = s_left.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
    assert!(
        peak_s_l > 0.01 && peak_s_l < 0.9,
        "expected injected audio in s_left, got {peak_s_l}"
    );

    // Invoke a few more times to ramp past 20 ms fade-in
    for _ in 0..5 {
        unsafe {
            mix_outputs_fn(radio_s_buf.as_mut_ptr());
        }
    }
    assert_eq!(hook.injected_frame_count(), 6);
    let peak_after = s_left.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
    assert!(
        peak_after > 0.4,
        "expected ramped PCM amplitude > 0.4, got {peak_after}"
    );

    // Verify overlapping L/R planar buffers (abs_diff < 1024) are rejected safely without aliasing.
    let mut overlap_buf = vec![0.33f32; 512];
    let overlap_ptr0 = overlap_buf.as_mut_ptr();
    let overlap_ptr1 = unsafe { overlap_buf.as_mut_ptr().add(128) }; // 512 bytes apart (< 1024)
    assert!(!are_planar_buffers_disjoint(overlap_ptr0, overlap_ptr1));
    radio_s_buf[0x670..0x678].copy_from_slice(&(overlap_ptr0 as usize).to_le_bytes());
    radio_s_buf[0x678..0x680].copy_from_slice(&(overlap_ptr1 as usize).to_le_bytes());
    let frames_before_overlap = hook.injected_frame_count();
    unsafe {
        mix_outputs_fn(radio_s_buf.as_mut_ptr());
    }
    assert_eq!(
        hook.injected_frame_count(),
        frames_before_overlap,
        "overlapping planar buffers must be rejected"
    );
    assert!(
        overlap_buf.iter().all(|&s| (s - 0.33).abs() < f32::EPSILON),
        "overlapping planar buffer memory must remain untouched"
    );

    drop(hook);

    // Re-installing after Drop verifies DETOUR_IN_FLIGHT drained to 0, hooks were removed, and HOOK_INSTALLED reset.
    let (_pipe_reinstall, cons_reinstall) = AudioPipeline::spawn();
    let hook2 = RadioAudioHook::install(&module, &submix_slots, [Some(cons_reinstall), None])
        .expect("re-install after Drop must succeed cleanly once DETOUR_IN_FLIGHT == 0");
    drop(hook2);

    unsafe {
        VirtualFree(base as *mut core::ffi::c_void, 0, MEM_RELEASE);
    }
}

#[test]
fn test_are_planar_buffers_disjoint_boundaries() {
    let buf = [0.0f32; 512];
    let p0 = buf.as_ptr();
    assert!(!are_planar_buffers_disjoint(p0, p0));
    assert!(!are_planar_buffers_disjoint(p0, unsafe { p0.add(1) }));
    assert!(!are_planar_buffers_disjoint(p0, unsafe { p0.add(128) }));
    assert!(!are_planar_buffers_disjoint(p0, unsafe { p0.add(255) }));
    assert!(!are_planar_buffers_disjoint(unsafe { p0.add(255) }, p0));
    assert!(are_planar_buffers_disjoint(p0, unsafe { p0.add(256) }));
    assert!(are_planar_buffers_disjoint(unsafe { p0.add(256) }, p0));
}
