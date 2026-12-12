//! Virtual Xbox 360 and DualShock 4 gamepad emulation via ViGEmBus (`vigem-rust`).

use oxide_protocol::GamepadKind;
use std::sync::{Arc, Mutex};
use tracing::{info, warn};
use vigem_rust::{
    Client, Ds4ButtonFlags, Ds4Dpad, Ds4Notification, Ds4Report, DualShock4, NotificationReceiver,
    Ready, TargetHandle, X360Button, X360Notification, X360Report, Xbox360,
};

const MAX_GAMEPAD_SLOTS: usize = 4;

/// Rumble feedback event produced by a Windows game for a virtual controller slot.
#[derive(Debug, Clone, Copy)]
pub struct RumbleEvent {
    pub slot: u8,
    pub large_motor: u8,
    pub small_motor: u8,
}

enum VirtualPad {
    X360 {
        handle: TargetHandle<Xbox360, Ready>,
        rumble_rx: Option<NotificationReceiver<X360Notification>>,
    },
    Ds4 {
        handle: TargetHandle<DualShock4, Ready>,
        rumble_rx: Option<NotificationReceiver<Ds4Notification>>,
    },
}

/// Manages up to 4 virtual controllers plugged into the Windows ViGEmBus driver.
pub struct VigemGamepadManager {
    client: Option<Arc<Client>>,
    unavailable_logged: bool,
    slots: [Option<VirtualPad>; MAX_GAMEPAD_SLOTS],
}

impl Default for VigemGamepadManager {
    fn default() -> Self {
        Self {
            client: None,
            unavailable_logged: false,
            slots: [None, None, None, None],
        }
    }
}

impl VigemGamepadManager {
    fn ensure_client(&mut self) -> anyhow::Result<Option<&Arc<Client>>> {
        if self.unavailable_logged {
            return Ok(None);
        }
        if self.client.is_none() {
            match Client::connect() {
                Ok(client) => self.client = Some(Arc::new(client)),
                Err(err) => {
                    self.unavailable_logged = true;
                    warn!(
                        error = %err,
                        "ViGEmBus driver not detected; ignoring virtual gamepad events (install Nefarius ViGEmBus on Windows to enable Xbox 360 / DS4 emulation)"
                    );
                    return Ok(None);
                }
            }
        }
        Ok(self.client.as_ref())
    }

    pub fn connect(&mut self, slot: u8, kind: GamepadKind) -> anyhow::Result<()> {
        let idx = usize::from(slot);
        anyhow::ensure!(idx < MAX_GAMEPAD_SLOTS, "gamepad slot {slot} out of range (0..4)");

        // Unplug any existing pad on this slot first.
        self.slots[idx] = None;

        let Some(client_ref) = self.ensure_client()? else {
            return Ok(());
        };
        let client = Arc::clone(client_ref);
        let pad = match kind {
            GamepadKind::Xbox360 => {
                let handle = client.new_x360_target().plug()?.wait_for_ready()?;
                let rumble_rx = match handle.register_notification() {
                    Ok(rx) => Some(rx),
                    Err(err) => {
                        warn!(slot, error = %err, "failed registering Xbox 360 rumble notification");
                        None
                    }
                };
                VirtualPad::X360 { handle, rumble_rx }
            }
            GamepadKind::DualShock4 => {
                let handle = client.new_ds4_target().plug()?.wait_for_ready()?;
                let rumble_rx = match handle.register_notification() {
                    Ok(rx) => Some(rx),
                    Err(err) => {
                        warn!(slot, error = %err, "failed registering DualShock 4 rumble notification");
                        None
                    }
                };
                VirtualPad::Ds4 { handle, rumble_rx }
            }
        };

        self.slots[idx] = Some(pad);
        info!(slot, ?kind, "plugged in virtual ViGEmBus controller");
        Ok(())
    }

