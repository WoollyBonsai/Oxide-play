//! Platform abstraction boundary for video capture/encode, input injection, and virtual gamepads.

use oxide_protocol::{GamepadKind, InputDatagram};
use std::time::{Duration, Instant};

#[cfg(not(windows))]
mod stub;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_gamepad;
#[cfg(windows)]
mod windows_video;

#[cfg(not(windows))]
pub use stub::StubBackend as HostBackend;
#[cfg(windows)]
pub use windows::WindowsBackend as HostBackend;

/// An encoded video access unit ready for MTU slicing and QUIC datagram transmission.
#[derive(Debug, Clone)]
pub struct EncodedFrame {
    pub is_keyframe: bool,
    pub timestamp_us: u64,
    pub data: Vec<u8>,
}

/// Platform video capture + hardware/software encoder interface.
pub trait VideoCapturer: Send {
    fn width(&self) -> u32;
    fn height(&self) -> u32;
    fn request_idr(&mut self);
    fn next_frame(&mut self, timeout_ms: u32) -> anyhow::Result<Option<EncodedFrame>>;
}

/// Platform-specific host input & virtual gamepad capabilities.
pub trait PlatformBackend: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn inject_input(&self, input: &InputDatagram) -> anyhow::Result<()>;
    fn connect_gamepad(&self, slot: u8, kind: GamepadKind) -> anyhow::Result<()>;
    fn disconnect_gamepad(&self, slot: u8) -> anyhow::Result<()>;
    fn poll_rumble(&self) -> Vec<(u8, u8, u8)>;
}

/// Create the active video capturer (`TestPatternCapturer` on non-Windows or `--test-pattern`).
pub fn create_video_capturer(
    display_idx: u32,
    target_fps: u32,
    bitrate_kbps: u32,
    test_pattern: bool,
) -> anyhow::Result<Box<dyn VideoCapturer>> {
    if test_pattern {
        return Ok(Box::new(TestPatternCapturer::new(1920, 1080, target_fps)));
    }

    #[cfg(windows)]
    {
        let _ = (display_idx, bitrate_kbps);
        Ok(Box::new(windows_video::DxgiMfCapturer::new(
            display_idx,
            target_fps,
            bitrate_kbps,
        )?))
    }

    #[cfg(not(windows))]
    {
        let _ = (display_idx, bitrate_kbps);
        Ok(Box::new(TestPatternCapturer::new(1920, 1080, target_fps)))
    }
}

/// Synthetic Annex-B frame generator for Linux end-to-end streaming & FEC tests.
pub struct TestPatternCapturer {
    width: u32,
    height: u32,
    frame_interval: Duration,
    started_at: Instant,
    next_deadline: Instant,
    frame_idx: u64,
    force_idr: bool,
}

impl TestPatternCapturer {
    pub fn new(width: u32, height: u32, target_fps: u32) -> Self {
        let fps = target_fps.max(1) as u64;
        let now = Instant::now();
        Self {
            width,
            height,
            frame_interval: Duration::from_micros(1_000_000 / fps),
            started_at: now,
            next_deadline: now,
            frame_idx: 0,
            force_idr: true,
        }
    }
}

impl VideoCapturer for TestPatternCapturer {
    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn request_idr(&mut self) {
        self.force_idr = true;
    }

    fn next_frame(&mut self, timeout_ms: u32) -> anyhow::Result<Option<EncodedFrame>> {
        let now = Instant::now();
        if now < self.next_deadline {
            let wait = (self.next_deadline - now).min(Duration::from_millis(timeout_ms as u64));
            std::thread::sleep(wait);
            if Instant::now() < self.next_deadline {
                return Ok(None);
            }
        }
        self.next_deadline = Instant::now() + self.frame_interval;

        let is_keyframe = self.force_idr || self.frame_idx % 60 == 0;
        self.force_idr = false;
        let size = if is_keyframe { 16_384 } else { 4_096 };
        let mut data = Vec::with_capacity(size);
        // Annex-B start code + fake NAL header byte (IDR=0x65, non-IDR=0x41)
        data.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, if is_keyframe { 0x65 } else { 0x41 }]);
        let seed = (self.frame_idx & 0xFF) as u8;
        data.resize(size, seed);

        let timestamp_us = self.started_at.elapsed().as_micros() as u64;
        self.frame_idx += 1;

        Ok(Some(EncodedFrame {
            is_keyframe,
            timestamp_us,
            data,
        }))
    }
}
