//! Single-port QUIC gaming host server and per-session capture/input pipelines.

use crate::config::HostConfig;
use crate::discovery::spawn_discovery_responder;
use crate::platform::{
    create_audio_capturer, create_video_capturer, EncodedFrame, HostBackend, PlatformBackend,
};
use oxide_protocol::{
    build_server_config, decode_input_datagram, generate_nonce, generate_self_signed,
    packetize_video_frame, read_control_msg, write_control_msg, ControlMessage, DiscoveryBeacon,
    StereoAdpcmEncoder, UserStore, VideoCodec, AUDIO_SAMPLE_RATE, DEFAULT_FEC_GROUP_SIZE,
    DEFAULT_SHARD_SIZE, PROTOCOL_VERSION,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tracing::{error, info, warn};

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

/// Run the single-port QUIC host listener until interrupted.
pub async fn run_host(config: HostConfig) -> anyhow::Result<()> {
    anyhow::ensure!(
        !config.users.is_empty(),
        "no host users configured; add one first with: oxide-host --add-user <username> --password <password>"
    );

    let mut sans = vec!["localhost".to_string(), config.bind_ip.to_string()];
    if config.bind_ip.is_unspecified() {
        sans.push("127.0.0.1".to_string());
    }
    let identity = generate_self_signed(sans)?;
    let fingerprint = identity.fingerprint_hex();
    let server_cfg = build_server_config(&identity)?;
    let endpoint = quinn::Endpoint::server(server_cfg, config.socket_addr())?;

    let local_addr = endpoint.local_addr()?;
    let backend: Arc<dyn PlatformBackend> = Arc::new(HostBackend::default());
    let users = Arc::new(config.users.clone());

    let _discovery_task = if config.discovery_enabled {
        let host_name = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "Oxide-Host".into());
        Some(spawn_discovery_responder(
            config.bind_ip,
            config.discovery_port,
            config.broadcast_target,
            DiscoveryBeacon {
                host_name,
                game_port: local_addr.port(),
                fingerprint_hex: fingerprint.clone(),
                backend: backend.backend_name().to_string(),
                target_fps: config.target_fps,
            },
        ))
    } else {
        None
    };

    info!(
        listen = %local_addr,
        backend = backend.backend_name(),
        fingerprint = %fingerprint,
        "Oxide-play host listening on single UDP port"
    );
    println!("Oxide-play host listening on udp://{local_addr}");
    println!("TLS SHA-256 fingerprint: {fingerprint}");

    while let Some(incoming) = endpoint.accept().await {
        let users = Arc::clone(&users);
        let backend = Arc::clone(&backend);
        let cfg = config.clone();
        tokio::spawn(async move {
            if let Err(err) = handle_connection(incoming, users, backend, cfg).await {
                warn!(error = %err, "client session ended with error");
            }
        });
    }

    Ok(())
}

