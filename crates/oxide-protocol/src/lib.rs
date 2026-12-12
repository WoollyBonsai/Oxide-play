//! Oxide-play wire protocol, single-port QUIC transport, TLS pinning, and Argon2id auth.

pub mod auth;
pub mod messages;
pub mod tls;
pub mod transport;

pub use auth::{generate_nonce, hash_password, verify_password, UserStore};
pub use messages::{
    decode_input_datagram, encode_input_datagram, read_control_msg, write_control_msg,
    ControlMessage, DatagramKind, GamepadKind, InputDatagram, VideoCodec, VideoSliceHeader,
    PROTOCOL_VERSION,
};
pub use tls::{
    format_fingerprint, generate_self_signed, parse_fingerprint_hex, sha256_cert_fingerprint,
    HostIdentity,
};
pub use transport::{
    bind_client_endpoint, build_client_config, build_server_config, gaming_transport_config,
    ALPN_PROTOCOL, DEFAULT_PORT,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_input_datagram() {
        let original = InputDatagram::GamepadState {
            seq: 42,
            slot: 0,
            buttons: 0x1001,
            left_x: 12000,
            left_y: -8000,
            right_x: 0,
            right_y: 500,
            left_trigger: 255,
            right_trigger: 64,
        };
        let encoded = encode_input_datagram(&original).expect("encode");
        assert_eq!(encoded[0], DatagramKind::GamepadState as u8);
        let decoded = decode_input_datagram(&encoded).expect("decode");
        assert_eq!(decoded, original);
    }

    #[test]
    fn user_store_argon2id_verification() {
        let mut store = UserStore::default();
        store.set_user("woolly", "correct-horse-battery").unwrap();
        assert!(store.verify_user("woolly", "correct-horse-battery"));
        assert!(!store.verify_user("woolly", "wrong-password"));
        assert!(!store.verify_user("unknown", "correct-horse-battery"));
    }

    #[test]
    fn fingerprint_hex_roundtrip() {
        let identity = generate_self_signed(vec!["localhost".into()]).unwrap();
        let hex = identity.fingerprint_hex();
        let parsed = parse_fingerprint_hex(&hex).unwrap();
        assert_eq!(parsed, identity.fingerprint);
    }
}
