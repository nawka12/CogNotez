//! CogNotez 4 -> 5 mapping, ported from desktop-v5/src/main/import/v4.ts. The caller supplies the parsed v4 database
//! blob and the media files; this module validates them (they are untrusted) and writes everything in ONE transaction.
//!
//! v4 formats this code relies on (desktop/src/js/database.js, app.js, encryption.js, rich-media.js):
//!
//!  DB blob (localStorage['cognotez_data'], also cognotez_data.json and v4 backup files):
//!    { notes:{[id]:Note}, tags:{[id]:{id,name,color,created_at}}, note_tags:{['<noteId>_<tagId>']:{note_id,tag_id}},
//!      ai_conversations:{[id]:{id,note_id|null,user_message,ai_response,context,action_type,created_at}},
//!      settings:{[key]:{value,updated_at}}, encryption:{...passphrase...}, sync:{...}, metadata:{...} }
//!  Note: { id, title, content, preview, tags:[tagId], is_archived, pinned, created_at, updated_at (ISO strings),
//!          password_protected, password_hash, encrypted_content, ... }
//!    note.tags holds TAG IDS (names come from blob.tags). Archived notes are hidden in v4, never trashed.
//!  Password-protected note: content/preview are '' on disk; `encrypted_content` is a JSON STRING of the envelope
//!    { v:1, alg:'AES-256-GCM', kdf:'PBKDF2-SHA256', iter, salt(b64), iv(b64), ct(b64), tag(b64) }.
//!    The GCM tag authenticates the password, so `password_hash` is not needed and not imported. Titles are NOT
//!    encrypted. We store the envelope string's UTF-8 bytes in notes.cipher with cipher_format 'v4'.
//!    Decrypted content still holds `cognotez-media://<v4 id>` refs; `import.v4_media_map` maps them to hashes.
//!  Media: file `<userData>/media/<id>.<ext>` (id = base36), or an IndexedDB record. Bodies reference
//!    `cognotez-media://<id>` inside markdown images or <img>/<video>/<audio> src. Attachments live in
//!    settings.note_attachments.value = { [noteId]: [{id,name,type,...}] }.
//!  Custom templates: settings.custom_templates.value.
//! Maps iterate in key order (serde_json's BTreeMap), v5 in insertion order; only the `note #N` numbers in warnings differ.
use super::{MAX_FILE_BYTES, to_ms, truncate_utf16, utf16_len};
use crate::bulk::{self, BulkBatch, BulkMedia, BulkMessage, BulkNote};
use crate::db::tx;
use crate::guards;
use crate::media::{Media, sniff_mime};
use crate::model::{ImportSourceKind, ImportStats, SecretName};
use crate::secrets::{SECRET_MAX, SecretSink};
use crate::store::Store;
use anyhow::{Result, bail};
use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::LazyLock;

pub enum V4Src {
    Path(PathBuf),
    Bytes(Vec<u8>),
}

pub struct V4MediaFile {
    /// File name without the last extension (v4 reference id).
    pub id: String,
    pub name: String,
    /// Declared type (IndexedDB records), a hint after magic bytes.
    pub mime: Option<String>,
    pub src: V4Src,
}

impl V4MediaFile {
    /// None when the file cannot be read (or is over 100 MB).
    pub fn read(&self) -> Option<Vec<u8>> {
        match &self.src {
            V4Src::Bytes(b) => Some(b.clone()),
            V4Src::Path(p) => {
                let m = std::fs::symlink_metadata(p).ok()?;
                if m.len() > MAX_FILE_BYTES { None } else { std::fs::read(p).ok() }
            }
        }
    }
}

pub struct V4Input {
    pub kind: ImportSourceKind,
    /// Parsed object, or JSON text as a `Value::String`.
    pub blob: Value,
    /// Plain localStorage keys (theme, ai_backend, ...).
    pub extras: BTreeMap<String, String>,
    pub files: Vec<V4MediaFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V4Result {
    pub stats: ImportStats,
    pub ids: Vec<String>,
    pub openrouter_key_imported: bool,
}

const MAX_WARNINGS: usize = 200;
const MAX_SETTING_BYTES: usize = 64 * 1024;
const MAX_TEMPLATES_BYTES: usize = 2 * 1024 * 1024;

static SECRET_KEY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)key|token|secret|passphrase|password").unwrap());
static MEDIA_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)cognotez-media://([A-Za-z0-9_-]+(?:\.(?:png|jpe?g|gif|webp|avif|svg|bmp|mp4|m4v|webm|mov|mp3|ogg|wav|m4a|pdf))?)")
        .unwrap()
});
static TAG_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9]{12,}$").unwrap());
static EXT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.[A-Za-z0-9]+$").unwrap());

fn sha256_hex(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}

fn valid_id(s: &str) -> bool {
    guards::id(s).is_ok()
}

fn get_obj<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a Map<String, Value>> {
    m.get(k)?.as_object()
}

/// Returns the v4 database object, or None if `raw` is not one. Also accepts the Drive sync wrapper `{data: blob}`
/// and JSON text.
pub fn normalize_blob(raw: &Value) -> Option<Cow<'_, Map<String, Value>>> {
    if let Value::String(s) = raw {
        let parsed: Value = serde_json::from_str(s).ok()?;
        let Value::Object(mut o) = parsed else { return None };
        if !o.get("notes").is_some_and(Value::is_object)
            && let Some(Value::Object(d)) = o.remove("data")
        {
            o = d;
        }
        return o.get("notes").is_some_and(Value::is_object).then_some(Cow::Owned(o));
    }
    let mut o = raw.as_object()?;
    if !o.get("notes").is_some_and(Value::is_object)
        && let Some(d) = get_obj(o, "data")
    {
        o = d;
    }
    o.get("notes").is_some_and(Value::is_object).then_some(Cow::Borrowed(o))
}

