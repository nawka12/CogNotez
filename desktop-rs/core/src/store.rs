//! Notes, tags, search and settings, ported from desktop-v5/src/main/store/notes.ts. Same SQL, same rules.
//! Locked-note crypto plugs in through `keys` (see `crypto::locks` for the lock/unlock methods).
use crate::crypto::keycache::KeyCache;
use crate::crypto::notecrypto::{open_v5, seal_v5};
use crate::db::{open_db, open_db_memory, tx};
use crate::guards::{self, DEVICE_RE, REV_RE};
use crate::hlc::{Hlc, parse_rev};
use crate::model::{ListFilter, Note, NoteInput, NotePatch, NoteSummary, Tag};
use anyhow::{Result, anyhow, bail};
use chrono::{Local, NaiveDate, TimeZone};
use regex::{NoExpand, Regex};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

const SEP: char = '\u{1f}';
const DEVICE_KEY: &str = "sys.device_id";

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

// ---- helpers ------------------------------------------------------------------------------

/// First ~`max` chars of a body with markdown marks removed.
pub fn snippet_of(text: &str, max: usize) -> String {
    static FENCE: LazyLock<Regex> = LazyLock::new(|| re(r"```[^\n]*\n?"));
    static LINK: LazyLock<Regex> = LazyLock::new(|| re(r"!?\[([^\]]*)\]\([^)]*\)"));
    static LEAD: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?m)^[ \t]{0,3}(#{1,6}|>|[-*+]|[0-9]+\.)[ \t]+(\[[ xX]\][ \t]+)?"));
    static MARKS: LazyLock<Regex> = LazyLock::new(|| re(r"[*~`]+"));
    static SPACE: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));
    let s: String = text.chars().take(max * 3).collect();
    let s = FENCE.replace_all(&s, NoExpand(" "));
    let s = LINK.replace_all(&s, "$1");
    let s = LEAD.replace_all(&s, NoExpand(""));
    let s = MARKS.replace_all(&s, NoExpand(""));
    let s = strip_underscores(&s);
    let s = SPACE.replace_all(&s, NoExpand(" "));
    s.trim().chars().take(max).collect()
}

