//! Multi-format streaming audio decoder (`symphonia` + pure-Rust `opus-decoder`),
//! `20 ms` micro-fades, and bounded lock-free `rtrb` PCM ring buffer.

use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use opus_decoder::{OpusDecoder, OpusMultistreamDecoder};
use rtrb::{Consumer, Producer, RingBuffer};
use symphonia::core::audio::{AudioBufferRef, Channels, SampleBuffer, SignalSpec};
use symphonia::core::codecs::{
    CodecParameters, Decoder, DecoderOptions, CODEC_TYPE_NULL, CODEC_TYPE_OPUS,
};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, Packet};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::resample::{HermiteResampler, TARGET_SAMPLE_RATE};

const RING_CAPACITY_SAMPLES: usize = 144_000; // 1.5 s stereo @ 48 kHz (~288 KB)
const FADE_FRAMES: usize = 960; // 20 ms @ 48 kHz
const MAX_CONSECUTIVE_PACKET_ERRORS: usize = 8;
const MAX_OPUS_FRAME_SAMPLES: usize = 5760; // 120 ms @ 48 kHz

struct SharedState {
    paused: AtomicBool,
    volume_bits: AtomicU32,
    current_gen: AtomicU64,
    acknowledged_gen: AtomicU64,
    discard_until: AtomicU64,
    consumer_popped: AtomicU64,
    shutdown: AtomicBool,
    cmd_state: Mutex<CommandSlot>,
    cmd_cv: Condvar,
}

struct CommandSlot {
    shutdown: bool,
    pending: Option<(u64, Option<PathBuf>)>,
    last_error: Option<String>,
    track_ended: bool,
    eof_gen: u64,
    eof_sample: u64,
}

/// Lock-free, allocation-free consumer handle read by the real-time audio callback thread.
pub struct AudioConsumer {
    rx: Consumer<i16>,
    shared: Arc<SharedState>,
    total_popped: u64,
    seen_gen: u64,
    skip_fade_rem_frames: u16,
    pause_env_frame: u16,
    had_non_zero_output: bool,
}

