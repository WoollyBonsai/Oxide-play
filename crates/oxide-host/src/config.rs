//! Host configuration persistence, interface binding helpers, and custom user store.

use anyhow::Context;
use oxide_protocol::{UserStore, DEFAULT_DISCOVERY_PORT, DEFAULT_PORT};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;

fn default_true() -> bool {
    true
}

fn default_discovery_port() -> u16 {
    DEFAULT_DISCOVERY_PORT
}

/// Persistent host configuration (`oxide-host.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostConfig {
    pub bind_ip: IpAddr,
    pub port: u16,
    #[serde(default = "default_discovery_port")]
    pub discovery_port: u16,
    #[serde(default)]
    pub broadcast_target: Option<SocketAddr>,
    #[serde(default = "default_true")]
    pub discovery_enabled: bool,
    #[serde(default)]
    pub display_idx: u32,
    pub target_fps: u32,
    pub max_bitrate_kbps: u32,
    #[serde(default)]
    pub test_pattern: bool,
    #[serde(default = "default_true")]
    pub audio_enabled: bool,
    #[serde(default)]
    pub test_audio: bool,
    pub users: UserStore,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            bind_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: DEFAULT_PORT,
            discovery_port: DEFAULT_DISCOVERY_PORT,
            broadcast_target: None,
            discovery_enabled: true,
            display_idx: 0,
            target_fps: 60,
            max_bitrate_kbps: 25_000,
            test_pattern: false,
            audio_enabled: true,
            test_audio: false,
            users: UserStore::default(),
        }
    }
}

impl HostConfig {
    /// Load host config from disk, or return defaults if the file does not exist or is empty.
    pub fn load_or_default(path: &Path) -> anyhow::Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed reading {}", path.display()))?;
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        let cfg: Self = toml::from_str(&raw)
            .with_context(|| format!("failed parsing {}", path.display()))?;
        Ok(cfg)
    }

    /// Save host config to disk as TOML.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let toml_text = toml::to_string_pretty(self)?;
        std::fs::write(path, toml_text)
            .with_context(|| format!("failed writing {}", path.display()))?;
        Ok(())
    }

    pub fn socket_addr(&self) -> SocketAddr {
        SocketAddr::new(self.bind_ip, self.port)
    }
}

/// Resolve an interface name (e.g., "Ethernet", "Wi-Fi", "tailscale0") to its IPv4/IPv6 address.
pub fn resolve_interface_ip(interface_name: &str, prefer_ipv6: bool) -> anyhow::Result<IpAddr> {
    let ifaces = if_addrs::get_if_addrs()?;
    let matching: Vec<_> = ifaces
        .into_iter()
        .filter(|iface| iface.name == interface_name)
        .collect();

    anyhow::ensure!(
        !matching.is_empty(),
        "network interface '{interface_name}' not found; run --list-interfaces to view available adapters"
    );

    if let Some(found) = matching
        .iter()
        .find(|iface| iface.ip().is_ipv6() == prefer_ipv6)
    {
        return Ok(found.ip());
    }
    Ok(matching[0].ip())
}

/// Print all available local network interfaces and IP addresses.
pub fn list_network_interfaces() -> anyhow::Result<()> {
    let ifaces = if_addrs::get_if_addrs()?;
    println!("Available network interfaces:");
    for iface in ifaces {
        println!(
            "  {:<22} {:<40} {}",
            iface.name,
            iface.ip(),
            if iface.is_loopback() { "(loopback)" } else { "" }
        );
    }
    Ok(())
}
