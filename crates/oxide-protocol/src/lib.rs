//! Wire protocol types and serialization helpers for Oxide-play.

use bytes::{BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize};

/// QUIC Application-Layer Protocol Negotiation identifier.
pub const ALPN_PROTOCOL: &[u8] = b"oxide-play/1";

/// Default UDP port for Oxide-play single-port multiplexed transport.
pub const DEFAULT_PORT: u16 = 48010;

/// Supported video codecs negotiated during handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    H264,
    Hevc,
    Av1,
}

/// Supported virtual gamepad types on the Windows host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GamepadKind {
    Xbox360,
    DualShock4,
}

/// Reliable control stream messages sent during handshake and active session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ControlMessage {
    ClientHello {
        protocol_version: u16,
        client_name: String,
        supported_codecs: Vec<VideoCodec>,
        preferred_width: u32,
        preferred_height: u32,
        preferred_fps: u32,
    },
    AuthChallenge {
        nonce: [u8; 32],
    },
    AuthResponse {
        username: String,
        password_proof: Vec<u8>,
    },
    SessionAccept {
        session_id: u64,
        codec: VideoCodec,
        width: u32,
        height: u32,
        fps: u32,
    },
    SessionReject {
        reason: String,
    },
    RequestIdr,
    SetBitrateKbps(u32),
    GamepadConnect {
        slot: u8,
        kind: GamepadKind,
    },
    GamepadDisconnect {
        slot: u8,
    },
    GamepadRumble {
        slot: u8,
        large_motor: u8,
        small_motor: u8,
    },
    Ping(u64),
    Pong(u64),
}

/// Discriminator byte for unreliable QUIC datagrams.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramKind {
    VideoSlice = 0x01,
    AudioFrame = 0x02,
    MouseRelative = 0x10,
    MouseAbsolute = 0x11,
    KeyboardScancode = 0x12,
    GamepadState = 0x13,
    TouchFrame = 0x14,
}

/// Header preceding each fragmented video NAL slice datagram.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct VideoSliceHeader {
    pub frame_id: u32,
    pub slice_idx: u16,
    pub slice_count: u16,
    pub is_keyframe: bool,
    pub timestamp_us: u64,
}

/// Unreliable input datagram payloads sent from client to host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum InputDatagram {
    MouseRelative {
        seq: u32,
        dx: i32,
        dy: i32,
        wheel_x: i16,
        wheel_y: i16,
        buttons_mask: u8,
    },
    MouseAbsolute {
        seq: u32,
        x_norm: u16,
        y_norm: u16,
        buttons_mask: u8,
    },
    KeyboardScancode {
        seq: u32,
        scancode: u16,
        extended: bool,
        pressed: bool,
    },
    GamepadState {
        seq: u32,
        slot: u8,
        buttons: u16,
        left_x: i16,
        left_y: i16,
        right_x: i16,
        right_y: i16,
        left_trigger: u8,
        right_trigger: u8,
    },
}

/// Encode a tagged datagram payload into a contiguous byte buffer.
pub fn encode_input_datagram(msg: &InputDatagram) -> anyhow::Result<Bytes> {
    let kind = match msg {
        InputDatagram::MouseRelative { .. } => DatagramKind::MouseRelative,
        InputDatagram::MouseAbsolute { .. } => DatagramKind::MouseAbsolute,
        InputDatagram::KeyboardScancode { .. } => DatagramKind::KeyboardScancode,
        InputDatagram::GamepadState { .. } => DatagramKind::GamepadState,
    };
    let payload = bincode::serialize(msg)?;
    let mut buf = BytesMut::with_capacity(1 + payload.len());
    buf.put_u8(kind as u8);
    buf.extend_from_slice(&payload);
    Ok(buf.freeze())
}

/// Decode an input datagram payload from bytes received over QUIC.
pub fn decode_input_datagram(raw: &[u8]) -> anyhow::Result<InputDatagram> {
    anyhow::ensure!(!raw.is_empty(), "empty datagram");
    let tag = raw[0];
    let msg: InputDatagram = bincode::deserialize(&raw[1..])?;
    let expected_tag = match &msg {
        InputDatagram::MouseRelative { .. } => DatagramKind::MouseRelative as u8,
        InputDatagram::MouseAbsolute { .. } => DatagramKind::MouseAbsolute as u8,
        InputDatagram::KeyboardScancode { .. } => DatagramKind::KeyboardScancode as u8,
        InputDatagram::GamepadState { .. } => DatagramKind::GamepadState as u8,
    };
    anyhow::ensure!(tag == expected_tag, "datagram tag mismatch: got {tag:#x}, expected {expected_tag:#x}");
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_input_datagram() {
        let original = InputDatagram::GamepadState {
            seq: 42,
            slot: 0,
            buttons: 0x1001,
            left_x: 12000,
            left_y: -8000,
            right_x: 0,
            right_y: 500,
            left_trigger: 255,
            right_trigger: 64,
        };
        let encoded = encode_input_datagram(&original).expect("encode");
        assert_eq!(encoded[0], DatagramKind::GamepadState as u8);
        let decoded = decode_input_datagram(&encoded).expect("decode");
        match decoded {
            InputDatagram::GamepadState { seq, left_trigger, .. } => {
                assert_eq!(seq, 42);
                assert_eq!(left_trigger, 255);
            }
            _ => panic!("unexpected variant"),
        }
    }
}