impl AudioConsumer {
    /// Reads interleaved `48_000` Hz `i16` stereo samples into `out`, filling any remaining
    /// trailing samples with `0i16` silence.
    ///
    /// Performs zero heap allocations and zero mutex locks; safe on real-time audio threads.
    pub fn read_pcm_i16_stereo(&mut self, out: &mut [i16]) -> usize {
        if out.len() < 2 {
            out.fill(0);
            return 0;
        }

        let usable_len = out.len() & !1;
        let mut written = 0usize;

        // 1. Detect newly requested track switches immediately (even before worker wakes).
        let cur_gen = self.shared.current_gen.load(Ordering::Acquire);
        if cur_gen != self.seen_gen {
            self.seen_gen = cur_gen;
            let is_paused = self.shared.paused.load(Ordering::Acquire);
            self.skip_fade_rem_frames =
                if self.had_non_zero_output && !is_paused && self.pause_env_frame > 0 {
                    FADE_FRAMES as u16
                } else {
                    0
                };
        }

        let ack_gen = self.shared.acknowledged_gen.load(Ordering::Acquire);
        let in_transition = ack_gen != cur_gen;
        let skip_target = if in_transition {
            u64::MAX
        } else {
            self.shared.discard_until.load(Ordering::Acquire)
        };

        // 2. Fade out and/or discard stale queued samples belonging to prior track generations.
        while self.total_popped < skip_target {
            let rem_discard = (skip_target - self.total_popped) as usize;
            if self.skip_fade_rem_frames > 0 && written < usable_len {
                let max_fade = (self.skip_fade_rem_frames as usize) * 2;
                let avail = (self.rx.slots() & !1)
                    .min(usable_len - written)
                    .min(rem_discard)
                    .min(max_fade);
                if avail == 0 {
                    break;
                }
                let copied = self.read_from_ring(&mut out[written..written + avail]);
                if copied == 0 {
                    break;
                }
                apply_fade_out_countdown(
                    &mut out[written..written + copied],
                    &mut self.skip_fade_rem_frames,
                );
                written += copied;
                if self.skip_fade_rem_frames == 0 {
                    self.had_non_zero_output = false;
                }
            } else if !in_transition && self.skip_fade_rem_frames == 0 {
                let avail = (self.rx.slots() & !1).min(rem_discard);
                if avail == 0 {
                    break;
                }
                let dropped = self.discard_from_ring(avail);
                if dropped == 0 {
                    break;
                }
                self.had_non_zero_output = false;
            } else {
                break;
            }
        }

        if !in_transition && self.total_popped >= skip_target {
            self.skip_fade_rem_frames = 0;
        }

        // 3. Read active track audio and apply pause/resume 20 ms micro-fades.
        if !in_transition && written < usable_len && self.total_popped >= skip_target {
            let paused = self.shared.paused.load(Ordering::Acquire);
            if paused && self.pause_env_frame == 0 {
                // Fully paused: output silence without advancing the ring buffer.
            } else if !paused && self.pause_env_frame == FADE_FRAMES as u16 {
                let avail = (self.rx.slots() & !1).min(usable_len - written);
                if avail > 0 {
                    let copied = self.read_from_ring(&mut out[written..written + avail]);
                    if out[written..written + copied].iter().any(|&s| s != 0) {
                        self.had_non_zero_output = true;
                    }
                    written += copied;
                }
            } else if paused && self.pause_env_frame > 0 {
                let max_fade = (self.pause_env_frame as usize) * 2;
                let avail = (self.rx.slots() & !1)
                    .min(usable_len - written)
                    .min(max_fade);
                if avail > 0 {
                    let copied = self.read_from_ring(&mut out[written..written + avail]);
                    apply_fade_out_countdown(
                        &mut out[written..written + copied],
                        &mut self.pause_env_frame,
                    );
                    written += copied;
                } else {
                    self.pause_env_frame = 0;
                }
                if self.pause_env_frame == 0 {
                    self.had_non_zero_output = false;
                }
            } else {
                let avail = (self.rx.slots() & !1).min(usable_len - written);
                if avail > 0 {
                    let copied = self.read_from_ring(&mut out[written..written + avail]);
                    for frame in out[written..written + copied].as_chunks_mut::<2>().0 {
                        if self.pause_env_frame < FADE_FRAMES as u16 {
                            let factor = self.pause_env_frame as f32 / FADE_FRAMES as f32;
                            frame[0] = scale_i16(frame[0], factor);
                            frame[1] = scale_i16(frame[1], factor);
                            self.pause_env_frame += 1;
                        }
                        if frame[0] != 0 || frame[1] != 0 {
                            self.had_non_zero_output = true;
                        }
                    }
                    written += copied;
                }
            }
        }

        out[written..].fill(0);
        self.shared
            .consumer_popped
            .store(self.total_popped, Ordering::Release);
        written
    }

    fn read_from_ring(&mut self, dst: &mut [i16]) -> usize {
        let len = dst.len() & !1;
        if len == 0 {
            return 0;
        }
        let Ok(chunk) = self.rx.read_chunk(len) else {
            return 0;
        };
        let (first, second) = chunk.as_slices();
        let n1 = first.len();
        let n2 = second.len();
        dst[..n1].copy_from_slice(first);
        if n2 > 0 {
            dst[n1..n1 + n2].copy_from_slice(second);
        }
        let total = n1 + n2;
        chunk.commit_all();
        self.total_popped += total as u64;
        total
    }

    fn discard_from_ring(&mut self, count: usize) -> usize {
        let len = count & !1;
        if len == 0 {
            return 0;
        }
        let Ok(chunk) = self.rx.read_chunk(len) else {
            return 0;
        };
        let total = chunk.len();
        chunk.commit_all();
        self.total_popped += total as u64;
        total
    }
}

/// Background streaming audio decoder pipeline producing 48 kHz stereo PCM into a bounded lock-free ring buffer.
pub struct AudioPipeline {
    shared: Arc<SharedState>,
    worker: Option<JoinHandle<()>>,
}

