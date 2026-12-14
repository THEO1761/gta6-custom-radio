//! End-to-end custom radio runtime wiring: config hot-reload, banks, pipelines, hooks, and input.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use game_hooks::audio_hook::RadioAudioHook;
use game_hooks::sigscan::find_game_module;
use game_hooks::stations::{ActivatedSlots, HookStatus, ResolvedGlobals, StationTableHook};
use input_mapper::{InputBindings, InputRunner, RadioAction};
use radio_core::config::{ConfigWatcher, RadioConfig};
use radio_core::decoder::{AudioConsumer, AudioPipeline};
use radio_core::playlist::BankManager;

use crate::logger::{log_line, set_log_level, LogLevel};

const SLOT_COUNT: usize = 2;
const MODULE_POLL_ATTEMPTS: usize = 30;
const MODULE_POLL_DELAY: Duration = Duration::from_millis(500);
const TABLE_POLL_DELAY: Duration = Duration::from_secs(1);
const TABLE_WAIT_LOG_INTERVAL_SECS: u64 = 60;
const CONTROL_TICK_DELAY: Duration = Duration::from_millis(50);

struct RuntimeController {
    config_root: PathBuf,
    cfg: RadioConfig,
    master_enabled: bool,
    bank: BankManager,
    pipes: [AudioPipeline; SLOT_COUNT],
    last_loaded: [Option<PathBuf>; SLOT_COUNT],
    consecutive_errors: [usize; SLOT_COUNT],
}

impl RuntimeController {
    fn new(config_path: &Path) -> (Self, [AudioConsumer; SLOT_COUNT]) {
        let cfg = match RadioConfig::load_or_default(config_path) {
            Ok(cfg) => cfg,
            Err(err) => {
                log_line(
                    LogLevel::Warn,
                    &format!(
                        "failed to parse {}: {err}; falling back to defaults",
                        config_path.display()
                    ),
                );
                RadioConfig::default()
            }
        };
        set_log_level(parse_log_level(&cfg.log_level));

        let config_root = config_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let bank = BankManager::new(cfg.stations.clone(), SLOT_COUNT, &config_root);
        let (pipe0, cons0) = AudioPipeline::spawn();
        let (pipe1, cons1) = AudioPipeline::spawn();
        let master_enabled = cfg.enabled;

        let mut ctrl = Self {
            config_root,
            cfg,
            master_enabled,
            bank,
            pipes: [pipe0, pipe1],
            last_loaded: [None, None],
            consecutive_errors: [0; SLOT_COUNT],
        };
        ctrl.sync_all(true);
        (ctrl, [cons0, cons1])
    }

    fn enabled_station_count(&self) -> usize {
        self.cfg.stations.iter().filter(|s| s.enabled).count()
    }

    fn sync_all(&mut self, force_reload: bool) {
        for slot_idx in 0..SLOT_COUNT {
            self.sync_slot(slot_idx, force_reload);
        }
    }

    fn sync_slot(&mut self, slot_idx: usize, force_reload: bool) {
        let Some(st) = self.bank.active_slot_ref(slot_idx) else {
            self.pipes[slot_idx].set_volume(0.0);
            self.pipes[slot_idx].set_paused(true);
            if self.last_loaded[slot_idx].is_some() {
                self.last_loaded[slot_idx] = None;
                self.pipes[slot_idx].load_track(None);
            }
            return;
        };

        let gain = if self.master_enabled {
            self.cfg.master_volume * st.config().volume
        } else {
            0.0
        };
        self.pipes[slot_idx].set_volume(gain);
        self.pipes[slot_idx].set_paused(!self.master_enabled || st.is_paused());

        let desired = st.current_track().map(|t| t.path.clone());
        if force_reload || self.last_loaded[slot_idx] != desired {
            self.last_loaded[slot_idx] = desired.clone();
            self.pipes[slot_idx].load_track(desired);
            if let Some(track) = st.current_track() {
                let artist = if track.meta.artist.is_empty() {
                    "Unknown Artist"
                } else {
                    track.meta.artist.as_str()
                };
                log_line(
                    LogLevel::Info,
                    &format!(
                        "slot {} ({}) loading track: {} - {}",
                        slot_idx,
                        st.config().name,
                        artist,
                        track.meta.title
                    ),
                );
            }
        }
    }

