use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use radio_manager::deploy::{deploy_mod_dll, DeployMode};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "gta6_radio_manager_{name}_{}_{}",
            std::process::id(),
            nanos
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn test_deploy_native_mods_folder_copies_gta6_custom_radio_dll() {
    let dir = TempDir::new("native_mods");
    let src_v1 = dir.path().join("proxy_libhttpclient.dll");
    let src_v2 = dir.path().join("proxy_libhttpclient_v2.dll");
    fs::write(&src_v1, b"RADIO_MOD_V1").expect("write v1");
    fs::write(&src_v2, b"RADIO_MOD_V2").expect("write v2");

    let mods_dir = dir.path().join("vodka").join("mods");
    let deployed =
        deploy_mod_dll(&src_v1, &mods_dir, DeployMode::NativeModsFolder).expect("deploy v1");

    let expected = mods_dir.join("gta6_custom_radio.dll");
    assert_eq!(deployed, expected);
    assert_eq!(fs::read(&expected).expect("read v1"), b"RADIO_MOD_V1");

    // Sibling mods and config files must never be touched by NativeModsFolder deployment.
    let sibling = mods_dir.join("other_mod.dll");
    fs::write(&sibling, b"OTHER_MOD_KEEP").expect("write sibling");

    let deployed_v2 =
        deploy_mod_dll(&src_v2, &mods_dir, DeployMode::NativeModsFolder).expect("deploy v2");
    assert_eq!(deployed_v2, expected);
    assert_eq!(fs::read(&expected).expect("read v2"), b"RADIO_MOD_V2");
    assert_eq!(fs::read(&sibling).expect("read sibling"), b"OTHER_MOD_KEEP");
    assert!(!mods_dir.join("libHttpClient.GDK.dll").exists());
    assert!(!mods_dir.join("libHttpClient.GDK.orig.dll").exists());
}

#[test]
fn test_deploy_game_root_proxy_backs_up_once_and_never_overwrites_orig() {
    let dir = TempDir::new("game_root_proxy");
    let game_dir = dir.path().join("GameRoot");
    fs::create_dir_all(&game_dir).expect("mkdir game_dir");
    fs::write(game_dir.join("game_scarlett_master.exe"), b"FAKE_EXE").expect("write exe");
    fs::write(game_dir.join("libHttpClient.GDK.dll"), b"STOCK_GDK_DLL").expect("write stock");

    let mod_v1 = dir.path().join("mod_v1.dll");
    let mod_v2 = dir.path().join("mod_v2.dll");
    fs::write(&mod_v1, b"PROXY_MOD_V1").expect("write v1");
    fs::write(&mod_v2, b"PROXY_MOD_V2").expect("write v2");

    let target =
        deploy_mod_dll(&mod_v1, &game_dir, DeployMode::GameRootProxy).expect("first proxy deploy");
    let proxy_path = game_dir.join("libHttpClient.GDK.dll");
    let orig_path = game_dir.join("libHttpClient.GDK.orig.dll");

    assert_eq!(target, proxy_path);
    assert_eq!(
        fs::read(&proxy_path).expect("read proxy v1"),
        b"PROXY_MOD_V1"
    );
    assert_eq!(
        fs::read(&orig_path).expect("read orig v1"),
        b"STOCK_GDK_DLL"
    );

    // Second deployment must update libHttpClient.GDK.dll without overwriting .orig.dll.
    let target2 =
        deploy_mod_dll(&mod_v2, &game_dir, DeployMode::GameRootProxy).expect("second proxy deploy");
    assert_eq!(target2, proxy_path);
    assert_eq!(
        fs::read(&proxy_path).expect("read proxy v2"),
        b"PROXY_MOD_V2"
    );
    assert_eq!(
        fs::read(&orig_path).expect("read orig v2"),
        b"STOCK_GDK_DLL"
    );
}

#[test]
fn test_deploy_game_root_proxy_rejects_dir_without_game_exe() {
    let dir = TempDir::new("reject_no_exe");
    let bad_dir = dir.path().join("NotGameRoot");
    fs::create_dir_all(&bad_dir).expect("mkdir bad_dir");
    fs::write(bad_dir.join("libHttpClient.GDK.dll"), b"UNTOUCHED").expect("write existing");

    let mod_dll = dir.path().join("mod.dll");
    fs::write(&mod_dll, b"PROXY_MOD").expect("write mod");

    let err = deploy_mod_dll(&mod_dll, &bad_dir, DeployMode::GameRootProxy)
        .expect_err("must reject dir without game_scarlett_master.exe");
    assert_eq!(err.kind(), ErrorKind::InvalidInput);
    assert!(!bad_dir.join("libHttpClient.GDK.orig.dll").exists());
    assert_eq!(
        fs::read(bad_dir.join("libHttpClient.GDK.dll")).expect("read untouched"),
        b"UNTOUCHED"
    );
}
