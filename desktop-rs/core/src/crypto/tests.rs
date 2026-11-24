//! Ported from desktop-v5/tests/locks.test.ts, plus known-answer vectors made by the TypeScript implementation
//! (`vectors.json`: sealV5 for v5, desktop/src/js/encryption.js for v4).
use super::keycache::{IDLE_MS, KeyCache};
use super::notecrypto::*;
use crate::model::{NoteInput, NotePatch};
use crate::store::Store;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

const PW: &str = "correct horse battery";
const ID: &str = "note-id-aaaa-0001";
const ID2: &str = "note-id-bbbb-0002";
const HASH: &str = "abababababababababababababababababababababababababababababababab";

fn mem() -> Store {
    let t = AtomicI64::new(1_768_478_400_000);
    Store::open_in_memory_with_clock(Box::new(move || t.fetch_add(1000, SeqCst) + 1000)).unwrap()
}

/// Same as desktop/src/js/encryption.js encryptData(), written from its source. `iter: None` omits the field.
fn v4_envelope(content: &str, password: &str, iter: u32, omit_iter: bool) -> Vec<u8> {
    let (iv, salt): ([u8; 12], [u8; 16]) = (rand::random(), rand::random());
    let key = derive_key(password, &salt, iter);
    let mut ct = Aes256Gcm::new_from_slice(&key)
        .unwrap()
        .encrypt(Nonce::from_slice(&iv), json!({ "content": content }).to_string().as_bytes())
        .unwrap();
    let tag = ct.split_off(ct.len() - 16);
    let mut env = json!({ "v": 1, "alg": "AES-256-GCM", "kdf": "PBKDF2-SHA256", "iter": iter,
        "salt": B64.encode(salt), "iv": B64.encode(iv), "ct": B64.encode(ct), "tag": B64.encode(tag) });
    if omit_iter {
        env.as_object_mut().unwrap().remove("iter");
    }
    env.to_string().into_bytes()
}

fn add_v4(s: &Store, id: &str, cipher: &[u8]) {
    add_note(s, id, cipher, "v4");
}

fn add_note(s: &Store, id: &str, cipher: &[u8], format: &str) {
    s.db.execute("INSERT OR IGNORE INTO media(hash, mime, bytes, created_at) VALUES (?, 'image/png', 3, 1)", [HASH])
        .unwrap();
    s.db.execute(
        "INSERT INTO notes(id, title, body, created_at, updated_at, locked, cipher, cipher_format, rev) VALUES (?, 'Secret', '', 1, 1, 1, ?, ?, ?)",
        rusqlite::params![id, cipher, format, s.rev()],
    )
    .unwrap();
}

