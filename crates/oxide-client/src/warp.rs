//! Built-in Cloudflare 1.1.1.1 WARP (MASQUE via embedded `usque`) lifecycle manager.

#[cfg(windows)]
use crate::warp_socks::probe_socks5_tcp_connect;
#[cfg(windows)]
use flate2::read::GzDecoder;
#[cfg(windows)]
use oxide_protocol::encode_hex;
#[cfg(windows)]
use ring::digest::{Context as DigestContext, SHA256};
#[cfg(windows)]
use std::collections::VecDeque;
#[cfg(windows)]
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(windows)]
use std::time::{Duration, Instant};
#[cfg(windows)]
use tracing::{debug, info, warn};

pub const USQUE_VERSION: &str = "4.2.1";
pub const EXPECTED_USQUE_SHA256: &str =
    "122f2e40208e81bb814fcb4be4fbbbdc9246860f1f3784f72ae4512b97667e91";

#[cfg(windows)]
const EMBEDDED_USQUE_GZ: &[u8] = include_bytes!("../assets/usque.exe.gz");

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarpStatus {
    Disconnected,
    Connecting,
    Connected,
    Error,
}

#[derive(Debug, Clone)]
pub struct WarpSnapshot {
    pub status: WarpStatus,
    pub socks_port: u16,
    pub active_transport: String,
    pub last_error: String,
}

impl Default for WarpSnapshot {
    fn default() -> Self {
        Self {
            status: WarpStatus::Disconnected,
            socks_port: 0,
            active_transport: String::new(),
            last_error: String::new(),
        }
    }
}

impl WarpSnapshot {
    pub fn socks_addr(&self) -> Option<SocketAddr> {
        if self.status == WarpStatus::Connected && self.socks_port > 0 {
            Some(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                self.socks_port,
            ))
        } else {
            None
        }
    }
}

fn default_warp_dir() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("oxide-play").join("warp")
}

/// Global singleton managing the embedded 1.1.1.1 WARP tunnel.
pub fn global_warp() -> &'static CloudflareWarpService {
    static INSTANCE: OnceLock<CloudflareWarpService> = OnceLock::new();
    INSTANCE.get_or_init(CloudflareWarpService::new)
}

#[cfg(windows)]
struct WarpInner {
    status: WarpStatus,
    socks_port: u16,
    active_transport: String,
    last_error: String,
    desired_enabled: bool,
    desired_http2: bool,
    child: Option<Child>,
    watchdog_gen: u64,
}

#[cfg(windows)]
impl Default for WarpInner {
    fn default() -> Self {
        Self {
            status: WarpStatus::Disconnected,
            socks_port: 0,
            active_transport: String::new(),
            last_error: String::new(),
            desired_enabled: false,
            desired_http2: true,
            child: None,
            watchdog_gen: 0,
        }
    }
}

pub struct CloudflareWarpService {
    #[cfg(windows)]
    lifecycle: Mutex<()>,
    #[cfg(windows)]
    inner: Arc<Mutex<WarpInner>>,
    warp_dir: PathBuf,
}

impl CloudflareWarpService {
    pub fn new() -> Self {
        Self::with_dir(default_warp_dir())
    }

    pub fn with_dir(warp_dir: PathBuf) -> Self {
        Self {
            #[cfg(windows)]
            lifecycle: Mutex::new(()),
            #[cfg(windows)]
            inner: Arc::new(Mutex::new(WarpInner::default())),
            warp_dir,
        }
    }

    pub fn is_supported() -> bool {
        cfg!(windows)
    }

    pub fn snapshot(&self) -> WarpSnapshot {
        #[cfg(windows)]
        {
            let guard = self.inner.lock().unwrap();
            WarpSnapshot {
                status: guard.status,
                socks_port: guard.socks_port,
                active_transport: guard.active_transport.clone(),
                last_error: guard.last_error.clone(),
            }
        }
        #[cfg(not(windows))]
        {
            WarpSnapshot {
                status: WarpStatus::Error,
                socks_port: 0,
                active_transport: String::new(),
                last_error: "Built-in 1.1.1.1 WARP (usque.exe) is Windows-only; use --socks5 on this OS.".into(),
            }
        }
    }

