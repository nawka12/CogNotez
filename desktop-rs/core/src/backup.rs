//! Database backups and the restore-on-next-start flow, ported from desktop-v5/src/main/backup.ts.
//! Media is content-addressed and never auto-deleted, so a backup file plus the media folder is a full copy.
//!
//! Restore design (same as v5, no running connection is ever swapped under the app):
//! 1. `request_restore(data_dir, id)` validates the backup and writes `<data>/restore-pending.json`.
//! 2. The app drops its `Store` (closing the DB) and restarts, or just re-opens.
//! 3. `apply_pending_restore(data_dir, now)` runs BEFORE `Store::open`: it keeps a safety copy of the current database
//!    (`backups/pre-restore-<stamp>.db`), swaps the backup in, and rebuilds the search index. The marker is always
//!    removed, so a failure can never loop; the caller logs `RestoreOutcome::error`.
//!
//! Every function takes the data folder (`~/.config/cognotez-v5`) and the time explicitly (local time, like v5's ids).
use crate::db::{MIGRATIONS, open_db};
use crate::model::BackupInfo;
use crate::store::Store;
use anyhow::{Result, anyhow, bail};
use chrono::{Duration, Local, NaiveDate, NaiveDateTime, TimeZone};
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const KEEP_AUTO: usize = 7;
pub const AUTO_EVERY_MS: i64 = 24 * 60 * 60 * 1000;
pub const MARKER: &str = "restore-pending.json";
static ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^cognotez-(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})(-auto)?$").unwrap());

pub fn backups_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("backups")
}

fn file(data_dir: &Path, id: &str) -> PathBuf {
    backups_dir(data_dir).join(format!("{id}.db"))
}

/// `YYYYMMDD-HHMMSS`
pub fn stamp(d: NaiveDateTime) -> String {
    d.format("%Y%m%d-%H%M%S").to_string()
}

pub fn is_backup_id(v: &str) -> bool {
    ID_RE.is_match(v)
}

/// Local time encoded in the id; the filename is the single source of truth for the date.
fn created_at(id: &str) -> i64 {
    let m = ID_RE.captures(id).unwrap();
    let n = |i: usize| m[i].parse::<u32>().unwrap();
    let naive = NaiveDate::from_ymd_opt(m[1].parse().unwrap(), n(2), n(3)).and_then(|d| d.and_hms_opt(n(4), n(5), n(6)));
    match naive {
        Some(t) => Local
            .from_local_datetime(&t)
            .earliest()
            .or_else(|| Local.from_local_datetime(&(t + Duration::hours(1))).earliest()) // midnight skipped by a DST jump
            .map_or(0, |d| d.timestamp_millis()),
        None => 0, // impossible date such as month 13
    }
}

/// Errors unless the file is a healthy database this build can open.
pub fn check_backup(path: &Path) -> Result<()> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let rows: Vec<String> =
        db.prepare("PRAGMA integrity_check")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    if rows.len() != 1 || rows[0] != "ok" {
        bail!("backup failed the integrity check");
    }
    let v: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v as usize > MIGRATIONS.len() {
        bail!("backup is from a newer CogNotez (v{v})");
    }
    Ok(())
}

/// Snapshots `db` to `dest` as one self-contained file (rollback journal, no -wal/-shm beside it). `dest` must not exist.
fn snapshot(db: &Connection, dest: &Path) -> Result<()> {
    db.execute("VACUUM INTO ?", [dest.to_string_lossy().as_ref()])?; // consistent, WAL included
    Connection::open(dest)?.query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(()))?;
    Ok(())
}

pub fn list(data_dir: &Path) -> Vec<BackupInfo> {
    let Ok(names) = fs::read_dir(backups_dir(data_dir)) else { return vec![] };
    let mut out: Vec<BackupInfo> = names
        .filter_map(|e| {
            let e = e.ok()?;
            let name = e.file_name().to_string_lossy().into_owned();
            let id = name.strip_suffix(".db")?;
            is_backup_id(id).then_some(())?;
            Some(BackupInfo {
                id: id.to_string(),
                created_at: created_at(id),
                bytes: e.metadata().ok()?.len(),
                auto: id.ends_with("-auto"),
            })
        })
        .collect();
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
    out
}

/// Keeps the newest KEEP_AUTO automatic backups. Manual ones are never touched.
pub fn prune(data_dir: &Path) {
    for b in list(data_dir).into_iter().filter(|b| b.auto).skip(KEEP_AUTO) {
        let _ = fs::remove_file(file(data_dir, &b.id));
    }
}

