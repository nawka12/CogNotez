//! Ported from desktop-v5/tests/{notes,search,hlc,migrations,guards}.test.ts (the parts covering what core has).
use crate::db::{MIGRATIONS, migrate, open_db};
use crate::guards as g;
use crate::hlc::{Hlc, MAX_DRIFT_MS, MAX_MS, parse_rev};
use crate::model::*;
use crate::store::*;
use chrono::{Local, TimeZone, Utc};
use rusqlite::Connection;
use serde_json::json;
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};

type Clock = Box<dyn Fn() -> i64 + Send>;

/// A clock that advances 1s per call so ordering is deterministic.
fn ticking() -> Clock {
    let t = AtomicI64::new(Utc.with_ymd_and_hms(2026, 1, 15, 12, 0, 0).unwrap().timestamp_millis());
    Box::new(move || t.fetch_add(1000, SeqCst) + 1000)
}
fn mem(wall: Clock) -> Store {
    Store::open_in_memory_with_clock(wall).unwrap()
}
fn rev_of(s: &Store, id: &str) -> String {
    s.db.query_row("SELECT rev FROM notes WHERE id = ?", [id], |r| r.get(0)).unwrap()
}
fn all(s: &Store) -> Vec<NoteSummary> {
    s.list(&ListFilter::All).unwrap()
}
fn input(title: &str, body: &str, tags: &[&str]) -> NoteInput {
    NoteInput {
        title: Some(title.into()),
        body: Some(body.into()),
        tags: Some(tags.iter().map(|t| t.to_string()).collect()),
    }
}
fn patch(id: &str) -> NotePatch {
    NotePatch { id: id.into(), ..Default::default() }
}
fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}
fn err(r: anyhow::Result<impl std::fmt::Debug>) -> String {
    r.unwrap_err().to_string()
}
fn titles(r: Vec<NoteSummary>) -> Vec<String> {
    let mut t: Vec<String> = r.into_iter().map(|x| x.title).collect();
    t.sort();
    t
}

// ---- notes ----------------------------------------------------------------------------------

#[test]
fn create_get_round_trips_with_defaults() {
    let s = mem(ticking());
    let n = s.create(input("T", "B", &["a", "b/c"])).unwrap();
    assert_eq!((n.title.as_str(), n.body.as_str()), ("T", "B"));
    assert!(!n.pinned && !n.locked && n.deleted_at.is_none() && n.unlocked.is_none());
    assert_eq!(n.tags, ["a", "b/c"]);
    assert_eq!(n.id.len(), 36);
    assert_eq!(uuid::Uuid::parse_str(&n.id).unwrap().get_version_num(), 4);
    assert_eq!(n.created_at, n.updated_at);
    assert_eq!(s.get(&n.id).unwrap(), n);
    assert_eq!(s.create(NoteInput::default()).unwrap().title, "");
}

#[test]
fn get_throws_for_a_missing_note() {
    assert_eq!(err(mem(ticking()).get("does-not-exist")), "note not found");
}

#[test]
fn save_updates_only_the_given_fields_bumps_updated_at_and_rev() {
    let s = mem(ticking());
    let n = s.create(input("T", "B", &["x"])).unwrap();
    let rev1 = rev_of(&s, &n.id);
    let a = s.save(NotePatch { body: Some("B2".into()), ..patch(&n.id) }).unwrap();
    assert_eq!((a.title.as_str(), a.body.as_str(), a.pinned), ("T", "B2", false));
    assert_eq!(a.tags, ["x"]);
    assert!(a.updated_at > n.updated_at);
    let rev2 = rev_of(&s, &n.id);
    assert!(rev2 > rev1);
    assert!(s.save(NotePatch { pinned: Some(true), ..patch(&n.id) }).unwrap().pinned);
    assert!(s.save(NotePatch { tags: Some(vec![]), ..patch(&n.id) }).unwrap().tags.is_empty());
    assert!(rev_of(&s, &n.id) > rev2);
}

#[test]
fn save_is_atomic_a_failure_rolls_everything_back() {
    let s = mem(ticking());
    let n = s.create(input("T", "", &["keep"])).unwrap();
    let bad = NotePatch { title: Some("changed".into()), tags: Some(strs(&["ok", "//bad"])), ..patch(&n.id) };
    s.save(bad).unwrap_err();
    let now = s.get(&n.id).unwrap();
    assert_eq!((now.title.as_str(), now.tags), ("T", strs(&["keep"])));
    assert_eq!(err(s.save(NotePatch { title: Some("x".into()), ..patch("missing-id") })), "note not found");
}

