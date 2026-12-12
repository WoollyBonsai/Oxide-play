//! Real-time Annex-B H.264 video decoder producing `0x00RRGGBB` frames for `softbuffer`.

use openh264::decoder::Decoder;
use openh264::formats::YUVSource;

/// Decoded video frame in `softbuffer`-native `0x00RRGGBB` pixel format.
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

pub struct H264FrameDecoder {
    inner: Decoder,
    rgba_scratch: Vec<u8>,
}

impl H264FrameDecoder {
    pub fn new() -> anyhow::Result<Self> {
        let inner = Decoder::new()?;
        Ok(Self {
            inner,
            rgba_scratch: Vec::new(),
        })
    }

    /// Decode a complete Annex-B access unit (SPS/PPS/IDR or P-frame) into `0x00RRGGBB` pixels.
    pub fn decode_access_unit(&mut self, annex_b: &[u8]) -> anyhow::Result<Option<DecodedFrame>> {
        let mut latest: Option<(usize, usize, Vec<u32>)> = None;

        for nal in openh264::nal_units(annex_b) {
            if let Ok(Some(yuv)) = self.inner.decode(nal) {
                let (w, h) = yuv.dimensions();
                if w == 0 || h == 0 {
                    continue;
                }
                let needed = w * h * 4;
                if self.rgba_scratch.len() != needed {
                    self.rgba_scratch.resize(needed, 0);
                }
                yuv.write_rgba8(&mut self.rgba_scratch);
                let pixels: Vec<u32> = self
                    .rgba_scratch
                    .chunks_exact(4)
                    .map(|px| {
                        ((px[0] as u32) << 16) | ((px[1] as u32) << 8) | (px[2] as u32)
                    })
                    .collect();
                latest = Some((w, h, pixels));
            }
        }

        Ok(latest.map(|(width, height, pixels)| DecodedFrame {
            width,
            height,
            pixels,
        }))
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

        let mut dec = H264FrameDecoder::new().expect("decoder");
        let decoded = dec
            .decode_access_unit(&annex_b)
            .expect("decode ok")
            .expect("frame produced");
        assert_eq!(decoded.width, w);
        assert_eq!(decoded.height, h);
        assert_eq!(decoded.pixels.len(), w * h);
    }
}
