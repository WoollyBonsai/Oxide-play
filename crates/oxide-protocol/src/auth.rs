//! Argon2id + channel-bound SCRAM-SHA256 credential hashing and mutual authentication.

use crate::tls::{decode_hex, encode_hex};
use argon2::password_hash::{PasswordHash, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use ring::digest::{digest, SHA256};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DEFAULT_ARGON2_M_COST: u32 = 19_456;
pub const DEFAULT_ARGON2_T_COST: u32 = 2;
pub const DEFAULT_ARGON2_P_COST: u32 = 1;

const SCRAM_PREFIX: &str = "$oxide-scram-a2$";

/// Parsed SCRAM-Argon2id verifier record for one user.
#[derive(Debug, Clone)]
pub struct ScramRecord {
    pub salt_b64: String,
    pub m_cost: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    pub stored_key: [u8; 32],
    pub server_key: [u8; 32],
}

/// Stores custom host usernames mapped to salted SCRAM-Argon2id verifier strings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserStore {
    pub users: BTreeMap<String, String>,
}

impl UserStore {
    /// Add or update a user with freshly salted SCRAM-Argon2id verifier keys.
    ///
    /// Note: only `stored_key = SHA256(ClientKey)` and `server_key` are persisted, never the
    /// raw password or recoverable client proof key.
    pub fn set_user(&mut self, username: impl Into<String>, password: &str) -> anyhow::Result<()> {
        let username = username.into();
        anyhow::ensure!(!username.trim().is_empty(), "username cannot be empty");
        anyhow::ensure!(!password.is_empty(), "password cannot be empty");
        let rec = create_scram_record(password)?;
        self.users.insert(username, encode_scram_record(&rec));
        Ok(())
    }

    /// Look up a user's SCRAM record (supports both `$oxide-scram-a2$` and legacy `$argon2id$` PHC).
    pub fn scram_record(&self, username: &str) -> Option<ScramRecord> {
        let raw = self.users.get(username)?;
        parse_stored_record(raw).ok()
    }

    /// Return the user's SCRAM record, or a deterministic dummy salt/keys when unknown so login
    /// timing/responses do not leak valid usernames.
    pub fn scram_record_or_dummy(&self, username: &str, host_key_material: &[u8]) -> (bool, ScramRecord) {
        if let Some(rec) = self.scram_record(username) {
            return (true, rec);
        }
        let hmac_key = hmac::Key::new(hmac::HMAC_SHA256, host_key_material);
        let tag = hmac::sign(&hmac_key, username.as_bytes());
        let salt = SaltString::encode_b64(&tag.as_ref()[..16])
            .map(|s| s.to_string())
            .unwrap_or_else(|_| "AAAAAAAAAAAAAAAAAAAAAA".into());
        (
            false,
            ScramRecord {
                salt_b64: salt,
                m_cost: DEFAULT_ARGON2_M_COST,
                t_cost: DEFAULT_ARGON2_T_COST,
                p_cost: DEFAULT_ARGON2_P_COST,
                stored_key: [0xA5u8; 32],
                server_key: [0x5Au8; 32],
            },
        )
    }

    /// Verify a username and plaintext password locally against stored credentials.
    pub fn verify_user(&self, username: &str, password: &str) -> bool {
        let Some(rec) = self.scram_record(username) else {
            return false;
        };
        let Ok(salted) =
            derive_salted_password(password, &rec.salt_b64, rec.m_cost, rec.t_cost, rec.p_cost)
        else {
            return false;
        };
        let (_ck, stored_key, _sk) = scram_keys_from_salted_pw(&salted);
        ct_eq_32(&stored_key, &rec.stored_key)
    }

    /// Returns true if at least one user credential has been configured.
    pub fn is_empty(&self) -> bool {
        self.users.is_empty()
    }
}

fn create_scram_record(password: &str) -> anyhow::Result<ScramRecord> {
    let mut salt_bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut salt_bytes)
        .map_err(|_| anyhow::anyhow!("failed to generate password salt"))?;
    let salt_b64 = SaltString::encode_b64(&salt_bytes)
        .map_err(|e| anyhow::anyhow!("salt encoding failed: {e}"))?
        .to_string();

    let salted = derive_salted_password(
        password,
        &salt_b64,
        DEFAULT_ARGON2_M_COST,
        DEFAULT_ARGON2_T_COST,
        DEFAULT_ARGON2_P_COST,
    )?;
    let (_ck, stored_key, server_key) = scram_keys_from_salted_pw(&salted);
    Ok(ScramRecord {
        salt_b64,
        m_cost: DEFAULT_ARGON2_M_COST,
        t_cost: DEFAULT_ARGON2_T_COST,
        p_cost: DEFAULT_ARGON2_P_COST,
        stored_key,
        server_key,
    })
}

