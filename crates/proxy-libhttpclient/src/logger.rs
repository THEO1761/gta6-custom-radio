//! Thread-safe file logger writing diagnostics to `<root>\CustomRadio\custom_radio.log`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Diagnostic verbosity threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Error = 0,
    Warn = 1,
    Info = 2,
    Debug = 3,
}

impl LogLevel {
    fn tag(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
        }
    }
}

struct LoggerState {
    file: File,
    level: LogLevel,
}

static LOGGER: Mutex<Option<LoggerState>> = Mutex::new(None);

/// Initializes (or re-initializes) the file logger under `<root>/CustomRadio/custom_radio.log`.
pub fn init_logger(root: &Path, level: LogLevel) -> io::Result<()> {
    let dir = root.join("CustomRadio");
    fs::create_dir_all(&dir)?;
    let log_path = dir.join("custom_radio.log");
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)?;

    let mut guard = LOGGER.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(LoggerState { file, level });
    Ok(())
}

/// Updates the active verbosity threshold if the logger has been initialized.
pub fn set_log_level(level: LogLevel) {
    let mut guard = LOGGER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = guard.as_mut() {
        state.level = level;
    }
}

/// Appends a timestamped log line if the logger is initialized and `level` passes the configured threshold.
pub fn log_line(level: LogLevel, msg: &str) {
    let mut guard = LOGGER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = guard.as_mut() else {
        return;
    };
    if level > state.level {
        return;
    }

    let (y, m, d, hh, mm, ss, ms) = utc_timestamp_now();
    let _ = writeln!(
        state.file,
        "[{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{ms:03}Z] [{}] {msg}",
        level.tag()
    );
    let _ = state.file.flush();
}

fn utc_timestamp_now() -> (i64, u32, u32, u32, u32, u32, u32) {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs() as i64;
    let ms = dur.subsec_millis();
    let secs_of_day = total_secs.rem_euclid(86_400) as u32;
    let days = total_secs.div_euclid(86_400);

    let hh = secs_of_day / 3600;
    let mm = (secs_of_day % 3600) / 60;
    let ss = secs_of_day % 60;

    // Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = y + if m <= 2 { 1 } else { 0 };

    (y, m, d, hh, mm, ss, ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_log_level_ordering_and_uninitialized_noop() {
        assert!(LogLevel::Error < LogLevel::Warn);
        assert!(LogLevel::Warn < LogLevel::Info);
        assert!(LogLevel::Info < LogLevel::Debug);
        // Must not panic if called before init_logger.
        log_line(LogLevel::Error, "uninitialized safe noop");
    }
}
