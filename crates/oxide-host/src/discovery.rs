//! Host LAN / subnet UDP discovery responder and optional periodic broadcast beacon.

use oxide_protocol::{
    decode_discovery_msg, encode_discovery_msg, DiscoveryBeacon, DiscoveryMessage,
};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use tokio::net::UdpSocket;
use tracing::{info, warn};

/// Spawn a UDP discovery responder (and optional broadcast beacon) for `oxide-host`.
pub fn spawn_discovery_responder(
    bind_ip: IpAddr,
    discovery_port: u16,
    broadcast_target: Option<SocketAddr>,
    beacon: DiscoveryBeacon,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let listen_ip = if bind_ip.is_ipv6() {
            IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED)
        } else {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        };
        let socket = match UdpSocket::bind(SocketAddr::new(listen_ip, discovery_port)).await {
            Ok(s) => s,
            Err(err) => {
                warn!(error = %err, discovery_port, "failed binding UDP discovery responder");
                return;
            }
        };
        let _ = socket.set_broadcast(true);
        info!(listen = %SocketAddr::new(listen_ip, discovery_port), "LAN discovery responder active");

        let encoded_beacon = match encode_discovery_msg(&DiscoveryMessage::Beacon(beacon)) {
            Ok(b) => b,
            Err(err) => {
                warn!(error = %err, "failed serializing discovery beacon");
                return;
            }
        };

        let mut buf = [0u8; 512];
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(3));

        loop {
            tokio::select! {
                res = socket.recv_from(&mut buf) => {
                    if let Ok((len, peer)) = res {
                        if let Ok(DiscoveryMessage::Probe) = decode_discovery_msg(&buf[..len]) {
                            let _ = socket.send_to(&encoded_beacon, peer).await;
                        }
                    }
                }
                _ = interval.tick(), if broadcast_target.is_some() => {
                    if let Some(target) = broadcast_target {
                        let _ = socket.send_to(&encoded_beacon, target).await;
                    }
                }
            }
        }
    })
}
