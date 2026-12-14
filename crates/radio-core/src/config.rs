//! Configuration parsing, validation, and 1-second live hot-reload watcher.

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Track playback ordering mode for a radio station.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackMode {
    Sequential,
    #[default]
    Shuffle,
    RepeatOne,
}

/// Configuration for a single user-defined custom radio station.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct StationConfig {
    pub id: String,
    pub name: String,
    pub folder: String,
    pub icon: String,
    pub mode: PlaybackMode,
    pub volume: f32,
    pub enabled: bool,
}

impl Default for StationConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            folder: String::new(),
            icon: String::new(),
            mode: PlaybackMode::Shuffle,
            volume: 1.0,
            enabled: true,
        }
    }
}

/// Remappable gamepad chords and keyboard shortcuts (spec §4.4).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct ControlsConfig {
    pub next_track_pad: String,
    pub prev_track_pad: String,
    pub pause_pad: String,
    pub cycle_mode_pad: String,
    pub next_bank_pad: String,
    pub prev_bank_pad: String,
    pub hot_reload_pad: String,
    pub toggle_master_pad: String,
    #[serde(deserialize_with = "deserialize_string_or_vec")]
    pub next_track_key: Vec<String>,
    #[serde(deserialize_with = "deserialize_string_or_vec")]
    pub prev_track_key: Vec<String>,
    #[serde(deserialize_with = "deserialize_string_or_vec")]
    pub pause_key: Vec<String>,
    #[serde(deserialize_with = "deserialize_string_or_vec")]
    pub cycle_mode_key: Vec<String>,
    #[serde(deserialize_with = "deserialize_string_or_vec")]
    pub next_bank_key: Vec<String>,
    #[serde(deserialize_with = "deserialize_string_or_vec")]
    pub prev_bank_key: Vec<String>,
    #[serde(deserialize_with = "deserialize_string_or_vec")]
    pub hot_reload_key: Vec<String>,
    #[serde(deserialize_with = "deserialize_string_or_vec")]
    pub toggle_master_key: Vec<String>,
    pub global_media_keys: bool,
}

impl Default for ControlsConfig {
    fn default() -> Self {
        Self {
            next_track_pad: "DpadLeft+RB".to_owned(),
            prev_track_pad: "DpadLeft+X".to_owned(),
            pause_pad: "DpadLeft+Y".to_owned(),
            cycle_mode_pad: "DpadLeft+RS".to_owned(),
            next_bank_pad: "DpadLeft+RB+Y".to_owned(),
            prev_bank_pad: "DpadLeft+X+Y".to_owned(),
            hot_reload_pad: "DpadLeft+View".to_owned(),
            toggle_master_pad: String::new(),
            next_track_key: vec!["Ctrl+]".to_owned(), "MediaNext".to_owned()],
            prev_track_key: vec!["Ctrl+[".to_owned(), "MediaPrev".to_owned()],
            pause_key: vec!["Ctrl+\\".to_owned(), "MediaPlayPause".to_owned()],
            cycle_mode_key: vec!["Ctrl+Shift+L".to_owned()],
            next_bank_key: vec!["Ctrl+Alt+]".to_owned()],
            prev_bank_key: vec!["Ctrl+Alt+[".to_owned()],
            hot_reload_key: vec!["Ctrl+Shift+R".to_owned()],
            toggle_master_key: vec!["Ctrl+Shift+M".to_owned()],
            global_media_keys: false,
        }
    }
}

/// Top-level `custom_radio.toml` configuration.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct RadioConfig {
    pub enabled: bool,
    pub log_level: String,
    pub master_volume: f32,
    pub default_mode: PlaybackMode,
    pub stations: Vec<StationConfig>,
    pub controls: ControlsConfig,
}

impl Default for RadioConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            log_level: "info".to_owned(),
            master_volume: 1.0,
            default_mode: PlaybackMode::Shuffle,
            stations: Vec::new(),
            controls: ControlsConfig::default(),
        }
    }
}

/// Errors returned when reading, parsing, serializing, or saving `custom_radio.toml`.
#[derive(Debug)]
pub enum ConfigError {
    Io { path: PathBuf, source: io::Error },
    Parse { source: toml::de::Error },
    Serialize { source: toml::ser::Error },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "config I/O error at '{}': {source}", path.display())
            }
            Self::Parse { source } => write!(f, "failed to parse config TOML: {source}"),
            Self::Serialize { source } => write!(f, "failed to serialize config TOML: {source}"),
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Parse { source } => Some(source),
            Self::Serialize { source } => Some(source),
        }
    }
}

impl RadioConfig {
    /// Parses a TOML string (stripping any leading UTF-8 BOM) and clamps volumes to `0.0..=2.0`.
    pub fn from_toml_str(raw: &str) -> Result<Self, ConfigError> {
        let clean = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
        let mut cfg: Self =
            toml::from_str(clean).map_err(|source| ConfigError::Parse { source })?;
        cfg.normalize();
        Ok(cfg)
    }

