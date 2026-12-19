//! Post-quantum cryptography: hybrid X25519 + ML-KEM-768 key encapsulation
//! (FIPS 203) with XChaCha20-Poly1305 authenticated encryption.
//!
//! Used for:
//! - end-to-end sealed API request bodies and sealed API responses, adding a
//!   post-quantum confidentiality layer inside TLS;
//! - key generation and round-trip tested envelope sealing for application
//!   secrets.
//!
//! The hybrid construction combines a classical X25519 shared secret and an
//! ML-KEM-768 shared secret through HKDF-SHA256, so an attacker must break
//! both algorithms to recover a key.

use std::fs;
use std::path::Path;

use anyhow::{anyhow, Context};
use pqc_kem::aead_wrap::{open_hybrid, seal_hybrid, SealedBox};
use pqc_kem::fips203::HybridKemKeypair;
use pqc_kem::HybridPublicKey;
use rand::rngs::OsRng;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const ALGORITHM: &str = "X25519+ML-KEM-768";
pub const AEAD_SUITE: &str = "XChaCha20-Poly1305";
pub const REQUEST_CONTEXT: &[u8] = b"sanchay-api-request-v1";
pub const RESPONSE_CONTEXT: &[u8] = b"sanchay-api-response-v1";
pub const SECRET_KEY_BYTES: usize = 96;
pub const PUBLIC_KEY_BYTES: usize = 1216;

/// Server-side hybrid post-quantum keypair.
///
/// The secret key material is held by the KEM crate in a zeroizing type and is
/// never serialized into responses. `Debug` never prints secret bytes.
pub struct PqcKey {
    keypair: HybridKemKeypair,
    key_id: String,
}

impl std::fmt::Debug for PqcKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PqcKey")
            .field("algorithm", &ALGORITHM)
            .field("key_id", &self.key_id)
            .finish()
    }
}

impl PqcKey {
    /// Generate a fresh hybrid keypair from the operating system CSPRNG.
    pub fn generate() -> anyhow::Result<Self> {
        let keypair = HybridKemKeypair::generate(&mut OsRng)
            .map_err(|e| anyhow!("generating hybrid PQC keypair failed: {e}"))?;
        Self::from_keypair(keypair)
    }

    fn from_keypair(keypair: HybridKemKeypair) -> anyhow::Result<Self> {
        let public = keypair.public_key();
        let public_bytes = public
            .to_bytes()
            .map_err(|e| anyhow!("encoding hybrid public key failed: {e}"))?;
        let key_id = key_id_for(&public_bytes);
        Ok(Self { keypair, key_id })
    }

    /// Load a keypair from a 96-byte hex secret (`x25519_sk || mlkem_d || mlkem_z`).
    pub fn from_secret_hex(secret_hex: &str) -> anyhow::Result<Self> {
        let clean: String = secret_hex.chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = hex::decode(&clean).context("PQC secret key must be hex")?;
        if bytes.len() != SECRET_KEY_BYTES {
            return Err(anyhow!(
                "PQC secret key must be {SECRET_KEY_BYTES} bytes ({} hex chars), got {} bytes",
                SECRET_KEY_BYTES * 2,
                bytes.len()
            ));
        }
        let keypair = HybridKemKeypair::from_secret_bytes(&bytes)
            .map_err(|e| anyhow!("invalid PQC secret key: {e}"))?;
        Self::from_keypair(keypair)
    }

    /// Load from `SANCHAY_PQC_SECRET_KEY`, or from `PQC_KEY_FILE`, or generate
    /// an ephemeral key when neither is configured.
    pub fn from_env_or_generate() -> anyhow::Result<Self> {
        if let Ok(secret) = std::env::var("SANCHAY_PQC_SECRET_KEY") {
            if !secret.trim().is_empty() {
                return Self::from_secret_hex(&secret).context("loading SANCHAY_PQC_SECRET_KEY");
            }
        }
        if let Ok(path) = std::env::var("PQC_KEY_FILE") {
            let p = Path::new(&path);
            if p.exists() {
                let secret = fs::read_to_string(p)
                    .with_context(|| format!("reading PQC key file {path}"))?;
                return Self::from_secret_hex(&secret)
                    .with_context(|| format!("parsing PQC key file {path}"));
            }
        }
        let key = Self::generate()?;
        if let Ok(path) = std::env::var("PQC_KEY_FILE") {
            if !path.trim().is_empty() {
                write_secret_file(Path::new(&path), &key.secret_hex()?)?;
            }
        }
        Ok(key)
    }

