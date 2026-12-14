//! Native track-skipping controller for GTA VI's 20 stock music stations (with talk exclusions).

use input_mapper::RadioAction;

use crate::audio_hook::HookError;
use crate::sigscan::{
    find_unique_in_spans, is_readable_range, module_from_memory, text_readable_spans, Signature,
};
use crate::stations::StationTableHook;

const MIN_VALID_PTR: usize = 0x1_0000;
const DEFAULT_NEXT_TRACK_DELTA_SECS: f64 = 300.0;
const MIN_ADVANCE_SECS: f64 = 1.0;
const MAX_ADVANCE_SECS: f64 = 600.0;

/// Verified clean-room `.text` signature for `audRadioStation::AddTimeOffset` (`0x0243D2D0` in v1.0.2.1).
pub const SIG_RADIO_ADD_TIME_OFFSET: Signature = Signature {
    bytes: &[
        0x8A, 0x81, 0x50, 0x06, 0x00, 0x00, 0x84, 0xC0, 0x75, 0x10, 0xC5, 0xF3, 0x58, 0x81, 0xA8,
        0x03, 0x00, 0x00, 0xC5, 0xFB, 0x11, 0x81, 0xA8, 0x03, 0x00, 0x00, 0x34, 0x01, 0xC3,
    ],
    mask: b"xxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
    known_rva_v1021: 0x0243_D2D0,
};

/// Verified clean-room `.text` signature for `audRadioStation::SeekToTrackTime` (`0x02460B30` in v1.0.2.1).
pub const SIG_RADIO_SEEK_TRACK_TIME: Signature = Signature {
    bytes: &[
        0x56, 0x57, 0x48, 0x83, 0xEC, 0x38, 0xC5, 0xF8, 0x29, 0x74, 0x24, 0x20, 0xC5, 0xF9, 0x28,
        0xF1, 0x48, 0x89, 0xCE, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x85, 0xC0, 0x74, 0x35, 0x48,
        0x89, 0xC1,
    ],
    mask: b"xxxxxxxxxxxxxxxxxxxx????xxxxxxxx",
    known_rva_v1021: 0x0246_0B30,
};

/// Verified clean-room `.text` signature for `audRadioStation::GetCurrentTrack` (`0x05103000` in v1.0.2.1).
pub const SIG_RADIO_GET_CURRENT_TRACK: Signature = Signature {
    bytes: &[
        0xE9, 0x2B, 0x00, 0x00, 0x00, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        0xCC, 0x48, 0x83, 0xEC, 0x28, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x85, 0xC0, 0x74, 0x0C,
        0x48, 0x8B,
    ],
    mask: b"xxxxxxxxxxxxxxxxxxxxx????xxxxxxx",
    known_rva_v1021: 0x0510_3000,
};

/// Verified clean-room `.text` signature for `audRadioTrack::GetDuration` (`0x04FC4550` in v1.0.2.1).
pub const SIG_TRACK_GET_DURATION: Signature = Signature {
    bytes: &[
        0x48, 0x83, 0xEC, 0x38, 0xC5, 0xF8, 0x29, 0x74, 0x24, 0x20, 0xC5, 0xFB, 0x10, 0xB1, 0x50,
        0x03, 0x00, 0x00, 0x48, 0x8B, 0x89, 0x28, 0x03, 0x00, 0x00, 0xC5, 0xF9, 0x28, 0xCE,
    ],
    mask: b"xxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
    known_rva_v1021: 0x04FC_4550,
};

/// Verified clean-room `.text` signature for `audRadioTrack::GetPosition` (`0x051D3B90` in v1.0.2.1).
pub const SIG_TRACK_GET_POSITION: Signature = Signature {
    bytes: &[
        0x56, 0x57, 0x48, 0x83, 0xEC, 0x38, 0xC5, 0xF8, 0x29, 0x74, 0x24, 0x20, 0xC5, 0xFB, 0x10,
        0xB1, 0x80, 0x00, 0x00, 0x00, 0xC5, 0xF9, 0x57, 0xC0, 0x48, 0x89, 0xCE, 0xC5, 0xF9, 0x2E,
        0xF0, 0x72,
    ],
    mask: b"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
    known_rva_v1021: 0x051D_3B90,
};

pub type RadioAddTimeOffsetFn = unsafe extern "C" fn(station: *mut u8, delta_seconds: f64) -> u8;
pub type RadioSeekTrackTimeFn = unsafe extern "C" fn(station: *mut u8, target_seconds: f64) -> u8;
pub type RadioGetCurrentTrackFn = unsafe extern "C" fn(station: *mut u8) -> *mut u8;
pub type TrackGetDurationFn = unsafe extern "C" fn(track: *mut u8) -> f64;
pub type TrackGetPositionFn = unsafe extern "C" fn(track: *mut u8) -> f64;

