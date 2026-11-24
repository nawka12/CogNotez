//! Locked-note envelopes (v4 and v5 formats), ported from desktop-v5/src/main/crypto/notecrypto.ts.
//!
//! v4 (read only), desktop/src/js/encryption.js: the stored cipher is the UTF-8 bytes of the JSON string
//!   { v:1, alg:'AES-256-GCM', kdf:'PBKDF2-SHA256', iter, salt, iv, ct, tag }   (all binary fields base64)
//!   key = PBKDF2-SHA256(password UTF-8, salt, iter, 32); AES-256-GCM, 12-byte IV, 16-byte tag, NO AAD;
//!   plaintext = UTF-8 JSON {content}. A missing `iter` means 210000.
//! v5 (read/write): { v:5, kdf:'pbkdf2-sha256', iter:600000, salt, iv, ct, tag }, AAD = UTF-8 of the note id,
//!   plaintext = UTF-8 JSON {body}. Fresh 16-byte salt per note (and per password change), fresh 12-byte IV per encrypt.
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use anyhow::{Result, anyhow};
use base64::Engine;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use serde_json::Value;
use zeroize::Zeroizing;

pub const V5_ITER: u32 = 600_000;
const V4_DEFAULT_ITER: u32 = 210_000;
const V4_ITER_RANGE: (f64, f64) = (10_000.0, 2_000_000.0);
const V5_ITER_RANGE: (f64, f64) = (100_000.0, 2_000_000.0);

pub const WRONG_PASSWORD: &str = "wrong password";

/// Every failure while opening reads the same, so nothing says which step failed.
/// Callers can tell it apart with `err.downcast_ref::<WrongPassword>()`.
#[derive(Debug)]
pub struct WrongPassword;
impl std::fmt::Display for WrongPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(WRONG_PASSWORD)
    }
}
impl std::error::Error for WrongPassword {}
fn wrong() -> anyhow::Error {
    anyhow::Error::new(WrongPassword)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    pub iter: u32,
    pub salt: Vec<u8>,
    pub iv: Vec<u8>,
    pub ct: Vec<u8>,
    pub tag: Vec<u8>,
}

pub struct Opened {
    pub text: String,
    /// Derived with the envelope's own salt/iter. Zeroed on drop.
    pub key: Zeroizing<[u8; 32]>,
    pub salt: Vec<u8>,
    pub iter: u32,
}

impl std::fmt::Debug for Opened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Opened").field("iter", &self.iter).finish_non_exhaustive() // never prints the text or the key
    }
}

/// PBKDF2-HMAC-SHA256, 32 bytes. Shared by note locks and the v4 sync-file importer.
pub fn derive_key(password: &str, salt: &[u8], iter: u32) -> [u8; 32] {
    pbkdf2::pbkdf2_hmac_array::<sha2::Sha256, 32>(password.as_bytes(), salt, iter)
}

pub fn new_salt() -> [u8; 16] {
    rand::random()
}

/// JS `Number(v)` for the JSON values an `iter` field can hold (NaN for anything else).
fn js_number(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() { 0.0 } else { t.parse().unwrap_or(f64::NAN) }
        }
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Null => 0.0,
        _ => f64::NAN,
    }
}

fn clamp((lo, hi): (f64, f64), n: f64) -> u32 {
    n.floor().clamp(lo, hi) as u32
}

/// Node's `Buffer.from(s, 'base64')` is lenient: URL-safe alphabet, missing padding, stray characters.
fn b64(v: Option<&Value>) -> Result<Vec<u8>> {
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    let Some(Value::String(s)) = v else { return Err(wrong()) };
    let mut clean: Vec<u8> = s
        .bytes()
        .take_while(|&b| b != b'=')
        .filter_map(|b| match b {
            b'-' => Some(b'+'),
            b'_' => Some(b'/'),
            b if b.is_ascii_alphanumeric() || b == b'+' || b == b'/' => Some(b),
            _ => None,
        })
        .collect();
    if clean.len() % 4 == 1 {
        clean.pop(); // a dangling sextet carries no byte
    }
    LENIENT.decode(clean).map_err(|_| wrong())
}

