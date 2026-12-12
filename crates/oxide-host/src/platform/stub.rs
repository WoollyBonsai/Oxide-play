//! Non-Windows stub backend used for Linux protocol testing and CI checks.

use super::PlatformBackend;
use oxide_protocol::{GamepadKind, InputDatagram};
use tracing::debug;

#[derive(Debug, Default)]
pub struct StubBackend;

impl PlatformBackend for StubBackend {
    fn backend_name(&self) -> &'static str {
        "stub-non-windows"
    }

    fn inject_input(&self, input: &InputDatagram) -> anyhow::Result<()> {
        debug!(?input, "stub backend received input datagram");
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