    /// Hex-encoded 96-byte secret key. Treat this as a deployment secret.
    pub fn secret_hex(&self) -> anyhow::Result<String> {
        let secret = self
            .keypair
            .to_secret_bytes()
            .map_err(|e| anyhow!("encoding PQC secret key failed: {e}"))?;
        Ok(hex::encode(secret.as_bytes()))
    }

    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    pub fn public_key(&self) -> HybridPublicKey {
        self.keypair.public_key()
    }

    /// Canonical 1216-byte public key encoded as hex (safe to publish).
    pub fn public_key_hex(&self) -> anyhow::Result<String> {
        let bytes = self
            .public_key()
            .to_bytes()
            .map_err(|e| anyhow!("encoding hybrid public key failed: {e}"))?;
        Ok(hex::encode(bytes))
    }

    /// Public key as the crate's JSON wire object plus metadata.
    pub fn public_bundle(&self) -> anyhow::Result<Value> {
        let public = self.public_key();
        let public_json: Value =
            serde_json::from_str(&public.to_json().map_err(|e| anyhow!("{e}"))?)
                .context("decoding public key json")?;
        Ok(json!({
            "algorithm": ALGORITHM,
            "aead": AEAD_SUITE,
            "key_id": self.key_id,
            "public_key": public_json,
            "public_key_hex": self.public_key_hex()?,
            "request_context": String::from_utf8_lossy(REQUEST_CONTEXT),
            "response_context": String::from_utf8_lossy(RESPONSE_CONTEXT),
        }))
    }

    /// Seal `plaintext` to this server's public key.
    pub fn seal(&self, plaintext: &[u8], context: &[u8], aad: &[u8]) -> anyhow::Result<Value> {
        seal_to_public(
            &self.keypair.public_key(),
            plaintext,
            context,
            aad,
            &self.key_id,
        )
    }

    /// Open a sealed envelope addressed to this server key.
    ///
    /// Accepts the full envelope (`{algorithm, aead, key_id, sealed}`), a
    /// wrapper (`{"pqc_envelope": <envelope or sealed box>}`), or a bare
    /// sealed box.
    pub fn open(&self, envelope: &Value, context: &[u8], aad: &[u8]) -> anyhow::Result<Vec<u8>> {
        let node = envelope
            .get("pqc_envelope")
            .filter(|inner| inner.is_object())
            .unwrap_or(envelope);
        if let Some(kid) = envelope
            .get("key_id")
            .and_then(Value::as_str)
            .or_else(|| node.get("key_id").and_then(Value::as_str))
        {
            if kid != self.key_id {
                return Err(anyhow!(
                    "sealed envelope was created for a different server key"
                ));
            }
        }
        let sealed_value = node.get("sealed").unwrap_or(node);
        let sealed: SealedBox = serde_json::from_value(sealed_value.clone())
            .map_err(|_| anyhow!("malformed sealed envelope"))?;
        let plaintext = open_hybrid(&self.keypair, &sealed, context, aad)
            .map_err(|_| anyhow!("sealed envelope failed authentication"))?;
        Ok(plaintext.to_vec())
    }
}

