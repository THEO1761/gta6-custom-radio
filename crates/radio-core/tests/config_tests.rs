use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use radio_core::config::{ConfigWatcher, ControlsConfig, PlaybackMode, RadioConfig, StationConfig};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("gta6_radio_test_{prefix}_{pid}_{id}"));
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

fn example_toml_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("config")
        .join("custom_radio.example.toml")
}

#[test]
fn test_parse_example_toml_matches_spec_defaults() {
    let path = example_toml_path();
    assert!(
        path.exists(),
        "expected example config at {}",
        path.display()
    );

    let cfg = RadioConfig::load_or_default(&path).expect("parse example config");
    assert!(cfg.enabled);
    assert_eq!(cfg.log_level, "info");
    assert!((cfg.master_volume - 1.0).abs() < f32::EPSILON);
    assert_eq!(cfg.default_mode, PlaybackMode::Shuffle);
    assert!(cfg.stations.len() >= 2);
    assert_eq!(cfg.controls, ControlsConfig::default());

    assert_eq!(cfg.controls.next_track_pad, "DpadLeft+RB");
    assert_eq!(cfg.controls.prev_track_pad, "DpadLeft+X");
    assert_eq!(cfg.controls.pause_pad, "DpadLeft+Y");
    assert_eq!(cfg.controls.cycle_mode_pad, "DpadLeft+RS");
    assert_eq!(cfg.controls.next_bank_pad, "DpadLeft+RB+Y");
    assert_eq!(cfg.controls.prev_bank_pad, "DpadLeft+X+Y");
    assert_eq!(cfg.controls.hot_reload_pad, "DpadLeft+View");
    assert_eq!(cfg.controls.toggle_master_pad, "");

    assert_eq!(cfg.controls.next_track_key, vec!["Ctrl+]", "MediaNext"]);
    assert_eq!(cfg.controls.prev_track_key, vec!["Ctrl+[", "MediaPrev"]);
    assert_eq!(cfg.controls.pause_key, vec!["Ctrl+\\", "MediaPlayPause"]);
    assert_eq!(cfg.controls.cycle_mode_key, vec!["Ctrl+Shift+L"]);
    assert_eq!(cfg.controls.next_bank_key, vec!["Ctrl+Alt+]"]);
    assert_eq!(cfg.controls.prev_bank_key, vec!["Ctrl+Alt+["]);
    assert_eq!(cfg.controls.hot_reload_key, vec!["Ctrl+Shift+R"]);
    assert_eq!(cfg.controls.toggle_master_key, vec!["Ctrl+Shift+M"]);
    assert!(!cfg.controls.global_media_keys);
}

#[test]
fn test_load_strips_utf8_bom() {
    let dir = TempDir::new("bom");
    let path = dir.join("custom_radio.toml");
    let toml_with_bom =
        "\u{FEFF}enabled = false\nmaster_volume = 1.25\ndefault_mode = \"repeat_one\"\n";
    fs::write(&path, toml_with_bom).expect("write BOM config");

    let cfg = RadioConfig::load_or_default(&path).expect("load BOM-prefixed TOML");
    assert!(!cfg.enabled);
    assert!((cfg.master_volume - 1.25).abs() < f32::EPSILON);
    assert_eq!(cfg.default_mode, PlaybackMode::RepeatOne);
}

#[test]
fn test_hot_reload_malformed_toml_keeps_previous_config() {
    let dir = TempDir::new("malformed");
    let path = dir.join("custom_radio.toml");
    fs::write(
        &path,
        "enabled = true\nmaster_volume = 0.8\ndefault_mode = \"sequential\"\n",
    )
    .expect("write initial valid config");

    let mut watcher = ConfigWatcher::with_poll_interval(path.clone(), Duration::ZERO);
    assert!((watcher.current().master_volume - 0.8).abs() < f32::EPSILON);
    assert_eq!(watcher.current().default_mode, PlaybackMode::Sequential);

    // Overwrite with invalid TOML syntax and different length
    fs::write(&path, "enabled = [broken toml syntax !!!\n").expect("write broken config");

    let reload = watcher.poll_reload();
    assert!(
        matches!(reload, Some(Err(_))),
        "expected parse error on malformed TOML"
    );
    // Previous valid config must remain intact
    assert!((watcher.current().master_volume - 0.8).abs() < f32::EPSILON);
    assert_eq!(watcher.current().default_mode, PlaybackMode::Sequential);
    // Repeated polls without further file change must not spam errors
    assert!(watcher.poll_reload().is_none());
}

#[test]
fn test_volume_clamped_to_spec_range_0_to_2() {
    let dir = TempDir::new("clamp");
    let path = dir.join("custom_radio.toml");
    let content = r#"
master_volume = -0.5

[[stations]]
id = "quiet"
name = "Quiet"
folder = "CustomRadio/Quiet"
volume = -0.5

[[stations]]
id = "loud"
name = "Loud"
folder = "CustomRadio/Loud"
volume = 3.5
"#;
    fs::write(&path, content).expect("write volume config");

    let cfg = RadioConfig::load_or_default(&path).expect("load clamped config");
    assert!((cfg.master_volume - 0.0).abs() < f32::EPSILON);
    assert_eq!(cfg.stations.len(), 2);
    assert!((cfg.stations[0].volume - 0.0).abs() < f32::EPSILON);
    assert!((cfg.stations[1].volume - 2.0).abs() < f32::EPSILON);

    let path2 = dir.join("custom_radio_high.toml");
    fs::write(&path2, "master_volume = 3.5\n").expect("write high master volume");
    let cfg2 = RadioConfig::load_or_default(&path2).expect("load high master volume");
    assert!((cfg2.master_volume - 2.0).abs() < f32::EPSILON);
}

