//! Host configuration persistence, interface binding helpers, and custom user store.

use anyhow::Context;
use oxide_protocol::{
    decode_hex, encode_hex, generate_self_signed, HostIdentity, UserStore, DEFAULT_DISCOVERY_PORT,
    DEFAULT_PORT,
};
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
    #[serde(default)]
    pub tls_cert_hex: Option<String>,
    #[serde(default)]
    pub tls_key_hex: Option<String>,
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
            tls_cert_hex: None,
            tls_key_hex: None,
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

    /// Save host config to disk as TOML (restricting file mode on Unix since secrets are stored).
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let toml_text = toml::to_string_pretty(self)?;
        std::fs::write(path, toml_text)
            .with_context(|| format!("failed writing {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    /// Load the persistent TLS identity from config, or generate and save a new one.
    pub fn load_or_create_identity(
        &mut self,
        config_path: &Path,
        regen_cert: bool,
    ) -> anyhow::Result<HostIdentity> {
        if !regen_cert {
            if let (Some(cert_hex), Some(key_hex)) = (&self.tls_cert_hex, &self.tls_key_hex) {
                if let (Ok(cert_der), Ok(key_der)) = (decode_hex(cert_hex), decode_hex(key_hex)) {
                    if let Ok(identity) = HostIdentity::from_der(cert_der, key_der) {
                        if oxide_protocol::build_server_config(&identity).is_ok() {
                            return Ok(identity);
                        }
                    }
                }
                tracing::warn!("stored host TLS identity invalid; regenerating certificate");
            }
        }

        let mut sans = vec!["localhost".to_string(), "127.0.0.1".to_string()];
        let bind_str = self.bind_ip.to_string();
        if !self.bind_ip.is_unspecified() && !sans.contains(&bind_str) {
            sans.push(bind_str);
        }
        let identity = generate_self_signed(sans)?;
        self.tls_cert_hex = Some(encode_hex(identity.cert_der.as_ref()));
        self.tls_key_hex = Some(encode_hex(&identity.key_der));
        self.save(config_path)?;
        Ok(identity)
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
