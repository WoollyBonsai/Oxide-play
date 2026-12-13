//! Interactive live streaming window (`winit` + `wgpu` GPU shader + HW/SW video decode + `gilrs`).

use crate::audio::AudioPlayer;
use crate::decoder::{DecodedFrame, DecoderPreference, VideoFrameDecoder};
use crate::gpu_renderer::{map_cursor_to_norm, GpuRenderer};
use crate::input_map::{keycode_to_scancode, sample_gamepad};
use crate::{CodecPreference, TrustMode};
use gilrs::ff::{BaseEffect, BaseEffectType, Effect, EffectBuilder, Replay, Ticks};
use gilrs::{EventType, GamepadId, Gilrs};
use oxide_protocol::{
    compute_auth_proof, decode_audio_datagram, encode_input_datagram, read_control_msg,
    write_control_msg, ControlMessage, DatagramKind, FrameReassembler, GamepadKind, InputDatagram,
    TouchContact, VideoCodec, PROTOCOL_VERSION,
};
use std::collections::{HashMap, HashSet};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, Notify};
use tracing::{info, warn};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{
    DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{CursorGrabMode, Fullscreen, Window, WindowId};

/// Events pushed from the async QUIC session task to the window thread.
#[derive(Debug)]
enum PlayerEvent {
    NewFrame,
    DecoderReady(&'static str),
    Stats { fps: f64, mbps: f64 },
    BitrateChanged(u32),
    Rtt(f64),
    Rumble { slot: u8, large: u8, small: u8 },
    Disconnected(String),
}

enum OutboundPacket {
    Control(ControlMessage),
    Datagram(InputDatagram),
}

#[allow(clippy::too_many_arguments)]
pub fn run_live_player(
    host: String,
    port: u16,
    trust_mode: TrustMode,
    username: String,
    password: String,
    start_locked: bool,
    enable_audio: bool,
    decoder_pref: DecoderPreference,
    codec_pref: CodecPreference,
) -> anyhow::Result<()> {
    let event_loop = EventLoop::<PlayerEvent>::with_user_event().build()?;
    let proxy = event_loop.create_proxy();

    let latest_frame: Arc<Mutex<Option<DecodedFrame>>> = Arc::new(Mutex::new(None));
    let last_clipboard = Arc::new(Mutex::new(String::new()));
    let (out_tx, out_rx) = mpsc::unbounded_channel::<OutboundPacket>();
    let (gpu_ctx_tx, gpu_ctx_rx) = std_mpsc::sync_channel::<Option<(wgpu::Device, wgpu::Queue)>>(1);

    let supported_codecs = match codec_pref {
        CodecPreference::H264 => vec![VideoCodec::H264],
        CodecPreference::Hevc => vec![VideoCodec::Hevc, VideoCodec::H264],
        CodecPreference::Auto => {
            #[cfg(windows)]
            {
                if decoder_pref != DecoderPreference::Sw {
                    vec![VideoCodec::H264, VideoCodec::Hevc]
                } else {
                    vec![VideoCodec::H264]
                }
            }
            #[cfg(not(windows))]
            {
                vec![VideoCodec::H264]
            }
        }
    };

    // Use a single Tokio runtime for both QUIC endpoint creation and the background stream loop;
    // dropping the creation runtime kills Quinn's UDP socket driver!
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let (endpoint, conn, send_stream, recv_stream, codec, stream_w, stream_h) = rt.block_on(async {
        let (endpoint, conn) = crate::connect_quic(&host, port, trust_mode).await?;
        let (mut send, mut recv) = conn.open_bi().await?;
        write_control_msg(
            &mut send,
            &ControlMessage::ClientHello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "oxide-client-player".into(),
                supported_codecs,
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

        let challenge_proof = compute_auth_proof(&nonce, &username, &password);
        write_control_msg(
            &mut send,
            &ControlMessage::AuthResponse {
                username,
                password,
                challenge_proof,
            },
        )
        .await?;

        match read_control_msg(&mut recv).await? {
            ControlMessage::SessionAccept {
                session_id,
                codec,
                width,
                height,
                fps,
            } => {
                info!(session_id, ?codec, width, height, fps, "live stream session accepted");
                write_control_msg(&mut send, &ControlMessage::RequestIdr).await?;
                Ok::<_, anyhow::Error>((endpoint, conn, send, recv, codec, width, height))
            }
            ControlMessage::SessionReject { reason } => {
                anyhow::bail!("host rejected session: {reason}");
            }
            other => anyhow::bail!("unexpected handshake message: {other:?}"),
        }
    })?;

    let frame_slot = Arc::clone(&latest_frame);
    let clip_net = Arc::clone(&last_clipboard);
    let audio_player = if enable_audio {
        AudioPlayer::try_new().map(Arc::new)
    } else {
        None
    };

    std::thread::spawn(move || {
        rt.block_on(async move {
            run_network_loop(
                endpoint,
                conn,
                send_stream,
                recv_stream,
                codec,
                decoder_pref,
                gpu_ctx_rx,
                out_rx,
                frame_slot,
                clip_net,
                audio_player,
                proxy,
            )
            .await;
        });
    });

    let mut app = PlayerApp::new(
        stream_w,
        stream_h,
        start_locked,
        latest_frame,
        last_clipboard,
        out_tx,
        Some(gpu_ctx_tx),
    );
    event_loop.run_app(&mut app)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_network_loop(
    endpoint: quinn::Endpoint,
    conn: quinn::Connection,
    mut send_stream: quinn::SendStream,
    mut recv_stream: quinn::RecvStream,
    codec: VideoCodec,
    decoder_pref: DecoderPreference,
    gpu_ctx_rx: std_mpsc::Receiver<Option<(wgpu::Device, wgpu::Queue)>>,
    mut out_rx: mpsc::UnboundedReceiver<OutboundPacket>,
    latest_frame: Arc<Mutex<Option<DecodedFrame>>>,
    last_clipboard: Arc<Mutex<String>>,
    audio_player: Option<Arc<AudioPlayer>>,
    proxy: EventLoopProxy<PlayerEvent>,
) {
    let conn_send = conn.clone();
    let (ctrl_send_tx, mut ctrl_send_rx) = mpsc::unbounded_channel::<ControlMessage>();
    let outbound_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(msg) = ctrl_send_rx.recv() => {
                    if write_control_msg(&mut send_stream, &msg).await.is_err() {
                        break;
                    }
                }
                Some(pkt) = out_rx.recv() => {
                    match pkt {
                        OutboundPacket::Control(msg) => {
                            if write_control_msg(&mut send_stream, &msg).await.is_err() {
                                break;
                            }
                        }
                        OutboundPacket::Datagram(input) => {
                            if let Ok(bytes) = encode_input_datagram(&input) {
                                if conn_send.send_datagram(bytes).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
                else => break,
            }
        }
    });

    let proxy_ctrl = proxy.clone();
    let clip_ctrl = Arc::clone(&last_clipboard);
    let ctrl_recv_task = tokio::spawn(async move {
        while let Ok(msg) = read_control_msg(&mut recv_stream).await {
            match msg {
                ControlMessage::GamepadRumble {
                    slot,
                    large_motor,
                    small_motor,
                } => {
                    let _ = proxy_ctrl.send_event(PlayerEvent::Rumble {
                        slot,
                        large: large_motor,
                        small: small_motor,
                    });
                }
                ControlMessage::Pong(sent_us) => {
                    let now_us = now_epoch_us();
                    let rtt_ms = now_us.saturating_sub(sent_us) as f64 / 1000.0;
                    let _ = proxy_ctrl.send_event(PlayerEvent::Rtt(rtt_ms));
                }
                ControlMessage::ClipboardText(text) => {
                    if text.len() <= 48 * 1024 {
                        {
                            let mut guard = clip_ctrl.lock().unwrap();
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
                _ => {}
            }
        }
    });

    let ctrl_ping_tx = ctrl_send_tx.clone();
    let ping_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            if ctrl_ping_tx
                .send(ControlMessage::Ping(now_epoch_us()))
                .is_err()
            {
                break;
            }
        }
    });

    let gpu_ctx = tokio::task::spawn_blocking(move || gpu_ctx_rx.recv().ok().flatten())
        .await
        .ok()
        .flatten();
    let async_wake = Arc::new(Notify::new());
    let async_wake_cb = Arc::clone(&async_wake);
    let mut decoder = match VideoFrameDecoder::new(
        codec,
        decoder_pref,
        gpu_ctx,
        Some(Box::new(move || async_wake_cb.notify_one())),
    ) {
        Ok(d) => d,
        Err(err) => {
            let _ = proxy.send_event(PlayerEvent::Disconnected(format!(
                "video decoder init failed: {err}"
            )));
            return;
        }
    };
    let _ = proxy.send_event(PlayerEvent::DecoderReady(decoder.backend_label()));

    let mut reassembler = FrameReassembler::default();
    let mut last_frame_id: Option<u32> = None;
    let mut stats_start = Instant::now();
    let mut frames_in_window = 0u64;
    let mut bytes_in_window = 0u64;
    let mut loss_events_in_window = 0u32;
    let mut clean_windows = 0u32;
    let mut adaptive_bitrate_kbps = 25_000u32;
    let mut last_audio_seq: Option<u32> = None;

    loop {
        tokio::select! {
            _ = async_wake.notified() => {
                if let Some(decoded) = decoder.poll_async_frame() {
                    *latest_frame.lock().unwrap() = Some(decoded);
                    let _ = proxy.send_event(PlayerEvent::NewFrame);
                }
            }
            dgram_res = conn.read_datagram() => match dgram_res {
                Ok(raw) => {
                    if raw.first().copied() == Some(DatagramKind::AudioFrame as u8) {
                        if let Some(player) = &audio_player {
                            if let Ok((_rate, seq, samples)) = decode_audio_datagram(&raw) {
                                let is_newer = match last_audio_seq {
                                    None => true,
                                    Some(prev) => (seq.wrapping_sub(prev) as i32) > 0,
                                };
                                if is_newer {
                                    last_audio_seq = Some(seq);
                                    player.push_48k_stereo(&samples);
                                }
                            }
                        }
                        continue;
                    }

                    if let Ok(Some(frame)) = reassembler.push_datagram(&raw) {
                        if let Some(prev) = last_frame_id {
                            if frame.frame_id > prev.saturating_add(1) && !frame.is_keyframe {
                                loss_events_in_window += 1;
                                let _ = ctrl_send_tx.send(ControlMessage::RequestIdr);
                            }
                        }
                        last_frame_id = Some(frame.frame_id);
                        frames_in_window += 1;
                        bytes_in_window += frame.data.len() as u64;
                        match decoder.decode_access_unit(&frame.data) {
                            Ok(Some(decoded)) => {
                                *latest_frame.lock().unwrap() = Some(decoded);
                                let _ = proxy.send_event(PlayerEvent::NewFrame);
                            }
                            Ok(None) => {}
                            Err(err) => {
                                warn!(error = %err, "video decode error");
                            }
                        }

                        let elapsed = stats_start.elapsed();
                        if elapsed >= Duration::from_secs(1) {
                            let secs = elapsed.as_secs_f64();
                            let fps = frames_in_window as f64 / secs;
                            let mbps = (bytes_in_window as f64 * 8.0) / (secs * 1_000_000.0);
                            let _ = proxy.send_event(PlayerEvent::Stats { fps, mbps });

                            if loss_events_in_window >= 3 {
                                clean_windows = 0;
                                let next_kbps = (adaptive_bitrate_kbps * 4 / 5).max(3_000);
                                if next_kbps < adaptive_bitrate_kbps {
                                    adaptive_bitrate_kbps = next_kbps;
                                    let _ = ctrl_send_tx.send(ControlMessage::SetBitrateKbps(next_kbps));
                                    let _ = proxy.send_event(PlayerEvent::BitrateChanged(next_kbps));
                                }
                            } else if loss_events_in_window == 0 {
                                clean_windows += 1;
                                if clean_windows >= 5 && adaptive_bitrate_kbps < 25_000 {
                                    clean_windows = 0;
                                    let next_kbps = ((adaptive_bitrate_kbps * 11) / 10).min(25_000);
                                    adaptive_bitrate_kbps = next_kbps;
                                    let _ = ctrl_send_tx.send(ControlMessage::SetBitrateKbps(next_kbps));
                                    let _ = proxy.send_event(PlayerEvent::BitrateChanged(next_kbps));
                                }
                            }

                            stats_start = Instant::now();
                            frames_in_window = 0;
                            bytes_in_window = 0;
                            loss_events_in_window = 0;
                        }
                    }
                }
                Err(err) => {
                    let _ = proxy.send_event(PlayerEvent::Disconnected(err.to_string()));
                    break;
                }
            }
        }
    }

    ping_task.abort();
    outbound_task.abort();
    ctrl_recv_task.abort();
    conn.close(0u32.into(), b"client_exit");
    endpoint.wait_idle().await;
}

fn now_epoch_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

struct PlayerApp {
    stream_w: u32,
    stream_h: u32,
    window: Option<Arc<Window>>,
    renderer: Option<GpuRenderer>,
    gpu_ctx_tx: Option<std_mpsc::SyncSender<Option<(wgpu::Device, wgpu::Queue)>>>,
    latest_frame: Arc<Mutex<Option<DecodedFrame>>>,
    current_frame: Option<DecodedFrame>,
    last_clipboard: Arc<Mutex<String>>,
    out_tx: mpsc::UnboundedSender<OutboundPacket>,
    seq: u32,
    buttons_mask: u8,
    pressed_keys: HashSet<(u16, bool)>,
    active_touches: HashMap<u64, TouchContact>,
    mouse_locked: bool,
    fullscreen: bool,
    start_locked: bool,
    target_bitrate_kbps: u32,
    decoder_label: &'static str,
    last_fps: f64,
    last_mbps: f64,
    last_rtt_ms: Option<f64>,
    gilrs: Option<Gilrs>,
    pad_slots: HashMap<GamepadId, u8>,
    rumble_effects: HashMap<u8, Effect>,
    last_gp_poll: Instant,
}

impl PlayerApp {
    fn new(
        stream_w: u32,
        stream_h: u32,
        start_locked: bool,
        latest_frame: Arc<Mutex<Option<DecodedFrame>>>,
        last_clipboard: Arc<Mutex<String>>,
        out_tx: mpsc::UnboundedSender<OutboundPacket>,
        gpu_ctx_tx: Option<std_mpsc::SyncSender<Option<(wgpu::Device, wgpu::Queue)>>>,
    ) -> Self {
        let gilrs = match Gilrs::new() {
            Ok(g) => Some(g),
            Err(err) => {
                warn!(error = %err, "physical gamepad polling (gilrs) unavailable");
                None
            }
        };

        let mut app = Self {
            stream_w,
            stream_h,
            window: None,
            renderer: None,
            gpu_ctx_tx,
            latest_frame,
            current_frame: None,
            last_clipboard,
            out_tx,
            seq: 1,
            buttons_mask: 0,
            pressed_keys: HashSet::new(),
            active_touches: HashMap::new(),
            mouse_locked: false,
            fullscreen: false,
            start_locked,
            target_bitrate_kbps: 25_000,
            decoder_label: "init",
            last_fps: 0.0,
            last_mbps: 0.0,
            last_rtt_ms: None,
            gilrs,
            pad_slots: HashMap::new(),
            rumble_effects: HashMap::new(),
            last_gp_poll: Instant::now(),
        };
        app.register_initial_gamepads();
        app
    }

    fn next_seq(&mut self) -> u32 {
        let s = self.seq;
        self.seq = self.seq.wrapping_add(1);
        s
    }

    fn register_initial_gamepads(&mut self) {
        let Some(gilrs) = &self.gilrs else {
            return;
        };
        let mut next_slot = 0u8;
        for (id, gp) in gilrs.gamepads() {
            if gp.is_connected() && next_slot < 4 {
                info!(slot = next_slot, name = gp.name(), "connected physical gamepad");
                self.pad_slots.insert(id, next_slot);
                let _ = self.out_tx.send(OutboundPacket::Control(
                    ControlMessage::GamepadConnect {
                        slot: next_slot,
                        kind: GamepadKind::Xbox360,
                    },
                ));
                next_slot += 1;
            }
        }
    }

    fn poll_gamepads(&mut self) {
        if self.last_gp_poll.elapsed() < Duration::from_millis(4) {
            return;
        }
        self.last_gp_poll = Instant::now();

        let mut dirty_slots = Vec::new();
        let mut connect_events = Vec::new();
        let mut disconnect_events = Vec::new();

        if let Some(gilrs) = &mut self.gilrs {
            while let Some(ev) = gilrs.next_event() {
                match ev.event {
                    EventType::Connected => {
                        if !self.pad_slots.contains_key(&ev.id) {
                            let used: Vec<u8> = self.pad_slots.values().copied().collect();
                            if let Some(free) = (0u8..4).find(|s| !used.contains(s)) {
                                self.pad_slots.insert(ev.id, free);
                                connect_events.push(free);
                            }
                        }
                    }
                    EventType::Disconnected => {
                        if let Some(slot) = self.pad_slots.remove(&ev.id) {
                            disconnect_events.push(slot);
                        }
                    }
                    _ => {
                        if let Some(&slot) = self.pad_slots.get(&ev.id) {
                            if !dirty_slots.contains(&(ev.id, slot)) {
                                dirty_slots.push((ev.id, slot));
                            }
                        }
                    }
                }
            }
        }

        for slot in connect_events {
            let _ = self.out_tx.send(OutboundPacket::Control(
                ControlMessage::GamepadConnect {
                    slot,
                    kind: GamepadKind::Xbox360,
                },
            ));
        }
        for slot in disconnect_events {
            self.rumble_effects.remove(&slot);
            let _ = self.out_tx.send(OutboundPacket::Control(
                ControlMessage::GamepadDisconnect { slot },
            ));
        }

        let mut snapshots = Vec::new();
        if let Some(gilrs) = &self.gilrs {
            for (id, slot) in dirty_slots {
                if let Some(gp) = gilrs.connected_gamepad(id) {
                    snapshots.push((slot, sample_gamepad(0, slot, &gp)));
                }
            }
        }
        for (_slot, mut pkt) in snapshots {
            let seq = self.next_seq();
            if let InputDatagram::GamepadState { seq: s, .. } = &mut pkt {
                *s = seq;
            }
            let _ = self.out_tx.send(OutboundPacket::Datagram(pkt));
        }
    }

    fn apply_rumble(&mut self, slot: u8, large: u8, small: u8) {
        let Some(gilrs) = &mut self.gilrs else {
            return;
        };
        let Some((&id, _)) = self.pad_slots.iter().find(|(_, &s)| s == slot) else {
            return;
        };

        self.rumble_effects.remove(&slot);
        if large == 0 && small == 0 {
            return;
        }
        let strong = ((large as f32 / 255.0) * u16::MAX as f32) as u16;
        let weak = ((small as f32 / 255.0) * u16::MAX as f32) as u16;
        let effect = EffectBuilder::new()
            .add_effect(BaseEffect {
                kind: BaseEffectType::Strong { magnitude: strong },
                scheduling: Replay {
                    play_for: Ticks::from_ms(300),
                    ..Default::default()
                },
                ..Default::default()
            })
            .add_effect(BaseEffect {
                kind: BaseEffectType::Weak { magnitude: weak },
                scheduling: Replay {
                    play_for: Ticks::from_ms(300),
                    ..Default::default()
                },
                ..Default::default()
            })
            .gamepads(&[id])
            .finish(gilrs);
        if let Ok(eff) = effect {
            let _ = eff.play();
            self.rumble_effects.insert(slot, eff);
        }
    }

    fn set_mouse_lock(&mut self, locked: bool) {
        let Some(window) = &self.window else {
            return;
        };
        if locked {
            let ok = window
                .set_cursor_grab(CursorGrabMode::Locked)
                .or_else(|_| window.set_cursor_grab(CursorGrabMode::Confined))
                .is_ok();
            window.set_cursor_visible(!ok);
            self.mouse_locked = ok;
        } else {
            let _ = window.set_cursor_grab(CursorGrabMode::None);
            window.set_cursor_visible(true);
            self.mouse_locked = false;
        }
        self.update_title();
    }

    fn release_all_inputs(&mut self) {
        if self.mouse_locked {
            self.set_mouse_lock(false);
        }
        if self.buttons_mask != 0 {
            self.buttons_mask = 0;
            let seq = self.next_seq();
            let _ = self.out_tx.send(OutboundPacket::Datagram(
                InputDatagram::MouseRelative {
                    seq,
                    dx: 0,
                    dy: 0,
                    wheel_x: 0,
                    wheel_y: 0,
                    buttons_mask: 0,
                },
            ));
        }
        let keys: Vec<(u16, bool)> = self.pressed_keys.drain().collect();
        for (scancode, extended) in keys {
            let seq = self.next_seq();
            let _ = self.out_tx.send(OutboundPacket::Datagram(
                InputDatagram::KeyboardScancode {
                    seq,
                    scancode,
                    extended,
                    pressed: false,
                },
            ));
        }
    }

    fn update_title(&self) {
        if let Some(window) = &self.window {
            let mode = if self.mouse_locked {
                "FPS Locked (F8: unlock | F11: fullscreen)"
            } else {
                "Desktop (F8: FPS Lock | F11: fullscreen)"
            };
            let rtt_part = match self.last_rtt_ms {
                Some(rtt) => format!(" | {rtt:.1} ms"),
                None => String::new(),
            };
            window.set_title(&format!(
                "Oxide-play — {}x{} [{}] | {:.1} fps | {:.2} Mbps (cap {}M F6/F7){rtt_part} | {mode}",
                self.stream_w,
                self.stream_h,
                self.decoder_label,
                self.last_fps,
                self.last_mbps,
                self.target_bitrate_kbps / 1000
            ));
        }
    }

    fn toggle_fullscreen(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        self.fullscreen = !self.fullscreen;
        if self.fullscreen {
            window.set_fullscreen(Some(Fullscreen::Borderless(None)));
        } else {
            window.set_fullscreen(None);
        }
    }

    fn draw(&mut self) {
        let latest = self.latest_frame.lock().unwrap().take();
        if let Some(frame) = latest {
            self.stream_w = frame.width as u32;
            self.stream_h = frame.height as u32;
            self.current_frame = Some(frame);
            if let Some(renderer) = &mut self.renderer {
                renderer.render(self.current_frame.as_ref());
                return;
            }
        }
        if let Some(renderer) = &mut self.renderer {
            renderer.render(self.current_frame.as_ref());
        }
    }
}

impl ApplicationHandler<PlayerEvent> for PlayerApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("Oxide-play — Connecting...")
            .with_inner_size(LogicalSize::new(
                self.stream_w.clamp(640, 1600),
                self.stream_h.clamp(480, 900),
            ));
        let window = Arc::new(event_loop.create_window(attrs).expect("create window"));
        let renderer = GpuRenderer::new(window.clone(), self.stream_w, self.stream_h)
            .expect("initialize wgpu GPU renderer");
        if let Some(tx) = self.gpu_ctx_tx.take() {
            let _ = tx.send(renderer.video_context());
        }
        window.request_redraw();
        self.window = Some(window);
        self.renderer = Some(renderer);
        self.update_title();
        if self.start_locked {
            self.set_mouse_lock(true);
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: PlayerEvent) {
        match event {
            PlayerEvent::NewFrame => {
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            PlayerEvent::DecoderReady(label) => {
                self.decoder_label = label;
                self.update_title();
            }
            PlayerEvent::Stats { fps, mbps } => {
                self.last_fps = fps;
                self.last_mbps = mbps;
                self.update_title();
            }
            PlayerEvent::BitrateChanged(kbps) => {
                self.target_bitrate_kbps = kbps;
                self.update_title();
            }
            PlayerEvent::Rtt(rtt_ms) => {
                self.last_rtt_ms = Some(rtt_ms);
                self.update_title();
            }
            PlayerEvent::Rumble { slot, large, small } => {
                self.apply_rumble(slot, large, small);
            }
            PlayerEvent::Disconnected(reason) => {
                warn!(%reason, "stream disconnected");
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                self.release_all_inputs();
                event_loop.exit();
            }
            WindowEvent::Focused(true) => {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    if let Ok(text) = cb.get_text() {
                        if !text.is_empty() && text.len() <= 48 * 1024 {
                            let changed = {
                                let mut guard = self.last_clipboard.lock().unwrap();
                                if *guard != text {
                                    *guard = text.clone();
                                    true
                                } else {
                                    false
                                }
                            };
                            if changed {
                                let _ = self.out_tx.send(OutboundPacket::Control(
                                    ControlMessage::ClipboardText(text),
                                ));
                            }
                        }
                    }
                }
            }
            WindowEvent::Focused(false) => {
                self.release_all_inputs();
            }
            WindowEvent::Resized(new_size) => {
                if let Some(renderer) = &mut self.renderer {
                    renderer.resize(new_size.width, new_size.height);
                }
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                self.draw();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.repeat {
                    return;
                }
                if let PhysicalKey::Code(code) = event.physical_key {
                    if code == KeyCode::F6 && event.state == ElementState::Pressed {
                        self.target_bitrate_kbps =
                            self.target_bitrate_kbps.saturating_sub(5_000).max(2_000);
                        let _ = self.out_tx.send(OutboundPacket::Control(
                            ControlMessage::SetBitrateKbps(self.target_bitrate_kbps),
                        ));
                        self.update_title();
                        return;
                    }
                    if code == KeyCode::F7 && event.state == ElementState::Pressed {
                        self.target_bitrate_kbps =
                            (self.target_bitrate_kbps + 5_000).min(100_000);
                        let _ = self.out_tx.send(OutboundPacket::Control(
                            ControlMessage::SetBitrateKbps(self.target_bitrate_kbps),
                        ));
                        self.update_title();
                        return;
                    }
                    if code == KeyCode::F8 && event.state == ElementState::Pressed {
                        self.set_mouse_lock(!self.mouse_locked);
                        return;
                    }
                    if code == KeyCode::F9 && event.state == ElementState::Pressed {
                        let _ = self
                            .out_tx
                            .send(OutboundPacket::Control(ControlMessage::RequestIdr));
                        return;
                    }
                    if code == KeyCode::F11 && event.state == ElementState::Pressed {
                        self.toggle_fullscreen();
                        return;
                    }
                    if let Some((scancode, extended)) = keycode_to_scancode(code) {
                        let pressed = event.state == ElementState::Pressed;
                        if pressed {
                            self.pressed_keys.insert((scancode, extended));
                        } else {
                            self.pressed_keys.remove(&(scancode, extended));
                        }
                        let seq = self.next_seq();
                        let _ = self.out_tx.send(OutboundPacket::Datagram(
                            InputDatagram::KeyboardScancode {
                                seq,
                                scancode,
                                extended,
                                pressed,
                            },
                        ));
                    }
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let bit = match button {
                    MouseButton::Left => 0x01,
                    MouseButton::Right => 0x02,
                    MouseButton::Middle => 0x04,
                    MouseButton::Back => 0x08,
                    MouseButton::Forward => 0x10,
                    _ => 0,
                };
                if bit != 0 {
                    if state == ElementState::Pressed {
                        self.buttons_mask |= bit;
                    } else {
                        self.buttons_mask &= !bit;
                    }
                    let seq = self.next_seq();
                    let _ = self.out_tx.send(OutboundPacket::Datagram(
                        InputDatagram::MouseRelative {
                            seq,
                            dx: 0,
                            dy: 0,
                            wheel_x: 0,
                            wheel_y: 0,
                            buttons_mask: self.buttons_mask,
                        },
                    ));
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (wx, wy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x.round() as i16, y.round() as i16),
                    MouseScrollDelta::PixelDelta(pos) => (
                        (pos.x / 20.0).round() as i16,
                        (pos.y / 20.0).round() as i16,
                    ),
                };
                if wx != 0 || wy != 0 {
                    let seq = self.next_seq();
                    let _ = self.out_tx.send(OutboundPacket::Datagram(
                        InputDatagram::MouseRelative {
                            seq,
                            dx: 0,
                            dy: 0,
                            wheel_x: wx,
                            wheel_y: wy,
                            buttons_mask: self.buttons_mask,
                        },
                    ));
                }
            }
            WindowEvent::CursorMoved { position, .. } if !self.mouse_locked => {
                if let Some(w) = &self.window {
                    let size = w.inner_size();
                    if size.width > 0 && size.height > 0 {
                        let (x_norm, y_norm) = map_cursor_to_norm(
                            position.x,
                            position.y,
                            size.width,
                            size.height,
                            self.stream_w,
                            self.stream_h,
                        );
                        let seq = self.next_seq();
                        let _ = self.out_tx.send(OutboundPacket::Datagram(
                            InputDatagram::MouseAbsolute {
                                seq,
                                x_norm,
                                y_norm,
                                buttons_mask: self.buttons_mask,
                            },
                        ));
                    }
                }
            }
            WindowEvent::Touch(touch) => {
                if let Some(w) = &self.window {
                    let size = w.inner_size();
                    if size.width > 0 && size.height > 0 {
                        let (x_norm, y_norm) = map_cursor_to_norm(
                            touch.location.x,
                            touch.location.y,
                            size.width,
                            size.height,
                            self.stream_w,
                            self.stream_h,
                        );
                        let phase = match touch.phase {
                            TouchPhase::Started => 0,
                            TouchPhase::Moved => 1,
                            TouchPhase::Ended | TouchPhase::Cancelled => 2,
                        };
                        let contact = TouchContact {
                            id: (touch.id as u32).saturating_add(1),
                            x_norm,
                            y_norm,
                            phase,
                        };
                        if phase == 2 {
                            self.active_touches.remove(&touch.id);
                        } else {
                            self.active_touches.insert(touch.id, contact);
                        }
                        let mut contacts: Vec<TouchContact> =
                            self.active_touches.values().copied().collect();
                        if phase == 2 {
                            contacts.push(contact);
                        }
                        let seq = self.next_seq();
                        let _ = self.out_tx.send(OutboundPacket::Datagram(
                            InputDatagram::TouchFrame { seq, contacts },
                        ));
                    }
                }
            }
            _ => {}
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: DeviceId,
        event: DeviceEvent,
    ) {
        if !self.mouse_locked {
            return;
        }
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            let ix = dx.round() as i32;
            let iy = dy.round() as i32;
            if ix != 0 || iy != 0 {
                let seq = self.next_seq();
                let _ = self.out_tx.send(OutboundPacket::Datagram(
                    InputDatagram::MouseRelative {
                        seq,
                        dx: ix,
                        dy: iy,
                        wheel_x: 0,
                        wheel_y: 0,
                        buttons_mask: self.buttons_mask,
                    },
                ));
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.poll_gamepads();
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(8),
        ));
    }
}