#[test]
fn save_refuses_a_body_change_on_a_locked_note() {
    let s = mem(ticking());
    let n = s.create(input("secret", "", &[])).unwrap();
    s.db.execute("UPDATE notes SET locked = 1 WHERE id = ?", [&n.id]).unwrap();
    assert_eq!(err(s.save(NotePatch { body: Some("plaintext!".into()), ..patch(&n.id) })), "note is locked");
    assert_eq!(s.save(NotePatch { title: Some("renamed".into()), ..patch(&n.id) }).unwrap().title, "renamed");
    let locked = s.get(&n.id).unwrap();
    assert_eq!((locked.body.as_str(), locked.unlocked), ("", Some(false)));
}

#[test]
fn trash_restore_delete_forever_rules() {
    let s = mem(ticking());
    let n = s.create(input("bye", "", &["t"])).unwrap();
    assert_eq!(err(s.delete_forever(&n.id)), "note is not in the trash");
    s.get(&n.id).unwrap();

    s.trash(&n.id).unwrap();
    assert!(s.get(&n.id).unwrap().deleted_at.is_some());
    assert!(all(&s).is_empty());
    let ids: Vec<_> = s.list(&ListFilter::Trash).unwrap().into_iter().map(|x| x.id).collect();
    assert_eq!(ids, std::slice::from_ref(&n.id));

    s.restore(&n.id).unwrap();
    assert!(s.get(&n.id).unwrap().deleted_at.is_none());
    assert_eq!(all(&s).len(), 1);

    s.trash(&n.id).unwrap();
    s.delete_forever(&n.id).unwrap();
    assert_eq!(err(s.get(&n.id)), "note not found");
    assert!(s.tags().unwrap().is_empty()); // tag garbage-collected
    assert_eq!(s.db.query_row("SELECT count(*) FROM tags", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    assert_eq!(err(s.trash("missing-id")), "note not found");
    assert_eq!(err(s.delete_forever("missing-id")), "note not found");
}

#[test]
fn delete_forever_writes_a_tombstone_only_for_synced_notes() {
    let s = mem(ticking());
    let (a, b) = (s.create(input("a", "", &[])).unwrap(), s.create(input("b", "", &[])).unwrap());
    s.db.execute("INSERT INTO sync_state(id, base_rev) VALUES (?, 'base-rev-1')", [&a.id]).unwrap();
    for n in [&a, &b] {
        s.trash(&n.id).unwrap();
        s.delete_forever(&n.id).unwrap();
    }
    let rows: Vec<(String, String)> = s
        .db
        .prepare("SELECT id, rev FROM purged")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rows, [(a.id, "base-rev-1".to_string())]);
}

#[test]
fn list_orders_pinned_first_then_updated_desc_and_filters() {
    let s = mem(ticking());
    let a = s.create(input("a", "", &[])).unwrap();
    let b = s.create(input("b", "", &[])).unwrap();
    let c = s.create(input("c", "", &["k"])).unwrap();
    s.save(NotePatch { pinned: Some(true), ..patch(&a.id) }).unwrap();
    s.save(NotePatch { body: Some("touched".into()), ..patch(&b.id) }).unwrap();
    let t: Vec<_> = all(&s).into_iter().map(|x| x.title).collect();
    assert_eq!(t, ["a", "b", "c"]);
    let ids = |f: ListFilter| -> Vec<String> { s.list(&f).unwrap().into_iter().map(|x| x.id).collect() };
    assert_eq!(ids(ListFilter::Pinned), [a.id]);
    assert_eq!(ids(ListFilter::Tag("K".into())), [c.id]);
}

#[test]
fn summaries_carry_a_stripped_snippet_and_locked_notes_get_none() {
    let s = mem(ticking());
    let body = format!("# Heading\n\n**bold** and [a link](http://x.y) `code`\n{}", "z".repeat(400));
    let n = s.create(input("md", &body, &[])).unwrap();
    let sum = &all(&s)[0];
    assert_eq!(sum.id, n.id);
    assert!(sum.snippet.starts_with("Heading bold and a link code zzz"));
    assert_eq!(sum.snippet.chars().count(), 160);
    s.db.execute("UPDATE notes SET locked = 1, body = '' WHERE id = ?", [&n.id]).unwrap();
    let sum = &all(&s)[0];
    assert_eq!((sum.snippet.as_str(), sum.locked), ("", true));
}

#[test]
fn snippet_of_strips_markdown_marks_but_keeps_snake_case() {
    assert_eq!(
        snippet_of("> quote\n- item\n1. one\n~~gone~~ *em* _u_ snake_case ![alt](i.png)", 160),
        "quote item one gone em u snake_case alt"
    );
    assert_eq!(snippet_of("__init__ a__b _x\n_y_ z_", 160), "init a__b x y z");
}

#[test]
fn media_refs_need_exactly_64_hex_chars() {
    let h = "ab".repeat(32);
    let body = format!("cognotez-media://{h} cognotez-media:///{} cognotez-media://{h}0", h.to_uppercase());
    assert_eq!(media_refs(&body).into_iter().collect::<Vec<_>>(), [h]);
}

#[test]
fn media_links_follow_the_body() {
    let s = mem(ticking());
    let h = "cd".repeat(32);
    s.db.execute("INSERT INTO media(hash, mime, bytes, created_at) VALUES (?, 'image/png', 1, 0)", [&h]).unwrap();
    let n = s.create(input("m", &format!("![x](cognotez-media://{h})"), &[])).unwrap();
    let linked = || s.db.query_row("SELECT count(*) FROM note_media", [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(linked(), 1);
    s.save(NotePatch { body: Some("gone".into()), ..patch(&n.id) }).unwrap();
    assert_eq!(linked(), 0);
}

// ---- tags -----------------------------------------------------------------------------------

#[test]
fn tag_counts_exclude_trash_and_hierarchy_includes_children() {
    let s = mem(ticking());
    let a = s.create(input("a", "", &["work", "work/projects"])).unwrap();
    let b = s.create(input("b", "", &["work/projects/x"])).unwrap();
    let c = s.create(input("c", "", &["workshop", "Work"])).unwrap(); // 'Work' reuses 'work'
    let tag = |name: &str, count| Tag { name: name.into(), count };
    assert_eq!(
        s.tags().unwrap(),
        [tag("work", 2), tag("work/projects", 1), tag("work/projects/x", 1), tag("workshop", 1)]
    );

    s.trash(&c.id).unwrap();
    let tags = s.tags().unwrap();
    assert_eq!(tags.iter().find(|t| t.name == "work").unwrap().count, 1);
    assert!(tags.iter().all(|t| t.name != "workshop"));

    let ids = |t: &str| -> Vec<String> {
        let mut v: Vec<_> = s.list(&ListFilter::Tag(t.into())).unwrap().into_iter().map(|x| x.id).collect();
        v.sort();
        v
    };
    let mut ab = vec![a.id.clone(), b.id.clone()];
    ab.sort();
    assert_eq!(ids("work"), ab); // children included, 'workshop' is not a child
    assert_eq!(ids("work/projects"), ab);
    assert_eq!(ids("work/projects/x"), std::slice::from_ref(&b.id));
    assert!(ids("wor").is_empty());
    assert!(ids("100%_").is_empty()); // LIKE wildcards are escaped
}

#[test]
fn tag_dedup_first_spelling_wins_and_tags_are_sorted() {
    let s = mem(ticking());
    let n = s.create(input("t", "", &["b", "Zed", "A", "a", " c "])).unwrap();
    assert_eq!(n.tags, ["A", "b", "c", "Zed"]);
}

#[test]
fn unused_tags_are_garbage_collected_when_a_note_drops_them() {
    let s = mem(ticking());
    let n = s.create(input("", "", &["one", "two"])).unwrap();
    s.save(NotePatch { tags: Some(strs(&["two"])), ..patch(&n.id) }).unwrap();
    let names: Vec<String> = s
        .db
        .prepare("SELECT name FROM tags")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(names, ["two"]);
}

// ---- settings -------------------------------------------------------------------------------

#[test]
fn settings_store_json_and_return_none_for_unknown_keys() {
    let s = mem(ticking());
    assert_eq!(s.setting_get("theme").unwrap(), None);
    s.setting_set("theme", &json!({ "mode": "dark", "n": [1, 2] })).unwrap();
    assert_eq!(s.setting_get("theme").unwrap(), Some(json!({ "mode": "dark", "n": [1, 2] })));
    s.setting_set("theme", &json!("light")).unwrap();
    assert_eq!(s.setting_get("theme").unwrap(), Some(json!("light")));
    assert!(err(s.setting_set("big", &json!("x".repeat(70_000)))).contains("too large"));
    assert!(err(s.setting_set("sys.device_id", &json!("x"))).contains("reserved"));
}

#[test]
fn device_id_is_created_once_and_an_invalid_one_is_replaced() {
    let s = mem(ticking());
    assert!(g::DEVICE_RE.is_match(s.device_id()));
    assert_eq!(s.device_id().len(), 16);
    assert_eq!(s.setting_get("sys.device_id").unwrap(), Some(json!(s.device_id())));

    // An older v5 build stored a UUID, and its notes carry revs with that device id.
    let db = crate::db::open_db_memory().unwrap();
    db.execute("INSERT INTO settings(key, value) VALUES ('sys.device_id', '\"0f8fad5b-d9cb-469f-a165-70867728950e\"')", []).unwrap();
    db.execute(
        "INSERT INTO notes(id, created_at, updated_at, rev) VALUES ('legacy-note-1', 1, 1, '1700000000000-0000-0f8fad5b-d9cb-469f-a165-70867728950e')",
        [],
    )
    .unwrap();
    let s = Store::new(db, ticking()).unwrap();
    assert!(g::DEVICE_RE.is_match(s.device_id()));
    assert_ne!(s.device_id(), "0f8fad5b-d9cb-469f-a165-70867728950e");
    let rev = rev_of(&s, "legacy-note-1");
    assert!(g::REV_RE.is_match(&rev) && rev.ends_with(s.device_id()), "{rev}");
}

#[test]
fn store_is_send() {
    fn is_send<T: Send>() {}
    is_send::<Store>();
}

// ---- search ---------------------------------------------------------------------------------

struct Fx {
    s: Store,
    alpha: Note,
}
fn fixture() -> Fx {
    let s = mem(ticking());
    let alpha = s.create(input("Alpha plan", "Quarterly roadmap for the café project", &["work"])).unwrap();
    let beta = s.create(input("Beta", "Grocery list: apples, bananas", &["home"])).unwrap();
    s.create(input("Gamma", "Roadmap draft with \"quoted\" text", &["work/projects"])).unwrap();
    s.save(NotePatch { pinned: Some(true), ..patch(&beta.id) }).unwrap();
    Fx { s, alpha }
}
fn q(s: &Store, query: &str) -> Vec<String> {
    titles(s.search(query).unwrap())
}

#[test]
fn search_matches_prefix_words_and_combined_diacritics_insensitive() {
    let Fx { s, .. } = fixture();
    assert_eq!(q(&s, "road"), ["Alpha plan", "Gamma"]);
    assert_eq!(q(&s, "road quart"), ["Alpha plan"]);
    assert_eq!(q(&s, "cafe"), ["Alpha plan"]); // remove_diacritics
    assert_eq!(q(&s, "BANAN"), ["Beta"]);
    assert!(s.search("nothingmatches").unwrap().is_empty());
}

#[test]
fn search_returns_a_snippet_around_the_match() {
    let Fx { s, .. } = fixture();
    let hit = &s.search("apples").unwrap()[0];
    assert!(hit.snippet.contains("apples"));
    assert_eq!((hit.title.as_str(), hit.pinned, hit.tags.clone()), ("Beta", true, strs(&["home"])));
}

#[test]
fn search_supports_tag() {
    let Fx { s, .. } = fixture();
    assert_eq!(q(&s, "tag:work"), ["Alpha plan", "Gamma"]);
    assert_eq!(q(&s, "TAG:Work/Projects"), ["Gamma"]);
    assert_eq!(q(&s, "tag:work roadmap draft"), ["Gamma"]);
    s.create(input("Spaced", "", &["my tag"])).unwrap();
    assert_eq!(q(&s, "tag:\"my tag\""), ["Spaced"]);
}

#[test]
fn search_supports_is_pinned_and_in_trash() {
    let Fx { s, alpha } = fixture();
    assert_eq!(q(&s, "is:pinned"), ["Beta"]);
    assert_eq!(q(&s, "is:pinned list"), ["Beta"]);
    assert!(s.search("is:pinned plan").unwrap().is_empty());
    s.trash(&alpha.id).unwrap();
    assert_eq!(q(&s, "road"), ["Gamma"]); // trash excluded by default
    assert_eq!(q(&s, "in:trash"), ["Alpha plan"]);
    assert_eq!(q(&s, "in:trash road"), ["Alpha plan"]);
}

#[test]
fn search_supports_before_and_after() {
    let s = mem(ticking());
    let day = |y, m, d| Local.with_ymd_and_hms(y, m, d, 12, 0, 0).unwrap().timestamp_millis();
    for (title, at) in [("jan10", day(2026, 1, 10)), ("jan20", day(2026, 1, 20)), ("feb05", day(2026, 2, 5))] {
        let n = s.create(input(title, "", &[])).unwrap();
        s.db.execute("UPDATE notes SET updated_at = ? WHERE id = ?", rusqlite::params![at, n.id]).unwrap();
    }
    assert_eq!(q(&s, "before:2026-01-20"), ["jan10"]);
    assert_eq!(q(&s, "after:2026-01-20"), ["feb05", "jan20"]);
    assert_eq!(q(&s, "after:2026-01-11 before:2026-02-01"), ["jan20"]);
    assert_eq!(q(&s, "after:2026-01-01 jan"), ["jan10", "jan20"]);
    // not a real date -> treated as an ordinary word, no crash
    assert!(s.search("before:2026-02-31").unwrap().is_empty());
}

#[test]
fn an_empty_query_lists_everything_the_filters_allow() {
    let Fx { s, .. } = fixture();
    assert_eq!(s.search("").unwrap().len(), 3);
    assert_eq!(s.search("   ").unwrap().len(), 3);
}

#[test]
fn quotes_fts_operators_and_punctuation_never_break_the_query() {
    let Fx { s, .. } = fixture();
    for query in [
        "\"", "\"\"", "say \"hello", "a\"b", "\"quoted\"", "NEAR(", "a OR b", "AND", "-x", "*", "(", ")", ":", "tag:",
        "is:", "^x", "x:y", "it's", "\\",
    ] {
        s.search(query).unwrap_or_else(|e| panic!("{query}: {e}"));
    }
    assert_eq!(q(&s, "\"quoted\""), ["Gamma"]);
    assert_eq!(q(&s, "\"quote"), ["Gamma"]);
    assert!(s.search("roadmap OR zzz").unwrap().is_empty()); // FTS keywords are plain words
}

#[test]
fn search_stays_in_sync_with_edits_and_deletes() {
    let Fx { s, alpha } = fixture();
    s.save(NotePatch { body: Some("completely different".into()), ..patch(&alpha.id) }).unwrap();
    assert!(s.search("quarterly").unwrap().is_empty());
    assert_eq!(q(&s, "different"), ["Alpha plan"]);
    s.trash(&alpha.id).unwrap();
    s.delete_forever(&alpha.id).unwrap();
    assert!(s.search("different in:trash").unwrap().is_empty());
}

#[test]
fn search_ranks_by_relevance_then_updated_at() {
    let s = mem(ticking());
    s.create(input("older", "apple", &[])).unwrap();
    s.create(input("newer", "apple", &[])).unwrap();
    let t: Vec<_> = s.search("apple").unwrap().into_iter().map(|x| x.title).collect();
    assert_eq!(t, ["newer", "older"]);
}

#[test]
fn parse_search_splits_operators_from_words() {
    let p = parse_search("tag:a is:pinned in:trash before:2026-01-02 after:2026-01-01 hello wor\"ld");
    assert_eq!((p.tags.clone(), p.pinned, p.trash), (strs(&["a"]), true, true));
    assert_eq!(p.words, ["hello", "wor\"ld"]);
    assert!(p.before.is_some() && p.after.is_some());
    assert!(parse_search("IS:Pinned").pinned);
    assert_eq!(parse_search("is:other tag:").words, ["is:other", "tag:"]);
}

#[test]
fn fts_match_quotes_each_word_as_a_prefix_term_and_escapes_quotes() {
    assert_eq!(fts_match(&["abc", "x\"y"]), "\"abc\"* \"x\"\"y\"*");
    assert_eq!(fts_match(&["\"", "...", "日本"]), "\"日本\"*");
    assert_eq!(fts_match::<&str>(&[]), "");
}

// ---- hlc ------------------------------------------------------------------------------------

fn format_ok(r: &str) -> bool {
    static FORMAT: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^[0-9]{13}-[0-9a-z]{4}-dev$").unwrap());
    FORMAT.is_match(r)
}

#[test]
fn hlc_formats_revs() {
    let mut h = Hlc::new("dev");
    assert_eq!(h.now(1_700_000_000_000), "1700000000000-0000-dev");
    assert_eq!(h.now(1_700_000_000_000), "1700000000000-0001-dev"); // same ms -> counter
    let p = parse_rev("1700000000000-00zz-a-b").unwrap();
    assert_eq!((p.ms, p.counter, p.device_id.as_str()), (1_700_000_000_000, 35 * 36 + 35, "a-b"));
    assert!(parse_rev("nope").is_none());
}

#[test]
fn hlc_is_strictly_monotonic_with_a_frozen_clock() {
    let mut h = Hlc::new("dev");
    let revs: Vec<_> = (0..2000).map(|_| h.now(5_000_000_000_000)).collect();
    assert!(revs.windows(2).all(|w| w[1] > w[0]));
    assert!(revs.iter().all(|r| format_ok(r)));
}

#[test]
fn hlc_stays_monotonic_when_the_wall_clock_goes_backwards() {
    let mut h = Hlc::new("dev");
    let a = h.now(1_700_000_005_000);
    let b = h.now(1_700_000_000_000); // clock jumps back 5s
    let c = h.now(1_700_000_000_000);
    let d = h.now(1_700_000_010_000); // and recovers
    assert!(a < b && b < c && c < d);
    assert_eq!(parse_rev(&b).unwrap().ms, 1_700_000_005_000); // physical part never regresses
}

#[test]
fn hlc_receive_merges_a_remote_rev_and_returns_something_newer_than_both() {
    let mut h = Hlc::new("dev");
    let local = h.now(1_700_000_000_000);
    let remote = "1700000009000-0003-other";
    let merged = h.receive(remote, 1_700_000_000_000).unwrap();
    assert!(merged.as_str() > remote && merged > local);
    assert!(h.now(1_700_000_000_000) > merged);
    // an older remote rev doesn't move us backwards
    assert!(h.receive("1600000000000-0000-other", 1_700_000_000_000).unwrap() > merged);
    // wall clock ahead of everything wins and resets the counter
    assert_eq!(h.receive(remote, 1_700_000_100_000).unwrap(), "1700000100000-0000-dev");
    h.receive("garbage", 0).unwrap_err();
}

#[test]
fn hlc_rolls_into_the_next_ms_instead_of_overflowing_the_counter() {
    let mut h = Hlc::new("dev");
    let mut prev = h.now(1_700_000_000_000);
    for _ in 0..(36i64.pow(4) + 5) {
        let r = h.now(1_700_000_000_000);
        assert!(r > prev && format_ok(&r), "{r}");
        prev = r;
    }
    assert!(parse_rev(&prev).unwrap().ms > 1_700_000_000_000);
}

#[test]
fn store_revs_stay_monotonic_across_a_restart_with_an_earlier_clock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.db");
    let s1 = Store::open_with_clock(&path, None, Box::new(|| 1_700_000_005_000)).unwrap();
    let n = s1.create(NoteInput::default()).unwrap();
    let r1 = rev_of(&s1, &n.id);
    drop(s1);
    let s2 = Store::open_with_clock(&path, None, Box::new(|| 1_700_000_000_000)).unwrap(); // clock is 5s behind
    s2.save(NotePatch { title: Some("x".into()), ..patch(&n.id) }).unwrap();
    assert!(rev_of(&s2, &n.id) > r1);
}

#[test]
fn hlc_caps_how_far_another_devices_rev_can_pull_the_clock() {
    let t = 1_700_000_000_000_i64;
    let mut h = Hlc::new("dev");
    let far_ms = t + 10 * 365 * 86_400_000;
    let far = format!("{far_ms}-0005-other");
    let r = h.receive(&far, t).unwrap();
    assert_eq!(parse_rev(&r).unwrap().ms, t + MAX_DRIFT_MS);
    assert!(r < far);
    assert_eq!(parse_rev(&h.receive(&format!("{far_ms}-0005-other~0123abcd"), t).unwrap()).unwrap().ms, t + MAX_DRIFT_MS);
    // Within the cap, a remote rev counts in full.
    let near = format!("{}-0007-other", t + MAX_DRIFT_MS - 1);
    assert!(h.receive(&near, t).unwrap() > near);
    // This device's own revs always count in full, so its revs stay unique.
    let own = format!("{far_ms}-0003-dev");
    assert!(h.receive(&own, t).unwrap() > own);
    assert!(h.now(t) > own);
}

#[test]
fn hlc_never_reads_the_wall_clock_past_max_ms() {
    let w = 99_999_999_999_999;
    let mut h = Hlc::new("dev");
    assert_eq!(parse_rev(&h.now(w)).unwrap().ms, MAX_MS);
    assert_eq!(parse_rev(&h.receive(&format!("{MAX_MS}-0001-dev"), w).unwrap()).unwrap().ms, MAX_MS);
    assert!(regex::Regex::new(r"^8999999999999-[0-9a-z]{4}-dev$").unwrap().is_match(&h.now(w)));
}

// ---- migrations -----------------------------------------------------------------------------

fn version(db: &Connection) -> usize {
    db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap() as usize
}

#[test]
fn migrations_are_idempotent_and_keep_data() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.db");
    let s1 = Store::open(&file, None).unwrap();
    let id = s1.create(input("kept", "", &[])).unwrap().id;
    assert_eq!(version(&s1.db), MIGRATIONS.len());
    let dev = s1.device_id().to_string();
    drop(s1);

    let s2 = Store::open(&file, None).unwrap();
    assert_eq!(version(&s2.db), MIGRATIONS.len());
    assert_eq!(s2.get(&id).unwrap().title, "kept");
    assert_eq!(s2.device_id(), dev);
    migrate(&s2.db, MIGRATIONS).unwrap(); // and explicitly again
    assert_eq!(version(&s2.db), MIGRATIONS.len());
}

#[test]
fn open_sets_the_required_pragmas() {
    let dir = tempfile::tempdir().unwrap();
    let db = open_db(&dir.path().join("p.db"), None).unwrap();
    let pragma = |p: &str| db.query_row(&format!("PRAGMA {p}"), [], |r| r.get::<_, rusqlite::types::Value>(0)).unwrap();
    use rusqlite::types::Value::{Integer, Text};
    assert_eq!(pragma("journal_mode"), Text("wal".into()));
    assert_eq!(pragma("foreign_keys"), Integer(1));
    assert_eq!(pragma("synchronous"), Integer(1)); // NORMAL
    assert_eq!(pragma("busy_timeout"), Integer(3000));
    assert_eq!(pragma("secure_delete"), Integer(1));
}

#[test]
fn a_failed_migration_step_rolls_back_and_leaves_user_version_untouched() {
    let db = Connection::open_in_memory().unwrap();
    migrate(&db, &["CREATE TABLE a(x)", "CREATE TABLE b(x); SELECT nope FROM missing;"]).unwrap_err();
    assert_eq!(version(&db), 1);
    let b: Option<String> = rusqlite::OptionalExtension::optional(db.query_row("SELECT name FROM sqlite_master WHERE name = 'b'", [], |r| r.get(0))).unwrap();
    assert_eq!(b, None);
}

#[test]
fn refuses_a_database_from_a_newer_app() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(&format!("PRAGMA user_version = {}", MIGRATIONS.len() + 1)).unwrap();
    assert!(err(migrate(&db, MIGRATIONS)).contains("newer"));
}

