//! Lock / unlock operations, ported from desktop-v5/src/main/crypto/locks.ts, as methods on `Store`.
//! Passwords and keys exist only inside these functions and the key cache.
//! Key derivation (600k PBKDF2 rounds, a fraction of a second) runs on the calling thread: the UI must call
//! `unlock` and `set_password` from a worker, not from its render path.
use super::notecrypto::{Opened, V5_ITER, derive_key, new_salt, open_v5, open_with_password, seal_v5};
use crate::db::tx;
use crate::guards;
use crate::model::Note;
use crate::store::Store;
use anyhow::{Result, anyhow, bail};
use regex::{Captures, Regex};
use rusqlite::params;
use std::collections::BTreeSet;
use std::sync::LazyLock;
use zeroize::Zeroizing;

pub const PASSWORD_MIN: usize = 8;
pub const PASSWORD_MAX: usize = 1024;

const MEDIA_EXT: &str = "png|jpe?g|gif|webp|avif|svg|bmp|mp4|m4v|webm|mov|mp3|ogg|wav|m4a|pdf";

struct Row {
    body: String,
    locked: bool,
    cipher: Option<Vec<u8>>,
    format: Option<String>,
    conflict_of: Option<String>,
}

impl Row {
    /// AAD candidates: a sync conflicted copy may still carry its original note's AAD.
    fn aad_ids<'a>(&'a self, id: &'a str) -> Vec<&'a str> {
        std::iter::once(id).chain(self.conflict_of.as_deref()).collect()
    }

    fn cipher(&self) -> Result<&[u8]> {
        self.cipher.as_deref().ok_or_else(|| anyhow!("note has no ciphertext"))
    }
}

/// JS `.length` counts UTF-16 units.
fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn check_new(pw: &str) -> Result<()> {
    if !(PASSWORD_MIN..=PASSWORD_MAX).contains(&js_len(pw)) {
        bail!("password must be {PASSWORD_MIN} to {PASSWORD_MAX} characters");
    }
    Ok(())
}

/// Only shape and size (v5's guards.password); the minimum for NEW passwords is `check_new`.
fn check_given(pw: &str) -> Result<()> {
    if !(1..=PASSWORD_MAX).contains(&js_len(pw)) {
        bail!("password must be 1 to {PASSWORD_MAX} characters");
    }
    Ok(())
}

fn is_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The password work of `unlock`: `Send`, so `run` can go to a worker thread. Built by `Store::unlock_job`.
pub struct UnlockJob {
    id: String,
    cipher: Vec<u8>,
    format: Option<String>,
    aad: Vec<String>,
    password: Zeroizing<String>,
}

/// Result of `UnlockJob::run`; hand it to `Store::unlock_finish`. Holds keys, so no Debug.
pub struct Unlocked {
    id: String,
    opened: Opened,
    cipher: Vec<u8>,
    /// v4 notes only: the v5 key and salt that the upgrade seals with.
    v5: Option<(Zeroizing<[u8; 32]>, [u8; 16])>,
}

impl UnlockJob {
    /// All key derivation of `unlock` happens here.
    pub fn run(self) -> Result<Unlocked> {
        let ids: Vec<&str> = self.aad.iter().map(String::as_str).collect();
        let opened = open_with_password(&self.cipher, self.format.as_deref(), &ids, &self.password)?;
        let v5 = (self.format.as_deref() != Some("v5")).then(|| {
            let salt = new_salt();
            (Zeroizing::new(derive_key(&self.password, &salt, V5_ITER)), salt)
        });
        Ok(Unlocked { id: self.id, opened, cipher: self.cipher, v5 })
    }
}

/// The KDF of `set_password`: `Send`, so `run` can go to a worker thread. Built by `Store::password_job`.
pub struct PasswordJob {
    id: String,
    password: Zeroizing<String>,
    salt: [u8; 16],
}

/// Result of `PasswordJob::run`; hand it to `Store::set_password_finish`. Holds a key, so no Debug.
pub struct NewKey {
    id: String,
    key: Zeroizing<[u8; 32]>,
    salt: [u8; 16],
}

