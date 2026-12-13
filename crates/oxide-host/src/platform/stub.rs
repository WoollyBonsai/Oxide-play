//! Non-Windows stub backend used for Linux protocol testing and CI checks.

use super::PlatformBackend;
use crate::input_state::SessionInputFilter;
use oxide_protocol::{GamepadKind, InputDatagram};
use std::sync::Mutex;
use tracing::debug;

#[derive(Debug, Default)]
pub struct StubBackend {
    filter: Mutex<SessionInputFilter>,
}

impl PlatformBackend for StubBackend {
    fn backend_name(&self) -> &'static str {
        "stub-non-windows"
    }

    fn begin_session(&self) {
        let mut filter = self.filter.lock().unwrap();
        filter.reset_sequences();
        let _ = filter.update_mouse_buttons(0);
    }

    fn inject_input(&self, input: &InputDatagram) -> anyhow::Result<()> {
        let mut filter = self.filter.lock().unwrap();
        if !filter.should_accept(input) {
            return Ok(());
        }
        match input {
            InputDatagram::MouseRelative { buttons_mask, .. }
            | InputDatagram::MouseAbsolute { buttons_mask, .. } => {
                let _ = filter.update_mouse_buttons(*buttons_mask);
            }
            _ => {}
        }
        debug!(?input, "stub backend accepted input datagram");
        Ok(())
    }

    fn connect_gamepad(&self, slot: u8, kind: GamepadKind) -> anyhow::Result<()> {
        debug!(slot, ?kind, "stub backend virtual gamepad connect");
        Ok(())
    }

    fn disconnect_gamepad(&self, slot: u8) -> anyhow::Result<()> {
        debug!(slot, "stub backend virtual gamepad disconnect");
        Ok(())
    }

    fn poll_rumble(&self) -> Vec<(u8, u8, u8)> {
        Vec::new()
    }
}
