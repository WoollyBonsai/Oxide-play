use oxide_protocol::{
    bind_client_endpoint, bind_client_endpoint_observed, build_server_config,
    compute_scram_client_proof, decode_input_datagram, encode_input_datagram, generate_nonce,
    generate_self_signed, packetize_video_frame, read_control_msg, verify_scram_client_proof,
    verify_server_proof, write_control_msg, ControlMessage, FrameReassembler, InputDatagram,
    TouchContact, UserStore, VideoCodec, DEFAULT_FEC_GROUP_SIZE, DEFAULT_SHARD_SIZE,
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
                let Ok(ControlMessage::ClientHello { username: hello_user, .. }) =
                    read_control_msg(&mut recv).await
                else {
                    return;
                };
                let nonce = generate_nonce().unwrap();
                let (exists, record) = users.scram_record_or_dummy(&hello_user, &fp);
                let _ = write_control_msg(
                    &mut send,
                    &ControlMessage::AuthChallenge {
                        nonce,
                        salt_b64: record.salt_b64.clone(),
                        m_cost: record.m_cost,
                        t_cost: record.t_cost,
                        p_cost: record.p_cost,
                    },
                )
                .await;

                let Ok(ControlMessage::AuthResponse {
                    username,
                    client_proof,
                }) = read_control_msg(&mut recv).await
                else {
                    return;
                };

                let server_proof_opt = if exists && username == hello_user {
                    verify_scram_client_proof(&record, &username, &nonce, &fp, &client_proof)
                } else {
                    None
                };

                let Some(server_proof) = server_proof_opt else {
                    let _ = write_control_msg(
                        &mut send,
                        &ControlMessage::SessionReject {
                            reason: "invalid username or password".into(),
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
                };

                let _ = write_control_msg(
                    &mut send,
                    &ControlMessage::SessionAccept {
                        session_id: 1,
                        codec: VideoCodec::H264,
                        width: 1920,
                        height: 1080,
                        fps: 60,
                        server_proof,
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
    let (addr, _fp, server_task) = spawn_test_server(Arc::new(store)).await?;

    // Connect without pre-sharing any fingerprint (zero-copy-paste auto-TOFU + channel-bound SCRAM!).
    let (client, observed_fp) =
        bind_client_endpoint_observed(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0), None, None)?;
    let conn = client.connect(addr, "localhost")?.await?;
    let peer_fp = observed_fp.lock().unwrap().expect("observed server cert fp");
    let (mut send, mut recv) = conn.open_bi().await?;

    write_control_msg(
        &mut send,
        &ControlMessage::ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "test-client".into(),
            username: "woolly".into(),
            supported_codecs: vec![VideoCodec::H264],
            preferred_width: 1920,
            preferred_height: 1080,
            preferred_fps: 60,
        },
    )
    .await?;

    let ControlMessage::AuthChallenge {
        nonce,
        salt_b64,
        m_cost,
        t_cost,
        p_cost,
    } = read_control_msg(&mut recv).await?
    else {
        anyhow::bail!("expected AuthChallenge");
    };

    let (client_proof, expected_srv_proof) = compute_scram_client_proof(
        "hunter2",
        "woolly",
        &salt_b64,
        m_cost,
        t_cost,
        p_cost,
        &nonce,
        &peer_fp,
    )?;

    write_control_msg(
        &mut send,
        &ControlMessage::AuthResponse {
            username: "woolly".into(),
            client_proof,
        },
    )
    .await?;

    let ControlMessage::SessionAccept {
        width,
        height,
        fps,
        server_proof,
        ..
    } = read_control_msg(&mut recv).await?
    else {
        anyhow::bail!("expected SessionAccept");
    };
    assert_eq!((width, height, fps), (1920, 1080, 60));
    assert!(verify_server_proof(&expected_srv_proof, &server_proof));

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
    let (addr, _fp, server_task) = spawn_test_server(Arc::new(store)).await?;

    // 1. Wrong explicit TLS fingerprint fails before app handshake.
    let bad_fp = [0xAAu8; 32];
    let bad_client = bind_client_endpoint(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        Some(bad_fp),
    )?;
    assert!(bad_client.connect(addr, "localhost")?.await.is_err());

    // 2. Wrong password fails SCRAM proof and returns SessionReject.
    let (client, observed_fp) =
        bind_client_endpoint_observed(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0), None, None)?;
    let conn = client.connect(addr, "localhost")?.await?;
    let peer_fp = observed_fp.lock().unwrap().unwrap();
    let (mut send, mut recv) = conn.open_bi().await?;
    write_control_msg(
        &mut send,
        &ControlMessage::ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "bad-auth-client".into(),
            username: "woolly".into(),
            supported_codecs: vec![VideoCodec::H264],
            preferred_width: 1920,
            preferred_height: 1080,
            preferred_fps: 60,
        },
    )
    .await?;
    let ControlMessage::AuthChallenge {
        nonce,
        salt_b64,
        m_cost,
        t_cost,
        p_cost,
    } = read_control_msg(&mut recv).await?
    else {
        anyhow::bail!("expected AuthChallenge");
    };
    let (client_proof, _) = compute_scram_client_proof(
        "wrong",
        "woolly",
        &salt_b64,
        m_cost,
        t_cost,
        p_cost,
        &nonce,
        &peer_fp,
    )?;
    write_control_msg(
        &mut send,
        &ControlMessage::AuthResponse {
            username: "woolly".into(),
            client_proof,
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
