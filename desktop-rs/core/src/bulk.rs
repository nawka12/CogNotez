//! Bulk insert for importers (and later sync), ported from desktop-v5/src/main/store/bulk.ts: explicit ids,
//! timestamps and revs, all in one transaction. Rows go through the normal tables, so the FTS triggers fire.
//! Everything is INSERT OR IGNORE by primary key, which makes a second run of the same import a no-op.
//!
//! Revs come from the store's own HLC (`Store::rev`), so they stay unique and above everything stored or issued before.
use crate::db::tx;
use crate::guards;
use crate::store::Store;
use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkNote {
    pub id: String,
    pub title: String,
    pub body: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub pinned: bool,
    pub archived: bool,
    /// Set for locked notes; `body` must then be ''.
    pub cipher: Option<Vec<u8>>,
    pub cipher_format: Option<String>,
    pub tags: Vec<String>,
    /// Media hashes this note uses; each must be in the batch's `media` or already stored.
    pub media: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkMedia {
    pub hash: String,
    pub mime: String,
    pub bytes: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkMessage {
    pub id: String,
    pub note_id: Option<String>,
    pub thread_id: String,
    /// 'user' | 'assistant' | 'system' (a CHECK constraint on the table).
    pub role: String,
    pub content: String,
    pub model: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BulkBatch {
    pub notes: Vec<BulkNote>,
    pub media: Vec<BulkMedia>,
    pub messages: Vec<BulkMessage>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BulkResult {
    pub inserted_ids: Vec<String>,
    pub skipped_existing: usize,
    /// Distinct tags linked to newly inserted notes.
    pub tags: usize,
    pub inserted_message_ids: Vec<String>,
}

/// Notes that already exist are left alone, along with their tags and media links.
pub fn insert(store: &Store, batch: &BulkBatch) -> Result<BulkResult> {
    let db = &store.db;
    tx(db, || {
        for m in &batch.media {
            db.execute(
                "INSERT OR IGNORE INTO media(hash, mime, bytes, created_at) VALUES (?, ?, ?, ?)",
                params![m.hash, m.mime, m.bytes, m.created_at],
            )?;
        }

        let mut result = BulkResult::default();
        let mut tags_used = HashSet::new();
        for n in &batch.notes {
            let locked = n.cipher.is_some();
            if locked && !n.body.is_empty() {
                bail!("a locked note must have an empty body");
            }
            let changed = db.execute(
                "INSERT OR IGNORE INTO notes(id, title, body, created_at, updated_at, pinned, archived, locked, cipher, cipher_format, rev)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    n.id,
                    n.title,
                    n.body,
                    n.created_at,
                    n.updated_at,
                    n.pinned as i64,
                    n.archived as i64,
                    locked as i64,
                    n.cipher,
                    n.cipher_format,
                    store.rev()
                ],
            )?;
            if changed == 0 {
                result.skipped_existing += 1;
                continue;
            }
            result.inserted_ids.push(n.id.clone());
            for name in guards::tag_list(&n.tags)? {
                let found: Option<String> =
                    db.query_row("SELECT id FROM tags WHERE name = ?", [&name], |r| r.get(0)).optional()?; // NOCASE column
                let tag_id = match found {
                    Some(id) => id,
                    None => {
                        let id = uuid::Uuid::new_v4().to_string();
                        db.execute("INSERT INTO tags(id, name) VALUES (?, ?)", [&id, &name])?;
                        id
                    }
                };
                db.execute("INSERT OR IGNORE INTO note_tags(note_id, tag_id) VALUES (?, ?)", [&n.id, &tag_id])?;
                tags_used.insert(name.to_lowercase());
            }
            for h in &n.media {
                db.execute("INSERT OR IGNORE INTO note_media(note_id, hash) VALUES (?, ?)", [&n.id, h])?;
            }
        }
        result.tags = tags_used.len();

        for m in &batch.messages {
            let changed = db.execute(
                "INSERT OR IGNORE INTO ai_messages(id, note_id, thread_id, role, content, model, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![m.id, m.note_id, m.thread_id, m.role, m.content, m.model, m.created_at],
            )?;
            if changed > 0 {
                result.inserted_message_ids.push(m.id.clone());
            }
        }
        Ok(result)
    })
}

/// Settings writes that skip the key guard (keys like `import.v4`); values are stored as JSON.
pub fn put_settings(store: &Store, values: &BTreeMap<String, Value>) -> Result<()> {
    tx(&store.db, || {
        for (k, v) in values {
            store.db.execute(
                "INSERT INTO settings(key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [k.as_str(), &serde_json::to_string(v)?],
            )?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ListFilter;

    fn note(id: &str, title: &str) -> BulkNote {
        BulkNote {
            id: id.into(),
            title: title.into(),
            body: format!("body of {title}"),
            created_at: 1000,
            updated_at: 2000,
            pinned: false,
            archived: false,
            cipher: None,
            cipher_format: None,
            tags: vec![],
            media: vec![],
        }
    }

    #[test]
    fn inserts_with_explicit_fields_links_tags_and_media_and_is_idempotent() {
        let s = Store::open_in_memory().unwrap();
        let mut n = note("note-0001", "One");
        n.tags = vec!["Work".into(), "work".into(), "a/b".into()];
        n.media = vec!["a".repeat(64)];
        n.pinned = true;
        let m = BulkMedia { hash: "a".repeat(64), mime: "image/png".into(), bytes: 3, created_at: 5 };
        let msg = BulkMessage {
            id: "m1".into(),
            note_id: Some("note-0001".into()),
            thread_id: "t".into(),
            role: "user".into(),
            content: "hi".into(),
            model: None,
            created_at: 9,
        };
        let batch = BulkBatch { notes: vec![n, note("note-0002", "Two")], media: vec![m], messages: vec![msg] };
        let r = insert(&s, &batch).unwrap();
        assert_eq!(r.inserted_ids, ["note-0001", "note-0002"]);
        assert_eq!((r.skipped_existing, r.tags), (0, 2));
        assert_eq!(r.inserted_message_ids, ["m1"]);
        let g = s.get("note-0001").unwrap();
        assert_eq!((g.created_at, g.updated_at, g.pinned), (1000, 2000, true));
        assert_eq!(g.tags, ["a/b", "Work"]);
        let rev: String = s.db.query_row("SELECT rev FROM notes WHERE id = 'note-0001'", [], |r| r.get(0)).unwrap();
        assert!(crate::guards::REV_RE.is_match(&rev), "{rev}");
        assert_eq!(s.db.query_row("SELECT count(*) FROM note_media", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(s.search("body").unwrap().len(), 2); // FTS triggers fired

        // a re-run changes nothing, and leaves a user's later edits alone
        s.save(crate::model::NotePatch { id: "note-0001".into(), tags: Some(vec!["mine".into()]), ..Default::default() })
            .unwrap();
        let again = insert(&s, &batch).unwrap();
        assert_eq!((again.inserted_ids.len(), again.skipped_existing, again.tags), (0, 2, 0));
        assert!(again.inserted_message_ids.is_empty());
        assert_eq!(s.get("note-0001").unwrap().tags, ["mine"]);
        assert_eq!(s.list(&ListFilter::All).unwrap().len(), 2);
    }

    #[test]
    fn revs_are_above_everything_stored_and_unique() {
        let s = Store::open_in_memory().unwrap();
        let existing = s.create(Default::default()).unwrap().id;
        let top: String = s.db.query_row("SELECT rev FROM notes WHERE id = ?", [&existing], |r| r.get(0)).unwrap();
        let batch = BulkBatch { notes: (0..20).map(|i| note(&format!("bulk-note-{i:02}"), "x")).collect(), ..Default::default() };
        insert(&s, &batch).unwrap();
        let revs: Vec<String> = s
            .db
            .prepare("SELECT rev FROM notes WHERE id LIKE 'bulk-%'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(revs.iter().collect::<HashSet<_>>().len(), 20);
        assert!(revs.iter().all(|r| *r > top));
    }

    #[test]
    fn a_locked_note_needs_an_empty_body_and_a_failure_rolls_everything_back() {
        let s = Store::open_in_memory().unwrap();
        let mut bad = note("note-0003", "Locked");
        bad.cipher = Some(vec![1, 2, 3]);
        let e = insert(&s, &BulkBatch { notes: vec![note("note-0001", "ok"), bad.clone()], ..Default::default() });
        assert_eq!(e.unwrap_err().to_string(), "a locked note must have an empty body");
        assert_eq!(s.list(&ListFilter::All).unwrap().len(), 0);
        bad.body.clear();
        bad.cipher_format = Some("v4".into());
        insert(&s, &BulkBatch { notes: vec![bad], ..Default::default() }).unwrap();
        assert!(s.get("note-0003").unwrap().locked);
    }

    #[test]
    fn put_settings_stores_json_without_the_key_guard() {
        let s = Store::open_in_memory().unwrap();
        put_settings(&s, &BTreeMap::from([("import.v4".to_string(), serde_json::json!({"at": 1}))])).unwrap();
        assert_eq!(s.setting_get("import.v4").unwrap(), Some(serde_json::json!({"at": 1})));
    }
}