#[test]
fn test_watcher_detects_mtime_change() {
    let dir = TempDir::new("watch");
    let path = dir.join("custom_radio.toml");
    fs::write(&path, "master_volume = 1.0\ndefault_mode = \"shuffle\"\n")
        .expect("write initial config");

    let mut watcher = ConfigWatcher::with_poll_interval(path.clone(), Duration::ZERO);
    assert!(watcher.poll_reload().is_none());

    // Update content & mtime
    fs::write(
        &path,
        "master_volume = 1.5\ndefault_mode = \"repeat_one\"\n[[stations]]\nid = \"s1\"\nname = \"S1\"\nfolder = \"CustomRadio/S1\"\n",
    )
    .expect("write updated config");

    let updated = watcher
        .poll_reload()
        .expect("expected reload on file change")
        .expect("expected valid updated config");
    assert!((updated.master_volume - 1.5).abs() < f32::EPSILON);
    assert_eq!(updated.default_mode, PlaybackMode::RepeatOne);
    assert_eq!(updated.stations.len(), 1);
    assert_eq!(watcher.current(), &updated);
    assert!(watcher.poll_reload().is_none());
}

#[test]
fn test_load_missing_file_returns_default() {
    let dir = TempDir::new("missing");
    let path = dir.join("does_not_exist.toml");
    let cfg = RadioConfig::load_or_default(&path).expect("missing file falls back to default");
    assert_eq!(cfg, RadioConfig::default());
}

#[test]
fn test_controls_single_string_or_array_deserialization() {
    let dir = TempDir::new("controls");
    let path = dir.join("custom_radio.toml");
    fs::write(
        &path,
        r#"
[controls]
next_track_key = "F8"
prev_track_key = ""
pause_key = ["Ctrl+P", "MediaPlayPause"]
global_media_keys = true
"#,
    )
    .expect("write controls config");

    let cfg = RadioConfig::load_or_default(&path).expect("parse controls");
    assert_eq!(cfg.controls.next_track_key, vec!["F8"]);
    assert!(cfg.controls.prev_track_key.is_empty());
    assert_eq!(cfg.controls.pause_key, vec!["Ctrl+P", "MediaPlayPause"]);
    assert!(cfg.controls.global_media_keys);
}

#[test]
fn test_watcher_throttles_within_one_second_and_supports_poll_reload_now() {
    let dir = TempDir::new("throttle");
    let path = dir.join("custom_radio.toml");
    fs::write(&path, "master_volume = 1.0\n").expect("write initial");

    let mut watcher = ConfigWatcher::new(path.clone());
    fs::write(&path, "master_volume = 1.75\nlog_level = \"debug\"\n").expect("write updated");

    // Within 1 second, poll_reload is throttled
    assert!(watcher.poll_reload().is_none());
    // poll_reload_now bypasses throttle deterministically
    let updated = watcher
        .poll_reload_now()
        .expect("poll_reload_now detects change")
        .expect("valid TOML");
    assert!((updated.master_volume - 1.75).abs() < f32::EPSILON);
    assert_eq!(updated.log_level, "debug");
}

#[test]
fn test_save_and_reload_round_trip() {
    let dir = TempDir::new("save_round_trip");
    let path = dir.join("nested").join("custom_radio.toml");

    let cfg = RadioConfig {
        enabled: false,
        log_level: "debug".to_owned(),
        master_volume: 3.5, // should normalize to 2.0
        default_mode: PlaybackMode::RepeatOne,
        stations: vec![StationConfig {
            id: "vice".to_owned(),
            name: "Vice FM".to_owned(),
            folder: "CustomRadio/ViceFM".to_owned(),
            icon: "CustomRadio/ViceFM/cover.png".to_owned(),
            mode: PlaybackMode::Sequential,
            volume: -0.25, // should normalize to 0.0
            enabled: true,
        }],
        controls: ControlsConfig {
            next_track_key: vec!["F8".to_owned()],
            global_media_keys: true,
            ..ControlsConfig::default()
        },
    };

    let serialized = cfg.to_toml_string().expect("serialize config to TOML");
    assert!(serialized.contains("Vice FM"));

    cfg.save(&path).expect("save config atomically");
    assert!(path.is_file());
    assert!(!dir.join("nested").join("custom_radio.toml.tmp").exists());

    let reloaded_clamped = RadioConfig::load_or_default(&path).expect("reload normalized config");
    assert!((reloaded_clamped.master_volume - 2.0).abs() < f32::EPSILON);
    assert!((reloaded_clamped.stations[0].volume - 0.0).abs() < f32::EPSILON);

    // Overwrite existing file cleanly via second save.
    let mut cfg2 = cfg.clone();
    cfg2.master_volume = 1.25;
    cfg2.stations[0].volume = 0.85;
    cfg2.save(&path)
        .expect("overwrite existing config atomically");
    assert!(!dir.join("nested").join("custom_radio.toml.tmp").exists());

    let reloaded = RadioConfig::load_or_default(&path).expect("reload saved config");
    assert_eq!(reloaded, cfg2);
}
