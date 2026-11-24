//! Validators, ported from desktop-v5/src/main/guards.ts (the parts the store relies on) and the regexes from
//! sync/format.ts. Every guard returns the cleaned value or an `invalid argument: ...` error.
//! Lengths count UTF-16 units like the JS originals, so limits match v5 exactly.
use anyhow::{Result, anyhow, bail};
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::LazyLock;

pub const TITLE_MAX: usize = 1_000;
pub const BODY_MAX: usize = 5_000_000;
pub const TAG_MAX: usize = 100;
pub const TAGS_MAX: usize = 50;
pub const QUERY_MAX: usize = 500;
pub const SETTING_KEY_MAX: usize = 128;
pub const SETTING_VALUE_BYTES_MAX: usize = 64 * 1024;

pub static DEVICE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9]{8,32}$").unwrap());
/// Note ids (also what sync file names allow).
pub static NOTE_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{8,64}$").unwrap());
const EDIT: &str = "[0-8][0-9]{12}-[0-9a-z]{4}-[a-z0-9]{8,32}";
/// An edit rev (HLC) or a merge rev.
pub static REV_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("^(?:{EDIT}|[0-9]{{13}}-[0-9a-z]{{4}}-[a-z0-9]{{8,32}}~[0-9a-f]{{8}})$")).unwrap()
});
static SETTING_KEY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9_.]+$").unwrap());

pub fn invalid(msg: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("invalid argument: {msg}")
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn max_len(v: &str, name: &str, max: usize) -> Result<()> {
    if utf16_len(v) > max {
        return Err(invalid(format!("{name} is too long (max {max})")));
    }
    Ok(())
}

pub fn id(v: &str) -> Result<&str> {
    if !NOTE_ID_RE.is_match(v) {
        return Err(invalid("id has an invalid format"));
    }
    Ok(v)
}

pub fn tag_name(v: &str) -> Result<String> {
    max_len(v, "tag", TAG_MAX)?;
    let t = v.trim();
    if t.is_empty()
        || t.chars().any(|c| c.is_ascii_control())
        || t.starts_with('/')
        || t.ends_with('/')
        || t.contains("//")
    {
        return Err(invalid("tag name is malformed"));
    }
    Ok(t.to_string())
}

/// Validates, trims and de-duplicates (case-insensitively, first spelling wins).
pub fn tag_list(v: &[String]) -> Result<Vec<String>> {
    if v.len() > TAGS_MAX {
        return Err(invalid(format!("too many tags (max {TAGS_MAX})")));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for t in v {
        let name = tag_name(t)?;
        if seen.insert(name.to_lowercase()) {
            out.push(name);
        }
    }
    Ok(out)
}

/// Title and body size limits (the NoteInput / NotePatch part of v5's guards).
pub fn note_text(title: Option<&str>, body: Option<&str>) -> Result<()> {
    if let Some(t) = title {
        max_len(t, "title", TITLE_MAX)?;
    }
    if let Some(b) = body {
        max_len(b, "body", BODY_MAX)?;
    }
    Ok(())
}

pub fn query(v: &str) -> Result<&str> {
    max_len(v, "query", QUERY_MAX)?;
    Ok(v)
}

/// Keys under `sys.` belong to the store (e.g. the HLC device id); callers may not set them.
pub fn setting_key(v: &str) -> Result<&str> {
    max_len(v, "key", SETTING_KEY_MAX)?;
    if !SETTING_KEY_RE.is_match(v) {
        return Err(invalid("key must match /^[a-z0-9_.]+$/"));
    }
    if v.starts_with("sys.") {
        return Err(invalid("key is reserved"));
    }
    Ok(v)
}

/// Returns the JSON text to store.
pub fn setting_value_json(v: &Value) -> Result<String> {
    let json = serde_json::to_string(v).map_err(|_| invalid("value is not JSON-serialisable"))?;
    if json.len() > SETTING_VALUE_BYTES_MAX {
        bail!("invalid argument: value is too large (max 64 KB)");
    }
    Ok(json)
}