    /// Start the embedded 1.1.1.1 WARP SOCKS5 tunnel and return its local `127.0.0.1:<port>`.
    pub fn start(&self, use_http2_firewall_safe: bool) -> anyhow::Result<SocketAddr> {
        #[cfg(windows)]
        {
            let _guard = self.lifecycle.lock().unwrap();
            {
                let mut inner = self.inner.lock().unwrap();
                inner.desired_enabled = true;
                inner.desired_http2 = use_http2_firewall_safe;
                if inner.status == WarpStatus::Connected && inner.socks_port > 0 {
                    if let Some(child) = inner.child.as_mut() {
                        if matches!(child.try_wait(), Ok(None)) {
                            return Ok(SocketAddr::new(
                                IpAddr::V4(Ipv4Addr::LOCALHOST),
                                inner.socks_port,
                            ));
                        }
                    }
                }
            }

            self.stop_child_only();
            self.set_status(WarpStatus::Connecting, 0, "", "");

            let res = (|| -> anyhow::Result<SocketAddr> {
                let exe_path = ensure_usque_extracted(&self.warp_dir)?;
                let config_path = self.warp_dir.join("config.json");
                if !config_path.exists() {
                    register_warp_device(&exe_path, &config_path)?;
                }

                match self.start_socks_process(&exe_path, &config_path, use_http2_firewall_safe) {
                    Ok(addr) => {
                        self.spawn_watchdog();
                        Ok(addr)
                    }
                    Err(err) if !use_http2_firewall_safe => {
                        warn!(error = %err, "WARP MASQUE QUIC mode failed; falling back to HTTP/2 TCP/443");
                        self.stop_child_only();
                        {
                            let mut inner = self.inner.lock().unwrap();
                            inner.desired_http2 = true;
                        }
                        let addr = self.start_socks_process(&exe_path, &config_path, true)?;
                        self.spawn_watchdog();
                        Ok(addr)
                    }
                    Err(err) => Err(err),
                }
            })();

            if let Err(err) = &res {
                self.stop_child_only();
                self.set_status(WarpStatus::Error, 0, "", &err.to_string());
            }
            res
        }
        #[cfg(not(windows))]
        {
            let _ = use_http2_firewall_safe;
            anyhow::bail!(
                "Built-in 1.1.1.1 WARP (usque.exe) is bundled for Windows clients; pass --socks5 <addr> to use an external SOCKS5 proxy on this OS"
            );
        }
    }

    pub fn stop(&self) {
        #[cfg(windows)]
        {
            let _guard = self.lifecycle.lock().unwrap();
            {
                let mut inner = self.inner.lock().unwrap();
                inner.desired_enabled = false;
                inner.watchdog_gen = inner.watchdog_gen.wrapping_add(1);
            }
            self.stop_child_only();
            self.set_status(WarpStatus::Disconnected, 0, "", "");
        }
    }
}

impl Drop for CloudflareWarpService {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
impl CloudflareWarpService {
    fn set_status(&self, status: WarpStatus, port: u16, transport: &str, error: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.status = status;
        inner.socks_port = port;
        inner.active_transport = transport.to_string();
        inner.last_error = error.to_string();
    }

    fn stop_child_only(&self) {
        let mut child_opt = {
            let mut inner = self.inner.lock().unwrap();
            inner.socks_port = 0;
            inner.active_transport.clear();
            inner.child.take()
        };
        if let Some(mut child) = child_opt.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn start_socks_process(
        &self,
        exe_path: &Path,
        config_path: &Path,
        use_http2: bool,
    ) -> anyhow::Result<SocketAddr> {
        start_socks_into_inner(&self.inner, &self.warp_dir, exe_path, config_path, use_http2)
    }

    fn spawn_watchdog(&self) {
        let gen = {
            let mut inner = self.inner.lock().unwrap();
            inner.watchdog_gen = inner.watchdog_gen.wrapping_add(1);
            inner.watchdog_gen
        };
        let inner_ref = Arc::clone(&self.inner);
        let warp_dir = self.warp_dir.clone();

        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(2500));
            let (should_restart, use_http2) = {
                let mut inner = inner_ref.lock().unwrap();
                if !inner.desired_enabled || inner.watchdog_gen != gen {
                    return;
                }
                let exited = match inner.child.as_mut() {
                    Some(c) => matches!(c.try_wait(), Ok(Some(_)) | Err(_)),
                    None => true,
                };
                if !exited {
                    (false, inner.desired_http2)
                } else {
                    inner.status = WarpStatus::Connecting;
                    inner.socks_port = 0;
                    inner.child = None;
                    (true, inner.desired_http2)
                }
            };

            if should_restart {
                warn!("1.1.1.1 WARP process exited unexpectedly; restarting...");
                if let Err(err) = (|| -> anyhow::Result<()> {
                    let exe = ensure_usque_extracted(&warp_dir)?;
                    let cfg = warp_dir.join("config.json");
                    start_socks_into_inner(&inner_ref, &warp_dir, &exe, &cfg, use_http2)?;
                    Ok(())
                })() {
                    warn!(error = %err, "WARP watchdog restart failed");
                    let mut inner = inner_ref.lock().unwrap();
                    if inner.watchdog_gen == gen && inner.desired_enabled {
                        inner.status = WarpStatus::Error;
                        inner.last_error = err.to_string();
                    }
                }
            }
        });
    }
}