fn write_secret_file(path: &Path, secret_hex: &str) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).ok();
        }
    }
    fs::write(path, secret_hex)
        .with_context(|| format!("writing PQC key file {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Domain-separated short identifier derived from the canonical public key.
pub fn key_id_for(public_key_bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"sanchay-pqc-key-id-v1\0");
    hasher.update(public_key_bytes);
    let digest = hasher.finalize();
    format!("pqc_{}", hex::encode(&digest[..10]))
}

/// Parse a canonical 1216-byte hex public key.
pub fn public_from_hex(public_hex: &str) -> anyhow::Result<HybridPublicKey> {
    let bytes = hex::decode(public_hex.trim()).context("public key must be hex")?;
    if bytes.len() != PUBLIC_KEY_BYTES {
        return Err(anyhow!(
            "public key must be {PUBLIC_KEY_BYTES} bytes, got {}",
            bytes.len()
        ));
    }
    HybridPublicKey::from_bytes(&bytes).map_err(|e| anyhow!("invalid hybrid public key: {e}"))
}

/// Seal a payload to any published hybrid public key. This is the client-side
/// primitive documented for manufacturers and retailers.
pub fn seal_to_public(
    recipient: &HybridPublicKey,
    plaintext: &[u8],
    context: &[u8],
    aad: &[u8],
    key_id: &str,
) -> anyhow::Result<Value> {
    let sealed = seal_hybrid(&mut OsRng, recipient, context, aad, plaintext)
        .map_err(|e| anyhow!("PQC sealing failed: {e}"))?;
    let sealed_json = serde_json::to_value(&sealed).context("encoding sealed box")?;
    Ok(json!({
        "algorithm": ALGORITHM,
        "aead": AEAD_SUITE,
        "key_id": key_id,
        "sealed": sealed_json,
    }))
}

/// Open a sealed box with a client-held ephemeral/server keypair (for tests
/// and for clients.kept here so the wire format has one canonical opener).
pub fn open_with_keypair(
    keypair: &HybridKemKeypair,
    envelope: &Value,
    context: &[u8],
    aad: &[u8],
) -> anyhow::Result<Vec<u8>> {
    let node = envelope
        .get("pqc_envelope")
        .filter(|inner| inner.is_object())
        .unwrap_or(envelope);
    let sealed_value = node.get("sealed").unwrap_or(node);
    let sealed: SealedBox = serde_json::from_value(sealed_value.clone())
        .map_err(|_| anyhow!("malformed sealed envelope"))?;
    let plaintext = open_hybrid(keypair, &sealed, context, aad)
        .map_err(|_| anyhow!("sealed envelope failed authentication"))?;
    Ok(plaintext.to_vec())
}

/// AAD binding a sealed request to its HTTP method and path.
pub fn request_aad(method: &str, path: &str) -> Vec<u8> {
    format!("{method} {path}").into_bytes()
}

/// Generate a fresh ephemeral hybrid keypair and return it together with its
/// canonical public-key hex, for clients that want a sealed API response.
pub fn generate_ephemeral() -> anyhow::Result<(HybridKemKeypair, String, String)> {
    let keypair = HybridKemKeypair::generate(&mut OsRng)
        .map_err(|e| anyhow!("generating ephemeral PQC keypair failed: {e}"))?;
    let public = keypair.public_key();
    let bytes = public
        .to_bytes()
        .map_err(|e| anyhow!("encoding ephemeral public key failed: {e}"))?;
    Ok((keypair, hex::encode(&bytes), key_id_for(&bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_seal_roundtrip_and_context_binding() {
        let server = PqcKey::generate().unwrap();
        let payload = br#"{"customer_email":"a@b.test","product_id":7}"#;

        let envelope = server
            .seal(payload, REQUEST_CONTEXT, b"POST /api/v1/x")
            .unwrap();
        let opened = server
            .open(&envelope, REQUEST_CONTEXT, b"POST /api/v1/x")
            .unwrap();
        assert_eq!(opened, payload);

        // Wrong AAD, wrong context, tampering and wrong key must all fail.
        assert!(server
            .open(&envelope, REQUEST_CONTEXT, b"POST /api/v1/y")
            .is_err());
        assert!(server
            .open(&envelope, RESPONSE_CONTEXT, b"POST /api/v1/x")
            .is_err());
        let other = PqcKey::generate().unwrap();
        assert!(other
            .open(&envelope, REQUEST_CONTEXT, b"POST /api/v1/x")
            .is_err());

        let mut tampered = envelope.clone();
        let body = tampered["sealed"]["ciphertext"].as_str().unwrap();
        let mut chars: Vec<char> = body.chars().collect();
        chars[0] = if chars[0] == 'A' { 'B' } else { 'A' };
        tampered["sealed"]["ciphertext"] = Value::String(chars.into_iter().collect());
        assert!(server
            .open(&tampered, REQUEST_CONTEXT, b"POST /api/v1/x")
            .is_err());
    }

    #[test]
    fn secret_key_roundtrips_and_public_key_hex_parses() {
        let key = PqcKey::generate().unwrap();
        let secret = key.secret_hex().unwrap();
        assert_eq!(secret.len(), SECRET_KEY_BYTES * 2);
        let restored = PqcKey::from_secret_hex(&secret).unwrap();
        assert_eq!(restored.key_id(), key.key_id());

        let public_hex = key.public_key_hex().unwrap();
        let parsed = public_from_hex(&public_hex).unwrap();
        let envelope = seal_to_public(
            &parsed,
            b"hello pqc",
            RESPONSE_CONTEXT,
            b"POST /api/v1/test",
            key.key_id(),
        )
        .unwrap();
        let plain = restored
            .open(&envelope, RESPONSE_CONTEXT, b"POST /api/v1/test")
            .unwrap();
        assert_eq!(plain, b"hello pqc");
    }

    #[test]
    fn client_ephemeral_response_key_can_open_server_seal() {
        let server = PqcKey::generate().unwrap();
        let (client_kp, public_hex, _kid) = generate_ephemeral().unwrap();
        let client_pub = public_from_hex(&public_hex).unwrap();
        let envelope = seal_to_public(
            &client_pub,
            b"{\"ok\":true}",
            RESPONSE_CONTEXT,
            b"GET /api/v1/example",
            server.key_id(),
        )
        .unwrap();
        let plain = open_with_keypair(
            &client_kp,
            &envelope,
            RESPONSE_CONTEXT,
            b"GET /api/v1/example",
        )
        .unwrap();
        assert_eq!(plain, b"{\"ok\":true}");
    }
}
