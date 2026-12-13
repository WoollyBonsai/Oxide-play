//! Lightweight native Rust (`eframe`/`egui`) launcher UI for `oxide-client`.

use crate::decoder::DecoderPreference;
use crate::known_hosts::KnownHosts;
use crate::{discover_hosts, CodecPreference};
use eframe::egui;
use oxide_protocol::{DiscoveryBeacon, DEFAULT_DISCOVERY_PORT, DEFAULT_PORT};
use std::net::SocketAddr;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiTrustChoice {
    PinnedOrKnown,
    TrustNew,
    InsecureTofu,
}

enum BgEvent {
    DiscoveryDone(Result<Vec<(SocketAddr, DiscoveryBeacon)>, String>),
    SessionEnded(Result<(), String>),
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
    fingerprint: String,
    trust_choice: UiTrustChoice,
    decoder_pref: DecoderPreference,
    codec_pref: CodecPreference,
    enable_audio: bool,
    lock_mouse: bool,
    broadcast_target: String,
    discovered: Vec<(SocketAddr, DiscoveryBeacon)>,
    known_hosts: KnownHosts,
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
        Self {
            host: "127.0.0.1".into(),
            port: DEFAULT_PORT,
            username: "woolly".into(),
            password: String::new(),
            fingerprint: String::new(),
            trust_choice: UiTrustChoice::PinnedOrKnown,
            decoder_pref: DecoderPreference::Auto,
            codec_pref: CodecPreference::Auto,
            enable_audio: true,
            lock_mouse: false,
            broadcast_target: format!("255.255.255.255:{DEFAULT_DISCOVERY_PORT}"),
            discovered: Vec::new(),
            known_hosts,
            scanning: false,
            streaming: false,
            status_banner: "Scan your LAN or enter host IP + credentials, then click Connect & Play.".into(),
            bg_tx,
            bg_rx,
        }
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
        if self.host.trim().is_empty() || self.username.trim().is_empty() || self.password.is_empty() {
            self.status_banner = "Host, username, and password are required.".into();
            return;
        }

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
            .env("OXIDE_PASSWORD", &self.password);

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

        let fp_trimmed = self.fingerprint.trim();
        if !fp_trimmed.is_empty() {
            cmd.args(["--fingerprint", fp_trimmed]);
        }
        match self.trust_choice {
            UiTrustChoice::PinnedOrKnown => {}
            UiTrustChoice::TrustNew => {
                cmd.arg("--trust");
            }
            UiTrustChoice::InsecureTofu => {
                cmd.arg("--insecure-tofu");
            }
        }

        cmd.stdout(Stdio::null()).stderr(Stdio::piped());

        self.streaming = true;
        self.status_banner = format!("Connecting to {}:{}...", self.host.trim(), self.port);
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
                        format!("Found {} host(s) on LAN.", list.len())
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
                    self.status_banner = format!("Connection error: {err}");
                }
            }
        }

        ui.ctx().request_repaint_after(Duration::from_millis(200));

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("Oxide-play Remote Gaming Client");
                ui.label("Single-port QUIC streaming with GPU YUV shaders & hardware video decode");
                ui.add_space(6.0);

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
                                self.trust_choice = UiTrustChoice::PinnedOrKnown;
                                self.status_banner =
                                    format!("Selected discovered host {}", beacon.host_name);
                            }
                        }
                    }
                });

                ui.add_space(8.0);
                ui.group(|ui| {
                    ui.strong("Host Connection & Authentication");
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
                            ui.add(
                                egui::TextEdit::singleline(&mut self.password)
                                    .password(true)
                                    .desired_width(210.0),
                            );
                            ui.end_row();

                            ui.label("TLS Fingerprint (SHA-256):");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.fingerprint)
                                    .hint_text("Optional if saved in known_hosts or --trust")
                                    .desired_width(420.0),
                            );
                            ui.end_row();

                            ui.label("Certificate Policy:");
                            ui.horizontal(|ui| {
                                ui.radio_value(
                                    &mut self.trust_choice,
                                    UiTrustChoice::PinnedOrKnown,
                                    "Strict / Known Hosts",
                                );
                                ui.radio_value(
                                    &mut self.trust_choice,
                                    UiTrustChoice::TrustNew,
                                    "Trust & Pin First Connect",
                                );
                                ui.radio_value(
                                    &mut self.trust_choice,
                                    UiTrustChoice::InsecureTofu,
                                    "Insecure TOFU (Dev)",
                                );
                            });
                            ui.end_row();
                        });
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
                        ui.strong("Saved Known Hosts");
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
                                if ui.small_button("Load").clicked() {
                                    if let Some((h, p)) = addr.rsplit_once(':') {
                                        self.host = h.to_string();
                                        if let Ok(port) = p.parse::<u16>() {
                                            self.port = port;
                                        }
                                    } else {
                                        self.host = addr.clone();
                                    }
                                    self.fingerprint = fp.clone();
                                    self.trust_choice = UiTrustChoice::PinnedOrKnown;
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
}