/// Backs the store up as `cognotez-YYYYMMDD-HHMMSS[-auto].db`. A second call within the same second keeps the first file.
pub fn create(store: &Store, data_dir: &Path, auto: bool, now: NaiveDateTime) -> Result<BackupInfo> {
    let dir = backups_dir(data_dir);
    fs::create_dir_all(&dir)?;
    let id = format!("cognotez-{}{}", stamp(now), if auto { "-auto" } else { "" });
    let fin = file(data_dir, &id);
    if !fin.exists() {
        let tmp = dir.join(format!(".tmp-{id}.db"));
        let _ = fs::remove_file(&tmp);
        let r = snapshot(&store.db, &tmp).and_then(|()| Ok(fs::rename(&tmp, &fin)?));
        let _ = fs::remove_file(&tmp);
        r?;
    }
    if auto {
        prune(data_dir);
    }
    list(data_dir).into_iter().find(|b| b.id == id).ok_or_else(|| anyhow!("backup was not written"))
}

/// Called at startup: one automatic backup when the newest automatic one is over 24 h old.
pub fn auto_if_due(store: &Store, data_dir: &Path, now: NaiveDateTime) -> Result<Option<BackupInfo>> {
    let now_ms = Local.from_local_datetime(&now).earliest().map_or(0, |d| d.timestamp_millis());
    if let Some(newest) = list(data_dir).iter().find(|b| b.auto)
        && now_ms - newest.created_at < AUTO_EVERY_MS
    {
        return Ok(None);
    }
    create(store, data_dir, true, now).map(Some)
}

/// Validates the backup and leaves a marker; the app then closes the store and calls `apply_pending_restore`.
pub fn request_restore(data_dir: &Path, id: &str) -> Result<()> {
    if !is_backup_id(id) {
        bail!("invalid argument: backup id");
    }
    let f = file(data_dir, id);
    if !f.exists() {
        bail!("backup not found");
    }
    check_backup(&f)?;
    fs::write(data_dir.join(MARKER), serde_json::json!({ "id": id }).to_string())?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    pub restored: bool,
    pub error: Option<String>,
}

/// Runs BEFORE the database is opened. Does nothing when no restore is pending.
pub fn apply_pending_restore(data_dir: &Path, now: NaiveDateTime) -> RestoreOutcome {
    let marker = data_dir.join(MARKER);
    if !marker.exists() {
        return RestoreOutcome { restored: false, error: None };
    }
    let r = apply(data_dir, &marker, now);
    let _ = fs::remove_file(&marker);
    match r {
        Ok(()) => RestoreOutcome { restored: true, error: None },
        Err(e) => RestoreOutcome { restored: false, error: Some(e.to_string()) },
    }
}

