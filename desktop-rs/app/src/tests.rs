//! UI workflows through the real window: hit-tested clicks, typed text, fake timers. `cargo test -p cognotez`.
use crate::workspace::Workspace;
use cognotez_core::Store;
use cognotez_core::model::{ListFilter, NoteInput};
use gpui_kit::test::TestWindowExt;
use gpui_kit::{AnyWindowHandle, AppContext, Bounds, Entity, Point, TestAppContext, WindowBounds, WindowOptions, px, size};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

/// A store whose clock moves 1 s per call, so list order is deterministic.
fn store() -> Store {
    let t = AtomicI64::new(1_768_478_400_000);
    Store::open_in_memory_with_clock(Box::new(move || t.fetch_add(1000, Ordering::SeqCst))).unwrap()
}

fn note(store: &Store, title: &str, body: &str, tags: &[&str]) -> String {
    let tags = Some(tags.iter().map(|t| t.to_string()).collect());
    store.create(NoteInput { title: Some(title.into()), body: Some(body.into()), tags }).unwrap().id
}

fn open(cx: &mut TestAppContext, store: Store) -> (AnyWindowHandle, Entity<Workspace>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::init(cx);
        crate::workspace::bind_keys(cx);
        let bounds = Bounds { origin: Point::default(), size: size(px(1100.), px(760.)) };
        let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Workspace::new(store, window, cx))).unwrap()
    })
}

/// Lets the save debounce (400 ms) fire.
fn settle(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
}

fn ui(cx: &mut TestAppContext, win: AnyWindowHandle, f: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App)) {
    cx.update_window(win, |_, window, cx| {
        window.render_frame(cx);
        f(window, cx);
    })
    .unwrap();
}

#[gpui_kit::test]
fn typing_in_a_note_autosaves_it(cx: &mut TestAppContext) {
    let s = store();
    let alpha = note(&s, "Alpha", "one", &["work"]);
    note(&s, "Beta", "", &[]);
    let (win, ws) = open(cx, s);
    ui(cx, win, |w, cx| {
        assert_eq!(w.find(("row", 1usize)).label(), Some("Alpha"));
        w.click(("row", 1usize), cx);
        w.click("note-body", cx);
        w.input(" two", cx);
    });
    ui(cx, win, |w, _| assert_eq!(w.find("save-status").label(), Some("Saving…")));
    settle(cx);
    let saved = ws.read_with(cx, |ws, _| ws.store.get(&alpha).unwrap());
    assert!(saved.body.contains("one") && saved.body.contains("two"), "{:?}", saved.body);
    ui(cx, win, |w, _| assert_eq!(w.find("save-status").label(), Some("Saved")));
}

#[gpui_kit::test]
fn new_note_takes_a_title_and_lists_it(cx: &mut TestAppContext) {
    let (win, ws) = open(cx, store());
    ui(cx, win, |w, cx| {
        w.press("ctrl-n", cx);
        w.input("Shopping", cx);
    });
    settle(cx);
    let all = ws.read_with(cx, |ws, _| ws.store.list(&ListFilter::All).unwrap());
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].title, "Shopping");
    ui(cx, win, |w, _| assert_eq!(w.find(("row", 0usize)).label(), Some("Shopping")));
}

#[gpui_kit::test]
fn search_narrows_the_list(cx: &mut TestAppContext) {
    let s = store();
    note(&s, "Alpha", "apples and pears", &[]);
    note(&s, "Beta", "bananas", &[]);
    let (win, _) = open(cx, s);
    ui(cx, win, |w, cx| {
        w.click("search", cx);
        w.input("pear", cx);
    });
    cx.run_until_parked();
    ui(cx, win, |w, _| {
        assert_eq!(w.find(("row", 0usize)).label(), Some("Alpha"));
        assert!(w.try_find(("row", 1usize)).is_none());
    });
}

#[gpui_kit::test]
fn trash_and_restore_from_the_note(cx: &mut TestAppContext) {
    let s = store();
    let id = note(&s, "Alpha", "text", &[]);
    let (win, ws) = open(cx, s);
    ui(cx, win, |w, cx| {
        w.click(("row", 0usize), cx);
        w.click("trash", cx);
    });
    let deleted = |cx: &mut TestAppContext| ws.read_with(cx, |ws, _| ws.store.get(&id).unwrap().deleted_at.is_some());
    assert!(deleted(cx));
    ui(cx, win, |w, cx| w.click("delete-forever", cx));
    cx.run_until_parked();
    assert!(ws.read_with(cx, |ws, _| ws.store.get(&id).is_ok()), "delete forever must ask first");
    ui(cx, win, |w, cx| w.press("escape", cx));
    cx.run_until_parked();
    ui(cx, win, |w, cx| w.click("restore", cx));
    assert!(!deleted(cx));
}

#[gpui_kit::test]
fn tags_commit_on_comma_and_enter(cx: &mut TestAppContext) {
    let s = store();
    let id = note(&s, "Alpha", "text", &["work"]);
    let (win, ws) = open(cx, s);
    ui(cx, win, |w, cx| {
        w.click(("row", 0usize), cx);
        w.click("add-tag", cx);
        w.input("idea, later", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    let tags = ws.read_with(cx, |ws, _| ws.store.get(&id).unwrap().tags);
    assert_eq!(tags, ["idea", "later", "work"]);
}

#[gpui_kit::test]
fn reopens_and_remembers_the_session(cx: &mut TestAppContext) {
    let s = store();
    let a = note(&s, "Alpha", "", &[]);
    let b = note(&s, "Beta", "", &[]);
    s.setting_set("ui.tabs", &serde_json::json!([a, "deleted-since-then", b])).unwrap();
    s.setting_set("ui.current", &serde_json::json!(b)).unwrap();
    let (win, ws) = open(cx, s);
    assert_eq!(ws.read_with(cx, |ws, _| (ws.tabs.len(), ws.current)), (2, Some(1)));
    ui(cx, win, |w, cx| w.press("ctrl-w", cx));
    ui(cx, win, |_, _| {});
    let saved = ws.read_with(cx, |ws, _| (ws.store.setting_get("ui.tabs").unwrap(), ws.store.setting_get("ui.current").unwrap()));
    assert_eq!(saved, (Some(serde_json::json!([a])), Some(serde_json::json!(a))));
}
