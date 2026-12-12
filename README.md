# Oxide-play

**Oxide-play** is a Cloud gaming / Remote gaming host and client built in **Rust**, designed to bring ultra-low-latency remote play, flexible networking, custom authentication, and virtual gamepad emulation to **Windows 11 Home & Pro** (and cross-platform clients) over a **single-port QUIC gaming protocol**.

> **Status:** Early active development (Phase 0: workspace, protocol design, and CI scaffold).

---

## Why Oxide-play?

- **No Edition Lock-In**: Brings full remote host capabilities to Windows 11 Home and Pro without modifying system binaries.
- **Single-Port QUIC Transport**: Multiplexes reliable control/auth streams and unreliable zero-head-of-line-blocking datagrams (video slices, audio frames, 1000Hz input) over **one configurable UDP port**.
- **Full Network Flexibility**: Bind to any network adapter, LAN IP, VPN (Tailscale/ZeroTier), or `0.0.0.0` with custom port selection and optional LAN discovery.
- **Custom Authentication**: Independent Argon2id-hashed credentials and pairing — no Microsoft Account / Windows Hello / NLA lock-in.
- **Gaming-First Pipeline**:
  - **Zero-Copy Screen Capture**: DXGI Desktop Duplication (`IDXGIOutputDuplication`).
  - **Hardware Video Encoding**: D3D11 GPU color conversion + Media Foundation H.264/HEVC (NVENC, AMD AMF, Intel QuickSync) with zero B-frames.
  - **Virtual Gamepad Emulation**: Xbox 360 & DualShock 4 emulation via ViGEmBus, including rumble/force-feedback back to the client.
  - **Low-Latency Input**: Raw relative mouse deltas (FPS mouselook), absolute mouse, hardware scancode keyboard (`SendInput`), and multi-touch (`InjectTouchInput`).

---

## Workspace Structure

```text
Oxide-play/
├── crates/
│   ├── oxide-protocol/   # Wire protocol, QUIC framing, auth schemas, FEC chunking
│   ├── oxide-host/       # Windows gaming host (DXGI, MF encoder, ViGEmBus, input)
│   └── oxide-client/     # Cross-platform Rust desktop client (Linux / Windows / macOS)
├── docs/
│   └── PROTOCOL.md       # Single-port QUIC gaming protocol specification
└── .github/workflows/    # CI for Linux & Windows MSVC builds
```

---

## License

Licensed under the **GNU General Public License v3.0 (GPL-3.0)** — see [LICENSE](LICENSE).