impl PasswordJob {
    /// All key derivation of `set_password` happens here.
    pub fn run(self) -> NewKey {
        let key = Zeroizing::new(derive_key(&self.password, &self.salt, V5_ITER));
        NewKey { id: self.id, key, salt: self.salt }
    }
}

impl Store {
    fn lock_row(&self, id: &str) -> Result<Row> {
        use rusqlite::OptionalExtension;
        self.db
            .query_row("SELECT body, locked, cipher, cipher_format, conflict_of FROM notes WHERE id = ?", [id], |r| {
                Ok(Row {
                    body: r.get(0)?,
                    locked: r.get::<_, i64>(1)? != 0,
                    cipher: r.get(2)?,
                    format: r.get(3)?,
                    conflict_of: r.get(4)?,
                })
            })
            .optional()?
            .ok_or_else(|| anyhow!("note not found"))
    }

    /// Plaintext of a locked v5 note using the cached key; fails with 'note is locked' without one.
    fn plain_of(&self, id: &str, r: &Row) -> Result<String> {
        let now = self.key_now();
        let mut keys = self.keys.borrow_mut();
        match (keys.get(id, now), r.format.as_deref()) {
            (Some(k), Some("v5")) => open_v5(r.cipher()?, &r.aad_ids(id), &k.key),
            _ => bail!("note is locked"),
        }
    }