#[cfg(windows)]
fn start_socks_into_inner(
    inner_ref: &Arc<Mutex<WarpInner>>,
    warp_dir: &Path,
    exe_path: &Path,
    config_path: &Path,
    use_http2: bool,
) -> anyhow::Result<SocketAddr> {
    use std::os::windows::process::CommandExt;

    let socks_port = allocate_free_loopback_port()?;
    let mut cmd = Command::new(exe_path);
    cmd.current_dir(warp_dir)
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .arg("-c")
        .arg(config_path)
        .arg("socks")
        .arg("-b")
        .arg("127.0.0.1")
        .arg("-p")
        .arg(socks_port.to_string())
        .arg("-d")
        .arg("1.1.1.1")
        .arg("-d")
        .arg("1.0.0.1")
        .arg("-k")
        .arg("15s")
        .arg("-r")
        .arg("1s")
        .arg("--always-reconnect");
    if use_http2 {
        cmd.arg("--http2");
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow::anyhow!("failed to start embedded usque WARP process: {e}"))?;

    let logs: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::with_capacity(40)));
    let saw_connected = Arc::new(std::sync::atomic::AtomicBool::new(false));

    if let Some(stdout) = child.stdout.take() {
        spawn_log_reader(stdout, socks_port, Arc::clone(&logs), Arc::clone(&saw_connected));
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_log_reader(stderr, socks_port, Arc::clone(&logs), Arc::clone(&saw_connected));
    }

    let transport_name = if use_http2 {
        "HTTP/2 TCP"
    } else {
        "MASQUE QUIC"
    };
    {
        let mut inner = inner_ref.lock().unwrap();
        inner.child = Some(child);
        inner.socks_port = socks_port;
        inner.active_transport = transport_name.to_string();
    }

    let socks_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), socks_port);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let deadline = Instant::now() + Duration::from_secs(18);
    let mut listener_ready = false;
    let mut verified = false;

    while Instant::now() < deadline {
        {
            let mut inner = inner_ref.lock().unwrap();
            if !inner.desired_enabled {
                anyhow::bail!("WARP start cancelled");
            }
            if let Some(child) = inner.child.as_mut() {
                if let Ok(Some(exit)) = child.try_wait() {
                    let tail = format_logs(&logs);
                    anyhow::bail!("WARP exited ({exit}):\n{tail}");
                }
            }
        }

        if !listener_ready {
            listener_ready =
                std::net::TcpStream::connect_timeout(&socks_addr, Duration::from_millis(150))
                    .is_ok();
        }

        if listener_ready
            && (saw_connected.load(std::sync::atomic::Ordering::Relaxed)
                || rt
                    .block_on(async {
                        tokio::time::timeout(
                            Duration::from_secs(3),
                            probe_socks5_tcp_connect(socks_addr, "1.1.1.1", 443),
                        )
                        .await
                    })
                    .is_ok_and(|r| r.is_ok()))
        {
            verified = true;
            break;
        }

        std::thread::sleep(Duration::from_millis(200));
    }

    if !verified {
        let tail = format_logs(&logs);
        let mut child_opt = {
            let mut inner = inner_ref.lock().unwrap();
            inner.socks_port = 0;
            inner.active_transport.clear();
            inner.child.take()
        };
        if let Some(mut c) = child_opt.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        anyhow::bail!("Timed out waiting for WARP ({transport_name}) tunnel:\n{tail}");
    }

    {
        let mut inner = inner_ref.lock().unwrap();
        inner.status = WarpStatus::Connected;
        inner.socks_port = socks_port;
        inner.active_transport = transport_name.to_string();
        inner.last_error.clear();
    }
    info!(%socks_addr, transport = transport_name, "1.1.1.1 WARP ready");
    Ok(socks_addr)
}

