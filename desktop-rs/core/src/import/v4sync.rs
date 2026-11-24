//! CogNotez 4 Google Drive sync file (`cognotez_sync_backup.json`, desktop/src/js/google-drive-sync.js + encryption.js),
//! ported from desktop-v5/src/main/import/v4sync.ts.
//!
//! Plain: the flat database export (`exportDataForSync().data`: notes, tags, note_tags, ai_conversations, metadata)
//!   plus `_syncMeta`. That is the backup blob format, so it goes through the normal import.
//! Encrypted: the same JSON (UTF-8) sealed in the envelope
//!   { v:1, alg:'AES-256-GCM', kdf:'PBKDF2-SHA256', iter, salt, iv, ct, tag } (binary fields base64)
//!   key = PBKDF2-SHA256(passphrase, salt, iter, 32 bytes); 12-byte IV, 16-byte tag, no AAD.
//! The envelope is untrusted: `iter` is clamped so a tampered file cannot freeze the app.
use crate::crypto::notecrypto::derive_key;
use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::Engine;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use serde_json::Value;

pub const NEEDS_PASSPHRASE: &str = "needs passphrase";
pub const WRONG_PASSPHRASE: &str = "wrong passphrase";
const V4_DEFAULT_ITER: u32 = 210_000;
pub const SYNC_ITER_RANGE: (u32, u32) = (100_000, 2_000_000);

/// The two outcomes the UI reacts to: `err.downcast_ref::<PassphraseError>()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassphraseError {
    Needed,
    Wrong,
}

impl std::fmt::Display for PassphraseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            PassphraseError::Needed => NEEDS_PASSPHRASE,
            PassphraseError::Wrong => WRONG_PASSPHRASE,
        })
    }
}

impl std::error::Error for PassphraseError {}

/// JS `Number(n)` clamped: undefined/0 means the v4 default; anything not finite too.
pub fn clamp_iter(n: Option<&Value>) -> u32 {
    let v = match n {
        None | Some(Value::Null) => V4_DEFAULT_ITER as f64,
        Some(Value::Number(x)) => match x.as_f64() {
            Some(0.0) => V4_DEFAULT_ITER as f64,
            Some(f) => f,
            None => V4_DEFAULT_ITER as f64,
        },
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(f64::NAN), // Number('x') is NaN -> default
        Some(_) => f64::NAN,
    };
    if !v.is_finite() {
        return V4_DEFAULT_ITER;
    }
    (v.floor().clamp(SYNC_ITER_RANGE.0 as f64, SYNC_ITER_RANGE.1 as f64)) as u32
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// v4's own `isEncrypted` test.
pub fn is_encrypted_envelope(o: &Value) -> bool {
    o.as_object().is_some_and(|m| {
        m.get("v").and_then(Value::as_f64) == Some(1.0)
            && m.get("alg").and_then(Value::as_str) == Some("AES-256-GCM")
            && truthy(m.get("ct"))
            && truthy(m.get("tag"))
    })
}

/// Like Node's `Buffer.from(s, 'base64')`: padding optional, whitespace ignored; bad input yields what failed to decode.
fn b64(v: Option<&Value>) -> Vec<u8> {
    static ENGINE: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent).with_decode_allow_trailing_bits(true),
    );
    let s: String = v.and_then(Value::as_str).unwrap_or("").chars().filter(|c| !c.is_whitespace()).collect();
    ENGINE.decode(s).unwrap_or_default()
}

/// Returns the decrypted database blob (parsed JSON). Any failure to open reads as 'wrong passphrase'.
pub fn decrypt_sync_envelope(env: &Value, passphrase: &str) -> Result<Value, PassphraseError> {
    let get = |k: &str| env.get(k);
    let (iv, tag, salt) = (b64(get("iv")), b64(get("tag")), b64(get("salt")));
    if iv.len() != 12 || tag.len() != 16 || salt.len() < 8 {
        return Err(PassphraseError::Wrong);
    }
    let mut key = derive_key(passphrase, &salt, clamp_iter(get("iter")));
    let mut sealed = b64(get("ct"));
    sealed.extend_from_slice(&tag); // aes-gcm wants ct || tag
    let plain = Aes256Gcm::new_from_slice(&key).ok().and_then(|c| c.decrypt(Nonce::from_slice(&iv), sealed.as_slice()).ok());
    key.fill(0);
    plain.and_then(|p| serde_json::from_slice(&p).ok()).ok_or(PassphraseError::Wrong)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub const PASS: &str = "correct horse battery";
    pub fn fx(name: &str) -> String {
        format!("{}/../../desktop-v5/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
    }
    fn enc() -> Value {
        serde_json::from_str(&std::fs::read_to_string(fx("v4-sync-encrypted.json")).unwrap()).unwrap()
    }

    #[test]
    fn recognises_the_v4_envelope_and_decrypts_the_vector() {
        let e = enc();
        assert!(is_encrypted_envelope(&e));
        assert_eq!(e["iter"], 210000);
        let plain = decrypt_sync_envelope(&e, PASS).unwrap();
        assert_eq!(plain["notes"].as_object().unwrap().len(), 2);
        assert_eq!(plain["_syncMeta"]["syncVersion"], 3);
        assert_eq!(decrypt_sync_envelope(&e, "nope nope nope"), Err(PassphraseError::Wrong));
        let mut bad = e.clone();
        bad["tag"] = json!("AAAA");
        assert_eq!(decrypt_sync_envelope(&bad, PASS), Err(PassphraseError::Wrong));
        assert_eq!(PassphraseError::Wrong.to_string(), "wrong passphrase");
        assert_eq!(PassphraseError::Needed.to_string(), "needs passphrase");
    }

    #[test]
    fn the_envelope_test_matches_v4s() {
        assert!(!is_encrypted_envelope(&json!({"notes": {}})));
        assert!(!is_encrypted_envelope(&json!({"v": 2, "alg": "AES-256-GCM", "ct": "x", "tag": "y"})));
        assert!(!is_encrypted_envelope(&json!({"v": 1, "alg": "AES-256-GCM", "ct": "", "tag": "y"})));
        assert!(!is_encrypted_envelope(&json!("str")));
    }

    #[test]
    fn clamps_the_iteration_count_from_the_file() {
        assert_eq!(SYNC_ITER_RANGE, (100_000, 2_000_000));
        let c = |v: Value| clamp_iter(Some(&v));
        assert_eq!(
            [clamp_iter(None), c(json!(0)), c(json!(1)), c(json!(1e12)), c(json!(-5)), c(json!("x")), c(json!(300_000))],
            [210_000, 210_000, 100_000, 2_000_000, 100_000, 210_000, 300_000]
        );
    }
}
