use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Default Vodka launcher native mods directory path.
pub const DEFAULT_VODKA_MODS_DIR: &str = r"D:\GTA6\lau\GAMER520\vodka-v0.5.5\mods";

const DEFAULT_VODKA_ROOT_DIR: &str = r"D:\GTA6\lau\GAMER520\vodka-v0.5.5";
const NATIVE_MOD_DLL_NAME: &str = "gta6_custom_radio.dll";
const PROXY_DLL_NAME: &str = "libHttpClient.GDK.dll";
const ORIG_BACKUP_DLL_NAME: &str = "libHttpClient.GDK.orig.dll";
const GAME_EXE_NAME: &str = "game_scarlett_master.exe";

/// Target deployment mode for installing the custom radio DLL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeployMode {
    NativeModsFolder,
    GameRootProxy,
}

/// Returns an existing Vodka `mods` directory or `<exe_dir>\mods` if found on disk.
pub fn detect_default_vodka_mods_dir() -> Option<PathBuf> {
    let exe_dir = current_exe_dir();
    detect_vodka_mods_dir_with(exe_dir.as_deref())
}

/// Detects the default target directory for `custom_radio.toml` and mod DLL deployment.
pub fn detect_default_mods_or_game_dir() -> PathBuf {
    if let Some(mods) = detect_default_vodka_mods_dir() {
        return mods;
    }

    let vodka_root = Path::new(DEFAULT_VODKA_ROOT_DIR);
    if vodka_root.is_dir() {
        return PathBuf::from(DEFAULT_VODKA_MODS_DIR);
    }

    std::env::current_dir().unwrap_or_else(|_| PathBuf::from(DEFAULT_VODKA_MODS_DIR))
}

/// Locates a pre-built custom radio DLL near the manager executable or in workspace `target/`.
pub fn find_built_mod_dll() -> Option<PathBuf> {
    let exe_dir = current_exe_dir();
    let cwd = std::env::current_dir().ok();
    find_built_mod_dll_with(exe_dir.as_deref(), cwd.as_deref())
}

/// Deploys `source_dll` into `target_dir` using the selected [`DeployMode`].
pub fn deploy_mod_dll(
    source_dll: &Path,
    target_dir: &Path,
    mode: DeployMode,
) -> io::Result<PathBuf> {
    if !source_dll.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("未找到源 DLL 文件: {}", source_dll.display()),
        ));
    }

    match mode {
        DeployMode::NativeModsFolder => {
            fs::create_dir_all(target_dir)?;
            let dest = target_dir.join(NATIVE_MOD_DLL_NAME);
            copy_if_different(source_dll, &dest)?;
            Ok(dest)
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
            let orig_dll = target_dir.join(ORIG_BACKUP_DLL_NAME);

            // Back up the stock DLL at most once; never overwrite an existing .orig.dll.
            if target_dll.is_file() && !orig_dll.exists() {
                fs::copy(&target_dll, &orig_dll)?;
            }

            copy_if_different(source_dll, &target_dll)?;
            Ok(target_dll)
        }
    }
}

fn detect_vodka_mods_dir_with(exe_dir: Option<&Path>) -> Option<PathBuf> {
    let vodka_mods = Path::new(DEFAULT_VODKA_MODS_DIR);
    if vodka_mods.is_dir() {
        return Some(vodka_mods.to_path_buf());
    }

    if let Some(dir) = exe_dir {
        let exe_mods = dir.join("mods");
        if exe_mods.is_dir() {
            return Some(exe_mods);
        }
    }

    None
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
