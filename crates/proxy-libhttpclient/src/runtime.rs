//! End-to-end custom radio runtime wiring: config hot-reload, banks, pipelines, hooks, and input.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use game_hooks::audio_hook::RadioAudioHook;
use game_hooks::sigscan::find_game_module;
use game_hooks::stations::{ActivatedSlots, HookStatus, ResolvedGlobals, StationTableHook};
use game_hooks::{
    mode_banner_tag, monotonic_now_ms, HudMetadataHook, StockSkipController, BANNER_DURATION_MS,
    CUSTOM_ARTIST_HASHES, CUSTOM_TITLE_HASHES, RELOAD_BANNER_TAG,
};
use input_mapper::{InputBindings, InputRunner, RadioAction};
use radio_core::config::{ConfigWatcher, RadioConfig, StationConfig};
use radio_core::cover::load_or_generate_cover;
use radio_core::decoder::{AudioConsumer, AudioPipeline};
use radio_core::metadata::TrackMeta;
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
    hud: Option<HudMetadataHook>,
    bound_slots: [bool; SLOT_COUNT],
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
            hud: None,
            bound_slots: [false; SLOT_COUNT],
        };
        ctrl.sync_all(true);
        (ctrl, [cons0, cons1])
    }

    fn attach_hud(&mut self, hud: HudMetadataHook, activated: &ActivatedSlots) {
        self.hud = Some(hud);
        self.bind_activated_slots(activated, true, None);
    }

    fn bind_activated_slots(
        &mut self,
        activated: &ActivatedSlots,
        force_refresh: bool,
        banner_tag: Option<&str>,
    ) {
        let mut active_flags = [false; SLOT_COUNT];
        for slot in &activated.slots {
            let idx = slot.custom_slot_idx;
            if idx >= SLOT_COUNT {
                continue;
            }
            active_flags[idx] = true;
            let newly_bound = !self.bound_slots[idx];
            if newly_bound || force_refresh {
                if let Some(hud) = &self.hud {
                    hud.bind_slot_hashes(
                        idx,
                        slot.name_hash,
                        Some(CUSTOM_TITLE_HASHES[idx]),
                        Some(CUSTOM_ARTIST_HASHES[idx]),
                    );
                }
                self.bound_slots[idx] = true;
                self.push_slot_display(idx, banner_tag);
                self.push_slot_cover(idx);
            }
        }
        // Release HUD bindings for slots removed when the user deletes/disables stations.
        for (idx, is_active) in active_flags.iter().enumerate() {
            if !is_active && self.bound_slots[idx] {
                if let Some(hud) = &self.hud {
                    hud.bind_slot_hashes(idx, 0, None, None);
                }
                self.bound_slots[idx] = false;
            }
        }
    }

    fn slot_display_info(&self, slot_idx: usize) -> (&str, TrackMeta) {
        if let Some(st) = self.bank.active_slot_ref(slot_idx) {
            let name = if st.config().name.trim().is_empty() {
                st.config().id.as_str()
            } else {
                st.config().name.as_str()
            };
            let meta = st
                .current_track()
                .map_or_else(TrackMeta::default, |t| t.meta.clone());
            (name, meta)
        } else {
            ("", TrackMeta::default())
        }
    }

    fn push_slot_display(&self, slot_idx: usize, banner_tag: Option<&str>) {
        if slot_idx >= SLOT_COUNT || !self.bound_slots[slot_idx] {
            return;
        }
        let Some(hud) = &self.hud else {
            return;
        };
        let (station_name, meta) = self.slot_display_info(slot_idx);
        let banner =
            banner_tag.map(|tag| (tag, monotonic_now_ms().saturating_add(BANNER_DURATION_MS)));
        hud.update_slot_display(slot_idx, station_name, &meta, banner);
    }

    fn push_slot_cover(&self, slot_idx: usize) {
        if slot_idx >= SLOT_COUNT || !self.bound_slots[slot_idx] {
            return;
        }
        let Some(hud) = &self.hud else {
            return;
        };
        let default_cfg = StationConfig::default();
        let cfg = self
            .bank
            .active_slot_ref(slot_idx)
            .map_or(&default_cfg, |s| s.config());
        let cover = load_or_generate_cover(cfg, &self.config_root);
        let icon_label = if cfg.icon.trim().is_empty() {
            "<generated>"
        } else {
            cfg.icon.as_str()
        };
        hud.upload_slot_cover(slot_idx, &cover);
        log_line(
            LogLevel::Info,
            &format!(
                "staged cover for slot {slot_idx} ({}x{}, gen={}, icon={icon_label:?})",
                cover.width,
                cover.height,
                hud.cached_cover_generation(slot_idx)
            ),
        );
    }

    fn push_all_covers(&self) {
        for slot_idx in 0..SLOT_COUNT {
            self.push_slot_cover(slot_idx);
        }
    }

    fn push_all_hud(&self, banner_tag: Option<&str>, include_covers: bool) {
        for slot_idx in 0..SLOT_COUNT {
            self.push_slot_display(slot_idx, banner_tag);
            if include_covers {
                self.push_slot_cover(slot_idx);
            }
        }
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
            if force_reload || self.last_loaded[slot_idx].is_some() {
                self.last_loaded[slot_idx] = None;
                self.pipes[slot_idx].load_track(None);
                self.push_slot_display(slot_idx, None);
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
            self.push_slot_display(slot_idx, None);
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

    fn dispatch_runtime_action(
        &mut self,
        action: RadioAction,
        active_slot: Option<usize>,
        watcher: &mut ConfigWatcher,
        station_hook: &StationTableHook,
        stock_skip: Option<&StockSkipController>,
    ) -> bool {
        if matches!(action, RadioAction::NextTrack | RadioAction::PrevTrack)
            && active_slot.is_none()
        {
            match (stock_skip, station_hook.active_tuned_station_info()) {
                (Some(skip), Some((station_ptr, station_hash))) => {
                    let kind = skip.classify_station(station_hash, station_hook);
                    let outcome = skip.handle_action(kind, action, Some(station_ptr));
                    log_line(
                        LogLevel::Info,
                        &format!(
                            "stock skip action={action} hash=0x{station_hash:08x} kind={kind:?} outcome={outcome:?}"
                        ),
                    );
                }
                (Some(_), None) => {
                    log_line(
                        LogLevel::Debug,
                        &format!("stock skip ignored ({action}): no active tuned station"),
                    );
                }
                (None, _) => {
                    log_line(
                        LogLevel::Debug,
                        &format!("stock skip unavailable for {action} while on stock radio"),
                    );
                }
            }
            return false;
        }

        self.handle_action(action, active_slot, watcher)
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
                    let banner = paused.then_some("[Paused]");
                    self.push_slot_display(target_slot, banner);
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
                    let name = st.config().name.clone();
                    self.push_slot_display(target_slot, Some(mode_banner_tag(mode)));
                    log_line(
                        LogLevel::Info,
                        &format!("slot {target_slot} ({name}) mode -> {mode:?}"),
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
                    self.push_all_covers();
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
        self.push_all_hud(Some(RELOAD_BANNER_TAG), true);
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

fn sync_activated_slots(
    hook: &mut StationTableHook,
    resolved: &ResolvedGlobals,
    activated: &mut ActivatedSlots,
    desired_slots: usize,
) -> bool {
    let target = desired_slots.min(SLOT_COUNT);
    if target == activated.slots.len() {
        return false;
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
        for old_slot in &activated.slots {
            if !updated
                .slots
                .iter()
                .any(|s| s.custom_slot_idx == old_slot.custom_slot_idx)
            {
                log_line(
                    LogLevel::Info,
                    &format!(
                        "released removed custom slot={} station_idx={} hash=0x{:08x}",
                        old_slot.custom_slot_idx, old_slot.station_index, old_slot.name_hash
                    ),
                );
            }
        }
        *activated = updated;
        return true;
    }
    false
}

/// Runs the complete custom radio mod pipeline on the background runtime thread.
pub fn run_mod_runtime(config_path: PathBuf) {
    let (mut ctrl, [cons0, cons1]) = RuntimeController::new(&config_path);
    let mut watcher = ConfigWatcher::new(config_path);

    let mut found_ready = None;
    let mut last_passthrough_reason: Option<String> = None;
    for attempt in 0..MODULE_POLL_ATTEMPTS {
        if let Some(module) = find_game_module() {
            match StationTableHook::probe_module(&module) {
                HookStatus::Active(resolved) => {
                    found_ready = Some((module, resolved));
                    break;
                }
                HookStatus::Passthrough(reason) => {
                    if last_passthrough_reason.as_deref() != Some(reason.as_str()) {
                        log_line(
                            LogLevel::Warn,
                            &format!(
                                "transient game-hooks probe mismatch at base=0x{:016x} (attempt {}/{}): {reason}; retrying",
                                module.base,
                                attempt + 1,
                                MODULE_POLL_ATTEMPTS
                            ),
                        );
                        last_passthrough_reason = Some(reason);
                    }
                }
            }
        }
        if attempt + 1 < MODULE_POLL_ATTEMPTS {
            std::thread::sleep(MODULE_POLL_DELAY);
        }
    }
    let Some((module, resolved)) = found_ready else {
        if let Some(reason) = last_passthrough_reason {
            log_line(LogLevel::Warn, &format!("game-hooks passthrough: {reason}"));
        } else {
            log_line(
                LogLevel::Warn,
                "game module not found after 30 polls (15s); exiting custom radio runtime",
            );
        }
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

    let desired_slots = ctrl.enabled_station_count().min(SLOT_COUNT);
    let mut hook = StationTableHook::new(Some(resolved.clone()));
    let Some(mut activated) = hook.activate_custom_slots(&resolved, desired_slots) else {
        log_line(
            LogLevel::Warn,
            "failed to activate custom radio slots in volatile RAM; degrading to passthrough",
        );
        return;
    };

    if let Some(hidden) = &activated.unlocked_hidden {
        log_line(
            LogLevel::Info,
            &format!(
                "unlocked native hidden station idx={} hash=0x{:08x} (stock audio preserved)",
                hidden.station_index, hidden.name_hash
            ),
        );
    }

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

    match HudMetadataHook::install(module.base, module.image_size) {
        Ok(hud) => {
            let has_resolve = hud.has_resolve_hook();
            let has_ctext = hud.has_ctext_hook();
            let has_track_hashes = hud.has_track_hash_hooks();
            let has_inner_track = hud.has_inner_track_hash_hooks();
            let has_station_ui = hud.has_station_ui_info_hook();
            let has_text_probe = hud.has_locked_text_lookup();
            let has_cover_bridge = hud.has_cover_bridge();
            let has_does_ttdb = hud.has_does_ttdb_exist_hook();
            let has_ttdb_loader = hud.has_ttdb_loader_hooks();
            let has_ttdb_dims = hud.has_ttdb_dimensions_hook();
            let has_ttdb_lookup = hud.has_ttdb_lookup_hook();
            let cjk_enabled = game_hooks::detect_system_cjk_support();
            let ui_entries = StationTableHook::snapshot_station_ui_entries(activated.mgr_ptr);
            let ui_report = hud.configure_station_ui_entries(&ui_entries);
            ctrl.attach_hud(hud, &activated);
            log_line(
                LogLevel::Info,
                &format!(
                    "installed native HUD metadata hooks (GetString=true, Resolve={has_resolve}, CText_GetByHash={has_ctext}, track_outer={has_track_hashes}, track_inner={has_inner_track}, station_ui={has_station_ui}, cover_bridge={has_cover_bridge}, does_ttdb={has_does_ttdb}, ttdb_loader={has_ttdb_loader}, ttdb_dims={has_ttdb_dims}, ttdb_lookup={has_ttdb_lookup}, text_probe={has_text_probe}, ui_entries={}, ui_name_field={:?}, modal_f04=0x{:08x}, cjk={cjk_enabled}, {} slot(s) bound)",
                    ui_report.rows.len(),
                    ui_report.detected_name_field,
                    ui_report.modal_field_04,
                    activated.slots.len()
                ),
            );
            for (idx, row) in ui_report.rows.iter().take(32).enumerate() {
                let mut notes = Vec::new();
                if let Some(t) = &row.field_00_text {
                    notes.push(format!("f00={t:?}"));
                }
                if let Some(t) = &row.field_04_text {
                    notes.push(format!("f04={t:?}"));
                }
                if let Some(s) = &row.field_08_cstr {
                    notes.push(format!("f08_str={s:?}"));
                }
                if let Some(t) = &row.field_08_cstr_text {
                    notes.push(format!("f08_gxt={t:?}"));
                }
                if let Some(t) = &row.field_08_lo_text {
                    notes.push(format!("f08lo={t:?}"));
                }
                if let Some(t) = &row.field_08_hi_text {
                    notes.push(format!("f08hi={t:?}"));
                }
                if let Some(t) = &row.field_10_text {
                    notes.push(format!("f10={t:?}"));
                }
                let e = row.entry;
                log_line(
                    LogLevel::Debug,
                    &format!(
                        "station_ui[{idx}] hash=0x{:08x} f04=0x{:08x} f08=0x{:016x} f10=0x{:08x} {}",
                        e.station_hash,
                        e.field_04,
                        e.field_08,
                        e.field_10,
                        notes.join(" ")
                    ),
                );
            }
        }
        Err(err) => {
            log_line(
                LogLevel::Warn,
                &format!("HUD metadata hook unavailable ({err}); continuing without HUD override"),
            );
        }
    }

    let stock_skip = match StockSkipController::install(module.base, module.image_size) {
        Ok(skip) => {
            log_line(
                LogLevel::Info,
                "resolved native stock-radio track skip handlers (20 music stations ready, talk stations excluded)",
            );
            Some(skip)
        }
        Err(err) => {
            log_line(
                LogLevel::Warn,
                &format!("stock track-skip signatures unavailable ({err}); continuing without stock skip"),
            );
            None
        }
    };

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
    let mut prev_slot_tracks: [Option<usize>; SLOT_COUNT] = [None; SLOT_COUNT];
    let mut logged_first_injected = false;
    let mut logged_first_resolve_hit = false;
    let mut logged_first_ctext_hit = false;
    let mut logged_first_track_inner_hit = false;
    let mut logged_first_track_outer_hit = false;
    let mut logged_first_station_ui_hit = false;
    let mut logged_first_station_text_hit = false;
    let mut logged_first_cover_lookup = false;
    let mut logged_first_cover_loader = false;
    let mut logged_first_cover_dims = false;
    let mut logged_first_cover_upload = false;
    let mut logged_first_cover_resolve = false;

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

        if let (Some(hud), Some(skip)) = (&ctrl.hud, &stock_skip) {
            let mut cur_tracks: [Option<usize>; SLOT_COUNT] = [None; SLOT_COUNT];
            if ctrl.master_enabled {
                for slot in &activated.slots {
                    if slot.custom_slot_idx < SLOT_COUNT {
                        cur_tracks[slot.custom_slot_idx] = skip.current_track_ptr(slot.station_ptr);
                    }
                }
            }
            for (slot_idx, track_opt) in cur_tracks.iter().copied().enumerate() {
                if track_opt != prev_slot_tracks[slot_idx] {
                    hud.set_slot_track_ptr(slot_idx, track_opt);
                    if let Some(ptr) = track_opt {
                        log_line(
                            LogLevel::Debug,
                            &format!("slot {slot_idx} native audRadioTrack=0x{ptr:016x}"),
                        );
                    }
                    prev_slot_tracks[slot_idx] = track_opt;
                }
            }
        }

        let active_slot = if ctrl.master_enabled {
            hook.active_custom_slot()
        } else {
            None
        };
        if active_slot != prev_active_slot {
            if let Some(hud) = &ctrl.hud {
                hud.set_active_custom_slot(active_slot);
            }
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
        if let Some(hud) = &ctrl.hud {
            let hits = hud.override_hit_counts();
            if !logged_first_resolve_hit && hits.resolve_hits > 0 {
                logged_first_resolve_hit = true;
                log_line(
                    LogLevel::Info,
                    &format!(
                        "HUD fwLocalisedString::Resolve override active (hits={})",
                        hits.resolve_hits
                    ),
                );
            }
            if !logged_first_ctext_hit && hits.ctext_hits > 0 {
                logged_first_ctext_hit = true;
                log_line(
                    LogLevel::Info,
                    &format!(
                        "HUD CText_GetByHash override active (hits={})",
                        hits.ctext_hits
                    ),
                );
            }
            if !logged_first_track_inner_hit && hits.track_inner_hits > 0 {
                logged_first_track_inner_hit = true;
                log_line(
                    LogLevel::Info,
                    &format!(
                        "HUD inner track title/artist override active (hits={})",
                        hits.track_inner_hits
                    ),
                );
            }
            if !logged_first_track_outer_hit && hits.track_outer_hits > 0 {
                logged_first_track_outer_hit = true;
                log_line(
                    LogLevel::Info,
                    &format!(
                        "HUD outer track title/artist override active (hits={})",
                        hits.track_outer_hits
                    ),
                );
            }
            if !logged_first_station_ui_hit && hits.station_ui_info_hits > 0 {
                logged_first_station_ui_hit = true;
                log_line(
                    LogLevel::Info,
                    &format!(
                        "HUD GetStationUiInfo override active (hits={})",
                        hits.station_ui_info_hits
                    ),
                );
            }
            if !logged_first_station_text_hit && hits.station_text_hits > 0 {
                logged_first_station_text_hit = true;
                log_line(
                    LogLevel::Info,
                    &format!(
                        "HUD station display-name text override active (hits={})",
                        hits.station_text_hits
                    ),
                );
            }
            if !logged_first_cover_lookup && hits.cover_lookup_hits > 0 {
                logged_first_cover_lookup = true;
                log_line(
                    LogLevel::Info,
                    &format!(
                        "HUD TtdbLookup custom cover gate active (hits={})",
                        hits.cover_lookup_hits
                    ),
                );
            }
            if !logged_first_cover_loader
                && (hits.cover_loader_start_hits > 0 || hits.cover_loader_ready_hits > 0)
            {
                logged_first_cover_loader = true;
                log_line(
                    LogLevel::Info,
                    &format!(
                        "HUD uiTtdbTextureRequest loader active (start={}, ready={})",
                        hits.cover_loader_start_hits, hits.cover_loader_ready_hits
                    ),
                );
            }
            if !logged_first_cover_dims && hits.cover_dim_hits > 0 {
                logged_first_cover_dims = true;
                log_line(
                    LogLevel::Info,
                    &format!(
                        "HUD GetTtdbDimensions custom cover layout active (hits={})",
                        hits.cover_dim_hits
                    ),
                );
            }
            if !logged_first_cover_upload && hits.cover_upload_count > 0 {
                logged_first_cover_upload = true;
                log_line(
                    LogLevel::Info,
                    &format!(
                        "HUD custom cover grcTexture uploaded to GPU (uploads={})",
                        hits.cover_upload_count
                    ),
                );
            }
            if !logged_first_cover_resolve && hits.cover_resolve_hits > 0 {
                logged_first_cover_resolve = true;
                log_line(
                    LogLevel::Info,
                    &format!(
                        "HUD Scaleform TTDB custom cover icon override active (hits={})",
                        hits.cover_resolve_hits
                    ),
                );
            }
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
                    if sync_activated_slots(
                        &mut hook,
                        &resolved,
                        &mut activated,
                        ctrl.enabled_station_count(),
                    ) {
                        ctrl.bind_activated_slots(&activated, false, Some(RELOAD_BANNER_TAG));
                    }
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
            let controls_changed = ctrl.dispatch_runtime_action(
                action,
                active_slot,
                &mut watcher,
                &hook,
                stock_skip.as_ref(),
            );
            if matches!(action, RadioAction::HotReload)
                && sync_activated_slots(
                    &mut hook,
                    &resolved,
                    &mut activated,
                    ctrl.enabled_station_count(),
                )
            {
                ctrl.bind_activated_slots(&activated, false, Some(RELOAD_BANNER_TAG));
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

    #[test]
    fn test_runtime_wires_hud_updates_and_stock_skip_when_not_on_custom_slot() {
        use core::ffi::{c_char, CStr};
        use core::sync::atomic::{AtomicU64, AtomicUsize};
        use game_hooks::stations::ResolvedGlobals;
        use game_hooks::{HudMetadataHook, StockSkipController, SIG_LOCALISED_STRING_GET};
        use std::sync::Mutex;
        use windows_sys::Win32::System::Memory::{
            VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE,
        };

        static STOCK_MOCK_LOCK: Mutex<()> = Mutex::new(());
        static NEXT_CALLS: AtomicUsize = AtomicUsize::new(0);
        static SEEK_CALLS: AtomicUsize = AtomicUsize::new(0);
        static LAST_DELTA_BITS: AtomicU64 = AtomicU64::new(0);

        unsafe extern "C" fn mock_add(_station: *mut u8, delta: f64) -> u8 {
            NEXT_CALLS.fetch_add(1, Ordering::SeqCst);
            LAST_DELTA_BITS.store(delta.to_bits(), Ordering::SeqCst);
            1
        }
        unsafe extern "C" fn mock_seek(_station: *mut u8, _pos: f64) -> u8 {
            SEEK_CALLS.fetch_add(1, Ordering::SeqCst);
            1
        }
        unsafe extern "C" fn mock_get_track(_station: *mut u8) -> *mut u8 {
            core::ptr::null_mut()
        }
        unsafe extern "C" fn mock_dur(_track: *mut u8) -> f64 {
            120.0
        }
        unsafe extern "C" fn mock_pos(_track: *mut u8) -> f64 {
            10.0
        }

        #[repr(C)]
        struct FakeLocString {
            _pad0: [u8; 0x10],
            cached_utf8: *const c_char,
            _pad1: [u8; 0x10],
            hash: u32,
            _pad2: [u8; 3],
            flags: u8,
        }

        let _lock = STOCK_MOCK_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        NEXT_CALLS.store(0, Ordering::SeqCst);
        SEEK_CALLS.store(0, Ordering::SeqCst);

        let dir = TempDir::new("hud_and_stock_skip");
        let st0_dir = dir.path.join("st0");
        let st1_dir = dir.path.join("st1");
        let st2_dir = dir.path.join("st2");
        fs::create_dir_all(&st0_dir).unwrap();
        fs::create_dir_all(&st1_dir).unwrap();
        fs::create_dir_all(&st2_dir).unwrap();

        let track0_a = st0_dir.join("Artist A - First Song.wav");
        let track0_b = st0_dir.join("Artist B - Second Song.wav");
        write_wav(&track0_a, 4_800, 0.5);
        write_wav(&track0_b, 4_800, 0.5);
        write_wav(&st1_dir.join("Artist C - Track C.wav"), 4_800, 0.5);
        write_wav(&st2_dir.join("Artist D - Bank Two.wav"), 4_800, 0.5);

        let cfg_path = dir.path.join("custom_radio.toml");
        fs::write(
            &cfg_path,
            r#"
enabled = true
log_level = "info"

[[stations]]
id = "s0"
name = "Night Drive"
folder = "st0"
mode = "sequential"

[[stations]]
id = "s1"
name = "Vice Synth"
folder = "st1"
mode = "sequential"

[[stations]]
id = "s2"
name = "Bank Two FM"
folder = "st2"
mode = "sequential"
"#,
        )
        .unwrap();

        // Build synthetic PE64 image with SIG_LOCALISED_STRING_GET for HudMetadataHook.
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

        let fn_rva = 0x1200usize;
        unsafe {
            let buf = core::slice::from_raw_parts_mut(base as *mut u8, image_size);
            buf.fill(0);
            buf[0..2].copy_from_slice(b"MZ");
            let e_lfanew = 0x80usize;
            buf[0x3C..0x40].copy_from_slice(&(e_lfanew as u32).to_le_bytes());
            buf[e_lfanew..e_lfanew + 4].copy_from_slice(b"PE\0\0");
            buf[e_lfanew + 4..e_lfanew + 6].copy_from_slice(&0x8664u16.to_le_bytes());
            buf[e_lfanew + 6..e_lfanew + 8].copy_from_slice(&1u16.to_le_bytes());
            buf[e_lfanew + 20..e_lfanew + 22].copy_from_slice(&240u16.to_le_bytes());
            let opt = e_lfanew + 24;
            buf[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes());
            buf[opt + 56..opt + 60].copy_from_slice(&(image_size as u32).to_le_bytes());
            buf[opt + 60..opt + 64].copy_from_slice(&0x400u32.to_le_bytes());
            let sec = opt + 240;
            buf[sec..sec + 8].copy_from_slice(b".text\0\0\0");
            buf[sec + 8..sec + 12].copy_from_slice(&0x1000u32.to_le_bytes());
            buf[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
            buf[sec + 16..sec + 20].copy_from_slice(&0x1000u32.to_le_bytes());
            buf[sec + 20..sec + 24].copy_from_slice(&0x1000u32.to_le_bytes());
            buf[sec + 36..sec + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());

            buf[fn_rva..fn_rva + SIG_LOCALISED_STRING_GET.bytes.len()]
                .copy_from_slice(SIG_LOCALISED_STRING_GET.bytes);
            let helper_rva = fn_rva + 0x80;
            let rel = (helper_rva as isize) - ((fn_rva + 0x10) as isize);
            buf[fn_rva + 0x0C..fn_rva + 0x10].copy_from_slice(&(rel as i32).to_le_bytes());
            buf[helper_rva] = 0xC3;
            buf[fn_rva + 0x20] = 0x00;
            let epilogue = [
                0x48, 0x8B, 0x46, 0x10, 0x48, 0x83, 0xC4, 0x28, 0x5B, 0x5E, 0xC3,
            ];
            buf[fn_rva + 0x21..fn_rva + 0x21 + epilogue.len()].copy_from_slice(&epilogue);
            buf[fn_rva + 0x36..fn_rva + 0x36 + epilogue.len()].copy_from_slice(&epilogue);
        }

        // Build synthetic StationTableHook with slot 0 = 0x914C_61B6, slot 1 = 0x8F99_89F8, stock idx 0 = music 0x2222_3333.
        let mut data_img = vec![0u8; 0x200];
        let mgr_ptr_rva = 0x80usize;
        let mut mgr_buf = vec![0u8; 0x1000];
        let mut station_bufs = vec![vec![0u8; 0x400]; 25];
        let mut settings_bufs = vec![vec![0u8; 64]; 25];
        for i in 0..25usize {
            let (flags, hash, order, tracks) = match i {
                0 => (0x0000_0002u32, 0x2222_3333u32, 100u32, 1u32),
                22 => (0x0000_0006u32, 0x914C_61B6u32, 17_000u32, 1u32),
                23 => (0x0000_0012u32, 0x8F99_89F8u32, 22_000u32, 1u32),
                24 => (0x0000_0012u32, 0x5A9B_F03Cu32, 23_000u32, 1u32),
                _ => (0x0000_0002u32, 0x1000_0000 + i as u32, i as u32 * 100, 1u32),
            };
            settings_bufs[i][0x01..0x05].copy_from_slice(&flags.to_le_bytes());
            settings_bufs[i][0x08..0x0C].copy_from_slice(&hash.to_le_bytes());
            settings_bufs[i][0x0C..0x10].copy_from_slice(&order.to_le_bytes());
            settings_bufs[i][0x3C..0x40].copy_from_slice(&tracks.to_le_bytes());
            let set_ptr = settings_bufs[i].as_ptr() as usize;
            station_bufs[i][0x360..0x368].copy_from_slice(&set_ptr.to_le_bytes());
            let st_ptr = station_bufs[i].as_ptr() as usize;
            mgr_buf[0x40 + i * 8..0x48 + i * 8].copy_from_slice(&st_ptr.to_le_bytes());
        }
        mgr_buf[0x840..0x844].copy_from_slice(&25i32.to_le_bytes());
        mgr_buf[0x964..0x968].copy_from_slice(&22i32.to_le_bytes());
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

        let mut station_hook = StationTableHook::new(Some(resolved.clone()));
        let activated = station_hook
            .activate_custom_slots(&resolved, 2)
            .expect("activate 2 custom slots");

        // Tune hardware slot 0 to stock music station 0 (hash 0x2222_3333).
        let stock_st0_ptr = station_bufs[0].as_ptr() as usize;
        mgr_buf[0x980..0x988].copy_from_slice(&stock_st0_ptr.to_le_bytes());

        let hud = HudMetadataHook::install(base, image_size).expect("install hud hook");
        hud.set_cjk_supported(true);
        // SAFETY: All 5 mock callbacks are valid `extern "C"` functions matching the RAGE x64 ABI.
        let stock_skip = unsafe {
            StockSkipController::from_raw_fns(
                mock_add,
                mock_seek,
                mock_get_track,
                mock_dur,
                mock_pos,
            )
        };

        let (mut ctrl, _consumers) = RuntimeController::new(&cfg_path);
        let mut watcher = ConfigWatcher::new(cfg_path.clone());
        ctrl.attach_hud(hud, &activated);
        ctrl.hud.as_ref().unwrap().bind_slot_hashes(
            0,
            0x914C_61B6,
            Some(0x1111_2222),
            Some(0x3333_4444),
        );

        let get_string_fn: unsafe extern "C" fn(*mut u8, u8) -> *const c_char =
            unsafe { core::mem::transmute(base + fn_rva) };
        let fallback = b"Stock\0";
        let mut loc_st0 = FakeLocString {
            _pad0: [0; 0x10],
            cached_utf8: fallback.as_ptr().cast(),
            _pad1: [0; 0x10],
            hash: 0x914C_61B6,
            _pad2: [0; 3],
            flags: 0,
        };
        let mut loc_title0 = FakeLocString {
            _pad0: [0; 0x10],
            cached_utf8: fallback.as_ptr().cast(),
            _pad1: [0; 0x10],
            hash: 0x1111_2222,
            _pad2: [0; 3],
            flags: 0,
        };
        let mut loc_artist0 = FakeLocString {
            _pad0: [0; 0x10],
            cached_utf8: fallback.as_ptr().cast(),
            _pad1: [0; 0x10],
            hash: 0x3333_4444,
            _pad2: [0; 3],
            flags: 0,
        };
        let read_loc = |obj: &mut FakeLocString| -> String {
            unsafe {
                CStr::from_ptr(get_string_fn((obj as *mut FakeLocString).cast(), 0))
                    .to_str()
                    .unwrap()
                    .to_owned()
            }
        };

        assert_eq!(
            read_loc(&mut loc_st0),
            "~fo|FontName=$font7~Night Drive~fo~"
        );
        assert_eq!(
            read_loc(&mut loc_title0),
            "~fo|FontName=$font7~First Song~fo~"
        );
        assert_eq!(
            read_loc(&mut loc_artist0),
            "~fo|FontName=$font7~Artist A~fo~"
        );
        assert_eq!(ctrl.hud.as_ref().unwrap().cached_cover_generation(0), 1);
        assert_eq!(ctrl.hud.as_ref().unwrap().cached_cover_generation(1), 1);

        // When active_slot is None (tuned to stock music), NextTrack/PrevTrack dispatch to StockSkipController
        // WITHOUT advancing custom slot 0.
        assert!(!ctrl.dispatch_runtime_action(
            RadioAction::NextTrack,
            None,
            &mut watcher,
            &station_hook,
            Some(&stock_skip),
        ));
        assert_eq!(NEXT_CALLS.load(Ordering::SeqCst), 1);
        assert!((f64::from_bits(LAST_DELTA_BITS.load(Ordering::SeqCst)) - 300.0).abs() < 1e-6);
        assert_eq!(ctrl.last_loaded[0], Some(track0_a.clone()));

        assert!(!ctrl.dispatch_runtime_action(
            RadioAction::PrevTrack,
            None,
            &mut watcher,
            &station_hook,
            Some(&stock_skip),
        ));
        assert_eq!(SEEK_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(ctrl.last_loaded[0], Some(track0_a));

        // Talk station (0xCBCA_9AA8) in hw slot 0 ignores NextTrack/PrevTrack without calling stock mocks.
        settings_bufs[0][0x08..0x0C].copy_from_slice(&0xCBCA_9AA8u32.to_le_bytes());
        assert!(!ctrl.dispatch_runtime_action(
            RadioAction::NextTrack,
            None,
            &mut watcher,
            &station_hook,
            Some(&stock_skip),
        ));
        assert_eq!(NEXT_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(SEEK_CALLS.load(Ordering::SeqCst), 1);

        // When tuned to custom slot 0, NextTrack advances custom slot 0 and updates HUD title/artist.
        assert!(!ctrl.dispatch_runtime_action(
            RadioAction::NextTrack,
            Some(0),
            &mut watcher,
            &station_hook,
            Some(&stock_skip),
        ));
        assert_eq!(ctrl.last_loaded[0], Some(track0_b));
        assert_eq!(
            read_loc(&mut loc_title0),
            "~fo|FontName=$font7~Second Song~fo~"
        );
        assert_eq!(
            read_loc(&mut loc_artist0),
            "~fo|FontName=$font7~Artist B~fo~"
        );
        assert_eq!(NEXT_CALLS.load(Ordering::SeqCst), 1);

        // PauseResume shows [Paused] banner and clears it when resumed.
        assert!(!ctrl.dispatch_runtime_action(
            RadioAction::PauseResume,
            Some(0),
            &mut watcher,
            &station_hook,
            Some(&stock_skip),
        ));
        assert_eq!(
            read_loc(&mut loc_artist0),
            "~fo|FontName=$font7~[Paused] Artist B~fo~"
        );
        assert!(!ctrl.dispatch_runtime_action(
            RadioAction::PauseResume,
            Some(0),
            &mut watcher,
            &station_hook,
            Some(&stock_skip),
        ));
        assert_eq!(
            read_loc(&mut loc_artist0),
            "~fo|FontName=$font7~Artist B~fo~"
        );

        // CycleMode flashes mode_banner_tag(mode) on artist field.
        assert!(!ctrl.dispatch_runtime_action(
            RadioAction::CycleMode,
            Some(0),
            &mut watcher,
            &station_hook,
            Some(&stock_skip),
        ));
        assert_eq!(
            read_loc(&mut loc_artist0),
            "[随机] ~fo|FontName=$font7~Artist B~fo~"
        );

        // Bank switch updates HUD station name, track title & increments cover generation.
        assert!(!ctrl.dispatch_runtime_action(
            RadioAction::NextBank,
            Some(0),
            &mut watcher,
            &station_hook,
            Some(&stock_skip),
        ));
        assert_eq!(
            read_loc(&mut loc_st0),
            "~fo|FontName=$font7~Bank Two FM~fo~"
        );
        assert_eq!(
            read_loc(&mut loc_title0),
            "~fo|FontName=$font7~Bank Two~fo~"
        );
        assert_eq!(ctrl.hud.as_ref().unwrap().cached_cover_generation(0), 2);

        // HotReload flashes RELOAD_BANNER_TAG and increments cover generation.
        assert!(!ctrl.dispatch_runtime_action(
            RadioAction::HotReload,
            Some(0),
            &mut watcher,
            &station_hook,
            Some(&stock_skip),
        ));
        assert_eq!(
            read_loc(&mut loc_artist0),
            "[已重载] ~fo|FontName=$font7~Artist D~fo~"
        );
        assert_eq!(ctrl.hud.as_ref().unwrap().cached_cover_generation(0), 3);

        drop(ctrl);
        activated.restore();
        unsafe {
            VirtualFree(base as *mut core::ffi::c_void, 0, MEM_RELEASE);
        }
    }
}
