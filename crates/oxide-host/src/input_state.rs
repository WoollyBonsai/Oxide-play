//! Cross-platform sequence ordering filter and mouse button transition tracker.

use oxide_protocol::InputDatagram;

/// Mouse button bitmasks shared across `MouseRelative` and `MouseAbsolute`.
#[allow(dead_code)]
pub const MOUSE_BTN_LEFT: u8 = 0x01;
#[allow(dead_code)]
pub const MOUSE_BTN_RIGHT: u8 = 0x02;
#[allow(dead_code)]
pub const MOUSE_BTN_MIDDLE: u8 = 0x04;
#[allow(dead_code)]
pub const MOUSE_BTN_X1: u8 = 0x08;
#[allow(dead_code)]
pub const MOUSE_BTN_X2: u8 = 0x10;

/// Computed mouse button state edges for a single input update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MouseButtonEdges {
    pub pressed: u8,
    pub released: u8,
}

/// Filters stale out-of-order UDP datagrams and tracks mouse button state edges per session.
#[derive(Debug, Default)]
pub struct SessionInputFilter {
    last_mouse_seq: Option<u32>,
    last_touch_seq: Option<u32>,
    last_pen_seq: Option<u32>,
    last_gesture_seq: Option<u32>,
    last_gamepad_seq: [Option<u32>; 4],
    prev_buttons_mask: u8,
}

impl SessionInputFilter {
    /// Reset sequence watermarks for a newly authenticated session.
    pub fn reset_sequences(&mut self) {
        self.last_mouse_seq = None;
        self.last_touch_seq = None;
        self.last_pen_seq = None;
        self.last_gesture_seq = None;
        self.last_gamepad_seq = [None; 4];
    }

    /// Returns `true` if `seq` is newer than `prev` (handling u32 wraparound).
    fn is_newer(prev: &mut Option<u32>, seq: u32) -> bool {
        match *prev {
            None => {
                *prev = Some(seq);
                true
            }
            Some(last) => {
                if (seq.wrapping_sub(last) as i32) > 0 {
                    *prev = Some(seq);
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Check whether an incoming datagram should be applied (dropping stale out-of-order packets).
    pub fn should_accept(&mut self, input: &InputDatagram) -> bool {
        match input {
            InputDatagram::MouseRelative { seq, .. } | InputDatagram::MouseAbsolute { seq, .. } => {
                Self::is_newer(&mut self.last_mouse_seq, *seq)
            }
            InputDatagram::KeyboardScancode { .. } => true,
            InputDatagram::GamepadState { seq, slot, .. } => {
                let idx = (*slot as usize).min(3);
                Self::is_newer(&mut self.last_gamepad_seq[idx], *seq)
            }
            InputDatagram::TouchFrame { seq, .. } => Self::is_newer(&mut self.last_touch_seq, *seq),
            InputDatagram::PenFrame { seq, .. } => Self::is_newer(&mut self.last_pen_seq, *seq),
            InputDatagram::HostGesture { seq, .. } => {
                Self::is_newer(&mut self.last_gesture_seq, *seq)
            }
        }
    }

    /// Update mouse button mask and return newly pressed / newly released button bits.
    pub fn update_mouse_buttons(&mut self, new_mask: u8) -> MouseButtonEdges {
        let changed = self.prev_buttons_mask ^ new_mask;
        let edges = MouseButtonEdges {
            pressed: changed & new_mask,
            released: changed & self.prev_buttons_mask,
        };
        self.prev_buttons_mask = new_mask;
        edges
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_stale_out_of_order_packets() {
        let mut filter = SessionInputFilter::default();
        let m1 = InputDatagram::MouseAbsolute {
            seq: 10,
            x_norm: 100,
            y_norm: 200,
            buttons_mask: 0,
        };
        let m_old = InputDatagram::MouseAbsolute {
            seq: 9,
            x_norm: 50,
            y_norm: 50,
            buttons_mask: 0,
        };
        let m2 = InputDatagram::MouseAbsolute {
            seq: 11,
            x_norm: 300,
            y_norm: 400,
            buttons_mask: 1,
        };

        assert!(filter.should_accept(&m1));
        assert!(!filter.should_accept(&m_old));
        assert!(!filter.should_accept(&m1));
        assert!(filter.should_accept(&m2));
    }

    #[test]
    fn tracks_mouse_button_press_and_release_edges() {
        let mut filter = SessionInputFilter::default();

        let e1 = filter.update_mouse_buttons(MOUSE_BTN_LEFT);
        assert_eq!(e1.pressed, MOUSE_BTN_LEFT);
        assert_eq!(e1.released, 0);

        // Holding left button while moving must not re-fire DOWN.
        let e2 = filter.update_mouse_buttons(MOUSE_BTN_LEFT | MOUSE_BTN_RIGHT);
        assert_eq!(e2.pressed, MOUSE_BTN_RIGHT);
        assert_eq!(e2.released, 0);

        // Releasing left button emits only LEFT release.
        let e3 = filter.update_mouse_buttons(MOUSE_BTN_RIGHT);
        assert_eq!(e3.pressed, 0);
        assert_eq!(e3.released, MOUSE_BTN_LEFT);

        // X1 / X2 side buttons work identically.
        let e4 = filter.update_mouse_buttons(MOUSE_BTN_RIGHT | MOUSE_BTN_X1 | MOUSE_BTN_X2);
        assert_eq!(e4.pressed, MOUSE_BTN_X1 | MOUSE_BTN_X2);
        assert_eq!(e4.released, 0);

        filter.reset_sequences();
        assert!(filter.should_accept(&InputDatagram::MouseRelative {
            seq: 1,
            dx: 0,
            dy: 0,
            wheel_x: 0,
            wheel_y: 0,
            buttons_mask: 0,
        }));
    }
}
