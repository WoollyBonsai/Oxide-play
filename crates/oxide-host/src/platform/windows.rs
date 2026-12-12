//! Windows 11/10 backend scaffold (Phase 2/3 will implement DXGI, MF H.264/HEVC, SendInput, and ViGEmBus).

use super::PlatformBackend;
use oxide_protocol::{GamepadKind, InputDatagram};
use tracing::debug;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEINPUT,
};

#[derive(Debug, Default)]
pub struct WindowsBackend;

impl PlatformBackend for WindowsBackend {
    fn backend_name(&self) -> &'static str {
        "windows-dxgi-sendinput"
    }

    fn inject_input(&self, input: &InputDatagram) -> anyhow::Result<()> {
        match input {
            InputDatagram::MouseRelative {
                dx,
                dy,
                buttons_mask,
                ..
            } => {
                // Relative mouse motion via SendInput for raw FPS camera mouselook.
                let mut flags = MOUSEEVENTF_MOVE;
                if *buttons_mask & 0x01 != 0 {
                    flags |= MOUSEEVENTF_LEFTDOWN;
                }
                if *buttons_mask & 0x02 != 0 {
                    flags |= MOUSEEVENTF_RIGHTDOWN;
                }
                if *buttons_mask & 0x04 != 0 {
                    flags |= MOUSEEVENTF_MIDDLEDOWN;
                }
                let mi = MOUSEINPUT {
                    dx: *dx,
                    dy: *dy,
                    mouseData: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                };
                let inp = INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 { mi },
                };
                unsafe {
                    SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
                }
                let _ = (
                    MOUSEEVENTF_LEFTUP,
                    MOUSEEVENTF_RIGHTUP,
                    MOUSEEVENTF_MIDDLEUP,
                );
            }
            InputDatagram::KeyboardScancode {
                scancode,
                extended,
                pressed,
                ..
            } => {
                let mut flags = KEYEVENTF_SCANCODE;
                if *extended {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                if !*pressed {
                    flags |= KEYEVENTF_KEYUP;
                }
                let ki = KEYBDINPUT {
                    wVk: Default::default(),
                    wScan: *scancode,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                };
                let inp = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 { ki },
                };
                unsafe {
                    SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
                }
            }
            other => {
                debug!(?other, "input variant queued for Phase 3 implementation");
            }
        }
        Ok(())
    }

    fn connect_gamepad(&self, slot: u8, kind: GamepadKind) -> anyhow::Result<()> {
        debug!(slot, ?kind, "ViGEmBus gamepad plug-in queued for Phase 3");
        Ok(())
    }

    fn disconnect_gamepad(&self, slot: u8) -> anyhow::Result<()> {
        debug!(slot, "ViGEmBus gamepad unplug queued for Phase 3");
        Ok(())
    }
}