/// Note count and newest update time, for `detect`.
pub fn inspect_blob(raw: &Value) -> Option<(usize, Option<i64>)> {
    let blob = normalize_blob(raw)?;
    let (mut notes, mut newest) = (0, None::<i64>);
    for n in get_obj(&blob, "notes")?.values() {
        let Some(o) = n.as_object() else { continue };
        notes += 1;
        let t = o.get("updated_at").and_then(to_ms).or_else(|| o.get("modified").and_then(to_ms));
        if let Some(t) = t
            && newest.is_none_or(|n| t > n)
        {
            newest = Some(t);
        }
    }
    Some((notes, newest))
}

fn str_of(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
}

fn non_empty_str(v: Option<&Value>) -> Option<&str> {
    str_of(v).filter(|s| !s.is_empty())
}

/// What JS `settingValue(key)` returns: the setting's `.value`, the raw value for a non-object, or nothing.
fn setting_value<'a>(settings: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    match settings.get(key)? {
        Value::Object(s) => s.get("value"),
        other => Some(other),
    }
}

/// JS `JSON.stringify(v)?.length` (UTF-16 units; 0 when it cannot be serialised).
fn json_len(v: &Value) -> usize {
    serde_json::to_string(v).map_or(0, |s| utf16_len(&s))
}

