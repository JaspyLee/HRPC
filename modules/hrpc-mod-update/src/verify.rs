//! Pure-Rust Ed25519 manifest signing/verification and BLAKE3 artifact integrity checks.

use crate::types::SignedReleaseManifest;
use hrpc_proto::PROTOCOL_VERSION;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use std::fs::File;
use std::io::Read;
use std::path::Path;

pub fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn decode_hex(raw: &str) -> Result<Vec<u8>, String> {
    let clean: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if clean.len() % 2 != 0 {
        return Err("hex string must have even length".to_string());
    }
    let mut out = Vec::with_capacity(clean.len() / 2);
    let bytes = clean.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let pair = std::str::from_utf8(&bytes[i..i + 2]).map_err(|_| "invalid hex utf8")?;
        let val = u8::from_str_radix(pair, 16).map_err(|e| format!("invalid hex byte: {e}"))?;
        out.push(val);
        i += 2;
    }
    Ok(out)
}

/// Case-insensitive exact or prefix match for git commit SHAs (>= 7 hex chars).
pub fn sha_matches(a: &str, b: &str) -> bool {
    let a = a.trim().to_ascii_lowercase();
    let b = b.trim().to_ascii_lowercase();
    if a.is_empty() || b.is_empty() || a == "unknown" || b == "unknown" {
        return false;
    }
    if a == b {
        return true;
    }
    let min_len = a.len().min(b.len());
    min_len >= 7 && (a.starts_with(&b) || b.starts_with(&a))
}

/// Generates a new Ed25519 keypair encoded as `(pkcs8_private_hex, raw_public_hex)`.
pub fn generate_ed25519_keypair_hex() -> Result<(String, String), String> {
    let rng = SystemRandom::new();
    let doc = Ed25519KeyPair::generate_pkcs8(&rng)
        .map_err(|_| "failed to generate Ed25519 PKCS#8 keypair".to_string())?;
    let pair = Ed25519KeyPair::from_pkcs8(doc.as_ref())
        .map_err(|_| "failed to parse generated Ed25519 keypair".to_string())?;
    Ok((encode_hex(doc.as_ref()), encode_hex(pair.public_key().as_ref())))
}

/// Signs raw manifest bytes using a hex-encoded PKCS#8 Ed25519 private key.
pub fn sign_manifest_bytes(manifest_bytes: &[u8], pkcs8_private_hex: &str) -> Result<String, String> {
    let pkcs8 = decode_hex(pkcs8_private_hex)?;
    let pair = Ed25519KeyPair::from_pkcs8(&pkcs8)
        .map_err(|_| "invalid Ed25519 PKCS#8 private key".to_string())?;
    let sig = pair.sign(manifest_bytes);
    Ok(encode_hex(sig.as_ref()))
}

/// Verifies an Ed25519 signature over raw manifest bytes and checks protocol compatibility.
pub fn verify_manifest_signature(
    manifest_bytes: &[u8],
    signature_hex: &str,
    pubkey_hex: &str,
) -> Result<SignedReleaseManifest, String> {
    let pubkey = decode_hex(pubkey_hex)?;
    if pubkey.len() != 32 {
        return Err(format!(
            "Ed25519 public key must be 32 bytes (got {})",
            pubkey.len()
        ));
    }
    let sig = decode_hex(signature_hex)?;
    if sig.len() != 64 {
        return Err(format!(
            "Ed25519 signature must be 64 bytes (got {})",
            sig.len()
        ));
    }
    let verifier = UnparsedPublicKey::new(&ED25519, &pubkey);
    verifier
        .verify(manifest_bytes, &sig)
        .map_err(|_| "manifest Ed25519 signature verification failed".to_string())?;

    let manifest: SignedReleaseManifest = serde_json::from_slice(manifest_bytes)
        .map_err(|e| format!("invalid release manifest JSON: {e}"))?;
    if manifest.schema_version != 1 {
        return Err(format!(
            "unsupported release manifest schema_version {}",
            manifest.schema_version
        ));
    }
    if manifest.min_protocol_version > PROTOCOL_VERSION {
        return Err(format!(
            "release requires protocol version {} (local is {PROTOCOL_VERSION})",
            manifest.min_protocol_version
        ));
    }
    Ok(manifest)
}

pub fn hash_file_blake3(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

pub fn hash_file_blake3_short(path: &Path) -> Result<String, String> {
    let full = hash_file_blake3(path)?;
    Ok(full.chars().take(12).collect())
}

pub fn verify_file_blake3(path: &Path, expected_hex: &str) -> Result<String, String> {
    let actual = hash_file_blake3(path)?;
    let expected = expected_hex.trim().to_ascii_lowercase();
    if actual != expected {
        return Err(format!(
            "BLAKE3 mismatch for {}: expected {expected}, got {actual}",
            path.display()
        ));
    }
    Ok(actual)
}
