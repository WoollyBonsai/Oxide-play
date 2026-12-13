//! SSH-style TOFU (`known_hosts.toml`) fingerprint pinning store for `oxide-client`.

use oxide_protocol::{format_fingerprint, parse_fingerprint_hex, FingerprintCheckFn};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KnownHosts {
    #[serde(default)]
    pub hosts: BTreeMap<String, String>,
}

impl KnownHosts {
    pub fn default_path() -> PathBuf {
        #[cfg(windows)]
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        #[cfg(not(windows))]
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("oxide-play").join("known_hosts.toml")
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
}

/// Build a TLS certificate verification policy combining `--fingerprint`, `--trust`, and `known_hosts`.
pub fn build_trust_policy(
    host_key: String,
    expected_fp: Option<[u8; 32]>,
    trust_tofu: bool,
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
            if trust_tofu {
                let mut guard = store.lock().unwrap();
                guard.set_fingerprint(&host_key, actual);
                let _ = guard.save(&known_hosts_path);
            }
            return Ok(());
        }

        let saved = { store.lock().unwrap().get_fingerprint(&host_key) };
        if let Some(prev) = saved {
            if &prev == actual {
                return Ok(());
            }
            if !trust_tofu {
                return Err(format!(
                    "SECURITY WARNING: host key changed for {host_key}! Saved {}, got {actual_hex}. Pass --trust to update known_hosts.",
                    format_fingerprint(&prev)
                ));
            }
        }

        if trust_tofu {
            let mut guard = store.lock().unwrap();
            guard.set_fingerprint(&host_key, actual);
            let _ = guard.save(&known_hosts_path);
            eprintln!("Trusted and pinned {host_key} ({actual_hex})");
            return Ok(());
        }

        if std::io::stdin().is_terminal() {
            let accepted = tokio::task::block_in_place(|| {
                eprint!(
                    "Trust new Oxide-play host '{host_key}' with SHA-256 fingerprint\n  {actual_hex}? [y/N]: "
                );
                let _ = std::io::stderr().flush();
                let mut line = String::new();
                if std::io::stdin().read_line(&mut line).is_ok() {
                    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
                } else {
                    false
                }
            });
            if accepted {
                let mut guard = store.lock().unwrap();
                guard.set_fingerprint(&host_key, actual);
                let _ = guard.save(&known_hosts_path);
                return Ok(());
            }
            return Err(format!("user declined untrusted host {host_key}"));
        }

        Err(format!(
            "untrusted host {host_key} ({actual_hex}); pass --trust, --fingerprint, or --insecure-tofu"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_hosts_pinning_and_mismatch() {
        let dir = std::env::temp_dir().join(format!("oxide_kh_{}", std::process::id()));
        let path = dir.join("known_hosts.toml");
        let fp1 = [0x11u8; 32];
        let fp2 = [0x22u8; 32];

        let mut kh = KnownHosts::default();
        kh.set_fingerprint("192.168.1.50:48010", &fp1);
        kh.save(&path).unwrap();

        let policy = build_trust_policy("192.168.1.50:48010".into(), None, false, path.clone());
        assert!(policy(&fp1).is_ok());
        assert!(policy(&fp2).is_err());

        let policy_update = build_trust_policy("192.168.1.50:48010".into(), None, true, path.clone());
        assert!(policy_update(&fp2).is_ok());
        assert_eq!(KnownHosts::load(&path).get_fingerprint("192.168.1.50:48010"), Some(fp2));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