    pub fn disconnect(&mut self, slot: u8) -> anyhow::Result<()> {
        let idx = usize::from(slot);
        anyhow::ensure!(idx < MAX_GAMEPAD_SLOTS, "gamepad slot {slot} out of range (0..4)");
        if self.slots[idx].take().is_some() {
            info!(slot, "unplugged virtual ViGEmBus controller");
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_state(
        &mut self,
        slot: u8,
        buttons: u16,
        left_x: i16,
        left_y: i16,
        right_x: i16,
        right_y: i16,
        left_trigger: u8,
        right_trigger: u8,
    ) -> anyhow::Result<()> {
        let idx = usize::from(slot);
        anyhow::ensure!(idx < MAX_GAMEPAD_SLOTS, "gamepad slot {slot} out of range (0..4)");

        // Auto-plug an Xbox 360 pad on first state packet if client didn't send GamepadConnect yet.
        if self.slots[idx].is_none() {
            self.connect(slot, GamepadKind::Xbox360)?;
        }

        match self.slots[idx].as_ref() {
            Some(VirtualPad::X360 { handle, .. }) => {
                let report = X360Report {
                    buttons: X360Button::from_bits_truncate(buttons),
                    left_trigger,
                    right_trigger,
                    thumb_lx: left_x,
                    thumb_ly: left_y,
                    thumb_rx: right_x,
                    thumb_ry: right_y,
                };
                handle.update(&report)?;
            }
            Some(VirtualPad::Ds4 { handle, .. }) => {
                let report = map_xinput_to_ds4(
                    buttons,
                    left_x,
                    left_y,
                    right_x,
                    right_y,
                    left_trigger,
                    right_trigger,
                );
                handle.update(&report)?;
            }
            None => {}
        }
        Ok(())
    }

    /// Non-blocking drain of rumble notifications across all active controller slots.
    pub fn drain_rumble(&mut self) -> Vec<RumbleEvent> {
        let mut events = Vec::new();
        for (slot, slot_opt) in self.slots.iter_mut().enumerate() {
            match slot_opt {
                Some(VirtualPad::X360 {
                    rumble_rx: Some(rx),
                    ..
                }) => {
                    while let Ok(n) = rx.try_recv() {
                        events.push(RumbleEvent {
                            slot: slot as u8,
                            large_motor: n.large_motor,
                            small_motor: n.small_motor,
                        });
                    }
                }
                Some(VirtualPad::Ds4 {
                    rumble_rx: Some(rx),
                    ..
                }) => {
                    while let Ok(n) = rx.try_recv() {
                        events.push(RumbleEvent {
                            slot: slot as u8,
                            large_motor: n.large_motor,
                            small_motor: n.small_motor,
                        });
                    }
                }
                _ => {}
            }
        }
        events
    }
}

/// Convert XInput-style wire gamepad values into a DualShock 4 report.
fn map_xinput_to_ds4(
    buttons: u16,
    left_x: i16,
    left_y: i16,
    right_x: i16,
    right_y: i16,
    left_trigger: u8,
    right_trigger: u8,
) -> Ds4Report {
    let xb = X360Button::from_bits_truncate(buttons);
    let mut flags = Ds4ButtonFlags::empty();
    if xb.contains(X360Button::A) {
        flags |= Ds4ButtonFlags::CROSS;
    }
    if xb.contains(X360Button::B) {
        flags |= Ds4ButtonFlags::CIRCLE;
    }
    if xb.contains(X360Button::X) {
        flags |= Ds4ButtonFlags::SQUARE;
    }
    if xb.contains(X360Button::Y) {
        flags |= Ds4ButtonFlags::TRIANGLE;
    }
    if xb.contains(X360Button::LEFT_SHOULDER) {
        flags |= Ds4ButtonFlags::SHOULDER_LEFT;
    }
    if xb.contains(X360Button::RIGHT_SHOULDER) {
        flags |= Ds4ButtonFlags::SHOULDER_RIGHT;
    }
    if xb.contains(X360Button::LEFT_THUMB) {
        flags |= Ds4ButtonFlags::THUMB_LEFT;
    }
    if xb.contains(X360Button::RIGHT_THUMB) {
        flags |= Ds4ButtonFlags::THUMB_RIGHT;
    }
    if xb.contains(X360Button::START) {
        flags |= Ds4ButtonFlags::OPTIONS;
    }
    if xb.contains(X360Button::BACK) {
        flags |= Ds4ButtonFlags::SHARE;
    }
    if left_trigger > 30 {
        flags |= Ds4ButtonFlags::TRIGGER_LEFT;
    }
    if right_trigger > 30 {
        flags |= Ds4ButtonFlags::TRIGGER_RIGHT;
    }

    let dpad = match (
        xb.contains(X360Button::DPAD_UP),
        xb.contains(X360Button::DPAD_DOWN),
        xb.contains(X360Button::DPAD_LEFT),
        xb.contains(X360Button::DPAD_RIGHT),
    ) {
        (true, false, false, false) => Ds4Dpad::North,
        (true, false, false, true) => Ds4Dpad::NorthEast,
        (false, false, false, true) => Ds4Dpad::East,
        (false, true, false, true) => Ds4Dpad::SouthEast,
        (false, true, false, false) => Ds4Dpad::South,
        (false, true, true, false) => Ds4Dpad::SouthWest,
        (false, false, true, false) => Ds4Dpad::West,
        (true, false, true, false) => Ds4Dpad::NorthWest,
        _ => Ds4Dpad::Neutral,
    };

    let mut report = Ds4Report {
        thumb_lx: axis_i16_to_u8(left_x),
        thumb_ly: axis_i16_to_u8_inverted(left_y),
        thumb_rx: axis_i16_to_u8(right_x),
        thumb_ry: axis_i16_to_u8_inverted(right_y),
        trigger_left: left_trigger,
        trigger_right: right_trigger,
        ..Default::default()
    };
    report.set_buttons(flags);
    report.set_dpad(dpad);
    report
}

#[inline]
fn axis_i16_to_u8(v: i16) -> u8 {
    (((v as i32) + 32768) >> 8).clamp(0, 255) as u8
}

#[inline]
fn axis_i16_to_u8_inverted(v: i16) -> u8 {
    255u8.saturating_sub(axis_i16_to_u8(v))
}

/// Thread-safe shared wrapper for `VigemGamepadManager`.
pub type SharedGamepadManager = Mutex<VigemGamepadManager>;