struct Row {
    body: String,
    locked: i64,
    cipher: Option<Vec<u8>>,
    format: Option<String>,
}
fn row(s: &Store, id: &str) -> Row {
    s.db.query_row("SELECT body, locked, cipher, cipher_format FROM notes WHERE id = ?", [id], |r| {
        Ok(Row { body: r.get(0)?, locked: r.get(1)?, cipher: r.get(2)?, format: r.get(3)? })
    })
    .unwrap()
}
fn rev_of(s: &Store, id: &str) -> String {
    s.db.query_row("SELECT rev FROM notes WHERE id = ?", [id], |r| r.get(0)).unwrap()
}
fn env_json(s: &Store, id: &str) -> Value {
    serde_json::from_slice(&row(s, id).cipher.unwrap()).unwrap()
}
fn new_note(s: &Store, body: &str) -> String {
    s.create(NoteInput { body: Some(body.into()), ..Default::default() }).unwrap().id
}
fn err(r: anyhow::Result<impl std::fmt::Debug>) -> String {
    r.unwrap_err().to_string()
}
fn body_patch(id: &str, body: &str) -> NotePatch {
    NotePatch { id: id.into(), body: Some(body.into()), ..Default::default() }
}
fn ids(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

// ---- known-answer vectors (made by the TypeScript code) ---------------------------------------

fn vectors() -> Vec<Value> {
    serde_json::from_str(include_str!("vectors.json")).unwrap()
}

#[test]
fn opens_every_cipher_the_typescript_code_made() {
    let all = vectors();
    assert_eq!(all.len(), 6);
    for v in &all {
        let name = v["name"].as_str().unwrap();
        let cipher = B64.decode(v["cipherB64"].as_str().unwrap()).unwrap();
        let ids: Vec<&str> = v["ids"].as_array().unwrap().iter().map(|i| i.as_str().unwrap()).collect();
        let format = v["format"].as_str().unwrap();
        let pw = v["password"].as_str().unwrap();
        let opened = open_with_password(&cipher, Some(format), &ids, pw).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(opened.text, v["plaintext"].as_str().unwrap(), "{name}");
        if format == "v5" {
            // and again with the already derived key, the way get() does
            assert_eq!(open_v5(&cipher, &ids, &opened.key).unwrap(), opened.text, "{name}");
        }
        assert_eq!(err(open_with_password(&cipher, Some(format), &ids, "not the password")), WRONG_PASSWORD, "{name}");
    }
}

#[test]
fn a_ciphertext_sealed_under_another_id_only_opens_through_the_conflict_id_list() {
    let all = vectors();
    let v = all.iter().find(|v| v["name"] == "v5-conflict-aad").unwrap();
    let cipher = B64.decode(v["cipherB64"].as_str().unwrap()).unwrap();
    let pw = v["password"].as_str().unwrap();
    assert_eq!(err(open_with_password(&cipher, Some("v5"), &["copy-id-cccc-0003"], pw)), WRONG_PASSWORD);
    let o = open_with_password(&cipher, Some("v5"), &["copy-id-cccc-0003", "orig-id-dddd-0004"], pw).unwrap();
    assert_eq!(o.text, "sealed under the original id");
}

#[test]
fn a_locked_note_made_by_typescript_unlocks_in_the_store() {
    let s = mem();
    for (name, id) in [("v5-600k", ID), ("v5-100k", ID2)] {
        let v = vectors().into_iter().find(|v| v["name"] == name).unwrap();
        add_note(&s, id, &B64.decode(v["cipherB64"].as_str().unwrap()).unwrap(), "v5");
        let n = s.unlock(id, v["password"].as_str().unwrap()).unwrap();
        assert_eq!((n.unlocked, n.body.as_str()), (Some(true), v["plaintext"].as_str().unwrap()), "{name}");
    }
    // a TypeScript v4 note is upgraded on first unlock, with the media ref left alone (no map)
    let v = vectors().into_iter().find(|v| v["name"] == "v4-default-iter").unwrap();
    add_v4(&s, "note-id-eeee-0005", &B64.decode(v["cipherB64"].as_str().unwrap()).unwrap());
    let n = s.unlock("note-id-eeee-0005", PW).unwrap();
    assert_eq!(n.body, v["plaintext"].as_str().unwrap());
    assert_eq!(row(&s, "note-id-eeee-0005").format.as_deref(), Some("v5"));
}

/// Writes Rust-sealed ciphers for the TypeScript side to open (set COGNOTEZ_RUST_VECTORS_OUT to a file path).
#[test]
fn dump_rust_sealed_ciphers_for_typescript() {
    let Ok(path) = std::env::var("COGNOTEZ_RUST_VECTORS_OUT") else { return };
    let salt = new_salt();
    let key = derive_key(PW, &salt, V5_ITER);
    let body = "Rust says héllo ✓ 日本語 😀\n\"q\" \\";
    let direct = seal_v5(ID, body, &key, &salt, V5_ITER).unwrap();
    let s = mem();
    let id = new_note(&s, "from the store");
    s.set_password(&id, PW).unwrap();
    s.save(body_patch(&id, body)).unwrap();
    let list = json!([
        { "name": "seal_v5", "id": ID, "password": PW, "plaintext": body, "cipherB64": B64.encode(&direct) },
        { "name": "store", "id": id, "password": PW, "plaintext": body, "cipherB64": B64.encode(row(&s, &id).cipher.unwrap()) },
    ]);
    std::fs::write(path, list.to_string()).unwrap();
}

// ---- v4 compatibility -------------------------------------------------------------------------

#[test]
fn opens_an_envelope_built_the_way_encryption_js_builds_it() {
    let o = open_with_password(&v4_envelope("hello v4 ✓", PW, 210_000, false), Some("v4"), &[ID], PW).unwrap();
    assert_eq!(o.text, "hello v4 ✓");
    assert_eq!(o.key.len(), 32);
}

#[test]
fn defaults_a_missing_iter_to_210000_like_v4_does() {
    let env = v4_envelope("x", PW, 210_000, true);
    assert_eq!(parse_envelope(&env, Some("v4")).unwrap().iter, 210_000);
    assert_eq!(open_with_password(&env, Some("v4"), &[ID], PW).unwrap().text, "x");
}

#[test]
fn a_wrong_password_and_a_damaged_envelope_both_say_only_wrong_password() {
    let env = v4_envelope("x", PW, 10_000, false);
    assert_eq!(err(open_with_password(&env, Some("v4"), &[ID], "nope nope nope")), "wrong password");
    assert_eq!(err(open_with_password(b"not json", Some("v4"), &[ID], PW)), "wrong password");
    let mut t: Value = serde_json::from_slice(&env).unwrap();
    t["ct"] = json!(B64.encode("tampered"));
    assert_eq!(err(open_with_password(t.to_string().as_bytes(), Some("v4"), &[ID], PW)), "wrong password");
    let e = open_with_password(&env, Some("v4"), &[ID], "nope nope nope").err().unwrap();
    assert!(e.downcast_ref::<WrongPassword>().is_some());
}

#[test]
fn parse_envelope_rejects_wrong_shapes_and_unknown_formats() {
    let env = v4_envelope("x", PW, 10_000, false);
    assert!(parse_envelope(&env, None).is_err());
    assert!(parse_envelope(&env, Some("v5")).is_err()); // a v4 envelope is not a v5 one
    for (k, v) in [("iv", B64.encode([0u8; 11])), ("tag", B64.encode([0u8; 15])), ("salt", B64.encode([0u8; 7]))] {
        let mut t: Value = serde_json::from_slice(&env).unwrap();
        t[k] = json!(v);
        assert!(parse_envelope(t.to_string().as_bytes(), Some("v4")).is_err(), "{k}");
    }
    let mut t: Value = serde_json::from_slice(&env).unwrap();
    t["ct"] = json!(5);
    assert!(parse_envelope(t.to_string().as_bytes(), Some("v4")).is_err());
    assert!(parse_envelope(b"[1]", Some("v4")).is_err());
    assert!(parse_envelope(b"null", Some("v4")).is_err());
}

#[test]
fn base64_is_read_as_leniently_as_node_does() {
    let env = v4_envelope("x", PW, 10_000, false);
    let mut t: Value = serde_json::from_slice(&env).unwrap();
    let want = parse_envelope(&env, Some("v4")).unwrap();
    let url_nopad =
        |s: &Value| json!(s.as_str().unwrap().replace('+', "-").replace('/', "_").trim_end_matches('=').to_string());
    for k in ["salt", "iv", "ct", "tag"] {
        t[k] = url_nopad(&t[k]);
    }
    assert_eq!(parse_envelope(t.to_string().as_bytes(), Some("v4")).unwrap(), want);
}

// ---- v5 format --------------------------------------------------------------------------------

#[test]
fn round_trips_through_set_password_lock_unlock() {
    let s = mem();
    let id = new_note(&s, "plain text body");
    s.set_password(&id, PW).unwrap();
    let n = s.get(&id).unwrap();
    assert_eq!((n.locked, n.unlocked, n.body.as_str()), (true, Some(true), "plain text body"));
    s.lock(&id);
    let n = s.get(&id).unwrap();
    assert_eq!((n.locked, n.unlocked, n.body.as_str()), (true, Some(false), ""));
    let back = s.unlock(&id, PW).unwrap();
    assert_eq!((back.locked, back.unlocked, back.body.as_str()), (true, Some(true), "plain text body"));
    assert_eq!(row(&s, &id).format.as_deref(), Some("v5"));
    let env = env_json(&s, &id);
    assert_eq!((&env["v"], &env["kdf"], &env["iter"]), (&json!(5), &json!("pbkdf2-sha256"), &json!(600_000)));
    assert_eq!(B64.decode(env["salt"].as_str().unwrap()).unwrap().len(), 16);
    assert_eq!(B64.decode(env["iv"].as_str().unwrap()).unwrap().len(), 12);
    assert_eq!(B64.decode(env["tag"].as_str().unwrap()).unwrap().len(), 16);
}

#[test]
fn a_wrong_password_fails_and_leaves_the_note_sealed() {
    let s = mem();
    let id = new_note(&s, "b");
    s.set_password(&id, PW).unwrap();
    s.lock(&id);
    assert_eq!(err(s.unlock(&id, "a different one")), "wrong password");
    assert_eq!(s.get(&id).unwrap().unlocked, Some(false));
}

#[test]
fn binds_the_ciphertext_to_the_note_id_aad() {
    let s = mem();
    let (a, b) = (new_note(&s, "secret of A"), new_note(&s, "secret of B"));
    s.set_password(&a, PW).unwrap();
    s.set_password(&b, PW).unwrap();
    let ca = row(&s, &a).cipher.unwrap();
    s.lock(&a);
    s.lock(&b);
    s.db.execute("UPDATE notes SET cipher = ? WHERE id = ?", rusqlite::params![ca, b]).unwrap(); // A's ciphertext into B
    assert_eq!(err(s.unlock(&b, PW)), "wrong password");
}

#[test]
fn with_the_same_key_and_salt_only_the_id_differs() {
    let key: [u8; 32] = rand::random();
    let cipher = seal_v5(ID, "for A only", &key, &rand::random::<[u8; 16]>(), V5_ITER).unwrap();
    assert_eq!(open_v5(&cipher, &[ID], &key).unwrap(), "for A only");
    assert_eq!(err(open_v5(&cipher, &[ID2], &key)), "wrong password");
}

#[test]
fn uses_a_fresh_iv_for_every_save() {
    let s = mem();
    let id = new_note(&s, "one");
    s.set_password(&id, PW).unwrap();
    let a = env_json(&s, &id)["iv"].clone();
    s.save(body_patch(&id, "two")).unwrap();
    assert_ne!(env_json(&s, &id)["iv"], a);
    assert_eq!(s.get(&id).unwrap().body, "two");
}

#[test]
fn changing_the_password_re_keys_with_a_new_salt() {
    let s = mem();
    let id = new_note(&s, "keep me");
    s.set_password(&id, PW).unwrap();
    let before = env_json(&s, &id)["salt"].clone();
    s.set_password(&id, "a brand new password").unwrap();
    assert_ne!(env_json(&s, &id)["salt"], before);
    s.lock(&id);
    assert_eq!(err(s.unlock(&id, PW)), "wrong password");
    assert_eq!(s.unlock(&id, "a brand new password").unwrap().body, "keep me");
}

#[test]
fn enforces_the_password_rules_and_refuses_to_re_key_a_sealed_note() {
    let s = mem();
    let id = new_note(&s, "b");
    assert!(err(s.set_password(&id, "short")).contains("8 to 1024"));
    assert!(err(s.set_password(&id, &"x".repeat(1025))).contains("8 to 1024"));
    assert!(err(s.set_password(&id, "日本語日本語")).contains("8 to 1024")); // 6 characters, even though 18 bytes
    s.set_password(&id, PW).unwrap();
    s.lock(&id);
    assert_eq!(err(s.set_password(&id, "another password")), "note is locked");
    assert_eq!(err(s.remove_lock(&id)), "note is locked");
    assert!(err(s.unlock(&id, "")).contains("1 to 1024"));
    assert_eq!(err(s.unlock("no-such-note-id", PW)), "note not found");
    let plain = new_note(&s, "p");
    assert_eq!(err(s.unlock(&plain, PW)), "note is not locked");
    assert_eq!(err(s.remove_lock(&plain)), "note is not locked");
}

// ---- iteration clamps -------------------------------------------------------------------------

#[test]
fn clamps_iter_from_a_crafted_envelope_to_the_allowed_range() {
    let base: Value = serde_json::from_slice(&v4_envelope("x", PW, 10_000, false)).unwrap();
    let v4 = |iter: Value| {
        let mut e = base.clone();
        e["iter"] = iter;
        parse_envelope(e.to_string().as_bytes(), Some("v4")).unwrap().iter
    };
    assert_eq!(v4(json!(4_000_000_000u64)), 2_000_000);
    assert_eq!(v4(json!(1)), 10_000);
    assert_eq!(v4(json!("junk")), 210_000);
    assert_eq!(v4(json!(0)), 210_000);
    assert_eq!(v4(json!("0")), 10_000); // JS: only a number 0 means "default"
    assert_eq!(v4(json!("50000")), 50_000);
    assert_eq!(v4(json!(25_000.9)), 25_000);

    let sealed = seal_v5(ID, "x", &rand::random(), &rand::random::<[u8; 16]>(), V5_ITER).unwrap();
    let base: Value = serde_json::from_slice(&sealed).unwrap();
    let v5 = |iter: Value| {
        let mut e = base.clone();
        e["iter"] = iter;
        parse_envelope(e.to_string().as_bytes(), Some("v5")).unwrap().iter
    };
    assert_eq!(v5(json!(9e15)), 2_000_000);
    assert_eq!(v5(json!(5)), 100_000);
    assert_eq!(v5(json!("junk")), V5_ITER);
    let mut e = base.clone();
    e.as_object_mut().unwrap().remove("iter");
    assert_eq!(parse_envelope(e.to_string().as_bytes(), Some("v5")).unwrap().iter, V5_ITER);
}

#[test]
fn a_huge_iter_does_not_hang_the_unlock() {
    let mut env: Value = serde_json::from_slice(&v4_envelope("x", PW, 10_000, false)).unwrap();
    env["iter"] = json!(1u64 << 40);
    let t0 = std::time::Instant::now();
    assert_eq!(err(open_with_password(env.to_string().as_bytes(), Some("v4"), &[ID], PW)), "wrong password");
    assert!(t0.elapsed().as_secs() < 60); // clamped to 2M rounds, not 2^40
}

// ---- key cache --------------------------------------------------------------------------------

#[test]
fn key_cache_idles_out_after_5_minutes_and_activity_restarts_the_clock() {
    let mut keys = KeyCache::default();
    keys.set("n1", [7; 32], vec![0; 16], 600_000, 0);
    assert!(keys.has("n1", IDLE_MS - 1));
    assert!(keys.sweep(IDLE_MS - 1).is_empty());
    assert!(keys.get("n1", IDLE_MS - 1).is_some()); // activity
    assert!(keys.sweep(2 * IDLE_MS - 2).is_empty());
    assert!(keys.has("n1", 2 * IDLE_MS - 2));
    assert!(!keys.has("n1", 2 * IDLE_MS - 1)); // expired keys are never handed out, even before the sweep
    assert!(keys.get("n1", 2 * IDLE_MS - 1).is_none());
    assert_eq!(keys.sweep(2 * IDLE_MS - 1), ["n1"]);
    assert!(keys.sweep(2 * IDLE_MS).is_empty());
}

#[test]
fn key_cache_lock_lock_all_and_forget_report_only_what_they_dropped() {
    let mut keys = KeyCache::default();
    keys.set("a", [1; 32], vec![], 1, 0);
    keys.set("a", [2; 32], vec![], 1, 0); // replaces
    keys.set("b", [3; 32], vec![], 1, 0);
    assert_eq!(&*keys.get("a", 0).unwrap().key, &[2; 32]);
    assert_eq!(keys.lock(&["a", "zzz"]), ["a"]);
    assert!(keys.forget("b"));
    assert!(!keys.forget("b"));
    keys.set("c", [4; 32], vec![], 1, 0);
    keys.set("d", [5; 32], vec![], 1, 0);
    assert_eq!(keys.lock_all(), ["c", "d"]);
    assert!(keys.lock_all().is_empty());
}

#[test]
fn a_store_note_locks_itself_after_the_idle_timeout_and_the_listener_hears_about_it() {
    let mut s = mem();
    let clock = Arc::new(AtomicI64::new(0));
    let c = clock.clone();
    s.set_key_clock(Box::new(move || c.load(SeqCst)));
    let seen = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let sc = seen.clone();
    s.on_locks_changed(move |ids| sc.lock().unwrap().push(ids.to_vec()));
    let id = new_note(&s, "idle body");
    s.set_password(&id, PW).unwrap();
    clock.store(IDLE_MS - 1000, SeqCst);
    s.get(&id).unwrap(); // activity
    clock.store(2 * IDLE_MS - 2000, SeqCst);
    assert!(s.sweep_locks().is_empty());
    assert_eq!(s.get(&id).unwrap().unlocked, Some(true)); // restarts the clock again
    clock.store(3 * IDLE_MS - 2000, SeqCst);
    assert_eq!(s.sweep_locks(), std::slice::from_ref(&id));
    assert_eq!(*seen.lock().unwrap(), vec![vec![id.clone()]]);
    let n = s.get(&id).unwrap();
    assert_eq!((n.unlocked, n.body.as_str()), (Some(false), ""));
    assert!(s.sweep_locks().is_empty());
}

#[test]
fn an_expired_key_is_not_used_even_if_nobody_swept() {
    let mut s = mem();
    let clock = Arc::new(AtomicI64::new(0));
    let c = clock.clone();
    s.set_key_clock(Box::new(move || c.load(SeqCst)));
    let id = new_note(&s, "b");
    s.set_password(&id, PW).unwrap();
    clock.store(IDLE_MS, SeqCst);
    assert_eq!(s.get(&id).unwrap().unlocked, Some(false));
    assert_eq!(err(s.save(body_patch(&id, "x"))), "note is locked");
    assert_eq!(err(s.set_password(&id, "another password")), "note is locked");
}

#[test]
fn saving_a_locked_note_counts_as_activity() {
    let mut s = mem();
    let clock = Arc::new(AtomicI64::new(0));
    let c = clock.clone();
    s.set_key_clock(Box::new(move || c.load(SeqCst)));
    let id = new_note(&s, "b");
    s.set_password(&id, PW).unwrap();
    clock.store(IDLE_MS - 1, SeqCst);
    s.save(NotePatch { id: id.clone(), title: Some("t".into()), ..Default::default() }).unwrap();
    clock.store(2 * IDLE_MS - 2, SeqCst);
    assert_eq!(s.get(&id).unwrap().unlocked, Some(true));
}

#[test]
fn lock_all_drops_every_key_and_lists_the_ids() {
    let s = mem();
    let (a, b, c) = (new_note(&s, "a"), new_note(&s, "b"), new_note(&s, "c"));
    s.set_password(&a, PW).unwrap();
    s.set_password(&b, PW).unwrap();
    let mut want = vec![a.clone(), b.clone()];
    want.sort();
    assert_eq!(s.lock_all(), want);
    assert!(s.lock_all().is_empty());
    assert_eq!(s.get(&a).unwrap().unlocked, Some(false));
    assert_eq!(s.get(&c).unwrap().unlocked, None);
}

#[test]
fn delete_forever_forgets_the_key() {
    let s = mem();
    let id = new_note(&s, "b");
    s.set_password(&id, PW).unwrap();
    s.trash(&id).unwrap();
    s.delete_forever(&id).unwrap();
    assert!(!s.keys.borrow().has(&id, s.key_now()));
    assert!(s.lock_all().is_empty());
}

#[test]
fn a_cipher_that_no_longer_matches_the_key_locks_the_note() {
    let s = mem();
    let (a, b) = (new_note(&s, "a body"), new_note(&s, "b body"));
    s.set_password(&a, PW).unwrap();
    s.set_password(&b, "another password").unwrap();
    let cb = row(&s, &b).cipher.unwrap();
    let heard = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let h = heard.clone();
    s.on_locks_changed(move |i| h.lock().unwrap().push(i.to_vec()));
    // like a restored backup: the stored cipher is replaced by one from another note/key
    s.db.execute("UPDATE notes SET cipher = ? WHERE id = ?", rusqlite::params![cb, a]).unwrap();
    let n = s.get(&a).unwrap();
    assert_eq!((n.unlocked, n.body.as_str()), (Some(false), ""));
    assert_eq!(*heard.lock().unwrap(), vec![vec![a.clone()]]);
    assert!(!s.keys.borrow().has(&a, s.key_now()));
}

// ---- saving locked notes ----------------------------------------------------------------------

#[test]
fn a_body_save_without_a_key_fails_but_title_tags_and_pin_still_work() {
    let s = mem();
    let id = new_note(&s, "b");
    s.set_password(&id, PW).unwrap();
    s.lock(&id);
    assert_eq!(err(s.save(body_patch(&id, "x"))), "note is locked");
    let r = s
        .save(NotePatch {
            id: id.clone(),
            title: Some("New title".into()),
            tags: Some(vec!["t".into()]),
            pinned: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        (r.title.as_str(), r.tags, r.pinned, r.body.as_str(), r.unlocked),
        ("New title", ids(&["t"]), true, "", Some(false))
    );
}

#[test]
fn encrypts_a_body_save_with_the_cached_key_and_keeps_body_empty() {
    let s = mem();
    let id = new_note(&s, "first");
    s.set_password(&id, PW).unwrap();
    let r = s.save(body_patch(&id, "second draft")).unwrap();
    assert_eq!((r.body.as_str(), r.unlocked), ("second draft", Some(true)));
    assert_eq!(row(&s, &id).body, "");
    assert!(!String::from_utf8_lossy(&row(&s, &id).cipher.unwrap()).contains("second"));
}

#[test]
fn keep_both_on_a_locked_conflicted_copy_re_seals_under_its_own_id() {
    let s = mem();
    let orig = new_note(&s, "the original text");
    s.set_password(&orig, PW).unwrap();
    // what sync does: a conflicted copy gets the original's ciphertext (AAD = original id) and conflict_of
    let copy = new_note(&s, "");
    s.db.execute(
        "UPDATE notes SET locked = 1, cipher = ?, cipher_format = 'v5', conflict_of = ? WHERE id = ?",
        rusqlite::params![row(&s, &orig).cipher.unwrap(), orig, copy],
    )
    .unwrap();
    s.lock(&orig);
    let n = s.unlock(&copy, PW).unwrap();
    assert_eq!(
        (n.unlocked, n.body.as_str(), n.conflict_of.as_deref()),
        (Some(true), "the original text", Some(orig.as_str()))
    );

    // saving a body re-seals under the copy's own id
    s.save(body_patch(&copy, "edited copy")).unwrap();
    let key = s.keys.borrow_mut().get(&copy, s.key_now()).unwrap().key.clone();
    assert_eq!(open_v5(&row(&s, &copy).cipher.unwrap(), &[&copy], &key).unwrap(), "edited copy");
    assert_eq!(s.get(&copy).unwrap().body, "edited copy");

    // "Keep both" without a body change on a fresh copy: needs the key, then re-seals
    let copy2 = new_note(&s, "");
    s.db.execute(
        "UPDATE notes SET locked = 1, cipher = ?, cipher_format = 'v5', conflict_of = ? WHERE id = ?",
        rusqlite::params![
            seal_v5(&orig, "second copy", &key, &s.keys.borrow_mut().get(&copy, s.key_now()).unwrap().salt, 600_000)
                .unwrap(),
            orig,
            copy2
        ],
    )
    .unwrap();
    let keep = NotePatch { id: copy2.clone(), clear_conflict: true, ..Default::default() };
    assert_eq!(err(s.save(keep.clone())), "note is locked");
    assert_eq!(row(&s, &copy2).format.as_deref(), Some("v5"));
    let (salt, iter) = {
        let mut k = s.keys.borrow_mut();
        let e = k.get(&copy, s.key_now()).unwrap();
        (e.salt.clone(), e.iter)
    };
    s.keys.borrow_mut().set(&copy2, *key, salt, iter, s.key_now());
    let kept = s.save(keep).unwrap();
    assert_eq!((kept.conflict_of, kept.body.as_str(), kept.unlocked), (None, "second copy", Some(true)));
    assert_eq!(open_v5(&row(&s, &copy2).cipher.unwrap(), &[&copy2], &key).unwrap(), "second copy");
}

// ---- plaintext never reaches disk -------------------------------------------------------------

#[test]
fn set_password_clears_the_body_and_the_fts_index_and_remove_lock_brings_both_back() {
    let s = mem();
    let n = s
        .create(NoteInput {
            title: Some("Plans".into()),
            body: Some("the zebrafishquux conspiracy".into()),
            tags: None,
        })
        .unwrap();
    assert_eq!(s.search("zebrafishquux").unwrap().len(), 1);
    s.set_password(&n.id, PW).unwrap();
    assert_eq!(row(&s, &n.id).body, "");
    assert_eq!(s.search("zebrafishquux").unwrap().len(), 0);
    assert_eq!(s.search("conspiracy").unwrap().len(), 0);
    assert_eq!(s.search("Plans").unwrap().iter().map(|x| x.snippet.as_str()).collect::<Vec<_>>(), [""]);
    assert_eq!(s.list(&crate::model::ListFilter::All).unwrap()[0].snippet, "");
    s.save(body_patch(&n.id, "now a quokkaxylo secret")).unwrap();
    assert_eq!(s.search("quokkaxylo").unwrap().len(), 0);

    let back = s.remove_lock(&n.id).unwrap();
    assert_eq!((back.locked, back.body.as_str(), back.unlocked), (false, "now a quokkaxylo secret", None));
    let r = row(&s, &n.id);
    assert_eq!((r.locked, r.cipher, r.format), (0, None, None));
    assert_eq!(
        s.search("quokkaxylo").unwrap().iter().map(|x| x.id.clone()).collect::<Vec<_>>(),
        std::slice::from_ref(&n.id)
    );
    assert!(!s.keys.borrow().has(&n.id, s.key_now()));
}

#[test]
fn leaves_no_trace_of_the_old_words_in_the_database_file_or_its_wal() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cognotez.db");
    let wal = dir.path().join("cognotez.db-wal");
    let scan = || -> String {
        [&file, &wal]
            .iter()
            .filter(|f| f.exists())
            .map(|f| String::from_utf8_lossy(&std::fs::read(f).unwrap()).into_owned())
            .collect()
    };
    let s = Store::open(&file, None).unwrap();
    let n = s
        .create(NoteInput {
            title: Some("T".into()),
            body: Some(format!("the vermilionthrush notes {}", "filler ".repeat(50))),
            tags: None,
        })
        .unwrap();
    s.save(body_patch(&n.id, &format!("{} tail", n.body))).unwrap(); // a second version, so old pages exist
    s.set_password(&n.id, PW).unwrap();
    s.save(body_patch(&n.id, "edited glimmerwort text")).unwrap();
    let before = scan();
    assert!(!before.contains("vermilionthrush") && !before.contains("glimmerwort"));
    drop(s);
    let after = scan();
    assert!(!after.contains("vermilionthrush") && !after.contains("glimmerwort"));
}

// ---- v4 notes ---------------------------------------------------------------------------------

#[test]
fn unlock_decrypts_rewrites_media_refs_through_the_map_and_stores_the_note_as_v5() {
    let s = mem();
    s.setting_set("import.v4_media_map", &json!({ "mg5w30vvs3emcw8uz3": HASH })).unwrap();
    let body = "pic ![a](cognotez-media://mg5w30vvs3emcw8uz3) and cognotez-media://mg5w30vvs3emcw8uz3.png and cognotez-media://unknownid99";
    let v4 = v4_envelope(body, PW, 10_000, false);
    add_v4(&s, ID, &v4);
    let n = s.get(ID).unwrap();
    assert_eq!((n.locked, n.unlocked, n.body.as_str()), (true, Some(false), ""));
    let rev0 = rev_of(&s, ID);

    let n = s.unlock(ID, PW).unwrap();
    assert_eq!(n.unlocked, Some(true));
    assert_eq!(
        n.body,
        format!("pic ![a](cognotez-media://{HASH}) and cognotez-media://{HASH} and cognotez-media://unknownid99")
    );

    let r = row(&s, ID);
    assert_eq!(r.format.as_deref(), Some("v5"));
    assert_ne!(r.cipher.as_deref(), Some(&v4[..]));
    assert_eq!(r.body, "");
    let linked: Vec<String> =
        s.db.prepare("SELECT hash FROM note_media WHERE note_id = ?")
            .unwrap()
            .query_map([ID], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
    assert_eq!(linked, [HASH]);
    assert!(rev_of(&s, ID) > rev0, "the upgrade bumps the rev");

    s.lock(ID);
    assert_eq!(s.unlock(ID, PW).unwrap().body, n.body); // now opens as v5
}

#[test]
fn a_wrong_password_leaves_a_v4_note_untouched() {
    let s = mem();
    let v4 = v4_envelope("x", PW, 10_000, false);
    add_v4(&s, ID, &v4);
    let rev0 = rev_of(&s, ID);
    assert_eq!(err(s.unlock(ID, "bad bad bad bad")), "wrong password");
    let r = row(&s, ID);
    assert_eq!((r.format.as_deref(), r.cipher.as_deref()), (Some("v4"), Some(&v4[..])));
    assert_eq!(rev_of(&s, ID), rev0);
}

#[test]
fn a_v4_envelope_pasted_into_another_note_still_opens_but_never_as_v5() {
    let s = mem();
    add_v4(&s, ID, &v4_envelope("shared", PW, 10_000, false));
    add_v4(&s, ID2, &row(&s, ID).cipher.unwrap());
    assert_eq!(s.unlock(ID2, PW).unwrap().body, "shared");
    assert_eq!(row(&s, ID2).format.as_deref(), Some("v5"));
    // ...and the upgraded copy is now bound to ID2
    let c = row(&s, ID2).cipher.unwrap();
    let key = s.keys.borrow_mut().get(ID2, s.key_now()).unwrap().key.clone();
    assert_eq!(err(open_v5(&c, &[ID], &key)), "wrong password");
}

#[test]
fn rev_bumps_on_every_lock_state_change() {
    let s = mem();
    let id = new_note(&s, "b");
    let r0 = rev_of(&s, &id);
    s.set_password(&id, PW).unwrap();
    let r1 = rev_of(&s, &id);
    s.set_password(&id, "a brand new password").unwrap();
    let r2 = rev_of(&s, &id);
    s.remove_lock(&id).unwrap();
    let r3 = rev_of(&s, &id);
    assert!(r0 < r1 && r1 < r2 && r2 < r3, "{r0} {r1} {r2} {r3}");
    let updated: i64 = s.db.query_row("SELECT updated_at FROM notes WHERE id = ?", [&id], |r| r.get(0)).unwrap();
    let created: i64 = s.db.query_row("SELECT created_at FROM notes WHERE id = ?", [&id], |r| r.get(0)).unwrap();
    assert_eq!(updated, created, "locking does not touch updated_at (like v5)");
}

// ---- split KDF jobs (for a worker thread) ----------------------------------------------------

#[test]
fn the_job_types_are_send() {
    fn send<T: Send>() {}
    send::<super::locks::UnlockJob>();
    send::<super::locks::Unlocked>();
    send::<super::locks::PasswordJob>();
    send::<super::locks::NewKey>();
}

#[test]
fn lock_and_unlock_through_split_jobs_run_on_another_thread() {
    let s = mem();
    let id = new_note(&s, "plain text body");
    let job = s.password_job(&id, PW).unwrap();
    let key = std::thread::spawn(move || job.run()).join().unwrap();
    s.set_password_finish(key).unwrap();
    assert_eq!(s.get(&id).unwrap().unlocked, Some(true));
    s.lock(&id);

    let job = s.unlock_job(&id, PW).unwrap();
    let opened = std::thread::spawn(move || job.run()).join().unwrap().unwrap();
    let back = s.unlock_finish(opened).unwrap();
    assert_eq!((back.locked, back.unlocked, back.body.as_str()), (true, Some(true), "plain text body"));

    s.lock(&id);
    let job = s.unlock_job(&id, "a different one").unwrap();
    let e = std::thread::spawn(move || job.run()).join().unwrap().err().unwrap();
    assert!(e.downcast_ref::<WrongPassword>().is_some(), "{e:?}");
    assert_eq!(s.get(&id).unwrap().unlocked, Some(false));
}
