# Oxide-play

**Oxide-play** is a Cloud gaming / Remote gaming host and client built in **Rust**, designed to bring ultra-low-latency remote play, flexible networking, custom authentication, and virtual gamepad emulation to **Windows 11 Home & Pro** (and cross-platform clients) over a **single-port QUIC gaming protocol**.

> **Status:** Active MVP — Single-port QUIC remote gaming host, desktop client (Linux / Windows / macOS), and full Android client (`android/`): GPU rendering & hardware decode (`MediaCodec` / `gpu-video` / DXVA), SCRAM-Argon2id zero-fingerprint mutual auth, WASAPI/ADPCM audio, ViGEmBus Xbox 360 & DS4 controllers, Precision Trackpad + Windows multi-touch + Windows Ink stylus gestures, live GPU resolution scaling, and clipboard sync.

---

## Why Oxide-play?

- **No Edition Lock-In**: Brings full remote host capabilities to Windows 11 Home and Pro without modifying system binaries.
- **Single-Port QUIC Transport**: Multiplexes reliable control/auth streams and unreliable zero-head-of-line-blocking datagrams (video slices, audio frames, 1000Hz input) over **one configurable UDP port**.
- **Full Network Flexibility**: Bind to any network adapter, LAN IP, VPN (Tailscale/ZeroTier), or `0.0.0.0` with custom port selection and optional LAN discovery.
- **Custom Authentication**: Independent Argon2id-hashed credentials and pairing — no Microsoft Account / Windows Hello / NLA lock-in.
- **Graphical Host Control Panel & Client Launcher (`--ui`)**: Double-clicking `oxide-host.exe` or `oxide-client.exe` (or passing `--ui`) launches a lightweight native Rust (`egui` + `wgpu`) UI. First-time launch on the host prompts you to create a username & password, and clients connect directly with just IP + username + password (no fingerprint copy-pasting needed).
- **Zero-Copy-Paste Channel-Bound Mutual Auth**: Inside the TLS 1.3 tunnel, clients authenticate with **SCRAM-Argon2id bound to the server's TLS certificate fingerprint** (`server_proof` + `client_proof`). Neither the raw password nor recoverable proof key ever leaves the client, active MITM proxies fail authentication cleanly, and verified hosts auto-pin into `known_hosts.toml` (with per-IP brute-force backoff on the host).
- **Gaming-First Pipeline**:
  - **Zero-Copy Screen Capture**: DXGI Desktop Duplication (`IDXGIOutputDuplication`).
  - **Hardware Video Encoding & Decoding**: D3D11 GPU color conversion + Media Foundation H.264/HEVC (NVENC, AMD AMF, Intel QuickSync) with adaptive/live bitrate (`F6`/`F7`) & software fallback; client uses `wgpu` WGSL YUV/NV12 GPU shaders with aspect-ratio letterboxing and hardware decode (`gpu-video` Vulkan Video/VideoToolbox + Windows Media Foundation DXVA) with `OpenH264` fallback (`--decoder auto|hw|sw`).
  - **Low-Latency Audio**: WASAPI loopback capture → 48 kHz stereo IMA-ADPCM datagrams → `cpal` playback.
  - **LAN / Subnet Discovery**: Built-in UDP beacon (`--discover` / `--broadcast <SUBNET:PORT>`).
  - **Virtual Gamepad Emulation**: Xbox 360 & DualShock 4 emulation via ViGEmBus, including rumble/force-feedback back to the client.
  - **Low-Latency Input & Sync**: Raw relative mouse deltas (`F8` FPS lock), letterbox-accurate absolute mouse + side buttons (`Back`/`Forward`), hardware scancodes (`SendInput`), multi-touch (`InjectTouchInput`), automatic held-key release on focus loss/disconnect, and bidirectional clipboard text sync.

---

## Workspace Structure

```text
Oxide-play/
├── crates/
│   ├── oxide-protocol/     # Wire protocol, QUIC framing, auth schemas, FEC chunking
│   ├── oxide-host/         # Windows gaming host (DXGI, MF GPU scaling & encoder, ViGEmBus, Touch/Ink)
│   ├── oxide-client/       # Cross-platform Rust desktop client (Linux / Windows / macOS)
│   └── oxide-android-core/ # Rust JNI QUIC/SCRAM/ADPCM/input core for Android
├── android/                # Jetpack Compose Android client (MediaCodec, Xbox 360 overlay, Trackpad, Ink)
├── scripts/                # Build helpers (e.g., build_android_jni.sh)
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

### Graphical Launcher & Control Panel (Recommended)
- **Windows Host**: Double-click `bin\oxide-host.exe` (or run `cargo run --release -p oxide-host -- --ui`). On first launch, create your host username & password, pick adapter/FPS/bitrate, and click **Start Host**.
- **Client (Windows / Linux)**: Double-click `bin\oxide-client.exe` (or run `cargo run --release -p oxide-client -- --ui`) to scan LAN hosts, enter your username & password (no fingerprint copy-pasting needed!), configure HW/SW decoding & codec (`H.264` / `HEVC`), and click **Connect & Play**.

### Live Interactive Windowed Player (`--play`)
Discover hosts on your LAN (`oxide-client --discover` or `--discover-target 192.168.122.255:48011`), then launch the live player from Linux or Windows:
```bash
cargo run --release -p oxide-client -- \
  --host <WINDOWS_IP> --port 48010 \
  --user woolly --play
```
*(Omitting `--password` prompts securely without echo; authentication uses TLS 1.3 + channel-bound SCRAM-Argon2id automatically with zero fingerprint prompts.)*
- **`F6` / `F7`**: Decrease / increase target encoder bitrate (`-5 / +5 Mbps`).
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

## Android Client (`android/`)

- **Connection Manager**: Saved remote/LAN hosts (`+` Add, Edit, Delete, `Scan LAN` auto-fill) with encrypted credential storage and smart aspect-matched resolution recommendations.
- **Fullscreen Hardware Streaming**: `MediaCodec` H.264/HEVC straight to `SurfaceView` + 48 kHz low-latency `AudioTrack` in sticky immersive fullscreen.
- **Collapsible Floating Toolbar**: Switch between **Emulated Precision Trackpad** (tap, double-tap drag, 2-finger right-click/scroll/pinch, 3-finger & 4-finger Windows gestures), **Touch + Windows Ink Stylus**, toggle the **Virtual Xbox 360 Controller** overlay (with rumble) or **Live Keyboard + Quick Strip**, adjust **Display Fit / Fill / Stretch**, or live-scale host resolution (`100%` / `75%` / `50%` / Custom) to save battery.

```bash
./scripts/build_android_jni.sh
cd android && ./gradlew assembleDebug testDebugUnitTest
```

---

## License

Licensed under the **GNU General Public License v3.0 (GPL-3.0)** — see [LICENSE](LICENSE).
