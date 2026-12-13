//! Lightweight native Rust (`eframe`/`egui`) control panel for `oxide-host`.

use crate::config::HostConfig;
use crate::server::{run_host_with_shutdown, HostRuntimeStats};
use eframe::egui;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

pub fn run_host_ui(config: HostConfig, config_path: PathBuf) -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([700.0, 640.0])
            .with_min_inner_size([560.0, 480.0])
            .with_title("Oxide-play Host Control Panel"),
        ..Default::default()
    };

    eframe::run_native(
        "Oxide-play Host",
        options,
        Box::new(move |_cc| Ok(Box::new(HostUiApp::new(config, config_path)))),
    )
    .map_err(|e| anyhow::anyhow!("host UI error: {e}"))
}

struct RunningHostHandle {
    shutdown_tx: watch::Sender<bool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl RunningHostHandle {
    fn stop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for RunningHostHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

struct HostUiApp {
    config: HostConfig,
    config_path: PathBuf,
    interfaces: Vec<(String, IpAddr)>,
    bind_ip_text: String,
    broadcast_text: String,
    fingerprint_preview: String,
    new_user: String,
    new_password: String,
    confirm_password: String,
    show_passwords: bool,
    auto_start_after_setup: bool,
    status_banner: String,
    stats: Arc<HostRuntimeStats>,
    server_handle: Option<RunningHostHandle>,
}

impl HostUiApp {
    fn new(mut config: HostConfig, config_path: PathBuf) -> Self {
        let interfaces = if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .map(|i| {
                let ip = i.ip();
                (i.name, ip)
            })
            .collect();

        let fingerprint_preview = config
            .load_or_create_identity(&config_path, false)
            .map(|id| id.fingerprint_hex())
            .unwrap_or_else(|_| "(not generated yet)".into());

        let bind_ip_text = config.bind_ip.to_string();
        let broadcast_text = config
            .broadcast_target
            .map(|s| s.to_string())
            .unwrap_or_default();

        let default_user = if config.users.is_empty() {
            std::env::var("USERNAME")
                .or_else(|_| std::env::var("USER"))
                .unwrap_or_else(|_| "player".into())
        } else {
            String::new()
        };

        let status_banner = if config.users.is_empty() {
            "First-time setup: create a username & password to secure remote play.".into()
        } else {
            "Ready. Click Start Host to accept encrypted password-authenticated connections.".into()
        };

        Self {
            config,
            config_path,
            interfaces,
            bind_ip_text,
            broadcast_text,
            fingerprint_preview,
            new_user: default_user,
            new_password: String::new(),
            confirm_password: String::new(),
            show_passwords: false,
            auto_start_after_setup: true,
            status_banner,
            stats: Arc::new(HostRuntimeStats::default()),
            server_handle: None,
        }
    }

    fn apply_text_fields(&mut self) -> Result<(), String> {
        let ip: IpAddr = self
            .bind_ip_text
            .trim()
            .parse()
            .map_err(|e| format!("Invalid bind IP '{}': {e}", self.bind_ip_text))?;
        self.config.bind_ip = ip;

        let bc_trim = self.broadcast_text.trim();
        self.config.broadcast_target = if bc_trim.is_empty() {
            None
        } else {
            Some(
                bc_trim
                    .parse()
                    .map_err(|e| format!("Invalid broadcast target '{bc_trim}': {e}"))?,
            )
        };
        Ok(())
    }

    fn start_server(&mut self) {
        if self.server_handle.is_some() {
            return;
        }
        if self.config.users.is_empty() {
            self.status_banner = "Create a username and password first.".into();
            return;
        }
        if let Err(err) = self.apply_text_fields() {
            self.status_banner = err;
            return;
        }
        if let Err(err) = self.config.save(&self.config_path) {
            self.status_banner = format!("Failed saving {}: {err}", self.config_path.display());
            return;
        }

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let cfg = self.config.clone();
        let path = self.config_path.clone();
        let stats = Arc::clone(&self.stats);
        let stats_err = Arc::clone(&self.stats);

        let join = std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    *stats_err.last_error.lock().unwrap() = Some(err.to_string());
                    return;
                }
            };
            if let Err(err) =
                rt.block_on(run_host_with_shutdown(cfg, &path, false, shutdown_rx, stats))
            {
                *stats_err.last_error.lock().unwrap() = Some(err.to_string());
                stats_err.running.store(false, Ordering::Relaxed);
            }
        });

        self.server_handle = Some(RunningHostHandle {
            shutdown_tx,
            join: Some(join),
        });
        self.status_banner = "Starting single-port QUIC host...".into();
    }

    fn stop_server(&mut self) {
        if let Some(mut handle) = self.server_handle.take() {
            handle.stop();
        }
        self.status_banner = "Host stopped.".into();
    }

    fn create_initial_credentials(&mut self) {
        let user = self.new_user.trim().to_string();
        if user.is_empty() {
            self.status_banner = "Username cannot be empty.".into();
            return;
        }
        if self.new_password.len() < 4 {
            self.status_banner = "Password must be at least 4 characters.".into();
            return;
        }
        if self.new_password != self.confirm_password {
            self.status_banner = "Passwords do not match.".into();
            return;
        }

        match self.config.users.set_user(&user, &self.new_password) {
            Ok(()) => {
                self.new_password.clear();
                self.confirm_password.clear();
                self.new_user.clear();
                if let Err(err) = self.config.save(&self.config_path) {
                    self.status_banner = format!("Failed saving credentials: {err}");
                    return;
                }
                self.status_banner =
                    format!("Created host login '{user}'. Clients only need this username & password.");
                if self.auto_start_after_setup {
                    self.start_server();
                }
            }
            Err(err) => self.status_banner = format!("User error: {err}"),
        }
    }
}

