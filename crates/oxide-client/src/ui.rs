//! Lightweight native Rust (`eframe`/`egui`) launcher UI for `oxide-client`.

use crate::decoder::DecoderPreference;
use crate::known_hosts::{ClientProfiles, KnownHosts};
use crate::warp::{global_warp, CloudflareWarpService, WarpStatus};
use crate::{discover_hosts, CodecPreference};
use eframe::egui;
use oxide_protocol::{DiscoveryBeacon, DEFAULT_DISCOVERY_PORT, DEFAULT_PORT};
use std::net::SocketAddr;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiTrustChoice {
    AutoPasswordAuth,
    StrictKnownHostsOrPin,
    InsecureTofu,
}

enum BgEvent {
    DiscoveryDone(Result<Vec<(SocketAddr, DiscoveryBeacon)>, String>),
    SessionEnded(Result<(), String>),
    WarpFinished(Result<SocketAddr, String>),
}

pub fn run_client_ui() -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([720.0, 620.0])
            .with_min_inner_size([560.0, 480.0])
            .with_title("Oxide-play Client Launcher"),
        ..Default::default()
    };

    eframe::run_native(
        "Oxide-play Client",
        options,
        Box::new(|_cc| Ok(Box::new(ClientUiApp::new()))),
    )
    .map_err(|e| anyhow::anyhow!("client UI error: {e}"))
}

struct ClientUiApp {
    host: String,
    port: u16,
    username: String,
    password: String,
    show_password: bool,
    fingerprint: String,
    trust_choice: UiTrustChoice,
    decoder_pref: DecoderPreference,
    codec_pref: CodecPreference,
    enable_audio: bool,
    lock_mouse: bool,
    preferred_width: u32,
    preferred_height: u32,
    preferred_fps: u32,
    warp_enabled: bool,
    warp_use_http2: bool,
    warp_busy: bool,
    broadcast_target: String,
    discovered: Vec<(SocketAddr, DiscoveryBeacon)>,
    known_hosts: KnownHosts,
    profiles: ClientProfiles,
    scanning: bool,
    streaming: bool,
    status_banner: String,
    bg_tx: mpsc::Sender<BgEvent>,
    bg_rx: mpsc::Receiver<BgEvent>,
}

impl ClientUiApp {
    fn new() -> Self {
        let (bg_tx, bg_rx) = mpsc::channel();
        let known_hosts = KnownHosts::load(&KnownHosts::default_path());
        let profiles = ClientProfiles::load(&ClientProfiles::default_path());

        let host = if profiles.last_host.is_empty() {
            "127.0.0.1".into()
        } else {
            profiles.last_host.clone()
        };
        let port = profiles.last_port.unwrap_or(DEFAULT_PORT);
        let username = if profiles.default_username.is_empty() {
            std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .unwrap_or_else(|_| "player".into())
        } else {
            profiles.default_username.clone()
        };

        let enable_warp_on_boot = profiles.warp_enabled && CloudflareWarpService::is_supported();
        let warp_use_http2 = profiles.warp_use_http2;
        let preferred_width = profiles.preferred_width;
        let preferred_height = profiles.preferred_height;
        let preferred_fps = profiles.preferred_fps.clamp(15, 240);

        let mut app = Self {
            host,
            port,
            username,
            password: String::new(),
            show_password: false,
            fingerprint: String::new(),
            trust_choice: UiTrustChoice::AutoPasswordAuth,
            decoder_pref: DecoderPreference::Auto,
            codec_pref: CodecPreference::Auto,
            enable_audio: true,
            lock_mouse: false,
            preferred_width,
            preferred_height,
            preferred_fps,
            warp_enabled: enable_warp_on_boot,
            warp_use_http2,
            warp_busy: false,
            broadcast_target: format!("255.255.255.255:{DEFAULT_DISCOVERY_PORT}"),
            discovered: Vec::new(),
            known_hosts,
            profiles,
            scanning: false,
            streaming: false,
            status_banner:
                "Scan LAN or enter host IP + your username & password, then click Connect & Play."
                    .into(),
            bg_tx,
            bg_rx,
        };
        if enable_warp_on_boot {
            app.start_warp();
        }
        app
    }

