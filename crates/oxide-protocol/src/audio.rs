//! Low-latency stateless-per-packet stereo IMA-ADPCM audio codec and QUIC datagram framing.

use crate::messages::DatagramKind;
use bytes::{BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize};

/// Standard Oxide-play audio sample rate (48 kHz stereo).
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
/// Standard Oxide-play audio channel count (stereo).
pub const AUDIO_CHANNELS: u16 = 2;

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

#[derive(Debug, Clone, Copy, Default)]
struct AdpcmState {
    predictor: i32,
    step_index: i32,
}

impl AdpcmState {
    #[inline]
    fn encode_nibble(&mut self, sample: i16) -> u8 {
        let step = STEP_TABLE[self.step_index as usize];
        let mut diff = sample as i32 - self.predictor;
        let mut nibble = 0u8;
        if diff < 0 {
            nibble = 8;
            diff = -diff;
        }
        if diff >= step {
            nibble |= 4;
            diff -= step;
        }
        if diff >= (step >> 1) {
            nibble |= 2;
            diff -= step >> 1;
        }
        if diff >= (step >> 2) {
            nibble |= 1;
        }

        let mut delta = step >> 3;
        if nibble & 4 != 0 {
            delta += step;
        }
        if nibble & 2 != 0 {
            delta += step >> 1;
        }
        if nibble & 1 != 0 {
            delta += step >> 2;
        }
        if nibble & 8 != 0 {
            self.predictor -= delta;
        } else {
            self.predictor += delta;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);
        self.step_index = (self.step_index + INDEX_TABLE[nibble as usize]).clamp(0, 88);
        nibble
    }

    #[inline]
    fn decode_nibble(&mut self, nibble: u8) -> i16 {
        let step = STEP_TABLE[self.step_index as usize];
        let mut delta = step >> 3;
        if nibble & 4 != 0 {
            delta += step;
        }
        if nibble & 2 != 0 {
            delta += step >> 1;
        }
        if nibble & 1 != 0 {
            delta += step >> 2;
        }
        if nibble & 8 != 0 {
            self.predictor -= delta;
        } else {
            self.predictor += delta;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);
        self.step_index = (self.step_index + INDEX_TABLE[(nibble & 0x0F) as usize]).clamp(0, 88);
        self.predictor as i16
    }
}

/// Header embedded in every self-contained stereo IMA-ADPCM QUIC datagram.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct AudioFrameHeader {
    pub seq: u32,
    pub sample_rate: u32,
    pub frame_count: u16,
    pub pred_l: i16,
    pub idx_l: u8,
    pub pred_r: i16,
    pub idx_r: u8,
}

/// Stateful stereo IMA-ADPCM encoder emitting independent per-packet frames.
#[derive(Debug, Default)]
pub struct StereoAdpcmEncoder {
    seq: u32,
    left: AdpcmState,
    right: AdpcmState,
}

impl StereoAdpcmEncoder {
    /// Encode interleaved stereo PCM (`[L0, R0, L1, R1, ...]`) into a tagged QUIC datagram.
    pub fn encode_interleaved_datagram(
        &mut self,
        sample_rate: u32,
        interleaved: &[i16],
    ) -> anyhow::Result<Bytes> {
        anyhow::ensure!(
            interleaved.len() >= 2 && interleaved.len() % 2 == 0,
            "interleaved stereo buffer must be non-empty and even-length"
        );
        let frame_count = u16::try_from(interleaved.len() / 2)?;

        // Seed packet header with the first sample's predictor so dropped packets never drift.
        let header = AudioFrameHeader {
            seq: self.seq,
            sample_rate,
            frame_count,
            pred_l: self.left.predictor as i16,
            idx_l: self.left.step_index as u8,
            pred_r: self.right.predictor as i16,
            idx_r: self.right.step_index as u8,
        };
        self.seq = self.seq.wrapping_add(1);

        let hdr_bytes = bincode::serialize(&header)?;
        let hdr_len = u16::try_from(hdr_bytes.len())?;
        let mut out = BytesMut::with_capacity(1 + 2 + hdr_bytes.len() + interleaved.len() / 2);
        out.put_u8(DatagramKind::AudioFrame as u8);
        out.put_u16(hdr_len);
        out.extend_from_slice(&hdr_bytes);

        for lr in interleaved.chunks_exact(2) {
            let nl = self.left.encode_nibble(lr[0]);
            let nr = self.right.encode_nibble(lr[1]);
            out.put_u8((nl & 0x0F) | ((nr & 0x0F) << 4));
        }
        Ok(out.freeze())
    }
}

