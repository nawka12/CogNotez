//! Importers, ported from desktop-v5/src/main/import/index.ts: v4's live data (read from its Chromium localStorage, or
//! its `cognotez_data.json` mirror), a v4 JSON backup or Drive sync file (plain or passphrase-encrypted), and .md/.txt
//! files. v4's own files are only ever read, from a temp copy. File dialogs and "which file" memory live in the app:
//! it passes the picked path again, with the passphrase, after a `PassphraseError::Needed`.
//! v5's "an import is already running" guard is not ported: these calls are synchronous, so the caller serialises them.
pub mod files;
pub mod v4;
pub mod v4_local;
pub mod v4sync;

use crate::media::Media;
use crate::model::{AlreadyImported, ImportDetect, ImportSource, ImportSourceKind};
use crate::secrets::SecretSink;
use crate::store::Store;
use anyhow::{Result, bail};
use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use v4::{V4Input, V4MediaFile, V4Result, V4Src, import_v4, inspect_blob};
use v4sync::{PassphraseError, decrypt_sync_envelope, is_encrypted_envelope};

pub const MAX_JSON_BYTES: u64 = 200 * 1024 * 1024;
pub(crate) const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;

// ---- helpers shared by the importers ---------------------------------------------------------------------------

/// JS `string.length`.
pub(crate) fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// JS `s.slice(0, n)` on UTF-16 units, backed up to a char boundary instead of leaving half a surrogate pair.
pub(crate) fn truncate_utf16(s: &str, n: usize) -> String {
    let mut units = 0;
    s.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= n
        })
        .collect()
}

/// JS `Date.parse` for the shapes notes carry: ISO 8601 (zone-less date-times are local time, date-only is UTC),
/// `YYYY`, `YYYY-MM`, and RFC 2822.
pub(crate) fn parse_date_ms(s: &str) -> Option<i64> {
    static PARTIAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d{4})(?:-(\d{2})(?:-(\d{2}))?)?$").unwrap());
    let s = s.trim();
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(s).or_else(|_| chrono::DateTime::parse_from_rfc2822(s)) {
        return Some(d.timestamp_millis());
    }
    if let Some(c) = PARTIAL.captures(s) {
        let n = |i: usize| c.get(i).map_or(Some(1), |m| m.as_str().parse::<u32>().ok());
        let d = NaiveDate::from_ymd_opt(c[1].parse().ok()?, n(2)?, n(3)?)?;
        return Some(d.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis());
    }
    for f in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M"] {
        if let Ok(t) = NaiveDateTime::parse_from_str(s, f) {
            return Local.from_local_datetime(&t).earliest().map(|d| d.timestamp_millis());
        }
    }
    None
}

/// JS `toMs`: a positive finite number, or a date string, in ms.
pub(crate) fn to_ms(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite() && *f > 0.0).map(|f| f.floor() as i64),
        Value::String(s) => parse_date_ms(s).filter(|t| *t > 0),
        _ => None,
    }
}

// ---- the importer ----------------------------------------------------------------------------------------------

/// What `read_v4_local_storage` found.
pub struct LocalStorageRead {
    pub raw: String,
    pub extras: BTreeMap<String, String>,
    /// IndexedDB media records, if v4 used its fallback store (never filled here, see v4_local.rs).
    pub idb: Vec<V4MediaFile>,
}

pub struct ImporterDeps<'a> {
    pub store: &'a Store,
    pub secrets: &'a dyn SecretSink,
    pub media: &'a Media,
    /// v4's userData directory. Only ever read.
    pub v4_dir: &'a Path,
    /// `|| v4_local::read_v4_local_storage(v4_dir)` in the app; tests pass fakes.
    pub read_local_storage: &'a dyn Fn() -> Option<LocalStorageRead>,
}

