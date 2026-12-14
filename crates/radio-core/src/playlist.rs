//! Station playlist state machine (shuffle history, mode cycling) and multi-bank slot mapping.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::{PlaybackMode, StationConfig};
use crate::metadata::{is_supported_audio, read_track_meta, TrackEntry};

const MAX_HISTORY: usize = 256;

/// Runtime playlist and playback cursor state for a single custom radio station.
#[derive(Debug, Clone)]
pub struct StationState {
    config: StationConfig,
    tracks: Vec<TrackEntry>,
    current: Option<usize>,
    history: Vec<usize>,
    paused: bool,
    mode: PlaybackMode,
    rng: SplitMix64,
}

impl StationState {
    /// Builds a station state by scanning `cfg.folder` (resolved against `game_root` if relative).
    pub fn from_config(cfg: StationConfig, game_root: &Path) -> Self {
        let tracks = scan_folder(&cfg.folder, game_root);
        let mode = cfg.mode;
        let mut rng = SplitMix64::new(next_rng_seed());
        let current = if tracks.is_empty() {
            None
        } else if mode == PlaybackMode::Shuffle {
            Some(rng.gen_range(tracks.len()))
        } else {
            Some(0)
        };

        Self {
            config: cfg,
            tracks,
            current,
            history: Vec::new(),
            paused: false,
            mode,
            rng,
        }
    }

    /// Returns the station's TOML configuration.
    pub fn config(&self) -> &StationConfig {
        &self.config
    }

    /// Returns all discovered and deterministically sorted tracks for this station.
    pub fn tracks(&self) -> &[TrackEntry] {
        &self.tracks
    }

    /// Returns the currently active track, if the station has at least one track.
    pub fn current_track(&self) -> Option<&TrackEntry> {
        self.current.and_then(|idx| self.tracks.get(idx))
    }

    /// Returns `true` when playback is paused.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Returns the active playback mode.
    pub fn mode(&self) -> PlaybackMode {
        self.mode
    }

    /// Advances to the next track according to the active `PlaybackMode`.
    pub fn next_track(&mut self) -> Option<&TrackEntry> {
        let len = self.tracks.len();
        if len == 0 {
            self.current = None;
            return None;
        }

        let cur = self.current.unwrap_or(0).min(len - 1);
        match self.mode {
            PlaybackMode::RepeatOne => {
                self.current = Some(cur);
            }
            PlaybackMode::Sequential => {
                self.push_history(cur);
                self.current = Some((cur + 1) % len);
            }
            PlaybackMode::Shuffle => {
                self.push_history(cur);
                let next = if len == 1 {
                    0
                } else {
                    let mut candidate = self.rng.gen_range(len - 1);
                    if candidate >= cur {
                        candidate += 1;
                    }
                    candidate
                };
                self.current = Some(next);
            }
        }

        self.current_track()
    }

    /// Steps backward using the played-history stack (or wraps in `Sequential` mode).
    pub fn prev_track(&mut self) -> Option<&TrackEntry> {
        let len = self.tracks.len();
        if len == 0 {
            self.current = None;
            return None;
        }

        let cur = self.current.unwrap_or(0).min(len - 1);
        if let Some(prev) = self.history.pop() {
            self.current = Some(prev.min(len - 1));
        } else {
            match self.mode {
                PlaybackMode::Sequential => {
                    self.current = Some(if cur == 0 { len - 1 } else { cur - 1 });
                }
                PlaybackMode::Shuffle | PlaybackMode::RepeatOne => {
                    self.current = Some(cur);
                }
            }
        }

        self.current_track()
    }

    /// Toggles pause state and returns the new `is_paused` value.
    pub fn toggle_pause(&mut self) -> bool {
        self.paused = !self.paused;
        self.paused
    }

    /// Cycles playback mode in `Sequential -> Shuffle -> RepeatOne -> Sequential` order.
    pub fn cycle_mode(&mut self) -> PlaybackMode {
        self.mode = match self.mode {
            PlaybackMode::Sequential => PlaybackMode::Shuffle,
            PlaybackMode::Shuffle => PlaybackMode::RepeatOne,
            PlaybackMode::RepeatOne => PlaybackMode::Sequential,
        };
        self.mode
    }

    /// Re-scans the station folder against `game_root`, preserving the current track if still present.
    pub fn rescan(&mut self, game_root: &Path) {
        let prev_path = self.current_track().map(|entry| entry.path.clone());
        self.tracks = scan_folder(&self.config.folder, game_root);
        self.history.clear();

        if self.tracks.is_empty() {
            self.current = None;
        } else if let Some(path) = prev_path {
            self.current = Some(
                self.tracks
                    .iter()
                    .position(|entry| entry.path == path)
                    .unwrap_or(0),
            );
        } else {
            self.current = Some(0);
        }
    }

    fn push_history(&mut self, idx: usize) {
        if self.history.len() >= MAX_HISTORY {
            self.history.remove(0);
        }
        self.history.push(idx);
    }
}

