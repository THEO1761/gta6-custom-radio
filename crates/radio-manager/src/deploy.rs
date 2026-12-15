use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use radio_core::config::RadioConfig;
use serde::{Deserialize, Serialize};

const NATIVE_MOD_DLL_NAME: &str = "gta6_custom_radio.dll";
const PROXY_DLL_NAME: &str = "libHttpClient.GDK.dll";
const ORIG_BACKUP_DLL_NAME: &str = "libHttpClient.GDK.orig.dll";
const GAME_EXE_NAME: &str = "game_scarlett_master.exe";
const CONFIG_FILE_NAME: &str = "custom_radio.toml";
const CUSTOM_RADIO_DIR_NAME: &str = "CustomRadio";
const RECEIPT_TOML_NAME: &str = "install_receipt.toml";
const LEGACY_RECEIPT_JSON_NAME: &str = "install_receipt.json";
const MANAGER_PREFS_DIR_NAME: &str = "GTA6CustomRadio";
const MANAGER_PREFS_FILE_NAME: &str = "manager_prefs.toml";

/// Target deployment mode for installing or uninstalling the custom radio DLL.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployMode {
    #[default]
    NativeModsFolder,
    GameRootProxy,
}

/// Persisted portable user preferences stored under `%APPDATA%\GTA6CustomRadio\`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagerPrefs {
    #[serde(default)]
    pub last_target_dir: String,
    #[serde(default)]
    pub deploy_mode: DeployMode,
}

/// Receipt recorded in `<target_dir>\CustomRadio\install_receipt.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct InstallReceipt {
    schema_version: u32,
    mode: String,
    target_dir: String,
    target_dll: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    orig_backup_dll: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    orig_sha256: Option<String>,
    installed_dll_sha256: String,
}

/// Summary returned after installing or updating the Mod DLL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallReport {
    pub deployed_dll: PathBuf,
    pub installed_dll_sha256: String,
    pub config_seeded: bool,
    pub created_orig_backup: bool,
    pub orig_backup_sha256: Option<String>,
}

/// Summary returned after safely uninstalling the Mod DLL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallReport {
    pub removed_mod_dll: bool,
    pub restored_stock_dll: bool,
    pub restored_sha256: Option<String>,
    pub removed_config_and_data: bool,
}

/// A candidate GTA VI game root or launcher `mods` folder discovered by generic local scanning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedTarget {
    pub path: PathBuf,
    pub mode: DeployMode,
    pub label: String,
    pub has_existing_mod: bool,
}

/// Live inspection snapshot of a target directory for UI status indicators.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetInstallStatus {
    pub dir_exists: bool,
    pub config_exists: bool,
    pub game_exe_exists: bool,
    pub native_mod_dll_exists: bool,
    pub proxy_dll_exists: bool,
    pub orig_backup_exists: bool,
    pub receipt_exists: bool,
    pub backup_sha256_verified: Option<bool>,
    pub installed_dll_sha256: Option<String>,
    pub orig_backup_sha256: Option<String>,
}

/// Returns the default `%APPDATA%\GTA6CustomRadio\manager_prefs.toml` path when available.
pub fn default_manager_prefs_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|appdata| {
        PathBuf::from(appdata)
            .join(MANAGER_PREFS_DIR_NAME)
            .join(MANAGER_PREFS_FILE_NAME)
    })
}

/// Loads saved manager preferences from `%APPDATA%\GTA6CustomRadio\manager_prefs.toml`.
pub fn load_manager_prefs() -> Option<ManagerPrefs> {
    let path = default_manager_prefs_path()?;
    load_manager_prefs_from(&path)
}

/// Saves manager preferences to `%APPDATA%\GTA6CustomRadio\manager_prefs.toml`.
pub fn save_manager_prefs(prefs: &ManagerPrefs) -> io::Result<()> {
    let Some(path) = default_manager_prefs_path() else {
        return Ok(());
    };
    save_manager_prefs_to(&path, prefs)
}

