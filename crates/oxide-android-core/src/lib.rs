//! Rust JNI core (`liboxide_android_core.so`) for the Oxide-play Android client.

use jni::objects::{GlobalRef, JClass, JIntArray, JObject, JString, JValue};
use jni::sys::{jboolean, jint, jintArray, jlong, jstring, JNI_TRUE};
use jni::{JNIEnv, JavaVM};
use oxide_protocol::{
    bind_client_endpoint_observed, compute_scram_client_proof, decode_audio_datagram,
    decode_discovery_msg, encode_discovery_msg, encode_input_datagram, read_control_msg,
    verify_server_proof, write_control_msg, ControlMessage, DatagramKind, DiscoveryMessage,
    FrameReassembler, GamepadKind, HostGestureKind, InputDatagram, TouchContact, VideoCodec,
    PROTOCOL_VERSION,
};
use serde::Serialize;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

#[derive(Debug, Serialize)]
struct DiscoveredHostJson {
    host_name: String,
    ip: String,
    game_port: u16,
    backend: String,
    target_fps: u32,
}

enum Outbound {
    Control(ControlMessage),
    Datagram(InputDatagram),
    Stop,
}

pub struct SessionHandle {
    out_tx: mpsc::UnboundedSender<Outbound>,
    seq: AtomicU32,
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl SessionHandle {
    fn next_seq(&self) -> u32 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    fn send_dgram(&self, pkt: InputDatagram) {
        let _ = self.out_tx.send(Outbound::Datagram(pkt));
    }

    fn send_ctrl(&self, msg: ControlMessage) {
        let _ = self.out_tx.send(Outbound::Control(msg));
    }
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.out_tx.send(Outbound::Stop);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Recommend a comfortable even-aligned landscape stream resolution from physical screen metrics.
pub fn recommend_stream_resolution(screen_w: u32, screen_h: u32) -> (u32, u32) {
    let long_side = screen_w.max(screen_h).max(640);
    let short_side = screen_w.min(screen_h).max(360);
    let target_h = if short_side >= 1600 {
        1080u32
    } else if short_side >= 1200 {
        900u32
    } else {
        720u32
    };
    let ratio = long_side as f64 / short_side as f64;
    let raw_w = (target_h as f64 * ratio).round() as u32;
    let w = (raw_w & !1).clamp(640, 2560);
    let h = (target_h & !1).clamp(360, 1440);
    (w, h)
}

/// Apply a percentage scale (`25..=100`) onto a base resolution, keeping dimensions even.
pub fn apply_resolution_scale(base_w: u32, base_h: u32, scale_percent: u32) -> (u32, u32) {
    if base_w == 0 || base_h == 0 {
        return (0, 0);
    }
    let pct = scale_percent.clamp(25, 100) as f64 / 100.0;
    let w = (((base_w as f64 * pct).round() as u32) & !1).max(320);
    let h = (((base_h as f64 * pct).round() as u32) & !1).max(240);
    (w, h)
}

fn now_epoch_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

fn jstring_to_rust(env: &mut JNIEnv, s: JString) -> anyhow::Result<String> {
    Ok(env.get_string(&s)?.into())
}

fn gesture_from_id(id: jint) -> Option<HostGestureKind> {
    match id {
        0 => Some(HostGestureKind::TaskView),
        1 => Some(HostGestureKind::ShowDesktop),
        2 => Some(HostGestureKind::SwitchAppNext),
        3 => Some(HostGestureKind::SwitchAppPrev),
        4 => Some(HostGestureKind::DesktopLeft),
        5 => Some(HostGestureKind::DesktopRight),
        6 => Some(HostGestureKind::MaximizeWindow),
        7 => Some(HostGestureKind::MinimizeWindow),
        8 => Some(HostGestureKind::ActionCenter),
        9 => Some(HostGestureKind::Search),
        _ => None,
    }
}

fn notify_disconnected(vm: &JavaVM, cb: &GlobalRef, reason: &str) {
    if let Ok(mut env) = vm.attach_current_thread() {
        if let Ok(jreason) = env.new_string(reason) {
            let obj = jreason.into();
            let _ = env.call_method(
                cb.as_obj(),
                "onDisconnected",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&obj)],
            );
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_initLogger(
    _env: JNIEnv,
    _class: JClass,
) {
    #[cfg(target_os = "android")]
    {
        android_logger::init_once(
            android_logger::Config::default()
                .with_max_level(log::LevelFilter::Info)
                .with_tag("OxidePlay"),
        );
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_recommendResolution(
    env: JNIEnv,
    _class: JClass,
    screen_w: jint,
    screen_h: jint,
) -> jintArray {
    let (w, h) = recommend_stream_resolution(screen_w.max(0) as u32, screen_h.max(0) as u32);
    let arr = env
        .new_int_array(2)
        .expect("allocate recommendResolution array");
    let _ = env.set_int_array_region(&arr, 0, &[w as i32, h as i32]);
    arr.into_raw()
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_discoverHosts(
    mut env: JNIEnv,
    _class: JClass,
    broadcast_addr: JString,
) -> jstring {
    let target_str = jstring_to_rust(&mut env, broadcast_addr)
        .unwrap_or_else(|_| "255.255.255.255:48011".into());
    let json = match run_discovery_sync(&target_str) {
        Ok(list) => serde_json::to_string(&list).unwrap_or_else(|_| "[]".into()),
        Err(_) => "[]".into(),
    };
    env.new_string(json)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

fn run_discovery_sync(target_str: &str) -> anyhow::Result<Vec<DiscoveredHostJson>> {
    let target: SocketAddr = target_str.parse()?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let socket = UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], 0))).await?;
        socket.set_broadcast(true)?;
        let probe = encode_discovery_msg(&DiscoveryMessage::Probe)?;
        socket.send_to(&probe, target).await?;

        let mut list = Vec::new();
        let mut buf = [0u8; 1024];
        let deadline = Instant::now() + Duration::from_millis(1400);
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(rem, socket.recv_from(&mut buf)).await {
                Ok(Ok((len, peer))) => {
                    if let Ok(DiscoveryMessage::Beacon(beacon)) = decode_discovery_msg(&buf[..len])
                    {
                        let ip = peer.ip().to_string();
                        if !list
                            .iter()
                            .any(|x: &DiscoveredHostJson| x.ip == ip && x.game_port == beacon.game_port)
                        {
                            list.push(DiscoveredHostJson {
                                host_name: beacon.host_name,
                                ip,
                                game_port: beacon.game_port,
                                backend: beacon.backend,
                                target_fps: beacon.target_fps,
                            });
                        }
                    }
                }
                Ok(Err(_)) | Err(_) => break,
            }
        }
        Ok(list)
    })
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_connectSession(
    mut env: JNIEnv,
    _class: JClass,
    host: JString,
    port: jint,
    username: JString,
    password: JString,
    pref_w: jint,
    pref_h: jint,
    pref_fps: jint,
    bitrate_kbps: jint,
    codec_mode: jint,
    callback: JObject,
) -> jlong {
    let vm = match env.get_java_vm() {
        Ok(vm) => Arc::new(vm),
        Err(_) => return 0,
    };
    let cb_ref = match env.new_global_ref(callback) {
        Ok(g) => g,
        Err(_) => return 0,
    };
    let Ok(host_str) = jstring_to_rust(&mut env, host) else {
        notify_disconnected(&vm, &cb_ref, "Invalid host string");
        return 0;
    };
    let Ok(user_str) = jstring_to_rust(&mut env, username) else {
        notify_disconnected(&vm, &cb_ref, "Invalid username");
        return 0;
    };
    let Ok(pass_str) = jstring_to_rust(&mut env, password) else {
        notify_disconnected(&vm, &cb_ref, "Invalid password");
        return 0;
    };

    let (out_tx, out_rx) = mpsc::unbounded_channel::<Outbound>();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);

