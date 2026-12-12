//! Cross-platform `cpal` stereo audio playback with bounded low-latency jitter buffer.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tracing::{info, warn};

const SOURCE_RATE: u32 = 48_000;
const MAX_JITTER_SAMPLES: usize = (SOURCE_RATE as usize * 2 * 80) / 1000; // 80 ms cap

pub struct AudioPlayer {
    _stream: Stream,
    buffer: Arc<Mutex<VecDeque<i16>>>,
}

impl AudioPlayer {
    pub fn try_new() -> Option<Self> {
        let host = cpal::default_host();
        let device = host.default_output_device()?;
        let default_cfg = device.default_output_config().ok()?;
        let sample_format = default_cfg.sample_format();
        let channels = default_cfg.channels().max(1);
        let sample_rate = default_cfg.sample_rate();

        let cfg = StreamConfig {
            channels,
            sample_rate,
            buffer_size: cpal::BufferSize::Default,
        };

        let buffer: Arc<Mutex<VecDeque<i16>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(MAX_JITTER_SAMPLES)));
        let buf_cb = Arc::clone(&buffer);

        let err_cb = |err| warn!(error = %err, "audio playback stream error");
        let stream_res = match sample_format {
            SampleFormat::F32 => device.build_output_stream(
                cfg,
                move |out: &mut [f32], _| fill_output_f32(out, channels as usize, sample_rate, &buf_cb),
                err_cb,
                None,
            ),
            SampleFormat::I16 => device.build_output_stream(
                cfg,
                move |out: &mut [i16], _| fill_output_i16(out, channels as usize, sample_rate, &buf_cb),
                err_cb,
                None,
            ),
            other => {
                warn!(?other, "unsupported client audio output sample format");
                return None;
            }
        };

        let stream = match stream_res {
            Ok(s) => s,
            Err(err) => {
                warn!(error = %err, "failed building client audio output stream");
                return None;
            }
        };

        if let Err(err) = stream.play() {
            warn!(error = %err, "failed starting client audio stream");
            return None;
        }

        info!(
            device_rate = sample_rate,
            channels,
            ?sample_format,
            "client audio playback ready"
        );
        Some(Self {
            _stream: stream,
            buffer,
        })
    }

    pub fn push_48k_stereo(&self, samples: &[i16]) {
        let mut q = self.buffer.lock().unwrap();
        q.extend(samples.iter().copied());
        while q.len() > MAX_JITTER_SAMPLES {
            q.pop_front();
        }
    }
}

fn pop_stereo_frame(q: &mut VecDeque<i16>) -> (i16, i16) {
    let l = q.pop_front().unwrap_or(0);
    let r = q.pop_front().unwrap_or(l);
    (l, r)
}

fn fill_output_f32(
    out: &mut [f32],
    out_channels: usize,
    out_rate: u32,
    buf: &Arc<Mutex<VecDeque<i16>>>,
) {
    let mut q = buf.lock().unwrap();
    if out_rate == SOURCE_RATE {
        for frame in out.chunks_exact_mut(out_channels) {
            let (l, r) = pop_stereo_frame(&mut q);
            let lf = l as f32 / 32768.0;
            let rf = r as f32 / 32768.0;
            if out_channels == 1 {
                frame[0] = (lf + rf) * 0.5;
            } else {
                frame[0] = lf;
                frame[1] = rf;
                for extra in &mut frame[2..] {
                    *extra = 0.0;
                }
            }
        }
    } else {
        // Simple nearest-step ratio for non-48kHz devices.
        let total_frames = out.len() / out_channels;
        let step = SOURCE_RATE as f64 / out_rate as f64;
        let mut acc = 0.0f64;
        let mut cur = pop_stereo_frame(&mut q);
        for frame in out.chunks_exact_mut(out_channels).take(total_frames) {
            let lf = cur.0 as f32 / 32768.0;
            let rf = cur.1 as f32 / 32768.0;
            if out_channels == 1 {
                frame[0] = (lf + rf) * 0.5;
            } else {
                frame[0] = lf;
                frame[1] = rf;
            }
            acc += step;
            while acc >= 1.0 {
                cur = pop_stereo_frame(&mut q);
                acc -= 1.0;
            }
        }
    }
}

fn fill_output_i16(
    out: &mut [i16],
    out_channels: usize,
    out_rate: u32,
    buf: &Arc<Mutex<VecDeque<i16>>>,
) {
    let mut q = buf.lock().unwrap();
    let step = if out_rate == SOURCE_RATE {
        1.0
    } else {
        SOURCE_RATE as f64 / out_rate as f64
    };
    let mut acc = 0.0f64;
    let mut cur = pop_stereo_frame(&mut q);
    for frame in out.chunks_exact_mut(out_channels) {
        if out_channels == 1 {
            frame[0] = ((cur.0 as i32 + cur.1 as i32) / 2) as i16;
        } else {
            frame[0] = cur.0;
            frame[1] = cur.1;
        }
        acc += step;
        while acc >= 1.0 {
            cur = pop_stereo_frame(&mut q);
            acc -= 1.0;
        }
    }
}