/// Loads manager preferences from an explicit TOML file path.
pub fn load_manager_prefs_from(path: &Path) -> Option<ManagerPrefs> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    toml::from_str::<ManagerPrefs>(trimmed).ok()
}

/// Saves manager preferences to an explicit TOML file path, creating parent directories if needed.
pub fn save_manager_prefs_to(path: &Path, prefs: &ManagerPrefs) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = toml::to_string_pretty(prefs).map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("序列化管理器偏好失败: {err}"),
        )
    })?;
    fs::write(path, body)
}

/// Detects an initial target directory in a 100% portable way (never hardcoding user drive paths).
///
/// Priority:
/// 1. Explicit CLI directory argument (if existing directory)
/// 2. Saved [`ManagerPrefs::last_target_dir`] (if existing directory)
/// 3. Executable directory if it already looks like a mod/game directory
/// 4. `<exe_dir>\mods` if it exists
/// 5. Current working directory if it already looks like a mod/game directory
/// 6. `<cwd>\mods` if it exists
pub fn detect_initial_target_dir(
    cli_dir: Option<&Path>,
    prefs: Option<&ManagerPrefs>,
) -> Option<PathBuf> {
    let exe_dir = current_exe_dir();
    let cwd = std::env::current_dir().ok();
    detect_initial_target_dir_with(cli_dir, prefs, exe_dir.as_deref(), cwd.as_deref())
}

/// Testable core for [`detect_initial_target_dir`].
pub fn detect_initial_target_dir_with(
    cli_dir: Option<&Path>,
    prefs: Option<&ManagerPrefs>,
    exe_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = cli_dir {
        if dir.is_dir() {
            return Some(dir.to_path_buf());
        }
    }

    if let Some(saved) = prefs {
        let trimmed = saved.last_target_dir.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            if path.is_dir() {
                return Some(path);
            }
        }
    }

    for candidate in [exe_dir, cwd].into_iter().flatten() {
        if looks_like_radio_target_dir(candidate) {
            return Some(candidate.to_path_buf());
        }
        let mods = candidate.join("mods");
        if mods.is_dir() {
            return Some(mods);
        }
    }

    None
}

/// Scans local fixed drives and user Desktop/Downloads (bounded depth & visit cap) for
/// GTA VI game roots (`game_scarlett_master.exe`) and launcher `mods` folders.
/// Contains zero machine-specific or hardcoded user paths.
pub fn scan_candidate_target_dirs() -> Vec<DetectedTarget> {
    let mut roots = Vec::new();
    for letter in b'C'..=b'Z' {
        let drive = PathBuf::from(format!("{}:\\", letter as char));
        if drive.is_dir() {
            roots.push(drive);
        }
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let base = PathBuf::from(profile);
        for sub in ["Desktop", "Downloads"] {
            let p = base.join(sub);
            if p.is_dir() {
                roots.push(p);
            }
        }
    }
    scan_candidate_target_dirs_in(&roots)
}

