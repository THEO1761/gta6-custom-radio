use input_mapper::{pad_bits, ChordDetector, GameInputSuppressor, InputBindings, RadioAction};
use radio_core::config::ControlsConfig;

const VK_CONTROL: u16 = 0x11;
const VK_OEM_6: u16 = 0xDD; // ']'
const VK_MEDIA_NEXT_TRACK: u16 = 0xB0;
const VK_Q: u16 = b'Q' as u16;
const VK_TAB: u16 = 0x09;

#[test]
fn test_default_bindings_avoid_worldsmith_and_native_conflicts() {
    let cfg = ControlsConfig::default();
    let bindings = InputBindings::from_config(&cfg);

    // Must never bind solo DpadLeft, solo RB, DpadLeft+RB (native next station), LB weapon-wheel chords, solo Q, or solo Tab.
    assert!(!bindings.has_pad_chord(pad_bits::DPAD_LEFT));
    assert!(!bindings.has_pad_chord(pad_bits::RB));
    assert!(!bindings.has_pad_chord(pad_bits::DPAD_LEFT | pad_bits::RB));
    assert!(!bindings.has_pad_chord(pad_bits::LB | pad_bits::DPAD_RIGHT));
    assert!(!bindings.has_pad_chord(pad_bits::LB | pad_bits::DPAD_LEFT));
    assert!(!bindings.has_pad_chord(pad_bits::LB | pad_bits::DPAD_DOWN));
    assert!(!bindings.has_pad_chord(pad_bits::LB | pad_bits::DPAD_UP));
    assert!(!bindings.has_key_chord(&[VK_Q]));
    assert!(!bindings.has_key_chord(&[VK_TAB]));

    // Default DpadLeft-gated chords (X / Y / B / LT / RT) are all bound.
    assert!(bindings.has_pad_chord(pad_bits::DPAD_LEFT | pad_bits::B));
    assert!(bindings.has_pad_chord(pad_bits::DPAD_LEFT | pad_bits::X));
    assert!(bindings.has_pad_chord(pad_bits::DPAD_LEFT | pad_bits::Y));
    assert!(bindings.has_pad_chord(pad_bits::DPAD_LEFT | pad_bits::RT));
    assert!(bindings.has_pad_chord(pad_bits::DPAD_LEFT | pad_bits::B | pad_bits::Y));
    assert!(bindings.has_pad_chord(pad_bits::DPAD_LEFT | pad_bits::X | pad_bits::Y));
    assert!(bindings.has_pad_chord(pad_bits::DPAD_LEFT | pad_bits::LT));

    // Also verify via detector that conflict inputs produce no RadioAction, while holding DpadLeft + B skips.
    let mut detector = ChordDetector::new(bindings);
    assert_eq!(
        detector.poll(pad_bits::LB | pad_bits::DPAD_RIGHT, &[], true, 100),
        None
    );
    assert_eq!(detector.poll(0, &[], true, 300), None);
    assert_eq!(detector.poll(pad_bits::DPAD_LEFT, &[], true, 500), None);
    assert_eq!(
        detector.poll(pad_bits::DPAD_LEFT | pad_bits::B, &[], true, 600),
        Some(RadioAction::NextTrack)
    );
    assert_eq!(detector.poll(0, &[], true, 750), None);
    assert_eq!(detector.poll(0, &[VK_Q], true, 900), None);
    assert_eq!(detector.poll(0, &[], true, 1100), None);
    assert_eq!(detector.poll(0, &[VK_TAB], true, 1300), None);
}

#[test]
fn test_overlapping_chord_prefers_bank_switch() {
    let bindings = InputBindings::from_config(&ControlsConfig::default());
    let mut detector = ChordDetector::new(bindings);

    // DpadLeft+B+Y must match NextBank (3-button chord), NOT NextTrack (DpadLeft+B) or PauseResume (DpadLeft+Y).
    let action = detector.poll(
        pad_bits::DPAD_LEFT | pad_bits::B | pad_bits::Y,
        &[],
        true,
        1000,
    );
    assert_eq!(action, Some(RadioAction::NextBank));
    assert!(!detector.should_suppress_dpad());

    assert_eq!(detector.poll(0, &[], true, 1200), None);
    let prev_bank = detector.poll(
        pad_bits::DPAD_LEFT | pad_bits::X | pad_bits::Y,
        &[],
        true,
        1400,
    );
    assert_eq!(prev_bank, Some(RadioAction::PrevBank));
}