/// Computes a lowercase Jenkins one-at-a-time (JOAAT) hash matching RAGE `atStringHash`.
pub const fn joaat_lower(s: &str) -> u32 {
    let bytes = s.as_bytes();
    let mut hash: u32 = 0;
    let mut idx = 0;
    while idx < bytes.len() {
        let b = bytes[idx];
        let lower = if b >= b'A' && b <= b'Z' { b + 32 } else { b };
        hash = hash.wrapping_add(lower as u32);
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
        idx += 1;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash = hash.wrapping_add(hash << 15);
    hash
}

/// Name hashes of talk radio stations excluded from Next/Prev skipping (WKTT & The Wipe).
pub const TALK_STATION_HASHES: &[u32] = &[
    0xCBCA_9AA8, // v1.0.2.1 station idx=16 (88 talk tracklists)
    0x8AA1_5692, // v1.0.2.1 station idx=20 (32 talk tracklists)
    joaat_lower("WKTT"),
    joaat_lower("RADIO_WKTT"),
    joaat_lower("THE_WIPE"),
    joaat_lower("RADIO_THE_WIPE"),
];

/// Classification of the currently tuned native radio station.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StockStationKind {
    Music,
    Talk,
    Custom(usize),
}

/// Outcome returned after handling a skip action against a native station.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipOutcome {
    DispatchedNativeNext,
    DispatchedNativePrev,
    FallbackRestartTrack,
    IgnoredTalkStation,
    Unhandled,
}

/// Returns `true` when `station_hash` belongs to one of the excluded talk stations.
pub fn is_talk_station_hash(station_hash: u32) -> bool {
    TALK_STATION_HASHES.contains(&station_hash)
}

/// Classifies `station_hash` using an optional resolved custom slot index.
pub fn classify_station_hash(station_hash: u32, custom_slot: Option<usize>) -> StockStationKind {
    if let Some(slot) = custom_slot {
        StockStationKind::Custom(slot)
    } else if is_talk_station_hash(station_hash) {
        StockStationKind::Talk
    } else {
        StockStationKind::Music
    }
}

/// Computes the forward time-offset delta (in seconds) required to advance past the current track.
pub fn compute_next_track_delta_secs(duration_secs: f64, position_secs: f64) -> f64 {
    if duration_secs.is_finite()
        && position_secs.is_finite()
        && duration_secs > 0.0
        && position_secs >= 0.0
    {
        (duration_secs - position_secs + 1.0).clamp(MIN_ADVANCE_SECS, MAX_ADVANCE_SECS)
    } else {
        DEFAULT_NEXT_TRACK_DELTA_SECS
    }
}

/// Stateless native function-pointer dispatcher for stock music station track skipping.
#[derive(Debug, Clone, Copy)]
pub struct StockSkipController {
    add_time_offset: RadioAddTimeOffsetFn,
    seek_track_time: RadioSeekTrackTimeFn,
    get_current_track: RadioGetCurrentTrackFn,
    track_get_duration: TrackGetDurationFn,
    track_get_position: TrackGetPositionFn,
}

impl StockSkipController {
    /// Scans `.text` inside `[module_base, module_base + module_size)` for all 5 stock-skip
    /// signatures and binds their resolved function pointers (no MinHook detours installed).
    pub fn install(module_base: usize, module_size: usize) -> Result<Self, HookError> {
        let module =
            module_from_memory(module_base, module_size).map_err(HookError::SignatureMismatch)?;
        let spans = text_readable_spans(&module).map_err(HookError::SignatureMismatch)?;

        let add_addr = resolve_sig_addr(
            &spans,
            module.base,
            &SIG_RADIO_ADD_TIME_OFFSET,
            "SIG_RADIO_ADD_TIME_OFFSET",
        )?;
        let seek_addr = resolve_sig_addr(
            &spans,
            module.base,
            &SIG_RADIO_SEEK_TRACK_TIME,
            "SIG_RADIO_SEEK_TRACK_TIME",
        )?;
        let get_track_addr = resolve_sig_addr(
            &spans,
            module.base,
            &SIG_RADIO_GET_CURRENT_TRACK,
            "SIG_RADIO_GET_CURRENT_TRACK",
        )?;
        let get_dur_addr = resolve_sig_addr(
            &spans,
            module.base,
            &SIG_TRACK_GET_DURATION,
            "SIG_TRACK_GET_DURATION",
        )?;
        let get_pos_addr = resolve_sig_addr(
            &spans,
            module.base,
            &SIG_TRACK_GET_POSITION,
            "SIG_TRACK_GET_POSITION",
        )?;

        // SAFETY: All 5 addresses were uniquely signature-matched inside committed `.text`.
        unsafe {
            Ok(Self::from_raw_fns(
                core::mem::transmute::<usize, RadioAddTimeOffsetFn>(add_addr),
                core::mem::transmute::<usize, RadioSeekTrackTimeFn>(seek_addr),
                core::mem::transmute::<usize, RadioGetCurrentTrackFn>(get_track_addr),
                core::mem::transmute::<usize, TrackGetDurationFn>(get_dur_addr),
                core::mem::transmute::<usize, TrackGetPositionFn>(get_pos_addr),
            ))
        }
    }