/// Testable core for [`scan_candidate_target_dirs`].
pub fn scan_candidate_target_dirs_in(roots: &[PathBuf]) -> Vec<DetectedTarget> {
    use std::collections::{HashSet, VecDeque};

    const MAX_DEPTH: usize = 4;
    const MAX_DIRS_VISITED: usize = 2_500;

    let mut queue: VecDeque<(PathBuf, usize)> = roots.iter().cloned().map(|r| (r, 0)).collect();
    let mut seen_dirs: HashSet<String> = HashSet::new();
    let mut found_keys: HashSet<String> = HashSet::new();
    let mut results: Vec<DetectedTarget> = Vec::new();
    let mut visited = 0usize;

    while let Some((dir, depth)) = queue.pop_front() {
        if visited >= MAX_DIRS_VISITED {
            break;
        }
        let dir_key = dir.to_string_lossy().to_ascii_lowercase();
        if !seen_dirs.insert(dir_key) {
            continue;
        }
        visited += 1;

        if dir.join(GAME_EXE_NAME).is_file() {
            let key = dir.to_string_lossy().to_ascii_lowercase();
            if found_keys.insert(key) {
                let has_existing = dir.join(ORIG_BACKUP_DLL_NAME).is_file()
                    || dir.join(CONFIG_FILE_NAME).is_file();
                results.push(DetectedTarget {
                    path: dir,
                    mode: DeployMode::GameRootProxy,
                    label: "GTA VI 游戏根目录".to_owned(),
                    has_existing_mod: has_existing,
                });
            }
            continue;
        }

        if is_detected_launcher_mods_dir(&dir) {
            let key = dir.to_string_lossy().to_ascii_lowercase();
            if found_keys.insert(key) {
                let has_existing =
                    dir.join(NATIVE_MOD_DLL_NAME).is_file() || dir.join(CONFIG_FILE_NAME).is_file();
                results.push(DetectedTarget {
                    path: dir,
                    mode: DeployMode::NativeModsFolder,
                    label: "启动器 mods 目录".to_owned(),
                    has_existing_mod: has_existing,
                });
            }
            continue;
        }

        if depth >= MAX_DEPTH {
            continue;
        }

        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() || ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let lower = name_str.to_ascii_lowercase();
            if should_skip_scan_dir(&lower) {
                continue;
            }
            if depth == 0 || is_promising_scan_dir(&lower) {
                queue.push_back((entry.path(), depth + 1));
            }
        }
    }

    results.sort_by(|a, b| {
        let rank = |t: &DetectedTarget| match (t.mode, t.has_existing_mod) {
            (DeployMode::NativeModsFolder, true) => 0u8,
            (DeployMode::NativeModsFolder, false) => 1u8,
            (DeployMode::GameRootProxy, true) => 2u8,
            (DeployMode::GameRootProxy, false) => 3u8,
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.path.as_os_str().cmp(b.path.as_os_str()))
    });
    results
}

fn should_skip_scan_dir(lower: &str) -> bool {
    lower.starts_with('.')
        || lower.starts_with('$')
        || matches!(
            lower,
            "windows"
                | "program files"
                | "program files (x86)"
                | "programdata"
                | "system volume information"
                | "recovery"
                | "perflogs"
                | "msocache"
                | "appdata"
                | "users"
                | "node_modules"
                | "target"
                | "steamapps"
                | "epic games"
                | "riot games"
                | "nvidia"
                | "amd"
                | "intel"
                | "temp"
                | "tmp"
                | "cache"
                | "onedrive"
        )
}

fn is_promising_scan_dir(lower: &str) -> bool {
    lower == "mods"
        || [
            "gta", "vodka", "larp", "darner", "victory", "americas", "scarlett", "rockstar",
            "game", "gamer", "mod", "lau", "xbox", "emu", "radio",
        ]
        .iter()
        .any(|kw| lower.contains(kw))
}

fn is_detected_launcher_mods_dir(dir: &Path) -> bool {
    let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !name.eq_ignore_ascii_case("mods") {
        return false;
    }
    if dir.join(NATIVE_MOD_DLL_NAME).is_file() || dir.join(CONFIG_FILE_NAME).is_file() {
        return true;
    }
    let Some(parent) = dir.parent() else {
        return false;
    };
    let parent_lower = parent
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if ["vodka", "larp", "darner", "victory", "gta", "americas"]
        .iter()
        .any(|kw| parent_lower.contains(kw))
    {
        return true;
    }
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if fname.ends_with(".exe")
                && ["vodka", "larp", "darner", "victory", "gta"]
                    .iter()
                    .any(|kw| fname.contains(kw))
            {
                return true;
            }
        }
    }
    false
}

/// Locates a pre-built custom radio DLL near the manager executable or in workspace `target/`.
pub fn find_built_mod_dll() -> Option<PathBuf> {
    let exe_dir = current_exe_dir();
    let cwd = std::env::current_dir().ok();
    find_built_mod_dll_with(exe_dir.as_deref(), cwd.as_deref())
}