/// Files in v4's media directory; contents are read lazily.
pub fn list_v4_media_dir(dir: &Path) -> Vec<V4MediaFile> {
    let Ok(entries) = fs::read_dir(dir) else { return vec![] };
    let mut v: Vec<V4MediaFile> = entries
        .filter_map(|e| {
            let e = e.ok()?;
            let name = e.file_name().to_string_lossy().into_owned();
            if !e.file_type().ok()?.is_file() || name.starts_with('.') {
                return None;
            }
            // JS: name.replace(/\.[^.]*$/, '')
            let id = name.rsplit_once('.').map_or(name.clone(), |(stem, _)| stem.to_string());
            Some(V4MediaFile { id, name, mime: None, src: V4Src::Path(e.path()) })
        })
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

pub fn read_json_file(path: &Path) -> Option<String> {
    let m = fs::metadata(path).ok()?;
    if m.len() > MAX_JSON_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

impl ImporterDeps<'_> {
    fn json_path(&self) -> PathBuf {
        self.v4_dir.join("cognotez_data.json")
    }

    fn run_blob(&self, kind: ImportSourceKind, blob: Value, extras: BTreeMap<String, String>, idb: Vec<V4MediaFile>, now: i64) -> Result<V4Result> {
        let mut files = list_v4_media_dir(&self.v4_dir.join("media"));
        files.extend(idb);
        import_v4(self.store, self.secrets, self.media, V4Input { kind, blob, extras, files }, now)
    }

    pub fn detect(&self) -> Result<ImportDetect> {
        let mut sources = Vec::new();
        let mut add = |kind, raw: &str| {
            if let Some((notes, newest)) = inspect_blob(&Value::String(raw.to_string())) {
                sources.push(ImportSource { kind, notes, newest_updated_at: newest });
            }
        };
        if let Some(ls) = (self.read_local_storage)() {
            add(ImportSourceKind::LocalStorage, &ls.raw);
        }
        if let Some(js) = read_json_file(&self.json_path()) {
            add(ImportSourceKind::Json, &js);
        }
        let prev = self.store.setting_get("import.v4")?.and_then(|v| serde_json::from_value::<AlreadyImported>(v).ok());
        Ok(ImportDetect { found: !sources.is_empty(), sources, already_imported: prev })
    }

    /// `None` = auto: prefers localStorage (the live copy) and falls back to the JSON mirror.
    pub fn run(&self, source: Option<ImportSourceKind>, now: i64) -> Result<V4Result> {
        if source != Some(ImportSourceKind::Json) {
            if let Some(ls) = (self.read_local_storage)()
                && inspect_blob(&Value::String(ls.raw.clone())).is_some()
            {
                return self.run_blob(ImportSourceKind::LocalStorage, Value::String(ls.raw), ls.extras, ls.idb, now);
            }
            if source == Some(ImportSourceKind::LocalStorage) {
                bail!("no usable CogNotez 4 localStorage data found");
            }
        }
        let js = read_json_file(&self.json_path()).filter(|j| inspect_blob(&Value::String(j.clone())).is_some());
        let Some(js) = js else { bail!("no usable CogNotez 4 data found") };
        self.run_blob(ImportSourceKind::Json, Value::String(js), BTreeMap::new(), vec![], now)
    }

    /// Takes a v4 JSON backup or a v4 Drive sync file (plain or encrypted) the user picked. An encrypted file errors with
    /// `PassphraseError::Needed` / `Wrong`; call again with the same path and the passphrase.
    pub fn from_file(&self, path: &Path, passphrase: Option<&str>, now: i64) -> Result<V4Result> {
        let not_backup = || anyhow::anyhow!("this file is not a CogNotez 4 backup or sync file");
        let js = read_json_file(path).ok_or_else(not_backup)?;
        let parsed: Value = serde_json::from_str(&js).map_err(|_| not_backup())?;
        let blob = if is_encrypted_envelope(&parsed) {
            let Some(p) = passphrase else { return Err(PassphraseError::Needed.into()) };
            decrypt_sync_envelope(&parsed, p)?
        } else {
            parsed
        };
        if inspect_blob(&blob).is_none() {
            return Err(not_backup());
        }
        self.run_blob(ImportSourceKind::Json, blob, BTreeMap::new(), vec![], now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::sha256_hex as sha;
    use crate::model::SecretName;
    use base64::Engine;
    use serde_json::json;

    const PASS: &str = "correct horse battery";
    const NOW: i64 = 1_800_000_000_000;
    fn fx(name: &str) -> PathBuf {
        PathBuf::from(format!("{}/../../desktop-v5/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR")))
    }
    fn png() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==")
            .unwrap()
    }
    struct NoSecrets;
    impl SecretSink for NoSecrets {
        fn has(&self, _: SecretName) -> bool {
            false
        }
        fn set(&self, _: SecretName, _: &str) -> Result<()> {
            Ok(())
        }
    }
    fn blob() -> Value {
        json!({"notes": {"1758187139402": {"id": "1758187139402", "title": "Weekly", "content": "Intro ![a](cognotez-media://mg5w30vvs3emcw8uz3)", "tags": []}}})
    }

    #[test]
    fn detect_run_auto_prefers_local_storage_falls_back_to_the_json_mirror_and_detect_lists_both() {
        let dir = tempfile::tempdir().unwrap();
        let v4 = dir.path().join("v4");
        fs::create_dir_all(v4.join("media")).unwrap();
        fs::write(v4.join("media/mg5w30vvs3emcw8uz3.png"), png()).unwrap();
        fs::write(v4.join("cognotez_data.json"), json!({"notes": {"jsononly12345": {"id": "jsononly12345", "title": "From json", "content": "j"}}}).to_string()).unwrap();
        let store = Store::open_in_memory().unwrap();
        let media = Media::new(dir.path().join("v5media")).unwrap();
        let ls = std::cell::RefCell::new(Some(blob().to_string()));
        let read = || ls.borrow().clone().map(|raw| LocalStorageRead { raw, extras: BTreeMap::new(), idb: vec![] });
        let d = ImporterDeps { store: &store, secrets: &NoSecrets, media: &media, v4_dir: &v4, read_local_storage: &read };

        let det = d.detect().unwrap();
        let kinds: Vec<_> = det.sources.iter().map(|s| (s.kind, s.notes)).collect();
        assert_eq!(kinds, [(ImportSourceKind::LocalStorage, 1), (ImportSourceKind::Json, 1)]);
        assert!(det.found && det.already_imported.is_none());

        assert_eq!(d.run(Some(ImportSourceKind::Json), NOW).unwrap().stats.notes, 1);
        *ls.borrow_mut() = None;
        let r = d.run(None, NOW).unwrap(); // falls back to json
        assert_eq!((r.stats.notes, r.stats.skipped_existing), (0, 1));
        assert!(d.run(Some(ImportSourceKind::LocalStorage), NOW).unwrap_err().to_string().contains("localStorage"));
        *ls.borrow_mut() = Some(blob().to_string());
        let r = d.run(None, NOW).unwrap();
        assert_eq!(r.stats.notes, 1);
        assert!(store.get("1758187139402").unwrap().body.contains(&sha(&png()))); // media dir files are picked up
        let prev = d.detect().unwrap().already_imported.unwrap();
        assert_eq!((prev.at, prev.stats.notes), (NOW, 1)); // latest run that imported something
        assert_eq!(list_v4_media_dir(&v4.join("media")).len(), 1);
    }

    fn sync_setup() -> (tempfile::TempDir, Store, Media) {
        let dir = tempfile::tempdir().unwrap();
        let media = Media::new(dir.path().join("media")).unwrap();
        (dir, Store::open_in_memory().unwrap(), media)
    }
    fn deps<'a>(dir: &'a Path, store: &'a Store, media: &'a Media) -> ImporterDeps<'a> {
        static NONE: fn() -> Option<LocalStorageRead> = || None;
        ImporterDeps { store, secrets: &NoSecrets, media, v4_dir: dir, read_local_storage: &NONE }
    }

    #[test]
    fn imports_a_plaintext_sync_file_and_is_idempotent() {
        let (dir, store, media) = sync_setup();
        let d = deps(dir.path(), &store, &media);
        let r = d.from_file(&fx("v4-sync-plain.json"), None, NOW).unwrap();
        assert_eq!((r.stats.notes, r.stats.skipped_existing), (2, 0));
        let n = store.get("1758187139402").unwrap();
        assert_eq!((n.title.as_str(), n.pinned, n.tags.as_slice()), ("Drive note", true, ["Drive".to_string()].as_slice()));
        let again = d.from_file(&fx("v4-sync-plain.json"), None, NOW).unwrap();
        assert_eq!((again.stats.notes, again.stats.skipped_existing), (0, 2));
    }

    #[test]
    fn unwraps_the_data_wrapper_too() {
        let (dir, store, media) = sync_setup();
        let p = dir.path().join("wrapped.json");
        let plain: Value = serde_json::from_str(&fs::read_to_string(fx("v4-sync-plain.json")).unwrap()).unwrap();
        fs::write(&p, json!({"data": plain, "checksum": "x"}).to_string()).unwrap();
        assert_eq!(deps(dir.path(), &store, &media).from_file(&p, None, NOW).unwrap().stats.notes, 2);
    }

    #[test]
    fn asks_for_a_passphrase_then_decrypts_and_imports_and_a_wrong_one_is_reported() {
        let (dir, store, media) = sync_setup();
        let d = deps(dir.path(), &store, &media);
        let path = fx("v4-sync-encrypted.json");
        let kind = |r: Result<V4Result>| r.unwrap_err().downcast_ref::<PassphraseError>().copied();
        assert_eq!(kind(d.from_file(&path, None, NOW)), Some(PassphraseError::Needed));
        assert_eq!(kind(d.from_file(&path, Some("wrong wrong wrong"), NOW)), Some(PassphraseError::Wrong));
        assert_eq!(store.list(&crate::model::ListFilter::All).unwrap().len(), 0);
        let r = d.from_file(&path, Some(PASS), NOW).unwrap();
        assert_eq!(r.stats.notes, 2);
        assert_eq!(store.get("drivenote2xx").unwrap().body, "Other note");
        // idempotent
        assert_eq!(d.from_file(&path, Some(PASS), NOW).unwrap().stats.skipped_existing, 2);
    }

    #[test]
    fn rejects_non_backups_without_leaking() {
        let (dir, store, media) = sync_setup();
        let d = deps(dir.path(), &store, &media);
        let bad = dir.path().join("x.json");
        for content in ["{\"hello\": 1}", "not json"] {
            fs::write(&bad, content).unwrap();
            assert!(d.from_file(&bad, None, NOW).unwrap_err().to_string().contains("not a CogNotez 4 backup"));
        }
        assert!(d.from_file(&dir.path().join("missing.json"), None, NOW).is_err());
    }

    #[test]
    fn reads_v4s_live_localstorage_leveldb_end_to_end() {
        use v4_local::tests::{key, latin1, make_v4_dir, utf16};
        let dir = tempfile::tempdir().unwrap();
        let v4 = make_v4_dir(
            &dir.path().join("v4"),
            &[(key("cognotez_data"), utf16(&blob().to_string())), (key("theme"), latin1("dark"))],
        );
        let store = Store::open_in_memory().unwrap();
        let media = Media::new(dir.path().join("media")).unwrap();
        let read = || v4_local::read_v4_local_storage(&v4);
        let d = ImporterDeps { store: &store, secrets: &NoSecrets, media: &media, v4_dir: &v4, read_local_storage: &read };
        let det = d.detect().unwrap();
        assert_eq!((det.sources.len(), det.sources[0].notes), (1, 1));
        let r = d.run(None, NOW).unwrap();
        assert_eq!(r.stats.notes, 1);
        assert_eq!(store.setting_get("import.v4_settings").unwrap().unwrap(), json!({"theme": "dark"}));
    }

    #[test]
    fn date_parsing_follows_js_date_parse_for_the_shapes_notes_carry() {
        assert_eq!(parse_date_ms("2025-05-06T07:08:09Z"), Some(1746515289000));
        assert_eq!(parse_date_ms("2025-05-06T07:08:09.123+02:00"), Some(1746515289123 - 7_200_000));
        assert_eq!(parse_date_ms("2025-05-06"), Some(1746489600000)); // date-only is UTC
        assert_eq!(parse_date_ms("2025"), Some(1735689600000));
        assert!(parse_date_ms("2025-05-06T07:08:09").is_some()); // zone-less: local time
        assert_eq!(parse_date_ms("not a date"), None);
        assert_eq!(parse_date_ms("2025-13-40"), None);
        assert_eq!(to_ms(&json!(0)), None);
        assert_eq!(to_ms(&json!(1.9)), Some(1));
        assert_eq!(to_ms(&json!(true)), None);
        assert_eq!(truncate_utf16("a😀b", 2), "a"); // the emoji needs two units, so it is dropped whole
        assert_eq!(truncate_utf16("a😀b", 3), "a😀");
    }
}