#[test]
fn copies_an_older_database_before_migrating_it_and_only_then() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cognotez.db");
    let old = Connection::open(&path).unwrap();
    migrate(&old, &MIGRATIONS[..1]).unwrap();
    old.execute("INSERT INTO settings(key, value) VALUES ('marker', '\"v1 data\"')", []).unwrap();
    drop(old);

    let backup = dir.path().join("backups").join("cognotez-20261013-120000.db");
    drop(open_db(&path, Some(&backup)).unwrap());
    let copy = Connection::open_with_flags(&backup, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert_eq!(version(&copy), 1);
    assert_eq!(copy.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0)).unwrap(), "delete");
    assert_eq!(copy.query_row("SELECT value FROM settings WHERE key = 'marker'", [], |r| r.get::<_, String>(0)).unwrap(), "\"v1 data\"");

    let again = dir.path().join("backups").join("cognotez-20261013-120001.db");
    drop(open_db(&path, Some(&again)).unwrap()); // already current: no copy
    drop(open_db(&dir.path().join("fresh.db"), Some(&again)).unwrap()); // brand new: no copy
    assert!(!again.exists());
}

// ---- guards ---------------------------------------------------------------------------------

#[test]
fn guard_id() {
    let id = "0f8fad5b-d9cb-469f-a165-70867728950e";
    assert_eq!(g::id(id).unwrap(), id);
    for bad in ["", "short", "has space 1234", "../../etc/passwd", &"a".repeat(65), &format!("{id}\n")] {
        assert!(err(g::id(bad)).contains("invalid argument"), "{bad:?}");
    }
}