/// Inspects `target_dir` to report current installation, backup, and SHA-256 verification status.
pub fn inspect_target_dir(target_dir: &Path, _mode: DeployMode) -> TargetInstallStatus {
    if target_dir.as_os_str().is_empty() || !target_dir.is_dir() {
        return TargetInstallStatus::default();
    }

    let config_exists = target_dir.join(CONFIG_FILE_NAME).is_file();
    let game_exe_exists = target_dir.join(GAME_EXE_NAME).is_file();
    let native_mod_dll_exists = target_dir.join(NATIVE_MOD_DLL_NAME).is_file();
    let proxy_dll_exists = target_dir.join(PROXY_DLL_NAME).is_file();
    let orig_path = target_dir.join(ORIG_BACKUP_DLL_NAME);
    let orig_backup_exists = orig_path.is_file();

    let custom_dir = target_dir.join(CUSTOM_RADIO_DIR_NAME);
    let receipt = load_existing_receipt(&custom_dir);
    let legacy_orig_sha = if receipt
        .as_ref()
        .and_then(|r| r.orig_sha256.as_ref())
        .is_none()
    {
        load_legacy_json_orig_sha256(&custom_dir.join(LEGACY_RECEIPT_JSON_NAME))
    } else {
        None
    };

    let receipt_exists = receipt.is_some() || custom_dir.join(LEGACY_RECEIPT_JSON_NAME).is_file();
    let installed_dll_sha256 = receipt.as_ref().map(|r| r.installed_dll_sha256.clone());
    let expected_orig_sha = receipt
        .as_ref()
        .and_then(|r| r.orig_sha256.clone())
        .or(legacy_orig_sha);

    let (orig_backup_sha256, backup_sha256_verified) = if orig_backup_exists {
        match sha256_file(&orig_path) {
            Ok(actual) => {
                let verified = expected_orig_sha
                    .as_deref()
                    .map(|expected| actual.eq_ignore_ascii_case(expected));
                (Some(actual), verified)
            }
            Err(_) => (None, Some(false)),
        }
    } else {
        (expected_orig_sha, None)
    };

    TargetInstallStatus {
        dir_exists: true,
        config_exists,
        game_exe_exists,
        native_mod_dll_exists,
        proxy_dll_exists,
        orig_backup_exists,
        receipt_exists,
        backup_sha256_verified,
        installed_dll_sha256,
        orig_backup_sha256,
    }
}

