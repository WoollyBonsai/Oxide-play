//! Oxide-play cross-platform client CLI (Phase 1 QUIC handshake & latency probe).

use clap::Parser;
use oxide_protocol::{
    bind_client_endpoint, encode_input_datagram, parse_fingerprint_hex, read_control_msg,
    write_control_msg, ControlMessage, InputDatagram, VideoCodec, DEFAULT_PORT, PROTOCOL_VERSION,
};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Instant;
use tracing::info;

#[derive(Debug, Parser)]
#[command(name = "oxide-client", about = "Oxide-play remote gaming client")]
struct Args {
    /// Target host IP or hostname.
    #[arg(long, default_value = "127.0.0.1")]
    host: String,

    /// Target host UDP port.
    #[arg(long, default_value_t = DEFAULT_PORT)]
    port: u16,

    /// Custom username configured on oxide-host.
    #[arg(long)]
    user: String,

    /// Custom password configured on oxide-host.
    #[arg(long)]
    password: String,

    /// Expected SHA-256 TLS certificate fingerprint from host output (recommended).
    #[arg(long)]
    fingerprint: Option<String>,

    /// Allow connecting without verifying the host TLS fingerprint (TOFU/dev only).
    #[arg(long)]
    insecure_tofu: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let args = Args::parse();

    let expected_fp = match (&args.fingerprint, args.insecure_tofu) {
        (Some(hex), _) => Some(parse_fingerprint_hex(hex)?),
        (None, true) => None,
        (None, false) => {
            anyhow::bail!(
                "pass --fingerprint <SHA256> from oxide-host output (or --insecure-tofu for dev testing)"
            );
        }
    };

    let target_addr: SocketAddr = tokio::net::lookup_host((args.host.as_str(), args.port))
        .await?
        .next()
        .ok_or_else(|| anyhow::anyhow!("could not resolve {}:{}", args.host, args.port))?;

    let local_bind = if target_addr.is_ipv6() {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
    };

    let endpoint = bind_client_endpoint(local_bind, expected_fp)?;
    info!(%target_addr, "connecting over single-port QUIC");
    let conn = endpoint.connect(target_addr, "localhost")?.await?;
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

    // Measure round-trip latency and test sending an unreliable input datagram.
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
    println!("Input datagram sent cleanly.");

    conn.close(0u32.into(), b"bye");
    endpoint.wait_idle().await;
    Ok(())
}