fn apply(data_dir: &Path, marker: &Path, now: NaiveDateTime) -> Result<()> {
    let db_path = data_dir.join("cognotez.db");
    let m: serde_json::Value = serde_json::from_str(&fs::read_to_string(marker)?)?;
    let id = m.get("id").and_then(|v| v.as_str()).filter(|id| is_backup_id(id));
    let id = id.ok_or_else(|| anyhow!("marker has an invalid backup id"))?;
    let src = file(data_dir, id);
    check_backup(&src)?;

    if db_path.exists() {
        let safety = backups_dir(data_dir).join(format!("pre-restore-{}.db", stamp(now)));
        let _ = fs::remove_file(&safety);
        // Opening replays the WAL, so the safety copy includes the latest edits.
        if Connection::open(&db_path).map_err(anyhow::Error::from).and_then(|cur| snapshot(&cur, &safety)).is_err() {
            let _ = fs::remove_file(&safety);
            fs::copy(&db_path, &safety)?; // unreadable database: the raw file is the best safety copy there is
        }
    }
    let tmp = db_path.with_extension("db.restoring");
    fs::copy(&src, &tmp)?;
    for ext in ["db-wal", "db-shm"] {
        let _ = fs::remove_file(db_path.with_extension(ext));
    }
    fs::rename(&tmp, &db_path)?;

    let db = open_db(&db_path, None)?; // also migrates an older backup
    db.execute("INSERT INTO notes_fts(notes_fts) VALUES('rebuild')", [])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ListFilter, NoteInput};

    fn at(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").unwrap()
    }
    fn local_ms(s: &str) -> i64 {
        Local.from_local_datetime(&at(s)).earliest().unwrap().timestamp_millis()
    }
    fn note(s: &Store, title: &str, body: &str) {
        s.create(NoteInput { title: Some(title.into()), body: Some(body.into()), tags: None }).unwrap();
    }
    fn setup() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("cognotez.db"), None).unwrap();
        (dir, store)
    }
    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn creates_a_named_listed_backup_that_passes_the_integrity_check() {
        let (dir, store) = setup();
        note(&store, "Hello", "");
        let info = create(&store, dir.path(), false, at("2026-03-01T10:00:00")).unwrap();
        assert_eq!((info.id.as_str(), info.auto), ("cognotez-20260301-100000", false));
        assert_eq!(info.created_at, local_ms("2026-03-01T10:00:00"));
        assert!(info.bytes > 0);
        assert_eq!(list(dir.path()), std::slice::from_ref(&info));
        check_backup(&file(dir.path(), &info.id)).unwrap();
        assert_eq!(names(&backups_dir(dir.path())), [format!("{}.db", info.id)]); // no temp or wal files left
    }

    #[test]
    fn keeps_the_newest_7_automatic_backups_and_never_prunes_manual_ones() {
        let (dir, store) = setup();
        create(&store, dir.path(), false, at("2026-03-01T10:00:00")).unwrap(); // manual, oldest
        for day in 2..=11 {
            create(&store, dir.path(), true, at(&format!("2026-03-{day:02}T08:00:00"))).unwrap();
        }
        create(&store, dir.path(), false, at("2026-03-12T09:00:00")).unwrap();
        let all = list(dir.path());
        let auto: Vec<_> = all.iter().filter(|b| b.auto).collect();
        assert_eq!(auto.len(), KEEP_AUTO);
        assert_eq!(auto[0].id, "cognotez-20260311-080000-auto");
        assert_eq!(auto.last().unwrap().id, "cognotez-20260305-080000-auto");
        assert_eq!(all.iter().filter(|b| !b.auto).count(), 2);
    }

    #[test]
    fn auto_if_due_backs_up_only_when_the_newest_automatic_one_is_over_24h_old() {
        let (dir, store) = setup();
        assert!(auto_if_due(&store, dir.path(), at("2026-03-01T10:00:00")).unwrap().is_some());
        assert!(auto_if_due(&store, dir.path(), at("2026-03-02T09:59:00")).unwrap().is_none());
        assert!(auto_if_due(&store, dir.path(), at("2026-03-02T10:00:01")).unwrap().is_some());
    }

    #[test]
    fn validates_ids_and_refuses_unknown_or_newer_backups() {
        let (dir, store) = setup();
        for bad in ["../x", "cognotez-1", "cognotez-20260301-100000.db", ""] {
            assert!(!is_backup_id(bad), "{bad}");
        }
        let e = |id: &str| request_restore(dir.path(), id).unwrap_err().to_string();
        assert!(e("../../etc/passwd").contains("invalid"));
        assert!(e("cognotez-20260301-100000").contains("not found"));
        let info = create(&store, dir.path(), false, at("2026-03-01T10:00:00")).unwrap();
        store.db.execute_batch("PRAGMA user_version = 99").unwrap();
        let newer = create(&store, dir.path(), true, at("2026-03-01T10:00:00")).unwrap();
        assert!(e(&newer.id).contains("newer"));
        store.db.execute_batch(&format!("PRAGMA user_version = {}", MIGRATIONS.len())).unwrap();
        request_restore(dir.path(), &info.id).unwrap();
        assert!(dir.path().join(MARKER).exists());
    }

    #[test]
    fn restore_marker_swaps_the_database_in_keeps_a_safety_copy_and_rebuilds_search() {
        let (dir, store) = setup();
        note(&store, "Keep me", "zebra stripes");
        let info = create(&store, dir.path(), false, at("2026-03-01T10:00:00")).unwrap();
        note(&store, "Made later", "giraffe neck");
        request_restore(dir.path(), &info.id).unwrap();
        drop(store);

        let out = apply_pending_restore(dir.path(), at("2026-03-01T11:00:00"));
        assert_eq!(out, RestoreOutcome { restored: true, error: None });
        assert!(!dir.path().join(MARKER).exists());
        let safety = backups_dir(dir.path()).join("pre-restore-20260301-110000.db");
        assert!(safety.exists());

        let again = Store::open(&dir.path().join("cognotez.db"), None).unwrap();
        let titles: Vec<_> = again.list(&ListFilter::All).unwrap().into_iter().map(|n| n.title).collect();
        assert_eq!(titles, ["Keep me"]);
        assert_eq!(again.search("zebra").unwrap().len(), 1);
        assert!(again.search("giraffe").unwrap().is_empty());

        // the safety copy still has the later note
        let safe = Store::open(&safety, None).unwrap();
        assert_eq!(safe.search("giraffe").unwrap().len(), 1);
    }

    #[test]
    fn a_bad_marker_is_removed_and_leaves_the_database_alone() {
        let (dir, store) = setup();
        note(&store, "Still here", "");
        drop(store);
        fs::write(dir.path().join(MARKER), r#"{"id":"../../evil"}"#).unwrap();
        let r = apply_pending_restore(dir.path(), at("2026-03-01T11:00:00"));
        assert!(!r.restored);
        assert!(r.error.unwrap().contains("invalid"));
        assert!(!dir.path().join(MARKER).exists());
        let again = Store::open(&dir.path().join("cognotez.db"), None).unwrap();
        assert_eq!(again.list(&ListFilter::All).unwrap().len(), 1);
        // nothing pending: a no-op
        assert_eq!(apply_pending_restore(dir.path(), at("2026-03-01T11:00:00")), RestoreOutcome { restored: false, error: None });
    }
}
