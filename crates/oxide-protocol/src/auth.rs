//! Argon2id custom credential hashing and verification for Oxide-play.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use ring::hmac;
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

fn auth_proof_payload(username: &str, password: &str) -> Vec<u8> {
    let mut msg = Vec::with_capacity(32 + username.len() + password.len());
    msg.extend_from_slice(b"oxide-play-auth-v1");
    msg.extend_from_slice(&(username.len() as u32).to_be_bytes());
    msg.extend_from_slice(username.as_bytes());
    msg.extend_from_slice(&(password.len() as u32).to_be_bytes());
    msg.extend_from_slice(password.as_bytes());
    msg
}

/// Bind `AuthResponse` to the server's fresh challenge nonce using HMAC-SHA256.
pub fn compute_auth_proof(nonce: &[u8; 32], username: &str, password: &str) -> [u8; 32] {
    let key = hmac::Key::new(hmac::HMAC_SHA256, nonce);
    let msg = auth_proof_payload(username, password);
    let tag = hmac::sign(&key, &msg);
    let mut out = [0u8; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

/// Verify in constant time that `proof` matches `compute_auth_proof(nonce, username, password)`.
pub fn verify_auth_proof(
    nonce: &[u8; 32],
    username: &str,
    password: &str,
    proof: &[u8; 32],
) -> bool {
    let key = hmac::Key::new(hmac::HMAC_SHA256, nonce);
    let msg = auth_proof_payload(username, password);
    hmac::verify(&key, &msg, proof).is_ok()
}
