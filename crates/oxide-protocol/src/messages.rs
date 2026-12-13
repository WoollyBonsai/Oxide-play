//! Wire protocol message definitions and framing helpers for Oxide-play.

use bytes::{BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Current Oxide-play protocol version.
pub const PROTOCOL_VERSION: u16 = 2;

/// Maximum serialized size for a single control message (64 KiB).
const MAX_CONTROL_FRAME_BYTES: usize = 64 * 1024;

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
        username: String,
        supported_codecs: Vec<VideoCodec>,
        preferred_width: u32,
        preferred_height: u32,
        preferred_fps: u32,
    },
    AuthChallenge {
        nonce: [u8; 32],
        salt_b64: String,
        m_cost: u32,
        t_cost: u32,
        p_cost: u32,
    },
    AuthResponse {
        username: String,
        client_proof: [u8; 32],
    },
    SessionAccept {
        session_id: u64,
        codec: VideoCodec,
        width: u32,
        height: u32,
        fps: u32,
        server_proof: [u8; 32],
    },
    SessionReject {
        reason: String,
    },
    RequestIdr,
    SetBitrateKbps(u32),
    SetStreamConfig {
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
    },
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
    ClipboardText(String),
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
    PenFrame = 0x15,
    HostGesture = 0x16,
}

/// Bitflags for `InputDatagram::PenFrame::flags` (Windows Ink stylus events).
pub const PEN_FLAG_IN_RANGE: u8 = 0x01;
pub const PEN_FLAG_IN_CONTACT: u8 = 0x02;
pub const PEN_FLAG_BARREL: u8 = 0x04;
pub const PEN_FLAG_ERASER: u8 = 0x08;
pub const PEN_FLAG_UP: u8 = 0x10;

/// Multi-finger Windows Precision Trackpad gestures executed atomically on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostGestureKind {
    TaskView,
    ShowDesktop,
    SwitchAppNext,
    SwitchAppPrev,
    DesktopLeft,
    DesktopRight,
    MaximizeWindow,
    MinimizeWindow,
    ActionCenter,
    Search,
}

/// Header preceding each fragmented video NAL slice datagram.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct VideoSliceHeader {
    pub frame_id: u32,
    pub timestamp_us: u64,
    pub is_keyframe: bool,
    pub total_frame_len: u32,
    pub shard_size: u16,
    pub data_shards: u16,
    pub parity_shards: u16,
    pub group_size: u8,
    pub shard_idx: u16,
}

/// Single multi-touch contact point for mobile/tablet clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TouchContact {
    pub id: u32,
    pub x_norm: u16,
    pub y_norm: u16,
    /// `0` = down, `1` = move, `2` = up/cancel.
    pub phase: u8,
}

/// Unreliable input datagram payloads sent from client to host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    TouchFrame {
        seq: u32,
        contacts: Vec<TouchContact>,
    },
    /// Windows Ink / stylus input with pressure (0..65535 -> 0..1024 Win32) and tilt.
    PenFrame {
        seq: u32,
        x_norm: u16,
        y_norm: u16,
        pressure: u16,
        tilt_x: i8,
        tilt_y: i8,
        flags: u8,
    },
    /// Atomic multi-finger precision trackpad gesture chord.
    HostGesture {
        seq: u32,
        gesture: HostGestureKind,
    },
}

/// Write a length-prefixed control message onto a reliable QUIC stream.
pub async fn write_control_msg<W: AsyncWrite + Unpin>(
    writer: &mut W,
    msg: &ControlMessage,
) -> anyhow::Result<()> {
    let payload = bincode::serialize(msg)?;
    anyhow::ensure!(
        payload.len() <= MAX_CONTROL_FRAME_BYTES,
        "control frame too large: {} bytes",
        payload.len()
    );
    let len = payload.len() as u32;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Read a length-prefixed control message from a reliable QUIC stream.
pub async fn read_control_msg<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> anyhow::Result<ControlMessage> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    anyhow::ensure!(
        len > 0 && len <= MAX_CONTROL_FRAME_BYTES,
        "invalid control frame length: {len}"
    );
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(bincode::deserialize(&buf)?)
}

/// Encode a tagged input datagram payload into a contiguous byte buffer.
pub fn encode_input_datagram(msg: &InputDatagram) -> anyhow::Result<Bytes> {
    let kind = match msg {
        InputDatagram::MouseRelative { .. } => DatagramKind::MouseRelative,
        InputDatagram::MouseAbsolute { .. } => DatagramKind::MouseAbsolute,
        InputDatagram::KeyboardScancode { .. } => DatagramKind::KeyboardScancode,
        InputDatagram::GamepadState { .. } => DatagramKind::GamepadState,
        InputDatagram::TouchFrame { .. } => DatagramKind::TouchFrame,
        InputDatagram::PenFrame { .. } => DatagramKind::PenFrame,
        InputDatagram::HostGesture { .. } => DatagramKind::HostGesture,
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
        InputDatagram::TouchFrame { .. } => DatagramKind::TouchFrame as u8,
        InputDatagram::PenFrame { .. } => DatagramKind::PenFrame as u8,
        InputDatagram::HostGesture { .. } => DatagramKind::HostGesture as u8,
    };
    anyhow::ensure!(
        tag == expected_tag,
        "datagram tag mismatch: got {tag:#x}, expected {expected_tag:#x}"
    );
    Ok(msg)
}
