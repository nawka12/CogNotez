//! Database open + migrations, ported from desktop-v5/src/main/store/{db,migrations}.ts.
use anyhow::{Result, bail};
use rusqlite::Connection;
use std::path::Path;

/// Append-only. Step N takes the DB from user_version N-1 to N. Never edit a shipped step. Verbatim from migrations.ts.
pub const MIGRATIONS: &[&str] = &[
    // 1
    r#"
  CREATE TABLE notes(id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', body TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, deleted_at INTEGER,
    pinned INTEGER NOT NULL DEFAULT 0, archived INTEGER NOT NULL DEFAULT 0,
    locked INTEGER NOT NULL DEFAULT 0, cipher BLOB, cipher_format TEXT, rev TEXT NOT NULL);
  CREATE TABLE tags(id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE COLLATE NOCASE);
  CREATE TABLE note_tags(note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    tag_id TEXT NOT NULL REFERENCES tags(id) ON DELETE CASCADE, PRIMARY KEY(note_id, tag_id));
  CREATE TABLE media(hash TEXT PRIMARY KEY, mime TEXT NOT NULL, bytes INTEGER NOT NULL, created_at INTEGER NOT NULL);
  CREATE TABLE note_media(note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    hash TEXT NOT NULL REFERENCES media(hash), PRIMARY KEY(note_id, hash));
  CREATE TABLE ai_messages(id TEXT PRIMARY KEY, note_id TEXT REFERENCES notes(id) ON DELETE CASCADE,
    thread_id TEXT NOT NULL, role TEXT NOT NULL CHECK(role IN ('user','assistant','system')),
    content TEXT NOT NULL, model TEXT, created_at INTEGER NOT NULL);
  CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
  CREATE TABLE sync_state(id TEXT PRIMARY KEY, base_rev TEXT, base_hash TEXT);
  CREATE VIRTUAL TABLE notes_fts USING fts5(title, body, content='notes', content_rowid='rowid',
    tokenize='unicode61 remove_diacritics 2');

  CREATE INDEX notes_list ON notes(deleted_at, pinned DESC, updated_at DESC);
  CREATE INDEX note_tags_tag ON note_tags(tag_id);

  CREATE TRIGGER notes_ai AFTER INSERT ON notes BEGIN
    INSERT INTO notes_fts(rowid, title, body) VALUES (new.rowid, new.title, new.body);
  END;
  CREATE TRIGGER notes_ad AFTER DELETE ON notes BEGIN
    INSERT INTO notes_fts(notes_fts, rowid, title, body) VALUES ('delete', old.rowid, old.title, old.body);
  END;
  CREATE TRIGGER notes_au AFTER UPDATE OF title, body ON notes BEGIN
    INSERT INTO notes_fts(notes_fts, rowid, title, body) VALUES ('delete', old.rowid, old.title, old.body);
    INSERT INTO notes_fts(rowid, title, body) VALUES (new.rowid, new.title, new.body);
  END;
  "#,
    // 2
    r#"
  ALTER TABLE notes ADD COLUMN conflict_of TEXT;
  CREATE TABLE purged(id TEXT PRIMARY KEY, rev TEXT NOT NULL, purged_at INTEGER NOT NULL);
  CREATE TABLE sync_names(name TEXT PRIMARY KEY);
  CREATE INDEX notes_conflict ON notes(conflict_of) WHERE conflict_of IS NOT NULL;
  "#,
];

/// `backup_to`: before migrating an existing database, copy it there first (no copy for a new or current one).
pub fn open_db(path: &Path, backup_to: Option<&Path>) -> Result<Connection> {
    init(Connection::open(path)?, backup_to)
}

pub fn open_db_memory() -> Result<Connection> {
    init(Connection::open_in_memory()?, None)
}

fn init(db: Connection, backup_to: Option<&Path>) -> Result<Connection> {
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 3000;
         PRAGMA secure_delete = ON;",
    )?;
    let v = user_version(&db)?;
    if let Some(to) = backup_to
        && v > 0
        && v < MIGRATIONS.len()
    {
        // Fails loudly: better not to start than to migrate the only copy without a way back.
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let quoted = to.to_string_lossy().replace('\'', "''");
        db.execute_batch(&format!("VACUUM INTO '{quoted}'"))?;
        let copy = Connection::open(to)?;
        // One self-contained file, like every other backup.
        copy.query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(()))?;
    }
    migrate(&db, MIGRATIONS)?;
    Ok(db)
}

fn user_version(db: &Connection) -> Result<usize> {
    Ok(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize)
}

pub fn migrate(db: &Connection, steps: &[&str]) -> Result<()> {
    let current = user_version(db)?;
    if current > steps.len() {
        bail!("database is newer (v{current}) than this app (v{})", steps.len());
    }
    for (v, sql) in steps.iter().enumerate().skip(current) {
        // user_version is transactional, so a failed step leaves the DB at the previous version.
        tx(db, || {
            db.execute_batch(sql)?;
            db.execute_batch(&format!("PRAGMA user_version = {}", v + 1))?;
            Ok(())
        })?;
    }
    Ok(())
}

/// Runs f in an immediate transaction; joins an outer transaction if there is one.
pub fn tx<T>(db: &Connection, f: impl FnOnce() -> Result<T>) -> Result<T> {
    if !db.is_autocommit() {
        return f();
    }
    db.execute_batch("BEGIN IMMEDIATE")?;
    match f() {
        Ok(r) => {
            db.execute_batch("COMMIT")?;
            Ok(r)
        }
        Err(e) => {
            let _ = db.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}
