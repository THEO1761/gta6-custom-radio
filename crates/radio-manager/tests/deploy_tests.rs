use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use radio_manager::deploy::{
    deploy_mod_dll, detect_initial_target_dir_with, inspect_target_dir, install_or_update_mod,
    load_manager_prefs_from, save_manager_prefs_to, scan_candidate_target_dirs_in, sha256_bytes,
    sha256_file, uninstall_mod, DeployMode, ManagerPrefs,
};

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
fn test_sha256_matches_nist_standard_vectors() {
    assert_eq!(
        sha256_bytes(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_bytes(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_bytes(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    let multi_block = vec![b'a'; 1000];
    assert_eq!(
        sha256_bytes(&multi_block),
        "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"
    );
}

#[test]
fn test_manager_prefs_round_trip_and_portable_detection_priority() {
    let dir = TempDir::new("prefs_detect");
    let prefs_file = dir.path().join("prefs").join("manager_prefs.toml");
    let cli_dir = dir.path().join("cli_target");
    let saved_dir = dir.path().join("saved_target");
    let exe_dir = dir.path().join("exe_dir");
    let exe_mods = exe_dir.join("mods");
    let cwd_dir = dir.path().join("cwd_dir");
    let cwd_mods = cwd_dir.join("mods");
    for p in [&cli_dir, &saved_dir, &exe_mods, &cwd_mods] {
        fs::create_dir_all(p).expect("mkdir");
    }

    let prefs = ManagerPrefs {
        last_target_dir: saved_dir.to_string_lossy().into_owned(),
        deploy_mode: DeployMode::GameRootProxy,
    };
    save_manager_prefs_to(&prefs_file, &prefs).expect("save prefs");
    let loaded = load_manager_prefs_from(&prefs_file).expect("load prefs");
    assert_eq!(loaded, prefs);

    // 1. CLI arg takes top priority when it exists.
    assert_eq!(
        detect_initial_target_dir_with(
            Some(&cli_dir),
            Some(&loaded),
            Some(&exe_dir),
            Some(&cwd_dir),
        ),
        Some(cli_dir.clone())
    );

    // 2. Saved preference wins over exe/cwd fallbacks.
    assert_eq!(
        detect_initial_target_dir_with(None, Some(&loaded), Some(&exe_dir), Some(&cwd_dir)),
        Some(saved_dir.clone())
    );

    // 3. exe_dir/mods wins when no CLI arg or saved pref exists.
    assert_eq!(
        detect_initial_target_dir_with(None, None, Some(&exe_dir), Some(&cwd_dir)),
        Some(exe_mods.clone())
    );

    // 4. exe_dir itself wins over exe_dir/mods if exe_dir contains a marker file.
    fs::write(exe_dir.join("custom_radio.toml"), b"enabled = true\n").expect("write marker");
    assert_eq!(
        detect_initial_target_dir_with(None, None, Some(&exe_dir), Some(&cwd_dir)),
        Some(exe_dir.clone())
    );

    // 5. Completely clean dirs with no markers or mods folder yield None (prompt user to pick).
    let clean_dir = dir.path().join("clean_downloads");
    fs::create_dir_all(&clean_dir).expect("mkdir clean");
    assert_eq!(
        detect_initial_target_dir_with(None, None, Some(&clean_dir), Some(&clean_dir)),
        None
    );
}

#[test]
fn test_deploy_native_mods_folder_copies_gta6_custom_radio_dll() {
    let dir = TempDir::new("native_mods");
    let src_v1 = dir.path().join("proxy_libhttpclient.dll");
    let src_v2 = dir.path().join("proxy_libhttpclient_v2.dll");
    fs::write(&src_v1, b"RADIO_MOD_V1").expect("write v1");
    fs::write(&src_v2, b"RADIO_MOD_V2").expect("write v2");

    let mods_dir = dir.path().join("launcher").join("mods");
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
fn test_install_and_uninstall_native_mods_preserves_or_removes_config() {
    let dir = TempDir::new("native_install_uninstall");
    let src_dll = dir.path().join("proxy_libhttpclient.dll");
    fs::write(&src_dll, b"NATIVE_MOD_BYTES").expect("write src");

    let mods_dir = dir.path().join("launcher").join("mods");
    let report = install_or_update_mod(&src_dll, &mods_dir, DeployMode::NativeModsFolder)
        .expect("install mods");
    assert!(report.config_seeded);
    assert_eq!(
        report.installed_dll_sha256,
        sha256_bytes(b"NATIVE_MOD_BYTES")
    );
    assert!(mods_dir.join("gta6_custom_radio.dll").is_file());
    assert!(mods_dir.join("custom_radio.toml").is_file());
    assert!(mods_dir
        .join("CustomRadio")
        .join("install_receipt.toml")
        .is_file());

    // Custom user playlist + modified config must never be overwritten by an update.
    let playlist_dir = mods_dir.join("CustomRadio").join("MyMix");
    fs::create_dir_all(&playlist_dir).expect("mkdir playlist");
    fs::write(playlist_dir.join("song.mp3"), b"AUDIO").expect("write audio");
    fs::write(
        mods_dir.join("custom_radio.toml"),
        b"# USER_CUSTOM_CONFIG\n",
    )
    .expect("write cfg");

    let report2 = install_or_update_mod(&src_dll, &mods_dir, DeployMode::NativeModsFolder)
        .expect("reinstall mods");
    assert!(!report2.config_seeded);
    assert_eq!(
        fs::read_to_string(mods_dir.join("custom_radio.toml")).expect("read cfg"),
        "# USER_CUSTOM_CONFIG\n"
    );

    let status = inspect_target_dir(&mods_dir, DeployMode::NativeModsFolder);
    assert!(status.native_mod_dll_exists);
    assert!(status.config_exists);
    assert!(status.receipt_exists);

    // Default uninstall preserves config & playlists.
    let un =
        uninstall_mod(&mods_dir, DeployMode::NativeModsFolder, false).expect("uninstall preserve");
    assert!(un.removed_mod_dll);
    assert!(!un.removed_config_and_data);
    assert!(!mods_dir.join("gta6_custom_radio.dll").exists());
    assert!(mods_dir.join("custom_radio.toml").is_file());
    assert!(playlist_dir.join("song.mp3").is_file());

    // Reinstall then uninstall with remove_config_and_data = true removes config & CustomRadio.
    install_or_update_mod(&src_dll, &mods_dir, DeployMode::NativeModsFolder).expect("reinstall");
    let un_full =
        uninstall_mod(&mods_dir, DeployMode::NativeModsFolder, true).expect("uninstall full");
    assert!(un_full.removed_mod_dll);
    assert!(un_full.removed_config_and_data);
    assert!(!mods_dir.join("gta6_custom_radio.dll").exists());
    assert!(!mods_dir.join("custom_radio.toml").exists());
    assert!(!mods_dir.join("CustomRadio").exists());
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
fn test_proxy_install_and_verified_uninstall_restores_stock_dll() {
    let dir = TempDir::new("proxy_full_cycle");
    let game_dir = dir.path().join("GameRoot");
    fs::create_dir_all(&game_dir).expect("mkdir game_dir");
    fs::write(game_dir.join("game_scarlett_master.exe"), b"FAKE_EXE").expect("write exe");
    fs::write(
        game_dir.join("libHttpClient.GDK.dll"),
        b"STOCK_ORIGINAL_BYTES",
    )
    .expect("write stock");
    let stock_sha = sha256_file(&game_dir.join("libHttpClient.GDK.dll")).expect("stock sha");

    let mod_dll = dir.path().join("proxy_libhttpclient.dll");
    fs::write(&mod_dll, b"MOD_PROXY_BYTES").expect("write mod");

    let report =
        install_or_update_mod(&mod_dll, &game_dir, DeployMode::GameRootProxy).expect("install");
    assert!(report.created_orig_backup);
    assert_eq!(
        report.orig_backup_sha256.as_deref(),
        Some(stock_sha.as_str())
    );

    let status = inspect_target_dir(&game_dir, DeployMode::GameRootProxy);
    assert!(status.game_exe_exists);
    assert!(status.orig_backup_exists);
    assert_eq!(status.backup_sha256_verified, Some(true));

    // Uninstall verifies SHA-256, restores stock DLL byte-for-byte, and deletes .orig.dll.
    let un = uninstall_mod(&game_dir, DeployMode::GameRootProxy, false).expect("uninstall");
    assert!(un.restored_stock_dll);
    assert_eq!(un.restored_sha256.as_deref(), Some(stock_sha.as_str()));
    assert!(!game_dir.join("libHttpClient.GDK.orig.dll").exists());
    assert_eq!(
        fs::read(game_dir.join("libHttpClient.GDK.dll")).expect("read restored"),
        b"STOCK_ORIGINAL_BYTES"
    );
    assert!(game_dir.join("custom_radio.toml").is_file());
}

#[test]
fn test_proxy_uninstall_aborts_on_corrupted_backup_or_missing_orig() {
    let dir = TempDir::new("proxy_uninstall_safety");
    let game_dir = dir.path().join("GameRoot");
    fs::create_dir_all(&game_dir).expect("mkdir game_dir");
    fs::write(game_dir.join("game_scarlett_master.exe"), b"FAKE_EXE").expect("write exe");
    fs::write(game_dir.join("libHttpClient.GDK.dll"), b"STOCK_BYTES").expect("write stock");

    // 1. Missing .orig.dll must refuse to touch libHttpClient.GDK.dll.
    let err_missing = uninstall_mod(&game_dir, DeployMode::GameRootProxy, false)
        .expect_err("must fail without .orig.dll");
    assert_eq!(err_missing.kind(), ErrorKind::NotFound);
    assert_eq!(
        fs::read(game_dir.join("libHttpClient.GDK.dll")).expect("untouched"),
        b"STOCK_BYTES"
    );

    // 2. Install, then corrupt .orig.dll -> uninstall must reject SHA-256 mismatch.
    let mod_dll = dir.path().join("mod.dll");
    fs::write(&mod_dll, b"PROXY_MOD").expect("write mod");
    install_or_update_mod(&mod_dll, &game_dir, DeployMode::GameRootProxy).expect("install");
    fs::write(game_dir.join("libHttpClient.GDK.orig.dll"), b"CORRUPTED").expect("corrupt orig");

    let status = inspect_target_dir(&game_dir, DeployMode::GameRootProxy);
    assert_eq!(status.backup_sha256_verified, Some(false));

    let err_corrupt = uninstall_mod(&game_dir, DeployMode::GameRootProxy, false)
        .expect_err("must reject corrupted backup");
    assert_eq!(err_corrupt.kind(), ErrorKind::InvalidData);
    assert_eq!(
        fs::read(game_dir.join("libHttpClient.GDK.dll")).expect("still proxy"),
        b"PROXY_MOD"
    );
    assert!(game_dir.join("libHttpClient.GDK.orig.dll").is_file());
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

#[test]
fn test_generic_scanner_finds_launcher_mods_and_game_root_without_hardcoded_paths() {
    let dir = TempDir::new("generic_scan");
    let fake_drive = dir.path().join("FakeDrive");
    let game_root = fake_drive.join("MyGames").join("GTA6_Build");
    let launcher_mods = fake_drive
        .join("MyGames")
        .join("VodkaLauncher")
        .join("mods");
    let unrelated_mods = fake_drive.join("RandomApp").join("mods");
    for p in [&game_root, &launcher_mods, &unrelated_mods] {
        fs::create_dir_all(p).expect("mkdir");
    }
    fs::write(game_root.join("game_scarlett_master.exe"), b"EXE").expect("write exe");
    fs::write(launcher_mods.join("custom_radio.toml"), b"enabled = true\n").expect("write cfg");

    let found = scan_candidate_target_dirs_in(&[fake_drive]);
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].path, launcher_mods);
    assert_eq!(found[0].mode, DeployMode::NativeModsFolder);
    assert!(found[0].has_existing_mod);
    assert_eq!(found[1].path, game_root);
    assert_eq!(found[1].mode, DeployMode::GameRootProxy);
}
