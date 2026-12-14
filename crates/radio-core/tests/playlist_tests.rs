use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use radio_core::config::{PlaybackMode, StationConfig};
use radio_core::metadata::{is_supported_audio, read_track_meta};
use radio_core::playlist::{BankManager, StationState};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("gta6_radio_playlist_{prefix}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn join(&self, name: impl AsRef<std::path::Path>) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn encode_synchsafe_u32(val: u32) -> [u8; 4] {
    [
        ((val >> 21) & 0x7F) as u8,
        ((val >> 14) & 0x7F) as u8,
        ((val >> 7) & 0x7F) as u8,
        (val & 0x7F) as u8,
    ]
}

fn id3v23_text_frame(id: &[u8; 4], text: &str) -> Vec<u8> {
    let mut payload = Vec::with_capacity(1 + text.len());
    payload.push(0x00); // ISO-8859-1 encoding
    payload.extend_from_slice(text.as_bytes());

    let mut frame = Vec::with_capacity(10 + payload.len());
    frame.extend_from_slice(id);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(&[0x00, 0x00]);
    frame.extend_from_slice(&payload);
    frame
}

fn build_id3v23_mp3(title: &str, artist: &str) -> Vec<u8> {
    let mut frames = Vec::new();
    frames.extend_from_slice(&id3v23_text_frame(b"TIT2", title));
    frames.extend_from_slice(&id3v23_text_frame(b"TPE1", artist));

    let mut out = Vec::with_capacity(10 + frames.len() + 417);
    out.extend_from_slice(b"ID3");
    out.extend_from_slice(&[0x03, 0x00, 0x00]); // ID3v2.3.0, no flags
    out.extend_from_slice(&encode_synchsafe_u32(frames.len() as u32));
    out.extend_from_slice(&frames);
    // Minimal MPEG-1 Layer III frame header + zero padding
    out.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    out.resize(out.len() + 413, 0x00);
    out
}

fn make_station(id: &str, folder: &str, mode: PlaybackMode, enabled: bool) -> StationConfig {
    StationConfig {
        id: id.to_owned(),
        name: format!("Station {id}"),
        folder: folder.to_owned(),
        icon: String::new(),
        mode,
        volume: 1.0,
        enabled,
    }
}

#[test]
fn test_supported_extensions_filter_and_sort() {
    let dir = TempDir::new("ext_filter");
    let station_dir = dir.join("radio");
    fs::create_dir_all(&station_dir).expect("create station dir");

    let audio_files = [
        "07_track.OPUS",
        "02_track.Flac",
        "05_track.m4a",
        "01_track.MP3",
        "04_track.ogg",
        "06_track.AaC",
        "03_track.wav",
    ];
    let ignored_files = ["readme.txt", "cover.jpg", "art.png", "notes.toml"];

    for name in audio_files.iter().chain(ignored_files.iter()) {
        fs::write(station_dir.join(name), b"").expect("write dummy file");
    }

    assert!(is_supported_audio(&station_dir.join("01_track.MP3")));
    assert!(is_supported_audio(&station_dir.join("07_track.OPUS")));
    assert!(!is_supported_audio(&station_dir.join("cover.jpg")));
    assert!(!is_supported_audio(&station_dir.join("readme.txt")));

    let cfg = make_station("vice", "radio", PlaybackMode::Sequential, true);
    let state = StationState::from_config(cfg, &dir.path);

    let names: Vec<String> = state
        .tracks()
        .iter()
        .map(|t| {
            t.path
                .file_name()
                .expect("file name")
                .to_string_lossy()
                .into_owned()
        })
        .collect();

    assert_eq!(
        names,
        vec![
            "01_track.MP3",
            "02_track.Flac",
            "03_track.wav",
            "04_track.ogg",
            "05_track.m4a",
            "06_track.AaC",
            "07_track.OPUS",
        ]
    );
}

#[test]
fn test_filename_artist_title_fallback_and_lofty_tags() {
    let dir = TempDir::new("tags");

    let split_path = dir.join("Synthwave - Neon Run.mp3");
    fs::write(&split_path, b"").expect("write untagged mp3");
    let split_meta = read_track_meta(&split_path);
    assert_eq!(split_meta.artist, "Synthwave");
    assert_eq!(split_meta.title, "Neon Run");

    let plain_path = dir.join("Track01.wav");
    fs::write(&plain_path, b"").expect("write untagged wav");
    let plain_meta = read_track_meta(&plain_path);
    assert_eq!(plain_meta.title, "Track01");
    assert_eq!(plain_meta.artist, "");

    let tagged_path = dir.join("ignored_filename.mp3");
    fs::write(&tagged_path, build_id3v23_mp3("Midnight Drive", "Vice FM"))
        .expect("write tagged mp3");
    let tagged_meta = read_track_meta(&tagged_path);
    assert_eq!(tagged_meta.title, "Midnight Drive");
    assert_eq!(tagged_meta.artist, "Vice FM");
}

