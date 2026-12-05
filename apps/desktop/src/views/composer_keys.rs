//! Keyboard rules shared by the desktop chat and record composers.

/// Whether a GPUI `PressEnter` event should submit the composer.
///
/// The web composer submits an Enter event when Shift is not held, the browser
/// is not composing IME text, and the event is not the legacy IME keyCode 229.
/// GPUI has already filtered the keyCode and exposes the remaining IME state as
/// `composing`. `secondary` is deliberately ignored because the web rule does
/// not inspect Ctrl/Cmd modifiers.
pub(crate) fn submit_key(shift: bool, _secondary: bool, composing: bool) -> bool {
    !shift && !composing
}

#[cfg(test)]
mod tests {
    use super::submit_key;

    #[test]
    fn plain_enter_submits() {
        assert!(submit_key(false, false, false));
    }

    #[test]
    fn shift_enter_inserts_newline() {
        assert!(!submit_key(true, false, false));
    }

    #[test]
    fn composing_enter_never_submits() {
        assert!(!submit_key(false, false, true));
    }

    #[test]
    fn composing_shift_enter_still_does_not_submit() {
        assert!(!submit_key(true, false, true));
    }

    #[test]
    fn secondary_modifier_follows_web_rule() {
        assert!(submit_key(false, true, false));
        assert!(!submit_key(true, true, false));
        assert!(!submit_key(false, true, true));
    }
}
