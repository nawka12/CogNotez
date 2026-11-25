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

/// Every `.md` file under `dir`, recursively.
fn md_files(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(md_files(&p));
        } else if p.extension().is_some_and(|x| x == "md") {
            out.push(p);
        }
    }
    out
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../desktop-v5/tests/fixtures/")).join(name)
}

/// Keeps imports off the real keyring: a mock store, same as core's tests use.
fn mock_secrets() -> cognotez_core::secrets::Secrets {
    cognotez_core::secrets::Secrets::with_store(keyring_core::mock::Store::new().unwrap(), "mock")
}

fn titles(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> Vec<String> {
    let mut t: Vec<String> = ws.read_with(cx, |ws, _| ws.store.list(&ListFilter::All).unwrap().into_iter().map(|n| n.title).collect());
    t.sort();
    t
}

#[gpui_kit::test]
fn restore_brings_back_the_backup_after_restart(cx: &mut TestAppContext) {
    let dir = scratch();
    std::fs::create_dir_all(&dir).unwrap();
    let s = Store::open(&dir.join("cognotez.db"), None).unwrap();
    let id = note(&s, "Alpha", "before", &[]);
    let (win, ws) = open_in(cx, s, dir.clone());
    ui(cx, win, |w, cx| w.click("open-settings", cx));
    ui(cx, win, |w, cx| w.scroll("settings", ScrollDelta::Pixels(point(px(0.), px(-3000.))), cx));
    ui(cx, win, |w, cx| w.click("backup-now", cx));
    ui(cx, win, |w, cx| {
        w.click(("row", 0usize), cx);
        w.click("note-body", cx);
        w.input(" after", cx);
    });
    settle(cx);
    assert_eq!(ws.read_with(cx, |ws, _| ws.store.get(&id).unwrap().body), "before after");

    let mut restart = cx.expect_restart();
    ui(cx, win, |w, cx| w.click("open-settings", cx));
    ui(cx, win, |w, cx| w.scroll("settings", ScrollDelta::Pixels(point(px(0.), px(-3000.))), cx));
    ui(cx, win, |w, cx| w.click(("backup-restore", 0usize), cx));
    ui(cx, win, |w, cx| w.click("ok", cx));
    cx.run_until_parked();
    assert!(matches!(restart.try_recv(), Ok(Some(_))), "restore asks the app to restart");
    assert!(dir.join("restore-pending.json").exists());

    // The next start: the window goes, then main applies the marker before opening the database.
    ui(cx, win, |w, _| w.remove_window());
    cx.run_until_parked();
    let outcome = cognotez_core::backup::apply_pending_restore(&dir, chrono::Local::now().naive_local());
    assert!(outcome.restored && outcome.error.is_none(), "{:?}", outcome.error);
    let restored = Store::open(&dir.join("cognotez.db"), None).unwrap();
    assert_eq!(restored.get(&id).unwrap().body, "before");
    std::fs::remove_dir_all(&dir).ok();
}

#[gpui_kit::test]
fn export_all_writes_markdown_files(cx: &mut TestAppContext) {
    let s = store();
    note(&s, "Alpha", "apples", &[]);
    note(&s, "Beta", "bananas", &[]);
    let (win, _) = open(cx, s);
    let out = scratch();
    std::fs::create_dir_all(&out).unwrap();
    ui(cx, win, |w, cx| w.click("open-settings", cx));
    ui(cx, win, |w, cx| w.scroll("settings", ScrollDelta::Pixels(point(px(0.), px(-3000.))), cx));
    ui(cx, win, |w, cx| w.click("export-all", cx));
    cx.run_until_parked();
    let chosen = out.clone();
    cx.simulate_path_prompt_response(move |_| Some(vec![chosen]));
    cx.run_until_parked();
    assert_eq!(md_files(&out).len(), 2, "one .md per note");
    std::fs::remove_dir_all(&out).ok();
}

#[gpui_kit::test]
fn import_markdown_files_adds_notes(cx: &mut TestAppContext) {
    let (win, ws) = open(cx, store());
    let src = scratch();
    std::fs::create_dir_all(&src).unwrap();
    let (a, b) = (src.join("Alpha.md"), src.join("Beta.md"));
    std::fs::write(&a, "# Alpha\n\napples").unwrap();
    std::fs::write(&b, "# Beta\n\nbananas").unwrap();
    ui(cx, win, |w, cx| w.click("open-settings", cx));
    ui(cx, win, |w, cx| w.scroll("settings", ScrollDelta::Pixels(point(px(0.), px(-3000.))), cx));
    ui(cx, win, |w, cx| w.click("import-files", cx));
    cx.run_until_parked();
    cx.simulate_path_prompt_response(move |_| Some(vec![a, b]));
    cx.run_until_parked();
    let got = titles(cx, &ws);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.iter().any(|t| t.contains("Alpha")) && got.iter().any(|t| t.contains("Beta")), "{got:?}");
    std::fs::remove_dir_all(&src).ok();
}