fn encode_scram_record(rec: &ScramRecord) -> String {
    format!(
        "{SCRAM_PREFIX}m={},t={},p={}${}${}${}",
        rec.m_cost,
        rec.t_cost,
        rec.p_cost,
        rec.salt_b64,
        encode_hex(&rec.stored_key),
        encode_hex(&rec.server_key)
    )
}

fn parse_stored_record(raw: &str) -> anyhow::Result<ScramRecord> {
    if let Some(rest) = raw.strip_prefix(SCRAM_PREFIX) {
        let parts: Vec<&str> = rest.split('$').collect();
        anyhow::ensure!(parts.len() == 4, "invalid SCRAM record format");
        let mut m_cost = DEFAULT_ARGON2_M_COST;
        let mut t_cost = DEFAULT_ARGON2_T_COST;
        let mut p_cost = DEFAULT_ARGON2_P_COST;
        for kv in parts[0].split(',') {
            if let Some((k, v)) = kv.split_once('=') {
                match k {
                    "m" => m_cost = v.parse()?,
                    "t" => t_cost = v.parse()?,
                    "p" => p_cost = v.parse()?,
                    _ => {}
                }
            }
        }
        let stored = decode_hex(parts[2])?;
        let server = decode_hex(parts[3])?;
        anyhow::ensure!(stored.len() == 32 && server.len() == 32, "invalid key length");
        let mut stored_key = [0u8; 32];
        let mut server_key = [0u8; 32];
        stored_key.copy_from_slice(&stored);
        server_key.copy_from_slice(&server);
        return Ok(ScramRecord {
            salt_b64: parts[1].to_string(),
            m_cost,
            t_cost,
            p_cost,
            stored_key,
            server_key,
        });
    }

    // Legacy `$argon2id$...` PHC compatibility path.
    let parsed = PasswordHash::new(raw).map_err(|e| anyhow::anyhow!("invalid PHC hash: {e}"))?;
    let salt = parsed
        .salt
        .ok_or_else(|| anyhow::anyhow!("PHC hash missing salt"))?;
    let hash = parsed
        .hash
        .ok_or_else(|| anyhow::anyhow!("PHC hash missing digest"))?;
    anyhow::ensure!(hash.len() == 32, "expected 32-byte Argon2id digest");
    let params = Params::try_from(&parsed).map_err(|e| anyhow::anyhow!("PHC params: {e}"))?;
    let mut salted = [0u8; 32];
    salted.copy_from_slice(hash.as_bytes());
    let (_ck, stored_key, server_key) = scram_keys_from_salted_pw(&salted);
    Ok(ScramRecord {
        salt_b64: salt.as_str().to_string(),
        m_cost: params.m_cost(),
        t_cost: params.t_cost(),
        p_cost: params.p_cost(),
        stored_key,
        server_key,
    })
}

