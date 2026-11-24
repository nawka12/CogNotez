//! Imports .md / .markdown / .txt files, one note each, ported from desktop-v5/src/main/import/files.ts.
//! The file dialog lives in the app: callers pass the paths.
use super::{parse_date_ms, truncate_utf16, utf16_len};
use crate::bulk::{self, BulkBatch, BulkNote};
use crate::db::tx;
use crate::guards;
use crate::media::{ALLOWED_MIMES, MAX_MEDIA_BYTES, MEDIA_SCHEME, Media, sniff_mime};
use crate::store::Store;
use anyhow::Result;
use regex::Regex;
use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const MAX_IMPORT_BYTES: u64 = 5_000_000;
pub const IMPORT_EXTENSIONS: &[&str] = &["md", "markdown", "txt"];

type Data = Map<String, Value>;

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

fn scalar(raw: &str) -> Value {
    let v = raw.trim();
    if v.starts_with('"') {
        return match serde_json::from_str::<Value>(v) {
            Ok(j) => j,
            Err(_) => {
                let s = v.strip_prefix('"').unwrap_or(v);
                Value::String(s.strip_suffix('"').unwrap_or(s).to_string())
            }
        };
    }
    if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        return Value::String(v[1..v.len() - 1].replace("''", "'"));
    }
    match v {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => Value::String(v.to_string()),
    }
}

fn flow_list(v: &str) -> Option<Vec<Value>> {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r#""((?:[^"\\]|\\.)*)"|'((?:[^']|'')*)'|([^,]+)"#));
    if !v.starts_with('[') || !v.ends_with(']') {
        return None;
    }
    if let Ok(Value::Array(a)) = serde_json::from_str::<Value>(v) {
        return Some(a);
    } // not strict JSON: `[a, b]` or single quotes
    let inner = v[1..v.len() - 1].trim();
    Some(if inner.is_empty() { vec![] } else { TOKEN.find_iter(inner).map(|m| scalar(m.as_str().trim())).collect() })
}

/// Reads a leading `---` block of simple `key: value` lines (quoted or bare scalars, `[a, b]`, or `- item` lists).
/// Anything else inside the fences means it was not front matter after all (e.g. two horizontal rules).
pub fn split_front_matter(text: &str) -> (Data, String) {
    static FENCE: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)^---[ \t]*\n(.*?)\n---[ \t]*(?:\n|$)"));
    static ITEM: LazyLock<Regex> = LazyLock::new(|| re(r"^\s+-\s+(.*)$"));
    static ITEM0: LazyLock<Regex> = LazyLock::new(|| re(r"^-\s+(.*)$"));
    static KV: LazyLock<Regex> = LazyLock::new(|| re(r"^([A-Za-z_][A-Za-z0-9_-]*):(?:\s+(.*))?$"));
    let Some(m) = FENCE.captures(text) else { return (Data::new(), text.to_string()) };
    let mut data = Data::new();
    let mut key: Option<String> = None;
    for line in m[1].split('\n') {
        if line.trim().is_empty() || line.trim().starts_with('#') {
            continue;
        }
        if let Some(item) = ITEM.captures(line).or_else(|| ITEM0.captures(line))
            && let Some(k) = &key
            && (matches!(data.get(k), Some(Value::String(s)) if s.is_empty()) || matches!(data.get(k), Some(Value::Array(_))))
        {
            let mut list = match data.remove(k) {
                Some(Value::Array(a)) => a,
                _ => vec![],
            };
            list.push(scalar(&item[1]));
            data.insert(k.clone(), Value::Array(list));
            continue;
        }
        let Some(kv) = KV.captures(line) else { return (Data::new(), text.to_string()) };
        let k = kv[1].to_string();
        let raw = kv.get(2).map_or("", |v| v.as_str()).trim();
        let value = match flow_list(raw) {
            Some(l) => Value::Array(l),
            None if raw.is_empty() => Value::String(String::new()),
            None => scalar(raw),
        };
        data.insert(k.clone(), value);
        key = Some(k);
    }
    let rest = &text[m[0].len()..];
    (data, rest.strip_prefix('\n').unwrap_or(rest).to_string())
}

fn tags_from(v: Option<&Value>) -> Vec<String> {
    let list: Vec<&str> = match v {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        Some(Value::String(s)) => s.split(',').collect(),
        _ => vec![],
    };
    let out: Vec<String> = list
        .into_iter()
        .filter_map(|t| {
            let t = t.trim();
            // malformed tag: drop it, keep the rest
            guards::tag_name(t.strip_prefix('#').unwrap_or(t)).ok()
        })
        .take(guards::TAGS_MAX)
        .collect();
    guards::tag_list(&out).unwrap_or_default()
}