pub fn import_v4(
    store: &Store,
    secrets: &dyn SecretSink,
    media: &Media,
    input: V4Input,
    now: i64,
) -> Result<V4Result> {
    let Some(blob) = normalize_blob(&input.blob) else { bail!("this is not a CogNotez 4 database") };
    let blob: &Map<String, Value> = &blob;

    let mut warnings: Vec<String> = Vec::new();
    let mut extra_warnings = 0usize;
    let mut warn = |m: String| {
        if warnings.len() < MAX_WARNINGS {
            warnings.push(m);
        } else {
            extra_warnings += 1;
        }
    };
    let t0 = now;

    // ---- media files: hash, copy to <data>/media/<sha256>, remember how v4 ids map to hashes ------------------
    let mut media_rows: BTreeMap<String, BulkMedia> = BTreeMap::new();
    let mut by_name: HashMap<String, String> = HashMap::new();
    let mut by_id: HashMap<String, String> = HashMap::new();
    for f in &input.files {
        let bytes = f.read().filter(|b| !b.is_empty());
        let Some(bytes) = bytes else {
            warn(format!("media file {} is empty or unreadable", f.id));
            continue;
        };
        match media.store(&bytes) {
            Ok(hash) => {
                media_rows.entry(hash.clone()).or_insert_with(|| BulkMedia {
                    hash: hash.clone(),
                    mime: sniff_mime(&bytes, &f.name, f.mime.as_deref().unwrap_or("")),
                    bytes: bytes.len() as i64,
                    created_at: t0,
                });
                by_name.entry(f.name.clone()).or_insert_with(|| hash.clone());
                by_id.entry(f.id.clone()).or_insert(hash);
            }
            Err(_) => warn(format!("media file {} could not be copied", f.id)),
        }
    }
    let resolve = |r: &str| -> Option<String> {
        by_name.get(r).or_else(|| by_id.get(r)).or_else(|| by_id.get(EXT_RE.replace(r, "").as_ref())).cloned()
    };
    let mut missing: HashSet<String> = HashSet::new();
    let mut note_missing = |r: &str, warn: &mut dyn FnMut(String)| {
        if missing.insert(r.to_string()) {
            warn(format!("media {r} is referenced but missing; the reference was left unchanged"));
        }
    };

    // ---- settings (also needed for attachments) ---------------------------------------------------------------
    let empty = Map::new();
    let db_settings = get_obj(blob, "settings").unwrap_or(&empty);

    // ---- tags --------------------------------------------------------------------------------------------------
    let mut tag_name_by_id: HashMap<String, String> = HashMap::new();
    for (key, raw) in get_obj(blob, "tags").unwrap_or(&empty) {
        if let Some(t) = raw.as_object()
            && let Some(name) = str_of(t.get("name"))
        {
            tag_name_by_id.insert(str_of(t.get("id")).unwrap_or(key).to_string(), name.to_string());
        }
    }
    let mut link_tags: HashMap<String, Vec<String>> = HashMap::new();
    for raw in get_obj(blob, "note_tags").unwrap_or(&empty).values() {
        if let Some(l) = raw.as_object()
            && let (Some(n), Some(t)) = (str_of(l.get("note_id")), str_of(l.get("tag_id")))
        {
            link_tags.entry(n.to_string()).or_default().push(t.to_string());
        }
    }
    // v4 normally stores tag ids; an unknown value that does not look like a generated id is treated as a name.
    let tag_name_of = |t: &str| -> Option<String> {
        tag_name_by_id.get(t).cloned().or_else(|| (!TAG_ID_RE.is_match(t)).then(|| t.to_string()))
    };

    // ---- notes -------------------------------------------------------------------------------------------------
    let mut id_map: HashMap<String, String> = HashMap::new();
    let mut note_hashes: HashMap<String, Vec<String>> = HashMap::new();
    let mut notes: Vec<BulkNote> = Vec::new();
    let mut used_ids: HashSet<String> = HashSet::new();
    for (i, (key, raw)) in get_obj(blob, "notes").unwrap_or(&empty).iter().enumerate() {
        let index = i + 1;
        let Some(n) = raw.as_object() else {
            warn(format!("note #{index} skipped: not an object"));
            continue;
        };
        let v4id = match n.get("id") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            Some(Value::Number(x)) => x.to_string(),
            _ => key.clone(),
        };
        if v4id.is_empty() {
            warn(format!("note #{index} skipped: no id"));
            continue;
        }
        let id = if valid_id(&v4id) { v4id.clone() } else { format!("v4-{}", &sha256_hex(&v4id)[..32]) };
        if id_map.contains_key(&v4id) || used_ids.contains(&id) {
            warn(format!("note #{index} skipped: duplicate id"));
            continue;
        }
        if n.get("title").is_some_and(|t| !t.is_string()) {
            warn(format!("note #{index}: title is not text; imported untitled"));
        }
        if n.get("content").is_some_and(|t| !t.is_string()) {
            warn(format!("note #{index}: content is not text; imported empty"));
        }
        let mut title = str_of(n.get("title")).unwrap_or("").to_string();
        let mut body = str_of(n.get("content")).unwrap_or("").to_string();
        if utf16_len(&title) > guards::TITLE_MAX {
            title = truncate_utf16(&title, guards::TITLE_MAX);
            warn(format!("note #{index}: title truncated"));
        }

        let created = n.get("created_at").and_then(to_ms).or_else(|| n.get("created").and_then(to_ms));
        let updated = n.get("updated_at").and_then(to_ms).or_else(|| n.get("modified").and_then(to_ms));
        let created_at = created.or(updated).unwrap_or(t0);
        let updated_at = updated.or(created).unwrap_or(t0);

        // tags: note.tags[] union note_tags, dedupe case-insensitively, validate like guards::tag_name
        let mut wanted: Vec<&str> = match n.get("tags") {
            Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        wanted.extend(link_tags.get(&v4id).into_iter().flatten().map(String::as_str));
        let mut seen: Vec<(String, String)> = Vec::new(); // insertion-ordered (lowercase, name)
        let mut dropped = 0;
        for t in wanted {
            match tag_name_of(t).and_then(|name| guards::tag_name(&name).ok()) {
                None => dropped += 1,
                Some(ok) => {
                    let lc = ok.to_lowercase();
                    if !seen.iter().any(|(k, _)| *k == lc) {
                        seen.push((lc, ok));
                    }
                }
            }
        }
        if dropped > 0 {
            warn(format!("note #{index}: dropped {dropped} invalid tag(s)"));
        }
        let mut tags: Vec<String> = seen.into_iter().map(|(_, n)| n).collect();

        let mut hashes: Vec<String> = Vec::new();
        let mut cipher: Option<Vec<u8>> = None;
        if truthy_flag(n.get("password_protected")) {
            let text = match n.get("encrypted_content") {
                Some(Value::String(s)) => s.clone(),
                Some(o @ Value::Object(_)) => serde_json::to_string(o)?,
                _ => String::new(),
            };
            if !text.is_empty() {
                // Never copy plaintext content/preview of a protected note.
                cipher = Some(text.clone().into_bytes());
                body.clear();
                let env: Option<Value> = serde_json::from_str(&text).ok().filter(Value::is_object);
                let ok = env
                    .as_ref()
                    .is_some_and(|e| e.get("v").and_then(Value::as_f64) == Some(1.0) && str_of(e.get("alg")) == Some("AES-256-GCM"));
                if !ok {
                    warn(format!("note #{index}: locked note has an unrecognised cipher format; kept as is"));
                }
            } else {
                tags.push("imported/was-locked".into());
                warn(format!("note #{index}: was password-protected but has no ciphertext; imported unlocked"));
            }
        }
        if utf16_len(&body) > guards::BODY_MAX {
            body = truncate_utf16(&body, guards::BODY_MAX);
            warn(format!("note #{index}: body truncated"));
        }
        if cipher.is_none() {
            body = MEDIA_RE
                .replace_all(&body, |c: &regex::Captures| {
                    let r = &c[1];
                    if crate::media::is_hash(r) {
                        return c[0].to_string();
                    }
                    match resolve(r) {
                        None => {
                            note_missing(r, &mut warn);
                            c[0].to_string()
                        }
                        Some(h) => {
                            if !hashes.contains(&h) {
                                hashes.push(h.clone());
                            }
                            format!("cognotez-media://{h}")
                        }
                    }
                })
                .into_owned();
        }

        id_map.insert(v4id, id.clone());
        used_ids.insert(id.clone());
        note_hashes.insert(id.clone(), hashes);
        notes.push(BulkNote {
            id,
            title,
            body,
            created_at,
            updated_at,
            pinned: truthy_flag(n.get("pinned")),
            archived: truthy_flag(n.get("is_archived")),
            cipher_format: cipher.as_ref().map(|_| "v4".to_string()),
            cipher,
            tags,
            media: vec![],
        });
    }

    // attachments are not referenced from the body; they link through settings.note_attachments
    if let Some(Value::Object(att)) = setting_value(db_settings, "note_attachments") {
        for (v4note, list) in att {
            let (Some(id), Some(list)) = (id_map.get(v4note), list.as_array()) else { continue };
            for a in list {
                let Some(aid) = a.as_object().and_then(|a| str_of(a.get("id"))) else { continue };
                match resolve(aid) {
                    Some(h) => {
                        let hs = note_hashes.entry(id.clone()).or_default();
                        if !hs.contains(&h) {
                            hs.push(h);
                        }
                    }
                    None => note_missing(aid, &mut warn),
                }
            }
        }
    }
    for n in &mut notes {
        n.media = note_hashes.get(&n.id).cloned().unwrap_or_default();
    }

    // ---- AI conversations: one user + one assistant row each; v4's full-note `context` is dropped -------------
    let mut messages: Vec<BulkMessage> = Vec::new();
    let mut conv_of: HashMap<String, String> = HashMap::new(); // first message id -> conversation (for counting)
    for (i, (key, raw)) in get_obj(blob, "ai_conversations").unwrap_or(&empty).iter().enumerate() {
        let c = raw.as_object().filter(|c| str_of(c.get("user_message")).is_some() || str_of(c.get("ai_response")).is_some());
        let Some(c) = c else {
            warn(format!("conversation #{} skipped: malformed", i + 1));
            continue;
        };
        let mut note_id: Option<String> = None;
        if let Some(nid) = non_empty_str(c.get("note_id")) {
            note_id = id_map.get(nid).cloned();
            if note_id.is_none() {
                continue; // belongs to a note that is not being imported
            }
        }
        let cid = non_empty_str(c.get("id")).unwrap_or(key).to_string();
        let at = c.get("created_at").and_then(to_ms).or_else(|| c.get("created").and_then(to_ms)).unwrap_or(t0);
        let model = non_empty_str(c.get("model")).map(|m| truncate_utf16(m, 200));
        let thread_id = format!("v4-{}", note_id.as_deref().unwrap_or("global"));
        let clip = |s: &str| truncate_utf16(s, guards::BODY_MAX);
        if let Some(u) = non_empty_str(c.get("user_message")) {
            let mid = format!("v4:{cid}:u");
            messages.push(BulkMessage {
                id: mid.clone(),
                note_id: note_id.clone(),
                thread_id: thread_id.clone(),
                role: "user".into(),
                content: clip(u),
                model: None,
                created_at: at,
            });
            conv_of.insert(mid, cid.clone());
        }
        if let Some(a) = non_empty_str(c.get("ai_response")) {
            let mid = format!("v4:{cid}:a");
            messages.push(BulkMessage {
                id: mid.clone(),
                note_id: note_id.clone(),
                thread_id,
                role: "assistant".into(),
                content: clip(a),
                model,
                created_at: at + 1,
            });
            if !conv_of.contains_key(&format!("v4:{cid}:u")) {
                conv_of.insert(mid, cid);
            }
        }
    }

    // ---- settings: non-secret only -----------------------------------------------------------------------------
    let mut v4_settings: Map<String, Value> = Map::new();
    let mut add_setting = |k: &str, v: Option<&Value>, warn: &mut dyn FnMut(String)| {
        if SECRET_KEY_RE.is_match(k) || k == "note_attachments" || k == "custom_templates" || v4_settings.contains_key(k) {
            return;
        }
        let size = v.map_or(0, json_len);
        if size == 0 || size > MAX_SETTING_BYTES {
            warn(format!("setting {k} skipped: not serialisable or too large"));
            return;
        }
        v4_settings.insert(k.to_string(), v.unwrap().clone());
    };
    for k in db_settings.keys() {
        add_setting(k, setting_value(db_settings, k), &mut warn);
    }
    for (k, v) in &input.extras {
        add_setting(k, Some(&Value::String(v.clone())), &mut warn);
    }
    let templates = setting_value(db_settings, "custom_templates");

    let key_candidate = setting_value(db_settings, "openrouter_api_key")
        .filter(|v| !v.is_null())
        .cloned()
        .or_else(|| input.extras.get("openrouter_api_key").map(|s| Value::String(s.clone())));
    let mut openrouter_key: Option<String> = None;
    if let Some(Value::String(k)) = &key_candidate
        && !k.trim().is_empty()
    {
        let k = k.trim();
        if utf16_len(k) <= SECRET_MAX {
            openrouter_key = Some(k.to_string());
        } else {
            warn("OpenRouter key skipped: invalid".into());
        }
    }

    // ---- write: one transaction --------------------------------------------------------------------------------
    let batch = BulkBatch { notes, media: media_rows.values().cloned().collect(), messages };
    let has_locked = batch.notes.iter().any(|n| n.cipher.is_some());
    let media_count = media_rows.len();
    let missing_count = missing.len();
    let (result, mut stats) = tx(&store.db, || {
        let r = bulk::insert(store, &batch)?;
        let inserted: HashSet<&String> = r.inserted_ids.iter().collect();
        let inserted_msgs: HashSet<&String> = r.inserted_message_ids.iter().collect();
        let sub: Vec<&BulkNote> = batch.notes.iter().filter(|n| inserted.contains(&n.id)).collect();
        if extra_warnings > 0 {
            warnings.push(format!("... and {extra_warnings} more warnings"));
        }
        let stats = ImportStats {
            notes: r.inserted_ids.len(),
            tags: r.tags,
            media: media_count,
            media_missing: missing_count,
            locked: sub.iter().filter(|n| n.cipher.is_some()).count(),
            locked_without_cipher: sub.iter().filter(|n| n.tags.iter().any(|t| t == "imported/was-locked")).count(),
            conversations: conv_of.keys().filter(|mid| inserted_msgs.contains(mid)).count(),
            skipped_existing: r.skipped_existing,
            warnings: warnings.clone(),
        };
        let mut settings: BTreeMap<String, Value> = BTreeMap::new();
        settings.insert("import.v4_settings".into(), Value::Object(v4_settings.clone()));
        if let Some(t) = templates
            && json_len(t) <= MAX_TEMPLATES_BYTES
        {
            settings.insert("import.v4_templates".into(), t.clone());
        }
        if has_locked {
            let map: Map<String, Value> = by_id.iter().map(|(k, h)| (k.clone(), Value::String(h.clone()))).collect();
            settings.insert("import.v4_media_map".into(), Value::Object(map));
        }
        // A re-run that adds nothing keeps the first run's record, which is the one worth showing.
        if stats.notes > 0 || store.setting_get("import.v4")?.is_none_or(|v| v.is_null()) {
            settings.insert("import.v4".into(), serde_json::json!({ "at": now, "source": input.kind, "stats": stats }));
        }
        bulk::put_settings(store, &settings)?;
        Ok((r, stats))
    })?;

    let mut openrouter_key_imported = false;
    if let Some(k) = openrouter_key
        && !secrets.has(SecretName::OpenrouterApiKey)
    {
        match secrets.set(SecretName::OpenrouterApiKey, &k) {
            Ok(()) => openrouter_key_imported = true,
            Err(_) => stats.warnings.push("OpenRouter key not imported: secure storage is unavailable".into()),
        }
    }
    Ok(V4Result { stats, ids: result.inserted_ids, openrouter_key_imported })
}

