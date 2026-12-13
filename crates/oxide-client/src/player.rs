//! Interactive live streaming window (`winit` + `softbuffer` + `OpenH264` + `gilrs`).

use crate::audio::AudioPlayer;
use crate::decoder::{DecodedFrame, H264FrameDecoder};
use crate::input_map::{keycode_to_scancode, sample_gamepad};
use gilrs::ff::{BaseEffect, BaseEffectType, Effect, EffectBuilder, Replay, Ticks};
use gilrs::{EventType, GamepadId, Gilrs};
use oxide_protocol::{
    decode_audio_datagram, encode_input_datagram, read_control_msg, write_control_msg,
    ControlMessage, DatagramKind, FrameReassembler, GamepadKind, InputDatagram, VideoCodec,
    PROTOCOL_VERSION,
};
use softbuffer::{Context, Surface};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{info, warn};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{CursorGrabMode, Fullscreen, Window, WindowId};

/// Events pushed from the async QUIC session task to the window thread.
#[derive(Debug)]
enum PlayerEvent {
    NewFrame,
    Stats { fps: f64, mbps: f64 },
    Rumble { slot: u8, large: u8, small: u8 },
    Disconnected(String),
}

enum OutboundPacket {
    Control(ControlMessage),
    Datagram(InputDatagram),
}

pub fn run_live_player(
    host: String,
    port: u16,
    expected_fp: Option<[u8; 32]>,
    username: String,
    password: String,
    start_locked: bool,
    enable_audio: bool,
) -> anyhow::Result<()> {
    let event_loop = EventLoop::<PlayerEvent>::with_user_event().build()?;
    let proxy = event_loop.create_proxy();

    let latest_frame: Arc<Mutex<Option<DecodedFrame>>> = Arc::new(Mutex::new(None));
    let (out_tx, out_rx) = mpsc::unbounded_channel::<OutboundPacket>();

    // Use a single Tokio runtime for both QUIC endpoint creation and the background stream loop;
    // dropping the creation runtime kills Quinn's UDP socket driver!
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let (endpoint, conn, send_stream, recv_stream, stream_w, stream_h) = rt.block_on(async {
        let (endpoint, conn) = crate::connect_quic(&host, port, expected_fp).await?;
        let (mut send, mut recv) = conn.open_bi().await?;
        write_control_msg(
            &mut send,
            &ControlMessage::ClientHello {
                protocol_version: PROTOCOL_VERSION,
                client_name: "oxide-client-player".into(),
                supported_codecs: vec![VideoCodec::H264],
                preferred_width: 1920,
                preferred_height: 1080,
                preferred_fps: 60,
            },
        )
        .await?;

        let _challenge = match read_control_msg(&mut recv).await? {
            ControlMessage::AuthChallenge { nonce } => nonce,
            other => anyhow::bail!("expected AuthChallenge, got {other:?}"),
        };

        write_control_msg(
            &mut send,
            &ControlMessage::AuthResponse { username, password },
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
                Ok::<_, anyhow::Error>((endpoint, conn, send, recv, width, height))
            }
            ControlMessage::SessionReject { reason } => {
                anyhow::bail!("host rejected session: {reason}");
            }
            other => anyhow::bail!("unexpected handshake message: {other:?}"),
        }
    })?;

    let (send_stream, recv_stream, stream_w, stream_h) = (send_stream, recv_stream, stream_w, stream_h);
    let frame_slot = Arc::clone(&latest_frame);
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
                out_rx,
                frame_slot,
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
        out_tx,
    );
    event_loop.run_app(&mut app)?;
    Ok(())
}

async fn run_network_loop(
    endpoint: quinn::Endpoint,
    conn: quinn::Connection,
    mut send_stream: quinn::SendStream,
    mut recv_stream: quinn::RecvStream,
    mut out_rx: mpsc::UnboundedReceiver<OutboundPacket>,
    latest_frame: Arc<Mutex<Option<DecodedFrame>>>,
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
    let ctrl_recv_task = tokio::spawn(async move {
        while let Ok(msg) = read_control_msg(&mut recv_stream).await {
            if let ControlMessage::GamepadRumble {
                slot,
                large_motor,
                small_motor,
            } = msg
            {
                let _ = proxy_ctrl.send_event(PlayerEvent::Rumble {
                    slot,
                    large: large_motor,
                    small: small_motor,
                });
            }
        }
    });

    let mut decoder = match H264FrameDecoder::new() {
        Ok(d) => d,
        Err(err) => {
            let _ = proxy.send_event(PlayerEvent::Disconnected(format!("H264 decoder init failed: {err}")));
            return;
        }
    };
    let mut reassembler = FrameReassembler::default();
    let mut last_frame_id: Option<u32> = None;
    let mut stats_start = Instant::now();
    let mut frames_in_window = 0u64;
    let mut bytes_in_window = 0u64;

    let mut last_audio_seq: Option<u32> = None;

    loop {
        match conn.read_datagram().await {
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
                            warn!(error = %err, "H264 decode error");
                        }
                    }

                    let elapsed = stats_start.elapsed();
                    if elapsed >= Duration::from_secs(1) {
                        let secs = elapsed.as_secs_f64();
                        let fps = frames_in_window as f64 / secs;
                        let mbps = (bytes_in_window as f64 * 8.0) / (secs * 1_000_000.0);
                        let _ = proxy.send_event(PlayerEvent::Stats { fps, mbps });
                        stats_start = Instant::now();
                        frames_in_window = 0;
                        bytes_in_window = 0;
                    }
                }
            }
            Err(err) => {
                let _ = proxy.send_event(PlayerEvent::Disconnected(err.to_string()));
                break;
            }
        }
    }

    outbound_task.abort();
    ctrl_recv_task.abort();
    conn.close(0u32.into(), b"client_exit");
    endpoint.wait_idle().await;
}