#[test]
fn test_shuffle_history_prev_returns_exact_previous_track() {
    let dir = TempDir::new("shuffle_history");
    for i in 1..=6 {
        fs::write(dir.join(format!("track_{i:02}.mp3")), b"").expect("write track");
    }

    let cfg = make_station("shuf", ".", PlaybackMode::Shuffle, true);
    let mut state = StationState::from_config(cfg, &dir.path);

    let mut played = Vec::new();
    played.push(state.current_track().expect("initial track").path.clone());
    for _ in 0..4 {
        let next = state.next_track().expect("next track").path.clone();
        played.push(next);
    }

    // Step backward 3 times and confirm exact reverse order of played history.
    assert_eq!(state.prev_track().expect("prev 1").path, played[3]);
    assert_eq!(state.prev_track().expect("prev 2").path, played[2]);
    assert_eq!(state.prev_track().expect("prev 3").path, played[1]);

    // Stepping forward again continues cleanly without panicking or repeating the current track.
    let resumed = state.next_track().expect("forward after prev").path.clone();
    assert_ne!(resumed, played[1]);
}

#[test]
fn test_repeat_one_and_cycle_mode_order() {
    let dir = TempDir::new("cycle_repeat");
    for i in 1..=3 {
        fs::write(dir.join(format!("song_{i}.wav")), b"").expect("write wav");
    }

    let cfg = make_station("seq", ".", PlaybackMode::Sequential, true);
    let mut state = StationState::from_config(cfg, &dir.path);

    assert_eq!(state.mode(), PlaybackMode::Sequential);
    assert_eq!(state.cycle_mode(), PlaybackMode::Shuffle);
    assert_eq!(state.cycle_mode(), PlaybackMode::RepeatOne);

    let locked = state.current_track().expect("active track").path.clone();
    assert_eq!(state.next_track().expect("repeat next 1").path, locked);
    assert_eq!(state.next_track().expect("repeat next 2").path, locked);

    assert_eq!(state.cycle_mode(), PlaybackMode::Sequential);
    assert_eq!(state.mode(), PlaybackMode::Sequential);
}

#[test]
fn test_bank_manager_swaps_k2_slots_for_unlimited_stations() {
    let dir = TempDir::new("banks");
    for i in 1..=6 {
        let sub = dir.join(format!("s{i}"));
        fs::create_dir_all(&sub).expect("create station folder");
        fs::write(sub.join(format!("track_{i}.mp3")), b"").expect("write track");
    }

    let stations = vec![
        make_station("st1", "s1", PlaybackMode::Sequential, true),
        make_station("st2", "s2", PlaybackMode::Sequential, true),
        make_station("disabled", "s6", PlaybackMode::Sequential, false),
        make_station("st3", "s3", PlaybackMode::Sequential, true),
        make_station("st4", "s4", PlaybackMode::Sequential, true),
        make_station("st5", "s5", PlaybackMode::Sequential, true),
    ];

    let mut mgr = BankManager::new(stations, 2, &dir.path);
    assert_eq!(mgr.native_slots(), 2);
    assert_eq!(mgr.bank_count(), 3);
    assert_eq!(mgr.current_bank(), 0);

    assert_eq!(mgr.active_slot_ref(0).expect("slot 0").config().id, "st1");
    assert_eq!(mgr.active_slot_ref(1).expect("slot 1").config().id, "st2");

    assert!(mgr.switch_bank(1));
    assert_eq!(mgr.current_bank(), 1);
    assert_eq!(mgr.active_slot_ref(0).expect("slot 0").config().id, "st3");
    assert_eq!(mgr.active_slot_ref(1).expect("slot 1").config().id, "st4");

    assert!(mgr.switch_bank(1));
    assert_eq!(mgr.current_bank(), 2);
    assert_eq!(mgr.active_slot_ref(0).expect("slot 0").config().id, "st5");
    assert!(mgr.active_slot_ref(1).is_none());

    // Forward wrap-around: 2 + 1 -> 0
    assert!(mgr.switch_bank(1));
    assert_eq!(mgr.current_bank(), 0);
    assert_eq!(mgr.active_slot_ref(0).expect("slot 0").config().id, "st1");

    // Backward wrap-around: 0 - 1 -> 2
    assert!(mgr.switch_bank(-1));
    assert_eq!(mgr.current_bank(), 2);
    assert_eq!(mgr.active_slot_ref(0).expect("slot 0").config().id, "st5");

    // Extreme deltas must wrap cleanly without arithmetic overflow.
    let _ = mgr.switch_bank(isize::MAX);
    assert!(mgr.current_bank() < mgr.bank_count());
    let _ = mgr.switch_bank(isize::MIN);
    assert!(mgr.current_bank() < mgr.bank_count());
}

