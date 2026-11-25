//! The main window: sidebar (filters, tags, list), tabs, the open note, status bar.
//! One entity owns the state; child entities exist only where gpui-component needs them (inputs, editors).
use crate::i18n::{relative_time, t};
use crate::note_view::Doc;
use cognotez_core::Store;
use cognotez_core::model::{ListFilter, NoteInput, NotePatch, NoteSummary, Tag};
use cognotez_core::text::{TagRow, merge_tags, tag_rows};
use gpui_kit::component::WindowExt;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, Icon, Selectable, Sizable, h_flex, v_flex};
use gpui_kit::TestSupportExt;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

actions!(cognotez, [NewNote, TogglePalette, CloseTab, NextTab, PrevTab, SaveNow, Back, ToggleCompanion, AcceptAi]);

pub const MOD: &str = if cfg!(target_os = "macos") { "⌘" } else { "Ctrl" };
const MAX_TABS: usize = 8;
const SAVE_DELAY: Duration = Duration::from_millis(400);
const SIDE_W: f32 = 284.;

/// Cmd on macOS, Ctrl elsewhere.
#[cfg(target_os = "macos")]
macro_rules! m {
    ($k:literal) => {
        concat!("cmd-", $k)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! m {
    ($k:literal) => {
        concat!("ctrl-", $k)
    };
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(m!("n"), NewNote, None),
        KeyBinding::new(m!("k"), TogglePalette, None),
        KeyBinding::new("escape", Back, Some("Workspace")),
        KeyBinding::new(m!("w"), CloseTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
        KeyBinding::new(m!("s"), SaveNow, None),
        KeyBinding::new(m!("j"), ToggleCompanion, None),
        KeyBinding::new(m!("enter"), AcceptAi, Some("Workspace")),
    ]);
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub struct Workspace {
    pub(crate) store: Rc<Store>,
    /// The data folder: backups, media.
    pub(crate) dir: PathBuf,
    /// Where the Claude Code CLI is and runs (Claude (subscription) provider). Tests point it at a fake script.
    pub(crate) claude: cognotez_core::ai::claude::ClaudeEnv,
    /// Where v4 data is read from; tests point it at a scratch folder.
    pub(crate) v4_dir: Option<PathBuf>,
    /// Keyring for v4 imports; None means the platform's. Tests set a mock.
    pub(crate) secrets: Option<cognotez_core::secrets::Secrets>,
    pub(crate) focus: FocusHandle,
    pub(crate) filter: ListFilter,
    pub(crate) palette: crate::palette::Palette,
    pub(crate) settings: crate::settings::Settings,
    pub(crate) ai: crate::ai::Ai,
    pub(crate) all: Vec<NoteSummary>,
    trash: Vec<NoteSummary>,
    tags: Vec<Tag>,
    tag_rows: Vec<TagRow>,
    visible: Vec<NoteSummary>,
    tags_open: bool,
    pub(crate) tabs: Vec<Doc>,
    pub(crate) current: Option<usize>,
    pub(crate) error: Option<String>,
    pub(crate) now: i64,
    /// Last written `ui.tabs` / `ui.current`, so the session is only written when it changes.
    session: (Vec<String>, Option<String>),
    _subs: Vec<Subscription>,
    _tick: Task<()>,
}

impl Workspace {
    pub fn new(store: Store, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let palette = crate::palette::Palette::new(window, cx);
        let settings = crate::settings::Settings::new(&store, window, cx);
        let ai = crate::ai::Ai::new(&store, window, cx);
        let subs = vec![
            // Save whatever is pending when the window loses focus, like v5's blur flush.
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.flush_all(cx);
                }
            }),
            cx.observe_window_appearance(window, |this, window, cx| {
                let pref = this.setting_str("ui.theme").unwrap_or_default();
                crate::theme::apply(&pref, window, cx);
            }),
        ];
        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_, cx| {
            weak.update(cx, |this, cx| this.flush_all(cx)).ok();
            true
        });
        // Relative times move on their own, and idle keys are swept (v5's 30 s auto-lock check).
        let tick = cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(30)).await;
            if this.update_in(cx, |this, window, cx| {
                this.now = now_ms();
                this.sweep_locks(window, cx);
                cx.notify();
            })
            .is_err()
            {
                break;
            }
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut this = Self {
            store: Rc::new(store),
            claude: cognotez_core::ai::claude::ClaudeEnv::new(&dir),
            dir,
            v4_dir: cognotez_core::import::v4_local::default_v4_dir(),
            secrets: None,
            focus,
            filter: ListFilter::All,
            palette,
            settings,
            ai,
            all: vec![],
            trash: vec![],
            tags: vec![],
            tag_rows: vec![],
            visible: vec![],
            tags_open: true,
            tabs: vec![],
            current: None,
            error: None,
            now: now_ms(),
            session: (vec![], None),
            _subs: subs,
            _tick: tick,
        };
        this.reload(cx);
        this.restore_session(window, cx);
        // Screenshots in a headless compositor can't press keys: COGNOTEZ_DEBUG_OPEN=palette|settings|settings-ai|settings-model|companion|companion-chat (debug builds only).
        #[cfg(debug_assertions)]
        match std::env::var("COGNOTEZ_DEBUG_OPEN").as_deref() {
            Ok("palette") => this.toggle_palette(window, cx),
            Ok("settings") => this.open_settings(window, cx),
            Ok("settings-ai") => {
                this.open_settings(window, cx);
                this.settings.scroll.set_offset(point(px(0.), px(-300.)));
                this.test_connection(window, cx);
            }
            Ok("settings-model") => {
                // The model dropdown, open once the list has loaded: focus it and press Down, as a keyboard user would.
                this.open_settings(window, cx);
                this.settings.scroll.set_offset(point(px(0.), px(-300.)));
                cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(1500)).await;
                    this.update_in(cx, |ws, window, cx| ws.ai.form.model_select.update(cx, |s, cx| s.focus(window, cx))).ok();
                    cx.update(|window, cx| window.dispatch_keystroke(Keystroke::parse("down").unwrap(), cx)).ok();
                })
                .detach();
            }
            Ok("companion") => this.toggle_companion(window, cx),
            Ok("companion-chat") => {
                this.toggle_companion(window, cx);
                this.ai.input.update(cx, |s, cx| s.set_value("Plan my Lisbon trip in two short steps.", window, cx));
                this.send_chat(window, cx);
            }
            _ => {}
        }
        this
    }

    /// Reopens what was open last time (settings `ui.tabs`, `ui.current`, like v5). Deleted notes are skipped quietly.
    fn restore_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let get = |key: &str| self.store.setting_get(key).ok().flatten();
        let ids: Vec<String> = match get("ui.tabs") {
            Some(serde_json::Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(String::from)).take(MAX_TABS).collect(),
            _ => vec![],
        };
        let current = get("ui.current").and_then(|v| v.as_str().map(String::from));
        for id in &ids {
            if let Ok(note) = self.store.get(id) {
                let doc = Doc::new(note, window, cx);
                self.tabs.push(doc);
            }
        }
        self.current = current.and_then(|c| self.doc_index(&c)).or(if self.tabs.is_empty() { None } else { Some(0) });
        self.session = (self.tabs.iter().map(|d| d.note.id.clone()).collect(), self.current_id());
    }

    pub(crate) fn current_id(&self) -> Option<String> {
        self.current.and_then(|c| self.tabs.get(c)).map(|d| d.note.id.clone())
    }

    /// Writes `ui.tabs` / `ui.current` when they changed.
    fn remember(&mut self) {
        let now = (self.tabs.iter().map(|d| d.note.id.clone()).collect::<Vec<_>>(), self.current_id());
        if now == self.session {
            return;
        }
        let _ = self.store.setting_set("ui.tabs", &serde_json::json!(now.0));
        let _ = self.store.setting_set("ui.current", &serde_json::json!(now.1));
        self.session = now;
    }

    pub(crate) fn setting_str(&self, key: &str) -> Option<String> {
        self.store.setting_get(key).ok().flatten().and_then(|v| v.as_str().map(String::from))
    }

    pub(crate) fn fail(&mut self, e: impl std::fmt::Display, cx: &mut Context<Self>) {
        self.error = Some(e.to_string());
        cx.notify();
    }

    /// Re-reads every list from the store. Cheap: one query per list, and the window shows at most a few thousand rows.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let result = (|| -> anyhow::Result<()> {
            self.all = store.list(&ListFilter::All)?;
            self.trash = store.list(&ListFilter::Trash)?;
            self.tags = store.tags()?;
            self.tag_rows = tag_rows(self.tags.iter().map(|t| t.name.as_str()), self.all.iter().map(|n| n.tags.as_slice()));
            self.visible = match &self.filter {
                ListFilter::All => self.all.clone(),
                ListFilter::Pinned => self.all.iter().filter(|n| n.pinned).cloned().collect(),
                ListFilter::Trash => self.trash.clone(),
                f @ ListFilter::Tag(_) => store.list(f)?,
            };
            Ok(())
        })();
        if let Err(e) = result {
            self.error = Some(e.to_string());
        }
        cx.notify();
    }

    pub(crate) fn set_filter(&mut self, filter: ListFilter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.settings.open = false;
        self.reload(cx);
    }

    // ---------- tabs ----------

    pub(crate) fn open(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.open = false;
        if let Some(i) = self.tabs.iter().position(|d| d.note.id == id) {
            self.current = Some(i);
            cx.notify();
            return;
        }
        let note = match self.store.get(id) {
            Ok(n) => n,
            Err(e) => return self.fail(e, cx),
        };
        let doc = Doc::new(note, window, cx);
        self.tabs.push(doc);
        self.current = Some(self.tabs.len() - 1);
        if self.tabs.len() > MAX_TABS {
            self.close(0, cx); // the oldest tab; never the one just opened
        }
        cx.notify();
    }

    pub(crate) fn close(&mut self, i: usize, cx: &mut Context<Self>) {
        if i >= self.tabs.len() {
            return;
        }
        let id = self.tabs[i].note.id.clone();
        self.flush(&id, cx);
        self.tabs.remove(i);
        self.current = match self.current {
            _ if self.tabs.is_empty() => None,
            Some(c) if c > i || c == self.tabs.len() => Some(c - 1),
            c => c,
        };
        cx.notify();
    }

    fn cycle(&mut self, step: isize, cx: &mut Context<Self>) {
        if let Some(c) = self.current {
            let n = self.tabs.len() as isize;
            self.current = Some(((c as isize + step).rem_euclid(n)) as usize);
            cx.notify();
        }
    }

    pub(crate) fn doc_index(&self, id: &str) -> Option<usize> {
        self.tabs.iter().position(|d| d.note.id == id)
    }

    // ---------- saving ----------

    pub(crate) fn schedule_save(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(i) = self.doc_index(id) else { return };
        let id = id.to_string();
        self.tabs[i].pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update(cx, |this, cx| this.flush(&id, cx)).ok();
        }));
        cx.notify();
    }

    /// Saves now. Text is never dropped: on failure the doc stays dirty and the next edit or flush retries.
    pub(crate) fn flush(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(i) = self.doc_index(id) else { return };
        let doc = &mut self.tabs[i];
        doc.pending = None;
        let Some(patch) = doc.patch(cx) else { return };
        match self.store.save(patch) {
            Ok(note) => {
                self.tabs[i].saved(note, cx);
                self.error = None;
                self.reload(cx);
            }
            Err(e) => {
                self.tabs[i].failed = true;
                self.fail(e, cx);
            }
        }
    }

    pub(crate) fn flush_all(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self.tabs.iter().map(|d| d.note.id.clone()).collect();
        for id in ids {
            self.flush(&id, cx);
        }
    }

    // ---------- note actions ----------

    pub(crate) fn new_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tags = match &self.filter {
            ListFilter::Tag(t) => Some(vec![t.clone()]),
            _ => None,
        };
        if matches!(self.filter, ListFilter::Trash) {
            self.filter = ListFilter::All;
        }
        match self.store.create(NoteInput { tags, ..Default::default() }) {
            Ok(n) => {
                self.reload(cx);
                self.open(&n.id, window, cx);
                if let Some(doc) = self.current.and_then(|c| self.tabs.get(c)) {
                    doc.title.update(cx, |s, cx| s.focus(window, cx));
                }
            }
            Err(e) => self.fail(e, cx),
        }
    }

    /// Applies a metadata patch (pin, tags) and refreshes the open doc's copy of the note.
    pub(crate) fn patch_meta(&mut self, patch: NotePatch, cx: &mut Context<Self>) {
        let id = patch.id.clone();
        self.flush(&id, cx);
        match self.store.save(patch) {
            Ok(note) => {
                if let Some(i) = self.doc_index(&id) {
                    self.tabs[i].note.tags = note.tags;
                    self.tabs[i].note.pinned = note.pinned;
                    self.tabs[i].note.updated_at = note.updated_at;
                }
                self.reload(cx);
            }
            Err(e) => self.fail(e, cx),
        }
    }

    pub(crate) fn add_tags(&mut self, id: &str, names: &[String], cx: &mut Context<Self>) {
        let Some(i) = self.doc_index(id) else { return };
        let add: Vec<&str> = names.iter().map(String::as_str).collect();
        let tags = merge_tags(&self.tabs[i].note.tags, &add);
        self.patch_meta(NotePatch { id: id.into(), tags: Some(tags), ..Default::default() }, cx);
    }

    pub(crate) fn remove_tag(&mut self, id: &str, tag: &str, cx: &mut Context<Self>) {
        let Some(i) = self.doc_index(id) else { return };
        let tags = self.tabs[i].note.tags.iter().filter(|t| *t != tag).cloned().collect();
        self.patch_meta(NotePatch { id: id.into(), tags: Some(tags), ..Default::default() }, cx);
    }

    pub(crate) fn toggle_pin(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(i) = self.doc_index(id) else { return };
        let pinned = !self.tabs[i].note.pinned;
        self.patch_meta(NotePatch { id: id.into(), pinned: Some(pinned), ..Default::default() }, cx);
    }

    /// Trash, restore: the doc reopens from the store so its read-only state follows.
    pub(crate) fn trash(&mut self, id: &str, restore: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.flush(id, cx);
        let r = if restore { self.store.restore(id) } else { self.store.trash(id) };
        if let Err(e) = r {
            return self.fail(e, cx);
        }
        if let Some(i) = self.doc_index(id) {
            self.tabs.remove(i);
            match self.store.get(id) {
                Ok(note) => {
                    let doc = Doc::new(note, window, cx);
                    self.tabs.insert(i, doc);
                }
                Err(e) => self.error = Some(e.to_string()),
            }
        }
        self.reload(cx);
    }

    /// "Delete forever" asks first, like v5: this is the one action that can't be undone.
    pub(crate) fn confirm_delete(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.doc_index(id).map(|i| self.tabs[i].tab_title(cx)).unwrap_or_else(|| t("untitled", &[]));
        let (ws, id) = (cx.entity().downgrade(), id.to_string());
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (ws, id) = (ws.clone(), id.clone());
            alert
                .title(SharedString::from(t("confirm.delete.title", &[])))
                .description(SharedString::from(t("confirm.delete.message", &[("title", &title)])))
                .ok_text(t("confirm.delete.ok", &[]))
                .ok_variant(ButtonVariant::Danger)
                .cancel_text(t("confirm.cancel", &[]))
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    ws.update(cx, |ws, cx| ws.delete_forever(&id, cx)).ok();
                    true
                })
        });
    }

    pub(crate) fn delete_forever(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(i) = self.doc_index(id) {
            self.tabs[i].pending = None;
            self.tabs.remove(i);
            self.current = if self.tabs.is_empty() { None } else { Some(i.min(self.tabs.len() - 1)) };
        }
        if let Err(e) = self.store.delete_forever(id) {
            self.fail(e, cx);
        }
        self.reload(cx);
    }

    // ---------- render ----------

    fn render_sidebar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, fg, soft) = (theme.border, theme.muted_foreground, theme.foreground, theme.list_active);
        let counts = [
            (ListFilter::All, "filter.all", self.all.len()),
            (ListFilter::Pinned, "filter.pinned", self.all.iter().filter(|n| n.pinned).count()),
            (ListFilter::Trash, "filter.trash", self.trash.len()),
        ];
        let heading = match &self.filter {
            ListFilter::Tag(tag) => format!("#{tag}"),
            ListFilter::All => t("filter.all.title", &[]),
            ListFilter::Pinned => t("filter.pinned.title", &[]),
            ListFilter::Trash => t("filter.trash.title", &[]),
        };
        let empty = if matches!(self.filter, ListFilter::Trash) { "list.trashEmpty" } else { "list.empty" };
        let active_tag = match &self.filter {
            ListFilter::Tag(t) => Some(t.to_lowercase()),
            _ => None,
        };

        v_flex()
            .w(px(SIDE_W))
            .flex_none()
            .h_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(border)
            .child(
                h_flex()
                    .h(px(44.))
                    .flex_none()
                    .gap_2()
                    .pl(px(14.))
                    .pr(px(8.))
                    .border_b_1()
                    .border_color(border)
                    .child(brand_mark())
                    .child(div().flex_1().text_size(px(16.)).font_weight(FontWeight::MEDIUM).font_family(crate::theme::READ_FONT).child("CogNotez"))
                    .child(
                        Button::new("open-settings")
                            .icon(IconName::Settings)
                            .ghost()
                            .small()
                            .tooltip(t("settings.open", &[]))
                            .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
                    )
                    .child(
                        Button::new("new-note")
                            .icon(IconName::Plus)
                            .ghost()
                            .small()
                            .tooltip(format!("{} ({MOD} N)", t("note.new", &[])))
                            .on_click(cx.listener(|this, _, window, cx| this.new_note(window, cx))),
                    ),
            )
            .child(
                h_flex()
                    .id("search")
                    .test_support()
                    .mx_3()
                    .mt_3()
                    .mb_2()
                    .h(px(32.))
                    .px_2()
                    .gap_2()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(border)
                    .bg(cx.theme().background)
                    .text_color(muted)
                    .child(Icon::new(IconName::Search).small())
                    .child(div().flex_1().child(t("search.placeholder", &[])))
                    .child(div().text_size(px(11.)).child(format!("{MOD} K")))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_palette(window, cx))),
            )
            .child(
                h_flex().px_3().pb_2().gap_1().children(counts.into_iter().map(|(f, key, n)| {
                    let on = self.filter == f;
                    h_flex()
                        .id(key)
                        .test_support()
                        .flex_1()
                        .justify_center()
                        .gap_1()
                        .h(px(28.))
                        .rounded(px(6.))
                        .text_size(px(12.5))
                        .when(on, |d| d.bg(soft).text_color(fg).font_weight(FontWeight::MEDIUM))
                        .when(!on, |d| d.text_color(muted).hover(|d| d.bg(cx.theme().list_hover)))
                        .child(t(key, &[]))
                        .child(div().text_color(muted).child(n.to_string()))
                        .on_click(cx.listener(move |this, _, _, cx| this.set_filter(f.clone(), cx)))
                })),
            )
            .child(self.render_tags(active_tag, cx))
            .child(
                h_flex()
                    .px_4()
                    .pt_2()
                    .pb_1()
                    .justify_between()
                    .text_size(px(11.5))
                    .text_color(muted)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(heading.to_uppercase())
                    .child(self.visible.len().to_string()),
            )
            .child(if self.visible.is_empty() {
                div().px_4().py_3().text_color(muted).child(t(empty, &[])).into_any_element()
            } else {
                let count = self.visible.len();
                uniform_list("notes", count, cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    range.map(|i| this.render_row(i, cx)).collect::<Vec<_>>()
                }))
                .flex_1()
                .px_2()
                .pb_3()
                .into_any_element()
            })
    }

    fn render_tags(&mut self, active: Option<String>, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, soft, hover) = (theme.muted_foreground, theme.border, theme.list_active, theme.list_hover);
        let open = self.tags_open;
        v_flex()
            .flex_none()
            .max_h(px(220.))
            .px_2()
            .pb_2()
            .border_b_1()
            .border_color(border)
            .child(
                h_flex()
                    .id("tags-head")
                    .justify_between()
                    .px(px(6.))
                    .py(px(5.))
                    .rounded(px(6.))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .hover(|d| d.bg(hover))
                    .child(t("tags.title", &[]).to_uppercase())
                    .child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).small())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.tags_open = !this.tags_open;
                        cx.notify();
                    })),
            )
            .when(open && self.tag_rows.is_empty(), |d| d.child(div().px(px(6.)).py_1().text_color(muted).child(t("tags.none", &[]))))
            .when(open && !self.tag_rows.is_empty(), |d| {
                d.child(
                    v_flex().id("tag-scroll").overflow_y_scroll().children(self.tag_rows.iter().enumerate().map(|(i, r)| {
                        let on = active.as_deref() == Some(r.path.to_lowercase().as_str());
                        let path = r.path.clone();
                        h_flex()
                            .id(("tag", i))
                            .test_support()
                            .gap_1()
                            .h(px(26.))
                            .pl(px(8. + r.depth as f32 * 16.))
                            .pr(px(8.))
                            .rounded(px(6.))
                            .when(on, |d| d.bg(soft))
                            .when(!on, |d| d.hover(|d| d.bg(hover)))
                            .child(Icon::new(IconName::Hash).xsmall().text_color(muted))
                            .child(div().flex_1().truncate().child(r.label.clone()))
                            .child(div().text_color(muted).text_size(px(11.5)).child(r.count.to_string()))
                            .on_click(cx.listener(move |this, _, _, cx| this.set_filter(ListFilter::Tag(path.clone()), cx)))
                    })),
                )
            })
    }

    fn render_row(&mut self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let n = &self.visible[i];
        let theme = cx.theme();
        let current = self.current.and_then(|c| self.tabs.get(c)).map(|d| d.note.id.as_str()) == Some(n.id.as_str());
        let (muted, soft, hover, danger) = (theme.muted_foreground, theme.list_active, theme.list_hover, theme.danger);
        let icon = if n.locked {
            Some(IconName::Lock)
        } else if n.conflict_of.is_some() {
            Some(IconName::Copy)
        } else if n.pinned {
            Some(IconName::Pin)
        } else {
            None
        };
        let title = if n.title.is_empty() { t("untitled", &[]) } else { n.title.clone() };
        let snippet = if n.locked {
            t("row.lockedSnippet", &[])
        } else if n.snippet.is_empty() {
            t("row.empty", &[])
        } else {
            n.snippet.clone()
        };
        let meta = if n.conflict_of.is_some() {
            t("row.conflictMeta", &[])
        } else {
            let time = relative_time(n.updated_at, self.now);
            match n.tags.first() {
                Some(tag) => format!("{time} · #{tag}"),
                None => time,
            }
        };
        let id = n.id.clone();
        v_flex()
            .id(("row", i))
            .test_support()
            .aria_label(n.title.clone())
            .h(px(72.))
            .px_2()
            .py(px(7.))
            .gap(px(2.))
            .rounded(px(7.))
            .when(current, |d| d.bg(soft))
            .when(!current, |d| d.hover(|d| d.bg(hover)))
            .child(
                h_flex()
                    .gap_1()
                    .font_weight(FontWeight::MEDIUM)
                    .when_some(icon, |d, icon| d.child(Icon::new(icon).xsmall().text_color(muted)))
                    .child(div().truncate().child(title)),
            )
            .child(div().text_size(px(12.)).text_color(muted).truncate().child(snippet))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(if n.conflict_of.is_some() { danger } else { muted })
                    .truncate()
                    .child(meta),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.open(&id, window, cx)))
            .into_any_element()
    }

    fn render_tabs(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, fg, paper, accent) = (theme.border, theme.muted_foreground, theme.foreground, theme.background, theme.primary);
        let tabs = h_flex()
            .id("tabs")
            .h_full()
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .children(self.tabs.iter().enumerate().map(|(i, d)| {
                let on = self.current == Some(i);
                let title = d.tab_title(cx);
                h_flex()
                    .id(("tab", i))
                    .test_support()
                    .h_full()
                    .max_w(px(220.))
                    .pl_3()
                    .pr_1()
                    .gap_1()
                    .border_r_1()
                    .border_color(border)
                    .text_color(if on { fg } else { muted })
                    .relative()
                    .when(on, |d| d.bg(paper).child(div().absolute().top_0().left_0().right_0().h(px(2.)).bg(accent)))
                    .when(d.dirty(cx), |el| el.child(div().size(px(6.)).rounded_full().bg(muted)))
                    .child(div().truncate().child(title.clone()))
                    .child(
                        Button::new(("close", i))
                            .icon(IconName::X)
                            .ghost()
                            .xsmall()
                            .tooltip(t("tabs.close", &[("title", &title)]))
                            .on_click(cx.listener(move |this, _, _, cx| this.close(i, cx))),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.current = Some(i);
                        cx.notify();
                    }))
            }));
        h_flex().h(px(44.)).flex_none().border_b_1().border_color(border).child(tabs).child(
            div().px_2().child(
                Button::new("companion-toggle")
                    .ghost()
                    .small()
                    .icon(IconName::Sparkles)
                    .selected(self.ai.open)
                    .tooltip(format!("{} ({MOD} J)", t("ai.toggle", &[])))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_companion(window, cx))),
            ),
        )
    }

    fn render_empty(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let none = self.all.is_empty() && self.trash.is_empty();
        let (title, body) = if none { ("empty.none.title", "empty.none.body") } else { ("empty.pick.title", "empty.pick.body") };
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_2()
            .child(div().text_size(px(22.)).font_family(crate::theme::READ_FONT).child(t(title, &[])))
            .child(div().text_color(muted).child(t(body, &[("mod", MOD)])))
            .when(none, |d| {
                d.child(
                    Button::new("first-note")
                        .primary()
                        .label(t("note.new", &[]))
                        .on_click(cx.listener(|this, _, window, cx| this.new_note(window, cx))),
                )
            })
    }

    fn render_status(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted, danger, bg) = (theme.border, theme.muted_foreground, theme.danger, theme.sidebar);
        let saving = self.tabs.iter().any(|d| d.pending.is_some());
        let failed = self.tabs.iter().any(|d| d.failed);
        let (label, color) = match (&self.error, failed, saving) {
            (Some(e), _, _) => (e.clone(), danger),
            (None, true, _) => (t("save.failed", &[]), danger),
            (None, false, true) => (t("save.saving", &[]), muted),
            _ => (t("save.saved", &[]), muted),
        };
        h_flex()
            .h(px(30.))
            .flex_none()
            .px_3()
            .gap_3()
            .bg(bg)
            .border_t_1()
            .border_color(border)
            .text_size(px(12.))
            .text_color(muted)
            .child(div().id("save-status").test_support().aria_label(label.clone()).flex_1().truncate().text_color(color).child(label))
    }
}

