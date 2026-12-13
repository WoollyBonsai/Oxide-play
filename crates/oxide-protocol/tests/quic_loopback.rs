use oxide_protocol::{
    bind_client_endpoint, build_server_config, compute_auth_proof, decode_input_datagram,
    encode_input_datagram, generate_nonce, generate_self_signed, packetize_video_frame,
    read_control_msg, verify_auth_proof, write_control_msg, ControlMessage, FrameReassembler,
    InputDatagram, TouchContact, UserStore, VideoCodec, DEFAULT_FEC_GROUP_SIZE, DEFAULT_SHARD_SIZE,
    PROTOCOL_VERSION,
};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

async fn spawn_test_server(
    users: Arc<UserStore>,
) -> anyhow::Result<(SocketAddr, [u8; 32], tokio::task::JoinHandle<()>)> {
    let identity = generate_self_signed(vec!["localhost".into(), "127.0.0.1".into()])?;
    let fp = identity.fingerprint;
    let server_cfg = build_server_config(&identity)?;
    let endpoint = quinn::Endpoint::server(
        server_cfg,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    )?;
    let addr = endpoint.local_addr()?;

    let handle = tokio::spawn(async move {
        while let Some(incoming) = endpoint.accept().await {
            let users = Arc::clone(&users);
            tokio::spawn(async move {
                let Ok(conn) = incoming.await else {
                    return;
                };
                let Ok((mut send, mut recv)) = conn.accept_bi().await else {
                    return;
                };
                let Ok(ControlMessage::ClientHello { .. }) = read_control_msg(&mut recv).await
                else {
                    return;
                };
                let nonce = generate_nonce().unwrap();
                let _ = write_control_msg(&mut send, &ControlMessage::AuthChallenge { nonce }).await;

                let Ok(ControlMessage::AuthResponse {
                    username,
                    password,
                    challenge_proof,
                }) = read_control_msg(&mut recv).await
                else {
                    return;
                };

                let valid = verify_auth_proof(&nonce, &username, &password, &challenge_proof)
                    && users.verify_user(&username, &password);
                if !valid {
                    let _ = write_control_msg(
                        &mut send,
                        &ControlMessage::SessionReject {
                            reason: "invalid credentials".into(),
                        },
                    )
                    .await;
                    let _ = send.finish();
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_millis(250),
                        send.stopped(),
                    )
                    .await;
                    return;
                }

                let _ = write_control_msg(
                    &mut send,
                    &ControlMessage::SessionAccept {
                        session_id: 1,
                        codec: VideoCodec::H264,
                        width: 1920,
                        height: 1080,
                        fps: 60,
                    },
                )
                .await;

                if let Ok(ControlMessage::Ping(ts)) = read_control_msg(&mut recv).await {
                    let _ = write_control_msg(&mut send, &ControlMessage::Pong(ts)).await;
                }

                if let Ok(raw) = conn.read_datagram().await {
                    let input = decode_input_datagram(&raw).unwrap();
                    assert_eq!(
                        input,
                        InputDatagram::MouseRelative {
                            seq: 7,
                            dx: 15,
                            dy: -4,
                            wheel_x: 0,
                            wheel_y: 0,
                            buttons_mask: 1,
                        }
                    );
                }

                // Stream a multi-shard synthetic frame back to the client over QUIC datagrams.
                let synthetic_nal: Vec<u8> = (0..18_000u32).map(|i| (i % 239) as u8).collect();
                let slices = packetize_video_frame(
                    1,
                    42_000,
                    true,
                    &synthetic_nal,
                    DEFAULT_SHARD_SIZE,
                    DEFAULT_FEC_GROUP_SIZE,
                )
                .unwrap();
                for slice in slices {
                    let _ = conn.send_datagram(slice);
                }
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            });
        }
    });

    Ok((addr, fp, handle))
}