/// Installs or updates the Mod DLL, seeds `custom_radio.toml` if absent, and writes a SHA-256 receipt.
pub fn install_or_update_mod(
    source_dll: &Path,
    target_dir: &Path,
    mode: DeployMode,
) -> io::Result<InstallReport> {
    if target_dir.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "目标目录不能为空，请先选择启动器 mods 文件夹或 GTA VI 游戏根目录",
        ));
    }
    if !source_dll.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("未找到源 DLL 文件: {}", source_dll.display()),
        ));
    }

    match mode {
        DeployMode::NativeModsFolder => {
            fs::create_dir_all(target_dir)?;
            let custom_dir = target_dir.join(CUSTOM_RADIO_DIR_NAME);
            fs::create_dir_all(&custom_dir)?;

            let dest = target_dir.join(NATIVE_MOD_DLL_NAME);
            copy_if_different(source_dll, &dest)?;
            let installed_sha = sha256_file(&dest)?;
            let config_seeded = seed_default_config_if_absent(target_dir)?;

            let receipt = InstallReceipt {
                schema_version: 1,
                mode: "mods".to_owned(),
                target_dir: target_dir.to_string_lossy().into_owned(),
                target_dll: dest.to_string_lossy().into_owned(),
                orig_backup_dll: None,
                orig_sha256: None,
                installed_dll_sha256: installed_sha.clone(),
            };
            save_receipt(&custom_dir, &receipt)?;

            Ok(InstallReport {
                deployed_dll: dest,
                installed_dll_sha256: installed_sha,
                config_seeded,
                created_orig_backup: false,
                orig_backup_sha256: None,
            })
        }
        DeployMode::GameRootProxy => {
            let game_exe = target_dir.join(GAME_EXE_NAME);
            if !game_exe.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "游戏根目录缺少 {GAME_EXE_NAME}，拒绝代理部署: {}",
                        target_dir.display()
                    ),
                ));
            }

            let target_dll = target_dir.join(PROXY_DLL_NAME);
            if !target_dll.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "游戏根目录缺少原版 {PROXY_DLL_NAME}，拒绝代理部署: {}",
                        target_dir.display()
                    ),
                ));
            }

            let custom_dir = target_dir.join(CUSTOM_RADIO_DIR_NAME);
            fs::create_dir_all(&custom_dir)?;

            let orig_dll = target_dir.join(ORIG_BACKUP_DLL_NAME);
            let existing_receipt = load_existing_receipt(&custom_dir);
            let existing_orig_sha = existing_receipt
                .as_ref()
                .and_then(|r| r.orig_sha256.clone())
                .or_else(|| {
                    load_legacy_json_orig_sha256(&custom_dir.join(LEGACY_RECEIPT_JSON_NAME))
                });

            // CRITICAL: Back up the stock DLL at most once; never overwrite an existing .orig.dll.
            let (created_orig_backup, orig_sha) = if orig_dll.is_file() {
                let preserved_sha = match existing_orig_sha {
                    Some(sha) => sha,
                    None => sha256_file(&orig_dll)?,
                };
                (false, preserved_sha)
            } else {
                fs::copy(&target_dll, &orig_dll)?;
                let sha = sha256_file(&orig_dll)?;
                (true, sha)
            };

            copy_if_different(source_dll, &target_dll)?;
            let installed_sha = sha256_file(&target_dll)?;
            let config_seeded = seed_default_config_if_absent(target_dir)?;

            let receipt = InstallReceipt {
                schema_version: 1,
                mode: "proxy".to_owned(),
                target_dir: target_dir.to_string_lossy().into_owned(),
                target_dll: target_dll.to_string_lossy().into_owned(),
                orig_backup_dll: Some(orig_dll.to_string_lossy().into_owned()),
                orig_sha256: Some(orig_sha.clone()),
                installed_dll_sha256: installed_sha.clone(),
            };
            save_receipt(&custom_dir, &receipt)?;

            Ok(InstallReport {
                deployed_dll: target_dll,
                installed_dll_sha256: installed_sha,
                config_seeded,
                created_orig_backup,
                orig_backup_sha256: Some(orig_sha),
            })
        }
    }
}

/// Safely uninstalls the Mod DLL, verifying SHA-256 and restoring stock DLL in Proxy Mode.
pub fn uninstall_mod(
    target_dir: &Path,
    mode: DeployMode,
    remove_config_and_data: bool,
) -> io::Result<UninstallReport> {
    if target_dir.as_os_str().is_empty() || !target_dir.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("目标目录不存在: {}", target_dir.display()),
        ));
    }

    let custom_dir = target_dir.join(CUSTOM_RADIO_DIR_NAME);

    match mode {
        DeployMode::NativeModsFolder => {
            let mod_dll = target_dir.join(NATIVE_MOD_DLL_NAME);
            let removed_mod_dll = if mod_dll.is_file() {
                fs::remove_file(&mod_dll)?;
                true
            } else {
                false
            };

            cleanup_receipts_and_optional_data(target_dir, &custom_dir, remove_config_and_data)?;

            Ok(UninstallReport {
                removed_mod_dll,
                restored_stock_dll: false,
                restored_sha256: None,
                removed_config_and_data: remove_config_and_data,
            })
        }
        DeployMode::GameRootProxy => {
            let orig_dll = target_dir.join(ORIG_BACKUP_DLL_NAME);
            let target_dll = target_dir.join(PROXY_DLL_NAME);

            if !orig_dll.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "未找到原版备份文件 {}，为防止损坏游戏已中止卸载",
                        orig_dll.display()
                    ),
                ));
            }

            let orig_hash = sha256_file(&orig_dll)?;
            let receipt_orig_sha = load_existing_receipt(&custom_dir)
                .and_then(|r| r.orig_sha256)
                .or_else(|| {
                    load_legacy_json_orig_sha256(&custom_dir.join(LEGACY_RECEIPT_JSON_NAME))
                });

            let expected_hash = if let Some(saved) = receipt_orig_sha {
                if !orig_hash.eq_ignore_ascii_case(&saved) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "原版备份 SHA-256 校验失败（磁盘: {orig_hash}，记录: {saved}），已中止还原以保护文件"
                        ),
                    ));
                }
                saved.to_ascii_lowercase()
            } else {
                orig_hash
            };

            fs::copy(&orig_dll, &target_dll)?;
            let restored_hash = sha256_file(&target_dll)?;
            if !restored_hash.eq_ignore_ascii_case(&expected_hash) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "还原后的 {PROXY_DLL_NAME} 哈希校验未通过（实际: {restored_hash}，期望: {expected_hash}），已保留 .orig.dll 备份"
                    ),
                ));
            }

            fs::remove_file(&orig_dll)?;
            cleanup_receipts_and_optional_data(target_dir, &custom_dir, remove_config_and_data)?;

            Ok(UninstallReport {
                removed_mod_dll: true,
                restored_stock_dll: true,
                restored_sha256: Some(restored_hash),
                removed_config_and_data: remove_config_and_data,
            })
        }
    }
}

