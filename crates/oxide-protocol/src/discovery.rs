//! UDP LAN / subnet broadcast discovery protocol for Oxide-play hosts.

use serde::{Deserialize, Serialize};

/// Default UDP discovery port used by `--broadcast` / `--discover`.
pub const DEFAULT_DISCOVERY_PORT: u16 = 48011;

const MAGIC: &[u8; 8] = b"OXIDEDIS";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum DiscoveryMessage {
    Probe,
    Beacon(DiscoveryBeacon),
}

/// Host advertisement payload returned on LAN/subnet broadcast discovery.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveryBeacon {
    pub host_name: String,
    pub game_port: u16,
    pub fingerprint_hex: String,
    pub backend: String,
    pub target_fps: u32,
}

pub fn encode_discovery_msg(msg: &DiscoveryMessage) -> anyhow::Result<Vec<u8>> {
    let body = bincode::serialize(msg)?;
    let mut buf = Vec::with_capacity(MAGIC.len() + body.len());
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&body);
    Ok(buf)
}

pub fn decode_discovery_msg(raw: &[u8]) -> anyhow::Result<DiscoveryMessage> {
    anyhow::ensure!(raw.len() > MAGIC.len(), "discovery packet too short");
    anyhow::ensure!(&raw[..MAGIC.len()] == MAGIC, "invalid discovery magic");
    Ok(bincode::deserialize(&raw[MAGIC.len()..])?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_beacon_roundtrip() {
        let beacon = DiscoveryMessage::Beacon(DiscoveryBeacon {
            host_name: "OXIDE-PC".into(),
            game_port: 48010,
            fingerprint_hex: "AA:BB:CC".into(),
            backend: "windows-dxgi-sendinput-vigem".into(),
            target_fps: 60,
        });
        let raw = encode_discovery_msg(&beacon).unwrap();
        let decoded = decode_discovery_msg(&raw).unwrap();
        assert_eq!(decoded, beacon);
    }
}