/// Maps an unlimited list of enabled custom stations onto `K = native_slots` native radio slots.
#[derive(Debug, Clone)]
pub struct BankManager {
    stations: Vec<StationState>,
    native_slots: usize,
    current_bank: usize,
}

impl BankManager {
    /// Creates a bank manager from `stations`, keeping only `enabled == true` entries.
    pub fn new(stations: Vec<StationConfig>, native_slots: usize, game_root: &Path) -> Self {
        let stations = stations
            .into_iter()
            .filter(|cfg| cfg.enabled)
            .map(|cfg| StationState::from_config(cfg, game_root))
            .collect();

        Self {
            stations,
            native_slots,
            current_bank: 0,
        }
    }

    /// Returns the number of native radio slots managed per bank.
    pub fn native_slots(&self) -> usize {
        self.native_slots
    }

    /// Returns a mutable reference to the station currently mapped to `slot_idx`.
    pub fn active_slot(&mut self, slot_idx: usize) -> Option<&mut StationState> {
        let idx = self.station_index_for_slot(slot_idx)?;
        self.stations.get_mut(idx)
    }

    /// Returns a shared reference to the station currently mapped to `slot_idx`.
    pub fn active_slot_ref(&self, slot_idx: usize) -> Option<&StationState> {
        let idx = self.station_index_for_slot(slot_idx)?;
        self.stations.get(idx)
    }

    /// Switches the active bank by `delta` with wrap-around; returns `true` if the bank changed.
    pub fn switch_bank(&mut self, delta: isize) -> bool {
        let banks = self.bank_count();
        if banks <= 1 || delta == 0 {
            return false;
        }

        let next = (self.current_bank as i128 + delta as i128).rem_euclid(banks as i128) as usize;
        if next == self.current_bank {
            return false;
        }

        self.current_bank = next;
        true
    }

    /// Returns the total number of banks required to cover all enabled stations.
    pub fn bank_count(&self) -> usize {
        if self.native_slots == 0 || self.stations.is_empty() {
            0
        } else {
            self.stations.len().div_ceil(self.native_slots)
        }
    }

    /// Returns the zero-based index of the currently active bank.
    pub fn current_bank(&self) -> usize {
        self.current_bank
    }

    /// Applies reloaded station configs, preserving playback state where `station.id` matches.
    pub fn apply_reload(&mut self, stations: Vec<StationConfig>, game_root: &Path) {
        let mut previous = std::mem::take(&mut self.stations);
        let mut next_stations = Vec::new();

        for cfg in stations.into_iter().filter(|s| s.enabled) {
            let matched = if cfg.id.is_empty() {
                None
            } else {
                previous
                    .iter()
                    .position(|old| old.config.id == cfg.id)
                    .map(|idx| previous.swap_remove(idx))
            };

            if let Some(mut existing) = matched {
                if existing.config.mode != cfg.mode {
                    existing.mode = cfg.mode;
                }
                existing.config = cfg;
                existing.rescan(game_root);
                next_stations.push(existing);
            } else {
                next_stations.push(StationState::from_config(cfg, game_root));
            }
        }

        self.stations = next_stations;
        let banks = self.bank_count();
        if banks == 0 {
            self.current_bank = 0;
        } else if self.current_bank >= banks {
            self.current_bank = banks - 1;
        }
    }

    fn station_index_for_slot(&self, slot_idx: usize) -> Option<usize> {
        if slot_idx >= self.native_slots {
            return None;
        }
        self.current_bank
            .checked_mul(self.native_slots)?
            .checked_add(slot_idx)
    }
}

fn scan_folder(folder: &str, game_root: &Path) -> Vec<TrackEntry> {
    if folder.trim().is_empty() {
        return Vec::new();
    }

    let folder_path = Path::new(folder);
    let resolved = if folder_path.is_absolute() {
        folder_path.to_path_buf()
    } else {
        game_root.join(folder_path)
    };

    let Ok(entries) = fs::read_dir(&resolved) else {
        return Vec::new();
    };

    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if is_supported_audio(&path) && path.is_file() {
                Some(path)
            } else {
                None
            }
        })
        .collect();

    paths.sort();

    paths
        .into_iter()
        .map(|path| {
            let meta = read_track_meta(&path);
            TrackEntry { path, meta }
        })
        .collect()
}

fn next_rng_seed() -> u64 {
    static SEED_COUNTER: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x517C_C1B7_2722_0A95);
    let seq = SEED_COUNTER.fetch_add(1, Ordering::Relaxed);
    nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

#[derive(Debug, Clone)]
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        let mut rng = Self(seed ^ 0x9E37_79B9_7F4A_7C15);
        let _ = rng.next_u64();
        rng
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn gen_range(&mut self, upper: usize) -> usize {
        debug_assert!(upper > 0);
        (self.next_u64() % (upper as u64)) as usize
    }
}