/// JS `x === true || x === 1`.
fn truthy_flag(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() == Some(1.0),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::sha256_hex as sha;
    use crate::model::ListFilter;
    use base64::Engine;
    use serde_json::json;
    use std::cell::RefCell;

    // A made-up v4 database, built from the shapes documented above (no real user data).
    fn png_a() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==")
            .unwrap()
    }
    fn png_b() -> Vec<u8> {
        [png_a(), b"padding-to-change-the-hash".to_vec()].concat()
    }
    const ENV: &str = r#"{"v":1,"alg":"AES-256-GCM","kdf":"PBKDF2-SHA256","iter":210000,"salt":"c2FsdA==","iv":"aXY=","ct":"Y3Q=","tag":"dGFn"}"#;
    const NOW: i64 = 1_800_000_000_000;
    fn ms(iso: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(iso).unwrap().timestamp_millis()
    }

    fn fixture() -> Value {
        json!({
          "notes": {
            "1758187139402": {
              "id": "1758187139402", "title": "Weekly plan", "pinned": true, "is_archived": false,
              "content": "Intro ![a.png](cognotez-media://mg5w30vvs3emcw8uz3)\n<img src=\"cognotez-media://gone0000000001\" alt=\"x\">\nSee also cognotez-media://mg5w30vvs3emcw8uz3.png.",
              "tags": ["tagwork0000001"], "created_at": "2025-09-18T10:00:00.000Z", "updated_at": "2025-09-19T11:30:00.000Z"
            },
            "short": { "id": "short", "title": "Archived one", "content": "old", "is_archived": true, "created_at": "2024-01-02T00:00:00.000Z", "tags": [] },
            "lock1xxxxxxxx": {
              "id": "lock1xxxxxxxx", "title": "Secret plans", "content": "PLAINTEXT-MUST-NOT-LEAK", "preview": "PREVIEW-MUST-NOT-LEAK",
              "password_protected": true, "password_hash": "{\"hashBase64\":\"x\"}", "encrypted_content": ENV,
              "created_at": "2025-01-01T00:00:00.000Z", "updated_at": "2025-01-02T00:00:00.000Z", "tags": ["tagwork0000002"]
            },
            "lock2xxxxxxxx": {
              "id": "lock2xxxxxxxx", "title": "Leaky", "content": "leaked body text", "password_protected": true, "encrypted_content": null,
              "created_at": "2025-02-01T00:00:00.000Z", "updated_at": "2025-02-02T00:00:00.000Z", "tags": []
            },
            "bad1": "not an object",
            "bad2": null,
            "bad3": [1, 2],
            "nolongtags000": { "id": "nolongtags000", "title": "Tagged", "content": "x", "tags": ["tagbad000000001", "tagdeep000000001"], "created_at": "2025-03-01T00:00:00.000Z", "updated_at": "2025-03-01T00:00:00.000Z" },
            "withatt000000": { "id": "withatt000000", "title": "Has attachment", "content": "no inline media", "tags": [], "created_at": "2025-04-01T00:00:00.000Z", "updated_at": "2025-04-01T00:00:00.000Z" }
          },
          "tags": {
            "tagwork0000001": { "id": "tagwork0000001", "name": "Work" },
            "tagwork0000002": { "id": "tagwork0000002", "name": "work" },
            "tagbad000000001": { "id": "tagbad000000001", "name": "/bad/" },
            "tagdeep000000001": { "id": "tagdeep000000001", "name": "Ideas/Q4" }
          },
          "note_tags": {
            "1758187139402_tagwork0000002": { "note_id": "1758187139402", "tag_id": "tagwork0000002" },
            "1758187139402_tagdeep000000001": { "note_id": "1758187139402", "tag_id": "tagdeep000000001" }
          },
          "ai_conversations": {
            "c1": { "id": "c1", "note_id": "1758187139402", "user_message": "Summarise", "ai_response": "Short summary", "context": "FULL-NOTE-CONTEXT", "action_type": "summarize", "created_at": "2025-09-19T12:00:00.000Z" },
            "c2": { "id": "c2", "note_id": null, "user_message": "Hi", "ai_response": "Hello", "created_at": "2025-09-20T12:00:00.000Z", "model": "m/x" },
            "c3": { "id": "c3", "note_id": "no-such-note", "user_message": "a", "ai_response": "b", "created_at": "2025-09-20T12:00:00.000Z" },
            "c4": "garbage"
          },
          "settings": {
            "theme": { "value": "dark", "updated_at": "x" },
            "ollama_endpoint": { "value": "http://localhost:11434" },
            "openrouter_api_key": { "value": "sk-or-v1-secret" },
            "sync_token": { "value": "tok" },
            "my_Passphrase_hint": { "value": "p" },
            "custom_templates": { "value": [{ "id": "t1", "name": "Daily", "content": "# Daily" }] },
            "note_attachments": { "value": { "withatt000000": [{ "id": "attach0000001", "name": "doc.pdf", "type": "application/pdf" }, { "id": "attach_missing", "name": "x.pdf" }] } }
          },
          "encryption": { "enabled": true, "passphrase": "SYNC-PASSPHRASE", "saltBase64": "c2FsdA==", "iterations": 210000 },
          "sync": { "enabled": true, "provider": "google-drive" }
        })
    }

    fn file(id: &str, name: &str, bytes: Option<Vec<u8>>) -> V4MediaFile {
        // None = unreadable
        let src = match bytes {
            Some(b) => V4Src::Bytes(b),
            None => V4Src::Path("/nonexistent/cognotez-test".into()),
        };
        V4MediaFile { id: id.into(), name: name.into(), mime: None, src }
    }
    fn files() -> Vec<V4MediaFile> {
        vec![
            file("mg5w30vvs3emcw8uz3", "mg5w30vvs3emcw8uz3.png", Some(png_a())),
            file("unref000000001", "unref000000001.png", Some(png_b())),
            file("attach0000001", "attach0000001.pdf", Some(b"%PDF-1.4 fake".to_vec())),
        ]
    }

    #[derive(Default)]
    struct Keys(RefCell<Vec<String>>);
    impl SecretSink for Keys {
        fn has(&self, _: SecretName) -> bool {
            false
        }
        fn set(&self, _: SecretName, v: &str) -> Result<()> {
            self.0.borrow_mut().push(v.to_string());
            Ok(())
        }
    }

    struct Env {
        _dir: tempfile::TempDir,
        store: Store,
        media: Media,
        keys: Keys,
    }
    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let media = Media::new(dir.path().join("media")).unwrap();
        Env { _dir: dir, store: Store::open_in_memory().unwrap(), media, keys: Keys::default() }
    }
    fn input(blob: Value, files: Vec<V4MediaFile>) -> V4Input {
        let extras = BTreeMap::from([("theme".to_string(), "dark".to_string()), ("openrouter_api_key".to_string(), "sk-or-v1-secret".to_string())]);
        V4Input { kind: ImportSourceKind::LocalStorage, blob, extras, files }
    }
    fn run(e: &Env) -> V4Result {
        import_v4(&e.store, &e.keys, &e.media, input(fixture(), files()), NOW).unwrap()
    }
    fn row(e: &Env, id: &str, col: &str) -> rusqlite::types::Value {
        e.store.db.query_row(&format!("SELECT {col} FROM notes WHERE id = ?"), [id], |r| r.get(0)).unwrap()
    }
    fn count(e: &Env, table: &str) -> i64 {
        e.store.db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn maps_fields_ids_timestamps_pinned_archived_title_and_body() {
        let e = env();
        let r = run(&e);
        let n = e.store.get("1758187139402").unwrap();
        assert_eq!((n.title.as_str(), n.pinned), ("Weekly plan", true));
        assert_eq!((n.created_at, n.updated_at), (ms("2025-09-18T10:00:00Z"), ms("2025-09-19T11:30:00Z")));
        assert_eq!(row(&e, "1758187139402", "archived"), rusqlite::types::Value::Integer(0));
        let rev = match row(&e, "1758187139402", "rev") {
            rusqlite::types::Value::Text(t) => t,
            v => panic!("{v:?}"),
        };
        assert!(crate::guards::REV_RE.is_match(&rev), "{rev}");
        // invalid id format -> deterministic replacement; created_at fills the missing updated_at
        let hashed = r.ids.iter().find(|id| id.starts_with("v4-")).unwrap();
        assert!(regex::Regex::new(r"^v4-[0-9a-f]{32}$").unwrap().is_match(hashed));
        let t = rusqlite::types::Value::Integer(ms("2024-01-02T00:00:00Z"));
        assert_eq!(row(&e, hashed, "archived"), rusqlite::types::Value::Integer(1));
        assert_eq!((row(&e, hashed, "created_at"), row(&e, hashed, "updated_at")), (t.clone(), t));
        assert_eq!(r.stats.notes, 6);
    }

    #[test]
    fn unions_tags_dedupes_case_insensitively_and_drops_invalid_names() {
        let e = env();
        let r = run(&e);
        assert_eq!(e.store.get("1758187139402").unwrap().tags, ["Ideas/Q4", "Work"]);
        assert_eq!(e.store.get("nolongtags000").unwrap().tags, ["Ideas/Q4"]);
        assert!(r.stats.warnings.iter().any(|w| w.contains("dropped 1 invalid tag")));
        let mut names: Vec<_> = e.store.tags().unwrap().into_iter().map(|t| t.name).collect();
        names.sort();
        assert_eq!(names, ["Ideas/Q4", "Work", "imported/was-locked"]);
    }

    #[test]
    fn imports_a_locked_note_with_its_ciphertext_and_never_its_plaintext() {
        let e = env();
        let r = run(&e);
        assert_eq!(row(&e, "lock1xxxxxxxx", "locked"), rusqlite::types::Value::Integer(1));
        assert_eq!(row(&e, "lock1xxxxxxxx", "body"), rusqlite::types::Value::Text(String::new()));
        assert_eq!(row(&e, "lock1xxxxxxxx", "cipher_format"), rusqlite::types::Value::Text("v4".into()));
        assert_eq!(row(&e, "lock1xxxxxxxx", "cipher"), rusqlite::types::Value::Blob(ENV.as_bytes().to_vec()));
        let bodies: Vec<String> =
            e.store.db.prepare("SELECT body FROM notes").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert!(!bodies.join("").contains("MUST-NOT-LEAK"));
        assert_eq!(e.store.search("PLAINTEXT").unwrap().len(), 0);
        assert_eq!(r.stats.locked, 1);
    }

    #[test]
    fn a_locked_note_with_no_ciphertext_but_plaintext_imports_unlocked_and_tagged() {
        let e = env();
        let r = run(&e);
        let n = e.store.get("lock2xxxxxxxx").unwrap();
        assert_eq!((n.body.as_str(), n.locked), ("leaked body text", false));
        assert_eq!(n.tags, ["imported/was-locked"]);
        assert_eq!(r.stats.locked_without_cipher, 1);
    }

    #[test]
    fn rewrites_media_references_to_content_hashes_links_notes_and_counts_missing_files() {
        let e = env();
        let r = run(&e);
        let h = sha(&png_a());
        let n = e.store.get("1758187139402").unwrap();
        assert!(n.body.contains(&format!("![a.png](cognotez-media://{h})")));
        assert!(n.body.contains(&format!("See also cognotez-media://{h}.")));
        assert!(n.body.contains("cognotez-media://gone0000000001")); // missing: untouched
        assert!(!n.body.contains("mg5w30vvs3emcw8uz3"));
        assert_eq!((r.stats.media, r.stats.media_missing), (3, 2)); // inline ref + attachment
        assert_eq!(r.stats.warnings.iter().filter(|w| w.contains("missing")).count(), 2);
        let mr: (String, i64) = e.store.db.query_row("SELECT mime, bytes FROM media WHERE hash = ?", [&h], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(mr, ("image/png".to_string(), png_a().len() as i64));
        assert!(e.media.read(&e.store, &format!("cognotez-media://{h}")).unwrap().is_some());
        let linked: Vec<String> = e.store.db.prepare("SELECT hash FROM note_media WHERE note_id = '1758187139402'").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(linked, [h]);
        // attachment (pdf) linked through settings.note_attachments, unreferenced png stored without a link
        let att: Vec<String> = e.store.db.prepare("SELECT m.mime FROM note_media nm JOIN media m ON m.hash = nm.hash WHERE nm.note_id = 'withatt000000'").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(att, ["application/pdf"]);
        let b = sha(&png_b());
        assert_eq!(e.store.db.query_row("SELECT count(*) FROM media WHERE hash = ?", [&b], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(e.store.db.query_row("SELECT count(*) FROM note_media WHERE hash = ?", [&b], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn maps_conversations_to_ai_messages_drops_context_skips_notes_that_do_not_exist() {
        let e = env();
        let r = run(&e);
        assert_eq!(r.stats.conversations, 2);
        type Msg = (Option<String>, String, String, String, Option<String>, i64);
        let msgs: Vec<Msg> = e
            .store
            .db
            .prepare("SELECT note_id, thread_id, role, content, model, created_at FROM ai_messages")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(msgs.len(), 4);
        assert!(msgs.contains(&(Some("1758187139402".into()), "v4-1758187139402".into(), "user".into(), "Summarise".into(), None, ms("2025-09-19T12:00:00Z"))));
        assert!(msgs.contains(&(None, "v4-global".into(), "assistant".into(), "Hello".into(), Some("m/x".into()), ms("2025-09-20T12:00:00Z") + 1)));
        assert!(!format!("{msgs:?}").contains("FULL-NOTE-CONTEXT"));
    }

    #[test]
    fn keeps_only_non_secret_settings_templates_and_the_openrouter_key_goes_to_secrets() {
        let e = env();
        let r = run(&e);
        assert_eq!(e.store.setting_get("import.v4_settings").unwrap().unwrap(), json!({"theme": "dark", "ollama_endpoint": "http://localhost:11434"}));
        let all: Vec<String> = e.store.db.prepare("SELECT value FROM settings").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert!(!regex::Regex::new(r#"sk-or-v1|SYNC-PASSPHRASE|tok""#).unwrap().is_match(&all.join("\n")));
        assert_eq!(e.store.setting_get("import.v4_templates").unwrap().unwrap(), json!([{"id": "t1", "name": "Daily", "content": "# Daily"}]));
        assert_eq!(*e.keys.0.borrow(), ["sk-or-v1-secret"]);
        assert!(r.openrouter_key_imported);
        assert_eq!(e.store.setting_get("import.v4_media_map").unwrap().unwrap()["mg5w30vvs3emcw8uz3"], json!(sha(&png_a())));
    }

    #[test]
    fn records_import_v4_and_re_running_is_idempotent() {
        let e = env();
        let first = run(&e);
        let rec = e.store.setting_get("import.v4").unwrap().unwrap();
        assert_eq!((rec["source"].clone(), rec["stats"]["notes"].clone(), rec["at"].clone()), (json!("localStorage"), json!(6), json!(NOW)));
        // the user edits a tag in v5 after the import; a re-run must not undo it
        e.store.save(crate::model::NotePatch { id: "1758187139402".into(), tags: Some(vec!["mine".into()]), ..Default::default() }).unwrap();
        let second = run(&e);
        assert_eq!((second.stats.notes, second.stats.skipped_existing, second.stats.tags, second.stats.conversations), (0, 6, 0, 0));
        assert!(second.ids.is_empty());
        assert_eq!(e.store.get("1758187139402").unwrap().tags, ["mine"]);
        assert_eq!(count(&e, "notes"), first.ids.len() as i64);
        assert_eq!(count(&e, "ai_messages"), 4);
        assert_eq!(e.store.setting_get("import.v4").unwrap().unwrap(), rec); // first run's record is kept
    }

    #[test]
    fn skips_malformed_notes_with_warnings_that_never_quote_note_text() {
        let e = env();
        let r = run(&e);
        let skipped = regex::Regex::new(r"^note #\d+ skipped").unwrap();
        assert_eq!(r.stats.warnings.iter().filter(|w| skipped.is_match(w)).count(), 3);
        assert!(!regex::Regex::new("Weekly|Secret plans|leaked body").unwrap().is_match(&r.stats.warnings.join("\n")));
        let bad = |blob: Value| import_v4(&e.store, &e.keys, &e.media, input(blob, vec![]), NOW).unwrap_err().to_string();
        assert!(bad(json!("{\"notes\": 5}")).contains("not a CogNotez 4 database"));
        assert!(!bad(json!("nope")).is_empty());
    }

    #[test]
    fn clamps_over_long_titles_and_bodies() {
        let e = env();
        let blob = json!({"notes": {"longnote1234": {"id": "longnote1234", "title": "T".repeat(2000), "content": "b".repeat(5_000_100)}}});
        let r = import_v4(&e.store, &e.keys, &e.media, input(blob, vec![]), NOW).unwrap();
        let n = e.store.get("longnote1234").unwrap();
        assert_eq!((n.title.len(), n.body.len()), (1000, 5_000_000));
        assert_eq!(r.stats.warnings.iter().filter(|w| w.contains("truncated")).count(), 2);
    }

    #[test]
    fn makes_imported_notes_findable_with_full_text_search_but_not_locked_bodies() {
        let e = env();
        run(&e);
        let ids = |q: &str| {
            let mut v: Vec<String> = e.store.search(q).unwrap().into_iter().map(|h| h.id).collect();
            v.sort();
            v
        };
        assert!(ids("summary").is_empty()); // conversations are not notes
        assert_eq!(ids("Intro"), ["1758187139402"]);
        assert_eq!(ids("leaked"), ["lock2xxxxxxxx"]);
        assert_eq!(ids("tag:work"), ["1758187139402", "lock1xxxxxxxx"]);
        assert_eq!(e.store.search("Secret").unwrap().into_iter().map(|h| h.locked).collect::<Vec<_>>(), [true]); // title only
    }

    #[test]
    fn rolls_back_everything_if_the_write_fails() {
        let e = env();
        e.store.db.execute_batch("DROP TABLE ai_messages").unwrap(); // makes the last step of the transaction fail
        assert!(import_v4(&e.store, &e.keys, &e.media, input(fixture(), files()), NOW).is_err());
        assert_eq!(count(&e, "notes"), 0);
        assert!(e.store.setting_get("import.v4").unwrap().is_none());
    }

    #[test]
    fn accepts_the_drive_sync_wrapper_and_reports_note_counts_for_detect() {
        let wrapped = json!({"data": fixture(), "checksum": "x"});
        assert!(normalize_blob(&Value::String(wrapped.to_string())).is_some());
        assert!(normalize_blob(&wrapped).is_some());
        assert_eq!(inspect_blob(&wrapped), Some((6, Some(ms("2025-09-19T11:30:00Z")))));
        assert_eq!(inspect_blob(&json!({"notes": 5})), None);
    }

    #[test]
    fn unreadable_media_files_warn_and_the_list_still_imports() {
        let e = env();
        let blob = json!({"notes": {"withmedia0001": {"id": "withmedia0001", "content": "x"}}});
        let r = import_v4(&e.store, &e.keys, &e.media, input(blob, vec![file("gone", "gone.png", None), file("empty", "empty.png", Some(vec![]))]), NOW).unwrap();
        assert_eq!(r.stats.notes, 1);
        assert_eq!(r.stats.warnings.iter().filter(|w| w.contains("is empty or unreadable")).count(), 2);
        assert_eq!(e.store.list(&ListFilter::All).unwrap().len(), 1);
    }
}
