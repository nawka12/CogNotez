//! UI workflows through the real window: hit-tested clicks, typed text, fake timers. `cargo test -p cognotez`.
use crate::workspace::Workspace;
use cognotez_core::Store;
use cognotez_core::model::{ListFilter, NoteInput};
use gpui_kit::test::TestWindowExt;
use gpui_kit::{AnyWindowHandle, AppContext, Bounds, ClipboardItem, Entity, Image, ImageFormat, Point, ScrollDelta, TestAppContext, WindowBounds, WindowOptions, point, px, size};
use std::path::PathBuf;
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

/// A data folder nobody else uses; only created if the test writes into it.
fn scratch() -> PathBuf {
    static N: AtomicI64 = AtomicI64::new(0);
    std::env::temp_dir().join(format!("cognotez-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)))
}

fn open(cx: &mut TestAppContext, store: Store) -> (AnyWindowHandle, Entity<Workspace>) {
    open_in(cx, store, scratch())
}

fn open_in(cx: &mut TestAppContext, store: Store, dir: PathBuf) -> (AnyWindowHandle, Entity<Workspace>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::init(cx);
        crate::workspace::bind_keys(cx);
        let bounds = Bounds { origin: Point::default(), size: size(px(1100.), px(760.)) };
        let options = WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() };
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| Workspace::new(store, dir, window, cx))).unwrap()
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
fn palette_searches_notes_and_opens_one(cx: &mut TestAppContext) {
    let s = store();
    note(&s, "Alpha", "apples and pears", &[]);
    note(&s, "Beta", "bananas", &[]);
    let (win, ws) = open(cx, s);
    ui(cx, win, |w, cx| {
        w.press("ctrl-k", cx);
        w.input("pear", cx);
    });
    cx.run_until_parked();
    ui(cx, win, |w, cx| w.press("enter", cx));
    cx.run_until_parked();
    let open = ws.read_with(cx, |ws, cx| (ws.palette.open, ws.tabs.iter().map(|d| d.tab_title(cx)).collect::<Vec<_>>()));
    assert_eq!(open, (false, vec!["Alpha".to_string()]));
}

#[gpui_kit::test]
fn palette_runs_actions_and_escape_leaves_settings_open(cx: &mut TestAppContext) {
    let (win, ws) = open(cx, store());
    ui(cx, win, |w, cx| {
        w.click("open-settings", cx);
        w.press("ctrl-k", cx);
        w.input("pinned", cx);
    });
    cx.run_until_parked();
    ui(cx, win, |w, cx| w.press("enter", cx));
    cx.run_until_parked();
    assert_eq!(ws.read_with(cx, |ws, _| (ws.filter.clone(), ws.settings.open)), (ListFilter::Pinned, false));
    ui(cx, win, |w, cx| {
        w.click("open-settings", cx);
        w.press("ctrl-k", cx);
    });
    cx.run_until_parked();
    ui(cx, win, |w, cx| w.press("escape", cx));
    cx.run_until_parked();
    assert_eq!(ws.read_with(cx, |ws, _| (ws.palette.open, ws.settings.open)), (false, true));
    ui(cx, win, |w, cx| w.press("escape", cx));
    assert!(!ws.read_with(cx, |ws, _| ws.settings.open), "a second Escape leaves Settings");
}

