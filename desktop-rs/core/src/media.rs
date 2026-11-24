//! Content-addressed media, ported from desktop-v5/src/main/media.ts: `<data>/media/<sha256>` (no extension) plus a
//! `media` row for the mime. Same layout as v5, so existing files are found. Files are never deleted automatically
//! (v5 has no GC: a backup file plus the media folder is a full copy).
//! v5 also served these over a `protocol.handle` with Range support; here `read`/`path` hand the app the bytes or the
//! file instead (ponytail: no Range, GPUI loads whole files; add `read_range` if video seeking needs it).
use crate::model::MediaRef;
use crate::store::{Store, system_clock};
use anyhow::{Result, bail};
use regex::Regex;
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const MAX_MEDIA_BYTES: usize = 50 * 1024 * 1024;
pub const MEDIA_SCHEME: &str = "cognotez-media";

/// What `import_bytes` accepts from the UI.
pub const ALLOWED_MIMES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/avif",
    "image/svg+xml",
    "video/mp4",
    "video/webm",
    "audio/mpeg",
    "audio/ogg",
    "audio/wav",
];

pub fn is_allowed_mime(mime: &str) -> bool {
    ALLOWED_MIMES.contains(&mime)
}

pub fn is_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn ext_mime(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "ogg" | "oga" => "audio/ogg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "pdf" => "application/pdf",
        _ => return None,
    })
}

/// Magic bytes first, then the caller's hint, then the file extension.
pub fn sniff_mime(b: &[u8], name: &str, hint: &str) -> String {
    static SVG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<svg[\s>]").unwrap());
    static HINT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z]+/[a-z0-9.+-]+$").unwrap());
    let at = |from: usize, to: usize| b.get(from.min(b.len())..to.min(b.len())).unwrap_or(&[]);
    let is = |from: usize, s: &str| at(from, from + s.len()) == s.as_bytes();
    let m = |s: &str| s.to_string();
    if b.first() == Some(&0x89) && is(1, "PNG") {
        return m("image/png");
    }
    if b.starts_with(&[0xff, 0xd8, 0xff]) {
        return m("image/jpeg");
    }
    if is(0, "GIF8") {
        return m("image/gif");
    }
    if is(0, "RIFF") {
        if is(8, "WEBP") {
            return m("image/webp");
        }
        if is(8, "WAVE") {
            return m("audio/wav");
        }
    }
    if is(4, "ftyp") {
        return m(match at(8, 12) {
            b"avif" | b"avis" => "image/avif",
            b"M4A " => "audio/mp4",
            b"qt  " => "video/quicktime",
            _ => "video/mp4",
        });
    }
    if b.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        return m("video/webm");
    }
    if is(0, "OggS") {
        return m("audio/ogg");
    }
    if is(0, "ID3") || (b.first() == Some(&0xff) && b.get(1).is_some_and(|x| x & 0xe0 == 0xe0)) {
        return m("audio/mpeg");
    }
    if is(0, "%PDF") {
        return m("application/pdf");
    }
    // latin1 view of the first KiB, like the JS original
    let head: String = b.iter().take(1024).map(|&c| c as char).collect();
    if SVG.is_match(&head) {
        return m("image/svg+xml");
    }
    if HINT.is_match(hint) {
        return hint.to_string();
    }
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    ext_mime(&ext).unwrap_or("application/octet-stream").to_string()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// The hash in `cognotez-media://<hash>` or `cognotez-media:///<hash>` (case-insensitive, one optional trailing slash
/// after the host form); anything else is None. Also takes a bare 64-hex hash.
pub fn parse_media_url(url: &str) -> Option<String> {
    let candidate = match url.get(..MEDIA_SCHEME.len() + 3) {
        Some(p) if p[..MEDIA_SCHEME.len()].eq_ignore_ascii_case(MEDIA_SCHEME) && &p[MEDIA_SCHEME.len()..] == "://" => {
            let rest = &url[p.len()..];
            let rest = rest.split(['?', '#']).next().unwrap_or("");
            match rest.strip_prefix('/') {
                Some(path) => path, // empty host: the hash is the path
                None => match rest.split_once('/') {
                    None => rest,
                    Some((host, "")) => host,
                    Some(_) => return None,
                },
            }
        }
        _ => url,
    };
    let hash = candidate.to_lowercase();
    is_hash(&hash).then_some(hash)
}