    /// v4 bodies point at v4 media ids; the importer left `import.v4_media_map` (id -> sha256) for this moment.
    fn map_media(&self, body: &str) -> Result<(String, BTreeSet<String>)> {
        static MEDIA: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(&format!(r"(?i)cognotez-media://([A-Za-z0-9_-]+(?:\.(?:{MEDIA_EXT}))?)")).unwrap()
        });
        static EXT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.[A-Za-z0-9]+$").unwrap());
        let map = self.setting_get("import.v4_media_map")?;
        let find = |k: &str| {
            map.as_ref().and_then(|m| m.get(k)).and_then(|h| h.as_str()).filter(|h| is_hash(h)).map(String::from)
        };
        let mut hashes = BTreeSet::new();
        let out = MEDIA.replace_all(body, |c: &Captures| {
            let r = &c[1];
            if is_hash(r) {
                return c[0].to_string();
            }
            match find(r).or_else(|| find(&EXT.replace(r, ""))) {
                Some(h) => {
                    let s = format!("cognotez-media://{h}");
                    hashes.insert(h);
                    s
                }
                None => c[0].to_string(),
            }
        });
        Ok((out.into_owned(), hashes))
    }

    /// The checks of `unlock` without its key derivation. Run `UnlockJob::run` on any thread, then `unlock_finish`.
    pub fn unlock_job(&self, id: &str, password: &str) -> Result<UnlockJob> {
        guards::id(id)?;
        check_given(password)?;
        let r = self.lock_row(id)?;
        if !r.locked {
            bail!("note is not locked");
        }
        Ok(UnlockJob {
            id: id.into(),
            cipher: r.cipher()?.to_vec(),
            format: r.format.clone(),
            aad: r.aad_ids(id).into_iter().map(String::from).collect(),
            password: Zeroizing::new(password.to_owned()),
        })
    }

    /// The store part of `unlock`: caches the key (v5), or upgrades a v4 note to v5 in one transaction.
    /// A v4 note is converted right away (same password, new salt), so v4's ciphertext format is never written back.
    pub fn unlock_finish(&self, u: Unlocked) -> Result<Note> {
        let Unlocked { id, opened, cipher, v5 } = u;
        let Some((key, salt)) = v5 else {
            self.keys.borrow_mut().set(&id, *opened.key, opened.salt.clone(), opened.iter, self.key_now());
            return self.get(&id);
        };
        let (body, hashes) = self.map_media(&opened.text)?;
        tx(&self.db, || {
            let cur = self.lock_row(&id)?;
            if !cur.locked || cur.format.as_deref() != Some("v4") || cur.cipher.as_deref() != Some(&cipher[..]) {
                bail!("note changed");
            }
            self.db.execute(
                "UPDATE notes SET cipher = ?, cipher_format = 'v5', rev = ? WHERE id = ?",
                params![seal_v5(&id, &body, &key, &salt, V5_ITER)?, self.rev(), id],
            )?;
            for h in &hashes {
                self.db.execute(
                    "INSERT OR IGNORE INTO note_media(note_id, hash) SELECT ?, hash FROM media WHERE hash = ?",
                    [&id, h],
                )?;
            }
            Ok(())
        })?;
        self.keys.borrow_mut().set(&id, *key, salt.to_vec(), V5_ITER, self.key_now());
        self.get(&id)
    }

    /// Decrypts and keeps the key in memory. Blocking: the UI should use `unlock_job` + `run` on a worker instead.
    pub fn unlock(&self, id: &str, password: &str) -> Result<Note> {
        let job = self.unlock_job(id, password)?;
        self.unlock_finish(job.run()?)
    }

    /// Drops the note's key (the listener hears about it).
    pub fn lock(&self, id: &str) {
        self.lock_ids(&[id]);
    }

    /// Drops every key; returns the ids that were unlocked.
    pub fn lock_all(&self) -> Vec<String> {
        let ids = self.keys.borrow_mut().lock_all();
        self.announce(ids)
    }

    /// Drops the keys whose idle time is up; returns the ids that auto-locked. Call it on a timer.
    pub fn sweep_locks(&self) -> Vec<String> {
        let ids = self.keys.borrow_mut().sweep(self.key_now());
        self.announce(ids)
    }

    /// The checks of `set_password` without its key derivation. Run `PasswordJob::run` on any thread, then `set_password_finish`.
    pub fn password_job(&self, id: &str, password: &str) -> Result<PasswordJob> {
        guards::id(id)?;
        check_new(password)?;
        let first = self.lock_row(id)?;
        if first.locked && !self.keys.borrow().has(id, self.key_now()) {
            bail!("note is locked");
        }
        Ok(PasswordJob { id: id.into(), password: Zeroizing::new(password.to_owned()), salt: new_salt() })
    }

    /// The store part of `set_password`: rewrites the note under the new key and caches it.
    pub fn set_password_finish(&self, k: NewKey) -> Result<()> {
        let NewKey { id, key, salt } = k;
        let was_plain = tx(&self.db, || {
            let r = self.lock_row(&id)?; // re-read: the body may have been saved while the KDF ran
            let plain = if r.locked { self.plain_of(&id, &r)? } else { r.body.clone() };
            self.db.execute(
                "UPDATE notes SET locked = 1, body = '', cipher = ?, cipher_format = 'v5', rev = ? WHERE id = ?",
                params![seal_v5(&id, &plain, &key, &salt, V5_ITER)?, self.rev(), id],
            )?;
            // FTS5 'delete' only marks old terms; merging every segment is what actually drops the old words.
            if !r.locked {
                self.db.execute("INSERT INTO notes_fts(notes_fts) VALUES('optimize')", [])?;
            }
            Ok(!r.locked)
        })?;
        self.keys.borrow_mut().set(&id, *key, salt.to_vec(), V5_ITER, self.key_now());
        // Push the rewritten pages into the main file and empty the WAL, so no plaintext copy lingers there.
        if was_plain {
            self.db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        }
        Ok(())
    }

    /// Locks a plain note, or changes the password of an unlocked one (new salt either way).
    pub fn set_password(&self, id: &str, password: &str) -> Result<()> {
        let job = self.password_job(id, password)?;
        self.set_password_finish(job.run())
    }

    /// Permanent. The note must be unlocked.
    pub fn remove_lock(&self, id: &str) -> Result<Note> {
        guards::id(id)?;
        tx(&self.db, || {
            let r = self.lock_row(id)?;
            if !r.locked {
                bail!("note is not locked");
            }
            let plain = self.plain_of(id, &r)?;
            self.db.execute(
                "UPDATE notes SET locked = 0, body = ?, cipher = NULL, cipher_format = NULL, rev = ? WHERE id = ?",
                params![plain, self.rev(), id],
            )?;
            Ok(())
        })?;
        self.keys.borrow_mut().forget(id);
        self.get(id)
    }
}
