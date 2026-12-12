//! Oxide-play Windows Host entrypoint (Phase 0 scaffold).

use clap::Parser;
use oxide_protocol::DEFAULT_PORT;
use std::net::SocketAddr;
use tracing::info;

#[derive(Debug, Parser)]
#[command(name = "oxide-host", about = "Oxide-play low-latency gaming host")]
struct Args {
    /// IP and UDP port to bind the single-port QUIC gaming server.
    #[arg(long, default_value_t = SocketAddr::from(([0, 0, 0, 0], DEFAULT_PORT)))]
    bind: SocketAddr,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let args = Args::parse();

    info!(bind = %args.bind, "Oxide-play host scaffold initialized");
    #[cfg(not(windows))]
    {
        tracing::warn!(
            "oxide-host targets Windows 11/10 (DXGI + Media Foundation + ViGEmBus); running in scaffold check mode on non-Windows."
        );
    }

    Ok(())
}
