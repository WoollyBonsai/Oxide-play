//! Oxide-play cross-platform client (interactive `--play` window, LAN discovery & CLI probe).

mod audio;
mod decoder;
mod gpu_renderer;
mod input_map;
mod known_hosts;
mod player;
mod ui;
mod warp;
mod warp_socks;
#[cfg(windows)]
mod windows_decoder;

use clap::{Parser, ValueEnum};
use decoder::DecoderPreference;
use known_hosts::{build_strict_pin_policy, KnownHosts};
use oxide_protocol::{
    bind_client_endpoint_observed, bind_client_endpoint_with_socket, compute_scram_client_proof,
    decode_audio_datagram, decode_discovery_msg, encode_discovery_msg, encode_input_datagram,
    parse_fingerprint_hex, read_control_msg, verify_server_proof, write_control_msg,
    ControlMessage, DatagramKind, DiscoveryMessage, FrameReassembler, GamepadKind, InputDatagram,
    VideoCodec, DEFAULT_DISCOVERY_PORT, DEFAULT_PORT, PROTOCOL_VERSION,
};
use std::io::{IsTerminal, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tracing::info;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
pub(crate) enum CodecPreference {
    #[default]
    Auto,
    H264,
    Hevc,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum TrustMode {
    AutoTofu,
    StrictPin,
    Pinned([u8; 32]),
    InsecureTofu,
}

#[derive(Debug, Parser)]
#[command(name = "oxide-client", about = "Oxide-play remote gaming client")]
struct Args {
    /// Discover Oxide-play hosts on the local network or subnet broadcast address and exit.
    #[arg(long)]
    discover: bool,

    /// Broadcast/subnet target for --discover (default 255.255.255.255:48011).
    #[arg(long, default_value_t = SocketAddr::from(([255, 255, 255, 255], DEFAULT_DISCOVERY_PORT)))]
    discover_target: SocketAddr,

    /// Target host IP or hostname.
    #[arg(long, default_value = "127.0.0.1")]
    host: String,

    /// Target host UDP port.
    #[arg(long, default_value_t = DEFAULT_PORT)]
    port: u16,

    /// Custom username configured on oxide-host.
    #[arg(long, default_value = "")]
    user: String,

    /// Custom password configured on oxide-host.
    #[arg(long, default_value = "")]
    password: String,

    /// Expected SHA-256 TLS certificate fingerprint (optional; automatic channel-bound auth is used by default).
    #[arg(long)]
    fingerprint: Option<String>,

    /// Enforce strict pinning against known_hosts.toml even before password auth.
    #[arg(long)]
    strict_pin: bool,

    /// Legacy compatibility flag (automatic TOFU pinning is now enabled by default).
    #[arg(long)]
    trust: bool,

    /// Skip certificate pinning check before auth (SCRAM mutual password auth still protects the session).
    #[arg(long)]
    insecure_tofu: bool,

    /// Launch interactive live windowed player (H.264 decode + audio + mouse/keyboard/gamepad).
    #[arg(long)]
    play: bool,

    /// Start --play with cursor locked in FPS relative mouse mode (toggle anytime with F8).
    #[arg(long)]
    lock_mouse: bool,

    /// Disable audio playback in --play mode.
    #[arg(long)]
    no_audio: bool,

    /// Video decoder backend in --play mode (`auto`, `hw`, or `sw`).
    #[arg(long, value_enum, default_value_t = DecoderPreference::Auto)]
    decoder: DecoderPreference,

    /// Preferred video codec in --play mode (`auto`, `h264`, or `hevc`).
    #[arg(long, value_enum, default_value_t = CodecPreference::Auto)]
    codec: CodecPreference,

    /// Seconds to receive and verify incoming video/audio frames in headless CLI mode (0 to skip).
    #[arg(long, default_value_t = 1)]
    stream_seconds: u64,

    /// Optional path to write raw reassembled Annex-B H.264 frames in CLI mode.
    #[arg(long)]
    dump_h264: Option<PathBuf>,

    /// Plug in a virtual Xbox 360 gamepad and send test stick/button pulses in CLI mode.
    #[arg(long)]
    test_gamepad: bool,

    /// Launch the graphical Client Launcher UI (auto-enabled when launched with no arguments).
    #[arg(long)]
    ui: bool,

    /// Connect through the built-in Cloudflare 1.1.1.1 WARP tunnel.
    #[arg(long)]
    warp: bool,

    /// Prefer WARP MASQUE QUIC (HTTP/3) instead of firewall-safe HTTP/2 over TCP/443.
    #[arg(long)]
    warp_quic: bool,

    /// Route QUIC UDP traffic through an existing SOCKS5 UDP relay (e.g., 127.0.0.1:1080).
    #[arg(long)]
    socks5: Option<SocketAddr>,

    /// Requested stream resolution preset (`native`, `540p`, `720p`, `900p`, `1080p`, `1440p`, `4k`) or `WIDTHxHEIGHT`.
    #[arg(long)]
    resolution: Option<String>,

    /// Explicit requested stream width (`0` = host native, overrides --resolution).
    #[arg(long, default_value_t = 0)]
    width: u32,

    /// Explicit requested stream height (`0` = host native, overrides --resolution).
    #[arg(long, default_value_t = 0)]
    height: u32,

    /// Preferred stream FPS (`15..=240`).
    #[arg(long, default_value_t = 60)]
    fps: u32,
}

pub(crate) fn parse_resolution_spec(spec: &str) -> anyhow::Result<(u32, u32)> {
    let norm = spec.trim().to_ascii_lowercase();
    match norm.as_str() {
        "native" | "auto" | "host" | "0" | "0x0" => Ok((0, 0)),
        "540p" => Ok((960, 540)),
        "720p" => Ok((1280, 720)),
        "900p" => Ok((1600, 900)),
        "1080p" => Ok((1920, 1080)),
        "1440p" => Ok((2560, 1440)),
        "4k" | "2160p" => Ok((3840, 2160)),
        _ => {
            let (w_str, h_str) = norm
                .split_once('x')
                .ok_or_else(|| anyhow::anyhow!("invalid --resolution '{spec}' (expected native, 720p, 1080p, 1440p, 4k, or WIDTHxHEIGHT)"))?;
            let w: u32 = w_str
                .trim()
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid width in --resolution '{spec}'"))?;
            let h: u32 = h_str
                .trim()
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid height in --resolution '{spec}'"))?;
            anyhow::ensure!(
                (w == 0 && h == 0) || (w >= 320 && h >= 240),
                "resolution '{spec}' too small (use 0x0 for native or at least 320x240)"
            );
            Ok((w & !1, h & !1))
        }
    }
}

fn resolve_requested_stream_mode(args: &Args) -> anyhow::Result<(u32, u32, u32)> {
    let (mut w, mut h) = match &args.resolution {
        Some(spec) => parse_resolution_spec(spec)?,
        None => (0, 0),
    };
    if args.width > 0 || args.height > 0 {
        anyhow::ensure!(
            args.width >= 320 && args.height >= 240,
            "both --width (>=320) and --height (>=240) must be specified when overriding resolution"
        );
        w = args.width & !1;
        h = args.height & !1;
    }
    let fps = args.fps.clamp(15, 240);
    Ok((w, h, fps))
}

fn resolve_credentials(user: String, password: String) -> anyhow::Result<(String, String)> {
    let username = if user.is_empty() {
        anyhow::ensure!(
            std::io::stdin().is_terminal(),
            "--user is required in non-interactive mode"
        );
        print!("Username: ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        line.trim().to_string()
    } else {
        user
    };
    anyhow::ensure!(!username.is_empty(), "username cannot be empty");

    let env_password = std::env::var("OXIDE_PASSWORD").ok().filter(|p| !p.is_empty());
    if env_password.is_some() {
        std::env::remove_var("OXIDE_PASSWORD");
    }

    let pwd = if !password.is_empty() {
        password
    } else if let Some(env_pwd) = env_password {
        env_pwd
    } else {
        anyhow::ensure!(
            std::io::stdin().is_terminal(),
            "--password is required in non-interactive mode"
        );
        rpassword::prompt_password(format!("Password for {username}: "))?
    };
    anyhow::ensure!(!pwd.is_empty(), "password cannot be empty");
    Ok((username, pwd))
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let no_args = std::env::args_os().len() == 1;
    let args = Args::parse();

    if args.ui || (no_args && !args.discover) {
        return ui::run_client_ui();
    }

    if args.discover {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        return rt.block_on(run_discovery(args.discover_target));
    }

    let _ = args.trust;
    let trust_mode = match (&args.fingerprint, args.insecure_tofu, args.strict_pin) {
        (Some(hex), _, _) => TrustMode::Pinned(parse_fingerprint_hex(hex)?),
        (None, true, _) => TrustMode::InsecureTofu,
        (None, false, true) => TrustMode::StrictPin,
        (None, false, false) => TrustMode::AutoTofu,
    };

    let (username, password) = resolve_credentials(args.user.clone(), args.password.clone())?;
    let (req_w, req_h, req_fps) = resolve_requested_stream_mode(&args)?;

    let mut started_warp = false;
    let socks5_proxy = if let Some(addr) = args.socks5 {
        Some(addr)
    } else if args.warp {
        let addr = warp::global_warp().start(!args.warp_quic)?;
        started_warp = true;
        Some(addr)
    } else {
        None
    };

    let outcome = if args.play {
        player::run_live_player(
            args.host,
            args.port,
            trust_mode,
            username,
            password,
            args.lock_mouse,
            !args.no_audio,
            args.decoder,
            args.codec,
            socks5_proxy,
            req_w,
            req_h,
            req_fps,
        )
    } else {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        rt.block_on(run_cli_probe(
            args,
            username,
            password,
            trust_mode,
            socks5_proxy,
            req_w,
            req_h,
            req_fps,
        ))
    };

    if started_warp {
        warp::global_warp().stop();
    }
    outcome
}

pub(crate) async fn discover_hosts(
    target: SocketAddr,
) -> anyhow::Result<Vec<(SocketAddr, oxide_protocol::DiscoveryBeacon)>> {
    let socket = UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], 0))).await?;
    socket.set_broadcast(true)?;
    let probe = encode_discovery_msg(&DiscoveryMessage::Probe)?;
    socket.send_to(&probe, target).await?;

    let mut found = Vec::new();
    let mut buf = [0u8; 1024];
    let deadline = Instant::now() + Duration::from_secs(2);

    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remaining, socket.recv_from(&mut buf)).await {
            Ok(Ok((len, peer))) => {
                if let Ok(DiscoveryMessage::Beacon(beacon)) = decode_discovery_msg(&buf[..len]) {
                    if !found.iter().any(|(p, b): &(SocketAddr, oxide_protocol::DiscoveryBeacon)| {
                        p.ip() == peer.ip() && b.game_port == beacon.game_port
                    }) {
                        found.push((peer, beacon));
                    }
                }
            }
            Ok(Err(_)) | Err(_) => break,
        }
    }
    Ok(found)
}

