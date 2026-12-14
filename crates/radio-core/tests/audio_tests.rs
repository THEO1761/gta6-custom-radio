use std::f32::consts::TAU;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use radio_core::decoder::{AudioConsumer, AudioPipeline};
use radio_core::resample::{HermiteResampler, TARGET_SAMPLE_RATE};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("gta6_radio_audio_{prefix}_{pid}_{id}"));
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

fn write_stereo_wav(
    path: &std::path::Path,
    sample_rate: u32,
    frames: usize,
    freq_hz: f32,
    amp: f32,
) {
    let mut pcm = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f32 / sample_rate as f32;
        let sample = ((TAU * freq_hz * t).sin() * amp * 32767.0)
            .round()
            .clamp(-32768.0, 32767.0) as i16;
        pcm.push(sample);
        pcm.push(sample);
    }

    let data_len = (pcm.len() * 2) as u32;
    let riff_len = 36u32 + data_len;
    let byte_rate = sample_rate * 4;

    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&riff_len.to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&2u16.to_le_bytes()); // stereo
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&byte_rate.to_le_bytes());
    bytes.extend_from_slice(&4u16.to_le_bytes()); // block align
    bytes.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for s in pcm {
        bytes.extend_from_slice(&s.to_le_bytes());
    }

    fs::write(path, bytes).expect("write wav");
}

