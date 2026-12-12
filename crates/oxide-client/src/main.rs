//! Oxide-play cross-platform client entrypoint (Phase 0 scaffold).

use clap::Parser;
use oxide_protocol::DEFAULT_PORT;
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
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let args = Args::parse();

    info!(host = %args.host, port = args.port, "Oxide-play client scaffold initialized");
    Ok(())
}