    fn save_profile(&mut self) {
        self.profiles.default_username = self.username.trim().to_string();
        self.profiles.last_host = self.host.trim().to_string();
        self.profiles.last_port = Some(self.port);
        self.profiles.setup_completed = true;
        self.profiles.warp_enabled = self.warp_enabled;
        self.profiles.warp_use_http2 = self.warp_use_http2;
        self.profiles.preferred_width = self.preferred_width;
        self.profiles.preferred_height = self.preferred_height;
        self.profiles.preferred_fps = self.preferred_fps;
        let _ = self.profiles.save(&ClientProfiles::default_path());
    }

    fn start_warp(&mut self) {
        if self.warp_busy {
            return;
        }
        self.warp_enabled = true;
        self.warp_busy = true;
        self.save_profile();
        self.status_banner = "Connecting to Cloudflare 1.1.1.1 WARP...".into();
        let use_http2 = self.warp_use_http2;
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let res = global_warp().start(use_http2).map_err(|e| e.to_string());
            let _ = tx.send(BgEvent::WarpFinished(res));
        });
    }

    fn stop_warp(&mut self) {
        self.warp_enabled = false;
        self.warp_busy = false;
        self.save_profile();
        global_warp().stop();
        self.status_banner = "1.1.1.1 WARP disconnected.".into();
    }

    fn start_scan(&mut self) {
        if self.scanning {
            return;
        }
        let target: SocketAddr = match self.broadcast_target.trim().parse() {
            Ok(addr) => addr,
            Err(err) => {
                self.status_banner = format!("Invalid broadcast address: {err}");
                return;
            }
        };
        self.scanning = true;
        self.status_banner = format!("Scanning {target}...");
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let res = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())
                .and_then(|rt| rt.block_on(discover_hosts(target)).map_err(|e| e.to_string()));
            let _ = tx.send(BgEvent::DiscoveryDone(res));
        });
    }

    fn launch_player(&mut self) {
        if self.streaming {
            return;
        }
        if self.host.trim().is_empty()
            || self.username.trim().is_empty()
            || self.password.is_empty()
        {
            self.status_banner = "Host IP, username, and password are required.".into();
            return;
        }

        if self.warp_enabled {
            let snap = global_warp().snapshot();
            match snap.status {
                WarpStatus::Connected if snap.socks_port > 0 => {}
                WarpStatus::Connecting => {
                    self.status_banner =
                        "1.1.1.1 WARP is still connecting — wait a moment and click Connect & Play again."
                            .into();
                    return;
                }
                _ => {
                    self.status_banner =
                        "1.1.1.1 WARP is enabled but not connected; click WARP toggle to retry or turn WARP off."
                            .into();
                    return;
                }
            }
        }

        self.save_profile();

        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(err) => {
                self.status_banner = format!("Failed locating client binary: {err}");
                return;
            }
        };

        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--play")
            .arg("--host")
            .arg(self.host.trim())
            .arg("--port")
            .arg(self.port.to_string())
            .arg("--user")
            .arg(self.username.trim())
            .arg("--fps")
            .arg(self.preferred_fps.clamp(15, 240).to_string())
            .env("OXIDE_PASSWORD", &self.password);

        if self.preferred_width >= 320 && self.preferred_height >= 240 {
            cmd.args([
                "--width",
                &(self.preferred_width & !1).to_string(),
                "--height",
                &(self.preferred_height & !1).to_string(),
            ]);
        }

        if self.warp_enabled {
            if let Some(socks_addr) = global_warp().snapshot().socks_addr() {
                cmd.args(["--socks5", &socks_addr.to_string()]);
            }
        }

        match self.decoder_pref {
            DecoderPreference::Auto => cmd.args(["--decoder", "auto"]),
            DecoderPreference::Hw => cmd.args(["--decoder", "hw"]),
            DecoderPreference::Sw => cmd.args(["--decoder", "sw"]),
        };
        match self.codec_pref {
            CodecPreference::Auto => cmd.args(["--codec", "auto"]),
            CodecPreference::H264 => cmd.args(["--codec", "h264"]),
            CodecPreference::Hevc => cmd.args(["--codec", "hevc"]),
        };

        if !self.enable_audio {
            cmd.arg("--no-audio");
        }
        if self.lock_mouse {
            cmd.arg("--lock-mouse");
        }

        match self.trust_choice {
            UiTrustChoice::AutoPasswordAuth => {}
            UiTrustChoice::StrictKnownHostsOrPin => {
                let fp_trimmed = self.fingerprint.trim();
                if !fp_trimmed.is_empty() {
                    cmd.args(["--fingerprint", fp_trimmed]);
                } else {
                    cmd.arg("--strict-pin");
                }
            }
            UiTrustChoice::InsecureTofu => {
                cmd.arg("--insecure-tofu");
            }
        }

        cmd.stdout(Stdio::null()).stderr(Stdio::piped());

        self.streaming = true;
        self.status_banner = format!(
            "Connecting & verifying password over TLS 1.3 with {}:{}...",
            self.host.trim(),
            self.port
        );
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let outcome = match cmd.output() {
                Ok(out) if out.status.success() => Ok(()),
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    let msg = stderr
                        .lines()
                        .rev()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("stream exited with error")
                        .to_string();
                    Err(msg)
                }
                Err(err) => Err(err.to_string()),
            };
            let _ = tx.send(BgEvent::SessionEnded(outcome));
        });
    }
}