/// Decode a tagged `AudioFrame` QUIC datagram into `(sample_rate, seq, interleaved_stereo_i16)`.
pub fn decode_audio_datagram(raw: &[u8]) -> anyhow::Result<(u32, u32, Vec<i16>)> {
    anyhow::ensure!(raw.len() >= 3, "audio datagram too short");
    anyhow::ensure!(
        raw[0] == DatagramKind::AudioFrame as u8,
        "unexpected audio datagram tag {:#x}",
        raw[0]
    );
    let hdr_len = u16::from_be_bytes([raw[1], raw[2]]) as usize;
    anyhow::ensure!(raw.len() >= 3 + hdr_len, "truncated audio header");
    let hdr: AudioFrameHeader = bincode::deserialize(&raw[3..3 + hdr_len])?;
    let payload = &raw[3 + hdr_len..];
    anyhow::ensure!(
        payload.len() >= hdr.frame_count as usize,
        "truncated audio ADPCM samples"
    );

    let mut left = AdpcmState {
        predictor: hdr.pred_l as i32,
        step_index: (hdr.idx_l as i32).clamp(0, 88),
    };
    let mut right = AdpcmState {
        predictor: hdr.pred_r as i32,
        step_index: (hdr.idx_r as i32).clamp(0, 88),
    };

    let mut samples = Vec::with_capacity(hdr.frame_count as usize * 2);
    for &byte in &payload[..hdr.frame_count as usize] {
        let nl = byte & 0x0F;
        let nr = (byte >> 4) & 0x0F;
        samples.push(left.decode_nibble(nl));
        samples.push(right.decode_nibble(nr));
    }

    Ok((hdr.sample_rate, hdr.seq, samples))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adpcm_stereo_roundtrip_preserves_waveform() {
        let mut enc = StereoAdpcmEncoder::default();
        let mut pcm = Vec::with_capacity(480 * 2);
        for i in 0..480 {
            let t = i as f32 / 48_000.0;
            let l = ((t * 440.0 * std::f32::consts::TAU).sin() * 12_000.0) as i16;
            let r = ((t * 660.0 * std::f32::consts::TAU).sin() * 12_000.0) as i16;
            pcm.push(l);
            pcm.push(r);
        }

        let dgram = enc.encode_interleaved_datagram(48_000, &pcm).unwrap();
        let (rate, seq, decoded) = decode_audio_datagram(&dgram).unwrap();
        assert_eq!(rate, 48_000);
        assert_eq!(seq, 0);
        assert_eq!(decoded.len(), pcm.len());

        // Skip initial ~16 samples where ADPCM step_index ramps up from 0 on cold start.
        let steady_err: Vec<i32> = pcm
            .iter()
            .zip(decoded.iter())
            .skip(32)
            .map(|(&a, &b)| (a as i32 - b as i32).abs())
            .collect();
        let max_err = *steady_err.iter().max().unwrap();
        let avg_err = steady_err.iter().sum::<i32>() / steady_err.len() as i32;
        assert!(max_err < 1200, "unexpectedly high steady ADPCM error: {max_err}");
        assert!(avg_err < 300, "unexpectedly high mean ADPCM error: {avg_err}");
    }
}