impl AudioPipeline {
    /// Spawns the background decoder thread and returns `(AudioPipeline, AudioConsumer)`.
    pub fn spawn() -> (Self, AudioConsumer) {
        let (tx, rx) = RingBuffer::<i16>::new(RING_CAPACITY_SAMPLES);
        let shared = Arc::new(SharedState {
            paused: AtomicBool::new(false),
            volume_bits: AtomicU32::new(1.0f32.to_bits()),
            current_gen: AtomicU64::new(0),
            acknowledged_gen: AtomicU64::new(0),
            discard_until: AtomicU64::new(0),
            consumer_popped: AtomicU64::new(0),
            shutdown: AtomicBool::new(false),
            cmd_state: Mutex::new(CommandSlot {
                shutdown: false,
                pending: None,
                last_error: None,
                track_ended: false,
                eof_gen: 0,
                eof_sample: 0,
            }),
            cmd_cv: Condvar::new(),
        });

        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("radio-decoder".to_owned())
            .spawn(move || decoder_thread_main(worker_shared, tx))
            .expect("spawn audio decoder thread");

        let consumer = AudioConsumer {
            rx,
            shared: Arc::clone(&shared),
            total_popped: 0,
            seen_gen: 0,
            skip_fade_rem_frames: 0,
            pause_env_frame: FADE_FRAMES as u16,
            had_non_zero_output: false,
        };

        (
            Self {
                shared,
                worker: Some(worker),
            },
            consumer,
        )
    }

    /// Requests loading and streaming `path` (or stopping playback when `None`).
    pub fn load_track(&self, path: Option<PathBuf>) {
        let mut cmd = self
            .shared
            .cmd_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let new_gen = self.shared.current_gen.fetch_add(1, Ordering::AcqRel) + 1;
        cmd.eof_gen = 0;
        cmd.eof_sample = 0;
        cmd.track_ended = false;
        cmd.last_error = None;
        cmd.pending = Some((new_gen, path));
        self.shared.cmd_cv.notify_all();
    }

    /// Pauses or resumes audio output with a smooth `20 ms` linear micro-fade.
    pub fn set_paused(&self, paused: bool) {
        let _cmd = self
            .shared
            .cmd_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.shared.paused.store(paused, Ordering::Release);
        self.shared.cmd_cv.notify_all();
    }

    /// Sets output gain clamped to `0.0..=2.0` (`NaN` maps to `1.0`).
    pub fn set_volume(&self, gain: f32) {
        let clamped = if gain.is_nan() {
            1.0
        } else {
            gain.clamp(0.0, 2.0)
        };
        self.shared
            .volume_bits
            .store(clamped.to_bits(), Ordering::Release);
    }

    /// Returns `true` once when the current track finishes naturally or fails to decode.
    pub fn take_track_ended(&self) -> bool {
        let mut cmd = self
            .shared
            .cmd_state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if cmd.track_ended {
            cmd.track_ended = false;
            return true;
        }
        let cur_gen = self.shared.current_gen.load(Ordering::Acquire);
        if cmd.eof_gen != 0
            && cmd.eof_gen == cur_gen
            && self.shared.consumer_popped.load(Ordering::Acquire) >= cmd.eof_sample
        {
            cmd.eof_gen = 0;
            return true;
        }
        false
    }

    /// Returns the most recent decode error message, if any.
    pub fn last_decode_error(&self) -> Option<String> {
        self.shared
            .cmd_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_error
            .clone()
    }
}

