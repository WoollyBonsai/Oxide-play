//! Platform abstraction boundary for capture, input injection, and virtual gamepads.

use oxide_protocol::{GamepadKind, InputDatagram};

#[cfg(windows)]
mod windows;
#[cfg(not(windows))]
mod stub;

#[cfg(windows)]
pub use windows::WindowsBackend as HostBackend;
#[cfg(not(windows))]
pub use stub::StubBackend as HostBackend;

/// Platform-specific host capabilities (Windows implementation vs non-Windows dev stub).
pub trait PlatformBackend: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn inject_input(&self, input: &InputDatagram) -> anyhow::Result<()>;
    fn connect_gamepad(&self, slot: u8, kind: GamepadKind) -> anyhow::Result<()>;
    fn disconnect_gamepad(&self, slot: u8) -> anyhow::Result<()>;
}
