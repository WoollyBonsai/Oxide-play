//! Oxide-play cross-platform client (interactive `--play` window, LAN discovery & CLI probe).

mod audio;
mod decoder;
mod input_map;
mod player;

use clap::Parser;
use oxide_protocol::{
    bind_client_endpoint, decode_audio_datagram, decode_discovery_msg, encode_discovery_msg,
    encode_input_datagram, parse_fingerprint_hex, read_control_msg, write_control_msg,
    ControlMessage, DatagramKind, DiscoveryMessage, FrameReassembler, GamepadKind, InputDatagram,
    VideoCodec, DEFAULT_DISCOVERY_PORT, DEFAULT_PORT, PROTOCOL_VERSION,
};
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tracing::info;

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

    /// Expected SHA-256 TLS certificate fingerprint from host output (recommended).
    #[arg(long)]
    fingerprint: Option<String>,

    /// Allow connecting without verifying the host TLS fingerprint (TOFU/dev only).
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

    /// Seconds to receive and verify incoming video/audio frames in headless CLI mode (0 to skip).
    #[arg(long, default_value_t = 1)]
    stream_seconds: u64,

    /// Optional path to write raw reassembled Annex-B H.264 frames in CLI mode.
    #[arg(long)]
    dump_h264: Option<PathBuf>,

    /// Plug in a virtual Xbox 360 gamepad and send test stick/button pulses in CLI mode.
    #[arg(long)]
    test_gamepad: bool,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let args = Args::parse();

    if args.discover {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        return rt.block_on(run_discovery(args.discover_target));
    }

    anyhow::ensure!(
        !args.user.is_empty() && !args.password.is_empty(),
        "--user and --password are required when connecting to a host (or use --discover)"
    );

    let expected_fp = match (&args.fingerprint, args.insecure_tofu) {
        (Some(hex), _) => Some(parse_fingerprint_hex(hex)?),
        (None, true) => None,
        (None, false) => {
            anyhow::bail!(
                "pass --fingerprint <SHA256> from oxide-host output (or --insecure-tofu for dev testing)"
            );
        }
    };

    if args.play {
        return player::run_live_player(
            args.host,
            args.port,
            expected_fp,
            args.user,
            args.password,
            args.lock_mouse,
            !args.no_audio,
        );
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(run_cli_probe(args, expected_fp))
}

async fn run_discovery(target: SocketAddr) -> anyhow::Result<()> {
    let socket = UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], 0))).await?;
    socket.set_broadcast(true)?;
    let probe = encode_discovery_msg(&DiscoveryMessage::Probe)?;
    socket.send_to(&probe, target).await?;

    println!("Scanning for Oxide-play hosts via {target} ...");
    let mut found = 0usize;
    let mut buf = [0u8; 1024];
    let deadline = Instant::now() + Duration::from_secs(2);

    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(remaining, socket.recv_from(&mut buf)).await {
            Ok(Ok((len, peer))) => {
                if let Ok(DiscoveryMessage::Beacon(beacon)) = decode_discovery_msg(&buf[..len]) {
                    found += 1;
                    println!(
                        "  [{found}] {} -> {}:{} ({}, {} fps) | fingerprint={}",
                        beacon.host_name,
                        peer.ip(),
                        beacon.game_port,
                        beacon.backend,
                        beacon.target_fps,
                        beacon.fingerprint_hex
                    );
                }
            }
            Ok(Err(_)) | Err(_) => break,
        }
    }

    if found == 0 {
        println!("No hosts responded within 2s.");
    }
    Ok(())
}

pub(crate) async fn connect_quic(
    host: &str,
    port: u16,
    expected_fp: Option<[u8; 32]>,
) -> anyhow::Result<(quinn::Endpoint, quinn::Connection)> {
    let target_addr: SocketAddr = tokio::net::lookup_host((host, port))
        .await?
        .next()
        .ok_or_else(|| anyhow::anyhow!("could not resolve {host}:{port}"))?;

    let local_bind = if target_addr.is_ipv6() {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
    };

    let endpoint = bind_client_endpoint(local_bind, expected_fp)?;
    info!(%target_addr, "connecting over single-port QUIC");
    let conn = endpoint.connect(target_addr, "localhost")?.await?;
    Ok((endpoint, conn))
}

async fn run_cli_probe(args: Args, expected_fp: Option<[u8; 32]>) -> anyhow::Result<()> {
    let (endpoint, conn) = connect_quic(&args.host, args.port, expected_fp).await?;
    let (mut send, mut recv) = conn.open_bi().await?;

    write_control_msg(
        &mut send,
        &ControlMessage::ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "oxide-client-cli".into(),
            supported_codecs: vec![VideoCodec::H264, VideoCodec::Hevc],
            preferred_width: 1920,
            preferred_height: 1080,
            preferred_fps: 60,
        },
    )
    .await?;

    let _challenge = match read_control_msg(&mut recv).await? {
        ControlMessage::AuthChallenge { nonce } => nonce,
        other => anyhow::bail!("expected AuthChallenge, got {other:?}"),
    };

    write_control_msg(
        &mut send,
        &ControlMessage::AuthResponse {
            username: args.user,
            password: args.password,
        },
    )
    .await?;

    match read_control_msg(&mut recv).await? {
        ControlMessage::SessionAccept {
            session_id,
            codec,
            width,
            height,
            fps,
        } => {
            println!(
                "Authenticated! session_id={session_id} codec={codec:?} {width}x{height}@{fps}Hz"
            );
        }
        ControlMessage::SessionReject { reason } => {
            anyhow::bail!("host rejected session: {reason}");
        }
        other => anyhow::bail!("unexpected response: {other:?}"),
    }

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