async fn run_discovery(target: SocketAddr) -> anyhow::Result<()> {
    println!("Scanning for Oxide-play hosts via {target} ...");
    let hosts = discover_hosts(target).await?;
    for (idx, (peer, beacon)) in hosts.iter().enumerate() {
        println!(
            "  [{}] {} -> {}:{} ({}, {} fps) | fingerprint={}",
            idx + 1,
            beacon.host_name,
            peer.ip(),
            beacon.game_port,
            beacon.backend,
            beacon.target_fps,
            beacon.fingerprint_hex
        );
    }
    if hosts.is_empty() {
        println!("No hosts responded within 2s.");
    }
    Ok(())
}

pub(crate) async fn connect_quic(
    host: &str,
    port: u16,
    trust_mode: TrustMode,
    socks5_proxy: Option<SocketAddr>,
) -> anyhow::Result<(quinn::Endpoint, quinn::Connection, [u8; 32])> {
    let target_addr: SocketAddr = if let Some(proxy_addr) = socks5_proxy {
        let ip = warp_socks::resolve_host_via_socks5_dns(proxy_addr, host).await?;
        SocketAddr::new(ip, port)
    } else {
        tokio::net::lookup_host((host, port))
            .await?
            .next()
            .ok_or_else(|| anyhow::anyhow!("could not resolve {host}:{port}"))?
    };

    let (expected_fp, policy) = match trust_mode {
        TrustMode::AutoTofu | TrustMode::InsecureTofu => (None, None),
        TrustMode::Pinned(fp) => (Some(fp), None),
        TrustMode::StrictPin => (
            None,
            Some(build_strict_pin_policy(
                format!("{host}:{port}"),
                None,
                KnownHosts::default_path(),
            )),
        ),
    };

    let (endpoint, observed_fp) = if let Some(proxy_addr) = socks5_proxy {
        let sock = warp_socks::Socks5UdpSocket::connect(proxy_addr).await?;
        info!(%proxy_addr, %target_addr, "connecting over single-port QUIC via SOCKS5/WARP");
        bind_client_endpoint_with_socket(sock, expected_fp, policy)?
    } else {
        let local_bind = if target_addr.is_ipv6() {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
        } else {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
        };
        info!(%target_addr, "connecting over single-port QUIC");
        bind_client_endpoint_observed(local_bind, expected_fp, policy)?
    };
    let conn = endpoint.connect(target_addr, "localhost")?.await?;
    let peer_fp = observed_fp
        .lock()
        .unwrap()
        .ok_or_else(|| anyhow::anyhow!("missing TLS peer certificate fingerprint"))?;
    Ok((endpoint, conn, peer_fp))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn authenticate_session(
    send: &mut quinn::SendStream,
    recv: &mut quinn::RecvStream,
    host: &str,
    port: u16,
    trust_mode: TrustMode,
    peer_fp: &[u8; 32],
    client_name: &str,
    username: &str,
    password: &str,
    supported_codecs: Vec<VideoCodec>,
    preferred_width: u32,
    preferred_height: u32,
    preferred_fps: u32,
) -> anyhow::Result<(u64, VideoCodec, u32, u32, u32)> {
    write_control_msg(
        send,
        &ControlMessage::ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client_name: client_name.into(),
            username: username.into(),
            supported_codecs,
            preferred_width,
            preferred_height,
            preferred_fps,
        },
    )
    .await?;

    let (nonce, salt_b64, m_cost, t_cost, p_cost) = match read_control_msg(recv).await? {
        ControlMessage::AuthChallenge {
            nonce,
            salt_b64,
            m_cost,
            t_cost,
            p_cost,
        } => (nonce, salt_b64, m_cost, t_cost, p_cost),
        ControlMessage::SessionReject { reason } => {
            anyhow::bail!("host rejected session: {reason}");
        }
        other => anyhow::bail!("expected AuthChallenge, got {other:?}"),
    };

    let (client_proof, expected_srv_proof) = compute_scram_client_proof(
        password,
        username,
        &salt_b64,
        m_cost,
        t_cost,
        p_cost,
        &nonce,
        peer_fp,
    )?;

    write_control_msg(
        send,
        &ControlMessage::AuthResponse {
            username: username.into(),
            client_proof,
        },
    )
    .await?;

    match read_control_msg(recv).await? {
        ControlMessage::SessionAccept {
            session_id,
            codec,
            width,
            height,
            fps,
            server_proof,
        } => {
            anyhow::ensure!(
                verify_server_proof(&expected_srv_proof, &server_proof),
                "server failed mutual password authentication (possible MITM or key mismatch)"
            );
            if !matches!(trust_mode, TrustMode::InsecureTofu) {
                KnownHosts::pin_verified(&format!("{host}:{port}"), peer_fp);
            }
            Ok((session_id, codec, width, height, fps))
        }
        ControlMessage::SessionReject { reason } => {
            anyhow::bail!("host rejected session: {reason}");
        }
        other => anyhow::bail!("unexpected response: {other:?}"),
    }
}