/// Hash a password with Argon2id into a 32-byte key using explicit salt and cost params.
pub fn derive_salted_password(
    password: &str,
    salt_b64: &str,
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
) -> anyhow::Result<[u8; 32]> {
    let salt = SaltString::from_b64(salt_b64)
        .map_err(|e| anyhow::anyhow!("invalid Argon2 salt: {e}"))?;
    let params = Params::new(m_cost, t_cost, p_cost, Some(32))
        .map_err(|e| anyhow::anyhow!("invalid Argon2 params: {e}"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut salt_buf = [0u8; 64];
    let salt_bytes = salt
        .decode_b64(&mut salt_buf)
        .map_err(|e| anyhow::anyhow!("salt b64 decode failed: {e}"))?;
    let mut out = [0u8; 32];
    argon2
        .hash_password_into(password.as_bytes(), salt_bytes, &mut out)
        .map_err(|e| anyhow::anyhow!("argon2 hash failed: {e}"))?;
    Ok(out)
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    let tag = hmac::sign(&k, msg);
    let mut out = [0u8; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let d = digest(&SHA256, data);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

fn scram_keys_from_salted_pw(salted_pw: &[u8; 32]) -> ([u8; 32], [u8; 32], [u8; 32]) {
    let client_key = hmac_sha256(salted_pw, b"OxidePlay-ClientKey");
    let stored_key = sha256(&client_key);
    let server_key = hmac_sha256(salted_pw, b"OxidePlay-ServerKey");
    (client_key, stored_key, server_key)
}

fn build_auth_transcript(
    nonce: &[u8; 32],
    cert_fp: &[u8; 32],
    username: &str,
    salt_b64: &str,
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
) -> Vec<u8> {
    let mut msg = Vec::with_capacity(96 + username.len() + salt_b64.len());
    msg.extend_from_slice(b"oxide-play-scram-v2");
    msg.extend_from_slice(nonce);
    msg.extend_from_slice(cert_fp);
    msg.extend_from_slice(&(username.len() as u32).to_be_bytes());
    msg.extend_from_slice(username.as_bytes());
    msg.extend_from_slice(&(salt_b64.len() as u32).to_be_bytes());
    msg.extend_from_slice(salt_b64.as_bytes());
    msg.extend_from_slice(&m_cost.to_be_bytes());
    msg.extend_from_slice(&t_cost.to_be_bytes());
    msg.extend_from_slice(&p_cost.to_be_bytes());
    msg
}

/// Client-side SCRAM proof computation bound to both server `nonce` and TLS certificate `cert_fp`.
///
/// Neither the plaintext password nor `ClientKey` is sent over the network, and an active MITM
/// presenting a different TLS certificate causes authentication to fail immediately on both ends.
#[allow(clippy::too_many_arguments)]
pub fn compute_scram_client_proof(
    password: &str,
    username: &str,
    salt_b64: &str,
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
    nonce: &[u8; 32],
    peer_cert_fp: &[u8; 32],
) -> anyhow::Result<([u8; 32], [u8; 32])> {
    let salted = derive_salted_password(password, salt_b64, m_cost, t_cost, p_cost)?;
    let (client_key, stored_key, server_key) = scram_keys_from_salted_pw(&salted);
    let transcript =
        build_auth_transcript(nonce, peer_cert_fp, username, salt_b64, m_cost, t_cost, p_cost);
    let client_sig = hmac_sha256(&stored_key, &transcript);
    let mut client_proof = [0u8; 32];
    for i in 0..32 {
        client_proof[i] = client_key[i] ^ client_sig[i];
    }
    let expected_server_proof = hmac_sha256(&server_key, &transcript);
    Ok((client_proof, expected_server_proof))
}

/// Host-side SCRAM proof verification returning `Some(server_proof)` on success.
pub fn verify_scram_client_proof(
    record: &ScramRecord,
    username: &str,
    nonce: &[u8; 32],
    host_cert_fp: &[u8; 32],
    client_proof: &[u8; 32],
) -> Option<[u8; 32]> {
    let transcript = build_auth_transcript(
        nonce,
        host_cert_fp,
        username,
        &record.salt_b64,
        record.m_cost,
        record.t_cost,
        record.p_cost,
    );
    let expected_sig = hmac_sha256(&record.stored_key, &transcript);
    let mut recovered_client_key = [0u8; 32];
    for i in 0..32 {
        recovered_client_key[i] = client_proof[i] ^ expected_sig[i];
    }
    let candidate_stored = sha256(&recovered_client_key);
    if !ct_eq_32(&candidate_stored, &record.stored_key) {
        return None;
    }
    Some(hmac_sha256(&record.server_key, &transcript))
}

/// Client-side constant-time verification of the host's mutual authentication proof.
pub fn verify_server_proof(expected: &[u8; 32], actual: &[u8; 32]) -> bool {
    ct_eq_32(expected, actual)
}

#[inline(never)]
fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    std::hint::black_box(diff) == 0
}

/// Generate a cryptographically random 32-byte auth challenge nonce.
pub fn generate_nonce() -> anyhow::Result<[u8; 32]> {
    let rng = SystemRandom::new();
    let mut nonce = [0u8; 32];
    rng.fill(&mut nonce)
        .map_err(|_| anyhow::anyhow!("failed to generate random nonce"))?;
    Ok(nonce)
}