impl eframe::App for ClientUiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        while let Ok(ev) = self.bg_rx.try_recv() {
            match ev {
                BgEvent::DiscoveryDone(Ok(list)) => {
                    self.scanning = false;
                    self.status_banner = if list.is_empty() {
                        "No Oxide-play hosts responded on LAN.".into()
                    } else {
                        format!("Found {} host(s) on LAN. Click one to select it.", list.len())
                    };
                    self.discovered = list;
                }
                BgEvent::DiscoveryDone(Err(err)) => {
                    self.scanning = false;
                    self.status_banner = format!("Discovery failed: {err}");
                }
                BgEvent::SessionEnded(Ok(())) => {
                    self.streaming = false;
                    self.known_hosts = KnownHosts::load(&KnownHosts::default_path());
                    self.status_banner = "Stream session closed cleanly.".into();
                }
                BgEvent::SessionEnded(Err(err)) => {
                    self.streaming = false;
                    self.known_hosts = KnownHosts::load(&KnownHosts::default_path());
                    self.status_banner = format!("Connection failed: {err}");
                }
                BgEvent::WarpFinished(Ok(addr)) => {
                    self.warp_busy = false;
                    let snap = global_warp().snapshot();
                    self.status_banner = format!(
                        "1.1.1.1 WARP connected ({}, socks5://{addr}).",
                        snap.active_transport
                    );
                }
                BgEvent::WarpFinished(Err(err)) => {
                    self.warp_busy = false;
                    self.warp_enabled = false;
                    self.save_profile();
                    self.status_banner = format!("1.1.1.1 WARP failed: {err}");
                }
            }
        }

        ui.ctx().request_repaint_after(Duration::from_millis(200));

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("Oxide-play Remote Gaming Client");
                ui.label("Single-port QUIC streaming with encrypted channel-bound password login");
                ui.add_space(6.0);

                if !self.profiles.setup_completed {
                    ui.group(|ui| {
                        ui.strong("Welcome! Set Your Default Username");
                        ui.small(
                            "Enter the username configured on your Windows host (we remember your username & last host locally, never your password).",
                        );
                        ui.horizontal(|ui| {
                            ui.label("Default Username:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.username)
                                    .desired_width(180.0),
                            );
                            if ui.button("Save Default").clicked() && !self.username.trim().is_empty()
                            {
                                self.save_profile();
                                self.status_banner = "Saved default client username.".into();
                            }
                            if ui.small_button("Dismiss").clicked() {
                                self.profiles.setup_completed = true;
                                let _ = self.profiles.save(&ClientProfiles::default_path());
                            }
                        });
                    });
                    ui.add_space(8.0);
                }

                ui.group(|ui| {
                    ui.strong("LAN Host Discovery");
                    ui.horizontal(|ui| {
                        ui.label("Broadcast Target:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.broadcast_target)
                                .desired_width(190.0),
                        );
                        ui.add_enabled_ui(!self.scanning, |ui| {
                            if ui.button("Scan LAN").clicked() {
                                self.start_scan();
                            }
                        });
                    });

                    if !self.discovered.is_empty() {
                        ui.separator();
                        for (peer, beacon) in &self.discovered {
                            let label = format!(
                                "{} — {}:{} ({}, {} fps)",
                                beacon.host_name,
                                peer.ip(),
                                beacon.game_port,
                                beacon.backend,
                                beacon.target_fps
                            );
                            if ui.button(label).clicked() {
                                self.host = peer.ip().to_string();
                                self.port = beacon.game_port;
                                self.fingerprint = beacon.fingerprint_hex.clone();
                                self.status_banner = format!(
                                    "Selected {} — enter your password and click Connect & Play.",
                                    beacon.host_name
                                );
                            }
                        }
                    }
                });

                ui.add_space(8.0);
                ui.group(|ui| {
                    ui.strong("Host Connection & Password Login");
                    egui::Grid::new("client_conn_grid")
                        .num_columns(2)
                        .spacing([12.0, 6.0])
                        .show(ui, |ui| {
                            ui.label("Host IP / Hostname:");
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.host)
                                        .desired_width(210.0),
                                );
                                ui.label("Port:");
                                ui.add(egui::DragValue::new(&mut self.port).range(1..=65535));
                            });
                            ui.end_row();

                            ui.label("Username:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.username)
                                    .desired_width(210.0),
                            );
                            ui.end_row();

                            ui.label("Password:");
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.password)
                                        .password(!self.show_password)
                                        .desired_width(210.0),
                                );
                                ui.checkbox(&mut self.show_password, "Show");
                            });
                            ui.end_row();
                        });
                });

                ui.add_space(8.0);
                ui.group(|ui| {
                    ui.strong("Cloudflare 1.1.1.1 WARP (Firewall / Campus Bypass)");
                    let snap = global_warp().snapshot();
                    ui.horizontal(|ui| {
                        let (btn_label, badge_color) = match snap.status {
                            WarpStatus::Connected => (
                                "WARP 1.1.1.1 ON",
                                egui::Color32::from_rgb(60, 200, 110),
                            ),
                            WarpStatus::Connecting => (
                                "WARP Connecting...",
                                egui::Color32::from_rgb(230, 180, 70),
                            ),
                            WarpStatus::Error => (
                                "WARP Error (Retry)",
                                egui::Color32::from_rgb(220, 90, 90),
                            ),
                            WarpStatus::Disconnected => (
                                "WARP OFF",
                                egui::Color32::from_rgb(160, 160, 160),
                            ),
                        };

                        let can_click = CloudflareWarpService::is_supported()
                            && !self.warp_busy
                            && snap.status != WarpStatus::Connecting;
                        ui.add_enabled_ui(can_click, |ui| {
                            if ui
                                .button(egui::RichText::new(btn_label).strong().color(badge_color))
                                .clicked()
                            {
                                if self.warp_enabled || snap.status == WarpStatus::Connected {
                                    self.stop_warp();
                                } else {
                                    self.start_warp();
                                }
                            }
                        });

                        let http2_enabled = snap.status == WarpStatus::Disconnected
                            || snap.status == WarpStatus::Error;
                        ui.add_enabled_ui(http2_enabled, |ui| {
                            if ui
                                .checkbox(
                                    &mut self.warp_use_http2,
                                    "HTTP/2 TCP 443 (Firewall-safe)",
                                )
                                .changed()
                            {
                                self.save_profile();
                            }
                        });
                    });

                    match snap.status {
                        WarpStatus::Connected => {
                            ui.small(format!(
                                "Tunnel active: {} via socks5://127.0.0.1:{} (all client QUIC traffic & DNS routed through 1.1.1.1 WARP)",
                                snap.active_transport, snap.socks_port
                            ));
                        }
                        WarpStatus::Connecting => {
                            ui.small("Establishing embedded usque MASQUE tunnel to 1.1.1.1...");
                        }
                        WarpStatus::Error => {
                            ui.colored_label(
                                egui::Color32::from_rgb(220, 110, 110),
                                format!("WARP error: {}", snap.last_error),
                            );
                        }
                        WarpStatus::Disconnected => {
                            if CloudflareWarpService::is_supported() {
                                ui.small("Enable to tunnel Oxide-play QUIC traffic through built-in 1.1.1.1 WARP without admin rights.");
                            } else {
                                ui.small("Built-in usque.exe WARP is bundled on Windows; on Linux/macOS pass --socks5 <addr>.");
                            }
                        }
                    }
                });

                ui.add_space(8.0);
                ui.group(|ui| {
                    ui.strong("Video Decoder, Codec & Input");
                    egui::Grid::new("client_perf_grid")
                        .num_columns(2)
                        .spacing([12.0, 6.0])
                        .show(ui, |ui| {
                            ui.label("Video Decoder:");
                            ui.horizontal(|ui| {
                                ui.radio_value(&mut self.decoder_pref, DecoderPreference::Auto, "Auto");
                                ui.radio_value(
                                    &mut self.decoder_pref,
                                    DecoderPreference::Hw,
                                    "Hardware Only",
                                );
                                ui.radio_value(
                                    &mut self.decoder_pref,
                                    DecoderPreference::Sw,
                                    "Software (OpenH264+GPU)",
                                );
                            });
                            ui.end_row();

                            ui.label("Codec Preference:");
                            ui.horizontal(|ui| {
                                ui.radio_value(&mut self.codec_pref, CodecPreference::Auto, "Auto");
                                ui.radio_value(&mut self.codec_pref, CodecPreference::H264, "H.264");
                                ui.radio_value(
                                    &mut self.codec_pref,
                                    CodecPreference::Hevc,
                                    "HEVC (H.265)",
                                );
                            });
                            ui.end_row();

                            ui.label("Stream Resolution:");
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    for (label, w, h) in [
                                        ("Native (Host)", 0u32, 0u32),
                                        ("1080p", 1920, 1080),
                                        ("720p", 1280, 720),
                                        ("540p", 960, 540),
                                    ] {
                                        let selected = self.preferred_width == w
                                            && self.preferred_height == h;
                                        if ui.selectable_label(selected, label).clicked() {
                                            self.preferred_width = w;
                                            self.preferred_height = h;
                                            self.save_profile();
                                        }
                                    }
                                    if ui
                                        .button("Match System")
                                        .on_hover_text("Set stream resolution to this monitor's physical resolution")
                                        .clicked()
                                    {
                                        let mon_opt = ui.ctx().input(|i| i.viewport().monitor_size);
                                        if let Some(mon) = mon_opt {
                                            let ppp = ui.ctx().pixels_per_point().max(1.0);
                                            let sys_w = ((mon.x * ppp).round() as u32 & !1).max(320);
                                            let sys_h = ((mon.y * ppp).round() as u32 & !1).max(240);
                                            self.preferred_width = sys_w;
                                            self.preferred_height = sys_h;
                                            self.save_profile();
                                            self.status_banner = format!(
                                                "Matched system display resolution: {sys_w}x{sys_h}"
                                            );
                                        }
                                    }
                                });
                                ui.horizontal(|ui| {
                                    ui.label("Custom:");
                                    let w_changed = ui
                                        .add(
                                            egui::DragValue::new(&mut self.preferred_width)
                                                .range(0..=7680)
                                                .speed(2),
                                        )
                                        .changed();
                                    ui.label("x");
                                    let h_changed = ui
                                        .add(
                                            egui::DragValue::new(&mut self.preferred_height)
                                                .range(0..=4320)
                                                .speed(2),
                                        )
                                        .changed();
                                    if w_changed || h_changed {
                                        self.preferred_width &= !1;
                                        self.preferred_height &= !1;
                                        self.save_profile();
                                    }
                                    if self.preferred_width == 0 || self.preferred_height == 0 {
                                        ui.small("(0x0 = host native)");
                                    } else {
                                        ui.small(format!(
                                            "({}x{} requested)",
                                            self.preferred_width, self.preferred_height
                                        ));
                                    }
                                });
                            });
                            ui.end_row();

                            ui.label("Preferred FPS:");
                            ui.horizontal(|ui| {
                                for fps in [30u32, 60, 120, 144] {
                                    if ui
                                        .selectable_label(self.preferred_fps == fps, format!("{fps}"))
                                        .clicked()
                                    {
                                        self.preferred_fps = fps;
                                        self.save_profile();
                                    }
                                }
                                if ui
                                    .add(
                                        egui::DragValue::new(&mut self.preferred_fps)
                                            .range(15..=240),
                                    )
                                    .changed()
                                {
                                    self.save_profile();
                                }
                            });
                            ui.end_row();

                            ui.label("Options:");
                            ui.horizontal(|ui| {
                                ui.checkbox(&mut self.enable_audio, "Audio Playback (48 kHz)");
                                ui.checkbox(&mut self.lock_mouse, "Start FPS Mouse Lock (F8)");
                            });
                            ui.end_row();
                        });
                });

                if !self.known_hosts.hosts.is_empty() {
                    ui.add_space(8.0);
                    ui.group(|ui| {
                        ui.strong("Recent Verified Hosts");
                        let entries: Vec<(String, String)> = self
                            .known_hosts
                            .hosts
                            .iter()
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        let mut forget_key: Option<String> = None;
                        for (addr, fp) in entries {
                            ui.horizontal(|ui| {
                                ui.monospace(&addr);
                                if ui.small_button("Select").clicked() {
                                    if let Some((h, p)) = addr.rsplit_once(':') {
                                        self.host = h.to_string();
                                        if let Ok(port) = p.parse::<u16>() {
                                            self.port = port;
                                        }
                                    } else {
                                        self.host = addr.clone();
                                    }
                                    self.fingerprint = fp.clone();
                                }
                                if ui.small_button("Forget").clicked() {
                                    forget_key = Some(addr);
                                }
                            });
                        }
                        if let Some(k) = forget_key {
                            self.known_hosts.hosts.remove(&k);
                            let _ = self.known_hosts.save(&KnownHosts::default_path());
                        }
                    });
                }

                ui.add_space(6.0);
                egui::CollapsingHeader::new("Advanced Security (Optional Fingerprint Pinning)")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.small(
                            "Default mode uses TLS 1.3 + channel-bound SCRAM mutual password verification automatically—no manual fingerprint needed.",
                        );
                        ui.horizontal(|ui| {
                            ui.radio_value(
                                &mut self.trust_choice,
                                UiTrustChoice::AutoPasswordAuth,
                                "Automatic (SCRAM Channel-Bound)",
                            );
                            ui.radio_value(
                                &mut self.trust_choice,
                                UiTrustChoice::StrictKnownHostsOrPin,
                                "Strict Pin",
                            );
                            ui.radio_value(
                                &mut self.trust_choice,
                                UiTrustChoice::InsecureTofu,
                                "Ignore Pin",
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.label("Optional SHA-256 Pin:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.fingerprint)
                                    .hint_text("Leave empty unless using Strict Pin")
                                    .desired_width(420.0),
                            );
                        });
                    });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!self.streaming, |ui| {
                        if ui
                            .button(egui::RichText::new("  Connect & Play  ").strong())
                            .clicked()
                        {
                            self.launch_player();
                        }
                    });
                    if self.streaming {
                        ui.label("Streaming window active...");
                    }
                });
                ui.small(&self.status_banner);
                ui.add_space(4.0);
                ui.small(
                    "In-stream hotkeys: F6/F7 bitrate down/up | F8 FPS mouse lock | F9 keyframe | F11 fullscreen",
                );
            });
        });
    }

    fn on_exit(&mut self) {
        global_warp().stop();
    }
}