/// Convenience wrapper matching the original DLL-only deployment contract.
pub fn deploy_mod_dll(
    source_dll: &Path,
    target_dir: &Path,
    mode: DeployMode,
) -> io::Result<PathBuf> {
    install_or_update_mod(source_dll, target_dir, mode).map(|report| report.deployed_dll)
}

/// Computes the lowercase hex FIPS 180-4 SHA-256 digest of a file using streaming 64 KiB reads.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

/// Computes the lowercase hex FIPS 180-4 SHA-256 digest of an in-memory byte slice.
pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize_hex()
}

fn looks_like_radio_target_dir(dir: &Path) -> bool {
    dir.join(CONFIG_FILE_NAME).is_file()
        || dir.join(NATIVE_MOD_DLL_NAME).is_file()
        || dir.join(GAME_EXE_NAME).is_file()
}

fn seed_default_config_if_absent(target_dir: &Path) -> io::Result<bool> {
    let config_path = target_dir.join(CONFIG_FILE_NAME);
    if config_path.is_file() {
        return Ok(false);
    }
    RadioConfig::default()
        .save(&config_path)
        .map_err(|err| io::Error::other(format!("初始化默认配置失败: {err}")))?;
    Ok(true)
}

fn save_receipt(custom_dir: &Path, receipt: &InstallReceipt) -> io::Result<()> {
    let body = toml::to_string_pretty(receipt).map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("序列化安装凭证失败: {err}"),
        )
    })?;
    fs::write(custom_dir.join(RECEIPT_TOML_NAME), body)
}

fn load_existing_receipt(custom_dir: &Path) -> Option<InstallReceipt> {
    let raw = fs::read_to_string(custom_dir.join(RECEIPT_TOML_NAME)).ok()?;
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    toml::from_str::<InstallReceipt>(trimmed).ok()
}

/// Best-effort reader for legacy `install_receipt.json` files created by earlier script installs.
fn load_legacy_json_orig_sha256(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let idx = raw.find("\"orig_sha256\"")?;
    let after_key = &raw[idx + "\"orig_sha256\"".len()..];
    let colon = after_key.find(':')?;
    let after_colon = after_key[colon + 1..].trim_start();
    let rest = after_colon.strip_prefix('"')?;
    let end = rest.find('"')?;
    let candidate = rest[..end].trim();
    if candidate.len() == 64 && candidate.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(candidate.to_ascii_lowercase())
    } else {
        None
    }
}