#[gpui_kit::test]
fn import_from_v4_shows_a_summary(cx: &mut TestAppContext) {
    let (win, ws) = open(cx, store());
    let v4 = scratch();
    std::fs::create_dir_all(&v4).unwrap();
    std::fs::copy(fixture("v4-sync-plain.json"), v4.join("cognotez_data.json")).unwrap();
    ws.update(cx, |ws, _| {
        ws.v4_dir = Some(v4.clone());
        ws.secrets = Some(mock_secrets());
    });
    ui(cx, win, |w, cx| w.click("open-settings", cx));
    ui(cx, win, |w, cx| w.scroll("settings", ScrollDelta::Pixels(point(px(0.), px(-3000.))), cx));
    ui(cx, win, |w, cx| w.click("import-v4", cx));
    cx.run_until_parked();
    assert_eq!(titles(cx, &ws).len(), 2);
    ui(cx, win, |w, _| assert!(w.try_find("ok").is_some(), "the summary dialog is open"));
    std::fs::remove_dir_all(&v4).ok();
}

#[gpui_kit::test]
fn import_encrypted_file_asks_for_the_passphrase(cx: &mut TestAppContext) {
    let (win, ws) = open(cx, store());
    ws.update(cx, |ws, _| {
        ws.v4_dir = Some(scratch());
        ws.secrets = Some(mock_secrets());
    });
    ui(cx, win, |w, cx| w.click("open-settings", cx));
    ui(cx, win, |w, cx| w.scroll("settings", ScrollDelta::Pixels(point(px(0.), px(-3000.))), cx));
    ui(cx, win, |w, cx| w.click("import-file", cx));
    cx.run_until_parked();
    cx.simulate_path_prompt_response(move |_| Some(vec![fixture("v4-sync-encrypted.json")]));
    cx.run_until_parked();
    ui(cx, win, |w, cx| {
        assert!(w.try_find("import-passphrase").is_some(), "an encrypted file asks for its passphrase");
        w.click("import-passphrase", cx);
        w.input("wrong passphrase", cx);
        w.click("ok", cx);
    });
    cx.run_until_parked();
    ui(cx, win, |w, cx| {
        assert!(w.try_find("import-passphrase").is_some(), "a wrong passphrase asks again");
        w.click("import-passphrase", cx);
        w.input("correct horse battery", cx);
        w.click("ok", cx);
    });
    cx.run_until_parked();
    assert_eq!(titles(cx, &ws).len(), 2, "the right passphrase imports the notes");
}

// ---- Companion (AI) -------------------------------------------------------------------------
// A fake model server on 127.0.0.1 (core's, behind its `test-support` feature) and the mock keyring: no real network.

use cognotez_core::ai::fake::Fake;
use cognotez_core::ai::{self, AiConfigPatch, Provider, TaskKind};

/// Points the store's AI config at the fake server (Ollama's API, so nothing else on this machine is ever asked).
fn use_fake(s: &Store, fake: &Fake) {
    let base = format!("http://127.0.0.1:{}", fake.port);
    ai::set_config(s, AiConfigPatch { base_url: Some(base), model: Some("fake".into()), ..Default::default() }).unwrap();
}

/// A window on `s` with the mock keyring.
fn open_ai(cx: &mut TestAppContext, s: Store) -> (AnyWindowHandle, Entity<Workspace>) {
    let (win, ws) = open(cx, s);
    ws.update(cx, |ws, _| ws.secrets = Some(mock_secrets()));
    (win, ws)
}

