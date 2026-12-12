//! MTU-safe video frame fragmentation, grouped XOR FEC, and reassembly for QUIC datagrams.

use crate::messages::{DatagramKind, VideoSliceHeader};
use bytes::{BufMut, Bytes, BytesMut};
use std::collections::{BTreeMap, HashMap};

/// Default data bytes per QUIC datagram shard (fits comfortably within ~1200B MTU).
pub const DEFAULT_SHARD_SIZE: usize = 1100;

/// Number of data shards protected by one XOR parity shard.
pub const DEFAULT_FEC_GROUP_SIZE: u8 = 8;

/// A fully reassembled encoded video frame ready for the decoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReassembledFrame {
    pub frame_id: u32,
    pub timestamp_us: u64,
    pub is_keyframe: bool,
    pub data: Vec<u8>,
    pub recovered_shards: usize,
}

/// Split an encoded video frame into MTU-sized QUIC datagrams with grouped XOR FEC parity.
pub fn packetize_video_frame(
    frame_id: u32,
    timestamp_us: u64,
    is_keyframe: bool,
    frame_bytes: &[u8],
    shard_size: usize,
    fec_group_size: u8,
) -> anyhow::Result<Vec<Bytes>> {
    anyhow::ensure!(!frame_bytes.is_empty(), "cannot packetize empty frame");
    anyhow::ensure!(shard_size >= 64, "shard_size too small");
    let group_size = fec_group_size.max(1) as usize;

    let total_frame_len = u32::try_from(frame_bytes.len())?;
    let data_shards = frame_bytes.chunks(shard_size).count();
    let parity_shards = if group_size > 1 && data_shards > 1 {
        data_shards.div_ceil(group_size)
    } else {
        0
    };

    let mut out = Vec::with_capacity(data_shards + parity_shards);

    // Emit data shards.
    for (idx, chunk) in frame_bytes.chunks(shard_size).enumerate() {
        let header = VideoSliceHeader {
            frame_id,
            timestamp_us,
            is_keyframe,
            total_frame_len,
            shard_size: shard_size as u16,
            data_shards: data_shards as u16,
            parity_shards: parity_shards as u16,
            group_size: group_size as u8,
            shard_idx: idx as u16,
        };
        out.push(encode_slice_datagram(&header, chunk)?);
    }

    // Emit one XOR parity shard per group of `group_size` data shards.
    if parity_shards > 0 {
        for group_idx in 0..parity_shards {
            let start = group_idx * group_size;
            let end = (start + group_size).min(data_shards);
            let mut parity = vec![0u8; shard_size];
            for shard_idx in start..end {
                let offset = shard_idx * shard_size;
                let chunk = &frame_bytes[offset..(offset + shard_size).min(frame_bytes.len())];
                for (dst, src) in parity.iter_mut().zip(chunk.iter()) {
                    *dst ^= *src;
                }
            }

            let header = VideoSliceHeader {
                frame_id,
                timestamp_us,
                is_keyframe,
                total_frame_len,
                shard_size: shard_size as u16,
                data_shards: data_shards as u16,
                parity_shards: parity_shards as u16,
                group_size: group_size as u8,
                shard_idx: (data_shards + group_idx) as u16,
            };
            out.push(encode_slice_datagram(&header, &parity)?);
        }
    }

    Ok(out)
}

/// Encode a single video slice datagram (`0x01` + bincode header + raw slice bytes).
pub fn encode_slice_datagram(header: &VideoSliceHeader, slice_bytes: &[u8]) -> anyhow::Result<Bytes> {
    let hdr_bytes = bincode::serialize(header)?;
    let hdr_len = u16::try_from(hdr_bytes.len())?;
    let mut buf = BytesMut::with_capacity(1 + 2 + hdr_bytes.len() + slice_bytes.len());
    buf.put_u8(DatagramKind::VideoSlice as u8);
    buf.put_u16(hdr_len);
    buf.extend_from_slice(&hdr_bytes);
    buf.extend_from_slice(slice_bytes);
    Ok(buf.freeze())
}

/// Decode a single video slice datagram into its header and slice payload bytes.
pub fn decode_slice_datagram(raw: &[u8]) -> anyhow::Result<(VideoSliceHeader, &[u8])> {
    anyhow::ensure!(raw.len() >= 3, "video slice datagram too short");
    anyhow::ensure!(
        raw[0] == DatagramKind::VideoSlice as u8,
        "unexpected datagram tag {:#x}",
        raw[0]
    );
    let hdr_len = u16::from_be_bytes([raw[1], raw[2]]) as usize;
    anyhow::ensure!(raw.len() >= 3 + hdr_len, "truncated video slice header");
    let header: VideoSliceHeader = bincode::deserialize(&raw[3..3 + hdr_len])?;
    Ok((header, &raw[3 + hdr_len..]))
}

struct InFlightFrame {
    timestamp_us: u64,
    is_keyframe: bool,
    total_frame_len: usize,
    shard_size: usize,
    data_shards: usize,
    parity_shards: usize,
    group_size: usize,
    recovered_shards: usize,
    data: Vec<Option<Vec<u8>>>,
    parity: Vec<Option<Vec<u8>>>,
}