struct PlayerApp {
    stream_w: u32,
    stream_h: u32,
    window: Option<Rc<Window>>,
    surface: Option<Surface<Rc<Window>, Rc<Window>>>,
    latest_frame: Arc<Mutex<Option<DecodedFrame>>>,
    current_frame: Option<DecodedFrame>,
    out_tx: mpsc::UnboundedSender<OutboundPacket>,
    seq: u32,
    buttons_mask: u8,
    mouse_locked: bool,
    fullscreen: bool,
    start_locked: bool,
    last_fps: f64,
    last_mbps: f64,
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
        out_tx: mpsc::UnboundedSender<OutboundPacket>,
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
            surface: None,
            latest_frame,
            current_frame: None,
            out_tx,
            seq: 1,
            buttons_mask: 0,
            mouse_locked: false,
            fullscreen: false,
            start_locked,
            last_fps: 0.0,
            last_mbps: 0.0,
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

    fn update_title(&self) {
        if let Some(window) = &self.window {
            let mode = if self.mouse_locked {
                "FPS Locked (F8: unlock | F11: fullscreen)"
            } else {
                "Desktop (F8: FPS Lock | F11: fullscreen)"
            };
            window.set_title(&format!(
                "Oxide-play — {}x{} | {:.1} fps | {:.2} Mbps | {mode}",
                self.stream_w, self.stream_h, self.last_fps, self.last_mbps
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
        if let Some(latest) = self.latest_frame.lock().unwrap().take() {
            self.stream_w = latest.width as u32;
            self.stream_h = latest.height as u32;
            self.current_frame = Some(latest);
        }

        let (Some(window), Some(surface)) = (&self.window, &mut self.surface) else {
            return;
        };

        let size = window.inner_size();
        let (Some(win_w), Some(win_h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            return;
        };

        if surface.resize(win_w, win_h).is_err() {
            return;
        }
        let Ok(mut buffer) = surface.buffer_mut() else {
            return;
        };

        // On Wayland, winit windows stay unmapped until at least one buffer is committed.
        let Some(frame) = &self.current_frame else {
            buffer.fill(0x0012_1214);
            let _ = buffer.present();
            return;
        };

        let dst_w = win_w.get() as usize;
        let dst_h = win_h.get() as usize;

        if dst_w == frame.width && dst_h == frame.height {
            buffer.copy_from_slice(&frame.pixels);
        } else {
            // Fast nearest-neighbor scaling keeps UI responsive even on large monitors.
            for dy in 0..dst_h {
                let sy = (dy * frame.height) / dst_h;
                let src_row = &frame.pixels[sy * frame.width..(sy + 1) * frame.width];
                let dst_row = &mut buffer[dy * dst_w..(dy + 1) * dst_w];
                for dx in 0..dst_w {
                    let sx = (dx * frame.width) / dst_w;
                    dst_row[dx] = src_row[sx];
                }
            }
        }
        let _ = buffer.present();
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
        let window = Rc::new(event_loop.create_window(attrs).expect("create window"));
        let context = Context::new(window.clone()).expect("softbuffer context");
        let surface = Surface::new(&context, window.clone()).expect("softbuffer surface");
        window.request_redraw();
        self.window = Some(window);
        self.surface = Some(surface);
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
            PlayerEvent::Stats { fps, mbps } => {
                self.last_fps = fps;
                self.last_mbps = mbps;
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
                event_loop.exit();
            }
            WindowEvent::RedrawRequested => {
                self.draw();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.repeat {
                    return;
                }
                if let PhysicalKey::Code(code) = event.physical_key {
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
                        let seq = self.next_seq();
                        let _ = self.out_tx.send(OutboundPacket::Datagram(
                            InputDatagram::KeyboardScancode {
                                seq,
                                scancode,
                                extended,
                                pressed: event.state == ElementState::Pressed,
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
                        let x_norm = ((position.x / size.width as f64).clamp(0.0, 1.0) * 65535.0)
                            .round() as u16;
                        let y_norm = ((position.y / size.height as f64).clamp(0.0, 1.0) * 65535.0)
                            .round() as u16;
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
