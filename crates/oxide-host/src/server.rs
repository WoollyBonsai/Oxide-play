//! Single-port QUIC gaming host server and per-session capture/input pipelines.

use crate::config::HostConfig;
use crate::discovery::spawn_discovery_responder;
use crate::platform::{
    create_audio_capturer, create_video_capturer, EncodedFrame, HostBackend, PlatformBackend,
};
use oxide_protocol::{
    build_server_config, decode_input_datagram, generate_nonce, packetize_video_frame,
    read_control_msg, verify_scram_client_proof, write_control_msg, ControlMessage,
    DiscoveryBeacon, InputDatagram, StereoAdpcmEncoder, UserStore, AUDIO_SAMPLE_RATE,
    DEFAULT_FEC_GROUP_SIZE, DEFAULT_SHARD_SIZE, PROTOCOL_VERSION,
};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tracing::{error, info, warn};

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub struct HostRuntimeStats {
    pub running: AtomicBool,
    pub active_sessions: AtomicUsize,
    pub listen_addr: Mutex<Option<String>>,
    pub fingerprint: Mutex<String>,
    pub last_peer: Mutex<Option<String>>,
    pub last_error: Mutex<Option<String>>,
}

#[derive(Default)]
struct AuthRateLimiter {
    failures: Mutex<HashMap<IpAddr, (u32, Instant)>>,
}

impl AuthRateLimiter {
    fn check_blocked(&self, ip: IpAddr) -> Option<Duration> {
        let mut map = self.failures.lock().unwrap();
        let (count, last) = map.get(&ip).copied()?;
        if count < 2 {
            return None;
        }
        let exp = (count - 2).min(5);
        let cooldown = Duration::from_secs((1u64 << exp).min(30));
        let elapsed = last.elapsed();
        if elapsed < cooldown {
            Some(cooldown - elapsed)
        } else {
            if elapsed > Duration::from_secs(300) {
                map.remove(&ip);
            }
            None
        }
    }

    fn record_failure(&self, ip: IpAddr) {
        let mut map = self.failures.lock().unwrap();
        let entry = map.entry(ip).or_insert((0, Instant::now()));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = Instant::now();
    }

    fn record_success(&self, ip: IpAddr) {
        self.failures.lock().unwrap().remove(&ip);
    }
}

/// Run the single-port QUIC host listener until interrupted.
pub async fn run_host(
    config: HostConfig,
    config_path: &Path,
    regen_cert: bool,
) -> anyhow::Result<()> {
    let (_tx, rx) = watch::channel(false);
    let stats = Arc::new(HostRuntimeStats::default());
    run_host_with_shutdown(config, config_path, regen_cert, rx, stats).await
}

/// Run the single-port QUIC host listener until `shutdown_rx` becomes `true`.
pub async fn run_host_with_shutdown(
    mut config: HostConfig,
    config_path: &Path,
    regen_cert: bool,
    mut shutdown_rx: watch::Receiver<bool>,
    stats: Arc<HostRuntimeStats>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        !config.users.is_empty(),
        "no host users configured; add one first with: oxide-host --add-user <username> --password <password>"
    );

    let identity = config.load_or_create_identity(config_path, regen_cert)?;
    let fingerprint = identity.fingerprint_hex();
    let host_cert_fp = identity.fingerprint;
    let server_cfg = build_server_config(&identity)?;
    let endpoint = quinn::Endpoint::server(server_cfg, config.socket_addr())?;

    let local_addr = endpoint.local_addr()?;
    let backend: Arc<dyn PlatformBackend> = Arc::new(HostBackend::default());
    let users = Arc::new(config.users.clone());
    let rate_limiter = Arc::new(AuthRateLimiter::default());

    let discovery_task = if config.discovery_enabled {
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

    *stats.listen_addr.lock().unwrap() = Some(format!("udp://{local_addr}"));
    *stats.fingerprint.lock().unwrap() = fingerprint.clone();
    *stats.last_error.lock().unwrap() = None;
    stats.running.store(true, Ordering::Relaxed);

    info!(
        listen = %local_addr,
        backend = backend.backend_name(),
        fingerprint = %fingerprint,
        "Oxide-play host listening on single UDP port"
    );
    println!("Oxide-play host listening on udp://{local_addr}");
    println!("TLS SHA-256 fingerprint: {fingerprint}");

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    info!("host shutdown requested");
                    break;
                }
            }
            incoming_opt = endpoint.accept() => {
                let Some(incoming) = incoming_opt else {
                    break;
                };
                let users = Arc::clone(&users);
                let backend = Arc::clone(&backend);
                let rate_limiter = Arc::clone(&rate_limiter);
                let cfg = config.clone();
                let stats_sess = Arc::clone(&stats);
                tokio::spawn(async move {
                    if let Err(err) = handle_connection(
                        incoming,
                        users,
                        backend,
                        rate_limiter,
                        cfg,
                        host_cert_fp,
                        stats_sess,
                    )
                    .await
                    {
                        warn!(error = %err, "client session ended with error");
                    }
                });
            }
        }
    }

    if let Some(t) = discovery_task {
        t.abort();
    }
    endpoint.close(0u32.into(), b"host_shutdown");
    stats.running.store(false, Ordering::Relaxed);
    *stats.listen_addr.lock().unwrap() = None;
    Ok(())
}

