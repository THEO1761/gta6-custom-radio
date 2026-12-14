//! Edge-triggered chord detector with longest-chord priority and 150 ms debounce.

use crate::bindings::{InputBindings, RadioAction};

/// Minimum interval between emitted actions to absorb rapid button mashing.
pub const DEBOUNCE_MS: u64 = 150;

/// Exposes whether the active gamepad chord should suppress native game D-pad navigation.
pub trait GameInputSuppressor {
    fn should_suppress_dpad(&self) -> bool;
}

/// Stateful edge-triggered chord detector for gamepad and keyboard/media inputs.
pub struct ChordDetector {
    bindings: InputBindings,
    prev_pad_mask: u16,
    prev_vks: Vec<u16>,
    last_trigger_ms: Option<u64>,
    suppress_dpad: bool,
}

impl ChordDetector {
    /// Creates a detector using the provided compiled `InputBindings`.
    pub fn new(bindings: InputBindings) -> Self {
        Self {
            bindings,
            prev_pad_mask: 0,
            prev_vks: Vec::new(),
            last_trigger_ms: None,
            suppress_dpad: false,
        }
    }

    /// Evaluates one input snapshot and emits an action on rising edge if debounce allows.
    pub fn poll(
        &mut self,
        pad_mask: u16,
        pressed_vks: &[u16],
        focused: bool,
        now_ms: u64,
    ) -> Option<RadioAction> {
        let pad_match = self
            .bindings
            .pad_bindings()
            .iter()
            .find(|b| (pad_mask & b.mask) == b.mask);
        self.suppress_dpad = pad_match.is_some_and(|b| b.suppresses_dpad);

        let key_match = self.bindings.key_bindings().iter().find(|b| {
            (focused || (self.bindings.global_media_keys() && b.is_media_key))
                && b.vks.iter().all(|vk| pressed_vks.contains(vk))
        });

        let pad_rising = pad_match
            .filter(|b| (b.mask & !self.prev_pad_mask) != 0)
            .map(|b| b.action);

        let key_rising = key_match
            .filter(|b| b.vks.iter().any(|vk| !self.prev_vks.contains(vk)))
            .map(|b| b.action);

        let candidate = pad_rising.or(key_rising);

        self.prev_pad_mask = pad_mask;
        self.prev_vks.clear();
        self.prev_vks.extend_from_slice(pressed_vks);

        let action = candidate?;
        let debounced = self
            .last_trigger_ms
            .is_some_and(|prev| now_ms.saturating_sub(prev) < DEBOUNCE_MS);
        if debounced {
            return None;
        }

        self.last_trigger_ms = Some(now_ms);
        Some(action)
    }
}

impl GameInputSuppressor for ChordDetector {
    fn should_suppress_dpad(&self) -> bool {
        self.suppress_dpad
    }
}
