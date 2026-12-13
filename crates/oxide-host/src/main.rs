//! Oxide-play Windows Host CLI entrypoint.

mod config;
mod discovery;
mod input_state;
mod platform;
mod server;
mod ui;

use clap::Parser;
use config::{list_network_interfaces, resolve_interface_ip, HostConfig};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(name = "oxide-host", about = "Oxide-play low-latency gaming host")]
struct Args {
    /// Path to TOML configuration and Argon2id user store.
    #[arg(long, default_value = "oxide-host.toml")]
    config: PathBuf,

    /// List available network interfaces and IP addresses, then exit.
    #[arg(long)]
    list_interfaces: bool,

    /// Network interface name to bind (e.g., Ethernet, Wi-Fi, tailscale0).
    #[arg(long)]
    interface: Option<String>,

    /// Explicit IP address to bind (overrides config bind_ip).
    #[arg(long)]
    bind_ip: Option<IpAddr>,

    /// UDP port to listen on (overrides config port).
    #[arg(long)]
    port: Option<u16>,

    /// Add or update a custom user in the host config and exit.
    #[arg(long)]
    add_user: Option<String>,

    /// Password for --add-user.
    #[arg(long)]
    password: Option<String>,

    /// Display monitor index to capture on Windows (default 0).
    #[arg(long)]
    display: Option<u32>,

    /// Target capture FPS (overrides config target_fps).
    #[arg(long)]
    fps: Option<u32>,

    /// Target video bitrate in kbps (overrides config max_bitrate_kbps).
    #[arg(long)]
    bitrate_kbps: Option<u32>,

    /// Stream synthetic test pattern frames instead of DXGI desktop capture.
    #[arg(long)]
    test_pattern: bool,

    /// Disable WASAPI system audio streaming.
    #[arg(long)]
    no_audio: bool,

    /// Stream a synthetic 440Hz test audio tone instead of WASAPI loopback.
    #[arg(long)]
    test_audio: bool,

    /// UDP discovery responder port (default 48011).
    #[arg(long)]
    discovery_port: Option<u16>,

    /// Optional subnet broadcast destination for periodic beacons (e.g. 192.168.122.255:48011).
    #[arg(long)]
    broadcast: Option<SocketAddr>,

    /// Disable LAN discovery responder.
    #[arg(long)]
    no_discovery: bool,

    /// Regenerate the host TLS certificate & SHA-256 fingerprint and exit or run.
    #[arg(long)]
    regen_cert: bool,

    /// Launch the graphical Host Control Panel UI (auto-enabled when launched with no arguments).
    #[arg(long)]
    ui: bool,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let no_args = std::env::args_os().len() == 1;
    let args = Args::parse();

    if args.list_interfaces {
        return list_network_interfaces();
    }

    let mut cfg = HostConfig::load_or_default(&args.config)?;

    if (args.ui || no_args) && args.add_user.is_none() {
        return ui::run_host_ui(cfg, args.config);
    }

    if let Some(username) = args.add_user {
        let password = args
            .password
            .ok_or_else(|| anyhow::anyhow!("--password is required when using --add-user"))?;
        cfg.users.set_user(&username, &password)?;
        cfg.save(&args.config)?;
        println!(
            "Saved Argon2id credentials for user '{username}' in {}",
            args.config.display()
        );
        return Ok(());
    }

    if let Some(iface) = args.interface {
        cfg.bind_ip = resolve_interface_ip(&iface, false)?;
    }
    if let Some(ip) = args.bind_ip {
        cfg.bind_ip = ip;
    }
    if let Some(port) = args.port {
        cfg.port = port;
    }
    if let Some(display) = args.display {
        cfg.display_idx = display;
    }
    if let Some(fps) = args.fps {
        cfg.target_fps = fps;
    }
    if let Some(bitrate) = args.bitrate_kbps {
        cfg.max_bitrate_kbps = bitrate;
    }
    if args.test_pattern {
        cfg.test_pattern = true;
    }
    if args.no_audio {
        cfg.audio_enabled = false;
    }
    if args.test_audio {
        cfg.test_audio = true;
    }
    if let Some(dp) = args.discovery_port {
        cfg.discovery_port = dp;
    }
    if let Some(bc) = args.broadcast {
        cfg.broadcast_target = Some(bc);
    }
    if args.no_discovery {
        cfg.discovery_enabled = false;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(server::run_host(cfg, &args.config, args.regen_cert))
}