#[gpui_kit::test]
fn settings_change_font_size_and_note_width(cx: &mut TestAppContext) {
    let (win, ws) = open(cx, store());
    ui(cx, win, |w, cx| {
        w.click("open-settings", cx);
    });
    ui(cx, win, |w, cx| {
        w.click(("font-size", 2usize), cx);
        w.click(("note-width", 0usize), cx);
    });
    let saved = ws.read_with(cx, |ws, _| (ws.store.setting_get("ui.font_size").unwrap(), ws.store.setting_get("ui.note_width").unwrap()));
    assert_eq!(saved, (Some(serde_json::json!("large")), Some(serde_json::json!("narrow"))));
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

#[gpui_kit::test]
fn lock_a_note_then_unlock_it(cx: &mut TestAppContext) {
    let s = store();
    let id = note(&s, "Secret", "hidden words", &[]);
    let (win, ws) = open(cx, s);
    ui(cx, win, |w, cx| {
        w.click(("row", 0usize), cx);
        w.click("lock", cx);
    });
    cx.run_until_parked();
    ui(cx, win, |w, cx| {
        w.input("short", cx);
        w.click("pw-ok", cx);
    });
    ui(cx, win, |w, cx| {
        assert!(w.try_find("pw-ok").is_some(), "a too-short password keeps the dialog open");
        w.click("pw-new", cx);
        w.input("er-22", cx);
        w.click("pw-confirm", cx);
        w.input("shorter-22", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    let note = |cx: &mut TestAppContext| ws.read_with(cx, |ws, _| ws.store.get(&id).unwrap());
    let n = note(cx);
    assert!(n.locked && n.unlocked == Some(true), "locked, and the key is kept until it idles out");
    ui(cx, win, |w, cx| w.click("lock-now", cx));
    cx.run_until_parked();
    assert_eq!(note(cx).unlocked, Some(false));
    ui(cx, win, |w, cx| {
        w.click("unlock-password", cx);
        w.input("wrong-pass", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    let err = ws.read_with(cx, |ws, _| ws.tabs[0].unlock_error.clone());
    assert_eq!(err, "Wrong password.");
    ui(cx, win, |w, cx| {
        w.input("shorter-22", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    let body = ws.read_with(cx, |ws, cx| ws.tabs[0].body.read(cx).value().to_string());
    assert_eq!(body, "hidden words");
}

#[gpui_kit::test]
fn back_up_now_writes_a_file_and_lists_it(cx: &mut TestAppContext) {
    let dir = scratch();
    let s = store();
    note(&s, "Alpha", "text", &[]);
    let (win, _) = open_in(cx, s, dir.clone());
    ui(cx, win, |w, cx| w.click("open-settings", cx));
    ui(cx, win, |w, cx| {
        assert!(w.try_find(("backup-restore", 0usize)).is_none(), "no backups yet");
        w.scroll("settings", ScrollDelta::Pixels(point(px(0.), px(-3000.))), cx);
    });
    ui(cx, win, |w, cx| {
        w.click("backup-now", cx);
    });
    ui(cx, win, |w, _| assert!(w.try_find(("backup-restore", 0usize)).is_some(), "the new backup is listed"));
    let files: Vec<_> = std::fs::read_dir(dir.join("backups")).unwrap().flatten().collect();
    assert_eq!(files.len(), 1);
    let name = files[0].file_name().to_string_lossy().into_owned();
    assert!(name.starts_with("cognotez-") && name.ends_with(".db") && !name.contains("auto"), "{name}");
    std::fs::remove_dir_all(&dir).ok();
}

#[gpui_kit::test]
fn export_note_from_the_palette_writes_the_chosen_file(cx: &mut TestAppContext) {
    let s = store();
    note(&s, "Alpha", "apples", &[]);
    let (win, _) = open(cx, s);
    let out = scratch();
    std::fs::create_dir_all(&out).unwrap();
    let file = out.join("chosen.md");
    ui(cx, win, |w, cx| {
        w.click(("row", 0usize), cx);
        w.press("ctrl-k", cx);
        w.input("export note as markdown", cx);
    });
    cx.run_until_parked();
    ui(cx, win, |w, cx| w.press("enter", cx));
    cx.run_until_parked();
    let chosen = file.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    cx.run_until_parked();
    let text = std::fs::read_to_string(&file).expect("the note was exported to the chosen path");
    assert!(text.contains("Alpha") && text.contains("apples"), "{text}");
    std::fs::remove_dir_all(&out).ok();
}

#[gpui_kit::test]
fn pasting_an_image_stores_it_and_links_it(cx: &mut TestAppContext) {
    let dir = scratch();
    let s = store();
    note(&s, "Alpha", "", &[]);
    let (win, ws) = open_in(cx, s, dir.clone());
    // 1x1 PNG
    let png = [
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 0x49, 0x48, 0x44, 0x52, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1f, 0x15,
        0xc4, 0x89, 0, 0, 0, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0, 5, 0, 1, 0xff, 0xab, 0xce, 0x36, 0x89, 0, 0, 0, 0,
        0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, png.to_vec())));
    ui(cx, win, |w, cx| {
        w.click(("row", 0usize), cx);
        w.click("note-body", cx);
        w.press("ctrl-v", cx);
    });
    let body = ws.read_with(cx, |ws, cx| ws.tabs[0].body.read(cx).value().to_string());
    assert!(body.starts_with("![](cognotez-media://") && body.ends_with(')'), "{body:?}");
    let hash = &body["![](cognotez-media://".len()..body.len() - 1];
    assert_eq!(std::fs::read(dir.join("media").join(hash)).unwrap(), png);
    std::fs::remove_dir_all(&dir).ok();
}