async fn handle_connection(
    incoming: quinn::Incoming,
    users: Arc<UserStore>,
    backend: Arc<dyn PlatformBackend>,
    rate_limiter: Arc<AuthRateLimiter>,
    cfg: HostConfig,
    host_cert_fp: [u8; 32],
    stats: Arc<HostRuntimeStats>,
) -> anyhow::Result<()> {
    let conn = incoming.await?;
    let peer = conn.remote_address();
    info!(%peer, "QUIC connection established");

    let (mut send, mut recv) = conn.accept_bi().await?;
    let hello = read_control_msg(&mut recv).await?;
    let (client_name, hello_user, codecs, pref_w, pref_h, pref_fps) = match hello {
        ControlMessage::ClientHello {
            protocol_version,
            client_name,
            username,
            supported_codecs,
            preferred_width,
            preferred_height,
            preferred_fps,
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
            (
                client_name,
                username,
                supported_codecs,
                preferred_width,
                preferred_height,
                preferred_fps,
            )
        }
        other => anyhow::bail!("expected ClientHello, got {other:?}"),
    };

    if let Some(wait) = rate_limiter.check_blocked(peer.ip()) {
        warn!(%peer, wait_secs = wait.as_secs_f32(), "auth rate-limited");
        write_control_msg(
            &mut send,
            &ControlMessage::SessionReject {
                reason: format!(
                    "too many failed login attempts; retry in {}s",
                    wait.as_secs().max(1)
                ),
            },
        )
        .await?;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_millis(250), send.stopped()).await;
        conn.close(1u32.into(), b"rate_limited");
        return Ok(());
    }

    let nonce = generate_nonce()?;
    let (user_exists, record) = users.scram_record_or_dummy(&hello_user, &host_cert_fp);
    write_control_msg(
        &mut send,
        &ControlMessage::AuthChallenge {
            nonce,
            salt_b64: record.salt_b64.clone(),
            m_cost: record.m_cost,
            t_cost: record.t_cost,
            p_cost: record.p_cost,
        },
    )
    .await?;

    let (username, client_proof) = match read_control_msg(&mut recv).await? {
        ControlMessage::AuthResponse {
            username,
            client_proof,
        } => (username, client_proof),
        other => anyhow::bail!("expected AuthResponse, got {other:?}"),
    };

    let user_clone = username.clone();
    let server_proof_opt = tokio::task::spawn_blocking(move || {
        let proof_res =
            verify_scram_client_proof(&record, &user_clone, &nonce, &host_cert_fp, &client_proof);
        if user_exists && user_clone == hello_user {
            proof_res
        } else {
            None
        }
    })
    .await?;

    let Some(server_proof) = server_proof_opt else {
        rate_limiter.record_failure(peer.ip());
        warn!(%peer, %username, %client_name, "authentication failed");
        write_control_msg(
            &mut send,
            &ControlMessage::SessionReject {
                reason: "invalid username or password".into(),
            },
        )
        .await?;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_millis(250), send.stopped()).await;
        conn.close(1u32.into(), b"unauthorized");
        return Ok(());
    };
    rate_limiter.record_success(peer.ip());
    backend.begin_session();
    stats.active_sessions.fetch_add(1, Ordering::Relaxed);
    *stats.last_peer.lock().unwrap() = Some(format!("{username}@{peer}"));

    let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);

    let session_fps = if pref_fps > 0 {
        pref_fps.clamp(15, 240).min(cfg.target_fps.max(60))
    } else {
        cfg.target_fps
    };

    let (codec, mut capturer) = match create_video_capturer(
        cfg.display_idx,
        pref_w,
        pref_h,
        session_fps,
        cfg.max_bitrate_kbps,
        cfg.test_pattern,
        &codecs,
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
            fps: session_fps,
            server_proof,
        },
    )
    .await?;
    info!(%peer, %username, %client_name, session_id, ?codec, width, height, fps = session_fps, "session authenticated");

    let stop_flag = Arc::new(AtomicBool::new(false));
    let idr_flag = Arc::new(AtomicBool::new(false));
    let pending_bitrate = Arc::new(AtomicU32::new(0));
    let pending_stream_cfg: Arc<Mutex<Option<(u32, u32, u32, u32)>>> = Arc::new(Mutex::new(None));
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel::<EncodedFrame>(2);

    let stop_cap = Arc::clone(&stop_flag);
    let idr_cap = Arc::clone(&idr_flag);
    let bitrate_cap = Arc::clone(&pending_bitrate);
    let stream_cfg_cap = Arc::clone(&pending_stream_cfg);
    let capture_thread = std::thread::spawn(move || {
        while !stop_cap.load(Ordering::Relaxed) {
            if let Some((w, h, fps, kbps)) = stream_cfg_cap.lock().unwrap().take() {
                if let Err(err) = capturer.reconfigure(w, h, fps, kbps) {
                    warn!(error = %err, "failed reconfiguring host stream resolution/config");
                }
            }
            if idr_cap.swap(false, Ordering::Relaxed) {
                capturer.request_idr();
            }
            let new_kbps = bitrate_cap.swap(0, Ordering::Relaxed);
            if new_kbps > 0 {
                capturer.set_bitrate_kbps(new_kbps);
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

    let held_keys: Arc<Mutex<HashSet<(u16, bool)>>> = Arc::new(Mutex::new(HashSet::new()));
    let connected_slots: Arc<Mutex<HashSet<u8>>> = Arc::new(Mutex::new(HashSet::new()));

    let conn_dgram = conn.clone();
    let backend_dgram = Arc::clone(&backend);
    let held_keys_dgram = Arc::clone(&held_keys);
    let dgram_task = tokio::spawn(async move {
        while let Ok(raw) = conn_dgram.read_datagram().await {
            match decode_input_datagram(&raw) {
                Ok(input) => {
                    if let InputDatagram::KeyboardScancode {
                        scancode,
                        extended,
                        pressed,
                        ..
                    } = &input
                    {
                        let mut keys = held_keys_dgram.lock().unwrap();
                        if *pressed {
                            keys.insert((*scancode, *extended));
                        } else {
                            keys.remove(&(*scancode, *extended));
                        }
                    }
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

    let last_clipboard = Arc::new(Mutex::new(String::new()));
    let stop_clip = Arc::clone(&stop_flag);
    let clip_state = Arc::clone(&last_clipboard);
    let ctrl_tx_clip = ctrl_tx.clone();
    let clipboard_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(500));
        while !stop_clip.load(Ordering::Relaxed) {
            interval.tick().await;
            let current = tokio::task::spawn_blocking(|| {
                arboard::Clipboard::new().ok().and_then(|mut cb| cb.get_text().ok())
            })
            .await
            .ok()
            .flatten();
            if let Some(text) = current {
                if !text.is_empty() && text.len() <= 48 * 1024 {
                    let changed = {
                        let mut guard = clip_state.lock().unwrap();
                        if *guard != text {
                            *guard = text.clone();
                            true
                        } else {
                            false
                        }
                    };
                    if changed
                        && ctrl_tx_clip
                            .send(ControlMessage::ClipboardText(text))
                            .await
                            .is_err()
                    {
                        break;
                    }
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
                } else {
                    connected_slots.lock().unwrap().insert(slot);
                }
            }
            ControlMessage::GamepadDisconnect { slot } => {
                connected_slots.lock().unwrap().remove(&slot);
                if let Err(err) = backend.disconnect_gamepad(slot) {
                    warn!(slot, error = %err, "failed disconnecting virtual gamepad");
                }
            }
            ControlMessage::ClipboardText(text) => {
                if text.len() <= 48 * 1024 {
                    {
                        let mut guard = last_clipboard.lock().unwrap();
                        *guard = text.clone();
                    }
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Ok(mut cb) = arboard::Clipboard::new() {
                            let _ = cb.set_text(text);
                        }
                    })
                    .await;
                }
            }
            ControlMessage::SetBitrateKbps(kbps) => {
                let clamped = kbps.clamp(1_000, 150_000);
                pending_bitrate.store(clamped, Ordering::Relaxed);
            }
            ControlMessage::SetStreamConfig {
                width,
                height,
                fps,
                bitrate_kbps,
            } => {
                *pending_stream_cfg.lock().unwrap() = Some((width, height, fps, bitrate_kbps));
            }
            other => {
                info!(session_id, ?other, "received control message");
            }
        }
    }

    stop_flag.store(true, Ordering::Relaxed);
    clipboard_task.abort();
    rumble_task.abort();
    ctrl_writer_task.abort();
    video_sender_task.abort();
    audio_sender_task.abort();
    dgram_task.abort();
    let _ = capture_thread.join();
    if let Some(t) = audio_thread {
        let _ = t.join();
    }

    // Ensure no held keys, mouse buttons, or virtual controllers remain stuck after disconnect.
    let _ = backend.inject_input(&InputDatagram::MouseRelative {
        seq: u32::MAX,
        dx: 0,
        dy: 0,
        wheel_x: 0,
        wheel_y: 0,
        buttons_mask: 0,
    });
    for (scancode, extended) in held_keys.lock().unwrap().drain() {
        let _ = backend.inject_input(&InputDatagram::KeyboardScancode {
            seq: 0,
            scancode,
            extended,
            pressed: false,
        });
    }
    for slot in connected_slots.lock().unwrap().drain() {
        let _ = backend.disconnect_gamepad(slot);
    }

    stats.active_sessions.fetch_sub(1, Ordering::Relaxed);
    info!(%peer, session_id, "session closed");
    Ok(())
}