    let codecs = match codec_mode {
        1 => vec![VideoCodec::H264],
        2 => vec![VideoCodec::Hevc, VideoCodec::H264],
        _ => vec![VideoCodec::H264, VideoCodec::Hevc],
    };

    let port_u16 = port.clamp(1, 65535) as u16;
    let req_w = pref_w.max(0) as u32;
    let req_h = pref_h.max(0) as u32;
    let req_fps = pref_fps.clamp(15, 240) as u32;
    let init_kbps = bitrate_kbps.clamp(1_000, 100_000) as u32;

    let join = std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                notify_disconnected(&vm, &cb_ref, &format!("Tokio init failed: {err}"));
                return;
            }
        };

        if let Err(err) = rt.block_on(run_android_session(
            Arc::clone(&vm),
            cb_ref.clone(),
            host_str,
            port_u16,
            user_str,
            pass_str,
            req_w,
            req_h,
            req_fps,
            init_kbps,
            codecs,
            out_rx,
            stop_clone,
        )) {
            notify_disconnected(&vm, &cb_ref, &err.to_string());
        }
    });

    let handle = Box::new(SessionHandle {
        out_tx,
        seq: AtomicU32::new(1),
        stop,
        join: Some(join),
    });
    Box::into_raw(handle) as jlong
}

