//! Maps `winit` keyboard keys and `gilrs` physical gamepads to Oxide-play wire datagrams.

use gilrs::{Axis, Button, Gamepad};
use oxide_protocol::InputDatagram;
use winit::keyboard::KeyCode;

/// Convert a `winit::keyboard::KeyCode` into a Windows Set-1 `(scancode, extended)` pair.
pub fn keycode_to_scancode(code: KeyCode) -> Option<(u16, bool)> {
    let pair = match code {
        KeyCode::Escape => (0x01, false),
        KeyCode::Digit1 => (0x02, false),
        KeyCode::Digit2 => (0x03, false),
        KeyCode::Digit3 => (0x04, false),
        KeyCode::Digit4 => (0x05, false),
        KeyCode::Digit5 => (0x06, false),
        KeyCode::Digit6 => (0x07, false),
        KeyCode::Digit7 => (0x08, false),
        KeyCode::Digit8 => (0x09, false),
        KeyCode::Digit9 => (0x0A, false),
        KeyCode::Digit0 => (0x0B, false),
        KeyCode::Minus => (0x0C, false),
        KeyCode::Equal => (0x0D, false),
        KeyCode::Backspace => (0x0E, false),
        KeyCode::Tab => (0x0F, false),
        KeyCode::KeyQ => (0x10, false),
        KeyCode::KeyW => (0x11, false),
        KeyCode::KeyE => (0x12, false),
        KeyCode::KeyR => (0x13, false),
        KeyCode::KeyT => (0x14, false),
        KeyCode::KeyY => (0x15, false),
        KeyCode::KeyU => (0x16, false),
        KeyCode::KeyI => (0x17, false),
        KeyCode::KeyO => (0x18, false),
        KeyCode::KeyP => (0x19, false),
        KeyCode::BracketLeft => (0x1A, false),
        KeyCode::BracketRight => (0x1B, false),
        KeyCode::Enter => (0x1C, false),
        KeyCode::ControlLeft => (0x1D, false),
        KeyCode::KeyA => (0x1E, false),
        KeyCode::KeyS => (0x1F, false),
        KeyCode::KeyD => (0x20, false),
        KeyCode::KeyF => (0x21, false),
        KeyCode::KeyG => (0x22, false),
        KeyCode::KeyH => (0x23, false),
        KeyCode::KeyJ => (0x24, false),
        KeyCode::KeyK => (0x25, false),
        KeyCode::KeyL => (0x26, false),
        KeyCode::Semicolon => (0x27, false),
        KeyCode::Quote => (0x28, false),
        KeyCode::Backquote => (0x29, false),
        KeyCode::ShiftLeft => (0x2A, false),
        KeyCode::Backslash => (0x2B, false),
        KeyCode::KeyZ => (0x2C, false),
        KeyCode::KeyX => (0x2D, false),
        KeyCode::KeyC => (0x2E, false),
        KeyCode::KeyV => (0x2F, false),
        KeyCode::KeyB => (0x30, false),
        KeyCode::KeyN => (0x31, false),
        KeyCode::KeyM => (0x32, false),
        KeyCode::Comma => (0x33, false),
        KeyCode::Period => (0x34, false),
        KeyCode::Slash => (0x35, false),
        KeyCode::ShiftRight => (0x36, false),
        KeyCode::NumpadMultiply => (0x37, false),
        KeyCode::AltLeft => (0x38, false),
        KeyCode::Space => (0x39, false),
        KeyCode::CapsLock => (0x3A, false),
        KeyCode::F1 => (0x3B, false),
        KeyCode::F2 => (0x3C, false),
        KeyCode::F3 => (0x3D, false),
        KeyCode::F4 => (0x3E, false),
        KeyCode::F5 => (0x3F, false),
        KeyCode::F6 => (0x40, false),
        KeyCode::F7 => (0x41, false),
        KeyCode::F8 => (0x42, false),
        KeyCode::F9 => (0x43, false),
        KeyCode::F10 => (0x44, false),
        KeyCode::F11 => (0x57, false),
        KeyCode::F12 => (0x58, false),
        KeyCode::Numpad7 => (0x47, false),
        KeyCode::Numpad8 => (0x48, false),
        KeyCode::Numpad9 => (0x49, false),
        KeyCode::NumpadSubtract => (0x4A, false),
        KeyCode::Numpad4 => (0x4B, false),
        KeyCode::Numpad5 => (0x4C, false),
        KeyCode::Numpad6 => (0x4D, false),
        KeyCode::NumpadAdd => (0x4E, false),
        KeyCode::Numpad1 => (0x4F, false),
        KeyCode::Numpad2 => (0x50, false),
        KeyCode::Numpad3 => (0x51, false),
        KeyCode::Numpad0 => (0x52, false),
        KeyCode::NumpadDecimal => (0x53, false),
        KeyCode::NumpadEnter => (0x1C, true),
        KeyCode::ControlRight => (0x1D, true),
        KeyCode::NumpadDivide => (0x35, true),
        KeyCode::AltRight => (0x38, true),
        KeyCode::Home => (0x47, true),
        KeyCode::ArrowUp => (0x48, true),
        KeyCode::PageUp => (0x49, true),
        KeyCode::ArrowLeft => (0x4B, true),
        KeyCode::ArrowRight => (0x4D, true),
        KeyCode::End => (0x4F, true),
        KeyCode::ArrowDown => (0x50, true),
        KeyCode::PageDown => (0x51, true),
        KeyCode::Insert => (0x52, true),
        KeyCode::Delete => (0x53, true),
        KeyCode::SuperLeft => (0x5B, true),
        KeyCode::SuperRight => (0x5C, true),
        _ => return None,
    };
    Some(pair)
}

