//! Reads v4's live data (its renderer's Chromium localStorage) WITHOUT touching v4's directory, replacing v5's hidden
//! Electron window (desktop-v5/src/main/import/v4-electron.ts): the `Local Storage/leveldb` folder is copied to a temp
//! dir (skipping LevelDB's LOCK file) and read with `rusty-leveldb`.
//!
//! Chromium's localStorage encoding (checked against a real v4 profile): one LevelDB entry per key,
//!   key   = `_` + origin + 0x00 + (0x01 + Latin-1 bytes | 0x00 + UTF-16LE)         e.g. `_file://\0\x01cognotez_data`
//!   value = (0x01 + Latin-1 bytes) | (0x00 + UTF-16LE)
//! file:// pages share one origin, so every v4 page wrote under `_file://`. Other keys (`META:...`, `VERSION`, other
//! origins) are ignored.
//! ponytail: v4's IndexedDB media fallback (db 'CogNotezMedia') is not read; media that lived only there stays missing
//! (counted in `mediaMissing`). Add an IndexedDB reader if a real profile needs it.
use super::LocalStorageRead;
use rusty_leveldb::{DB, LdbIterator, Options};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Plain localStorage keys v4 used for settings (see ai.js, general-settings.js, i18n.js).
pub const EXTRA_KEYS: &[&str] = &[
    "theme",
    "language",
    "ai_backend",
    "ollama_endpoint",
    "ollama_model",
    "openrouter_api_key",
    "openrouter_model",
    "searxng_url",
    "searxng_enabled",
    "searxng_max_results",
];
pub const DATA_KEY: &str = "cognotez_data";
const ORIGIN_PREFIX: &[u8] = b"_file://\0";

/// Chromium's string encoding: first byte 0 = UTF-16LE, 1 = Latin-1. None for anything else.
fn decode(b: &[u8]) -> Option<String> {
    let (enc, rest) = b.split_first()?;
    match enc {
        1 => Some(rest.iter().map(|&c| c as char).collect()),
        0 if rest.len() % 2 == 0 => {
            let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|p| u16::from_le_bytes(*p)).collect();
            String::from_utf16(&units).ok()
        }
        _ => None,
    }
}

/// Every `file://` localStorage entry of a LevelDB folder (read on a copy: opening a LevelDB writes to it).
fn read_entries(leveldb: &Path) -> Option<BTreeMap<String, String>> {
    let tmp = std::env::temp_dir().join(format!("cognotez-v4-{}", uuid::Uuid::new_v4()));
    let copy = || -> std::io::Result<()> {
        fs::create_dir_all(&tmp)?;
        for e in fs::read_dir(leveldb)? {
            let e = e?;
            if e.file_name() != "LOCK" && e.file_type()?.is_file() {
                fs::copy(e.path(), tmp.join(e.file_name()))?;
            }
        }
        Ok(())
    };
    let out = copy().ok().and_then(|()| {
        let mut db = DB::open(&tmp, Options { create_if_missing: false, ..Options::default() }).ok()?;
        let mut it = db.new_iter().ok()?;
        let mut out = BTreeMap::new();
        while let Some((k, v)) = it.next() {
            if let Some(key) = k.strip_prefix(ORIGIN_PREFIX).and_then(decode)
                && let Some(val) = decode(&v)
            {
                out.insert(key, val);
            }
        }
        Some(out)
    });
    let _ = fs::remove_dir_all(&tmp);
    out
}

/// `v4_dir` is v4's userData folder (`~/.config/cognotez`). None when there is no usable `cognotez_data` entry.
pub fn read_v4_local_storage(v4_dir: &Path) -> Option<LocalStorageRead> {
    let mut all = read_entries(&v4_dir.join("Local Storage").join("leveldb"))?;
    let raw = all.remove(DATA_KEY).filter(|r| !r.is_empty())?;
    let extras = EXTRA_KEYS.iter().filter_map(|k| all.remove(*k).map(|v| (k.to_string(), v))).collect();
    Some(LocalStorageRead { raw, extras, idb: vec![] })
}