/// JS: `.replace(/(^|\W)_+|_+(?=\W|$)/g, '$1')` (\W is ASCII-only there; the regex crate has no lookahead).
/// Underscores after the start or a non-word char go; so do runs that end a word. `snake_case` stays.
fn strip_underscores(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let word = |ch: char| ch.is_ascii_alphanumeric() || ch == '_';
    let run_end = |mut j: usize| {
        while j < c.len() && c[j] == '_' {
            j += 1;
        }
        j
    };
    let (mut out, mut i) = (String::new(), 0);
    while i < c.len() {
        if i == 0 && c[0] == '_' {
            i = run_end(0);
        } else if !word(c[i]) && c.get(i + 1) == Some(&'_') {
            out.push(c[i]);
            i = run_end(i + 1);
        } else if c[i] == '_' {
            let j = run_end(i);
            if j < c.len() && word(c[j]) {
                out.extend(&c[i..j]);
            }
            i = j;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

/// sha256 hashes of every `cognotez-media://<hash>` in a body.
pub fn media_refs(text: &str) -> BTreeSet<String> {
    static MEDIA: LazyLock<Regex> = LazyLock::new(|| re(r"cognotez-media:///?([0-9a-fA-F]+)"));
    // The regex takes the whole hex run; JS's `{64}(?![0-9a-fA-F])` means the run is exactly 64 long.
    MEDIA
        .captures_iter(text)
        .filter(|m| m[1].len() == 64)
        .map(|m| m[1].to_lowercase())
        .collect()
}

/// Replaces a note's tags (validated, case-insensitively de-duplicated) and drops unused tags.
pub fn set_note_tags(db: &Connection, note_id: &str, names: &[String]) -> Result<()> {
    db.execute("DELETE FROM note_tags WHERE note_id = ?", [note_id])?;
    for name in guards::tag_list(names)? {
        // NOCASE column
        let found: Option<String> =
            db.query_row("SELECT id FROM tags WHERE name = ?", [&name], |r| r.get(0)).optional()?;
        let tag_id = match found {
            Some(id) => id,
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                db.execute("INSERT INTO tags(id, name) VALUES (?, ?)", [&id, &name])?;
                id
            }
        };
        db.execute("INSERT OR IGNORE INTO note_tags(note_id, tag_id) VALUES (?, ?)", [note_id, &tag_id])?;
    }
    gc_tags(db)
}

pub fn gc_tags(db: &Connection) -> Result<()> {
    db.execute("DELETE FROM tags WHERE id NOT IN (SELECT tag_id FROM note_tags)", [])?;
    Ok(())
}

/// Links a note to the stored media its body references (sync uploads exactly these, §5).
pub fn link_media(db: &Connection, note_id: &str, hashes: &BTreeSet<String>) -> Result<()> {
    db.execute("DELETE FROM note_media WHERE note_id = ?", [note_id])?;
    for h in hashes {
        db.execute("INSERT OR IGNORE INTO note_media(note_id, hash) SELECT ?, hash FROM media WHERE hash = ?", [note_id, h])?;
    }
    Ok(())
}

fn like_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '%' | '_') {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

/// Local midnight (ms) for YYYY-MM-DD, or None when it is not a real calendar date.
fn day_start(s: &str) -> Option<i64> {
    static DAY: LazyLock<Regex> = LazyLock::new(|| re(r"^([0-9]{4})-([0-9]{2})-([0-9]{2})$"));
    let m = DAY.captures(s)?;
    let (y, mo, d): (i32, u32, u32) = (m[1].parse().ok()?, m[2].parse().ok()?, m[3].parse().ok()?);
    if y < 100 {
        return None; // JS maps years 0..99 to 19xx, so such a string is "not the same date" there
    }
    NaiveDate::from_ymd_opt(y, mo, d)?;
    let at = |h| Local.with_ymd_and_hms(y, mo, d, h, 0, 0).earliest();
    Some(at(0).or_else(|| at(1))?.timestamp_millis()) // 1h: midnight skipped by a DST jump
}

#[derive(Default)]
struct Where {
    sql: Vec<String>,
    params: Vec<Sql>,
}

/// Matches the tag itself and any child `tag/...`.
fn tag_cond(w: &mut Where, tag: &str) {
    w.sql.push(
        r"EXISTS (SELECT 1 FROM note_tags nt JOIN tags t ON t.id = nt.tag_id
       WHERE nt.note_id = n.id AND (t.name = ? OR t.name LIKE ? ESCAPE '\'))"
            .to_string(),
    );
    w.params.push(Sql::Text(tag.to_string()));
    w.params.push(Sql::Text(format!("{}/%", like_escape(tag))));
}

#[derive(Debug, Default, PartialEq)]
pub struct SearchQuery {
    pub tags: Vec<String>,
    pub pinned: bool,
    pub trash: bool,
    pub before: Option<i64>,
    pub after: Option<i64>,
    pub words: Vec<String>,
}

/// Syntax: tag:x  tag:"two words"  is:pinned  in:trash  before:YYYY-MM-DD  after:YYYY-MM-DD; the rest are words.
pub fn parse_search(q: &str) -> SearchQuery {
    // (?-u:\w): \w is ASCII-only in the JS original.
    static TOKEN: LazyLock<Regex> =
        LazyLock::new(|| re(r#"((?-u:\w)+):"([^"]*)"|((?-u:\w)+):(\S+)|\S+"#));
    let mut out = SearchQuery::default();
    for m in TOKEN.captures_iter(q) {
        let key = m.get(1).or(m.get(3)).map(|k| k.as_str().to_lowercase());
        let val = m.get(2).or(m.get(4)).map_or("", |v| v.as_str()).trim();
        let key = key.as_deref();
        let day = if matches!(key, Some("before" | "after")) { day_start(val) } else { None };
        if key == Some("tag") && !val.is_empty() && !val.contains("//") && !val.starts_with('/') && !val.ends_with('/') {
            out.tags.push(val.to_string());
        } else if key == Some("is") && val.eq_ignore_ascii_case("pinned") {
            out.pinned = true;
        } else if key == Some("in") && val.eq_ignore_ascii_case("trash") {
            out.trash = true;
        } else if key == Some("before") && day.is_some() {
            out.before = day;
        } else if key == Some("after") && day.is_some() {
            out.after = day;
        } else {
            out.words.push(m[0].to_string());
        }
    }
    out
}

/// Each word becomes a quoted prefix term; `"` is escaped by doubling. Words with no letters/digits are dropped.
pub fn fts_match<S: AsRef<str>>(words: &[S]) -> String {
    static ALNUM: LazyLock<Regex> = LazyLock::new(|| re(r"[\p{L}\p{N}]"));
    words
        .iter()
        .map(AsRef::as_ref)
        .filter(|w| ALNUM.is_match(w))
        .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

// ---- store --------------------------------------------------------------------------------

const SUMMARY_COLS: &str = "n.id, n.title, substr(n.body, 1, 480) AS head, n.updated_at, n.pinned, n.locked, n.conflict_of,
  (SELECT group_concat(t.name, char(31)) FROM note_tags nt JOIN tags t ON t.id = nt.tag_id
    WHERE nt.note_id = n.id) AS tag_names";

/// JS used localeCompare (ICU); this is the same for ordinary names: case-insensitive, lowercase before uppercase.
fn tags_of(r: &Row) -> rusqlite::Result<Vec<String>> {
    let names: Option<String> = r.get("tag_names")?;
    let mut v: Vec<String> = names.map(|n| n.split(SEP).map(String::from).collect()).unwrap_or_default();
    v.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| b.cmp(a)));
    Ok(v)
}

fn not_found() -> anyhow::Error {
    anyhow!("note not found")
}

fn summary(r: &Row, snip: Option<String>) -> rusqlite::Result<NoteSummary> {
    let locked = r.get::<_, i64>("locked")? != 0;
    let head: String = r.get("head")?;
    Ok(NoteSummary {
        id: r.get("id")?,
        title: r.get("title")?,
        snippet: if locked { String::new() } else { snippet_of(snip.as_deref().unwrap_or(&head), 160) },
        updated_at: r.get("updated_at")?,
        pinned: r.get::<_, i64>("pinned")? != 0,
        locked,
        tags: tags_of(r)?,
        conflict_of: r.get("conflict_of")?,
    })
}

fn get_setting(db: &Connection, key: &str) -> Result<Option<Value>> {
    let v: Option<String> = db.query_row("SELECT value FROM settings WHERE key = ?", [key], |r| r.get(0)).optional()?;
    Ok(v.map(|s| serde_json::from_str(&s)).transpose()?)
}

fn put_setting(db: &Connection, key: &str, json: &str) -> Result<()> {
    db.execute(
        "INSERT INTO settings(key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, json],
    )?;
    Ok(())
}

type Clock = Box<dyn Fn() -> i64 + Send>;
/// Called with the ids whose keys were dropped (idle timeout, lock_all, lock). Must not call back into the Store.
pub type LocksChanged = Box<dyn Fn(&[String]) + Send>;

pub struct Store {
    pub(crate) db: Connection,
    hlc: RefCell<Hlc>,
    wall: Clock,
    device_id: String,
    /// Note keys; they idle out on `key_clock`, not on `wall` (tests drive `wall` in 1s steps).
    pub(crate) keys: RefCell<KeyCache>,
    key_clock: Clock,
    on_locks_changed: RefCell<Option<LocksChanged>>,
}

/// Monotonic milliseconds since the first call.
fn monotonic_clock() -> Clock {
    static START: LazyLock<std::time::Instant> = LazyLock::new(std::time::Instant::now);
    LazyLock::force(&START);
    Box::new(|| START.elapsed().as_millis() as i64)
}

pub fn system_clock() -> Box<dyn Fn() -> i64 + Send> {
    Box::new(|| {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
    })
}

impl Store {
    /// `backup_to`: before migrating an existing database, copy it there first (see `db::open_db`).
    pub fn open(path: &Path, backup_to: Option<&Path>) -> Result<Store> {
        Self::open_with_clock(path, backup_to, system_clock())
    }

    pub fn open_in_memory() -> Result<Store> {
        Self::open_in_memory_with_clock(system_clock())
    }

    pub fn open_with_clock(path: &Path, backup_to: Option<&Path>, wall: Box<dyn Fn() -> i64 + Send>) -> Result<Store> {
        Self::new(open_db(path, backup_to)?, wall)
    }

    pub fn open_in_memory_with_clock(wall: Box<dyn Fn() -> i64 + Send>) -> Result<Store> {
        Self::new(open_db_memory()?, wall)
    }

    /// Takes an already migrated connection (v5's createStore).
    pub fn new(db: Connection, wall: Box<dyn Fn() -> i64 + Send>) -> Result<Store> {
        // Sync v2 needs [a-z0-9]{8,32} (§2). Older v5 builds stored a UUID; nothing has synced with it yet, so replace it.
        let stored = get_setting(&db, DEVICE_KEY)?;
        let device_id = match &stored {
            Some(Value::String(s)) if DEVICE_RE.is_match(s) => s.clone(),
            _ => format!("{:016x}", rand::random::<u64>()),
        };
        if stored.as_ref().and_then(Value::as_str) != Some(&device_id) {
            put_setting(&db, DEVICE_KEY, &serde_json::to_string(&device_id)?)?;
        }
        let mut hlc = Hlc::new(&device_id);
        // Stay monotonic across restarts even if the wall clock moved backwards in between.
        let top: Option<String> = db.query_row("SELECT max(rev) FROM notes", [], |r| r.get(0))?;
        if let Some(top) = top.filter(|t| parse_rev(t).is_some()) {
            hlc.receive(&top, wall())?;
        }
        // Revs stamped with an old-format device id can't go into sync file names: give those notes fresh revs.
        tx(&db, || {
            let rows = db
                .prepare("SELECT id, rev FROM notes")?
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (id, rev) in rows {
                if !REV_RE.is_match(&rev) {
                    db.execute("UPDATE notes SET rev = ? WHERE id = ?", [&hlc.now(wall()), &id])?;
                }
            }
            Ok(())
        })?;
        Ok(Store {
            db,
            hlc: RefCell::new(hlc),
            wall,
            device_id,
            keys: RefCell::default(),
            key_clock: monotonic_clock(),
            on_locks_changed: RefCell::new(None),
        })
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub(crate) fn rev(&self) -> String {
        self.hlc.borrow_mut().now((self.wall)())
    }

    /// Replaces the clock the key idle timeout runs on (default: monotonic milliseconds).
    pub fn set_key_clock(&mut self, clock: Clock) {
        self.key_clock = clock;
    }

    /// Registers the listener for keys that were dropped. It also hears about `sweep_locks`, `lock_all` and `lock`.
    pub fn on_locks_changed(&self, f: impl Fn(&[String]) + Send + 'static) {
        *self.on_locks_changed.borrow_mut() = Some(Box::new(f));
    }

    pub(crate) fn key_now(&self) -> i64 {
        (self.key_clock)()
    }

    /// Tells the listener (with no borrow held) and hands the ids back.
    pub(crate) fn announce(&self, ids: Vec<String>) -> Vec<String> {
        if !ids.is_empty()
            && let Some(f) = &*self.on_locks_changed.borrow()
        {
            f(&ids);
        }
        ids
    }

    /// Drops one note's key and tells the listener.
    pub(crate) fn lock_ids(&self, ids: &[&str]) -> Vec<String> {
        let dropped = self.keys.borrow_mut().lock(ids);
        self.announce(dropped)
    }

    pub fn list(&self, filter: &ListFilter) -> Result<Vec<NoteSummary>> {
        let mut w = Where::default();
        w.sql.push(if matches!(filter, ListFilter::Trash) { "n.deleted_at IS NOT NULL" } else { "n.deleted_at IS NULL" }.into());
        match filter {
            ListFilter::Pinned => w.sql.push("n.pinned = 1".into()),
            ListFilter::Tag(t) => tag_cond(&mut w, &guards::tag_name(t)?),
            _ => {}
        }
        self.summaries(&w)
    }

    fn summaries(&self, w: &Where) -> Result<Vec<NoteSummary>> {
        let sql = format!(
            "SELECT {SUMMARY_COLS} FROM notes n WHERE {} ORDER BY n.pinned DESC, n.updated_at DESC",
            w.sql.join(" AND ")
        );
        let mut st = self.db.prepare(&sql)?;
        let rows = st.query_map(params_from_iter(&w.params), |r| summary(r, None))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get(&self, id: &str) -> Result<Note> {
        guards::id(id)?;
        let mut note = self
            .db
            .query_row(
                "SELECT n.id, n.title, n.body, n.created_at, n.updated_at, n.deleted_at, n.pinned, n.locked, n.conflict_of,
                   (SELECT group_concat(t.name, char(31)) FROM note_tags nt JOIN tags t ON t.id = nt.tag_id
                     WHERE nt.note_id = n.id) AS tag_names
                 FROM notes n WHERE n.id = ?",
                [id],
                |r| {
                    Ok(Note {
                        id: r.get("id")?,
                        title: r.get("title")?,
                        body: r.get("body")?,
                        created_at: r.get("created_at")?,
                        updated_at: r.get("updated_at")?,
                        deleted_at: r.get("deleted_at")?,
                        pinned: r.get::<_, i64>("pinned")? != 0,
                        locked: r.get::<_, i64>("locked")? != 0,
                        unlocked: None,
                        tags: tags_of(r)?,
                        conflict_of: r.get("conflict_of")?,
                    })
                },
            )
            .optional()?
            .ok_or_else(not_found)?;
        if note.locked {
            // Plaintext only while the key is held; otherwise the body stays ''.
            note.body = String::new();
            note.unlocked = Some(false);
            let (cipher, format): (Option<Vec<u8>>, Option<String>) =
                self.db.query_row("SELECT cipher, cipher_format FROM notes WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            if let (Some(cipher), Some("v5")) = (cipher, format.as_deref()) {
                let ids: Vec<&str> = std::iter::once(id).chain(note.conflict_of.as_deref()).collect();
                let now = self.key_now();
                let opened = self.keys.borrow_mut().get(id, now).map(|k| open_v5(&cipher, &ids, &k.key));
                match opened {
                    Some(Ok(body)) => {
                        note.body = body;
                        note.unlocked = Some(true);
                    }
                    // The stored cipher no longer matches the key (e.g. a restored backup).
                    Some(Err(_)) => {
                        self.lock_ids(&[id]);
                    }
                    None => {}
                }
            }
        }
        Ok(note)
    }

    /// Runs `UPDATE notes SET updated_at, rev{extra} WHERE id`; `extra` is e.g. ", deleted_at = ?" with its params.
    fn touch(&self, id: &str, extra: &str, mut vals: Vec<Sql>) -> Result<()> {
        let mut all = vec![Sql::Integer((self.wall)()), Sql::Text(self.rev())];
        all.append(&mut vals);
        all.push(Sql::Text(id.to_string()));
        let n = self.db.execute(&format!("UPDATE notes SET updated_at = ?, rev = ?{extra} WHERE id = ?"), params_from_iter(all))?;
        if n == 0 {
            return Err(not_found());
        }
        Ok(())
    }

    pub fn create(&self, input: NoteInput) -> Result<Note> {
        guards::note_text(input.title.as_deref(), input.body.as_deref())?;
        tx(&self.db, || {
            let id = uuid::Uuid::new_v4().to_string();
            let t = (self.wall)();
            let body = input.body.as_deref().unwrap_or("");
            self.db.execute(
                "INSERT INTO notes(id, title, body, created_at, updated_at, rev) VALUES (?, ?, ?, ?, ?, ?)",
                params![id, input.title.as_deref().unwrap_or(""), body, t, t, self.rev()],
            )?;
            if let Some(tags) = &input.tags {
                set_note_tags(&self.db, &id, tags)?;
            }
            if !body.is_empty() {
                link_media(&self.db, &id, &media_refs(body))?;
            }
            self.get(&id)
        })
    }

    /// Updates only the given fields, bumps updated_at and rev, atomically.
    pub fn save(&self, p: NotePatch) -> Result<Note> {
        guards::id(&p.id)?;
        guards::note_text(p.title.as_deref(), p.body.as_deref())?;
        tx(&self.db, || {
            let (locked, cipher, conflict_of): (bool, Option<Vec<u8>>, Option<String>) = self
                .db
                .query_row("SELECT locked, cipher, conflict_of FROM notes WHERE id = ?", [&p.id], |r| {
                    Ok((r.get::<_, i64>(0)? != 0, r.get(1)?, r.get(2)?))
                })
                .optional()?
                .ok_or_else(not_found)?;
            let now = self.key_now();
            if locked {
                self.keys.borrow_mut().get(&p.id, now); // any save counts as activity
            }
            let mut sets = String::new();
            let mut vals: Vec<Sql> = Vec::new();
            let mut set = |col: &str, v: Sql| {
                sets.push_str(&format!(", {col} = ?"));
                vals.push(v);
            };
            if let Some(t) = &p.title {
                set("title", Sql::Text(t.clone()));
            }
            if let (Some(b), true) = (&p.body, locked) {
                // Locked notes keep body = '' and store the text encrypted with the cached key.
                let mut keys = self.keys.borrow_mut();
                let k = keys.get(&p.id, now).ok_or_else(|| anyhow!("note is locked"))?;
                set("cipher", Sql::Blob(seal_v5(&p.id, b, &k.key, &k.salt, k.iter)?));
            } else if let Some(b) = &p.body {
                set("body", Sql::Text(b.clone()));
            } else if let (true, true, Some(orig), Some(cipher)) = (p.clear_conflict, locked, &conflict_of, &cipher) {
                // "Keep both" on a locked conflicted copy: re-seal under the copy's own id before the link is dropped.
                let mut keys = self.keys.borrow_mut();
                let k = keys.get(&p.id, now).ok_or_else(|| anyhow!("note is locked"))?;
                let plain = open_v5(cipher, &[&p.id, orig], &k.key)?;
                set("cipher", Sql::Blob(seal_v5(&p.id, &plain, &k.key, &k.salt, k.iter)?));
            }
            if let Some(pin) = p.pinned {
                set("pinned", Sql::Integer(pin as i64));
            }
            if p.clear_conflict {
                set("conflict_of", Sql::Null);
            }
            self.touch(&p.id, &sets, vals)?;
            if let Some(tags) = &p.tags {
                set_note_tags(&self.db, &p.id, tags)?;
            }
            if let Some(b) = &p.body {
                link_media(&self.db, &p.id, &media_refs(b))?;
            }
            self.get(&p.id)
        })
    }

    pub fn trash(&self, id: &str) -> Result<()> {
        guards::id(id)?;
        tx(&self.db, || self.touch(id, ", deleted_at = ?", vec![Sql::Integer((self.wall)())]))
    }

    pub fn restore(&self, id: &str) -> Result<()> {
        guards::id(id)?;
        tx(&self.db, || self.touch(id, ", deleted_at = NULL", vec![]))
    }

    pub fn delete_forever(&self, id: &str) -> Result<()> {
        guards::id(id)?;
        tx(&self.db, || {
            let deleted_at: Option<Option<i64>> =
                self.db.query_row("SELECT deleted_at FROM notes WHERE id = ?", [id], |r| r.get(0)).optional()?;
            if deleted_at.ok_or_else(not_found)?.is_none() {
                bail!("note is not in the trash");
            }
            // A note the sync remote knows about needs a tombstone (sync-v2.md §6); one it never saw needs nothing.
            let base: Option<Option<String>> =
                self.db.query_row("SELECT base_rev FROM sync_state WHERE id = ?", [id], |r| r.get(0)).optional()?;
            if let Some(Some(rev)) = base {
                self.db.execute(
                    "INSERT OR REPLACE INTO purged(id, rev, purged_at) VALUES (?, ?, ?)",
                    params![id, rev, (self.wall)()],
                )?;
            }
            self.db.execute("DELETE FROM notes WHERE id = ?", [id])?; // cascades note_tags, note_media, ai_messages
            gc_tags(&self.db)
        })?;
        self.keys.borrow_mut().forget(id);
        Ok(())
    }

    /// Counts exclude trashed notes; tags that only trashed notes use are hidden.
    pub fn tags(&self) -> Result<Vec<Tag>> {
        let mut st = self.db.prepare(
            "SELECT t.name, count(*) AS c FROM tags t
               JOIN note_tags nt ON nt.tag_id = t.id
               JOIN notes n ON n.id = nt.note_id AND n.deleted_at IS NULL
             GROUP BY t.id ORDER BY t.name",
        )?;
        let rows = st.query_map([], |r| Ok(Tag { name: r.get(0)?, count: r.get(1)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn search(&self, q: &str) -> Result<Vec<NoteSummary>> {
        let s = parse_search(guards::query(q)?);
        let mut w = Where::default();
        w.sql.push(if s.trash { "n.deleted_at IS NOT NULL" } else { "n.deleted_at IS NULL" }.into());
        if s.pinned {
            w.sql.push("n.pinned = 1".into());
        }
        for t in &s.tags {
            tag_cond(&mut w, t);
        }
        if let Some(b) = s.before {
            w.sql.push("n.updated_at < ?".into());
            w.params.push(Sql::Integer(b));
        }
        if let Some(a) = s.after {
            w.sql.push("n.updated_at >= ?".into());
            w.params.push(Sql::Integer(a));
        }
        let m = fts_match(&s.words);
        if m.is_empty() {
            return self.summaries(&w);
        }
        let sql = format!(
            "SELECT {SUMMARY_COLS}, snippet(notes_fts, 1, '', '', '…', 16) AS snip
             FROM notes_fts JOIN notes n ON n.rowid = notes_fts.rowid
             WHERE notes_fts MATCH ? AND {}
             ORDER BY notes_fts.rank, n.updated_at DESC",
            w.sql.join(" AND ")
        );
        let params = std::iter::once(Sql::Text(m)).chain(w.params);
        let mut st = self.db.prepare(&sql)?;
        let rows = st.query_map(params_from_iter(params), |r| {
            let snip: Option<String> = r.get("snip")?;
            summary(r, Some(snip.unwrap_or_default()))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn setting_get(&self, key: &str) -> Result<Option<Value>> {
        get_setting(&self.db, key)
    }

    /// Rejects keys that are malformed or under `sys.` (the store's own).
    pub fn setting_set(&self, key: &str, value: &Value) -> Result<()> {
        guards::setting_key(key)?;
        put_setting(&self.db, key, &guards::setting_value_json(value)?)
    }
}