/// Sample a `gilrs::Gamepad` into an XInput-compatible `InputDatagram::GamepadState`.
pub fn sample_gamepad(seq: u32, slot: u8, gp: &Gamepad) -> InputDatagram {
    let mut buttons = 0u16;
    if gp.is_pressed(Button::DPadUp) {
        buttons |= 0x0001;
    }
    if gp.is_pressed(Button::DPadDown) {
        buttons |= 0x0002;
    }
    if gp.is_pressed(Button::DPadLeft) {
        buttons |= 0x0004;
    }
    if gp.is_pressed(Button::DPadRight) {
        buttons |= 0x0008;
    }
    if gp.is_pressed(Button::Start) {
        buttons |= 0x0010;
    }
    if gp.is_pressed(Button::Select) {
        buttons |= 0x0020;
    }
    if gp.is_pressed(Button::LeftThumb) {
        buttons |= 0x0040;
    }
    if gp.is_pressed(Button::RightThumb) {
        buttons |= 0x0080;
    }
    if gp.is_pressed(Button::LeftTrigger) {
        buttons |= 0x0100; // LB
    }
    if gp.is_pressed(Button::RightTrigger) {
        buttons |= 0x0200; // RB
    }
    if gp.is_pressed(Button::Mode) {
        buttons |= 0x0400; // Guide
    }
    if gp.is_pressed(Button::South) {
        buttons |= 0x1000; // A
    }
    if gp.is_pressed(Button::East) {
        buttons |= 0x2000; // B
    }
    if gp.is_pressed(Button::West) {
        buttons |= 0x4000; // X
    }
    if gp.is_pressed(Button::North) {
        buttons |= 0x8000; // Y
    }

    let axis_to_i16 = |val: f32| -> i16 {
        (val.clamp(-1.0, 1.0) * 32767.0).round() as i16
    };
    let trigger_to_u8 = |btn: Button, axis: Axis| -> u8 {
        let axis_val = gp.axis_data(axis).map(|d| d.value()).unwrap_or(0.0);
        let btn_val = gp
            .button_data(btn)
            .map(|d| d.value())
            .unwrap_or_else(|| if gp.is_pressed(btn) { 1.0 } else { 0.0 });
        let v = axis_val.max(btn_val).clamp(0.0, 1.0);
        (v * 255.0).round() as u8
    };

    InputDatagram::GamepadState {
        seq,
        slot,
        buttons,
        left_x: axis_to_i16(gp.value(Axis::LeftStickX)),
        left_y: axis_to_i16(gp.value(Axis::LeftStickY)),
        right_x: axis_to_i16(gp.value(Axis::RightStickX)),
        right_y: axis_to_i16(gp.value(Axis::RightStickY)),
        left_trigger: trigger_to_u8(Button::LeftTrigger2, Axis::LeftZ),
        right_trigger: trigger_to_u8(Button::RightTrigger2, Axis::RightZ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_standard_and_extended_scancodes() {
        assert_eq!(keycode_to_scancode(KeyCode::KeyW), Some((0x11, false)));
        assert_eq!(keycode_to_scancode(KeyCode::Space), Some((0x39, false)));
        assert_eq!(keycode_to_scancode(KeyCode::ArrowUp), Some((0x48, true)));
        assert_eq!(keycode_to_scancode(KeyCode::ControlRight), Some((0x1D, true)));
    }
}
