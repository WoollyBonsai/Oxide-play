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
  - **Hardware Video Encoding**: D3D11 GPU color conversion + Media Foundation H.264/HEVC (NVENC, AMD AMF, Intel QuickSync) with zero B-frames & CPU fallback.
  - **Low-Latency Audio**: WASAPI loopback capture → 48 kHz stereo IMA-ADPCM datagrams → `cpal` playback.
  - **LAN / Subnet Discovery**: Built-in UDP beacon (`--discover` / `--broadcast <SUBNET:PORT>`).
  - **Virtual Gamepad Emulation**: Xbox 360 & DualShock 4 emulation via ViGEmBus, including rumble/force-feedback back to the client.
  - **Low-Latency Input**: Raw relative mouse deltas (`F8` FPS lock), absolute mouse, hardware scancode keyboard (`SendInput`), and multi-touch (`InjectTouchInput`).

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

## Quick Test on a Fresh Windows PC (Prebuilt `bin/` — No Dev Tools Required)

The `bin/` folder contains standalone 64-bit Windows binaries (`oxide-host.exe` and `oxide-client.exe`) compiled with zero external runtime DLL dependencies.

### Windows Dependencies
- **Windows 10 / Windows 11 (64-bit)** (no Rust, Visual Studio, or C++ redistributable needed).
- **Virtual Gamepads (`--test-gamepad`)**: Install the [Nefarius ViGEmBus driver](https://github.com/nefarius/ViGEmBus/releases) on the Windows host. *(Screen capture, H.264 encoding, mouse, and keyboard work without ViGEmBus.)*
- **Optional Video Playback**: [VLC](https://www.videolan.org/) or `ffplay` (FFmpeg) to play back `test_capture.h264`.

### Live Interactive Windowed Player (`--play`)
Discover hosts on your LAN (`oxide-client --discover` or `--discover-target 192.168.122.255:48011`), then launch the live player from Linux or Windows:
```bash
cargo run --release -p oxide-client -- \
  --host <WINDOWS_IP> --port 48010 \
  --user woolly --password oxide123 \
  --insecure-tofu --play
```
- **`F8`**: Toggle **FPS Relative Mouse Lock** vs normal desktop cursor.
- **`F9`**: Request instant keyframe (`RequestIdr`).
- **`F11`**: Toggle borderless fullscreen.
- Any plugged-in physical gamepad (`gilrs`) is automatically mapped to a virtual Xbox 360 controller on Windows (with rumble feedback).

### One-Click Localhost Test (Single Windows PC)
1. Clone or download ZIP of `https://github.com/WoollyBonsai/Oxide-play`.
2. Open `bin\` and double-click **`5_all_in_one_localhost_test.bat`**.
3. It sets up user `woolly`/`oxide123`, runs `oxide-host.exe` on `127.0.0.1:48010`, connects `oxide-client.exe` for 4 seconds with `--test-gamepad`, dumps `test_capture.h264`, and prints the full host + client logs.

*(See [bin/TESTING_WINDOWS.txt](bin/TESTING_WINDOWS.txt) for manual 2-window / LAN firewall setup.)*

---

## Building from Source on Windows (Optional)

On your **Windows 11/10 gaming PC** (if Rust is installed):
```powershell
git clone https://github.com/WoollyBonsai/Oxide-play.git
cd Oxide-play
cargo build --release -p oxide-host
.\target\release\oxide-host.exe --list-interfaces
.\target\release\oxide-host.exe --add-user woolly --password oxide123
$env:RUST_LOG="info"
.\target\release\oxide-host.exe --bind-ip 0.0.0.0 --port 48010
```

---

## License

Licensed under the **GNU General Public License v3.0 (GPL-3.0)** — see [LICENSE](LICENSE).
