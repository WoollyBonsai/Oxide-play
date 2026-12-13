//! Hybrid hardware + software H.264/HEVC video decoder emitting zero-copy GPU or raw YUV frames.

use clap::ValueEnum;
use gpu_video::parameters::{DecoderParameters, DecoderUsage};
use gpu_video::{EncodedInputChunk, OutputFrame, VideoDeviceExt, VideoTexture, WgpuTexturesDecoderH264};
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;
use oxide_protocol::VideoCodec;
use std::sync::mpsc;
use tracing::{info, warn};

/// User-selectable video decoder preference (`--decoder`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub enum DecoderPreference {
    /// Try GPU hardware decode first (Vulkan Video / VideoToolbox / Media Foundation), then OpenH264.
    #[default]
    Auto,
    /// Require hardware video decoding (fail if no HW decoder is available).
    Hw,
    /// Force software OpenH264 decoding (still uses wgpu GPU shader for YUV->RGB & scaling).
    Sw,
}

/// Decoded video frame payload rendered by `GpuRenderer`.
pub enum DecodedPixels {
    I420 {
        y: Vec<u8>,
        u: Vec<u8>,
        v: Vec<u8>,
        y_stride: usize,
        uv_stride: usize,
    },
    #[allow(dead_code)]
    Nv12 {
        y: Vec<u8>,
        uv: Vec<u8>,
        y_stride: usize,
        uv_stride: usize,
    },
    GpuNv12(VideoTexture),
}

pub struct DecodedFrame {
    pub width: usize,
    pub height: usize,
    pub pixels: DecodedPixels,
}

enum DecoderInner {
    GpuVideo {
        decoder: WgpuTexturesDecoderH264,
        rx: mpsc::Receiver<OutputFrame<VideoTexture>>,
    },
    #[cfg(windows)]
    MediaFoundation(crate::windows_decoder::MfVideoDecoder),
    OpenH264(Decoder),
}

pub struct VideoFrameDecoder {
    inner: DecoderInner,
    backend_label: &'static str,
}

impl VideoFrameDecoder {
    pub fn new(
        codec: VideoCodec,
        pref: DecoderPreference,
        gpu_video_ctx: Option<(wgpu::Device, wgpu::Queue)>,
        on_async_wake: Option<Box<dyn Fn() + Send + Sync>>,
    ) -> anyhow::Result<Self> {
        if pref != DecoderPreference::Sw && codec == VideoCodec::H264 {
            if let Some((device, queue)) = gpu_video_ctx {
                match Self::try_init_gpu_video(&device, &queue, on_async_wake) {
                    Ok(dec) => return Ok(dec),
                    Err(err) => {
                        warn!(error = %err, "gpu-video HW decoder unavailable; trying next decoder");
                    }
                }
            }
        }

        #[cfg(windows)]
        if pref != DecoderPreference::Sw {
            match crate::windows_decoder::MfVideoDecoder::new(
                codec,
                pref == DecoderPreference::Hw,
            ) {
                Ok(mf) => {
                    info!(?codec, "using Windows Media Foundation hardware/DXVA video decoder");
                    return Ok(Self {
                        inner: DecoderInner::MediaFoundation(mf),
                        backend_label: "mf-dxva",
                    });
                }
                Err(err) => {
                    warn!(error = %err, "Media Foundation decoder unavailable; trying fallback");
                }
            }
        }
        #[cfg(not(windows))]
        let _ = on_async_wake;

        anyhow::ensure!(
            pref != DecoderPreference::Hw,
            "hardware video decoder requested (--decoder hw), but no supported HW H.264/HEVC decoder is active on this GPU/driver"
        );
        anyhow::ensure!(
            codec == VideoCodec::H264,
            "{codec:?} requires a hardware decoder; OpenH264 fallback only supports H264"
        );

        let inner = Decoder::new()?;
        info!("using OpenH264 decoder -> GPU I420 shader");
        Ok(Self {
            inner: DecoderInner::OpenH264(inner),
            backend_label: "openh264+wgpu",
        })
    }

