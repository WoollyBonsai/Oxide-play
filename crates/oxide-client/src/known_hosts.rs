//! Client `known_hosts.toml` auto-pinning store and saved login profiles (`profiles.toml`).

use oxide_protocol::{format_fingerprint, parse_fingerprint_hex, FingerprintCheckFn};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

fn config_dir() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("oxide-play")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KnownHosts {
    #[serde(default)]
    pub hosts: BTreeMap<String, String>,
}

impl KnownHosts {
    pub fn default_path() -> PathBuf {
        config_dir().join("known_hosts.toml")
    }

    pub fn load(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        toml::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(self)?;
        std::fs::write(path, body)?;
        Ok(())
    }

    pub fn get_fingerprint(&self, host_key: &str) -> Option<[u8; 32]> {
        self.hosts
            .get(host_key)
            .and_then(|hex| parse_fingerprint_hex(hex).ok())
    }

    pub fn set_fingerprint(&mut self, host_key: impl Into<String>, fp: &[u8; 32]) {
        self.hosts.insert(host_key.into(), format_fingerprint(fp));
    }

    /// Record or update a host fingerprint after mutual SCRAM password auth succeeded.
    pub fn pin_verified(host_key: &str, fp: &[u8; 32]) {
        let path = Self::default_path();
        let mut store = Self::load(&path);
        store.set_fingerprint(host_key, fp);
        let _ = store.save(&path);
    }
}

fn default_true() -> bool {
    true
}

fn default_fps() -> u32 {
    60
}

/// Optional saved login profile on the client device (stored in `profiles.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientProfiles {
    #[serde(default)]
    pub default_username: String,
    #[serde(default)]
    pub last_host: String,
    #[serde(default)]
    pub last_port: Option<u16>,
    #[serde(default)]
    pub setup_completed: bool,
    #[serde(default)]
    pub warp_enabled: bool,
    #[serde(default = "default_true")]
    pub warp_use_http2: bool,
    #[serde(default)]
    pub preferred_width: u32,
    #[serde(default)]
    pub preferred_height: u32,
    #[serde(default = "default_fps")]
    pub preferred_fps: u32,
}

impl Default for ClientProfiles {
    fn default() -> Self {
        Self {
            default_username: String::new(),
            last_host: String::new(),
            last_port: None,
            setup_completed: false,
            warp_enabled: false,
            warp_use_http2: true,
            preferred_width: 0,
            preferred_height: 0,
            preferred_fps: 60,
        }
    }
}

impl ClientProfiles {
    pub fn default_path() -> PathBuf {
        config_dir().join("profiles.toml")
    }

    pub fn load(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        toml::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(self)?;
        std::fs::write(path, body)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
}

/// Build an optional strict certificate pinning policy (used only when `--fingerprint` or
/// `--strict-pin` is explicitly requested). By default, Oxide-play uses automatic channel-bound
/// mutual SCRAM-Argon2id auth over TLS 1.3 so no manual fingerprint copy-pasting is needed.
pub fn build_strict_pin_policy(
    host_key: String,
    expected_fp: Option<[u8; 32]>,
    known_hosts_path: PathBuf,
) -> FingerprintCheckFn {
    let store = Arc::new(Mutex::new(KnownHosts::load(&known_hosts_path)));
    Arc::new(move |actual: &[u8; 32]| {
        let actual_hex = format_fingerprint(actual);
        if let Some(expected) = expected_fp {
            if actual != &expected {
                return Err(format!(
                    "fingerprint mismatch for {host_key}: expected {}, got {actual_hex}",
                    format_fingerprint(&expected)
                ));
            }
            return Ok(());
        }

        let saved = { store.lock().unwrap().get_fingerprint(&host_key) };
        match saved {
            Some(prev) if &prev == actual => Ok(()),
            Some(prev) => Err(format!(
                "strict pin mismatch for {host_key}: saved {}, got {actual_hex}",
                format_fingerprint(&prev)
            )),
            None => Err(format!(
                "no saved fingerprint for {host_key} under --strict-pin (connect once normally or pass --fingerprint)"
            )),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_hosts_strict_pinning_and_mismatch() {
        let dir = std::env::temp_dir().join(format!("oxide_kh_{}", std::process::id()));
        let path = dir.join("known_hosts.toml");
        let fp1 = [0x11u8; 32];
        let fp2 = [0x22u8; 32];

        let mut kh = KnownHosts::default();
        kh.set_fingerprint("192.168.1.50:48010", &fp1);
        kh.save(&path).unwrap();

        let policy = build_strict_pin_policy("192.168.1.50:48010".into(), None, path.clone());
        assert!(policy(&fp1).is_ok());
        assert!(policy(&fp2).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