/// v5's mark: a dark rounded tile with an "N" stroke.
fn brand_mark() -> impl IntoElement {
    div()
        .size(px(20.))
        .flex_none()
        .rounded(px(6.))
        .bg(rgb(0x221d2b))
        .flex()
        .items_center()
        .justify_center()
        .text_color(rgb(0xbdabe3))
        .text_size(px(12.))
        .font_weight(FontWeight::BOLD)
        .child("N")
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.remember(); // every tab change re-renders; this is the one place that sees them all
        self.sync_ai(window, cx);
        let theme = cx.theme();
        let (paper, fg) = (theme.background, theme.foreground);
        let main = match self.current {
            _ if self.settings.open => self.render_settings(window, cx).into_any_element(),
            Some(i) if i < self.tabs.len() => crate::note_view::render(self, i, window, cx).into_any_element(),
            _ => self.render_empty(cx).into_any_element(),
        };
        let palette = self.render_palette(window, cx);
        let companion = self.ai.open.then(|| self.render_companion(cx).into_any_element());
        v_flex()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .bg(paper)
            .text_color(fg)
            .text_size(px(13.))
            .on_action(cx.listener(|this, _: &NewNote, window, cx| this.new_note(window, cx)))
            .on_action(cx.listener(|this, _: &TogglePalette, window, cx| this.toggle_palette(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleCompanion, window, cx| this.toggle_companion(window, cx)))
            .on_action(cx.listener(|this, _: &AcceptAi, window, cx| {
                if !this.accept_edit(window, cx) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &Back, window, cx| {
                if this.ai_escape(window, cx) {
                    return;
                }
                if this.settings.open && !this.palette.open {
                    this.settings.open = false;
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &CloseTab, _, cx| {
                if let Some(c) = this.current {
                    this.close(c, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, _, cx| this.cycle(1, cx)))
            .on_action(cx.listener(|this, _: &PrevTab, _, cx| this.cycle(-1, cx)))
            .on_action(cx.listener(|this, _: &SaveNow, _, cx| this.flush_all(cx)))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_sidebar(cx))
                    .child(v_flex().flex_1().min_w_0().h_full().child(self.render_tabs(cx)).child(main))
                    .children(companion),
            )
            .child(self.render_status(cx))
            .children(palette)
    }
}