fn date(v: Option<&Value>, now: i64) -> Option<i64> {
    let t = parse_date_ms(v?.as_str()?)?;
    (t > 0 && t <= now + 86_400_000).then_some(t)
}

/// Title: front-matter `title`, else a leading `# heading` (removed from the body), else the file name.
pub fn title_and_body(text: &str, file_name: &str) -> (String, String, Data) {
    static HEADING: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*#[ \t]+(.+?)(?:[ \t]+#+)?[ \t]*(?:\n|$)"));
    static LEAD: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*\n"));
    let (data, body) = split_front_matter(text);
    if let Some(Value::String(t)) = data.get("title") {
        return (t.clone(), body, data);
    }
    if let Some(h) = HEADING.captures(&body) {
        let rest = LEAD.replace(&body[h[0].len()..], "").into_owned();
        return (h[1].to_string(), rest, data);
    }
    (file_name.to_string(), body, data)
}

/// JS `decodeURIComponent`: None on a bad escape or when the result is not UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok().filter(|_| hex.bytes().all(|c| c.is_ascii_hexdigit()))?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Short, path-free reasons only: OS error messages quote the full path.
struct Skip(String);

fn skip(r: &str) -> Skip {
    Skip(r.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedFile {
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesResult {
    pub ids: Vec<String>,
    pub skipped: Vec<SkippedFile>,
}

/// Relative images next to (or below) the note are stored and the link rewritten; everything else is left as written.
fn import_images(store: &Store, media: &Media, dir: &Path, text: &str, hashes: &mut Vec<String>) -> String {
    static IMG: LazyLock<Regex> = LazyLock::new(|| re(r#"!\[([^\]]*)\]\(\s*(<[^>]+>|[^)\s]+)(?:\s+"[^"]*")?\s*\)"#));
    static SCHEME: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^[a-z][a-z0-9+.-]*:"));
    IMG.replace_all(text, |c: &regex::Captures| {
        let whole = c[0].to_string();
        let src = &c[2];
        let r = if src.starts_with('<') { &src[1..src.len() - 1] } else { src };
        if SCHEME.is_match(r) || r.starts_with('/') || r.starts_with('#') {
            return whole;
        }
        let mut one = || -> Option<String> {
            let rel = percent_decode(r)?;
            let file = fs::canonicalize(dir.join(rel)).ok()?;
            if !file.starts_with(dir) || file == dir {
                return None; // only files at or below the note's folder
            }
            let m = fs::symlink_metadata(&file).ok()?;
            if !m.is_file() || m.len() == 0 || m.len() > MAX_MEDIA_BYTES as u64 {
                return None;
            }
            let bytes = fs::read(&file).ok()?;
            let mime = sniff_mime(&bytes, "", ""); // content only: a text file named .png is not an image
            if !ALLOWED_MIMES.contains(&mime.as_str()) {
                return None;
            }
            let hash = media.import_bytes(store, &bytes, &mime).ok()?.hash;
            if !hashes.contains(&hash) {
                hashes.push(hash.clone());
            }
            Some(format!("![{}]({MEDIA_SCHEME}://{hash})", &c[1]))
        };
        one().unwrap_or(whole) // missing or unreadable image: leave the link as written
    })
    .into_owned()
}

fn read_one(store: &Store, media: &Media, path: &Path, now: i64) -> std::result::Result<BulkNote, Skip> {
    let name = path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
    let st = fs::symlink_metadata(path).map_err(|_| skip("unreadable"))?;
    if !st.is_file() {
        return Err(skip("not a regular file"));
    }
    if st.len() > MAX_IMPORT_BYTES {
        return Err(Skip(format!("over {} MB", MAX_IMPORT_BYTES / 1_000_000)));
    }
    let bytes = fs::read(path).map_err(|_| skip("unreadable"))?;
    let raw = String::from_utf8(bytes).map_err(|_| skip("not UTF-8 text"))?;
    // TextDecoder drops one BOM, the replace(/^﻿/) another
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw).replace("\r\n", "\n").replace('\r', "\n");
    let stem = path.file_stem().map_or(name.clone(), |s| s.to_string_lossy().into_owned());
    let (title, text, data) = title_and_body(&raw, &stem);
    let dir = fs::canonicalize(path.parent().unwrap_or(Path::new("."))).map_err(|_| skip("unreadable"))?;
    let mut hashes = Vec::new();
    let body = import_images(store, media, &dir, &text, &mut hashes);
    if utf16_len(&body) > guards::BODY_MAX {
        return Err(skip("text is too long"));
    }
    let mtime = st.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
    Ok(BulkNote {
        id: uuid::Uuid::new_v4().to_string(),
        title: truncate_utf16(&title, guards::TITLE_MAX),
        body,
        created_at: date(data.get("created"), now).unwrap_or(mtime),
        updated_at: date(data.get("updated"), now).unwrap_or(mtime),
        pinned: data.get("pinned") == Some(&Value::Bool(true)),
        archived: false,
        cipher: None,
        cipher_format: None,
        tags: tags_from(data.get("tags")),
        media: hashes,
    })
}

/// Imports the given files in one transaction. Paths must come from a dialog the app opened.
pub fn import_markdown_files(store: &Store, media: &Media, paths: &[PathBuf], now: i64) -> Result<FilesResult> {
    let mut skipped = Vec::new();
    let mut notes = Vec::new();
    tx(&store.db, || {
        for path in paths {
            match read_one(store, media, path, now) {
                Ok(n) => notes.push(n),
                Err(Skip(reason)) => skipped.push(SkippedFile {
                    name: path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()),
                    reason,
                }),
            }
        }
        let r = bulk::insert(store, &BulkBatch { notes: std::mem::take(&mut notes), ..Default::default() })?;
        Ok(FilesResult { ids: r.inserted_ids, skipped: std::mem::take(&mut skipped) })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::export_all_markdown;
    use crate::media::sha256_hex;
    use crate::model::{ListFilter, NoteInput};
    use base64::Engine;
    use chrono::TimeZone;

    fn png() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==")
            .unwrap()
    }
    fn setup(dir: &Path, name: &str) -> (Store, Media) {
        (Store::open_in_memory().unwrap(), Media::new(dir.join(name).join("media")).unwrap())
    }
    fn now() -> i64 {
        crate::store::system_clock()()
    }
    fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
        chrono::Utc.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap().timestamp_millis()
    }

    #[test]
    fn title_rules_front_matter_then_a_leading_heading_removed_then_the_file_name() {
        let tb = |t: &str, f: &str| {
            let (title, body, _) = title_and_body(t, f);
            (title, body)
        };
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(tb("---\ntitle: From FM\n---\n\n# Heading\nbody", "file"), s("From FM", "# Heading\nbody"));
        assert_eq!(tb("# My Heading ##\n\nbody text", "file"), s("My Heading", "body text"));
        assert_eq!(tb("intro\n\n# Later heading\nx", "file"), s("file", "intro\n\n# Later heading\nx"));
        assert_eq!(tb("just text", "notes-2026"), s("notes-2026", "just text"));
    }

    #[test]
    fn front_matter_parser_reads_quoted_bare_flow_and_block_values_and_ignores_non_front_matter() {
        use serde_json::json;
        let (d, _) = split_front_matter("---\ntitle: 'It''s'\ntags:\n  - a\n  - \"b c\"\npinned: true\n---\nrest");
        assert_eq!(Value::Object(d), json!({"title": "It's", "tags": ["a", "b c"], "pinned": true}));
        let (d, body) = split_front_matter("---\ntags: [x, \"y/z\"]\n---\nbody");
        assert_eq!((Value::Object(d), body.as_str()), (json!({"tags": ["x", "y/z"]}), "body"));
        let hr = "---\nsome prose here\n---\nmore";
        let (d, body) = split_front_matter(hr);
        assert!(d.is_empty());
        assert_eq!(body, hr);
    }

    #[test]
    fn import_tags_validated_files_over_the_cap_and_non_files_rejected_one_note_per_file() {
        let d = tempfile::tempdir().unwrap();
        let (store, media) = setup(d.path(), "a");
        let src = d.path().join("src");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("one.md"), "---\ntitle: One\ntags: [good, \"bad//tag\", \"#hash\", \"\"]\npinned: true\ncreated: 2025-05-06T07:08:09Z\n---\n\nbody one").unwrap();
        fs::write(src.join("two.txt"), "# Two\r\n\r\nline\r\n").unwrap();
        fs::write(src.join("big.md"), "x".repeat(MAX_IMPORT_BYTES as usize + 1)).unwrap();
        fs::create_dir(src.join("folder.md")).unwrap();
        let paths: Vec<PathBuf> = ["one.md", "two.txt", "big.md", "folder.md", "missing.md"].iter().map(|n| src.join(n)).collect();
        let r = import_markdown_files(&store, &media, &paths, now()).unwrap();
        assert_eq!(r.ids.len(), 2);
        let mut names: Vec<_> = r.skipped.iter().map(|s| s.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["big.md", "folder.md", "missing.md"]);
        assert_eq!(r.skipped.iter().find(|s| s.name == "big.md").unwrap().reason, "over 5 MB");
        let one = store.get(&r.ids[0]).unwrap();
        assert_eq!((one.title.as_str(), one.body.as_str(), one.pinned), ("One", "body one", true));
        assert_eq!(one.tags, ["good", "hash"]);
        assert_eq!(one.created_at, utc(2025, 5, 6, 7, 8, 9));
        let two = store.get(&r.ids[1]).unwrap();
        assert_eq!((two.title.as_str(), two.body.as_str(), two.tags.len()), ("Two", "line\n", 0));
        assert_eq!(store.search("line").unwrap().len(), 1);
    }

    #[test]
    fn skipped_report_names_each_file_by_base_name_with_a_short_reason_that_never_holds_a_path() {
        let d = tempfile::tempdir().unwrap();
        let (store, media) = setup(d.path(), "a");
        let src = d.path().join("src");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("ok.md"), "# Fine\n\nbody").unwrap();
        fs::write(src.join("latin1.txt"), [0x63, 0x61, 0x66, 0xe9, 0x20, 0xff, 0xfe]).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(src.join("nowhere"), src.join("dangling.md")).unwrap();
        let paths: Vec<PathBuf> = ["ok.md", "latin1.txt", "dangling.md", "gone.md"].iter().map(|n| src.join(n)).collect();
        let r = import_markdown_files(&store, &media, &paths, now()).unwrap();
        assert_eq!(r.ids.len(), 1);
        let by = |n: &str| r.skipped.iter().find(|s| s.name == n).unwrap().reason.clone();
        assert_eq!(by("latin1.txt"), "not UTF-8 text");
        assert_eq!(by("gone.md"), "unreadable");
        #[cfg(unix)]
        assert_eq!(by("dangling.md"), "not a regular file");
        for s in &r.skipped {
            assert!(!s.name.contains('/') && !s.reason.contains(d.path().to_str().unwrap()));
        }
    }

    #[test]
    fn relative_images_next_to_the_file_are_stored_and_rewritten_others_are_left_alone() {
        let d = tempfile::tempdir().unwrap();
        let (store, media) = setup(d.path(), "a");
        let src = d.path().join("imgs");
        fs::create_dir_all(src.join("media")).unwrap();
        fs::write(src.join("media/x.png"), png()).unwrap();
        fs::write(src.join("y one.png"), png()).unwrap();
        fs::write(src.join("not-an-image.png"), "plain text, not a png").unwrap();
        fs::write(d.path().join("outside.png"), png()).unwrap();
        fs::write(
            src.join("n.md"),
            "# Pics\n\n![a](media/x.png) ![b](./y%20one.png) ![c](<y one.png> \"t\") ![d](missing.png) ![e](https://e.example/i.png) ![f](../outside.png) ![g](not-an-image.png)",
        )
        .unwrap();
        let r = import_markdown_files(&store, &media, &[src.join("n.md")], now()).unwrap();
        let n = store.get(&r.ids[0]).unwrap();
        let h = sha256_hex(&png());
        assert_eq!(
            n.body,
            format!("![a](cognotez-media://{h}) ![b](cognotez-media://{h}) ![c](cognotez-media://{h}) ![d](missing.png) ![e](https://e.example/i.png) ![f](../outside.png) ![g](not-an-image.png)")
        );
        let stored: Vec<_> = fs::read_dir(media.dir()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(stored, [h]);
        let linked: i64 = store.db.query_row("SELECT count(*) FROM note_media WHERE note_id = ?", [&n.id], |r| r.get(0)).unwrap();
        assert_eq!(linked, 1);
    }

    #[test]
    fn round_trip_export_all_then_import_keeps_title_tags_body_and_the_image() {
        let d = tempfile::tempdir().unwrap();
        let (a, amedia) = setup(d.path(), "a");
        let r = amedia.import_bytes(&a, &png(), "image/png").unwrap();
        let body = format!("# Not the title\n\nText with ![img]({})\n\n- [x] done\n", r.url);
        a.create(NoteInput { title: Some("Round \"trip\": 1".into()), body: Some(body.clone()), tags: Some(vec!["x/y".into(), "z".into()]) })
            .unwrap();
        a.create(NoteInput { title: Some(String::new()), body: Some("no title here".into()), tags: None }).unwrap();
        let out = d.path().join("exp");
        export_all_markdown(&a, amedia.dir(), &out).unwrap();

        let (b, bmedia) = setup(d.path(), "b");
        let files: Vec<PathBuf> =
            fs::read_dir(&out).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "md")).collect();
        let imported = import_markdown_files(&b, &bmedia, &files, now()).unwrap();
        assert_eq!(imported.ids.len(), 2);
        let back: Vec<_> = b.list(&ListFilter::All).unwrap().into_iter().map(|s| b.get(&s.id).unwrap()).collect();
        let rt = back.iter().find(|n| n.title == "Round \"trip\": 1").unwrap();
        assert_eq!(rt.tags, ["x/y", "z"]);
        assert_eq!(rt.body, body); // image link round-trips to the same content address
        let stored: Vec<_> = fs::read_dir(bmedia.dir()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(stored, [r.hash]);
        assert_eq!(back.iter().find(|n| n.body == "no title here").unwrap().title, "");
    }
}
