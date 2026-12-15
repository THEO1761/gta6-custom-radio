//! Gamepad chord and focus-gated keyboard/media-key input mapper.

pub mod backends;
pub mod bindings;
pub mod state_machine;

pub use backends::{FocusPolicy, InputRunner, LiveInputPoller};
pub use bindings::{
    format_key_chord, format_pad_mask, is_modifier_vk, pad_bits, vk_to_token, InputBindings,
    KeyBinding, PadBinding, RadioAction, BINDABLE_VKS,
};
pub use state_machine::{ChordDetector, GameInputSuppressor, DEBOUNCE_MS};