    fn handle_action(
        &mut self,
        action: RadioAction,
        active_slot: Option<usize>,
        watcher: &mut ConfigWatcher,
    ) -> bool {
        let target_slot = active_slot.unwrap_or(0).min(SLOT_COUNT - 1);
        match action {
            RadioAction::NextTrack => {
                if let Some(st) = self.bank.active_slot(target_slot) {
                    st.next_track();
                    self.consecutive_errors[target_slot] = 0;
                    self.sync_slot(target_slot, true);
                }
                false
            }
            RadioAction::PrevTrack => {
                if let Some(st) = self.bank.active_slot(target_slot) {
                    st.prev_track();
                    self.consecutive_errors[target_slot] = 0;
                    self.sync_slot(target_slot, true);
                }
                false
            }
            RadioAction::PauseResume => {
                if let Some(st) = self.bank.active_slot(target_slot) {
                    let paused = st.toggle_pause();
                    let name = st.config().name.clone();
                    self.sync_slot(target_slot, false);
                    log_line(
                        LogLevel::Info,
                        &format!("slot {target_slot} ({name}) paused={paused}"),
                    );
                }
                false
            }
            RadioAction::CycleMode => {
                if let Some(st) = self.bank.active_slot(target_slot) {
                    let mode = st.cycle_mode();
                    log_line(
                        LogLevel::Info,
                        &format!("slot {target_slot} ({}) mode -> {mode:?}", st.config().name),
                    );
                }
                false
            }
            RadioAction::NextBank | RadioAction::PrevBank => {
                let delta = if matches!(action, RadioAction::NextBank) {
                    1
                } else {
                    -1
                };
                if self.bank.switch_bank(delta) {
                    self.consecutive_errors = [0; SLOT_COUNT];
                    self.sync_all(true);
                    let s0 = self
                        .bank
                        .active_slot_ref(0)
                        .map_or("<empty>", |s| s.config().name.as_str());
                    let s1 = self
                        .bank
                        .active_slot_ref(1)
                        .map_or("<empty>", |s| s.config().name.as_str());
                    log_line(
                        LogLevel::Info,
                        &format!(
                            "switched bank {}/{}: slot0=\"{s0}\" slot1=\"{s1}\"",
                            self.bank.current_bank() + 1,
                            self.bank.bank_count().max(1)
                        ),
                    );
                }
                false
            }
            RadioAction::HotReload => match watcher.poll_reload_now() {
                Some(Ok(new_cfg)) => self.apply_reloaded_config(new_cfg),
                Some(Err(err)) => {
                    log_line(
                        LogLevel::Warn,
                        &format!("manual hot-reload error: {err}; keeping current config"),
                    );
                    false
                }
                None => {
                    let current_cfg = self.cfg.clone();
                    self.apply_reloaded_config(current_cfg)
                }
            },
            RadioAction::ToggleMaster => {
                self.master_enabled = !self.master_enabled;
                self.sync_all(false);
                log_line(
                    LogLevel::Info,
                    &format!(
                        "master custom radio {}",
                        if self.master_enabled {
                            "enabled"
                        } else {
                            "disabled"
                        }
                    ),
                );
                false
            }
        }
    }

    fn apply_reloaded_config(&mut self, new_cfg: RadioConfig) -> bool {
        let controls_changed = new_cfg.controls != self.cfg.controls;
        set_log_level(parse_log_level(&new_cfg.log_level));
        self.master_enabled = new_cfg.enabled;
        self.bank
            .apply_reload(new_cfg.stations.clone(), &self.config_root);
        self.cfg = new_cfg;
        self.consecutive_errors = [0; SLOT_COUNT];
        self.sync_all(false);
        log_line(
            LogLevel::Info,
            &format!(
                "config reloaded (enabled={}, banks={}, controls_changed={controls_changed})",
                self.master_enabled,
                self.bank.bank_count()
            ),
        );
        controls_changed
    }

