//! Windows 11/10 WASAPI loopback audio capture -> 48 kHz stereo PCM chunks.

use super::AudioCapturer;
use anyhow::{anyhow, Context};
use std::collections::VecDeque;
use tracing::{info, warn};
use windows::core::GUID;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_GUID: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const KSDATAFORMAT_SUBTYPE_PCM_GUID: GUID =
    GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);

const TARGET_RATE: u32 = 48_000;
const CHUNK_FRAMES: usize = 480; // 10 ms at 48 kHz

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SampleKind {
    Float32,
    Pcm16,
}

pub struct WasapiLoopbackCapturer {
    _audio_client: IAudioClient,
    capture_client: IAudioCaptureClient,
    channels: usize,
    sample_rate: u32,
    sample_kind: SampleKind,
    pending_48k_stereo: VecDeque<i16>,
    resample_pos: f64,
    last_frame: [i16; 2],
}

unsafe impl Send for WasapiLoopbackCapturer {}

impl WasapiLoopbackCapturer {
    pub fn new() -> anyhow::Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .context("CoCreateInstance(MMDeviceEnumerator) failed")?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .context("no default Windows audio render device found")?;
            let audio_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mix_fmt_ptr = audio_client.GetMixFormat()?;

            let parse_res = parse_wave_format(mix_fmt_ptr);
            let (channels, sample_rate, sample_kind) = match parse_res {
                Ok(parsed) => parsed,
                Err(err) => {
                    CoTaskMemFree(Some(mix_fmt_ptr as _));
                    return Err(err);
                }
            };

            // 20 ms shared loopback buffer.
            let init_res = audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                200_000,
                0,
                mix_fmt_ptr,
                None,
            );
            CoTaskMemFree(Some(mix_fmt_ptr as _));
            init_res.context("IAudioClient::Initialize(LOOPBACK) failed")?;

            let capture_client: IAudioCaptureClient = audio_client.GetService()?;
            audio_client.Start()?;

            info!(
                channels,
                sample_rate,
                ?sample_kind,
                "WASAPI loopback audio capture started"
            );

            Ok(Self {
                _audio_client: audio_client,
                capture_client,
                channels,
                sample_rate,
                sample_kind,
                pending_48k_stereo: VecDeque::with_capacity(4800),
                resample_pos: 0.0,
                last_frame: [0, 0],
            })
        }
    }
}

impl AudioCapturer for WasapiLoopbackCapturer {
    fn next_chunk_48k_stereo(&mut self, out_pcm: &mut Vec<i16>) -> anyhow::Result<bool> {
        unsafe {
            loop {
                let packet_frames = self.capture_client.GetNextPacketSize()?;
                if packet_frames == 0 {
                    break;
                }

                let mut data_ptr = std::ptr::null_mut();
                let mut frames_read = 0u32;
                let mut flags = 0u32;
                self.capture_client
                    .GetBuffer(&mut data_ptr, &mut frames_read, &mut flags, None, None)?;

                let silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0;
                if frames_read > 0 {
                    if silent || data_ptr.is_null() {
                        // Do not flood the network with pure silence; keep clock aligned lightly.
                    } else {
                        let n = frames_read as usize;
                        let ch = self.channels;
                        let mut stereo_src = Vec::with_capacity(n * 2);
                        match self.sample_kind {
                            SampleKind::Float32 => {
                                let floats =
                                    std::slice::from_raw_parts(data_ptr as *const f32, n * ch);
                                for frame in floats.chunks_exact(ch) {
                                    let l = (frame[0].clamp(-1.0, 1.0) * 32767.0) as i16;
                                    let r = if ch >= 2 {
                                        (frame[1].clamp(-1.0, 1.0) * 32767.0) as i16
                                    } else {
                                        l
                                    };
                                    stereo_src.push(l);
                                    stereo_src.push(r);
                                }
                            }
                            SampleKind::Pcm16 => {
                                let ints =
                                    std::slice::from_raw_parts(data_ptr as *const i16, n * ch);
                                for frame in ints.chunks_exact(ch) {
                                    let l = frame[0];
                                    let r = if ch >= 2 { frame[1] } else { l };
                                    stereo_src.push(l);
                                    stereo_src.push(r);
                                }
                            }
                        }
                        self.push_resampled_48k(&stereo_src);
                    }
                }
                self.capture_client.ReleaseBuffer(frames_read)?;
            }
        }

        let needed_samples = CHUNK_FRAMES * 2;
        if self.pending_48k_stereo.len() >= needed_samples {
            out_pcm.clear();
            out_pcm.reserve(needed_samples);
            for _ in 0..needed_samples {
                if let Some(s) = self.pending_48k_stereo.pop_front() {
                    out_pcm.push(s);
                }
            }
            return Ok(true);
        }

        std::thread::sleep(std::time::Duration::from_millis(4));
        Ok(false)
    }
}

