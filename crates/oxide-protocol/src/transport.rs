//! Single-port QUIC endpoint & transport tuning for low-latency remote gaming.

use crate::tls::{
    crypto_provider, FingerprintCheckFn, FingerprintVerifier, HostIdentity, ObservedFingerprint,
};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// QUIC Application-Layer Protocol Negotiation identifier.
pub const ALPN_PROTOCOL: &[u8] = b"oxide-play/1";

/// Default UDP port for Oxide-play single-port multiplexed transport.
pub const DEFAULT_PORT: u16 = 48010;

/// Build low-latency QUIC transport configuration (streams + RFC 9221 datagrams).
pub fn gaming_transport_config() -> anyhow::Result<Arc<quinn::TransportConfig>> {
    let mut cfg = quinn::TransportConfig::default();
    cfg.max_idle_timeout(Some(Duration::from_secs(15).try_into()?));
    cfg.keep_alive_interval(Some(Duration::from_secs(3)));
    cfg.datagram_receive_buffer_size(Some(2 * 1024 * 1024));
    cfg.datagram_send_buffer_size(2 * 1024 * 1024);
    Ok(Arc::new(cfg))
}

/// Build a `quinn::ServerConfig` bound to the given host TLS identity.
pub fn build_server_config(identity: &HostIdentity) -> anyhow::Result<quinn::ServerConfig> {
    let provider = crypto_provider();
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![identity.cert_der.clone()], identity.private_key())?;
    tls.alpn_protocols = vec![ALPN_PROTOCOL.to_vec()];

    let quic_crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)?;
    let mut server_config = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
    server_config.transport_config(gaming_transport_config()?);
    Ok(server_config)
}

/// Build a `quinn::ClientConfig` validating an optional pinned SHA-256 cert fingerprint.
pub fn build_client_config(
    expected_fingerprint: Option<[u8; 32]>,
) -> anyhow::Result<quinn::ClientConfig> {
    build_client_config_with_verifier(Arc::new(FingerprintVerifier::new(expected_fingerprint)))
}

/// Build a `quinn::ClientConfig` using a custom fingerprint policy callback (e.g., TOFU known_hosts).
pub fn build_client_config_with_policy(
    policy: FingerprintCheckFn,
) -> anyhow::Result<quinn::ClientConfig> {
    build_client_config_with_verifier(Arc::new(FingerprintVerifier::with_policy(policy)))
}

fn build_client_config_with_verifier(
    verifier: Arc<FingerprintVerifier>,
) -> anyhow::Result<quinn::ClientConfig> {
    let provider = crypto_provider();
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN_PROTOCOL.to_vec()];

    let quic_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)?;
    let mut client_config = quinn::ClientConfig::new(Arc::new(quic_crypto));
    client_config.transport_config(gaming_transport_config()?);
    Ok(client_config)
}

/// Bind a client QUIC endpoint on an ephemeral UDP port (`0.0.0.0:0` or `[::]:0`).
pub fn bind_client_endpoint(
    bind_addr: SocketAddr,
    expected_fingerprint: Option<[u8; 32]>,
) -> anyhow::Result<quinn::Endpoint> {
    let mut endpoint = quinn::Endpoint::client(bind_addr)?;
    endpoint.set_default_client_config(build_client_config(expected_fingerprint)?);
    Ok(endpoint)
}

/// Bind a client QUIC endpoint using a custom TLS fingerprint policy callback.
pub fn bind_client_endpoint_with_policy(
    bind_addr: SocketAddr,
    policy: FingerprintCheckFn,
) -> anyhow::Result<quinn::Endpoint> {
    let mut endpoint = quinn::Endpoint::client(bind_addr)?;
    endpoint.set_default_client_config(build_client_config_with_policy(policy)?);
    Ok(endpoint)
}

/// Bind a client QUIC endpoint and return an `ObservedFingerprint` slot populated during TLS handshake.
pub fn bind_client_endpoint_observed(
    bind_addr: SocketAddr,
    expected_fingerprint: Option<[u8; 32]>,
    policy: Option<FingerprintCheckFn>,
) -> anyhow::Result<(quinn::Endpoint, ObservedFingerprint)> {
    let observed = Arc::new(Mutex::new(None));
    let verifier = Arc::new(FingerprintVerifier::with_observer(
        expected_fingerprint,
        policy,
        Arc::clone(&observed),
    ));
    let mut endpoint = quinn::Endpoint::client(bind_addr)?;
    endpoint.set_default_client_config(build_client_config_with_verifier(verifier)?);
    Ok((endpoint, observed))
}

/// Bind a client QUIC endpoint over a custom `AsyncUdpSocket` (e.g., SOCKS5 UDP relay for 1.1.1.1 WARP)
/// and return an `ObservedFingerprint` slot populated during TLS handshake.
pub fn bind_client_endpoint_with_socket(
    socket: Arc<dyn quinn::AsyncUdpSocket>,
    expected_fingerprint: Option<[u8; 32]>,
    policy: Option<FingerprintCheckFn>,
) -> anyhow::Result<(quinn::Endpoint, ObservedFingerprint)> {
    let observed = Arc::new(Mutex::new(None));
    let verifier = Arc::new(FingerprintVerifier::with_observer(
        expected_fingerprint,
        policy,
        Arc::clone(&observed),
    ));
    let mut endpoint = quinn::Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        None,
        socket,
        Arc::new(quinn::TokioRuntime),
    )?;
    endpoint.set_default_client_config(build_client_config_with_verifier(verifier)?);
    Ok((endpoint, observed))
}
