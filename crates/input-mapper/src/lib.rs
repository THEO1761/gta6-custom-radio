//! Gamepad chord and focus-gated keyboard/media-key input mapper.

pub mod backends;
pub mod bindings;
pub mod state_machine;

pub use backends::{FocusPolicy, InputRunner};
pub use bindings::{pad_bits, InputBindings, KeyBinding, PadBinding, RadioAction};
pub use state_machine::{ChordDetector, GameInputSuppressor, DEBOUNCE_MS};