/// A stored file as the UI needs it. `mime` is what may be shown inline: a stored type outside ALLOWED_MIMES (a v4
/// attachment, say) comes back as `application/octet-stream` with `attachment` set, like v5's `Content-Disposition`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFile {
    pub mime: String,
    pub attachment: bool,
    pub bytes: Vec<u8>,
}

pub struct Media {
    dir: PathBuf,
}

impl Media {
    /// `dir` is `<data>/media`; created if missing.
    pub fn new(dir: impl Into<PathBuf>) -> Result<Media> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(Media { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Writes the file if it is not there yet (temp file + rename) and returns its sha256.
    pub fn store(&self, bytes: &[u8]) -> Result<String> {
        let hash = sha256_hex(bytes);
        let fin = self.dir.join(&hash);
        if fs::metadata(&fin).is_ok_and(|m| m.len() == bytes.len() as u64) {
            return Ok(hash);
        }
        let tmp = self.dir.join(format!(".tmp-{}", uuid::Uuid::new_v4()));
        let write = || -> std::io::Result<()> {
            use std::io::Write;
            let mut o = fs::OpenOptions::new();
            o.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
            o.open(&tmp)?.write_all(bytes)?;
            fs::rename(&tmp, &fin)
        };
        if let Err(e) = write() {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(hash)
    }

    pub fn import_bytes(&self, store: &Store, bytes: &[u8], mime: &str) -> Result<MediaRef> {
        if bytes.is_empty() || bytes.len() > MAX_MEDIA_BYTES {
            bail!("invalid argument: bytes must be 1 byte to 50 MB");
        }
        if !is_allowed_mime(mime) {
            bail!("invalid argument: mime type is not allowed");
        }
        let hash = self.store(bytes)?;
        store.db.execute(
            "INSERT OR IGNORE INTO media(hash, mime, bytes, created_at) VALUES (?, ?, ?, ?)",
            params![hash, mime, bytes.len() as i64, system_clock()()],
        )?;
        Ok(MediaRef { url: format!("{MEDIA_SCHEME}://{hash}"), hash })
    }

    /// The file for a `cognotez-media://` URL or a hash. Only a 64-hex hash that has a `media` row is ever turned
    /// into a path. None when the hash is malformed, unknown, or the file is gone or empty.
    pub fn path(&self, store: &Store, url_or_hash: &str) -> Result<Option<(PathBuf, String)>> {
        let Some(hash) = parse_media_url(url_or_hash) else { return Ok(None) };
        let mime: Option<String> =
            store.db.query_row("SELECT mime FROM media WHERE hash = ?", [&hash], |r| r.get(0)).optional()?;
        let Some(mime) = mime else { return Ok(None) };
        let file = self.dir.join(&hash);
        match fs::metadata(&file) {
            Ok(m) if m.is_file() && m.len() > 0 => Ok(Some((file, mime))),
            _ => Ok(None),
        }
    }

    pub fn read(&self, store: &Store, url_or_hash: &str) -> Result<Option<MediaFile>> {
        let Some((file, mime)) = self.path(store, url_or_hash)? else { return Ok(None) };
        let bytes = fs::read(file)?;
        let safe = is_allowed_mime(&mime);
        Ok(Some(MediaFile { mime: if safe { mime } else { "application/octet-stream".into() }, attachment: !safe, bytes }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn png() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==")
            .unwrap()
    }

    fn setup() -> (tempfile::TempDir, Media, Store) {
        let dir = tempfile::tempdir().unwrap();
        let media = Media::new(dir.path().join("media")).unwrap();
        (dir, media, Store::open_in_memory().unwrap())
    }

    #[test]
    fn import_bytes_stores_sha256_without_extension_writes_a_row_and_is_idempotent() {
        let (_d, media, store) = setup();
        let png = png();
        let r = media.import_bytes(&store, &png, "image/png").unwrap();
        let hash = sha256_hex(&png);
        assert_eq!(r, MediaRef { hash: hash.clone(), url: format!("cognotez-media://{hash}") });
        assert_eq!(fs::read(media.dir().join(&hash)).unwrap(), png);
        let names: Vec<_> = fs::read_dir(media.dir()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, [std::ffi::OsString::from(&hash)]); // no temp files left behind
        assert_eq!(media.import_bytes(&store, &png, "image/png").unwrap(), r);
        let rows: Vec<(String, i64)> = store
            .db
            .prepare("SELECT mime, bytes FROM media")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows, [("image/png".to_string(), png.len() as i64)]);
    }

    #[test]
    fn validates_size_and_mime() {
        let (_d, media, store) = setup();
        let e = |b: &[u8], m: &str| media.import_bytes(&store, b, m).unwrap_err().to_string();
        assert!(e(&[], "image/png").contains("50 MB"));
        assert!(e(&vec![0; MAX_MEDIA_BYTES + 1], "image/png").contains("50 MB"));
        assert!(e(&[1, 2, 3], "text/html").contains("mime"));
        assert!(media.import_bytes(&store, &vec![1; MAX_MEDIA_BYTES], "image/png").is_ok());
    }

    #[test]
    fn reads_with_the_right_mime_for_every_url_form() {
        let (_d, media, store) = setup();
        let hash = media.import_bytes(&store, &png(), "image/png").unwrap().hash;
        for url in [
            format!("cognotez-media://{hash}"),
            format!("cognotez-media://{}/", hash.to_uppercase()),
            format!("cognotez-media:///{hash}"),
            hash.clone(),
        ] {
            let f = media.read(&store, &url).unwrap().unwrap();
            assert_eq!((f.mime.as_str(), f.attachment, f.bytes), ("image/png", false, png()), "{url}");
        }
    }

    #[test]
    fn none_for_traversal_non_hex_wrong_length_wrong_scheme_and_unknown_hashes() {
        let (_d, media, store) = setup();
        let hash = media.import_bytes(&store, &png(), "image/png").unwrap().hash;
        for url in [
            "cognotez-media://../etc/passwd".to_string(),
            "cognotez-media://not-a-hash".into(),
            format!("cognotez-media://{}", &hash[1..]),
            format!("cognotez-media://{hash}/../x"),
            format!("cognotez-media://{hash}/x.png"),
            format!("cognotez-media://{}", "0".repeat(64)),
            format!("https://{hash}"),
            "cognotez-media://".into(),
            "garbage".into(),
            format!("cognotez-media://{}", "g".repeat(64)),
        ] {
            assert!(media.read(&store, &url).unwrap().is_none(), "{url}");
        }
    }

    #[test]
    fn non_allowlisted_types_come_back_as_attachments_and_a_missing_file_is_none() {
        let (_d, media, store) = setup();
        let hash = media.store(b"<html>x</html>").unwrap();
        store.db.execute("INSERT INTO media VALUES (?, 'text/html', 14, 1)", [&hash]).unwrap();
        let f = media.read(&store, &hash).unwrap().unwrap();
        assert_eq!((f.mime.as_str(), f.attachment), ("application/octet-stream", true));
        fs::remove_file(media.dir().join(&hash)).unwrap();
        assert!(media.read(&store, &hash).unwrap().is_none());
    }

    #[test]
    fn sniffs_mime_from_magic_bytes_then_hint_then_extension() {
        let s = |b: &[u8]| sniff_mime(b, "", "");
        assert_eq!(sniff_mime(&png(), "x.bin", ""), "image/png");
        assert_eq!(s(&[0xff, 0xd8, 0xff, 0xe0]), "image/jpeg");
        assert_eq!(s(b"GIF89a"), "image/gif");
        assert_eq!(s(b"RIFF\0\0\0\0WEBPVP8 "), "image/webp");
        assert_eq!(s(b"RIFF\0\0\0\0WAVEfmt "), "audio/wav");
        assert_eq!(s(b"\0\0\0\x20ftypisom"), "video/mp4");
        assert_eq!(s(b"\0\0\0\x20ftypavif"), "image/avif");
        assert_eq!(s(&[0x1a, 0x45, 0xdf, 0xa3]), "video/webm");
        assert_eq!(s(b"OggS\0"), "audio/ogg");
        assert_eq!(s(b"ID3\x04"), "audio/mpeg");
        assert_eq!(s(b"<?xml version=\"1.0\"?><svg xmlns=\"\"/>"), "image/svg+xml");
        assert_eq!(sniff_mime(b"????", "a.png", ""), "image/png");
        assert_eq!(sniff_mime(b"????", "a.png", "image/webp"), "image/webp");
        assert_eq!(sniff_mime(b"????", "a.zzz", ""), "application/octet-stream");
        assert_eq!(s(b""), "application/octet-stream"); // too short for any signature
    }
}