impl eframe::App for HostUiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let is_running = self.stats.running.load(Ordering::Relaxed);
        if self.server_handle.is_some() && !is_running {
            if let Some(err) = self.stats.last_error.lock().unwrap().take() {
                self.status_banner = format!("Host error: {err}");
                self.server_handle = None;
            }
        }
        if is_running {
            let live_fp = self.stats.fingerprint.lock().unwrap().clone();
            if !live_fp.is_empty() {
                self.fingerprint_preview = live_fp;
            }
        }

        ui.ctx().request_repaint_after(Duration::from_millis(250));

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("Oxide-play Gaming Host");
                ui.label("Single-port QUIC remote gaming server for Windows 11/10 (Home & Pro)");
                ui.add_space(6.0);

                if self.config.users.is_empty() {
                    ui.group(|ui| {
                        ui.heading("First-Time Setup: Create Login Credentials");
                        ui.label(
                            "Create the username and password that clients will enter to connect.\nAuthentication uses channel-bound SCRAM-Argon2id over TLS 1.3 (no fingerprint copy-pasting needed).",
                        );
                        ui.add_space(6.0);

                        egui::Grid::new("first_time_setup_grid")
                            .num_columns(2)
                            .spacing([12.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Username:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.new_user)
                                        .desired_width(220.0),
                                );
                                ui.end_row();

                                ui.label("Password:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.new_password)
                                        .password(!self.show_passwords)
                                        .desired_width(220.0),
                                );
                                ui.end_row();

                                ui.label("Confirm Password:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.confirm_password)
                                        .password(!self.show_passwords)
                                        .desired_width(220.0),
                                );
                                ui.end_row();
                            });

                        ui.checkbox(&mut self.show_passwords, "Show passwords");
                        ui.checkbox(
                            &mut self.auto_start_after_setup,
                            "Start hosting automatically after creating credentials",
                        );
                        ui.add_space(6.0);

                        if ui
                            .button(egui::RichText::new("  Create Credentials & Continue  ").strong())
                            .clicked()
                        {
                            self.create_initial_credentials();
                        }
                        ui.small(&self.status_banner);
                    });
                    return;
                }

                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        let (badge, color) = if is_running {
                            ("RUNNING", egui::Color32::from_rgb(60, 200, 110))
                        } else {
                            ("STOPPED", egui::Color32::from_rgb(210, 95, 95))
                        };
                        ui.colored_label(color, egui::RichText::new(badge).strong());

                        if is_running {
                            if ui.button("Stop Host").clicked() {
                                self.stop_server();
                            }
                            if let Some(addr) = self.stats.listen_addr.lock().unwrap().as_ref() {
                                ui.label(format!("Listening on {addr}"));
                            }
                            let sessions = self.stats.active_sessions.load(Ordering::Relaxed);
                            ui.label(format!("| Active sessions: {sessions}"));
                        } else if ui.button("Start Host").clicked() {
                            self.start_server();
                        }
                    });

                    if let Some(peer) = self.stats.last_peer.lock().unwrap().as_ref() {
                        ui.label(format!("Last client: {peer}"));
                    }
                    ui.small(&self.status_banner);
                });

                ui.add_space(8.0);
                ui.add_enabled_ui(!is_running, |ui| {
                    ui.group(|ui| {
                        ui.strong("Network & Stream Settings");
                        egui::Grid::new("host_net_grid")
                            .num_columns(2)
                            .spacing([12.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Network Interface:");
                                ui.horizontal(|ui| {
                                    egui::ComboBox::from_id_salt("iface_combo")
                                        .selected_text(&self.bind_ip_text)
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(
                                                &mut self.bind_ip_text,
                                                "0.0.0.0".into(),
                                                "0.0.0.0 (All adapters)",
                                            );
                                            ui.selectable_value(
                                                &mut self.bind_ip_text,
                                                "127.0.0.1".into(),
                                                "127.0.0.1 (Localhost)",
                                            );
                                            for (name, ip) in &self.interfaces {
                                                let val = ip.to_string();
                                                ui.selectable_value(
                                                    &mut self.bind_ip_text,
                                                    val.clone(),
                                                    format!("{name} ({val})"),
                                                );
                                            }
                                        });
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.bind_ip_text)
                                            .desired_width(140.0),
                                    );
                                });
                                ui.end_row();

                                ui.label("Game UDP Port:");
                                ui.add(egui::DragValue::new(&mut self.config.port).range(1024..=65535));
                                ui.end_row();

                                ui.label("LAN Discovery:");
                                ui.horizontal(|ui| {
                                    ui.checkbox(&mut self.config.discovery_enabled, "Enabled on UDP");
                                    ui.add(
                                        egui::DragValue::new(&mut self.config.discovery_port)
                                            .range(1024..=65535),
                                    );
                                });
                                ui.end_row();

                                ui.label("Subnet Broadcast (optional):");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.broadcast_text)
                                        .hint_text("e.g. 192.168.122.255:48011"),
                                );
                                ui.end_row();

                                ui.label("Monitor / Display Index:");
                                ui.add(egui::DragValue::new(&mut self.config.display_idx).range(0..=8));
                                ui.end_row();

                                ui.label("Target FPS:");
                                ui.horizontal(|ui| {
                                    for fps in [30u32, 60, 120, 144] {
                                        ui.selectable_value(
                                            &mut self.config.target_fps,
                                            fps,
                                            format!("{fps}"),
                                        );
                                    }
                                });
                                ui.end_row();

                                ui.label("Max Bitrate (Mbps):");
                                let mut mbps = (self.config.max_bitrate_kbps / 1000).clamp(2, 120);
                                if ui.add(egui::Slider::new(&mut mbps, 2..=120)).changed() {
                                    self.config.max_bitrate_kbps = mbps * 1000;
                                }
                                ui.end_row();

                                ui.label("Options:");
                                ui.horizontal(|ui| {
                                    ui.checkbox(&mut self.config.audio_enabled, "WASAPI Audio");
                                    ui.checkbox(&mut self.config.test_pattern, "Test Video");
                                    ui.checkbox(&mut self.config.test_audio, "Test Tone");
                                });
                                ui.end_row();
                            });

                        ui.add_space(4.0);
                        if ui.button("Save Config").clicked() {
                            match self.apply_text_fields() {
                                Ok(()) => match self.config.save(&self.config_path) {
                                    Ok(()) => {
                                        self.status_banner =
                                            format!("Saved {}", self.config_path.display());
                                    }
                                    Err(err) => self.status_banner = format!("Save failed: {err}"),
                                },
                                Err(err) => self.status_banner = err,
                            }
                        }
                    });

                    ui.add_space(8.0);
                    ui.group(|ui| {
                        ui.strong("Authorized Users (SCRAM-Argon2id)");
                        let usernames: Vec<String> = self.config.users.users.keys().cloned().collect();
                        let mut remove_user: Option<String> = None;
                        for u in &usernames {
                            ui.horizontal(|ui| {
                                ui.monospace(u);
                                if usernames.len() > 1 && ui.small_button("Remove").clicked() {
                                    remove_user = Some(u.clone());
                                }
                            });
                        }
                        if let Some(u) = remove_user {
                            self.config.users.users.remove(&u);
                            let _ = self.config.save(&self.config_path);
                            self.status_banner = format!("Removed user '{u}'.");
                        }

                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.label("User:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_user)
                                    .desired_width(110.0),
                            );
                            ui.label("Password:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_password)
                                    .password(!self.show_passwords)
                                    .desired_width(130.0),
                            );
                            ui.checkbox(&mut self.show_passwords, "Show");
                            if ui.button("Add / Update").clicked() {
                                match self
                                    .config
                                    .users
                                    .set_user(self.new_user.trim(), &self.new_password)
                                {
                                    Ok(()) => {
                                        let name = self.new_user.trim().to_string();
                                        self.new_password.clear();
                                        let _ = self.config.save(&self.config_path);
                                        self.status_banner =
                                            format!("Saved SCRAM-Argon2id login for '{name}'.");
                                    }
                                    Err(err) => self.status_banner = format!("User error: {err}"),
                                }
                            }
                        });
                    });
                });

                ui.add_space(6.0);
                egui::CollapsingHeader::new("Advanced: TLS Certificate Identity (Optional)")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.small(
                            "Normal clients authenticate automatically using your username & password without needing this fingerprint.",
                        );
                        ui.horizontal(|ui| {
                            ui.monospace(&self.fingerprint_preview);
                            if ui.button("Copy").clicked() {
                                if let Ok(mut cb) = arboard::Clipboard::new() {
                                    let _ = cb.set_text(self.fingerprint_preview.clone());
                                    self.status_banner = "Copied TLS fingerprint to clipboard.".into();
                                }
                            }
                            ui.add_enabled_ui(!is_running, |ui| {
                                if ui.button("Regenerate Cert").clicked() {
                                    match self.config.load_or_create_identity(&self.config_path, true)
                                    {
                                        Ok(id) => {
                                            self.fingerprint_preview = id.fingerprint_hex();
                                            self.status_banner =
                                                "Generated & saved new TLS certificate.".into();
                                        }
                                        Err(err) => {
                                            self.status_banner = format!("Cert error: {err}");
                                        }
                                    }
                                }
                            });
                        });
                    });

                ui.add_space(6.0);
                ui.small(
                    "Windows tips: Allow UDP ports 48010 (stream) and 48011 (discovery) in Windows Firewall; install Nefarius ViGEmBus for Xbox 360 / DS4 controller emulation.",
                );
            });
        });
    }
}