impl Drop for AudioPipeline {
    fn drop(&mut self) {
        {
            let mut cmd = self
                .shared
                .cmd_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cmd.shutdown = true;
            self.shared.shutdown.store(true, Ordering::Release);
            self.shared.cmd_cv.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn decoder_thread_main(shared: Arc<SharedState>, mut tx: Producer<i16>) {
    let mut total_pushed: u64 = 0;
    let mut resampler = HermiteResampler::new(TARGET_SAMPLE_RATE, TARGET_SAMPLE_RATE);

    loop {
        let next_cmd = {
            let mut guard = shared.cmd_state.lock().unwrap_or_else(|e| e.into_inner());
            while guard.pending.is_none() && !guard.shutdown {
                guard = shared.cmd_cv.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            if guard.shutdown {
                return;
            }
            guard.pending.take()
        };

        let Some((gen, path_opt)) = next_cmd else {
            continue;
        };

        if total_pushed > 0 {
            shared.discard_until.store(total_pushed, Ordering::Release);
        }
        shared.acknowledged_gen.store(gen, Ordering::Release);

        if let Some(path) = path_opt {
            resampler.reset();
            if let Err(err) = decode_single_track(
                &path,
                gen,
                &shared,
                &mut tx,
                &mut total_pushed,
                &mut resampler,
            ) {
                let mut guard = shared.cmd_state.lock().unwrap_or_else(|e| e.into_inner());
                if !guard.shutdown && shared.current_gen.load(Ordering::Acquire) == gen {
                    guard.last_error = Some(err);
                    guard.track_ended = true;
                }
            }
        }
    }
}

enum TrackDecoder {
    Symphonia {
        decoder: Box<dyn Decoder>,
        sample_buf: Option<SampleBuffer<f32>>,
        spec: Option<SignalSpec>,
    },
    Opus(Box<OpusTrackDecoder>),
}

struct OpusTrackDecoder {
    kind: OpusKind,
    output_gain: f32,
    channels: usize,
    scratch: Vec<f32>,
}

enum OpusKind {
    Single(Box<OpusDecoder>),
    Multistream(OpusMultistreamDecoder),
}

impl OpusTrackDecoder {
    fn from_codec_params(params: &CodecParameters) -> Result<Self, String> {
        let extra = params.extra_data.as_deref().unwrap_or(&[]);
        if extra.len() >= 19 && &extra[..8] == b"OpusHead" {
            let version = extra[8];
            if version > 15 {
                return Err(format!("unsupported OpusHead version {version}"));
            }
            let channels = usize::from(extra[9]);
            if channels == 0 {
                return Err("OpusHead reported 0 channels".to_owned());
            }
            let raw_gain = i16::from_le_bytes([extra[16], extra[17]]);
            let output_gain = if raw_gain == 0 {
                1.0
            } else {
                10.0f32.powf((raw_gain as f32 / 256.0) / 20.0)
            };
            let mapping_family = extra[18];

            let kind = if mapping_family == 0 {
                if channels > 2 {
                    return Err(format!(
                        "OpusHead mapping family 0 invalid channel count {channels}"
                    ));
                }
                OpusKind::Single(Box::new(
                    OpusDecoder::new(TARGET_SAMPLE_RATE, channels)
                        .map_err(|e| format!("opus init failed: {e}"))?,
                ))
            } else {
                if extra.len() < 21 + channels {
                    return Err("truncated OpusHead multistream mapping table".to_owned());
                }
                let streams = usize::from(extra[19]);
                let coupled = usize::from(extra[20]);
                let mapping = &extra[21..21 + channels];
                OpusKind::Multistream(
                    OpusMultistreamDecoder::new(
                        TARGET_SAMPLE_RATE,
                        channels,
                        streams,
                        coupled,
                        mapping,
                    )
                    .map_err(|e| format!("opus multistream init failed: {e}"))?,
                )
            };

            return Ok(Self {
                kind,
                output_gain,
                channels,
                scratch: vec![0.0; MAX_OPUS_FRAME_SAMPLES * channels],
            });
        }

        let channels = params
            .channels
            .map(Channels::count)
            .unwrap_or(2)
            .clamp(1, 2);
        let dec = OpusDecoder::new(TARGET_SAMPLE_RATE, channels)
            .map_err(|e| format!("opus init failed: {e}"))?;
        Ok(Self {
            kind: OpusKind::Single(Box::new(dec)),
            output_gain: 1.0,
            channels,
            scratch: vec![0.0; MAX_OPUS_FRAME_SAMPLES * channels],
        })
    }

    fn decode_packet(&mut self, packet: &Packet, stereo_out: &mut Vec<f32>) -> Result<u32, String> {
        let frames = match &mut self.kind {
            OpusKind::Single(dec) => dec
                .decode_float(&packet.data, &mut self.scratch, false)
                .map_err(|e| format!("opus decode failed: {e}"))?,
            OpusKind::Multistream(dec) => dec
                .decode_float(&packet.data, &mut self.scratch, false)
                .map_err(|e| format!("opus multistream decode failed: {e}"))?,
        };

        let (start_frame, end_frame) = trimmed_frame_bounds(frames, packet);
        stereo_out.clear();
        if end_frame <= start_frame {
            return Ok(TARGET_SAMPLE_RATE);
        }

        let ch = self.channels;
        let gain = self.output_gain;
        stereo_out.reserve((end_frame - start_frame) * 2);
        for f in start_frame..end_frame {
            let base = f * ch;
            let (l, r) = mix_channels_to_stereo(&self.scratch[base..base + ch]);
            stereo_out.push(l * gain);
            stereo_out.push(r * gain);
        }
        Ok(TARGET_SAMPLE_RATE)
    }

    fn reset(&mut self) {
        match &mut self.kind {
            OpusKind::Single(dec) => dec.reset(),
            OpusKind::Multistream(dec) => dec.reset(),
        }
    }
}

fn build_track_decoder(params: &CodecParameters) -> Result<TrackDecoder, String> {
    if params.codec == CODEC_TYPE_OPUS {
        return Ok(TrackDecoder::Opus(Box::new(
            OpusTrackDecoder::from_codec_params(params)?,
        )));
    }

    let decoder = symphonia::default::get_codecs()
        .make(params, &DecoderOptions::default())
        .map_err(|e| format!("unsupported codec: {e}"))?;
    Ok(TrackDecoder::Symphonia {
        decoder,
        sample_buf: None,
        spec: None,
    })
}

fn decode_single_track(
    path: &Path,
    gen: u64,
    shared: &Arc<SharedState>,
    tx: &mut Producer<i16>,
    total_pushed: &mut u64,
    resampler: &mut HermiteResampler,
) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("failed to open '{}': {e}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions {
                enable_gapless: true,
                ..Default::default()
            },
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("failed to probe '{}': {e}", path.display()))?;

    let mut format = probed.format;
    let (mut track_id, initial_params) = select_audio_track(format.as_ref())?;
    let mut current_in_rate = initial_params.sample_rate.unwrap_or(TARGET_SAMPLE_RATE);
    resampler.set_sample_rates(current_in_rate, TARGET_SAMPLE_RATE);

    let mut track_decoder = build_track_decoder(&initial_params)?;
    let mut stereo_f32 = Vec::<f32>::with_capacity(4096);
    let mut pcm_i16 = Vec::<i16>::with_capacity(4096);
    let mut fade_in_rem = FADE_FRAMES;
    let mut consecutive_errors = 0usize;
    let mut decoded_any = false;
    let mut last_packet_err: Option<String> = None;

    loop {
        if shared.shutdown.load(Ordering::Acquire)
            || shared.current_gen.load(Ordering::Acquire) != gen
        {
            return Ok(());
        }

        let packet = match format.next_packet() {
            Ok(pkt) => pkt,
            Err(SymphoniaError::ResetRequired) => {
                let (new_id, new_params) = select_audio_track(format.as_ref())?;
                track_id = new_id;
                match &mut track_decoder {
                    TrackDecoder::Opus(opus) => {
                        if new_params.codec == CODEC_TYPE_OPUS {
                            opus.reset();
                        } else {
                            track_decoder = build_track_decoder(&new_params)?;
                        }
                    }
                    TrackDecoder::Symphonia { .. } => {
                        track_decoder = build_track_decoder(&new_params)?;
                    }
                }
                continue;
            }
            Err(SymphoniaError::IoError(err)) if err.kind() == ErrorKind::UnexpectedEof => break,
            Err(err) => {
                if decoded_any {
                    break;
                }
                return Err(format!("demux error: {err}"));
            }
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decode_res = match &mut track_decoder {
            TrackDecoder::Opus(opus) => opus.decode_packet(&packet, &mut stereo_f32),
            TrackDecoder::Symphonia {
                decoder,
                sample_buf,
                spec,
            } => decode_symphonia_packet(
                decoder.as_mut(),
                &packet,
                sample_buf,
                spec,
                &mut stereo_f32,
            ),
        };

        let pkt_rate = match decode_res {
            Ok(rate) => {
                consecutive_errors = 0;
                rate
            }
            Err(err) => {
                consecutive_errors += 1;
                last_packet_err = Some(err.clone());
                if consecutive_errors >= MAX_CONSECUTIVE_PACKET_ERRORS {
                    return Err(err);
                }
                continue;
            }
        };

        if stereo_f32.is_empty() {
            continue;
        }
        decoded_any = true;

        if pkt_rate != current_in_rate {
            current_in_rate = pkt_rate;
            resampler.set_sample_rates(current_in_rate, TARGET_SAMPLE_RATE);
        }

        let gain = f32::from_bits(shared.volume_bits.load(Ordering::Acquire));
        pcm_i16.clear();
        resampler.process_stereo_f32(&stereo_f32, &mut pcm_i16, gain);
        apply_fade_in(&mut pcm_i16, &mut fade_in_rem);

        if !push_samples_blocking(gen, shared, tx, &pcm_i16, total_pushed) {
            return Ok(());
        }
    }

    if !decoded_any {
        if let Some(err) = last_packet_err {
            return Err(err);
        }
    } else {
        let gain = f32::from_bits(shared.volume_bits.load(Ordering::Acquire));
        pcm_i16.clear();
        resampler.flush(&mut pcm_i16, gain);
        apply_fade_in(&mut pcm_i16, &mut fade_in_rem);
        if !pcm_i16.is_empty() && !push_samples_blocking(gen, shared, tx, &pcm_i16, total_pushed) {
            return Ok(());
        }
    }

    let mut guard = shared.cmd_state.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.shutdown && shared.current_gen.load(Ordering::Acquire) == gen {
        guard.eof_sample = *total_pushed;
        guard.eof_gen = gen;
    }

    Ok(())
}

fn select_audio_track(format: &dyn FormatReader) -> Result<(u32, CodecParameters), String> {
    let track = format
        .default_track()
        .filter(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .or_else(|| {
            format
                .tracks()
                .iter()
                .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        })
        .ok_or_else(|| "no supported audio track found".to_owned())?;

    Ok((track.id, track.codec_params.clone()))
}

fn decode_symphonia_packet(
    decoder: &mut dyn Decoder,
    packet: &Packet,
    sample_buf: &mut Option<SampleBuffer<f32>>,
    cached_spec: &mut Option<SignalSpec>,
    stereo_out: &mut Vec<f32>,
) -> Result<u32, String> {
    let decoded = decoder
        .decode(packet)
        .map_err(|e| format!("codec decode error: {e}"))?;
    let spec = *decoded.spec();
    let frames = decoded.frames();
    let channels = spec.channels.count();
    stereo_out.clear();

    if frames == 0 || channels == 0 {
        return Ok(spec.rate);
    }

    let need_realloc = match (sample_buf.as_ref(), cached_spec.as_ref()) {
        (Some(buf), Some(prev_spec)) => {
            *prev_spec != spec || buf.capacity() < decoded.capacity() * channels
        }
        _ => true,
    };
    if need_realloc {
        *sample_buf = Some(SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
        *cached_spec = Some(spec);
    }

    let buf = sample_buf.as_mut().expect("sample buffer initialized");
    copy_interleaved_ref(decoded, buf);
    let samples = buf.samples();

    let (start_frame, end_frame) = trimmed_frame_bounds(frames, packet);
    if end_frame <= start_frame {
        return Ok(spec.rate);
    }

    stereo_out.reserve((end_frame - start_frame) * 2);
    for f in start_frame..end_frame {
        let base = f * channels;
        let (l, r) = mix_channels_to_stereo(&samples[base..base + channels]);
        stereo_out.push(l);
        stereo_out.push(r);
    }

    Ok(spec.rate)
}

fn copy_interleaved_ref(decoded: AudioBufferRef<'_>, dst: &mut SampleBuffer<f32>) {
    dst.copy_interleaved_ref(decoded);
}

fn trimmed_frame_bounds(frames: usize, packet: &Packet) -> (usize, usize) {
    let start = (packet.trim_start() as usize).min(frames);
    let end = frames.saturating_sub(packet.trim_end() as usize);
    (start, end)
}

#[inline]
fn mix_channels_to_stereo(frame: &[f32]) -> (f32, f32) {
    match frame.len() {
        0 => (0.0, 0.0),
        1 => (frame[0], frame[0]),
        2 => (frame[0], frame[1]),
        _ => {
            // Simple downmix preserving center energy cleanly without clipping.
            let center = frame[2] * 0.707_106_77;
            (
                (frame[0] + center) * 0.707_106_77,
                (frame[1] + center) * 0.707_106_77,
            )
        }
    }
}

fn apply_fade_in(pcm_i16: &mut [i16], fade_in_rem: &mut usize) {
    if *fade_in_rem == 0 {
        return;
    }
    for frame in pcm_i16.as_chunks_mut::<2>().0 {
        if *fade_in_rem == 0 {
            break;
        }
        let factor = (FADE_FRAMES - *fade_in_rem) as f32 / FADE_FRAMES as f32;
        frame[0] = scale_i16(frame[0], factor);
        frame[1] = scale_i16(frame[1], factor);
        *fade_in_rem -= 1;
    }
}

#[inline]
fn apply_fade_out_countdown(pcm_i16: &mut [i16], rem_frames: &mut u16) {
    for frame in pcm_i16.as_chunks_mut::<2>().0 {
        let factor = *rem_frames as f32 / FADE_FRAMES as f32;
        frame[0] = scale_i16(frame[0], factor);
        frame[1] = scale_i16(frame[1], factor);
        *rem_frames = rem_frames.saturating_sub(1);
    }
}

fn push_samples_blocking(
    gen: u64,
    shared: &Arc<SharedState>,
    tx: &mut Producer<i16>,
    samples: &[i16],
    total_pushed: &mut u64,
) -> bool {
    let mut offset = 0usize;
    let total = samples.len() & !1;

    while offset < total {
        if shared.shutdown.load(Ordering::Acquire)
            || shared.current_gen.load(Ordering::Acquire) != gen
        {
            return false;
        }

        let paused = shared.paused.load(Ordering::Acquire);
        let avail = tx.slots() & !1;

        if avail >= 2 && (!paused || avail > RING_CAPACITY_SAMPLES / 2) {
            let n = avail.min(total - offset);
            if let Ok(mut chunk) = tx.write_chunk(n) {
                let (first, second) = chunk.as_mut_slices();
                let n1 = first.len();
                let n2 = second.len();
                first.copy_from_slice(&samples[offset..offset + n1]);
                if n2 > 0 {
                    second.copy_from_slice(&samples[offset + n1..offset + n1 + n2]);
                }
                chunk.commit_all();
                offset += n1 + n2;
                *total_pushed += (n1 + n2) as u64;
                continue;
            }
        }

        let guard = shared.cmd_state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.shutdown || shared.current_gen.load(Ordering::Acquire) != gen {
            return false;
        }
        let _ = shared
            .cmd_cv
            .wait_timeout(guard, Duration::from_millis(5))
            .unwrap_or_else(|e| e.into_inner());
    }

    true
}

#[inline]
fn scale_i16(sample: i16, factor: f32) -> i16 {
    (sample as f32 * factor).round().clamp(-32768.0, 32767.0) as i16
}
