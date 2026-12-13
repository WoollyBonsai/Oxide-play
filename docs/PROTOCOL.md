# Oxide-play Wire Protocol Specification (Draft v0.1)

## 1. Transport Overview

Oxide-play runs over **QUIC (RFC 9000)** + **Unreliable QUIC Datagrams (RFC 9221)** on a **single configurable UDP port** (default `48010`).

- **ALPN**: `oxide-play/1`
- **Encryption**: Mandatory TLS 1.3 (host-generated Ed25519/ECDSA certificate with fingerprint pinning / TOFU + application-layer auth).
- **Zero Head-of-Line Blocking**: Real-time media and high-frequency input travel over QUIC Datagrams, while control, auth, and discrete state transitions travel over dedicated QUIC bidirectional/unidirectional streams.

---

## 2. Channel & Stream Layout

### Reliable Bidirectional Control Stream (Stream 0)
1. `ClientHello`: Protocol version, client name, username, requested video codecs (H.264 / HEVC / AV1), max resolution/FPS, and client capabilities.
2. `AuthChallenge` / `AuthResponse`: Channel-bound SCRAM-Argon2id mutual authentication inside TLS 1.3 (`AuthChallenge` sends random 32-byte `nonce` + Argon2id salt & cost params; client derives `ClientKey`, `StoredKey`, `ServerKey` via Argon2id and sends `client_proof = ClientKey XOR HMAC(StoredKey, nonce || server_cert_fp || username)`; protected by per-IP rate limiting).
3. `SessionAccept` / `SessionReject`: Negotiated codec, encoder profile, display dimensions, virtual gamepad slots, session ID, and `server_proof` (client verifies host identity without ever copy-pasting TLS fingerprints).
4. `ControlMessage`:
   - `RequestIdr` (client detected unrecoverable frame loss)
   - `SetBitrateKbps` (live manual or adaptive encoder bitrate control)
   - `SetStreamConfig` (`width`, `height`, `fps`, `bitrate_kbps` live resolution scaling)
   - `GamepadConnect` / `GamepadDisconnect` (Xbox 360 / DS4)
   - `Ping` / `Pong` (RTT & jitter telemetry)
   - `ClipboardText` (bidirectional host <-> client clipboard sync)

### Reliable Unidirectional Feedback Stream (Host → Client)
- `GamepadRumble`: `(slot, large_motor, small_motor)`
- `Ds4Lightbar`: `(slot, r, g, b)`
- `HostStats`: Encode time, capture FPS, dropped frames

### Unreliable QUIC Datagrams (Client ↔ Host)

Every datagram starts with a 1-byte `DatagramKind` tag:

| Tag | Direction | Payload |
|-----|-----------|---------|
| `0x01` | Host → Client | `VideoSliceHeader` (frame_id, slice_idx, slice_count, fec_k, flags) + encoded NAL slice |
| `0x02` | Host → Client | `AudioFrame` (`sample_rate`, `seq`, 48 kHz stereo IMA-ADPCM packet) |
| `0x10` | Client → Host | `MouseRelative` (seq, dx, dy, wheel_x, wheel_y, buttons_mask) |
| `0x11` | Client → Host | `MouseAbsolute` (seq, x_norm_u16, y_norm_u16, buttons_mask) |
| `0x12` | Client → Host | `KeyboardScancode` (seq, scancode, extended, pressed) |
| `0x13` | Client → Host | `GamepadState` (seq, slot, buttons, lx, ly, rx, ry, lt, rt) |
| `0x14` | Client → Host | `TouchFrame` (seq, contact_count, contacts[]) |
| `0x15` | Client → Host | `PenFrame` (seq, x_norm, y_norm, pressure, tilt_x, tilt_y, flags — Windows Ink) |
| `0x16` | Client → Host | `HostGesture` (seq, gesture — 3/4-finger Windows trackpad chord) |

> Sequence numbers (`seq`) allow the host and client to drop stale out-of-order datagrams immediately rather than replaying old stick/mouse positions.