impl WasapiLoopbackCapturer {
    fn push_resampled_48k(&mut self, stereo_in: &[i16]) {
        if stereo_in.len() < 2 {
            return;
        }
        if self.sample_rate == TARGET_RATE {
            self.pending_48k_stereo.extend(stereo_in.iter().copied());
        } else {
            let in_frames = stereo_in.len() / 2;
            let step = self.sample_rate as f64 / TARGET_RATE as f64;
            while (self.resample_pos as usize) < in_frames {
                let idx = self.resample_pos as usize;
                let frac = self.resample_pos - idx as f64;
                let (l0, r0) = (stereo_in[idx * 2] as f64, stereo_in[idx * 2 + 1] as f64);
                let (l1, r1) = if idx + 1 < in_frames {
                    (
                        stereo_in[(idx + 1) * 2] as f64,
                        stereo_in[(idx + 1) * 2 + 1] as f64,
                    )
                } else {
                    (l0, r0)
                };
                let l = (l0 + (l1 - l0) * frac).round() as i16;
                let r = (r0 + (r1 - r0) * frac).round() as i16;
                self.pending_48k_stereo.push_back(l);
                self.pending_48k_stereo.push_back(r);
                self.last_frame = [l, r];
                self.resample_pos += step;
            }
            self.resample_pos -= in_frames as f64;
        }

        // Cap buffer at ~100ms so audio never lags behind video.
        let max_samples = (TARGET_RATE as usize * 2) / 10;
        while self.pending_48k_stereo.len() > max_samples {
            self.pending_48k_stereo.pop_front();
        }
    }
}

unsafe fn parse_wave_format(ptr: *const WAVEFORMATEX) -> anyhow::Result<(usize, u32, SampleKind)> {
    anyhow::ensure!(!ptr.is_null(), "GetMixFormat returned null");
    let wf = ptr.read_unaligned();
    let channels = wf.nChannels as usize;
    let rate = wf.nSamplesPerSec;
    let bits = wf.wBitsPerSample;
    let tag = wf.wFormatTag;

    let kind = if tag == WAVE_FORMAT_IEEE_FLOAT && bits == 32 {
        SampleKind::Float32
    } else if tag == WAVE_FORMAT_PCM && bits == 16 {
        SampleKind::Pcm16
    } else if tag == WAVE_FORMAT_EXTENSIBLE {
        let ext = (ptr as *const WAVEFORMATEXTENSIBLE).read_unaligned();
        let subformat = ext.SubFormat;
        if subformat == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_GUID && bits == 32 {
            SampleKind::Float32
        } else if subformat == KSDATAFORMAT_SUBTYPE_PCM_GUID && bits == 16 {
            SampleKind::Pcm16
        } else {
            warn!(bits, "unsupported WASAPI extensible audio subformat");
            return Err(anyhow!("unsupported WASAPI audio subformat ({bits}-bit)"));
        }
    } else {
        return Err(anyhow!(
            "unsupported WASAPI format tag={tag} bits={bits} channels={channels}"
        ));
    };

    Ok((channels.max(1), rate, kind))
}
