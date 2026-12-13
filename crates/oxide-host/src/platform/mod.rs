//! Platform abstraction boundary for video capture/encode, input injection, and virtual gamepads.

use oxide_protocol::{GamepadKind, InputDatagram, VideoCodec};
use std::time::{Duration, Instant};

#[cfg(not(windows))]
mod stub;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_audio;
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
    fn set_bitrate_kbps(&mut self, _bitrate_kbps: u32) {}
    fn reconfigure(
        &mut self,
        _width: u32,
        _height: u32,
        _fps: u32,
        _bitrate_kbps: u32,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    fn next_frame(&mut self, timeout_ms: u32) -> anyhow::Result<Option<EncodedFrame>>;
}

/// Compute aspect-preserving, NV12/H264-even encode dimensions fitting inside `(req_w, req_h)`.
/// Passing `0` for either requested axis returns the native capture resolution (even-aligned).
pub fn compute_scaled_dimensions(capture_w: u32, capture_h: u32, req_w: u32, req_h: u32) -> (u32, u32) {
    let cap_w = (capture_w & !1).max(2);
    let cap_h = (capture_h & !1).max(2);
    if req_w == 0 || req_h == 0 {
        return (cap_w, cap_h);
    }
    let scale = (req_w as f64 / cap_w as f64)
        .min(req_h as f64 / cap_h as f64)
        .min(1.0);
    let w = (((cap_w as f64 * scale).round() as u32) & !1).clamp(320.min(cap_w), cap_w);
    let h = (((cap_h as f64 * scale).round() as u32) & !1).clamp(240.min(cap_h), cap_h);
    (w, h)
}

/// Platform-specific host input & virtual gamepad capabilities.
pub trait PlatformBackend: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn begin_session(&self);
    fn inject_input(&self, input: &InputDatagram) -> anyhow::Result<()>;
    fn connect_gamepad(&self, slot: u8, kind: GamepadKind) -> anyhow::Result<()>;
    fn disconnect_gamepad(&self, slot: u8) -> anyhow::Result<()>;
    fn poll_rumble(&self) -> Vec<(u8, u8, u8)>;
}

/// Platform audio loopback capture yielding 10ms (480-frame) 48kHz stereo PCM chunks.
pub trait AudioCapturer: Send {
    fn next_chunk_48k_stereo(&mut self, out_pcm: &mut Vec<i16>) -> anyhow::Result<bool>;
}

/// Create the active audio capturer (WASAPI loopback on Windows, optional test tone on Linux/dev).
pub fn create_audio_capturer(
    enabled: bool,
    test_audio: bool,
) -> Option<Box<dyn AudioCapturer>> {
    if !enabled {
        return None;
    }
    if test_audio {
        return Some(Box::new(TestToneCapturer::new(440.0)));
    }
    #[cfg(windows)]
    {
        match windows_audio::WasapiLoopbackCapturer::new() {
            Ok(cap) => Some(Box::new(cap)),
            Err(err) => {
                tracing::warn!(error = %err, "WASAPI audio capture unavailable; continuing video-only");
                None
            }
        }
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Synthetic 440Hz stereo tone generator for cross-platform audio streaming verification.
pub struct TestToneCapturer {
    freq_hz: f32,
    phase: f32,
    next_tick: Instant,
}

impl TestToneCapturer {
    pub fn new(freq_hz: f32) -> Self {
        Self {
            freq_hz,
            phase: 0.0,
            next_tick: Instant::now(),
        }
    }
}

impl AudioCapturer for TestToneCapturer {
    fn next_chunk_48k_stereo(&mut self, out_pcm: &mut Vec<i16>) -> anyhow::Result<bool> {
        let now = Instant::now();
        if now < self.next_tick {
            std::thread::sleep((self.next_tick - now).min(Duration::from_millis(10)));
            if Instant::now() < self.next_tick {
                return Ok(false);
            }
        }
        self.next_tick = Instant::now() + Duration::from_millis(10);

        out_pcm.clear();
        out_pcm.reserve(480 * 2);
        let step = self.freq_hz * std::f32::consts::TAU / 48_000.0;
        for _ in 0..480 {
            let s = (self.phase.sin() * 4000.0) as i16;
            out_pcm.push(s);
            out_pcm.push(s);
            self.phase = (self.phase + step) % std::f32::consts::TAU;
        }
        Ok(true)
    }
}

/// Create the active video capturer (`TestPatternCapturer` on non-Windows or `--test-pattern`).
pub fn create_video_capturer(
    display_idx: u32,
    preferred_width: u32,
    preferred_height: u32,
    target_fps: u32,
    bitrate_kbps: u32,
    test_pattern: bool,
    preferred_codecs: &[VideoCodec],
) -> anyhow::Result<(VideoCodec, Box<dyn VideoCapturer>)> {
    if test_pattern {
        let (w, h) = compute_scaled_dimensions(1920, 1080, preferred_width, preferred_height);
        return Ok((
            VideoCodec::H264,
            Box::new(TestPatternCapturer::new(w, h, target_fps)),
        ));
    }

    #[cfg(windows)]
    {
        let mut try_order: Vec<VideoCodec> = preferred_codecs
            .iter()
            .copied()
            .filter(|c| matches!(c, VideoCodec::H264 | VideoCodec::Hevc))
            .collect();
        if try_order.is_empty() {
            try_order.push(VideoCodec::H264);
        }
        let mut last_err = None;
        for codec in try_order {
            match windows_video::DxgiMfCapturer::new(
                display_idx,
                preferred_width,
                preferred_height,
                target_fps,
                bitrate_kbps,
                codec,
            ) {
                Ok(cap) => return Ok((codec, Box::new(cap))),
                Err(err) => {
                    tracing::warn!(?codec, error = %err, "video encoder init failed; trying fallback codec");
                    last_err = Some(err);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no compatible video encoder")))
    }

    #[cfg(not(windows))]
    {
        let _ = (display_idx, bitrate_kbps, preferred_codecs);
        let (w, h) = compute_scaled_dimensions(1920, 1080, preferred_width, preferred_height);
        Ok((
            VideoCodec::H264,
            Box::new(TestPatternCapturer::new(w, h, target_fps)),
        ))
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

    fn reconfigure(
        &mut self,
        width: u32,
        height: u32,
        fps: u32,
        _bitrate_kbps: u32,
    ) -> anyhow::Result<()> {
        let (w, h) = compute_scaled_dimensions(1920, 1080, width, height);
        self.width = w;
        self.height = h;
        if fps > 0 {
            self.frame_interval = Duration::from_micros(1_000_000 / fps.clamp(15, 240) as u64);
        }
        self.force_idr = true;
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::compute_scaled_dimensions;

    #[test]
    fn scaled_dimensions_preserve_aspect_and_even_alignment() {
        assert_eq!(compute_scaled_dimensions(1920, 1080, 0, 0), (1920, 1080));
        assert_eq!(compute_scaled_dimensions(1920, 1080, 1280, 720), (1280, 720));
        assert_eq!(compute_scaled_dimensions(1920, 1080, 960, 540), (960, 540));
        // Never upscales past native monitor resolution
        assert_eq!(compute_scaled_dimensions(1920, 1080, 3840, 2160), (1920, 1080));
        // Wide phone aspect fits clean 16:9 inside 1600x720 -> 1280x720
        assert_eq!(compute_scaled_dimensions(1920, 1080, 1600, 720), (1280, 720));
    }
}