    pub fn backend_label(&self) -> &'static str {
        self.backend_label
    }

    fn try_init_gpu_video(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        on_async_wake: Option<Box<dyn Fn() + Send + Sync>>,
    ) -> anyhow::Result<Self> {
        let video_dev = device
            .video()
            .map_err(|e| anyhow::anyhow!("wgpu device has no video backend: {e}"))?;
        let (tx, rx) = mpsc::channel();
        let params = DecoderParameters {
            usage_flags: DecoderUsage::Streaming,
            ..Default::default()
        };
        let dec = video_dev
            .create_wgpu_textures_decoder_h264(queue, params, move |frame| {
                let _ = tx.send(frame);
                if let Some(wake) = &on_async_wake {
                    wake();
                }
            })
            .map_err(|e| anyhow::anyhow!("create_wgpu_textures_decoder_h264 failed: {e}"))?;
        info!("using gpu-video zero-copy hardware H.264 decoder");
        Ok(Self {
            inner: DecoderInner::GpuVideo { decoder: dec, rx },
            backend_label: "gpu-video-hw",
        })
    }

    /// Decode a complete Annex-B access unit and return the latest available frame (if ready).
    pub fn decode_access_unit(&mut self, annex_b: &[u8]) -> anyhow::Result<Option<DecodedFrame>> {
        match &mut self.inner {
            DecoderInner::GpuVideo { decoder, rx } => {
                decoder
                    .decode(EncodedInputChunk {
                        data: annex_b,
                        pts: None,
                    })
                    .map_err(|e| anyhow::anyhow!("gpu-video decode error: {e}"))?;
                Ok(Self::drain_gpu_rx(rx))
            }
            #[cfg(windows)]
            DecoderInner::MediaFoundation(mf) => mf.decode_access_unit(annex_b),
            DecoderInner::OpenH264(dec) => {
                let mut latest: Option<DecodedFrame> = None;
                for nal in openh264::nal_units(annex_b) {
                    if let Ok(Some(yuv)) = dec.decode(nal) {
                        let (w, h) = yuv.dimensions();
                        if w == 0 || h == 0 {
                            continue;
                        }
                        let (y_stride, u_stride, v_stride) = yuv.strides();
                        let uv_stride = u_stride.max(v_stride);
                        latest = Some(DecodedFrame {
                            width: w,
                            height: h,
                            pixels: DecodedPixels::I420 {
                                y: yuv.y().to_vec(),
                                u: yuv.u().to_vec(),
                                v: yuv.v().to_vec(),
                                y_stride,
                                uv_stride,
                            },
                        });
                    }
                }
                Ok(latest)
            }
        }
    }

    /// Poll any asynchronously completed hardware-decoded frame.
    pub fn poll_async_frame(&mut self) -> Option<DecodedFrame> {
        match &mut self.inner {
            DecoderInner::GpuVideo { rx, .. } => Self::drain_gpu_rx(rx),
            _ => None,
        }
    }

    fn drain_gpu_rx(rx: &mpsc::Receiver<OutputFrame<VideoTexture>>) -> Option<DecodedFrame> {
        let mut latest = None;
        while let Ok(frame) = rx.try_recv() {
            let tex = frame.data;
            let width = tex.width() as usize;
            let height = tex.height() as usize;
            latest = Some(DecodedFrame {
                width,
                height,
                pixels: DecodedPixels::GpuNv12(tex),
            });
        }
        latest
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openh264::encoder::Encoder;
    use openh264::formats::YUVBuffer;

    #[test]
    fn roundtrip_encode_decode_frame() {
        let mut enc = Encoder::new().expect("encoder");
        let w = 64usize;
        let h = 64usize;
        let mut rgb = vec![0u8; w * h * 3];
        for (i, px) in rgb.chunks_exact_mut(3).enumerate() {
            px[0] = (i % 256) as u8;
            px[1] = 128;
            px[2] = 200;
        }
        let yuv = YUVBuffer::from_rgb_source(openh264::formats::RgbSliceU8::new(&rgb, (w, h)));
        let bs = enc.encode(&yuv).expect("encode");
        let annex_b = bs.to_vec();

        let mut dec = VideoFrameDecoder::new(VideoCodec::H264, DecoderPreference::Sw, None, None)
            .expect("decoder");
        let decoded = dec
            .decode_access_unit(&annex_b)
            .expect("decode ok")
            .expect("frame produced");
        assert_eq!(decoded.width, w);
        assert_eq!(decoded.height, h);
        match decoded.pixels {
            DecodedPixels::I420 { y, u, v, .. } => {
                assert!(!y.is_empty());
                assert!(!u.is_empty());
                assert!(!v.is_empty());
            }
            _ => panic!("expected I420 software decode output"),
        }
    }
}