impl InFlightFrame {
    fn from_header(h: &VideoSliceHeader) -> anyhow::Result<Self> {
        let data_shards = h.data_shards as usize;
        let parity_shards = h.parity_shards as usize;
        anyhow::ensure!(data_shards > 0, "data_shards must be > 0");
        anyhow::ensure!(h.group_size > 0, "group_size must be > 0");
        Ok(Self {
            timestamp_us: h.timestamp_us,
            is_keyframe: h.is_keyframe,
            total_frame_len: h.total_frame_len as usize,
            shard_size: h.shard_size as usize,
            data_shards,
            parity_shards,
            group_size: h.group_size as usize,
            recovered_shards: 0,
            data: vec![None; data_shards],
            parity: vec![None; parity_shards],
        })
    }

    fn insert(&mut self, shard_idx: usize, bytes: &[u8]) {
        if shard_idx < self.data_shards {
            if self.data[shard_idx].is_none() {
                self.data[shard_idx] = Some(bytes.to_vec());
            }
        } else {
            let p_idx = shard_idx - self.data_shards;
            if p_idx < self.parity_shards && self.parity[p_idx].is_none() {
                self.parity[p_idx] = Some(bytes.to_vec());
            }
        }
    }

    /// Attempt to recover any single missing shard per FEC group and assemble the frame.
    fn try_complete(&mut self, frame_id: u32) -> Option<ReassembledFrame> {
        if self.parity_shards > 0 {
            for group_idx in 0..self.parity_shards {
                let start = group_idx * self.group_size;
                let end = (start + self.group_size).min(self.data_shards);
                let missing: Vec<usize> =
                    (start..end).filter(|&i| self.data[i].is_none()).collect();

                if missing.len() == 1 {
                    if let Some(parity_bytes) = &self.parity[group_idx] {
                        let missing_idx = missing[0];
                        let mut recovered = vec![0u8; self.shard_size];
                        let copy_len = parity_bytes.len().min(self.shard_size);
                        recovered[..copy_len].copy_from_slice(&parity_bytes[..copy_len]);

                        for i in start..end {
                            if i == missing_idx {
                                continue;
                            }
                            if let Some(present) = &self.data[i] {
                                for (dst, src) in recovered.iter_mut().zip(present.iter()) {
                                    *dst ^= *src;
                                }
                            }
                        }
                        self.data[missing_idx] = Some(recovered);
                        self.recovered_shards += 1;
                    }
                }
            }
        }

        if self.data.iter().any(|s| s.is_none()) {
            return None;
        }

        let mut assembled = Vec::with_capacity(self.total_frame_len);
        for shard in self.data.iter().flatten() {
            assembled.extend_from_slice(shard);
        }
        assembled.truncate(self.total_frame_len);

        Some(ReassembledFrame {
            frame_id,
            timestamp_us: self.timestamp_us,
            is_keyframe: self.is_keyframe,
            data: assembled,
            recovered_shards: self.recovered_shards,
        })
    }
}

/// Collects incoming video slice datagrams and emits completed frames in order.
pub struct FrameReassembler {
    in_flight: BTreeMap<u32, InFlightFrame>,
    completed_ids: HashMap<u32, ()>,
    last_completed_id: Option<u32>,
    max_in_flight: usize,
}

impl Default for FrameReassembler {
    fn default() -> Self {
        Self::new(6)
    }
}

impl FrameReassembler {
    pub fn new(max_in_flight: usize) -> Self {
        Self {
            in_flight: BTreeMap::new(),
            completed_ids: HashMap::new(),
            last_completed_id: None,
            max_in_flight: max_in_flight.max(2),
        }
    }

    /// Push a received `VideoSlice` datagram. Returns `Some(ReassembledFrame)` once complete.
    pub fn push_datagram(&mut self, raw: &[u8]) -> anyhow::Result<Option<ReassembledFrame>> {
        let (header, slice_bytes) = decode_slice_datagram(raw)?;
        if self.completed_ids.contains_key(&header.frame_id) {
            return Ok(None);
        }
        if let Some(last) = self.last_completed_id {
            if header.frame_id <= last {
                return Ok(None);
            }
        }

        let entry = match self.in_flight.entry(header.frame_id) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => {
                e.insert(InFlightFrame::from_header(&header)?)
            }
        };
        entry.insert(header.shard_idx as usize, slice_bytes);

        let completed = entry.try_complete(header.frame_id);
        if let Some(frame) = completed {
            self.in_flight.remove(&header.frame_id);
            self.completed_ids.insert(header.frame_id, ());
            self.last_completed_id = Some(header.frame_id);
            self.prune_old(header.frame_id);
            return Ok(Some(frame));
        }

        while self.in_flight.len() > self.max_in_flight {
            if let Some(oldest_id) = self.in_flight.keys().next().copied() {
                self.in_flight.remove(&oldest_id);
            }
        }
        Ok(None)
    }

    fn prune_old(&mut self, newest_id: u32) {
        let keep_after = newest_id.saturating_sub(self.max_in_flight as u32);
        self.in_flight.retain(|&id, _| id >= keep_after);
        self.completed_ids.retain(|&id, _| id >= keep_after);
    }
}