#[test]
fn test_debounce_blocks_rapid_repeat() {
    let bindings = InputBindings::from_config(&ControlsConfig::default());
    let mut detector = ChordDetector::new(bindings);

    // Initial press at 1000 ms emits NextTrack.
    assert_eq!(
        detector.poll(pad_bits::DPAD_LEFT | pad_bits::B, &[], true, 1000),
        Some(RadioAction::NextTrack)
    );
    // Holding steady across ticks never re-fires.
    assert_eq!(
        detector.poll(pad_bits::DPAD_LEFT | pad_bits::B, &[], true, 1020),
        None
    );
    assert_eq!(
        detector.poll(pad_bits::DPAD_LEFT | pad_bits::B, &[], true, 1250),
        None
    );

    // Release B (while holding DpadLeft) and rapid re-press at 1080 ms (< 150 ms from 1000 ms) is debounced.
    let mut detector = ChordDetector::new(InputBindings::from_config(&ControlsConfig::default()));
    assert_eq!(
        detector.poll(pad_bits::DPAD_LEFT | pad_bits::B, &[], true, 1000),
        Some(RadioAction::NextTrack)
    );
    assert_eq!(detector.poll(pad_bits::DPAD_LEFT, &[], true, 1040), None);
    assert_eq!(
        detector.poll(pad_bits::DPAD_LEFT | pad_bits::B, &[], true, 1080),
        None
    );

    // Release and press at 1200 ms (>= 150 ms from 1000 ms) fires again.
    assert_eq!(detector.poll(pad_bits::DPAD_LEFT, &[], true, 1150), None);
    assert_eq!(
        detector.poll(pad_bits::DPAD_LEFT | pad_bits::B, &[], true, 1200),
        Some(RadioAction::NextTrack)
    );
}

#[test]
fn test_unfocused_window_ignores_keyboard() {
    let cfg = ControlsConfig {
        global_media_keys: true,
        ..ControlsConfig::default()
    };
    let mut detector = ChordDetector::new(InputBindings::from_config(&cfg));

    // Ctrl+] is not a media key, so it must be ignored when focused == false.
    assert_eq!(detector.poll(0, &[VK_CONTROL, VK_OEM_6], false, 1000), None);

    // Release and press with focused == true emits NextTrack.
    assert_eq!(detector.poll(0, &[], false, 1100), None);
    assert_eq!(
        detector.poll(0, &[VK_CONTROL, VK_OEM_6], true, 1200),
        Some(RadioAction::NextTrack)
    );
}

#[test]
fn test_global_media_key_option_and_dpad_suppression_flag() {
    // When global_media_keys = false, unfocused MediaNext returns None.
    let mut cfg = ControlsConfig {
        global_media_keys: false,
        next_track_pad: "LB+DpadRight".to_owned(),
        prev_track_pad: "LB+DpadLeft".to_owned(),
        ..ControlsConfig::default()
    };
    let mut detector_disabled = ChordDetector::new(InputBindings::from_config(&cfg));
    assert_eq!(
        detector_disabled.poll(0, &[VK_MEDIA_NEXT_TRACK], false, 1000),
        None
    );

    // When global_media_keys = true, unfocused MediaNext emits NextTrack.
    cfg.global_media_keys = true;
    let mut detector_enabled = ChordDetector::new(InputBindings::from_config(&cfg));
    assert_eq!(
        detector_enabled.poll(0, &[VK_MEDIA_NEXT_TRACK], false, 1000),
        Some(RadioAction::NextTrack)
    );

    // Custom LB + D-pad bindings remain 100% supported and set should_suppress_dpad() on match.
    assert!(!detector_enabled.should_suppress_dpad());
    assert_eq!(
        detector_enabled.poll(pad_bits::LB | pad_bits::DPAD_LEFT, &[], true, 1200),
        Some(RadioAction::PrevTrack)
    );
    assert!(detector_enabled.should_suppress_dpad());
    assert_eq!(
        detector_enabled.poll(pad_bits::LB | pad_bits::DPAD_LEFT, &[], true, 1220),
        None
    );
    assert!(detector_enabled.should_suppress_dpad());
    assert_eq!(detector_enabled.poll(0, &[], true, 1250), None);
    assert!(!detector_enabled.should_suppress_dpad());
}

