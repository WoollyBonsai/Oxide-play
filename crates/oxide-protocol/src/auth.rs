//! Argon2id custom credential hashing and verification for Oxide-play.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Stores custom host usernames mapped to salted Argon2id PHC password hashes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserStore {
    pub users: BTreeMap<String, String>,
}

impl UserStore {
    /// Add or update a user with a freshly salted Argon2id password hash.
    pub fn set_user(&mut self, username: impl Into<String>, password: &str) -> anyhow::Result<()> {
        let username = username.into();
        anyhow::ensure!(!username.trim().is_empty(), "username cannot be empty");
        anyhow::ensure!(!password.is_empty(), "password cannot be empty");
        let hash = hash_password(password)?;
        self.users.insert(username, hash);
        Ok(())
    }

    /// Verify a username and plaintext password against the stored Argon2id hash.
    pub fn verify_user(&self, username: &str, password: &str) -> bool {
        let Some(stored_hash) = self.users.get(username) else {
            return false;
        };
        verify_password(password, stored_hash)
    }

    /// Returns true if at least one user credential has been configured.
    pub fn is_empty(&self) -> bool {
        self.users.is_empty()
    }
}

/// Hash a password using Argon2id with a cryptographically random salt.
pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let mut salt_bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut salt_bytes)
        .map_err(|_| anyhow::anyhow!("failed to generate password salt"))?;
    let salt = SaltString::encode_b64(&salt_bytes)
        .map_err(|e| anyhow::anyhow!("salt encoding failed: {e}"))?;
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("argon2 hash failed: {e}"))?;
    Ok(hash.to_string())
}

/// Verify a candidate password against an Argon2id PHC hash string.
pub fn verify_password(password: &str, phc_hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc_hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Generate a cryptographically random 32-byte auth challenge nonce.
pub fn generate_nonce() -> anyhow::Result<[u8; 32]> {
    let rng = SystemRandom::new();
    let mut nonce = [0u8; 32];
    rng.fill(&mut nonce)
        .map_err(|_| anyhow::anyhow!("failed to generate random nonce"))?;
    Ok(nonce)
}