async fn run_cli_probe(
    args: Args,
    username: String,
    password: String,
    trust_mode: TrustMode,
    socks5_proxy: Option<SocketAddr>,
    preferred_width: u32,
    preferred_height: u32,
    preferred_fps: u32,
) -> anyhow::Result<()> {
    let (endpoint, conn, peer_fp) =
        connect_quic(&args.host, args.port, trust_mode, socks5_proxy).await?;
    let (mut send, mut recv) = conn.open_bi().await?;

    let (session_id, codec, width, height, fps) = authenticate_session(
        &mut send,
        &mut recv,
        &args.host,
        args.port,
        trust_mode,
        &peer_fp,
        "oxide-client-cli",
        &username,
        &password,
        vec![VideoCodec::H264, VideoCodec::Hevc],
        preferred_width,
        preferred_height,
        preferred_fps,
    )
    .await?;
    println!("Authenticated! session_id={session_id} codec={codec:?} {width}x{height}@{fps}Hz");

    let started = Instant::now();
    write_control_msg(&mut send, &ControlMessage::Ping(1)).await?;
    if let ControlMessage::Pong(1) = read_control_msg(&mut recv).await? {
        let rtt_ms = started.elapsed().as_secs_f64() * 1000.0;
        println!("QUIC control RTT: {rtt_ms:.2} ms");
    }

    let probe = encode_input_datagram(&InputDatagram::MouseRelative {
        seq: 1,
        dx: 0,
        dy: 0,
        wheel_x: 0,
        wheel_y: 0,
        buttons_mask: 0,
    })?;
    conn.send_datagram(probe)?;

    if args.test_gamepad {
        write_control_msg(
            &mut send,
            &ControlMessage::GamepadConnect {
                slot: 0,
                kind: GamepadKind::Xbox360,
            },
        )
        .await?;
        println!("Requested virtual Xbox 360 gamepad connect on slot 0");
    }

    if args.stream_seconds > 0 {
        let mut h264_file = match &args.dump_h264 {
            Some(path) => Some(std::fs::File::create(path)?),
            None => None,
        };

        write_control_msg(&mut send, &ControlMessage::RequestIdr).await?;
        let mut reassembler = FrameReassembler::default();
        let mut frames = 0u64;
        let mut audio_packets = 0u64;
        let mut keyframes = 0u64;
        let mut bytes_total = 0u64;
        let mut fec_recovered = 0usize;
        let mut gp_seq = 1u32;
        let mut last_gp_sent = Instant::now() - Duration::from_millis(100);
        let stream_start = Instant::now();
        let deadline = stream_start + Duration::from_secs(args.stream_seconds);

        while Instant::now() < deadline {
            if args.test_gamepad && last_gp_sent.elapsed() >= Duration::from_millis(100) {
                last_gp_sent = Instant::now();
                let active = (gp_seq % 2) == 1;
                let gp_pkt = encode_input_datagram(&InputDatagram::GamepadState {
                    seq: gp_seq,
                    slot: 0,
                    buttons: if active { 0x1000 } else { 0 },
                    left_x: if active { 16000 } else { 0 },
                    left_y: 0,
                    right_x: 0,
                    right_y: 0,
                    left_trigger: if active { 200 } else { 0 },
                    right_trigger: 0,
                })?;
                let _ = conn.send_datagram(gp_pkt);
                gp_seq += 1;
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(remaining, conn.read_datagram()).await {
                Ok(Ok(raw)) => {
                    if raw.first().copied() == Some(DatagramKind::AudioFrame as u8) {
                        if decode_audio_datagram(&raw).is_ok() {
                            audio_packets += 1;
                        }
                        continue;
                    }
                    if let Ok(Some(frame)) = reassembler.push_datagram(&raw) {
                        frames += 1;
                        if frame.is_keyframe {
                            keyframes += 1;
                        }
                        bytes_total += frame.data.len() as u64;
                        fec_recovered += frame.recovered_shards;
                        if let Some(f) = h264_file.as_mut() {
                            f.write_all(&frame.data)?;
                        }
                    }
                }
                Ok(Err(_)) => break,
                Err(_) => break,
            }
        }

        let elapsed = stream_start.elapsed().as_secs_f64().max(0.001);
        let fps = frames as f64 / elapsed;
        let mbps = (bytes_total as f64 * 8.0) / (elapsed * 1_000_000.0);
        println!(
            "Streamed {frames} video frames ({keyframes} keyframes, {fps:.1} fps, {mbps:.2} Mbps, {fec_recovered} FEC recoveries) + {audio_packets} audio packets"
        );
        if let Some(path) = &args.dump_h264 {
            println!("Saved H.264 stream to {}", path.display());
        }
    }

    if args.test_gamepad {
        let _ = write_control_msg(&mut send, &ControlMessage::GamepadDisconnect { slot: 0 }).await;
    }

    conn.close(0u32.into(), b"bye");
    endpoint.wait_idle().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_resolution_spec;

    #[test]
    fn parses_resolution_presets_and_custom_dimensions() {
        assert_eq!(parse_resolution_spec("native").unwrap(), (0, 0));
        assert_eq!(parse_resolution_spec("720p").unwrap(), (1280, 720));
        assert_eq!(parse_resolution_spec("1080p").unwrap(), (1920, 1080));
        assert_eq!(parse_resolution_spec("1440p").unwrap(), (2560, 1440));
        assert_eq!(parse_resolution_spec("4K").unwrap(), (3840, 2160));
        assert_eq!(parse_resolution_spec("1366x768").unwrap(), (1366, 768));
        assert_eq!(parse_resolution_spec("1365x767").unwrap(), (1364, 766));
        assert!(parse_resolution_spec("100x100").is_err());
        assert!(parse_resolution_spec("bad").is_err());
    }
}