async fn handle_connection(
    incoming: quinn::Incoming,
    users: Arc<UserStore>,
    backend: Arc<dyn PlatformBackend>,
    cfg: HostConfig,
) -> anyhow::Result<()> {
    let conn = incoming.await?;
    let peer = conn.remote_address();
    info!(%peer, "QUIC connection established");

    let (mut send, mut recv) = conn.accept_bi().await?;
    let hello = read_control_msg(&mut recv).await?;
    let (client_name, codecs) = match hello {
        ControlMessage::ClientHello {
            protocol_version,
            client_name,
            supported_codecs,
            ..
        } => {
            if protocol_version != PROTOCOL_VERSION {
                write_control_msg(
                    &mut send,
                    &ControlMessage::SessionReject {
                        reason: format!(
                            "protocol version mismatch (server={PROTOCOL_VERSION}, client={protocol_version})"
                        ),
                    },
                )
                .await?;
                return Ok(());
            }
            (client_name, supported_codecs)
        }
        other => anyhow::bail!("expected ClientHello, got {other:?}"),
    };

    let nonce = generate_nonce()?;
    write_control_msg(&mut send, &ControlMessage::AuthChallenge { nonce }).await?;

    let (username, password) = match read_control_msg(&mut recv).await? {
        ControlMessage::AuthResponse { username, password } => (username, password),
        other => anyhow::bail!("expected AuthResponse, got {other:?}"),
    };

    let users_for_verify = Arc::clone(&users);
    let user_clone = username.clone();
    let authenticated =
        tokio::task::spawn_blocking(move || users_for_verify.verify_user(&user_clone, &password))
            .await?;

    if !authenticated {
        warn!(%peer, %username, %client_name, "authentication failed");
        write_control_msg(
            &mut send,
            &ControlMessage::SessionReject {
                reason: "invalid username or password".into(),
            },
        )
        .await?;
        let _ = send.finish();
        let _ = tokio::time::timeout(std::time::Duration::from_millis(250), send.stopped()).await;
        conn.close(1u32.into(), b"unauthorized");
        return Ok(());
    }

    let codec = codecs
        .into_iter()
        .find(|c| matches!(c, VideoCodec::H264 | VideoCodec::Hevc))
        .unwrap_or(VideoCodec::H264);
    let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);

    let mut capturer = match create_video_capturer(
        cfg.display_idx,
        cfg.target_fps,
        cfg.max_bitrate_kbps,
        cfg.test_pattern,
    ) {
        Ok(c) => c,
        Err(err) => {
            error!(error = %err, "failed to initialize host video capturer");
            let _ = write_control_msg(
                &mut send,
                &ControlMessage::SessionReject {
                    reason: format!("host capture/encoder init failed: {err}"),
                },
            )
            .await;
            let _ = send.finish();
            let _ =
                tokio::time::timeout(std::time::Duration::from_millis(250), send.stopped()).await;
            conn.close(2u32.into(), b"capture_error");
            return Err(err);
        }
    };
    let width = capturer.width();
    let height = capturer.height();

    write_control_msg(
        &mut send,
        &ControlMessage::SessionAccept {
            session_id,
            codec,
            width,
            height,
            fps: cfg.target_fps,
        },
    )
    .await?;
    info!(%peer, %username, %client_name, session_id, ?codec, width, height, "session authenticated");

    let stop_flag = Arc::new(AtomicBool::new(false));
    let idr_flag = Arc::new(AtomicBool::new(false));
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel::<EncodedFrame>(2);

    let stop_cap = Arc::clone(&stop_flag);
    let idr_cap = Arc::clone(&idr_flag);
    let capture_thread = std::thread::spawn(move || {
        while !stop_cap.load(Ordering::Relaxed) {
            if idr_cap.swap(false, Ordering::Relaxed) {
                capturer.request_idr();
            }
            match capturer.next_frame(16) {
                Ok(Some(frame)) => {
                    // Drop oldest/excess frame if QUIC sender is congested to avoid latency buildup.
                    if frame_tx.try_send(frame).is_err() && frame_tx.is_closed() {
                        break;
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    warn!(error = %err, "video capture iteration error");
                    std::thread::sleep(std::time::Duration::from_millis(16));
                }
            }
        }
    });

    let conn_video = conn.clone();
    let video_sender_task = tokio::spawn(async move {
        let mut frame_id = 1u32;
        while let Some(frame) = frame_rx.recv().await {
            match packetize_video_frame(
                frame_id,
                frame.timestamp_us,
                frame.is_keyframe,
                &frame.data,
                DEFAULT_SHARD_SIZE,
                DEFAULT_FEC_GROUP_SIZE,
            ) {
                Ok(slices) => {
                    for slice in slices {
                        if conn_video.send_datagram(slice).is_err() {
                            return;
                        }
                    }
                    frame_id = frame_id.wrapping_add(1);
                }
                Err(err) => warn!(error = %err, "failed packetizing video frame"),
            }
        }
    });

    let (audio_tx, mut audio_rx) = tokio::sync::mpsc::channel::<Vec<i16>>(8);
    let stop_audio = Arc::clone(&stop_flag);
    let audio_thread = create_audio_capturer(cfg.audio_enabled, cfg.test_audio).map(|mut cap| {
        std::thread::spawn(move || {
            let mut chunk = Vec::with_capacity(480 * 2);
            while !stop_audio.load(Ordering::Relaxed) {
                match cap.next_chunk_48k_stereo(&mut chunk) {
                    Ok(true) => {
                        let _ = audio_tx.try_send(chunk.clone());
                    }
                    Ok(false) => {}
                    Err(err) => {
                        warn!(error = %err, "audio capture error");
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                }
            }
        })
    });

    let conn_audio = conn.clone();
    let audio_sender_task = tokio::spawn(async move {
        let mut encoder = StereoAdpcmEncoder::default();
        while let Some(pcm) = audio_rx.recv().await {
            match encoder.encode_interleaved_datagram(AUDIO_SAMPLE_RATE, &pcm) {
                Ok(dgram) => {
                    if conn_audio.send_datagram(dgram).is_err() {
                        return;
                    }
                }
                Err(err) => warn!(error = %err, "failed encoding audio datagram"),
            }
        }
    });

    let conn_dgram = conn.clone();
    let backend_dgram = Arc::clone(&backend);
    let dgram_task = tokio::spawn(async move {
        while let Ok(raw) = conn_dgram.read_datagram().await {
            match decode_input_datagram(&raw) {
                Ok(input) => {
                    if let Err(err) = backend_dgram.inject_input(&input) {
                        error!(error = %err, "failed injecting input");
                    }
                }
                Err(err) => warn!(error = %err, "ignoring malformed input datagram"),
            }
        }
    });

    let (ctrl_tx, mut ctrl_rx) = tokio::sync::mpsc::channel::<ControlMessage>(64);
    let ctrl_writer_task = tokio::spawn(async move {
        while let Some(msg) = ctrl_rx.recv().await {
            if write_control_msg(&mut send, &msg).await.is_err() {
                break;
            }
        }
    });

    let stop_rumble = Arc::clone(&stop_flag);
    let backend_rumble = Arc::clone(&backend);
    let ctrl_tx_rumble = ctrl_tx.clone();
    let rumble_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(16));
        while !stop_rumble.load(Ordering::Relaxed) {
            interval.tick().await;
            for (slot, large_motor, small_motor) in backend_rumble.poll_rumble() {
                if ctrl_tx_rumble
                    .send(ControlMessage::GamepadRumble {
                        slot,
                        large_motor,
                        small_motor,
                    })
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
    });

    while let Ok(msg) = read_control_msg(&mut recv).await {
        match msg {
            ControlMessage::Ping(ts) => {
                let _ = ctrl_tx.send(ControlMessage::Pong(ts)).await;
            }
            ControlMessage::RequestIdr => {
                idr_flag.store(true, Ordering::Relaxed);
            }
            ControlMessage::GamepadConnect { slot, kind } => {
                if let Err(err) = backend.connect_gamepad(slot, kind) {
                    warn!(slot, ?kind, error = %err, "failed connecting virtual gamepad");
                }
            }
            ControlMessage::GamepadDisconnect { slot } => {
                if let Err(err) = backend.disconnect_gamepad(slot) {
                    warn!(slot, error = %err, "failed disconnecting virtual gamepad");
                }
            }
            ControlMessage::ClipboardText(text) => {
                info!(session_id, len = text.len(), "received clipboard text from client");
            }
            ControlMessage::SetBitrateKbps(_) => {}
            other => {
                info!(session_id, ?other, "received control message");
            }
        }
    }

    stop_flag.store(true, Ordering::Relaxed);
    rumble_task.abort();
    ctrl_writer_task.abort();
    video_sender_task.abort();
    audio_sender_task.abort();
    dgram_task.abort();
    let _ = capture_thread.join();
    if let Some(t) = audio_thread {
        let _ = t.join();
    }
    info!(%peer, session_id, "session closed");
    Ok(())
}