#[test]
fn test_pause_sequential_wrap_rescan_and_empty_station() {
    let dir = TempDir::new("station_ops");
    fs::write(dir.join("a.mp3"), b"").expect("write a");
    fs::write(dir.join("b.mp3"), b"").expect("write b");

    let cfg = make_station("ops", ".", PlaybackMode::Sequential, true);
    let mut state = StationState::from_config(cfg, &dir.path);

    assert!(!state.is_paused());
    assert!(state.toggle_pause());
    assert!(state.is_paused());
    assert!(!state.toggle_pause());
    assert!(!state.is_paused());

    // Sequential prev_track from index 0 wraps to last track, then next_track wraps back to 0.
    assert_eq!(
        state
            .current_track()
            .expect("cur")
            .path
            .file_name()
            .unwrap(),
        "a.mp3"
    );
    assert_eq!(
        state
            .prev_track()
            .expect("wrap prev")
            .path
            .file_name()
            .unwrap(),
        "b.mp3"
    );
    assert_eq!(
        state
            .next_track()
            .expect("wrap next")
            .path
            .file_name()
            .unwrap(),
        "a.mp3"
    );

    // Advance to b.mp3, add c.mp3 on disk, rescan preserves active b.mp3.
    assert_eq!(
        state.next_track().expect("to b").path.file_name().unwrap(),
        "b.mp3"
    );
    fs::write(dir.join("c.mp3"), b"").expect("write c");
    state.rescan(&dir.path);
    assert_eq!(state.tracks().len(), 3);
    assert_eq!(
        state
            .current_track()
            .expect("preserved b")
            .path
            .file_name()
            .unwrap(),
        "b.mp3"
    );

    // Empty station folder never panics on navigation.
    let empty_cfg = make_station("empty", "missing_dir", PlaybackMode::Shuffle, true);
    let mut empty = StationState::from_config(empty_cfg, &dir.path);
    assert!(empty.tracks().is_empty());
    assert!(empty.current_track().is_none());
    assert!(empty.next_track().is_none());
    assert!(empty.prev_track().is_none());
}

#[test]
fn test_bank_manager_apply_reload_preserves_matching_station_state() {
    let dir = TempDir::new("reload");
    for s in ["s1", "s2", "s3"] {
        let sub = dir.join(s);
        fs::create_dir_all(&sub).expect("create station dir");
        fs::write(sub.join("01.mp3"), b"").expect("write 01");
        fs::write(sub.join("02.mp3"), b"").expect("write 02");
    }

    let initial = vec![
        make_station("alpha", "s1", PlaybackMode::Sequential, true),
        make_station("beta", "s2", PlaybackMode::Sequential, true),
        make_station("gamma", "s3", PlaybackMode::Sequential, true),
    ];
    let mut mgr = BankManager::new(initial, 2, &dir.path);
    assert!(mgr.switch_bank(1));
    assert_eq!(mgr.current_bank(), 1);

    // Mutate alpha in bank 0 via active_slot.
    assert!(mgr.switch_bank(-1));
    {
        let alpha = mgr.active_slot(0).expect("alpha slot");
        assert!(alpha.toggle_pause());
        assert_eq!(
            alpha.next_track().expect("next").path.file_name().unwrap(),
            "02.mp3"
        );
    }

    // Reload: drop beta & gamma so bank_count shrinks to 1, keep alpha with same id & mode.
    let reloaded = vec![make_station("alpha", "s1", PlaybackMode::Sequential, true)];
    mgr.apply_reload(reloaded, &dir.path);

    assert_eq!(mgr.bank_count(), 1);
    assert_eq!(mgr.current_bank(), 0);
    let alpha = mgr.active_slot_ref(0).expect("alpha preserved");
    assert!(alpha.is_paused());
    assert_eq!(
        alpha
            .current_track()
            .expect("preserved track")
            .path
            .file_name()
            .unwrap(),
        "02.mp3"
    );
}