#[allow(clippy::too_many_arguments)]
async fn run_android_session(
    vm: Arc<JavaVM>,
    cb: GlobalRef,
    host: String,
    port: u16,
    username: String,
    password: String,
    pref_w: u32,
    pref_h: u32,
    pref_fps: u32,
    init_kbps: u32,
    supported_codecs: Vec<VideoCodec>,
    mut out_rx: mpsc::UnboundedReceiver<Outbound>,
    stop: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let target_addr: SocketAddr = tokio::net::lookup_host((host.as_str(), port))
        .await?
        .next()
        .ok_or_else(|| anyhow::anyhow!("Could not resolve {host}:{port}"))?;

    let local_bind = if target_addr.is_ipv6() {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
    };

    let (endpoint, observed_fp) = bind_client_endpoint_observed(local_bind, None, None)?;
    let conn = endpoint.connect(target_addr, "localhost")?.await?;
    let peer_fp = observed_fp
        .lock()
        .unwrap()
        .ok_or_else(|| anyhow::anyhow!("Missing server TLS fingerprint"))?;

    let (mut send, mut recv) = conn.open_bi().await?;
    write_control_msg(
        &mut send,
        &ControlMessage::ClientHello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "oxide-android".into(),
            username: username.clone(),
            supported_codecs,
            preferred_width: pref_w,
            preferred_height: pref_h,
            preferred_fps: pref_fps,
        },
    )
    .await?;

    let (nonce, salt_b64, m_cost, t_cost, p_cost) = match read_control_msg(&mut recv).await? {
        ControlMessage::AuthChallenge {
            nonce,
            salt_b64,
            m_cost,
            t_cost,
            p_cost,
        } => (nonce, salt_b64, m_cost, t_cost, p_cost),
        ControlMessage::SessionReject { reason } => anyhow::bail!("Host rejected: {reason}"),
        other => anyhow::bail!("Unexpected handshake message: {other:?}"),
    };

    let (client_proof, expected_srv_proof) = compute_scram_client_proof(
        &password, &username, &salt_b64, m_cost, t_cost, p_cost, &nonce, &peer_fp,
    )?;

    write_control_msg(
        &mut send,
        &ControlMessage::AuthResponse {
            username,
            client_proof,
        },
    )
    .await?;

    let (codec, width, height, fps) = match read_control_msg(&mut recv).await? {
        ControlMessage::SessionAccept {
            codec,
            width,
            height,
            fps,
            server_proof,
            ..
        } => {
            anyhow::ensure!(
                verify_server_proof(&expected_srv_proof, &server_proof),
                "Server failed mutual password proof"
            );
            (codec, width, height, fps)
        }
        ControlMessage::SessionReject { reason } => anyhow::bail!("Login rejected: {reason}"),
        other => anyhow::bail!("Unexpected session response: {other:?}"),
    };

    write_control_msg(&mut send, &ControlMessage::SetBitrateKbps(init_kbps)).await?;
    write_control_msg(&mut send, &ControlMessage::RequestIdr).await?;

    {
        let mut env = vm.attach_current_thread()?;
        let codec_id = match codec {
            VideoCodec::Hevc => 1i32,
            VideoCodec::Av1 => 2i32,
            VideoCodec::H264 => 0i32,
        };
        let _ = env.call_method(
            cb.as_obj(),
            "onSessionReady",
            "(IIII)V",
            &[
                JValue::Int(codec_id),
                JValue::Int(width as i32),
                JValue::Int(height as i32),
                JValue::Int(fps as i32),
            ],
        );
    }

    let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<ControlMessage>();
    let conn_send = conn.clone();
    let stop_out = Arc::clone(&stop);
    let outbound_task = tokio::spawn(async move {
        while !stop_out.load(Ordering::Relaxed) {
            tokio::select! {
                Some(msg) = ctrl_rx.recv() => {
                    if write_control_msg(&mut send, &msg).await.is_err() {
                        break;
                    }
                }
                Some(pkt) = out_rx.recv() => {
                    match pkt {
                        Outbound::Control(msg) => {
                            if write_control_msg(&mut send, &msg).await.is_err() {
                                break;
                            }
                        }
                        Outbound::Datagram(input) => {
                            if let Ok(bytes) = encode_input_datagram(&input) {
                                if conn_send.send_datagram(bytes).is_err() {
                                    break;
                                }
                            }
                        }
                        Outbound::Stop => {
                            stop_out.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                }
                else => break,
            }
        }
    });

    let last_rtt_ms = Arc::new(AtomicU32::new(0));
    let rtt_ctrl = Arc::clone(&last_rtt_ms);
    let vm_ctrl = Arc::clone(&vm);
    let cb_ctrl = cb.clone();
    let ctrl_recv_task = tokio::spawn(async move {
        while let Ok(msg) = read_control_msg(&mut recv).await {
            match msg {
                ControlMessage::Pong(sent_us) => {
                    let rtt_tenths =
                        (now_epoch_us().saturating_sub(sent_us) / 100).min(u32::MAX as u64) as u32;
                    rtt_ctrl.store(rtt_tenths, Ordering::Relaxed);
                }
                ControlMessage::GamepadRumble {
                    slot,
                    large_motor,
                    small_motor,
                } => {
                    if let Ok(mut env) = vm_ctrl.attach_current_thread() {
                        let _ = env.call_method(
                            cb_ctrl.as_obj(),
                            "onRumble",
                            "(III)V",
                            &[
                                JValue::Int(slot as i32),
                                JValue::Int(large_motor as i32),
                                JValue::Int(small_motor as i32),
                            ],
                        );
                    }
                }
                ControlMessage::ClipboardText(text) => {
                    if let Ok(mut env) = vm_ctrl.attach_current_thread() {
                        if let Ok(jtxt) = env.new_string(&text) {
                            let obj: JObject = jtxt.into();
                            let _ = env.call_method(
                                cb_ctrl.as_obj(),
                                "onClipboardText",
                                "(Ljava/lang/String;)V",
                                &[JValue::Object(&obj)],
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    });

    let ping_tx = ctrl_tx.clone();
    let ping_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            if ping_tx.send(ControlMessage::Ping(now_epoch_us())).is_err() {
                break;
            }
        }
    });

    let mut env = vm.attach_current_thread_permanently()?;
    let mut reassembler = FrameReassembler::default();
    let mut last_frame_id: Option<u32> = None;
    let mut last_audio_seq: Option<u32> = None;
    let mut stats_start = Instant::now();
    let mut frames_in_win = 0u64;
    let mut bytes_in_win = 0u64;

    while !stop.load(Ordering::Relaxed) {
        let raw = match tokio::time::timeout(Duration::from_millis(250), conn.read_datagram()).await
        {
            Ok(Ok(d)) => d,
            Ok(Err(err)) => {
                notify_disconnected(&vm, &cb, &format!("Connection closed: {err}"));
                break;
            }
            Err(_) => continue,
        };

        if raw.first().copied() == Some(DatagramKind::AudioFrame as u8) {
            if let Ok((_rate, seq, samples)) = decode_audio_datagram(&raw) {
                let is_newer = match last_audio_seq {
                    None => true,
                    Some(prev) => (seq.wrapping_sub(prev) as i32) > 0,
                };
                if is_newer && !samples.is_empty() {
                    last_audio_seq = Some(seq);
                    let _ = env.with_local_frame(8, |env| {
                        if let Ok(jarr) = env.new_short_array(samples.len() as i32) {
                            if env.set_short_array_region(&jarr, 0, &samples).is_ok() {
                                let obj = jarr.into();
                                let _ = env.call_method(
                                    cb.as_obj(),
                                    "onAudioPcm",
                                    "([S)V",
                                    &[JValue::Object(&obj)],
                                );
                            }
                        }
                        Ok::<(), jni::errors::Error>(())
                    });
                }
            }
            continue;
        }

        if let Ok(Some(frame)) = reassembler.push_datagram(&raw) {
            if let Some(prev) = last_frame_id {
                if frame.frame_id > prev.saturating_add(1) && !frame.is_keyframe {
                    let _ = ctrl_tx.send(ControlMessage::RequestIdr);
                }
            }
            last_frame_id = Some(frame.frame_id);
            frames_in_win += 1;
            bytes_in_win += frame.data.len() as u64;

            let _ = env.with_local_frame(8, |env| {
                if let Ok(jbytes) = env.byte_array_from_slice(&frame.data) {
                    let obj = jbytes.into();
                    let _ = env.call_method(
                        cb.as_obj(),
                        "onVideoFrame",
                        "([BJZ)V",
                        &[
                            JValue::Object(&obj),
                            JValue::Long(frame.timestamp_us as i64),
                            JValue::Bool(if frame.is_keyframe { 1 } else { 0 }),
                        ],
                    );
                }
                Ok::<(), jni::errors::Error>(())
            });

            let elapsed = stats_start.elapsed();
            if elapsed >= Duration::from_secs(1) {
                let secs = elapsed.as_secs_f64();
                let fps = (frames_in_win as f64 / secs) as f32;
                let mbps = ((bytes_in_win as f64 * 8.0) / (secs * 1_000_000.0)) as f32;
                let rtt_ms = last_rtt_ms.load(Ordering::Relaxed) as f32 / 10.0;
                let _ = env.call_method(
                    cb.as_obj(),
                    "onStats",
                    "(FFF)V",
                    &[
                        JValue::Float(fps),
                        JValue::Float(mbps),
                        JValue::Float(rtt_ms),
                    ],
                );
                stats_start = Instant::now();
                frames_in_win = 0;
                bytes_in_win = 0;
            }
        }
    }

    ping_task.abort();
    outbound_task.abort();
    ctrl_recv_task.abort();
    conn.close(0u32.into(), b"android_exit");
    endpoint.wait_idle().await;
    Ok(())
}

unsafe fn with_handle<F: FnOnce(&SessionHandle)>(handle: jlong, f: F) {
    if handle != 0 {
        let h = &*(handle as *const SessionHandle);
        f(h);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_disconnectSession(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    if handle != 0 {
        unsafe {
            let boxed = Box::from_raw(handle as *mut SessionHandle);
            drop(boxed);
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_sendMouseRelative(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    dx: jint,
    dy: jint,
    wheel_x: jint,
    wheel_y: jint,
    buttons_mask: jint,
) {
    unsafe {
        with_handle(handle, |h| {
            h.send_dgram(InputDatagram::MouseRelative {
                seq: h.next_seq(),
                dx,
                dy,
                wheel_x: wheel_x.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                wheel_y: wheel_y.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                buttons_mask: (buttons_mask & 0xFF) as u8,
            });
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_sendMouseAbsolute(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    x_norm: jint,
    y_norm: jint,
    buttons_mask: jint,
) {
    unsafe {
        with_handle(handle, |h| {
            h.send_dgram(InputDatagram::MouseAbsolute {
                seq: h.next_seq(),
                x_norm: x_norm.clamp(0, 65535) as u16,
                y_norm: y_norm.clamp(0, 65535) as u16,
                buttons_mask: (buttons_mask & 0xFF) as u8,
            });
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_sendKeyboardScancode(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    scancode: jint,
    extended: jboolean,
    pressed: jboolean,
) {
    unsafe {
        with_handle(handle, |h| {
            h.send_dgram(InputDatagram::KeyboardScancode {
                seq: h.next_seq(),
                scancode: (scancode & 0xFFFF) as u16,
                extended: extended == JNI_TRUE,
                pressed: pressed == JNI_TRUE,
            });
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_sendTouchFrame(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    ids: JIntArray,
    xs_norm: JIntArray,
    ys_norm: JIntArray,
    phases: JIntArray,
) {
    if handle == 0 {
        return;
    }
    let Ok(len) = env.get_array_length(&ids) else {
        return;
    };
    let count = (len as usize).min(10);
    if count == 0 {
        return;
    }
    let mut id_buf = vec![0i32; count];
    let mut x_buf = vec![0i32; count];
    let mut y_buf = vec![0i32; count];
    let mut p_buf = vec![0i32; count];
    if env.get_int_array_region(&ids, 0, &mut id_buf).is_err()
        || env.get_int_array_region(&xs_norm, 0, &mut x_buf).is_err()
        || env.get_int_array_region(&ys_norm, 0, &mut y_buf).is_err()
        || env.get_int_array_region(&phases, 0, &mut p_buf).is_err()
    {
        return;
    }

    let contacts = (0..count)
        .map(|i| TouchContact {
            id: id_buf[i].max(0) as u32,
            x_norm: x_buf[i].clamp(0, 65535) as u16,
            y_norm: y_buf[i].clamp(0, 65535) as u16,
            phase: p_buf[i].clamp(0, 2) as u8,
        })
        .collect();

    unsafe {
        with_handle(handle, |h| {
            h.send_dgram(InputDatagram::TouchFrame {
                seq: h.next_seq(),
                contacts,
            });
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_sendPenFrame(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    x_norm: jint,
    y_norm: jint,
    pressure: jint,
    tilt_x: jint,
    tilt_y: jint,
    flags: jint,
) {
    unsafe {
        with_handle(handle, |h| {
            h.send_dgram(InputDatagram::PenFrame {
                seq: h.next_seq(),
                x_norm: x_norm.clamp(0, 65535) as u16,
                y_norm: y_norm.clamp(0, 65535) as u16,
                pressure: pressure.clamp(0, 65535) as u16,
                tilt_x: tilt_x.clamp(-90, 90) as i8,
                tilt_y: tilt_y.clamp(-90, 90) as i8,
                flags: (flags & 0xFF) as u8,
            });
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_sendHostGesture(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    gesture_id: jint,
) {
    let Some(gesture) = gesture_from_id(gesture_id) else {
        return;
    };
    unsafe {
        with_handle(handle, |h| {
            h.send_dgram(InputDatagram::HostGesture {
                seq: h.next_seq(),
                gesture,
            });
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_sendGamepadConnect(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    slot: jint,
    kind: jint,
) {
    let gp_kind = if kind == 1 {
        GamepadKind::DualShock4
    } else {
        GamepadKind::Xbox360
    };
    unsafe {
        with_handle(handle, |h| {
            h.send_ctrl(ControlMessage::GamepadConnect {
                slot: slot.clamp(0, 3) as u8,
                kind: gp_kind,
            });
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_sendGamepadDisconnect(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    slot: jint,
) {
    unsafe {
        with_handle(handle, |h| {
            h.send_ctrl(ControlMessage::GamepadDisconnect {
                slot: slot.clamp(0, 3) as u8,
            });
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_sendGamepadState(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    slot: jint,
    buttons: jint,
    lx: jint,
    ly: jint,
    rx: jint,
    ry: jint,
    lt: jint,
    rt: jint,
) {
    unsafe {
        with_handle(handle, |h| {
            h.send_dgram(InputDatagram::GamepadState {
                seq: h.next_seq(),
                slot: slot.clamp(0, 3) as u8,
                buttons: (buttons & 0xFFFF) as u16,
                left_x: lx.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                left_y: ly.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                right_x: rx.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                right_y: ry.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                left_trigger: lt.clamp(0, 255) as u8,
                right_trigger: rt.clamp(0, 255) as u8,
            });
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_sendStreamConfig(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    width: jint,
    height: jint,
    fps: jint,
    bitrate_kbps: jint,
) {
    unsafe {
        with_handle(handle, |h| {
            h.send_ctrl(ControlMessage::SetStreamConfig {
                width: width.max(0) as u32,
                height: height.max(0) as u32,
                fps: fps.max(0) as u32,
                bitrate_kbps: bitrate_kbps.max(0) as u32,
            });
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_requestIdr(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    unsafe {
        with_handle(handle, |h| {
            h.send_ctrl(ControlMessage::RequestIdr);
        });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_oxideplay_client_nativecore_OxideNative_sendClipboardText(
    mut env: JNIEnv,
    _class: JClass,
    handle: jlong,
    text: JString,
) {
    if let Ok(s) = jstring_to_rust(&mut env, text) {
        if s.len() <= 48 * 1024 {
            unsafe {
                with_handle(handle, |h| {
                    h.send_ctrl(ControlMessage::ClipboardText(s));
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommended_resolution_matches_phone_and_tablet_aspect() {
        // Modern 20:9 1080p phone -> comfortable 720p height matching 20:9
        let (w, h) = recommend_stream_resolution(2400, 1080);
        assert_eq!(h, 720);
        assert_eq!(w, 1600);

        // Classic 16:9 1080p phone -> 1280x720
        assert_eq!(recommend_stream_resolution(1920, 1080), (1280, 720));

        // High-res tablet -> 900p or 1080p
        let (tw, th) = recommend_stream_resolution(2560, 1600);
        assert_eq!(th, 1080);
        assert_eq!(tw % 2, 0);

        // Live 75% and 50% battery scaling
        assert_eq!(apply_resolution_scale(1920, 1080, 75), (1440, 810));
        assert_eq!(apply_resolution_scale(1920, 1080, 50), (960, 540));
    }
}