    /// Constructs a controller directly from resolved `extern "C"` function pointers.
    ///
    /// # Safety
    ///
    /// Callers must pass valid, executable function pointers whose signatures and calling
    /// convention match the RAGE x64 C ABI (`audRadioStation::AddTimeOffset`,
    /// `audRadioStation::SeekToTrackTime`, `audRadioStation::GetCurrentTrack`,
    /// `audRadioTrack::GetDuration`, and `audRadioTrack::GetPosition`) and remain valid for the
    /// lifetime of the returned [`StockSkipController`].
    pub unsafe fn from_raw_fns(
        add_time_offset: RadioAddTimeOffsetFn,
        seek_track_time: RadioSeekTrackTimeFn,
        get_current_track: RadioGetCurrentTrackFn,
        track_get_duration: TrackGetDurationFn,
        track_get_position: TrackGetPositionFn,
    ) -> Self {
        Self {
            add_time_offset,
            seek_track_time,
            get_current_track,
            track_get_duration,
            track_get_position,
        }
    }

    /// Safely queries the native `audRadioTrack*` currently playing on `station_ptr` (`None` if null/unreadable).
    pub fn current_track_ptr(&self, station_ptr: usize) -> Option<usize> {
        if station_ptr < 0x1_0000 || !is_readable_range(station_ptr, 8) {
            return None;
        }
        // SAFETY: `station_ptr` was checked readable (`>= 8` bytes) and `self.get_current_track`
        // is the uniquely matched RAGE `audRadioStation::GetCurrentTrack` entry point.
        let track = unsafe { (self.get_current_track)(station_ptr as *mut u8) };
        let addr = track as usize;
        if addr < 0x1_0000 {
            None
        } else {
            Some(addr)
        }
    }

    /// Classifies `station_hash` as `Custom`, `Talk`, or `Music` using `custom_slots`.
    pub fn classify_station(
        &self,
        station_hash: u32,
        custom_slots: &StationTableHook,
    ) -> StockStationKind {
        classify_station_hash(
            station_hash,
            custom_slots.is_custom_station_hash(station_hash),
        )
    }

    /// Dispatches `NextTrack` or `PrevTrack` to the native stock station when appropriate.
    pub fn handle_action(
        &self,
        kind: StockStationKind,
        action: RadioAction,
        active_station_ptr: Option<usize>,
    ) -> SkipOutcome {
        match kind {
            StockStationKind::Talk => match action {
                RadioAction::NextTrack | RadioAction::PrevTrack => SkipOutcome::IgnoredTalkStation,
                _ => SkipOutcome::Unhandled,
            },
            StockStationKind::Custom(_) => SkipOutcome::Unhandled,
            StockStationKind::Music => {
                let Some(station_addr) = active_station_ptr
                    .filter(|&ptr| ptr >= MIN_VALID_PTR && is_readable_range(ptr, 8))
                else {
                    return SkipOutcome::Unhandled;
                };
                let station = station_addr as *mut u8;

                match action {
                    RadioAction::NextTrack => {
                        // SAFETY: `station` passed `is_readable_range(station_addr, 8)` and `>= 0x10000`.
                        let track = unsafe { (self.get_current_track)(station) };
                        let track_addr = track as usize;
                        let delta = if !track.is_null()
                            && track_addr >= MIN_VALID_PTR
                            && is_readable_range(track_addr, 8)
                        {
                            // SAFETY: `track` is non-null and passed `is_readable_range(track_addr, 8)`.
                            let dur = unsafe { (self.track_get_duration)(track) };
                            let pos = unsafe { (self.track_get_position)(track) };
                            compute_next_track_delta_secs(dur, pos)
                        } else {
                            DEFAULT_NEXT_TRACK_DELTA_SECS
                        };

                        // SAFETY: `station` is valid; `AddTimeOffset` updates `m_TimeOffsetSeconds` if unfrozen.
                        let ok = unsafe { (self.add_time_offset)(station, delta) };
                        if ok != 0 {
                            SkipOutcome::DispatchedNativeNext
                        } else {
                            SkipOutcome::Unhandled
                        }
                    }
                    RadioAction::PrevTrack => {
                        // SAFETY: `station` is valid; `SeekToTrackTime(0.0)` cleanly restarts current track.
                        let ok = unsafe { (self.seek_track_time)(station, 0.0) };
                        if ok != 0 {
                            SkipOutcome::FallbackRestartTrack
                        } else {
                            SkipOutcome::Unhandled
                        }
                    }
                    _ => SkipOutcome::Unhandled,
                }
            }
        }
    }
}

fn resolve_sig_addr(
    spans: &[(usize, usize)],
    base: usize,
    sig: &Signature,
    label: &str,
) -> Result<usize, HookError> {
    let matched =
        find_unique_in_spans(spans, base, sig, label).map_err(HookError::SignatureMismatch)?;
    base.checked_add(matched.rva as usize)
        .ok_or_else(|| HookError::SignatureMismatch(format!("{label} address overflow")))
}