    /// Serializes a normalized copy of this configuration to pretty TOML.
    pub fn to_toml_string(&self) -> Result<String, ConfigError> {
        let mut normalized = self.clone();
        normalized.normalize();
        toml::to_string_pretty(&normalized).map_err(|source| ConfigError::Serialize { source })
    }

    /// Atomically writes this configuration to `path` via a sibling `<name>.tmp` file.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let toml_str = self.to_toml_string()?;
        let file_name = path.file_name().ok_or_else(|| ConfigError::Io {
            path: path.to_path_buf(),
            source: io::Error::new(io::ErrorKind::InvalidInput, "config path has no file name"),
        })?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
            }
        }

        let mut tmp_name = file_name.to_os_string();
        tmp_name.push(".tmp");
        let tmp_path = path.with_file_name(tmp_name);

        let write_result = (|| -> io::Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(toml_str.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(source) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(ConfigError::Io {
                path: tmp_path,
                source,
            });
        }

        if let Err(source) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }

        Ok(())
    }

    /// Loads `custom_radio.toml` from `path`, returning `Ok(RadioConfig::default())` if absent.
    pub fn load_or_default(path: &Path) -> Result<Self, ConfigError> {
        match fs::read_to_string(path) {
            Ok(contents) => Self::from_toml_str(&contents),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    fn normalize(&mut self) {
        self.master_volume = clamp_volume(self.master_volume);
        for station in &mut self.stations {
            station.volume = clamp_volume(station.volume);
        }
    }
}

/// Lightweight mtime + length poller for live `custom_radio.toml` hot-reload.
pub struct ConfigWatcher {
    path: PathBuf,
    current: RadioConfig,
    last_stamp: Option<(SystemTime, u64)>,
    last_poll: Option<Instant>,
    poll_interval: Duration,
}

impl ConfigWatcher {
    /// Creates a watcher with the default 1-second poll interval and loads the initial config.
    pub fn new(path: PathBuf) -> Self {
        Self::with_poll_interval(path, DEFAULT_POLL_INTERVAL)
    }

    /// Creates a watcher with an explicit minimum interval between filesystem metadata checks.
    pub fn with_poll_interval(path: PathBuf, poll_interval: Duration) -> Self {
        let last_stamp = read_stamp(&path).ok().flatten();
        let current = RadioConfig::load_or_default(&path).unwrap_or_default();
        Self {
            path,
            current,
            last_stamp,
            last_poll: Some(Instant::now()),
            poll_interval,
        }
    }

    /// Returns the last known-good configuration.
    pub fn current(&self) -> &RadioConfig {
        &self.current
    }

    /// Polls for configuration changes if the poll interval has elapsed.
    pub fn poll_reload(&mut self) -> Option<Result<RadioConfig, ConfigError>> {
        let now = Instant::now();
        if let Some(last) = self.last_poll {
            if now.duration_since(last) < self.poll_interval {
                return None;
            }
        }
        self.last_poll = Some(now);
        self.poll_reload_now()
    }

    /// Checks file metadata immediately and reloads if `(mtime, len)` changed.
    ///
    /// On parse error, records the new `(mtime, len)` so broken edits do not re-trigger
    /// on every subsequent poll, while keeping `current()` untouched.
    pub fn poll_reload_now(&mut self) -> Option<Result<RadioConfig, ConfigError>> {
        let stamp = match read_stamp(&self.path) {
            Ok(stamp) => stamp,
            Err(source) => {
                return Some(Err(ConfigError::Io {
                    path: self.path.clone(),
                    source,
                }));
            }
        };

        if stamp == self.last_stamp {
            return None;
        }

        match RadioConfig::load_or_default(&self.path) {
            Ok(cfg) => {
                self.last_stamp = stamp;
                self.current = cfg.clone();
                Some(Ok(cfg))
            }
            Err(err @ ConfigError::Parse { .. }) => {
                // Record stamp on parse error so one malformed save does not spam logs every second.
                self.last_stamp = stamp;
                Some(Err(err))
            }
            Err(err) => {
                // Keep previous stamp on transient ConfigError::Io (e.g. Windows sharing lock)
                // so the next 1 s poll retries automatically once the file is unlocked.
                Some(Err(err))
            }
        }
    }
}

fn read_stamp(path: &Path) -> io::Result<Option<(SystemTime, u64)>> {
    match fs::metadata(path) {
        Ok(meta) => Ok(Some((meta.modified()?, meta.len()))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn clamp_volume(volume: f32) -> f32 {
    if volume.is_nan() {
        1.0
    } else {
        volume.clamp(0.0, 2.0)
    }
}

fn deserialize_string_or_vec<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct StringOrVec;

    impl<'de> serde::de::Visitor<'de> for StringOrVec {
        type Value = Vec<String>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a string or a sequence of strings")
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            if value.is_empty() {
                Ok(Vec::new())
            } else {
                Ok(vec![value.to_owned()])
            }
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
            while let Some(item) = seq.next_element::<String>()? {
                if !item.is_empty() {
                    out.push(item);
                }
            }
            Ok(out)
        }
    }

    deserializer.deserialize_any(StringOrVec)
}