#[test]
fn guard_tag_names_and_lists() {
    assert_eq!(g::tag_name("  work/projects ").unwrap(), "work/projects");
    for bad in ["", "   ", "/x", "x/", "a//b", "a\nb", "a\u{0}b", &"x".repeat(101)] {
        g::tag_name(bad).unwrap_err();
    }
    assert_eq!(g::tag_list(&strs(&["A", "a", " b "])).unwrap(), ["A", "b"]);
    let many: Vec<String> = (0..51).map(|i| format!("t{i}")).collect();
    assert!(err(g::tag_list(&many)).contains("too many"));
}

#[test]
fn guard_note_text_and_query() {
    g::note_text(Some(&"x".repeat(1000)), Some("b")).unwrap();
    g::note_text(Some(&"x".repeat(1001)), None).unwrap_err();
    g::note_text(None, Some(&"x".repeat(5_000_001))).unwrap_err();
    g::query("").unwrap();
    g::query(&"x".repeat(501)).unwrap_err();
    let s = mem(ticking());
    s.create(NoteInput { title: Some("x".repeat(1001)), ..Default::default() }).unwrap_err();
}

#[test]
fn guard_settings_keys_and_values() {
    assert_eq!(g::setting_key("ui.theme_2").unwrap(), "ui.theme_2");
    for bad in ["", "UPPER", "has space", "a-b", "sys.device_id", &"x".repeat(129)] {
        g::setting_key(bad).unwrap_err();
    }
    assert_eq!(g::setting_value_json(&json!({ "a": [1] })).unwrap(), r#"{"a":[1]}"#);
    assert!(err(g::setting_value_json(&json!("x".repeat(65 * 1024)))).contains("too large"));
}

// ---- compatibility with a real v5 database (run by hand) --------------------------------------

/// COGNOTEZ_DB_COPY=<copy of a v5 cognotez.db> cargo test -p cognotez-core compat -- --ignored --nocapture
#[test]
#[ignore]
fn compat_with_a_real_v5_database() {
    let path = std::env::var("COGNOTEZ_DB_COPY").expect("set COGNOTEZ_DB_COPY to a COPY of a v5 database");
    let s = Store::open(std::path::Path::new(&path), None).unwrap();
    let notes = s.list(&ListFilter::All).unwrap();
    let trash = s.list(&ListFilter::Trash).unwrap();
    let locked = notes.iter().chain(&trash).filter(|n| n.locked).count();
    println!("device id:            {}", s.device_id());
    println!("notes (All):          {}", notes.len());
    println!("trash:                {}", trash.len());
    println!("tags:                 {}", s.tags().unwrap().len());
    println!("search(\"the\"):        {}", s.search("the").unwrap().len());
    println!("locked notes:         {locked} (in All: {})", notes.iter().filter(|n| n.locked).count());
    for n in notes.iter().take(3) {
        let full = s.get(&n.id).unwrap();
        println!("sample: {:?} tags={:?} locked={} body_len={}", n.title, n.tags, n.locked, full.body.len());
    }
}