/// v4's default userData folder on this platform (Electron's `app.getPath('userData')` for the app named "cognotez").
pub fn default_v4_dir() -> Option<PathBuf> {
    let base = if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    base.map(|b| b.join("cognotez"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn latin1(s: &str) -> Vec<u8> {
        std::iter::once(1u8).chain(s.chars().map(|c| c as u8)).collect()
    }
    pub fn utf16(s: &str) -> Vec<u8> {
        std::iter::once(0u8).chain(s.encode_utf16().flat_map(u16::to_le_bytes)).collect()
    }
    pub fn key(name: &str) -> Vec<u8> {
        [b"_file://\0".as_slice(), &latin1(name)].concat()
    }

    /// Builds `<v4>/Local Storage/leveldb` the way Chromium lays it out.
    pub fn make_v4_dir(root: &Path, entries: &[(Vec<u8>, Vec<u8>)]) -> PathBuf {
        let dir = root.join("Local Storage").join("leveldb");
        fs::create_dir_all(&dir).unwrap();
        let mut db = DB::open(&dir, Options::default()).unwrap();
        for (k, v) in entries {
            db.put(k, v).unwrap();
        }
        db.flush().unwrap();
        db.close().unwrap();
        fs::write(dir.join("LOCK"), "").unwrap();
        root.to_path_buf()
    }

    #[test]
    fn decodes_both_chromium_encodings() {
        assert_eq!(decode(&latin1("café")).unwrap(), "café");
        assert_eq!(decode(&utf16("日本語 ok")).unwrap(), "日本語 ok");
        assert_eq!(decode(&[2, 65]), None);
        assert_eq!(decode(&[0, 65]), None); // odd UTF-16 length
        assert_eq!(decode(&[]), None);
    }

    #[test]
    fn reads_cognotez_data_and_the_extra_keys_for_the_file_origin_only() {
        let root = tempfile::tempdir().unwrap();
        let json = r#"{"notes":{"a":{"id":"a","title":"日本語"}}}"#;
        let v4 = make_v4_dir(
            root.path(),
            &[
                (b"VERSION".to_vec(), b"1".to_vec()),
                (b"META:file://".to_vec(), vec![8, 1]),
                (key(DATA_KEY), utf16(json)), // non-Latin-1 text is stored as UTF-16
                (key("theme"), latin1("dark")),
                (key("language"), utf16("id")),
                (key("not_an_extra_key"), latin1("x")),
                ([b"_https://example.com\0".as_slice(), &latin1(DATA_KEY)].concat(), latin1("other origin")),
            ],
        );
        let r = read_v4_local_storage(&v4).unwrap();
        assert_eq!(r.raw, json);
        assert_eq!(r.extras, BTreeMap::from([("theme".to_string(), "dark".to_string()), ("language".to_string(), "id".to_string())]));
        assert!(r.idb.is_empty());
    }

    #[test]
    fn leaves_the_source_folder_alone_and_cleans_up_its_temp_copy() {
        let root = tempfile::tempdir().unwrap();
        let v4 = make_v4_dir(root.path(), &[(key(DATA_KEY), latin1("{}"))]);
        let list = |p: &Path| {
            let mut v: Vec<_> =
                fs::read_dir(p).unwrap().map(|e| {
                    let e = e.unwrap();
                    (e.file_name().to_string_lossy().into_owned(), e.metadata().unwrap().len())
                }).collect();
            v.sort();
            v
        };
        let ldb = v4.join("Local Storage/leveldb");
        let before = list(&ldb);
        assert!(read_v4_local_storage(&v4).is_some());
        assert_eq!(list(&ldb), before);
        assert!(ldb.join("LOCK").exists());
    }

    #[test]
    fn none_without_a_usable_cognotez_data_entry() {
        let root = tempfile::tempdir().unwrap();
        assert!(read_v4_local_storage(root.path()).is_none()); // no folder
        let v4 = make_v4_dir(root.path(), &[(key("theme"), latin1("dark"))]);
        assert!(read_v4_local_storage(&v4).is_none()); // no data key
        let other = tempfile::tempdir().unwrap();
        let v4 = make_v4_dir(other.path(), &[(key(DATA_KEY), latin1(""))]);
        assert!(read_v4_local_storage(&v4).is_none()); // empty data
    }
}