/// The envelope comes from a file, so nothing in it is trusted: shapes, sizes and `iter` are all checked.
pub fn parse_envelope(cipher: &[u8], format: Option<&str>) -> Result<Envelope> {
    let Ok(Value::Object(o)) = serde_json::from_str::<Value>(&String::from_utf8_lossy(cipher)) else {
        return Err(wrong());
    };
    let is = |k: &str, want: &str| o.get(k).and_then(Value::as_str) == Some(want);
    let iter = match format {
        Some("v4") => {
            if o.get("v").and_then(Value::as_f64) != Some(1.0) || !is("alg", "AES-256-GCM") {
                return Err(wrong());
            }
            // JS: `o.iter === undefined || o.iter === 0` (a number zero only; the string "0" clamps up instead).
            match o.get("iter") {
                None => V4_DEFAULT_ITER,
                Some(Value::Number(n)) if n.as_f64() == Some(0.0) => V4_DEFAULT_ITER,
                Some(v) => {
                    Some(js_number(v)).filter(|n| n.is_finite()).map_or(V4_DEFAULT_ITER, |n| clamp(V4_ITER_RANGE, n))
                }
            }
        }
        Some("v5") => {
            if o.get("v").and_then(Value::as_f64) != Some(5.0) || !is("kdf", "pbkdf2-sha256") {
                return Err(wrong());
            }
            let n = o.get("iter").map_or(f64::NAN, js_number);
            if n.is_finite() { clamp(V5_ITER_RANGE, n) } else { V5_ITER }
        }
        _ => return Err(wrong()),
    };
    let env = Envelope {
        iter,
        salt: b64(o.get("salt"))?,
        iv: b64(o.get("iv"))?,
        ct: b64(o.get("ct"))?,
        tag: b64(o.get("tag"))?,
    };
    if env.iv.len() != 12 || env.tag.len() != 16 || env.salt.len() < 8 {
        return Err(wrong());
    }
    Ok(env)
}

fn gcm_open(env: &Envelope, key: &[u8; 32], aad: Option<&[u8]>) -> Result<String> {
    let c = Aes256Gcm::new_from_slice(key).map_err(|_| wrong())?;
    let mut msg = env.ct.clone();
    msg.extend_from_slice(&env.tag);
    let pt = c
        .decrypt(Nonce::from_slice(&env.iv), Payload { msg: &msg, aad: aad.unwrap_or_default() })
        .map_err(|_| wrong())?;
    Ok(String::from_utf8_lossy(&pt).into_owned())
}

/// v5 AAD candidates: the note id first, then (for a sync conflicted copy, docs/v5/sync-v2.md §8) the id of the
/// note it was split from, whose AAD the copied ciphertext still carries until it is re-sealed.
fn open_aad(env: &Envelope, key: &[u8; 32], ids: &[&str]) -> Result<String> {
    let Some((last, rest)) = ids.split_last() else { return gcm_open(env, key, Some(b"")) };
    for id in rest {
        if let Ok(t) = gcm_open(env, key, Some(id.as_bytes())) {
            return Ok(t);
        }
    }
    gcm_open(env, key, Some(last.as_bytes()))
}

/// Decrypts with a password. Fails with `WrongPassword` for anything that does not open. `ids` only matters for v5.
pub fn open_with_password(cipher: &[u8], format: Option<&str>, ids: &[&str], password: &str) -> Result<Opened> {
    let env = parse_envelope(cipher, format)?;
    let key = Zeroizing::new(derive_key(password, &env.salt, env.iter));
    let v5 = format == Some("v5");
    let text = if v5 { open_aad(&env, &key, ids)? } else { gcm_open(&env, &key, None)? };
    let Ok(Value::Object(json)) = serde_json::from_str::<Value>(&text) else { return Err(wrong()) };
    let Some(Value::String(field)) = json.get(if v5 { "body" } else { "content" }) else { return Err(wrong()) };
    Ok(Opened { text: field.clone(), key, salt: env.salt, iter: env.iter })
}

/// Decrypts a v5 cipher with an already derived key.
pub fn open_v5(cipher: &[u8], ids: &[&str], key: &[u8; 32]) -> Result<String> {
    let env = parse_envelope(cipher, Some("v5"))?;
    let Ok(Value::Object(json)) = serde_json::from_str::<Value>(&open_aad(&env, key, ids)?) else {
        return Err(wrong());
    };
    match json.get("body") {
        Some(Value::String(b)) => Ok(b.clone()),
        _ => Err(wrong()),
    }
}

/// Encrypts a body as a v5 envelope (fresh IV every call). `salt`/`iter` must be the ones `key` was derived with.
pub fn seal_v5(id: &str, body: &str, key: &[u8; 32], salt: &[u8], iter: u32) -> Result<Vec<u8>> {
    #[derive(serde::Serialize)]
    struct Plain<'a> {
        body: &'a str,
    }
    let iv: [u8; 12] = rand::random();
    let c = Aes256Gcm::new_from_slice(key).map_err(|e| anyhow!("{e}"))?;
    let plain = serde_json::to_vec(&Plain { body })?;
    let mut ct = c
        .encrypt(Nonce::from_slice(&iv), Payload { msg: &plain, aad: id.as_bytes() })
        .map_err(|_| anyhow!("encryption failed"))?;
    let tag = ct.split_off(ct.len() - 16);
    let e = base64::engine::general_purpose::STANDARD;
    Ok(format!(
        r#"{{"v":5,"kdf":"pbkdf2-sha256","iter":{iter},"salt":"{}","iv":"{}","ct":"{}","tag":"{}"}}"#,
        e.encode(salt),
        e.encode(iv),
        e.encode(&ct),
        e.encode(&tag)
    )
    .into_bytes())
}