    fn poll_track_ended(&mut self) {
        for slot_idx in 0..SLOT_COUNT {
            if !self.pipes[slot_idx].take_track_ended() {
                continue;
            }
            let decode_err = self.pipes[slot_idx].last_decode_error();
            let track_count = self
                .bank
                .active_slot_ref(slot_idx)
                .map_or(0, |s| s.tracks().len());

            if let Some(err_msg) = decode_err {
                log_line(
                    LogLevel::Warn,
                    &format!("slot {slot_idx} decode error: {err_msg}"),
                );
                self.consecutive_errors[slot_idx] += 1;
                if track_count == 0 || self.consecutive_errors[slot_idx] >= track_count {
                    log_line(
                        LogLevel::Warn,
                        &format!(
                            "slot {slot_idx} halted auto-advance after {track_count} consecutive decode failure(s)"
                        ),
                    );
                    continue;
                }
            } else {
                self.consecutive_errors[slot_idx] = 0;
            }

            if let Some(st) = self.bank.active_slot(slot_idx) {
                st.next_track();
                self.sync_slot(slot_idx, true);
            }
        }
    }
}

fn parse_log_level(raw: &str) -> LogLevel {
    match raw.trim().to_ascii_lowercase().as_str() {
        "error" => LogLevel::Error,
        "warn" | "warning" => LogLevel::Warn,
        "debug" => LogLevel::Debug,
        _ => LogLevel::Info,
    }
}

fn respawn_input_runner(
    input_runner: &mut InputRunner,
    cfg: &RadioConfig,
    tx: &Sender<RadioAction>,
    running: &mut Arc<AtomicBool>,
) {
    input_runner.stop();
    *running = Arc::new(AtomicBool::new(true));
    *input_runner = InputRunner::spawn(
        InputBindings::from_config(&cfg.controls),
        tx.clone(),
        Arc::clone(running),
    );
    log_line(
        LogLevel::Info,
        "reloaded input bindings and respawned InputRunner",
    );
}

fn maybe_expand_activated_slots(
    hook: &mut StationTableHook,
    resolved: &ResolvedGlobals,
    activated: &mut ActivatedSlots,
    desired_slots: usize,
) {
    let target = desired_slots.clamp(1, SLOT_COUNT);
    if target <= activated.slots.len() {
        return;
    }
    if let Some(updated) = hook.activate_custom_slots(resolved, target) {
        for slot in &updated.slots {
            if !activated
                .slots
                .iter()
                .any(|s| s.custom_slot_idx == slot.custom_slot_idx)
            {
                log_line(
                    LogLevel::Info,
                    &format!(
                        "unlocked additional custom slot={} station_idx={} hash=0x{:08x}",
                        slot.custom_slot_idx, slot.station_index, slot.name_hash
                    ),
                );
            }
        }
        *activated = updated;
    }
}

