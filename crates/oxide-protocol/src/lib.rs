//! Oxide-play wire protocol, single-port QUIC transport, TLS pinning, and Argon2id auth.

pub mod audio;
pub mod auth;
pub mod discovery;
pub mod messages;
pub mod tls;
pub mod transport;
pub mod video;

pub use audio::{
    decode_audio_datagram, AudioFrameHeader, StereoAdpcmEncoder, AUDIO_CHANNELS, AUDIO_SAMPLE_RATE,
};
pub use auth::{
    compute_scram_client_proof, derive_salted_password, generate_nonce, verify_scram_client_proof,
    verify_server_proof, ScramRecord, UserStore,
};
pub use discovery::{
    decode_discovery_msg, encode_discovery_msg, DiscoveryBeacon, DiscoveryMessage,
    DEFAULT_DISCOVERY_PORT,
};
pub use messages::{
    decode_input_datagram, encode_input_datagram, read_control_msg, write_control_msg,
    ControlMessage, DatagramKind, GamepadKind, HostGestureKind, InputDatagram, TouchContact,
    VideoCodec, VideoSliceHeader, PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_IN_CONTACT,
    PEN_FLAG_IN_RANGE, PEN_FLAG_UP, PROTOCOL_VERSION,
};
pub use tls::{
    decode_hex, encode_hex, format_fingerprint, generate_self_signed, parse_fingerprint_hex,
    sha256_cert_fingerprint, FingerprintCheckFn, HostIdentity, ObservedFingerprint,
};
pub use transport::{
    bind_client_endpoint, bind_client_endpoint_observed, bind_client_endpoint_with_policy,
    bind_client_endpoint_with_socket, build_client_config, build_client_config_with_policy,
    build_server_config, gaming_transport_config, ALPN_PROTOCOL, DEFAULT_PORT,
};
pub use video::{
    decode_slice_datagram, encode_slice_datagram, packetize_video_frame, FrameReassembler,
    ReassembledFrame, DEFAULT_FEC_GROUP_SIZE, DEFAULT_SHARD_SIZE,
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

        let pen = InputDatagram::PenFrame {
            seq: 99,
            x_norm: 32768,
            y_norm: 16384,
            pressure: 45000,
            tilt_x: -15,
            tilt_y: 20,
            flags: PEN_FLAG_IN_RANGE | PEN_FLAG_IN_CONTACT,
        };
        let pen_bytes = encode_input_datagram(&pen).unwrap();
        assert_eq!(pen_bytes[0], DatagramKind::PenFrame as u8);
        assert_eq!(decode_input_datagram(&pen_bytes).unwrap(), pen);

        let gesture = InputDatagram::HostGesture {
            seq: 100,
            gesture: HostGestureKind::TaskView,
        };
        let g_bytes = encode_input_datagram(&gesture).unwrap();
        assert_eq!(g_bytes[0], DatagramKind::HostGesture as u8);
        assert_eq!(decode_input_datagram(&g_bytes).unwrap(), gesture);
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

        let cert_hex = encode_hex(identity.cert_der.as_ref());
        let key_hex = encode_hex(&identity.key_der);
        let restored =
            HostIdentity::from_der(decode_hex(&cert_hex).unwrap(), decode_hex(&key_hex).unwrap())
                .unwrap();
        assert_eq!(restored.fingerprint, identity.fingerprint);
    }

    #[test]
    fn scram_channel_binding_prevents_mitm_and_verifies_server() {
        let mut store = UserStore::default();
        store.set_user("woolly", "hunter2").unwrap();
        let (_, rec) = store.scram_record_or_dummy("woolly", b"host-key");
        let nonce = [0x42u8; 32];
        let real_fp = [0x11u8; 32];
        let mitm_fp = [0x22u8; 32];

        let (proof, expected_srv) = compute_scram_client_proof(
            "hunter2",
            "woolly",
            &rec.salt_b64,
            rec.m_cost,
            rec.t_cost,
            rec.p_cost,
            &nonce,
            &real_fp,
        )
        .unwrap();

        let srv_proof = verify_scram_client_proof(&rec, "woolly", &nonce, &real_fp, &proof)
            .expect("valid channel-bound SCRAM proof");
        assert!(verify_server_proof(&expected_srv, &srv_proof));

        // Active MITM presenting a different TLS cert causes client_proof to fail verification.
        assert!(verify_scram_client_proof(&rec, "woolly", &nonce, &mitm_fp, &proof).is_none());

        // Wrong password fails.
        let (bad_proof, _) = compute_scram_client_proof(
            "wrong",
            "woolly",
            &rec.salt_b64,
            rec.m_cost,
            rec.t_cost,
            rec.p_cost,
            &nonce,
            &real_fp,
        )
        .unwrap();
        assert!(verify_scram_client_proof(&rec, "woolly", &nonce, &real_fp, &bad_proof).is_none());
    }

    #[test]
    fn video_slice_fec_recovers_dropped_shard() {
        let frame_data: Vec<u8> = (0..10_500u32).map(|i| (i % 251) as u8).collect();
        let packets = packetize_video_frame(10, 999_000, true, &frame_data, 1000, 4).unwrap();
        // 11 data shards + 3 parity shards (groups: [0..4], [4..8], [8..11])
        assert_eq!(packets.len(), 14);

        let mut reassembler = FrameReassembler::default();
        // Drop shard 2 from group 0, shard 5 from group 1, and shard 9 from group 2.
        let mut completed = None;
        for (idx, pkt) in packets.iter().enumerate() {
            if matches!(idx, 2 | 5 | 9) {
                continue;
            }
            if let Some(frame) = reassembler.push_datagram(pkt).unwrap() {
                completed = Some(frame);
            }
        }

        let frame = completed.expect("FEC should recover all 3 lost shards");
        assert_eq!(frame.frame_id, 10);
        assert!(frame.is_keyframe);
        assert_eq!(frame.recovered_shards, 3);
        assert_eq!(frame.data, frame_data);
    }
}
