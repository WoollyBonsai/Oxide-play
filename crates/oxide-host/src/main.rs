//! Oxide-play Windows Host CLI entrypoint.

mod config;
mod input_state;
mod platform;
mod server;

use clap::Parser;
use config::{list_network_interfaces, resolve_interface_ip, HostConfig};
use std::net::IpAddr;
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
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let args = Args::parse();

    if args.list_interfaces {
        return list_network_interfaces();
    }

    let mut cfg = HostConfig::load_or_default(&args.config)?;

    if let Some(username) = args.add_user {
        let password = args
            .password
            .ok_or_else(|| anyhow::anyhow!("--password is required when using --add-user"))?;
        cfg.users.set_user(&username, &password)?;
        cfg.save(&args.config)?;
        println!("Saved Argon2id credentials for user '{username}' in {}", args.config.display());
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

    server::run_host(cfg).await
}