#[tokio::test]
async fn quic_loopback_auth_ping_and_datagram() -> anyhow::Result<()> {
    let mut store = UserStore::default();
    store.set_user("woolly", "hunter2")?;
    let (addr, fp, server_task) = spawn_test_server(Arc::new(store)).await?;

    let client =
        bind_client_endpoint(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0), Some(fp))?;
    let conn = client.connect(addr, "localhost")?.await?;
    let (mut send, mut recv) = conn.open_bi().await?;

    write_control_msg(
        &mut send,
        &ControlMessage::ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "test-client".into(),
            supported_codecs: vec![VideoCodec::H264],
            preferred_width: 1920,
            preferred_height: 1080,
            preferred_fps: 60,
        },
    )
    .await?;

    let nonce = match read_control_msg(&mut recv).await? {
        ControlMessage::AuthChallenge { nonce } => nonce,
        other => anyhow::bail!("expected AuthChallenge, got {other:?}"),
    };

    write_control_msg(
        &mut send,
        &ControlMessage::AuthResponse {
            username: "woolly".into(),
            password: "hunter2".into(),
            challenge_proof: compute_auth_proof(&nonce, "woolly", "hunter2"),
        },
    )
    .await?;

    assert!(matches!(
        read_control_msg(&mut recv).await?,
        ControlMessage::SessionAccept {
            width: 1920,
            height: 1080,
            fps: 60,
            ..
        }
    ));

    write_control_msg(&mut send, &ControlMessage::Ping(12345)).await?;
    assert!(matches!(
        read_control_msg(&mut recv).await?,
        ControlMessage::Pong(12345)
    ));

    let dgram = encode_input_datagram(&InputDatagram::MouseRelative {
        seq: 7,
        dx: 15,
        dy: -4,
        wheel_x: 0,
        wheel_y: 0,
        buttons_mask: 1,
    })?;
    conn.send_datagram(dgram)?;

    // Receive and reassemble the video frame streamed from the server over QUIC datagrams.
    let mut reassembler = FrameReassembler::default();
    let frame = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let raw = conn.read_datagram().await?;
            if let Some(done) = reassembler.push_datagram(&raw)? {
                return Ok::<_, anyhow::Error>(done);
            }
        }
    })
    .await??;
    assert_eq!(frame.frame_id, 1);
    assert!(frame.is_keyframe);
    assert_eq!(frame.data.len(), 18_000);

    // Also verify TouchFrame roundtrip encoding.
    let touch_bytes = encode_input_datagram(&InputDatagram::TouchFrame {
        seq: 9,
        contacts: vec![TouchContact {
            id: 1,
            x_norm: 32768,
            y_norm: 16384,
            phase: 0,
        }],
    })?;
    assert!(matches!(
        decode_input_datagram(&touch_bytes)?,
        InputDatagram::TouchFrame { seq: 9, .. }
    ));

    conn.close(0u32.into(), b"done");
    client.wait_idle().await;
    server_task.abort();
    Ok(())
}

#[tokio::test]
async fn quic_loopback_rejects_bad_password_and_bad_fingerprint() -> anyhow::Result<()> {
    let mut store = UserStore::default();
    store.set_user("woolly", "real-secret")?;
    let (addr, fp, server_task) = spawn_test_server(Arc::new(store)).await?;

    // 1. Wrong TLS fingerprint must fail before app handshake.
    let bad_fp = [0xAAu8; 32];
    let bad_client = bind_client_endpoint(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        Some(bad_fp),
    )?;
    assert!(bad_client.connect(addr, "localhost")?.await.is_err());

    // 2. Correct fingerprint + wrong password must return SessionReject.
    let client =
        bind_client_endpoint(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0), Some(fp))?;
    let conn = client.connect(addr, "localhost")?.await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    write_control_msg(
        &mut send,
        &ControlMessage::ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "bad-auth-client".into(),
            supported_codecs: vec![VideoCodec::H264],
            preferred_width: 1920,
            preferred_height: 1080,
            preferred_fps: 60,
        },
    )
    .await?;
    let bad_nonce = match read_control_msg(&mut recv).await? {
        ControlMessage::AuthChallenge { nonce } => nonce,
        other => anyhow::bail!("expected AuthChallenge, got {other:?}"),
    };
    write_control_msg(
        &mut send,
        &ControlMessage::AuthResponse {
            username: "woolly".into(),
            password: "wrong".into(),
            challenge_proof: compute_auth_proof(&bad_nonce, "woolly", "wrong"),
        },
    )
    .await?;
    assert!(matches!(
        read_control_msg(&mut recv).await?,
        ControlMessage::SessionReject { .. }
    ));

    conn.close(0u32.into(), b"rejected");
    client.wait_idle().await;
    server_task.abort();
    Ok(())
}