/// Runs the complete custom radio mod pipeline on the background runtime thread.
pub fn run_mod_runtime(config_path: PathBuf) {
    let (mut ctrl, [cons0, cons1]) = RuntimeController::new(&config_path);
    let mut watcher = ConfigWatcher::new(config_path);

    let mut found_module = None;
    for attempt in 0..MODULE_POLL_ATTEMPTS {
        if let Some(module) = find_game_module() {
            found_module = Some(module);
            break;
        }
        if attempt + 1 < MODULE_POLL_ATTEMPTS {
            std::thread::sleep(MODULE_POLL_DELAY);
        }
    }
    let Some(module) = found_module else {
        log_line(
            LogLevel::Warn,
            "game module not found after 30 polls (15s); exiting custom radio runtime",
        );
        return;
    };
    log_line(
        LogLevel::Info,
        &format!(
            "located game module: base=0x{:016x} image_size=0x{:x} sections={}",
            module.base,
            module.image_size,
            module.sections.len()
        ),
    );

    let resolved = match StationTableHook::probe_module(&module) {
        HookStatus::Active(resolved) => {
            log_line(
                LogLevel::Info,
                &format!(
                    "sigscan active: init=0x{:x} mgr_init=0x{:x} submix_init=0x{:x} mgr_ptr_rva=0x{:x} submix_reg_rva=0x{:x} mixer_ptr_rva=0x{:x}",
                    resolved.radio_init_class_rva,
                    resolved.radio_mgr_init_rva,
                    resolved.radio_submix_init_rva,
                    resolved.radio_mgr_ptr_rva,
                    resolved.submix_reg_rva,
                    resolved.mixer_device_ptr_rva
                ),
            );
            resolved
        }
        HookStatus::Passthrough(reason) => {
            log_line(LogLevel::Warn, &format!("game-hooks passthrough: {reason}"));
            return;
        }
    };

    let mut elapsed_secs: u64 = 0;
    let (snap, submix) = loop {
        let snap_opt = StationTableHook::snapshot_stations(&resolved);
        let submix_opt = StationTableHook::snapshot_submix_indices(&resolved);
        let stations_ready = snap_opt.as_ref().is_some_and(|s| s.num_stations > 0);
        let submix_ready = submix_opt
            .as_ref()
            .is_some_and(|s| s.slots.iter().any(|slot| slot.radio_s >= 0));
        if let (Some(snap), Some(submix)) = (snap_opt, submix_opt) {
            if stations_ready && submix_ready {
                break (snap, submix);
            }
        }
        std::thread::sleep(TABLE_POLL_DELAY);
        elapsed_secs = elapsed_secs.saturating_add(1);
        if elapsed_secs.is_multiple_of(TABLE_WAIT_LOG_INTERVAL_SECS) {
            log_line(
                LogLevel::Info,
                &format!(
                    "still waiting for GTA VI radio tables (elapsed={}s, stations_ready={}, submix_ready={})",
                    elapsed_secs, stations_ready, submix_ready
                ),
            );
        }
    };

    log_line(
        LogLevel::Info,
        &format!(
            "radio tables ready: mgr=0x{:016x} num_stations={} num_visible={} mixer=0x{:016x}",
            snap.mgr_ptr, snap.num_stations, snap.num_visible, submix.mixer_ptr
        ),
    );

    let desired_slots = ctrl.enabled_station_count().clamp(1, SLOT_COUNT);
    let mut hook = StationTableHook::new(Some(resolved.clone()));
    let Some(mut activated) = hook.activate_custom_slots(&resolved, desired_slots) else {
        log_line(
            LogLevel::Warn,
            "failed to activate custom radio slots in volatile RAM; degrading to passthrough",
        );
        return;
    };

    for slot in &activated.slots {
        log_line(
            LogLevel::Info,
            &format!(
                "activated custom slot={} station_idx={} hash=0x{:08x} orig_flags=0x{:08x} orig_order={}",
                slot.custom_slot_idx,
                slot.station_index,
                slot.name_hash,
                slot.orig_flags,
                slot.orig_wheel_order
            ),
        );
    }

    let submix_slots: Vec<(usize, i16, i16, i16, i16)> = submix
        .slots
        .iter()
        .map(|s| (s.slot, s.radio_dj_sc, s.radio_dsp, s.radio_m, s.radio_s))
        .collect();

    let audio_hook =
        match RadioAudioHook::install(&module, &submix_slots, [Some(cons0), Some(cons1)]) {
            Ok(h) => {
                log_line(
                    LogLevel::Info,
                    "installed RAGE audMixerSubmix audio hooks (48 kHz stereo PCM ready)",
                );
                h
            }
            Err(err) => {
                log_line(
                    LogLevel::Warn,
                    &format!("audio hook failed ({err}); restoring slots and running passthrough"),
                );
                activated.restore();
                return;
            }
        };

    let (tx, rx) = std::sync::mpsc::channel::<RadioAction>();
    let mut running = Arc::new(AtomicBool::new(true));
    let mut input_runner = InputRunner::spawn(
        InputBindings::from_config(&ctrl.cfg.controls),
        tx.clone(),
        Arc::clone(&running),
    );

    let mut prev_mapping = [None; 8];
    let mut prev_active_slot: Option<usize> = None;
    let mut logged_first_injected = false;

    loop {
        let raw_mapping = hook.poll_active_hardware_slots(activated.mgr_ptr, &activated);
        let effective_mapping = if ctrl.master_enabled {
            raw_mapping
        } else {
            [None; 8]
        };
        if effective_mapping != prev_mapping {
            audio_hook.update_hw_slot_mapping(effective_mapping);
            prev_mapping = effective_mapping;
        }

        let active_slot = if ctrl.master_enabled {
            hook.active_custom_slot()
        } else {
            None
        };
        if active_slot != prev_active_slot {
            match active_slot {
                Some(slot_idx) => {
                    let name = ctrl
                        .bank
                        .active_slot_ref(slot_idx)
                        .map_or("<unassigned>", |s| s.config().name.as_str());
                    log_line(
                        LogLevel::Info,
                        &format!("tuned into custom slot {slot_idx} ({name})"),
                    );
                }
                None => {
                    log_line(
                        LogLevel::Info,
                        "tuned away from custom radio (stock passthrough)",
                    );
                }
            }
            prev_active_slot = active_slot;
        }

        if !logged_first_injected {
            let frames = audio_hook.injected_frame_count();
            if frames > 0 {
                logged_first_injected = true;
                log_line(
                    LogLevel::Info,
                    &format!("first 48 kHz stereo PCM frame injected into audMixerSubmix (frames={frames})"),
                );
            }
        }

        if let Some(reload_res) = watcher.poll_reload() {
            match reload_res {
                Ok(new_cfg) => {
                    let controls_changed = ctrl.apply_reloaded_config(new_cfg);
                    maybe_expand_activated_slots(
                        &mut hook,
                        &resolved,
                        &mut activated,
                        ctrl.enabled_station_count(),
                    );
                    if controls_changed {
                        respawn_input_runner(&mut input_runner, &ctrl.cfg, &tx, &mut running);
                    }
                }
                Err(err) => {
                    log_line(
                        LogLevel::Warn,
                        &format!("config hot-reload error: {err}; keeping previous config"),
                    );
                }
            }
        }

        while let Ok(action) = rx.try_recv() {
            let controls_changed = ctrl.handle_action(action, active_slot, &mut watcher);
            if matches!(action, RadioAction::HotReload) {
                maybe_expand_activated_slots(
                    &mut hook,
                    &resolved,
                    &mut activated,
                    ctrl.enabled_station_count(),
                );
            }
            if controls_changed {
                respawn_input_runner(&mut input_runner, &ctrl.cfg, &tx, &mut running);
            }
        }

        ctrl.poll_track_ended();
        std::thread::sleep(CONTROL_TICK_DELAY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "gta6_runtime_{prefix}_{}_{}",
                std::process::id(),
                id
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("mkdir temp");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_wav(path: &Path, frames: usize, amp: f32) {
        let sample_rate = 48_000u32;
        let mut pcm = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / sample_rate as f32;
            let s = ((TAU * 440.0 * t).sin() * amp * 32767.0)
                .round()
                .clamp(-32768.0, 32767.0) as i16;
            pcm.push(s);
            pcm.push(s);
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
    fn test_runtime_controller_actions_reload_and_auto_advance() {
        let dir = TempDir::new("ctrl");
        let st0_dir = dir.path.join("st0");
        let st1_dir = dir.path.join("st1");
        let st2_dir = dir.path.join("st2");
        fs::create_dir_all(&st0_dir).unwrap();
        fs::create_dir_all(&st1_dir).unwrap();
        fs::create_dir_all(&st2_dir).unwrap();

        let track_a = st0_dir.join("01_a.wav");
        let track_b = st0_dir.join("02_b.wav");
        write_wav(&track_a, 2_400, 0.7);
        write_wav(&track_b, 9_600, 0.7);
        write_wav(&st1_dir.join("01_s1.wav"), 9_600, 0.5);
        write_wav(&st2_dir.join("01_s2.wav"), 9_600, 0.5);

        let cfg_path = dir.path.join("custom_radio.toml");
        let toml_text = r#"
enabled = true
log_level = "info"
master_volume = 1.0

[[stations]]
id = "s0"
name = "Station Zero"
folder = "st0"
mode = "sequential"
volume = 1.0
enabled = true

[[stations]]
id = "s1"
name = "Station One"
folder = "st1"
mode = "sequential"
volume = 0.8
enabled = true

[[stations]]
id = "s2"
name = "Station Two"
folder = "st2"
mode = "sequential"
volume = 0.9
enabled = true
"#;
        fs::write(&cfg_path, toml_text).unwrap();

        let (mut ctrl, mut consumers) = RuntimeController::new(&cfg_path);
        let mut watcher = ConfigWatcher::new(cfg_path.clone());

        assert_eq!(
            ctrl.bank
                .active_slot_ref(0)
                .and_then(|s| s.current_track())
                .map(|t| t.path.clone()),
            Some(track_a.clone())
        );

        assert!(!ctrl.handle_action(RadioAction::NextTrack, Some(0), &mut watcher));
        assert_eq!(ctrl.last_loaded[0], Some(track_b.clone()));
        assert!(!ctrl.handle_action(RadioAction::PrevTrack, Some(0), &mut watcher));
        assert_eq!(ctrl.last_loaded[0], Some(track_a.clone()));

        assert!(!ctrl.handle_action(RadioAction::PauseResume, None, &mut watcher));
        assert!(ctrl.bank.active_slot_ref(0).unwrap().is_paused());
        assert!(!ctrl.handle_action(RadioAction::PauseResume, None, &mut watcher));
        assert!(!ctrl.bank.active_slot_ref(0).unwrap().is_paused());
        assert!(!ctrl.handle_action(RadioAction::CycleMode, Some(0), &mut watcher));

        assert!(!ctrl.handle_action(RadioAction::CycleMode, Some(0), &mut watcher));
        assert!(!ctrl.handle_action(RadioAction::CycleMode, Some(0), &mut watcher));

        let mut buf = [0i16; 512];
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            let _ = consumers[0].read_pcm_i16_stereo(&mut buf);
            ctrl.poll_track_ended();
            if ctrl.last_loaded[0] == Some(track_b.clone()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(ctrl.last_loaded[0], Some(track_b));

        assert!(!ctrl.handle_action(RadioAction::NextBank, Some(0), &mut watcher));
        assert_eq!(ctrl.bank.current_bank(), 1);
        assert_eq!(ctrl.bank.active_slot_ref(0).unwrap().config().id, "s2");
        assert!(!ctrl.handle_action(RadioAction::PrevBank, Some(0), &mut watcher));
        assert_eq!(ctrl.bank.current_bank(), 0);

        assert!(!ctrl.handle_action(RadioAction::ToggleMaster, Some(0), &mut watcher));
        assert!(!ctrl.master_enabled);
        assert!(!ctrl.handle_action(RadioAction::ToggleMaster, Some(0), &mut watcher));
        assert!(ctrl.master_enabled);

        let mut updated = ctrl.cfg.clone();
        updated.master_volume = 0.5;
        assert!(!ctrl.apply_reloaded_config(updated.clone()));
        updated.controls.next_track_pad = "LB+X".to_owned();
        assert!(ctrl.apply_reloaded_config(updated.clone()));

        // Verify RadioAction::HotReload detects updated file on disk with changed controls
        updated.controls.pause_pad = "LB+Y".to_owned();
        updated.save(&cfg_path).expect("save updated config");
        assert!(ctrl.handle_action(RadioAction::HotReload, Some(0), &mut watcher));

        // Verify respawn_input_runner leaves new runner alive with running == true
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut running = Arc::new(AtomicBool::new(true));
        let mut runner = InputRunner::spawn(
            InputBindings::from_config(&ctrl.cfg.controls),
            tx.clone(),
            Arc::clone(&running),
        );
        respawn_input_runner(&mut runner, &ctrl.cfg, &tx, &mut running);
        assert!(running.load(Ordering::Acquire));
        runner.stop();
        assert!(!running.load(Ordering::Acquire));
    }
}