#[test]
fn test_chord_release_and_non_dpad_suppression_and_longest_key_chord() {
    let bindings = InputBindings::from_config(&ControlsConfig::default());
    let mut detector = ChordDetector::new(bindings);

    // DpadLeft+B+Y emits NextBank, then releasing Y alone (after >150 ms) must not ghost-trigger NextTrack.
    assert_eq!(
        detector.poll(
            pad_bits::DPAD_LEFT | pad_bits::B | pad_bits::Y,
            &[],
            true,
            1000
        ),
        Some(RadioAction::NextBank)
    );
    assert_eq!(
        detector.poll(pad_bits::DPAD_LEFT | pad_bits::B, &[], true, 1200),
        None
    );
    assert_eq!(detector.poll(0, &[], true, 1250), None);

    // DpadLeft+LT emits HotReload and leaves D-pad unsuppressed.
    assert_eq!(
        detector.poll(pad_bits::DPAD_LEFT | pad_bits::LT, &[], true, 1400),
        Some(RadioAction::HotReload)
    );
    assert!(!detector.should_suppress_dpad());
    assert_eq!(detector.poll(0, &[], true, 1450), None);

    // Case-insensitive token parsing supports mixed-case DpadLeft / RB / X / Y / RS / View and LB+Dpad*.
    let custom_cfg = ControlsConfig {
        next_track_pad: "dpadleft+rb".to_owned(),
        prev_track_pad: "DPAD_LEFT+x".to_owned(),
        pause_pad: "DpadLeft+y".to_owned(),
        cycle_mode_pad: "dpadleft+rs".to_owned(),
        hot_reload_pad: "dpadleft+view".to_owned(),
        next_bank_pad: "lb+rb+dpadright".to_owned(),
        ..ControlsConfig::default()
    };
    let custom_bindings = InputBindings::from_config(&custom_cfg);
    assert!(custom_bindings.has_pad_chord(pad_bits::DPAD_LEFT | pad_bits::RB));
    assert!(custom_bindings.has_pad_chord(pad_bits::DPAD_LEFT | pad_bits::X));
    assert!(custom_bindings.has_pad_chord(pad_bits::DPAD_LEFT | pad_bits::Y));
    assert!(custom_bindings.has_pad_chord(pad_bits::DPAD_LEFT | pad_bits::RS));
    assert!(custom_bindings.has_pad_chord(pad_bits::DPAD_LEFT | pad_bits::VIEW));
    assert!(custom_bindings.has_pad_chord(pad_bits::LB | pad_bits::RB | pad_bits::DPAD_RIGHT));

    // Ctrl+Alt+] (3 keys) shadows Ctrl+] (2 keys) and emits NextBank.
    const VK_MENU: u16 = 0x12;
    assert_eq!(
        detector.poll(0, &[VK_CONTROL, VK_MENU, VK_OEM_6], true, 1600),
        Some(RadioAction::NextBank)
    );
}

#[test]
fn test_input_runner_spawn_and_stop() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};

    let bindings = InputBindings::from_config(&ControlsConfig::default());
    let running = Arc::new(AtomicBool::new(true));
    let (tx, _rx) = mpsc::channel();
    let mut runner = input_mapper::InputRunner::spawn(bindings, tx, Arc::clone(&running));
    runner.stop();
    assert!(!running.load(Ordering::Relaxed));
}

#[test]
fn test_focus_policy_spawn_with_focus_works() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};

    use input_mapper::{FocusPolicy, InputRunner};

    assert_eq!(FocusPolicy::default(), FocusPolicy::CurrentProcess);
    assert_ne!(FocusPolicy::AlwaysFocused, FocusPolicy::CurrentProcess);

    let bindings = InputBindings::from_config(&ControlsConfig::default());
    let running = Arc::new(AtomicBool::new(true));
    let (tx, _rx) = mpsc::channel();
    let mut runner = InputRunner::spawn_with_focus(
        bindings,
        tx,
        Arc::clone(&running),
        FocusPolicy::AlwaysFocused,
    );
    runner.stop();
    assert!(!running.load(Ordering::Relaxed));
}

#[test]
fn test_format_pad_mask_and_key_chord_round_trip_with_input_bindings() {
    use input_mapper::{format_key_chord, format_pad_mask, BINDABLE_VKS};

    let mask2 = pad_bits::DPAD_LEFT | pad_bits::B;
    assert_eq!(format_pad_mask(mask2), "DpadLeft+B");
    let mask3 = pad_bits::DPAD_LEFT | pad_bits::B | pad_bits::Y;
    assert_eq!(format_pad_mask(mask3), "DpadLeft+B+Y");

    let cfg = ControlsConfig {
        next_track_pad: format_pad_mask(mask2),
        next_bank_pad: format_pad_mask(mask3),
        next_track_key: vec![
            format_key_chord(&[VK_OEM_6, VK_CONTROL]).expect("ctrl+]"),
            format_key_chord(&[0xB0]).expect("media next"),
        ],
        ..ControlsConfig::default()
    };
    let parsed = InputBindings::from_config(&cfg);
    assert!(parsed.has_pad_chord(mask2));
    assert!(parsed.has_pad_chord(mask3));
    assert!(parsed.has_key_chord(&[VK_CONTROL, VK_OEM_6]));
    assert!(parsed.has_key_chord(&[0xB0]));

    // Every bindable VK must format to a canonical token recognized by InputBindings.
    for &vk in BINDABLE_VKS {
        let formatted = format_key_chord(&[vk]).expect("vk must format");
        let single_cfg = ControlsConfig {
            toggle_master_key: vec![formatted.clone()],
            ..ControlsConfig::default()
        };
        let b = InputBindings::from_config(&single_cfg);
        assert!(
            b.has_key_chord(&[vk]),
            "VK 0x{vk:02X} formatted as '{formatted}' must round-trip cleanly"
        );
    }
}
