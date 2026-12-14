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

    // Must never bind RB+DpadLeft (WorldSmith Trainer VI), solo DpadLeft, solo Q, or solo Tab.
    assert!(!bindings.has_pad_chord(pad_bits::RB | pad_bits::DPAD_LEFT));
    assert!(!bindings.has_pad_chord(pad_bits::DPAD_LEFT));
    assert!(!bindings.has_key_chord(&[VK_Q]));
    assert!(!bindings.has_key_chord(&[VK_TAB]));

    // Also verify via detector that those inputs produce no RadioAction.
    let mut detector = ChordDetector::new(bindings);
    assert_eq!(
        detector.poll(pad_bits::RB | pad_bits::DPAD_LEFT, &[], true, 100),
        None
    );
    assert_eq!(detector.poll(0, &[], true, 300), None);
    assert_eq!(detector.poll(pad_bits::DPAD_LEFT, &[], true, 500), None);
    assert_eq!(detector.poll(0, &[], true, 700), None);
    assert_eq!(detector.poll(0, &[VK_Q], true, 900), None);
    assert_eq!(detector.poll(0, &[], true, 1100), None);
    assert_eq!(detector.poll(0, &[VK_TAB], true, 1300), None);
}

#[test]
fn test_overlapping_chord_prefers_bank_switch() {
    let bindings = InputBindings::from_config(&ControlsConfig::default());
    let mut detector = ChordDetector::new(bindings);

    // LB+RB+DpadRight must match NextBank (3-button chord), NOT NextTrack (LB+DpadRight).
    let action = detector.poll(
        pad_bits::LB | pad_bits::RB | pad_bits::DPAD_RIGHT,
        &[],
        true,
        1000,
    );
    assert_eq!(action, Some(RadioAction::NextBank));
    assert!(detector.should_suppress_dpad());
}

#[test]
fn test_debounce_blocks_rapid_repeat() {
    let bindings = InputBindings::from_config(&ControlsConfig::default());
    let mut detector = ChordDetector::new(bindings);

    // Initial press at 1000 ms emits NextTrack.
    assert_eq!(
        detector.poll(pad_bits::LB | pad_bits::DPAD_RIGHT, &[], true, 1000),
        Some(RadioAction::NextTrack)
    );
    // Holding steady across ticks never re-fires.
    assert_eq!(
        detector.poll(pad_bits::LB | pad_bits::DPAD_RIGHT, &[], true, 1020),
        None
    );
    assert_eq!(
        detector.poll(pad_bits::LB | pad_bits::DPAD_RIGHT, &[], true, 1250),
        None
    );

    // Release and rapid re-press at 1080 ms (< 150 ms from 1000 ms) is debounced.
    // Test rapid re-press after release starting from a fresh detector at 1000 -> 1050 -> 1080.
    let mut detector = ChordDetector::new(InputBindings::from_config(&ControlsConfig::default()));
    assert_eq!(
        detector.poll(pad_bits::LB | pad_bits::DPAD_RIGHT, &[], true, 1000),
        Some(RadioAction::NextTrack)
    );
    assert_eq!(detector.poll(0, &[], true, 1040), None);
    assert_eq!(
        detector.poll(pad_bits::LB | pad_bits::DPAD_RIGHT, &[], true, 1080),
        None
    );

    // Release and press at 1200 ms (>= 150 ms from 1000 ms) fires again.
    assert_eq!(detector.poll(0, &[], true, 1150), None);
    assert_eq!(
        detector.poll(pad_bits::LB | pad_bits::DPAD_RIGHT, &[], true, 1200),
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

    // While LB + matched D-pad chord is held, should_suppress_dpad() is true, clearing on release.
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

    // LB+RB+DpadRight emits NextBank, then releasing RB alone (after >150 ms) must not ghost-trigger NextTrack.
    assert_eq!(
        detector.poll(
            pad_bits::LB | pad_bits::RB | pad_bits::DPAD_RIGHT,
            &[],
            true,
            1000
        ),
        Some(RadioAction::NextBank)
    );
    assert_eq!(
        detector.poll(pad_bits::LB | pad_bits::DPAD_RIGHT, &[], true, 1200),
        None
    );
    assert_eq!(detector.poll(0, &[], true, 1250), None);

    // LB+View emits HotReload and does not suppress D-pad.
    assert_eq!(
        detector.poll(pad_bits::LB | pad_bits::VIEW, &[], true, 1400),
        Some(RadioAction::HotReload)
    );
    assert!(!detector.should_suppress_dpad());
    assert_eq!(detector.poll(0, &[], true, 1450), None);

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
