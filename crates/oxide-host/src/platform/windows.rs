//! Windows 11/10 input injection (relative/absolute mouse, scancodes, multi-touch) & ViGEmBus gamepads.

use super::windows_gamepad::{RumbleEvent, SharedGamepadManager, VigemGamepadManager};
use super::PlatformBackend;
use crate::input_state::{
    SessionInputFilter, MOUSE_BTN_LEFT, MOUSE_BTN_MIDDLE, MOUSE_BTN_RIGHT, MOUSE_BTN_X1,
    MOUSE_BTN_X2,
};
use oxide_protocol::{GamepadKind, InputDatagram, TouchContact};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tracing::warn;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, MOUSE_EVENT_FLAGS,
};
use windows::Win32::UI::Input::Pointer::{
    InitializeTouchInjection, InjectTouchInput, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT,
    POINTER_FLAG_INRANGE, POINTER_FLAG_NONE, POINTER_FLAG_UP, POINTER_FLAG_UPDATE, POINTER_INFO,
    POINTER_TOUCH_INFO, TOUCH_FEEDBACK_DEFAULT,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

const WHEEL_DELTA: i32 = 120;
const XBUTTON1_DATA: u32 = 0x0001;
const XBUTTON2_DATA: u32 = 0x0002;

pub struct WindowsBackend {
    input_filter: Mutex<SessionInputFilter>,
    gamepads: SharedGamepadManager,
    touch_initialized: AtomicBool,
}

impl Default for WindowsBackend {
    fn default() -> Self {
        Self {
            input_filter: Mutex::new(SessionInputFilter::default()),
            gamepads: Mutex::new(VigemGamepadManager::default()),
            touch_initialized: AtomicBool::new(false),
        }
    }
}

impl WindowsBackend {
    fn ensure_touch_initialized(&self) -> bool {
        if self.touch_initialized.load(Ordering::Relaxed) {
            return true;
        }
        let ok = unsafe { InitializeTouchInjection(10, TOUCH_FEEDBACK_DEFAULT).is_ok() };
        if ok {
            self.touch_initialized.store(true, Ordering::Relaxed);
        } else {
            warn!("InitializeTouchInjection failed; touch input may be unavailable");
        }
        ok
    }

    fn inject_mouse_events(
        &self,
        dx: i32,
        dy: i32,
        wheel_x: i16,
        wheel_y: i16,
        buttons_mask: u8,
        absolute: bool,
    ) {
        let edges = {
            let mut filter = self.input_filter.lock().unwrap();
            filter.update_mouse_buttons(buttons_mask)
        };

        let mut flags = if absolute {
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK
        } else {
            MOUSEEVENTF_MOVE
        };

        if edges.pressed & MOUSE_BTN_LEFT != 0 {
            flags |= MOUSEEVENTF_LEFTDOWN;
        }
        if edges.released & MOUSE_BTN_LEFT != 0 {
            flags |= MOUSEEVENTF_LEFTUP;
        }
        if edges.pressed & MOUSE_BTN_RIGHT != 0 {
            flags |= MOUSEEVENTF_RIGHTDOWN;
        }
        if edges.released & MOUSE_BTN_RIGHT != 0 {
            flags |= MOUSEEVENTF_RIGHTUP;
        }
        if edges.pressed & MOUSE_BTN_MIDDLE != 0 {
            flags |= MOUSEEVENTF_MIDDLEDOWN;
        }
        if edges.released & MOUSE_BTN_MIDDLE != 0 {
            flags |= MOUSEEVENTF_MIDDLEUP;
        }

        let mut inputs = Vec::with_capacity(7);
        inputs.push(make_mouse_input(dx, dy, 0, flags));

        if edges.pressed & MOUSE_BTN_X1 != 0 {
            inputs.push(make_mouse_input(0, 0, XBUTTON1_DATA, MOUSEEVENTF_XDOWN));
        }
        if edges.released & MOUSE_BTN_X1 != 0 {
            inputs.push(make_mouse_input(0, 0, XBUTTON1_DATA, MOUSEEVENTF_XUP));
        }
        if edges.pressed & MOUSE_BTN_X2 != 0 {
            inputs.push(make_mouse_input(0, 0, XBUTTON2_DATA, MOUSEEVENTF_XDOWN));
        }
        if edges.released & MOUSE_BTN_X2 != 0 {
            inputs.push(make_mouse_input(0, 0, XBUTTON2_DATA, MOUSEEVENTF_XUP));
        }

        if wheel_y != 0 {
            inputs.push(make_mouse_input(
                0,
                0,
                (wheel_y as i32 * WHEEL_DELTA) as u32,
                MOUSEEVENTF_WHEEL,
            ));
        }
        if wheel_x != 0 {
            inputs.push(make_mouse_input(
                0,
                0,
                (wheel_x as i32 * WHEEL_DELTA) as u32,
                MOUSEEVENTF_HWHEEL,
            ));
        }

        unsafe {
            SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn inject_touch(&self, contacts: &[TouchContact]) {
        if contacts.is_empty() || !self.ensure_touch_initialized() {
            return;
        }

        let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1);
        let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(1);

        let touch_infos: Vec<POINTER_TOUCH_INFO> = contacts
            .iter()
            .take(10)
            .map(|c| {
                let px = ((c.x_norm as i64 * screen_w as i64) / 65535) as i32;
                let py = ((c.y_norm as i64 * screen_h as i64) / 65535) as i32;
                let pointer_flags = match c.phase {
                    0 => POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                    1 => POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                    2 => POINTER_FLAG_UP,
                    _ => POINTER_FLAG_NONE,
                };
                let mut info = POINTER_TOUCH_INFO::default();
                info.pointerInfo = POINTER_INFO {
                    pointerType: windows::Win32::UI::WindowsAndMessaging::PT_TOUCH,
                    pointerId: c.id,
                    pointerFlags: pointer_flags,
                    ptPixelLocation: POINT { x: px, y: py },
                    ..Default::default()
                };
                info.rcContact = RECT {
                    left: px - 2,
                    top: py - 2,
                    right: px + 2,
                    bottom: py + 2,
                };
                info.pressure = 512;
                info
            })
            .collect();

        unsafe {
            let _ = InjectTouchInput(&touch_infos);
        }
    }
}

impl PlatformBackend for WindowsBackend {
    fn backend_name(&self) -> &'static str {
        "windows-dxgi-sendinput-vigem"
    }

    fn begin_session(&self) {
        let mut filter = self.input_filter.lock().unwrap();
        filter.reset_sequences();
        let _ = filter.update_mouse_buttons(0);
    }

    fn inject_input(&self, input: &InputDatagram) -> anyhow::Result<()> {
        {
            let mut filter = self.input_filter.lock().unwrap();
            if !filter.should_accept(input) {
                return Ok(());
            }
        }

        match input {
            InputDatagram::MouseRelative {
                dx,
                dy,
                wheel_x,
                wheel_y,
                buttons_mask,
                ..
            } => {
                self.inject_mouse_events(*dx, *dy, *wheel_x, *wheel_y, *buttons_mask, false);
            }
            InputDatagram::MouseAbsolute {
                x_norm,
                y_norm,
                buttons_mask,
                ..
            } => {
                self.inject_mouse_events(
                    *x_norm as i32,
                    *y_norm as i32,
                    0,
                    0,
                    *buttons_mask,
                    true,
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
            InputDatagram::GamepadState {
                slot,
                buttons,
                left_x,
                left_y,
                right_x,
                right_y,
                left_trigger,
                right_trigger,
                ..
            } => {
                let mut gp = self.gamepads.lock().unwrap();
                gp.update_state(
                    *slot,
                    *buttons,
                    *left_x,
                    *left_y,
                    *right_x,
                    *right_y,
                    *left_trigger,
                    *right_trigger,
                )?;
            }
            InputDatagram::TouchFrame { contacts, .. } => {
                self.inject_touch(contacts);
            }
        }
        Ok(())
    }

    fn connect_gamepad(&self, slot: u8, kind: GamepadKind) -> anyhow::Result<()> {
        let mut gp = self.gamepads.lock().unwrap();
        gp.connect(slot, kind)
    }

    fn disconnect_gamepad(&self, slot: u8) -> anyhow::Result<()> {
        let mut gp = self.gamepads.lock().unwrap();
        gp.disconnect(slot)
    }

    fn poll_rumble(&self) -> Vec<(u8, u8, u8)> {
        let mut gp = self.gamepads.lock().unwrap();
        gp.drain_rumble()
            .into_iter()
            .map(|RumbleEvent { slot, large_motor, small_motor }| (slot, large_motor, small_motor))
            .collect()
    }
}

fn make_mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}
