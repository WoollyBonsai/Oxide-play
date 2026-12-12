//! Self-signed TLS 1.3 certificate generation and SHA-256 fingerprint pinning.

use ring::digest::{digest, SHA256};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as RustlsError, SignatureScheme};
use std::sync::Arc;

/// Generated host TLS certificate, private key, and SHA-256 fingerprint.
#[derive(Debug, Clone)]
pub struct HostIdentity {
    pub cert_der: CertificateDer<'static>,
    pub key_der: Vec<u8>,
    pub fingerprint: [u8; 32],
}

impl HostIdentity {
    /// Format the certificate SHA-256 fingerprint as colon-separated uppercase hex.
    pub fn fingerprint_hex(&self) -> String {
        format_fingerprint(&self.fingerprint)
    }

    /// Convert private key bytes into a `rustls` private key type.
    pub fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_der.clone()))
    }
}

/// Generate a self-signed TLS certificate for the given hostnames / IP strings.
pub fn generate_self_signed(subject_alt_names: Vec<String>) -> anyhow::Result<HostIdentity> {
    let sans = if subject_alt_names.is_empty() {
        vec!["localhost".to_string(), "127.0.0.1".to_string()]
    } else {
        subject_alt_names
    };

    let certified = rcgen::generate_simple_self_signed(sans)?;
    let cert_der = certified.cert.der().clone();
    let key_der = certified.key_pair.serialize_der();
    let fingerprint = sha256_cert_fingerprint(cert_der.as_ref());

    Ok(HostIdentity {
        cert_der,
        key_der,
        fingerprint,
    })
}

/// Compute the raw 32-byte SHA-256 digest of a DER-encoded X.509 certificate.
pub fn sha256_cert_fingerprint(der: &[u8]) -> [u8; 32] {
    let d = digest(&SHA256, der);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

/// Format a 32-byte fingerprint as `AA:BB:...`.
pub fn format_fingerprint(fp: &[u8; 32]) -> String {
    fp.iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Parse a hex fingerprint string (colons/spaces optional) into 32 bytes.
pub fn parse_fingerprint_hex(input: &str) -> anyhow::Result<[u8; 32]> {
    let clean: String = input
        .chars()
        .filter(|c| !matches!(c, ':' | '-' | ' '))
        .collect();
    anyhow::ensure!(
        clean.len() == 64,
        "fingerprint must be 64 hex chars (32 bytes), got {}",
        clean.len()
    );
    let mut out = [0u8; 32];
    for (i, chunk) in clean.as_bytes().chunks_exact(2).enumerate() {
        let hex_pair = std::str::from_utf8(chunk)?;
        out[i] = u8::from_str_radix(hex_pair, 16)?;
    }
    Ok(out)
}

/// Shared `ring`-backed TLS 1.3 crypto provider (avoids CMake/NASM build deps on Windows GNU).
#[allow(deprecated)]
pub(crate) fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// TLS server certificate verifier supporting either explicit SHA-256 pinning or TOFU.
#[derive(Debug)]
pub(crate) struct FingerprintVerifier {
    expected_fingerprint: Option<[u8; 32]>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl FingerprintVerifier {
    pub fn new(expected_fingerprint: Option<[u8; 32]>) -> Self {
        Self {
            expected_fingerprint,
            provider: crypto_provider(),
        }
    }
}

impl ServerCertVerifier for FingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        let actual = sha256_cert_fingerprint(end_entity.as_ref());
        if let Some(expected) = self.expected_fingerprint {
            if actual != expected {
                return Err(RustlsError::General(format!(
                    "server TLS certificate fingerprint mismatch (expected {}, got {})",
                    format_fingerprint(&expected),
                    format_fingerprint(&actual)
                )));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
