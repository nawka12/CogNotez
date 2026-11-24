//! In-memory note keys, ported from desktop-v5/src/main/crypto/keycache.ts. Nothing here is ever persisted.
//!
//! There are no timers: the clock is passed in (`now`, any monotonic milliseconds) and the UI calls `sweep` on its own
//! timer. An expired key is never handed out, even before a sweep drops it.
use std::collections::BTreeMap;
use zeroize::Zeroizing;

pub const IDLE_MS: i64 = 5 * 60_000;

pub struct KeyEntry {
    pub key: Zeroizing<[u8; 32]>,
    pub salt: Vec<u8>,
    pub iter: u32,
    deadline: i64,
}

pub struct KeyCache {
    map: BTreeMap<String, KeyEntry>,
    idle_ms: i64,
}

impl Default for KeyCache {
    fn default() -> Self {
        Self::new(IDLE_MS)
    }
}

impl KeyCache {
    pub fn new(idle_ms: i64) -> Self {
        KeyCache { map: BTreeMap::new(), idle_ms }
    }

    /// Takes ownership of `key` (zeroed when the entry goes away). Restarts the idle clock.
    pub fn set(&mut self, id: &str, key: [u8; 32], salt: Vec<u8>, iter: u32, now: i64) {
        self.map
            .insert(id.to_string(), KeyEntry { key: Zeroizing::new(key), salt, iter, deadline: now + self.idle_ms });
    }

    /// Looking a key up counts as activity: it restarts the idle clock. `None` if absent or already expired.
    pub fn get(&mut self, id: &str, now: i64) -> Option<&KeyEntry> {
        let idle = self.idle_ms;
        let e = self.map.get_mut(id).filter(|e| now < e.deadline)?;
        e.deadline = now + idle;
        Some(e)
    }

    pub fn has(&self, id: &str, now: i64) -> bool {
        self.map.get(id).is_some_and(|e| now < e.deadline)
    }

    /// Drops a key without reporting it (the caller changed the note itself).
    pub fn forget(&mut self, id: &str) -> bool {
        self.map.remove(id).is_some()
    }

    /// Drops the keys; returns the ids that actually had one.
    pub fn lock<S: AsRef<str>>(&mut self, ids: &[S]) -> Vec<String> {
        ids.iter().map(AsRef::as_ref).filter(|id| self.forget(id)).map(String::from).collect()
    }

    pub fn lock_all(&mut self) -> Vec<String> {
        std::mem::take(&mut self.map).into_keys().collect()
    }

    /// Drops every key whose idle time is up; returns their ids.
    pub fn sweep(&mut self, now: i64) -> Vec<String> {
        let dead: Vec<String> = self.map.iter().filter(|(_, e)| now >= e.deadline).map(|(k, _)| k.clone()).collect();
        self.lock(&dead)
    }
}
