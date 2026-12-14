//! Interactive CLI utility for verifying live gamepad and keyboard bindings.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use input_mapper::{FocusPolicy, InputBindings, InputRunner};
use radio_core::config::ControlsConfig;

fn main() {
    let cfg = ControlsConfig::default();
    let bindings = InputBindings::from_config(&cfg);
    let running = Arc::new(AtomicBool::new(true));
    let (tx, rx) = mpsc::channel();

    println!("input_tester active (default ControlsConfig, focus_policy: AlwaysFocused).");
    println!("Gamepad: DpadLeft+RB/X/Y/RS, DpadLeft+RB+Y, DpadLeft+X+Y, DpadLeft+View");
    println!("Keyboard (AlwaysFocused): Ctrl+]/[/\\, Ctrl+Shift+L/R/M, Ctrl+Alt+]/[, Media keys");
    println!("Press Ctrl+C to exit.");

    let mut runner = InputRunner::spawn_with_focus(
        bindings,
        tx,
        Arc::clone(&running),
        FocusPolicy::AlwaysFocused,
    );
    let start = Instant::now();

    while running.load(Ordering::Relaxed) {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(action) => {
                println!("[{:>8} ms] {action}", start.elapsed().as_millis());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    runner.stop();
}