/// The model runs on a real thread and a real socket: spin the executor until `done`.
fn wait(cx: &mut TestAppContext, what: &str, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    for _ in 0..500 {
        cx.executor().advance_clock(Duration::from_millis(30)); // the poll timer
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

fn thread_of(cx: &mut TestAppContext, ws: &Entity<Workspace>, id: &str) -> Vec<(String, String)> {
    let id = id.to_string();
    ws.read_with(cx, |ws, _| ai::thread(&ws.store, Some(&id)).unwrap().into_iter().map(|m| (format!("{:?}", m.role), m.content)).collect())
}

fn body(cx: &mut TestAppContext, ws: &Entity<Workspace>) -> String {
    ws.read_with(cx, |ws, cx| ws.tabs[0].body.read(cx).value().to_string())
}

/// The cursor in the note body, as after a click there.
fn focus_body(cx: &mut TestAppContext, win: AnyWindowHandle, ws: &Entity<Workspace>) {
    cx.update_window(win, |_, window, cx| ws.update(cx, |ws, cx| ws.tabs[0].body.update(cx, |s, cx| s.focus(window, cx)))).unwrap();
}

fn select(cx: &mut TestAppContext, ws: &Entity<Workspace>, range: std::ops::Range<usize>) {
    ws.update(cx, |ws, cx| ws.tabs[0].body.update(cx, |s, cx| s.set_selected_range(range, cx)));
}

/// Runs a palette action by typing part of its name.
fn palette(cx: &mut TestAppContext, win: AnyWindowHandle, query: &str) {
    ui(cx, win, |w, cx| {
        w.press("ctrl-k", cx);
        w.input(query, cx);
    });
    cx.run_until_parked();
    ui(cx, win, |w, cx| w.press("enter", cx));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn companion_chat_streams_a_reply_and_stores_it(cx: &mut TestAppContext) {
    let fake = Fake::start();
    let s = store();
    use_fake(&s, &fake);
    let id = note(&s, "Alpha", "apples", &[]);
    let (win, ws) = open_ai(cx, s);
    ui(cx, win, |w, cx| {
        w.click(("row", 0usize), cx);
        w.click("companion-toggle", cx);
    });
    ui(cx, win, |w, cx| {
        w.click("ai-input", cx);
        w.input("hello there", cx);
    });
    ui(cx, win, |w, cx| w.click("ai-send", cx));
    // The reply streams in chunks, 50 ms apart: the live text shows before the exchange is stored.
    wait(cx, "the first chunk", |cx| ws.read_with(cx, |ws, _| ws.ai.chat.as_ref().is_some_and(|c| c.running && !c.text.is_empty())));
    wait(cx, "the stored reply", |cx| ws.read_with(cx, |ws, _| ws.ai.chat.is_none() && ws.ai.thread.len() == 2));
    let want = [("User".to_string(), "hello there".to_string()), ("Assistant".to_string(), "Echo: hello there".to_string())];
    assert_eq!(thread_of(cx, &ws, &id), want);
    ui(cx, win, |w, _| assert_eq!(w.find(("ai-reply", 1usize)).label(), Some("Echo: hello there")));
    assert!(ws.read_with(cx, |ws, cx| ws.ai.input.read(cx).value().is_empty()), "the box is cleared on send");
    assert_eq!(ws.read_with(cx, |ws, _| ws.store.setting_get("ui.companion").unwrap()), Some(serde_json::json!(true)));
}

#[gpui_kit::test]
fn stop_cancels_the_request_and_stores_nothing(cx: &mut TestAppContext) {
    let fake = Fake::start();
    let s = store();
    use_fake(&s, &fake);
    let id = note(&s, "Alpha", "apples", &[]);
    let (win, ws) = open_ai(cx, s);
    ui(cx, win, |w, cx| {
        w.click(("row", 0usize), cx);
        w.click("companion-toggle", cx);
    });
    ui(cx, win, |w, cx| {
        w.click("ai-input", cx);
        w.input("SLOW please", cx); // the fake streams ticks for half a minute
    });
    ui(cx, win, |w, cx| w.click("ai-send", cx));
    wait(cx, "the first chunk", |cx| ws.read_with(cx, |ws, _| ws.ai.chat.as_ref().is_some_and(|c| !c.text.is_empty())));
    ui(cx, win, |w, cx| w.click("ai-stop", cx));
    assert!(ws.read_with(cx, |ws, _| ws.ai.chat.as_ref().is_some_and(|c| !c.running)), "the panel stops at once");
    // The request itself ends as cancelled: its last message arrives and clears the run.
    wait(cx, "the run to end", |cx| ws.read_with(cx, |ws, _| ws.ai.chat.as_ref().is_some_and(|c| c.run.is_none())));
    let (text, error) = ws.read_with(cx, |ws, _| ws.ai.chat.as_ref().map(|c| (c.text.clone(), c.error.clone())).unwrap());
    assert!(text.starts_with("tick0"), "{text:?}");
    assert_eq!(error, None, "a stop is not an error");
    assert!(thread_of(cx, &ws, &id).is_empty(), "a stopped answer is not stored");
}

#[gpui_kit::test]
fn ai_edit_is_reviewed_then_accepted_or_discarded(cx: &mut TestAppContext) {
    let fake = Fake::start();
    let s = store();
    use_fake(&s, &fake);
    let id = note(&s, "Alpha", "teh cat sat", &[]);
    let (win, ws) = open_ai(cx, s);
    ui(cx, win, |w, cx| w.click(("row", 0usize), cx));
    select(cx, &ws, 0..11);
    // Rewrite asks how first.
    palette(cx, win, "rewrite selection");
    ui(cx, win, |w, cx| {
        assert!(w.try_find("ai-prompt-input").is_some(), "rewrite asks for an instruction");
        w.click("ai-prompt-ok", cx);
    });
    wait(cx, "the proposal", |cx| ws.read_with(cx, |ws, _| ws.ai.edit.as_ref().is_some_and(|e| e.phase == crate::ai::Phase::Review)));
    assert_eq!(body(cx, &ws), "teh cat sat", "nothing changes before accept");
    ui(cx, win, |w, _| assert_eq!(w.find("ai-proposal").label(), Some("TEH cat sat (edited)")));
    ui(cx, win, |w, cx| w.press("ctrl-enter", cx));
    assert_eq!(body(cx, &ws), "TEH cat sat (edited)");
    settle(cx);
    assert_eq!(ws.read_with(cx, |ws, _| ws.store.get(&id).unwrap().body), "TEH cat sat (edited)", "the accepted text is saved");

    // A second run, discarded: the note stays as it was.
    focus_body(cx, win, &ws); // keys must work with the cursor in the editor
    select(cx, &ws, 0..3);
    palette(cx, win, "fix spelling");
    wait(cx, "the proposal", |cx| ws.read_with(cx, |ws, _| ws.ai.edit.as_ref().is_some_and(|e| e.phase == crate::ai::Phase::Review)));
    ui(cx, win, |w, cx| w.press("escape", cx));
    assert!(ws.read_with(cx, |ws, _| ws.ai.edit.is_none()));
    assert_eq!(body(cx, &ws), "TEH cat sat (edited)");

    // Text that changed while the model worked is never overwritten.
    select(cx, &ws, 0..3);
    palette(cx, win, "fix spelling");
    select(cx, &ws, 0..0);
    ui(cx, win, |w, cx| w.input("x", cx));
    assert!(body(cx, &ws).starts_with("xTEH"));
    wait(cx, "the edit to end", |cx| ws.read_with(cx, |ws, _| ws.ai.edit.as_ref().is_none_or(|e| e.phase == crate::ai::Phase::Review)));
    ws.read_with(cx, |ws, _| assert!(ws.ai.edit.is_none(), "an answer for text that moved is dropped"));
}

#[gpui_kit::test]
fn tag_suggestions_are_picked_then_added(cx: &mut TestAppContext) {
    let fake = Fake::start();
    let s = store();
    use_fake(&s, &fake);
    let id = note(&s, "Alpha", "apples and pears", &["fruit"]);
    let (win, ws) = open_ai(cx, s);
    ui(cx, win, |w, cx| {
        w.click(("row", 0usize), cx);
        w.click("companion-toggle", cx);
    });
    ui(cx, win, |w, cx| w.click("ai-tags", cx));
    wait(cx, "the tag picker", |cx| {
        let mut shown = false;
        ui(cx, win, |w, _| shown = w.try_find("ai-tags-add").is_some());
        shown
    });
    ui(cx, win, |w, cx| w.click(("ai-tag", 1usize), cx)); // drop "test"
    ui(cx, win, |w, cx| w.click("ai-tags-add", cx));
    cx.run_until_parked();
    assert_eq!(ws.read_with(cx, |ws, _| ws.store.get(&id).unwrap().tags), ["fake", "fruit"]);
}

#[gpui_kit::test]
fn settings_ai_saves_the_config_and_tests_the_connection(cx: &mut TestAppContext) {
    let fake = Fake::start();
    let s = store();
    use_fake(&s, &fake); // Ollama, pointed at the fake: no other server is ever asked
    let (win, ws) = open_ai(cx, s);
    ui(cx, win, |w, cx| w.click("open-settings", cx));
    ui(cx, win, |w, cx| w.scroll("settings", ScrollDelta::Pixels(point(px(0.), px(-300.))), cx));
    // Custom keeps the address; the fake's OpenAI-style API lives under /v1.
    ui(cx, win, |w, cx| w.click(("ai-provider", 4usize), cx));
    cx.run_until_parked();
    ui(cx, win, |w, cx| {
        w.click("ai-base-url", cx);
        w.press("ctrl-a", cx);
        w.input(&format!("http://127.0.0.1:{}/v1", fake.port), cx);
        w.press("enter", cx);
    });
    wait(cx, "the model list", |cx| ws.read_with(cx, |ws, _| ws.ai.models.iter().map(|m| m.id.as_str()).eq(["fake", "fake-large"])));
    ui(cx, win, |w, cx| w.click("ai-model-select", cx));
    ui(cx, win, |w, cx| w.press("down", cx));
    ui(cx, win, |w, cx| w.press("enter", cx));
    cx.run_until_parked();
    ui(cx, win, |w, cx| w.click("ai-test", cx));
    wait(cx, "the test result", |cx| ws.read_with(cx, |ws, _| ws.ai.form.result.is_some()));
    ui(cx, win, |w, _| assert_eq!(w.find("ai-test-result").label(), Some("Connected. fake is ready, running on this computer.")));
    let cfg = ws.read_with(cx, |ws, _| ai::get_config(&ws.store).unwrap());
    assert_eq!((cfg.provider, cfg.base_url, cfg.model), (Provider::Custom, format!("http://127.0.0.1:{}/v1", fake.port), "fake".to_string()));

    // The key goes to the keyring and is only ever shown as "saved".
    ui(cx, win, |w, cx| {
        w.click("ai-key", cx);
        w.input("sk-secret", cx);
        w.press("enter", cx);
    });
    ui(cx, win, |w, _| assert!(w.try_find("ai-key-saved").is_some() && w.try_find("ai-key").is_none()));
    assert_eq!(ws.update(cx, |ws, _| ws.secrets().get(cognotez_core::model::SecretName::AiApiKey).unwrap()).as_deref(), Some("sk-secret"));
    ui(cx, win, |w, cx| w.click("ai-key-remove", cx));
    assert_eq!(ws.update(cx, |ws, _| ws.secrets().get(cognotez_core::model::SecretName::AiApiKey).unwrap()), None);
}

#[gpui_kit::test]
fn locked_notes_get_no_ai(cx: &mut TestAppContext) {
    let fake = Fake::start();
    let s = store();
    use_fake(&s, &fake);
    let id = note(&s, "Secret", "hidden words", &[]);
    let (win, ws) = open_ai(cx, s);
    ui(cx, win, |w, cx| {
        w.click(("row", 0usize), cx);
        w.click("lock", cx);
    });
    cx.run_until_parked();
    ui(cx, win, |w, cx| {
        w.input("password-22", cx);
        w.click("pw-confirm", cx);
        w.input("password-22", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    assert_eq!(ws.read_with(cx, |ws, _| ws.store.get(&id).unwrap().unlocked), Some(true), "locked, key held");
    let labels = ws.read_with(cx, |ws, _| ws.palette_labels());
    assert!(!labels.iter().any(|l| l.contains("Summarize") || l.contains("Rewrite") || l.contains("Suggest tags")), "{labels:?}");
    assert!(labels.iter().any(|l| l.contains("Companion")), "the panel itself can still be toggled");
    ui(cx, win, |w, cx| w.click("companion-toggle", cx));
    // Even asked directly, nothing is sent: the UI refuses, and so does core.
    cx.update_window(win, |_, window, cx| {
        ws.update(cx, |ws, cx| {
            ws.run_quick(TaskKind::Summarize, window, cx);
            ws.ask_edit(crate::ai::EditKind::Fix, window, cx);
            assert!(ws.ai.quick.is_empty() && ws.ai.edit.is_none());
        })
    })
    .unwrap();
    let refused = ws.update(cx, |ws, _| {
        let req = ai::AiRequest { kind: TaskKind::Summarize, note_id: Some(id.clone()), text: "x".into(), input: None, research: false };
        ai::prepare(&ws.store, ws.secrets.as_ref().unwrap(), req).err().map(|e| e.to_string())
    });
    assert_eq!(refused.as_deref(), Some("note is locked"));
    assert_eq!(fake.state().count, 0, "the model server was never asked");
}

#[gpui_kit::test]
fn switching_notes_cancels_the_running_chat(cx: &mut TestAppContext) {
    let fake = Fake::start();
    let s = store();
    use_fake(&s, &fake);
    let a = note(&s, "Alpha", "apples", &[]);
    note(&s, "Beta", "bananas", &[]);
    let (win, ws) = open_ai(cx, s);
    ui(cx, win, |w, cx| {
        w.click(("row", 1usize), cx); // Alpha
        w.click("companion-toggle", cx);
    });
    ui(cx, win, |w, cx| {
        w.click("ai-input", cx);
        w.input("SLOW please", cx);
    });
    ui(cx, win, |w, cx| w.click("ai-send", cx));
    wait(cx, "the first chunk", |cx| ws.read_with(cx, |ws, _| ws.ai.chat.as_ref().is_some_and(|c| !c.text.is_empty())));
    ui(cx, win, |w, cx| w.click(("row", 0usize), cx)); // Beta
    ui(cx, win, |_, _| {});
    assert!(ws.read_with(cx, |ws, _| ws.ai.chat.is_none()), "the thread moved on, so its request is cancelled");
    assert!(thread_of(cx, &ws, &a).is_empty());
}

// ---- Claude (subscription) --------------------------------------------------------------------
// A fake `claude` script (core's, behind `test-support`): the real CLI is never run.

use cognotez_core::ai::fake::FakeClaude;

const SIGNED_IN: &str = r#"{"loggedIn":true,"authMethod":"claude.ai","email":"me@example.com","subscriptionType":"pro"}"#;

/// A window whose store already uses the Claude provider and whose CLI is `fake`.
fn open_claude(cx: &mut TestAppContext, s: Store, fake: &FakeClaude) -> (AnyWindowHandle, Entity<Workspace>) {
    ai::set_config(&s, AiConfigPatch { provider: Some(Provider::ClaudeCode), ..Default::default() }).unwrap();
    let (win, ws) = open_ai(cx, s);
    let env = fake.env();
    ws.update(cx, |ws, _| ws.claude = env);
    (win, ws)
}

fn open_ai_settings(cx: &mut TestAppContext, win: AnyWindowHandle) {
    ui(cx, win, |w, cx| w.click("open-settings", cx));
    ui(cx, win, |w, cx| w.scroll("settings", ScrollDelta::Pixels(point(px(0.), px(-300.))), cx));
}

fn account_label(cx: &mut TestAppContext, win: AnyWindowHandle) -> Option<String> {
    let mut label = None;
    ui(cx, win, |w, _| label = w.try_find("ai-claude-account").and_then(|e| e.label().map(String::from)));
    label
}

#[gpui_kit::test]
fn claude_settings_show_the_account_hide_the_key_and_test_the_connection(cx: &mut TestAppContext) {
    let fake = FakeClaude::new();
    fake.status(SIGNED_IN);
    let s = store();
    let (win, ws) = open_ai(cx, s);
    let env = fake.env();
    ws.update(cx, |ws, _| ws.claude = env);
    open_ai_settings(cx, win);
    ui(cx, win, |w, _| assert!(w.try_find("ai-base-url").is_some() && w.try_find("ai-claude-account").is_none()));
    ui(cx, win, |w, cx| w.click(("ai-provider", 5usize), cx));
    wait(cx, "the account", |cx| ws.read_with(cx, |ws, _| ws.ai.form.claude.auth.is_some()));
    ui(cx, win, |_, _| {});
    assert_eq!(account_label(cx, win).as_deref(), Some("Signed in as me@example.com · Pro plan"));
    ui(cx, win, |w, _| {
        assert!(w.try_find("ai-base-url").is_none() && w.try_find("ai-key").is_none() && w.try_find("ai-key-save").is_none(), "no address or key for Claude");
        assert!(w.try_find("ai-claude-sign-out").is_some() && w.try_find("ai-claude-sign-in").is_none());
    });
    let cfg = ws.read_with(cx, |ws, _| ai::get_config(&ws.store).unwrap());
    assert_eq!((cfg.provider, cfg.model.as_str(), cfg.context_tokens), (Provider::ClaudeCode, "", 200_000));
    ui(cx, win, |w, cx| w.click("ai-test", cx));
    wait(cx, "the test result", |cx| ws.read_with(cx, |ws, _| ws.ai.form.result.is_some()));
    ui(cx, win, |w, _| assert_eq!(w.find("ai-test-result").label(), Some("Connected. Claude (Pro plan) is ready, on a remote server.")));
    // Sign out: the fake flips its status.
    ui(cx, win, |w, cx| w.click("ai-claude-sign-out", cx));
    wait(cx, "signing out", |cx| ws.read_with(cx, |ws, _| ws.ai.form.claude.auth.as_ref().is_some_and(|a| !a.logged_in)));
    ui(cx, win, |w, _| assert!(w.try_find("ai-claude-sign-in").is_some() && w.try_find("ai-claude-sign-out").is_none()));
    assert_eq!(fake.read("auth-args.bin").split('\0').nth(1), Some("status"));
}

#[gpui_kit::test]
fn claude_chat_streams_through_the_cli_and_shows_the_usage_line(cx: &mut TestAppContext) {
    let fake = FakeClaude::new();
    fake.reply("claude-haiku-5-5", &["Hello ", "there"]);
    let s = store();
    let id = note(&s, "Alpha", "apples are red", &[]);
    let (win, ws) = open_claude(cx, s, &fake);
    ui(cx, win, |w, cx| {
        w.click(("row", 0usize), cx);
        w.click("companion-toggle", cx);
    });
    ui(cx, win, |w, _| assert!(w.try_find("ai-usage").is_none(), "no usage before the first reply"));
    ui(cx, win, |w, cx| {
        w.click("ai-input", cx);
        w.input("what colour?", cx);
    });
    ui(cx, win, |w, cx| w.click("ai-send", cx));
    wait(cx, "the stored reply", |cx| ws.read_with(cx, |ws, _| ws.ai.chat.is_none() && ws.ai.thread.len() == 2));
    let want = [("User".to_string(), "what colour?".to_string()), ("Assistant".to_string(), "Hello there".to_string())];
    assert_eq!(thread_of(cx, &ws, &id), want);
    assert_eq!(ws.read_with(cx, |ws, _| ws.ai.thread[1].model.clone()).as_deref(), Some("claude-haiku-5-5"));
    ui(cx, win, |w, _| assert_eq!(w.find("ai-usage").label(), Some("5-hour limit: 5% used · Weekly: 69% used")));
    let stdin = fake.read("stdin.txt");
    assert!(stdin.contains("apples are red") && stdin.contains("what colour?"));
    assert!(!fake.args().join(" ").contains("apples"), "the note never reaches argv");
}

#[gpui_kit::test]
fn claude_signed_out_offers_sign_in_with_the_browser_link_as_a_fallback(cx: &mut TestAppContext) {
    let fake = FakeClaude::new();
    fake.status(r#"{"loggedIn":false,"authMethod":"none"}"#).set("status.code", "1");
    fake.set("login.txt", "Opening browser to sign in…\nIf the browser didn't open, visit:\nhttps://claude.ai/oauth/authorize?abc\n");
    let (win, ws) = open_claude(cx, store(), &fake);
    open_ai_settings(cx, win);
    wait(cx, "the status", |cx| ws.read_with(cx, |ws, _| ws.ai.form.claude.auth.is_some()));
    ui(cx, win, |w, _| assert!(w.try_find("ai-claude-sign-in").is_some() && w.try_find("ai-claude-sign-out").is_none()));
    ui(cx, win, |w, cx| w.click("ai-claude-sign-in", cx));
    wait(cx, "the link", |cx| ws.read_with(cx, |ws, _| ws.ai.form.claude.url.is_some()));
    ui(cx, win, |_, _| {});
    assert_eq!(account_label(cx, win).as_deref(), Some("Waiting for your browser…"));
    ui(cx, win, |w, cx| w.click("ai-claude-link", cx));
    assert_eq!(cx.opened_url().as_deref(), Some("https://claude.ai/oauth/authorize?abc"));
    ui(cx, win, |w, cx| w.click("ai-claude-cancel", cx));
    ui(cx, win, |w, _| assert!(w.try_find("ai-claude-sign-in").is_some() && w.try_find("ai-claude-cancel").is_none()));
    assert!(ws.read_with(cx, |ws, _| ws.ai.form.claude.login.is_none()));
}

#[gpui_kit::test]
fn claude_missing_from_this_computer_links_to_the_download(cx: &mut TestAppContext) {
    let fake = FakeClaude::new();
    let (win, ws) = open_claude(cx, store(), &fake);
    ws.update(cx, |ws, _| ws.claude.bin = Some(fake.dir.join("nope")));
    open_ai_settings(cx, win);
    wait(cx, "the status", |cx| ws.read_with(cx, |ws, _| ws.ai.form.claude.auth.is_some()));
    ui(cx, win, |_, _| {});
    assert_eq!(account_label(cx, win).as_deref(), Some("Claude Code isn't installed"));
    ui(cx, win, |w, cx| w.click("ai-claude-install", cx));
    assert_eq!(cx.opened_url().as_deref(), Some("https://claude.com/claude-code"));
}

#[gpui_kit::test]
fn claude_model_dropdown_lists_the_cli_models_and_the_pick_reaches_the_next_chat(cx: &mut TestAppContext) {
    let fake = FakeClaude::new();
    fake.status(SIGNED_IN).models(cognotez_core::ai::fake::sample_models()).reply("claude-opus-4-8", &["Done."]);
    let s = store();
    note(&s, "Alpha", "apples are red", &[]);
    let (win, ws) = open_claude(cx, s, &fake);
    open_ai_settings(cx, win);
    ui(cx, win, |w, cx| w.click("ai-refresh-models", cx));
    wait(cx, "the model list", |cx| ws.read_with(cx, |ws, _| ws.ai.models.len() == 5));
    // The request the CLI got: one initialize, no prompt.
    assert!(fake.read("init-stdin.txt").contains("\"subtype\":\"initialize\""));
    // Names, not ids, with the default entry standing for "no model".
    let names = ws.read_with(cx, |ws, _| ws.ai.models.iter().map(|m| ws.ai.model_label(&m.id)).collect::<Vec<_>>());
    assert_eq!(names, ["Default (recommended)", "Opus 5.5", "Opus 4.8", "Sonnet 4.6", "Fable 5.1"]);
    let picked = |cx: &mut TestAppContext| ws.read_with(cx, |ws, cx| ws.ai.form.model_select.read(cx).selected_value().cloned());
    assert_eq!(picked(cx).as_deref(), Some("default"));

    // Open the dropdown and move to Opus 4.8: Default, Opus 5.5, Opus 4.8.
    ui(cx, win, |w, cx| w.click("ai-model-select", cx));
    ui(cx, win, |w, cx| w.press("down", cx));
    ui(cx, win, |w, cx| w.press("down", cx));
    ui(cx, win, |w, cx| w.press("enter", cx));
    cx.run_until_parked();
    ui(cx, win, |_, _| {});
    let cfg = ws.read_with(cx, |ws, _| ai::get_config(&ws.store).unwrap());
    assert_eq!((cfg.provider, cfg.model.as_str()), (Provider::ClaudeCode, "claude-opus-4-8"));
    assert_eq!(picked(cx).as_deref(), Some("claude-opus-4-8"));
    let typed = ws.read_with(cx, |ws, cx| ws.ai.form.model.read(cx).value().to_string());
    assert_eq!(typed, "claude-opus-4-8", "the id stays editable");

    // The Companion and the palette say "Opus 4.8", not the id.
    ui(cx, win, |w, cx| w.scroll("settings", ScrollDelta::Pixels(point(px(0.), px(600.))), cx));
    ui(cx, win, |w, cx| w.click("settings-back", cx));
    ui(cx, win, |w, cx| {
        w.click(("row", 0usize), cx);
        w.click("companion-toggle", cx);
    });
    ui(cx, win, |w, cx| w.click("ai-model-pill", cx));
    cx.run_until_parked();
    let labels = ws.read_with(cx, |ws, _| ws.palette_labels());
    assert_eq!(labels, ["Default (recommended)", "Opus 5.5", "Opus 4.8", "Sonnet 4.6", "Fable 5.1"]);
    ui(cx, win, |w, cx| w.press("escape", cx));

    // The next chat runs with that model.
    ui(cx, win, |w, cx| {
        w.click("ai-input", cx);
        w.input("hello", cx);
    });
    ui(cx, win, |w, cx| w.click("ai-send", cx));
    wait(cx, "the reply", |cx| ws.read_with(cx, |ws, _| ws.ai.chat.is_none() && ws.ai.thread.len() == 2));
    assert!(fake.args().windows(2).any(|a| a == ["--model", "claude-opus-4-8"]), "{:?}", fake.args());

    // Back to Default: no model is stored.
    cx.update_window(win, |_, window, cx| ws.update(cx, |ws, cx| ws.set_model("default", window, cx))).unwrap();
    assert_eq!(ws.read_with(cx, |ws, _| ai::get_config(&ws.store).unwrap().model), "");
    assert_eq!(ws.read_with(cx, |ws, _| ws.ai.model_label("")), "Default (recommended)");
}

#[gpui_kit::test]
fn claude_effort_row_follows_the_model_and_the_pick_reaches_the_next_chat(cx: &mut TestAppContext) {
    let fake = FakeClaude::new();
    fake.status(SIGNED_IN).models(cognotez_core::ai::fake::sample_models()).reply("claude-opus-5-5", &["Done."]);
    let s = store();
    note(&s, "Alpha", "apples are red", &[]);
    let (win, ws) = open_claude(cx, s, &fake);
    open_ai_settings(cx, win);
    ui(cx, win, |w, cx| w.click("ai-refresh-models", cx));
    wait(cx, "the model list", |cx| ws.read_with(cx, |ws, _| ws.ai.models.len() == 5));
    // Option i of the Effort row is "ai-effort" child i; None when the row is hidden.
    let option = |cx: &mut TestAppContext, i: usize| {
        let mut found = false;
        ui(cx, win, |w, _| found = w.try_find(("ai-effort", i)).is_some());
        found
    };
    let cfg = |cx: &mut TestAppContext| ws.read_with(cx, |ws, _| ai::get_config(&ws.store).unwrap());

    // Default takes effort: Default plus all five levels.
    assert!(option(cx, 5) && !option(cx, 6), "Default + five levels");
    // Opus 5.5 takes only low and high: Default, Low, High.
    ui(cx, win, |w, cx| w.click("ai-model-select", cx));
    ui(cx, win, |w, cx| w.press("down", cx));
    ui(cx, win, |w, cx| w.press("enter", cx));
    cx.run_until_parked();
    ui(cx, win, |_, _| {});
    assert_eq!(cfg(cx).model, "opus");
    assert!(option(cx, 2) && !option(cx, 3), "Default, Low, High only");

    // Pick High: saved, and the next chat passes it to the CLI.
    ui(cx, win, |w, cx| w.click(("ai-effort", 2usize), cx));
    ui(cx, win, |_, _| {});
    assert_eq!(cfg(cx).effort, "high");
    ui(cx, win, |w, cx| w.scroll("settings", ScrollDelta::Pixels(point(px(0.), px(600.))), cx));
    ui(cx, win, |w, cx| w.click("settings-back", cx));
    ui(cx, win, |w, cx| {
        w.click(("row", 0usize), cx);
        w.click("companion-toggle", cx);
    });
    ui(cx, win, |w, cx| {
        w.click("ai-input", cx);
        w.input("hello", cx);
    });
    ui(cx, win, |w, cx| w.click("ai-send", cx));
    wait(cx, "the reply", |cx| ws.read_with(cx, |ws, _| ws.ai.chat.is_none() && ws.ai.thread.len() == 2));
    assert!(fake.args().windows(2).any(|a| a == ["--effort", "high"]), "{:?}", fake.args());

    // Opus 4.8 takes no effort: the row is hidden and the saved effort is reset.
    cx.update_window(win, |_, window, cx| ws.update(cx, |ws, cx| ws.set_model("claude-opus-4-8", window, cx))).unwrap();
    open_ai_settings(cx, win);
    assert_eq!(cfg(cx).model, "claude-opus-4-8");
    assert_eq!(cfg(cx).effort, "");
    assert!(!option(cx, 0), "the row is hidden");
}

#[test]
fn model_choices_search_by_name_id_and_description() {
    use crate::settings_ai::ModelChoice;
    use gpui_kit::component::select::SelectItem;
    let m = ModelChoice::new("claude-opus-4-8", "Opus 4.8", Some("For complex work".into()));
    for q in ["opus", "OPUS 4.8", "4-8", "complex", "opus work", ""] {
        assert!(m.matches(q), "{q}");
    }
    for q in ["sonnet", "opus 5"] {
        assert!(!m.matches(q), "{q}");
    }
}