fn cleanup_receipts_and_optional_data(
    target_dir: &Path,
    custom_dir: &Path,
    remove_config_and_data: bool,
) -> io::Result<()> {
    for receipt_name in [RECEIPT_TOML_NAME, LEGACY_RECEIPT_JSON_NAME] {
        let receipt_path = custom_dir.join(receipt_name);
        if receipt_path.is_file() {
            fs::remove_file(&receipt_path)?;
        }
    }

    if remove_config_and_data {
        let cfg = target_dir.join(CONFIG_FILE_NAME);
        if cfg.is_file() {
            fs::remove_file(&cfg)?;
        }
        if custom_dir.is_dir() {
            fs::remove_dir_all(custom_dir)?;
        }
    }

    Ok(())
}

fn find_built_mod_dll_with(exe_dir: Option<&Path>, cwd: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = exe_dir {
        for name in [
            NATIVE_MOD_DLL_NAME,
            "proxy_libhttpclient.dll",
            PROXY_DLL_NAME,
        ] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    for start in [exe_dir, cwd].into_iter().flatten() {
        for ancestor in start.ancestors() {
            for profile in ["release", "debug"] {
                let candidate = ancestor
                    .join("target")
                    .join(profile)
                    .join("proxy_libhttpclient.dll");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    None
}

fn current_exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

fn copy_if_different(src: &Path, dst: &Path) -> io::Result<()> {
    if dst.exists() {
        if let (Ok(canon_src), Ok(canon_dst)) = (fs::canonicalize(src), fs::canonicalize(dst)) {
            if canon_src == canon_dst {
                return Ok(());
            }
        }
    }
    fs::copy(src, dst)?;
    Ok(())
}

/// Clean-room FIPS 180-4 SHA-256 implementation (zero external dependencies).
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len_bits: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len_bits: 0,
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        self.total_len_bits = self
            .total_len_bits
            .wrapping_add((input.len() as u64).wrapping_mul(8));

        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(input.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
            self.buf_len += take;
            input = &input[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }

        while input.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&input[..64]);
            self.compress(&block);
            input = &input[64..];
        }

        if !input.is_empty() {
            self.buf[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;

        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }

        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write;
            let _ = write!(&mut out, "{word:08x}");
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        let (chunks, _) = block.as_chunks::<4>();
        for (word, &chunk) in w.iter_mut().take(16).zip(chunks.iter()) {
            *word = u32::from_be_bytes(chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (&k, &wi) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn test_find_built_mod_dll_prefers_exe_dir_then_release_target() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root =
            std::env::temp_dir().join(format!("gta6_find_dll_{}_{}", std::process::id(), nanos));
        let exe_dir = root.join("bin");
        let target_release = root.join("target").join("release");
        let target_debug = root.join("target").join("debug");
        fs::create_dir_all(&exe_dir).expect("mkdir exe_dir");
        fs::create_dir_all(&target_release).expect("mkdir release");
        fs::create_dir_all(&target_debug).expect("mkdir debug");

        let debug_dll = target_debug.join("proxy_libhttpclient.dll");
        let release_dll = target_release.join("proxy_libhttpclient.dll");
        fs::write(&debug_dll, b"debug").expect("write debug");
        assert_eq!(
            find_built_mod_dll_with(Some(&exe_dir), Some(&root)),
            Some(debug_dll.clone())
        );

        fs::write(&release_dll, b"release").expect("write release");
        assert_eq!(
            find_built_mod_dll_with(Some(&exe_dir), Some(&root)),
            Some(release_dll)
        );

        let exe_proxy = exe_dir.join("proxy_libhttpclient.dll");
        fs::write(&exe_proxy, b"exe_proxy").expect("write exe_proxy");
        assert_eq!(
            find_built_mod_dll_with(Some(&exe_dir), Some(&root)),
            Some(exe_proxy)
        );

        let exe_native = exe_dir.join(NATIVE_MOD_DLL_NAME);
        fs::write(&exe_native, b"exe_native").expect("write exe_native");
        assert_eq!(
            find_built_mod_dll_with(Some(&exe_dir), Some(&root)),
            Some(exe_native)
        );

        let _ = fs::remove_dir_all(&root);
    }
}