#[cfg(windows)]
fn spawn_log_reader<R: Read + Send + 'static>(
    reader: R,
    socks_port: u16,
    logs: Arc<Mutex<VecDeque<String>>>,
    saw_connected: Arc<std::sync::atomic::AtomicBool>,
) {
    std::thread::spawn(move || {
        let buf = BufReader::new(reader);
        for line in buf.lines().map_while(Result::ok) {
            let trimmed = line.trim().to_string();
            if trimmed.is_empty() {
                continue;
            }
            debug!(port = socks_port, line = %trimmed, "[warp]");
            if trimmed.to_ascii_lowercase().contains("connected to masque")
                || trimmed.to_ascii_lowercase().contains("connected to warp")
            {
                saw_connected.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let mut q = logs.lock().unwrap();
            if q.len() >= 40 {
                q.pop_front();
            }
            q.push_back(trimmed);
        }
    });
}

#[cfg(windows)]
fn format_logs(logs: &Arc<Mutex<VecDeque<String>>>) -> String {
    logs.lock()
        .unwrap()
        .iter()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(windows)]
fn allocate_free_loopback_port() -> anyhow::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

#[cfg(windows)]
fn register_warp_device(exe_path: &Path, config_path: &Path) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;

    info!("Registering new Cloudflare 1.1.1.1 WARP MASQUE device...");
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut child = Command::new(exe_path)
        .current_dir(config_path.parent().unwrap_or_else(|| Path::new(".")))
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .arg("-c")
        .arg(config_path)
        .arg("register")
        .arg("-a")
        .arg("-n")
        .arg("OxidePlay")
        .spawn()?;

    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() || !config_path.exists() {
                let mut out = String::new();
                if let Some(mut s) = child.stdout.take() {
                    let _ = s.read_to_string(&mut out);
                }
                if let Some(mut s) = child.stderr.take() {
                    let _ = s.read_to_string(&mut out);
                }
                anyhow::bail!("WARP registration failed ({status}): {out}");
            }
            info!("Cloudflare 1.1.1.1 WARP MASQUE device registered");
            return Ok(());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            anyhow::bail!("timed out waiting for WARP device registration");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(windows)]
pub fn ensure_usque_extracted(warp_dir: &Path) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(warp_dir)?;
    let exe_path = warp_dir.join("usque.exe");
    let expected = EXPECTED_USQUE_SHA256.to_ascii_lowercase();

    if exe_path.exists() {
        if let Ok(actual) = file_sha256_hex(&exe_path) {
            if actual == expected {
                return Ok(exe_path);
            }
        }
    }

    let tmp_path = warp_dir.join(format!("usque.exe.tmp.{}", std::process::id()));
    let mut decoder = GzDecoder::new(EMBEDDED_USQUE_GZ);
    let mut out = std::fs::File::create(&tmp_path)?;
    let mut buf = [0u8; 64 * 1024];
    let mut hasher = DigestContext::new(&SHA256);
    loop {
        let n = decoder.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])?;
    }
    out.flush()?;
    drop(out);

    let actual = encode_hex(hasher.finish().as_ref());
    if actual != expected {
        let _ = std::fs::remove_file(&tmp_path);
        anyhow::bail!(
            "extracted usque {USQUE_VERSION} SHA-256 mismatch: expected {expected}, got {actual}"
        );
    }

    let _ = std::fs::remove_file(&exe_path);
    std::fs::rename(&tmp_path, &exe_path)?;
    info!(path = %exe_path.display(), version = USQUE_VERSION, "extracted verified usque WARP binary");
    Ok(exe_path)
}

#[cfg(windows)]
fn file_sha256_hex(path: &Path) -> anyhow::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = DigestContext::new(&SHA256);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(encode_hex(hasher.finish().as_ref()))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn extracts_and_verifies_embedded_usque_binary() {
        let dir = std::env::temp_dir().join(format!("oxide_warp_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let exe = ensure_usque_extracted(&dir).expect("extract usque.exe");
        assert!(exe.exists());
        assert_eq!(
            file_sha256_hex(&exe).unwrap(),
            EXPECTED_USQUE_SHA256.to_ascii_lowercase()
        );
        // Second call should reuse verified binary without re-extracting.
        let exe2 = ensure_usque_extracted(&dir).expect("reuse usque.exe");
        assert_eq!(exe, exe2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