fn ogg_crc(page: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &byte in page {
        crc ^= (byte as u32) << 24;
        for _ in 0..8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn build_ogg_page(flags: u8, granule: u64, serial: u32, seq: u32, packets: &[&[u8]]) -> Vec<u8> {
    let mut segments = Vec::new();
    let mut body = Vec::new();
    for pkt in packets {
        let mut remaining = pkt.len();
        while remaining >= 255 {
            segments.push(255u8);
            remaining -= 255;
        }
        segments.push(remaining as u8);
        body.extend_from_slice(pkt);
    }

    let mut page = Vec::with_capacity(27 + segments.len() + body.len());
    page.extend_from_slice(b"OggS");
    page.push(0); // stream_structure_version
    page.push(flags);
    page.extend_from_slice(&granule.to_le_bytes());
    page.extend_from_slice(&serial.to_le_bytes());
    page.extend_from_slice(&seq.to_le_bytes());
    page.extend_from_slice(&[0u8; 4]); // CRC placeholder
    page.push(segments.len() as u8);
    page.extend_from_slice(&segments);
    page.extend_from_slice(&body);

    let crc = ogg_crc(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

fn write_minimal_opus(path: &std::path::Path, packet_count: usize) {
    let pre_skip: u16 = 312;
    let mut opus_head = Vec::with_capacity(19);
    opus_head.extend_from_slice(b"OpusHead");
    opus_head.push(1); // version
    opus_head.push(2); // stereo
    opus_head.extend_from_slice(&pre_skip.to_le_bytes());
    opus_head.extend_from_slice(&48_000u32.to_le_bytes());
    opus_head.extend_from_slice(&0i16.to_le_bytes()); // output gain 0 dB
    opus_head.push(0); // mapping family 0

    let mut opus_tags = Vec::new();
    opus_tags.extend_from_slice(b"OpusTags");
    let vendor = b"gta6-test";
    opus_tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    opus_tags.extend_from_slice(vendor);
    opus_tags.extend_from_slice(&0u32.to_le_bytes()); // 0 comments

    // Valid 20 ms 48 kHz CELT stereo frame (960 frames per channel)
    let celt_frame: [u8; 3] = [0xFC, 0xFF, 0xFE];
    let audio_packets: Vec<&[u8]> = vec![&celt_frame; packet_count];
    let total_granule = (packet_count as u64) * 960 - pre_skip as u64;

    let mut bytes = Vec::new();
    bytes.extend_from_slice(&build_ogg_page(0x02, 0, 1, 0, &[&opus_head]));
    bytes.extend_from_slice(&build_ogg_page(0x00, 0, 1, 1, &[&opus_tags]));
    bytes.extend_from_slice(&build_ogg_page(0x04, total_granule, 1, 2, &audio_packets));

    fs::write(path, bytes).expect("write opus file");
}

fn read_exact_frames_with_timeout(
    consumer: &mut AudioConsumer,
    target_frames: usize,
    timeout: Duration,
) -> Vec<i16> {
    let target_samples = target_frames * 2;
    let mut collected = Vec::with_capacity(target_samples);
    let mut chunk = vec![0i16; 960 * 2];
    let start = Instant::now();

    while collected.len() < target_samples && start.elapsed() < timeout {
        let want = (target_samples - collected.len()).min(chunk.len());
        let read = consumer.read_pcm_i16_stereo(&mut chunk[..want]);
        if read > 0 {
            collected.extend_from_slice(&chunk[..read]);
        } else {
            thread::sleep(Duration::from_millis(5));
        }
    }

    collected
}

fn window_peak_abs(samples: &[i16], start_frame: usize, end_frame: usize) -> i32 {
    let start = start_frame * 2;
    let end = (end_frame * 2).min(samples.len());
    samples[start..end]
        .iter()
        .map(|&s| (s as i32).abs())
        .max()
        .unwrap_or(0)
}

#[test]
fn test_hermite_resampler_44100_to_48000_length_and_continuity() {
    let mut resampler = HermiteResampler::new(44_100, TARGET_SAMPLE_RATE);
    let in_frames = 4_410usize;
    let mut input = Vec::with_capacity(in_frames * 2);
    for i in 0..in_frames {
        let t = i as f32 / 44_100.0;
        let l = (TAU * 440.0 * t).sin() * 0.8;
        let r = (TAU * 660.0 * t).sin() * 0.6;
        input.push(l);
        input.push(r);
    }

    let mut out = Vec::new();
    resampler.process_stereo_f32(&input, &mut out, 1.0);

    assert_eq!(out.len() % 2, 0, "interleaved stereo output must be even");
    let out_frames = out.len() / 2;
    assert!(
        (4_790..=4_810).contains(&out_frames),
        "expected ~4800 frames from 4410 @ 44.1kHz -> 48kHz, got {out_frames}"
    );

    let peak_l = out
        .iter()
        .step_by(2)
        .map(|&s| (s as i32).abs())
        .max()
        .unwrap_or(0);
    let peak_r = out
        .iter()
        .skip(1)
        .step_by(2)
        .map(|&s| (s as i32).abs())
        .max()
        .unwrap_or(0);
    assert!(peak_l > 22_000, "expected strong L amplitude, got {peak_l}");
    assert!(peak_r > 16_000, "expected strong R amplitude, got {peak_r}");

    // Verify smooth waveform continuity without clicks/jumps.
    let max_step_l = out
        .as_chunks::<2>()
        .0
        .iter()
        .map(|f| f[0] as i32)
        .collect::<Vec<_>>()
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .max()
        .unwrap_or(0);
    assert!(
        max_step_l < 2_500,
        "expected continuous resampled sine wave, max sample step was {max_step_l}"
    );
}

#[test]
fn test_decode_wav_and_microfade_no_click() {
    let dir = TempDir::new("wav_fade");
    let wav_path = dir.join("tone_44k1.wav");
    write_stereo_wav(&wav_path, 44_100, 44_100, 440.0, 0.8);

    let (pipeline, mut consumer) = AudioPipeline::spawn();
    pipeline.load_track(Some(wav_path));

    let samples = read_exact_frames_with_timeout(&mut consumer, 4_800, Duration::from_secs(3));
    assert!(
        samples.len() >= 4_800 * 2,
        "expected at least 4800 decoded 48kHz stereo frames, got {}",
        samples.len() / 2
    );
    assert_eq!(pipeline.last_decode_error(), None);

    // First sample must start near zero instead of jumping to full scale.
    assert!(
        (samples[0] as i32).abs() < 500 && (samples[1] as i32).abs() < 500,
        "expected fade-in start near zero, got ({}, {})",
        samples[0],
        samples[1]
    );

    let peak_start = window_peak_abs(&samples, 0, 120);
    let peak_mid = window_peak_abs(&samples, 300, 420);
    let peak_late = window_peak_abs(&samples, 650, 770);
    let peak_steady = window_peak_abs(&samples, 1_050, 2_400);

    assert!(
        peak_start < 5_000,
        "expected initial 2.5 ms window damped by fade-in, got {peak_start}"
    );
    assert!(
        peak_start < peak_mid && peak_mid < peak_late,
        "expected monotonic fade-in ramp: start={peak_start}, mid={peak_mid}, late={peak_late}"
    );
    assert!(
        peak_steady > 20_000,
        "expected steady full-scale audio after 20 ms fade-in, got {peak_steady}"
    );

    // Trigger pause and verify 20 ms (~960 frames) fade-out to clean silence.
    pipeline.set_paused(true);
    let mut paused_out = vec![0i16; 2_400 * 2];
    let read_during_fade = consumer.read_pcm_i16_stereo(&mut paused_out);
    assert!(
        read_during_fade > 0 && read_during_fade <= 960 * 2,
        "expected <= 960 fade-out frames on pause, got {} samples",
        read_during_fade
    );

    let fade_head_peak = window_peak_abs(&paused_out, 0, 120);
    let fade_tail_peak = window_peak_abs(&paused_out, 720, 840);
    assert!(
        fade_head_peak > fade_tail_peak,
        "expected pause fade-out slope: head={fade_head_peak}, tail={fade_tail_peak}"
    );
    assert!(
        paused_out[960 * 2..].iter().all(|&s| s == 0),
        "expected pure silence after 20 ms pause fade-out"
    );

    let mut after_pause = vec![999i16; 512];
    let after_read = consumer.read_pcm_i16_stereo(&mut after_pause);
    assert_eq!(after_read, 0);
    assert!(after_pause.iter().all(|&s| s == 0));

    // Unpause should smoothly resume playback.
    pipeline.set_paused(false);
    let resumed = read_exact_frames_with_timeout(&mut consumer, 1_600, Duration::from_secs(2));
    assert!(
        window_peak_abs(&resumed, 1_000, 1_600) > 15_000,
        "expected resumed audio after unpause"
    );
}

#[test]
fn test_corrupt_and_zero_byte_files_skipped() {
    let dir = TempDir::new("corrupt");
    let empty_mp3 = dir.join("empty.mp3");
    let garbage_flac = dir.join("garbage.flac");
    let valid_wav = dir.join("recovery.wav");

    fs::write(&empty_mp3, b"").expect("write 0-byte mp3");
    let garbage: Vec<u8> = (0..512u32)
        .map(|i| ((i.wrapping_mul(1103515245).wrapping_add(12345)) >> 16) as u8)
        .collect();
    fs::write(&garbage_flac, garbage).expect("write garbage flac");
    write_stereo_wav(&valid_wav, 48_000, 24_000, 440.0, 0.7);

    let (pipeline, mut consumer) = AudioPipeline::spawn();

    // 1. 0-byte MP3
    pipeline.load_track(Some(empty_mp3));
    let start = Instant::now();
    while !pipeline.take_track_ended() {
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "timed out waiting for track_ended on 0-byte mp3"
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        !pipeline.take_track_ended(),
        "take_track_ended must clear after returning true once"
    );
    assert!(
        pipeline.last_decode_error().is_some(),
        "expected decode error recorded for 0-byte mp3"
    );

    // 2. Corrupt FLAC
    pipeline.load_track(Some(garbage_flac));
    let start = Instant::now();
    while !pipeline.take_track_ended() {
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "timed out waiting for track_ended on corrupt flac"
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        pipeline.last_decode_error().is_some(),
        "expected decode error recorded for corrupt flac"
    );

    // 3. Recovery with valid WAV
    pipeline.load_track(Some(valid_wav));
    let recovered = read_exact_frames_with_timeout(&mut consumer, 2_400, Duration::from_secs(3));
    assert!(
        recovered.len() >= 2_400 * 2,
        "expected worker to recover and decode valid wav"
    );
    assert!(
        window_peak_abs(&recovered, 1_000, 2_400) > 15_000,
        "expected non-zero recovered waveform"
    );
    assert_eq!(pipeline.last_decode_error(), None);
}

#[test]
fn test_underrun_outputs_silence_without_panic() {
    let (_pipeline, mut consumer) = AudioPipeline::spawn();
    let mut out = vec![12345i16; 1024];
    let read = consumer.read_pcm_i16_stereo(&mut out);

    assert_eq!(read, 0);
    assert!(
        out.iter().all(|&s| s == 0),
        "expected underrun to zero-fill entire output slice"
    );
}

#[test]
fn test_decode_opus_ogg_container_and_natural_eof() {
    let dir = TempDir::new("opus");
    let opus_path = dir.join("clip.opus");
    // 6 frames * 960 = 5760 raw samples, minus 312 pre_skip = 5448 frames (10896 samples)
    write_minimal_opus(&opus_path, 6);

    let (pipeline, mut consumer) = AudioPipeline::spawn();
    pipeline.load_track(Some(opus_path));

    let mut total_read = 0usize;
    let mut buf = vec![0i16; 960 * 2];
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        let n = consumer.read_pcm_i16_stereo(&mut buf);
        total_read += n;
        if pipeline.take_track_ended() {
            break;
        }
        if n == 0 {
            thread::sleep(Duration::from_millis(5));
        }
    }

    assert_eq!(
        pipeline.last_decode_error(),
        None,
        "expected clean pure-Rust Opus decode without error"
    );
    assert!(
        total_read >= 8_000,
        "expected ~10896 decoded Opus stereo samples after pre-skip trim, got {total_read}"
    );
}

#[test]
fn test_volume_scaling_and_clamping() {
    let dir = TempDir::new("volume");
    let wav_path = dir.join("tone.wav");
    write_stereo_wav(&wav_path, 48_000, 24_000, 440.0, 0.4);

    let (pipeline, mut consumer) = AudioPipeline::spawn();
    pipeline.set_volume(0.0);
    pipeline.load_track(Some(wav_path.clone()));
    let muted = read_exact_frames_with_timeout(&mut consumer, 2_000, Duration::from_secs(2));
    assert!(
        muted.iter().all(|&s| s == 0),
        "volume 0.0 must output silence"
    );

    pipeline.set_volume(10.0); // clamps to 2.0 -> 0.4 * 2.0 = 0.8 (~26214)
    pipeline.load_track(Some(wav_path));
    let loud = read_exact_frames_with_timeout(&mut consumer, 2_000, Duration::from_secs(2));
    let peak = window_peak_abs(&loud, 1_000, 2_000);
    assert!(
        (24_000..=28_000).contains(&peak),
        "expected gain clamped to 2.0 yielding peak ~26214, got {peak}"
    );
}

#[test]
fn test_track_skip_fades_out_and_switches_promptly() {
    let dir = TempDir::new("skip_fade");
    let wav_a = dir.join("track_a.wav");
    let wav_b = dir.join("track_b.wav");
    write_stereo_wav(&wav_a, 48_000, 48_000, 440.0, 0.25);
    write_stereo_wav(&wav_b, 48_000, 48_000, 440.0, 0.85);

    let (pipeline, mut consumer) = AudioPipeline::spawn();
    pipeline.load_track(Some(wav_a));
    let initial = read_exact_frames_with_timeout(&mut consumer, 2_000, Duration::from_secs(2));
    assert!(window_peak_abs(&initial, 1_000, 2_000) < 10_000);

    // Skip while track A still has plenty of samples buffered in the ring buffer.
    pipeline.load_track(Some(wav_b));
    let switched = read_exact_frames_with_timeout(&mut consumer, 4_000, Duration::from_secs(2));
    assert!(
        window_peak_abs(&switched, 2_200, 3_800) > 22_000,
        "expected track B full amplitude promptly after skip fade-out"
    );
}

#[test]
fn test_rapid_spawn_drop_while_idle_no_deadlock() {
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
    thread::spawn(move || {
        for i in 0..100 {
            let (pipeline, _consumer) = AudioPipeline::spawn();
            if i % 3 == 1 {
                pipeline.set_paused(true);
            } else if i % 3 == 2 {
                pipeline.load_track(None);
            }
            drop(pipeline);
        }
        let _ = done_tx.send(());
    });

    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("rapid AudioPipeline spawn/drop deadlocked (lost wakeup)");
}

#[test]
fn test_truncated_wav_mid_stream_triggers_track_ended_and_recovers() {
    let dir = TempDir::new("truncated_wav");
    let truncated_wav = dir.join("truncated_mid_stream.wav");
    let valid_wav = dir.join("valid_after_trunc.wav");

    write_stereo_wav(&truncated_wav, 48_000, 24_000, 440.0, 0.8);
    let mut raw = fs::read(&truncated_wav).expect("read generated wav");
    // Keep the RIFF/WAVE header claiming 24,000 frames, but truncate mid-stream (odd byte boundary).
    raw.truncate(44 + 4_001);
    fs::write(&truncated_wav, &raw).expect("write truncated wav");

    write_stereo_wav(&valid_wav, 48_000, 24_000, 440.0, 0.75);

    let (pipeline, mut consumer) = AudioPipeline::spawn();
    pipeline.load_track(Some(truncated_wav));

    let mut total_read = 0usize;
    let mut chunk = vec![0i16; 512];
    let start = Instant::now();
    let mut ended = false;
    while start.elapsed() < Duration::from_secs(3) {
        let n = consumer.read_pcm_i16_stereo(&mut chunk);
        total_read += n;
        if pipeline.take_track_ended() {
            ended = true;
            break;
        }
        if n == 0 {
            thread::sleep(Duration::from_millis(5));
        }
    }

    assert!(ended, "truncated mid-stream WAV must trigger track_ended");
    assert!(
        !pipeline.take_track_ended(),
        "take_track_ended must clear after returning true once"
    );
    assert!(
        total_read > 0,
        "expected valid prefix frames before truncation to decode"
    );

    // Loading a subsequent valid WAV must recover cleanly.
    pipeline.load_track(Some(valid_wav));
    let recovered = read_exact_frames_with_timeout(&mut consumer, 2_400, Duration::from_secs(3));
    assert!(
        window_peak_abs(&recovered, 1_000, 2_400) > 15_000,
        "expected playback recovery after truncated WAV"
    );
    assert_eq!(pipeline.last_decode_error(), None);
}
