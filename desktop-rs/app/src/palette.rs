//! v5's Ctrl+K palette: notes (recent ones, or search hits with v5's `tag:` / `is:` / `before:` syntax) plus actions.
//! Built on gpui-component's Command; notes come from the search index, so only actions are filtered here.
use crate::ai::EditKind;
use crate::i18n::t;
use crate::workspace::Workspace;
use cognotez_core::model::{ExportFormat, ListFilter, NoteSummary};
use cognotez_core::templates::{self, Template};
use gpui_kit::component::IndexPath;
use gpui_kit::component::command::{Command, CommandGroup, CommandItem, CommandState};
use gpui_kit::component::{ActiveTheme, h_flex};
use gpui_kit::*;

const RECENT: usize = 8;
const HITS: usize = 30;
pub const THEMES: [&str; 3] = ["system", "light", "dark"];

#[derive(Clone)]
pub enum Cmd {
    Open(String),
    New,
    Filter(ListFilter),
    Settings,
    /// Steps into the template list instead of running.
    Templates,
    FromTemplate(Template, bool),
    Pin(String),
    Trash(String),
    Theme(&'static str),
    Lock(String),
    LockNow(String),
    ChangePassword(String),
    RemoveLock(String),
    ExportNote(String, ExportFormat),
    ExportAll,
    ImportFiles,
    BackupNow,
    ImportV4,
    ImportFile,
    Companion,
    /// Steps into the model list instead of running.
    SwitchModel,
    Model(String),
    Edit(EditKind),
    Summarize,
    SuggestTags,
    ClearHistory(String),
}

/// A list that replaces the normal results.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sub {
    Templates,
    Models,
}

struct Item {
    group: String,
    label: String,
    hint: String,
    checked: bool,
    cmd: Cmd,
}

pub struct Palette {
    state: Entity<CommandState>,
    pub open: bool,
    query: String,
    hits: Vec<NoteSummary>,
    sub: Option<Sub>,
    custom: Vec<Template>,
    /// `rows[section][row]`, matching the groups last rendered, for on_confirm.
    rows: Vec<Vec<Cmd>>,
    restore: Option<FocusHandle>,
}

impl Palette {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        Self {
            state: cx.new(|cx| CommandState::new(window, cx)),
            open: false,
            query: String::new(),
            hits: vec![],
            sub: None,
            custom: vec![],
            rows: vec![],
            restore: None,
        }
    }
}

/// v5's filterItems: every word of the query appears in "group label hint".
fn matches(it: &Item, words: &[String]) -> bool {
    let hay = format!("{} {} {}", it.group, it.label, it.hint).to_lowercase();
    words.iter().all(|w| hay.contains(w.as_str()))
}

impl Workspace {
    pub(crate) fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.open {
            return self.close_palette(window, cx);
        }
        self.palette.open = true;
        self.palette.sub = None;
        self.palette.restore = window.focused(cx);
        self.palette.state.update(cx, |s, cx| s.set_query("", window, cx));
        self.palette_query(String::new(), cx);
        let state = self.palette.state.clone();
        state.update(cx, |s, cx| s.focus(window, cx));
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette.open = false;
        match self.palette.restore.take() {
            Some(f) => window.focus(&f, cx),
            None => window.focus(&self.focus_handle(cx), cx),
        }
        cx.notify();
    }

    fn palette_query(&mut self, q: String, cx: &mut Context<Self>) {
        let trimmed = q.trim();
        self.palette.hits = if trimmed.is_empty() {
            let mut recent = self.all.clone();
            recent.sort_by_key(|n| std::cmp::Reverse(n.updated_at));
            recent.truncate(RECENT);
            recent
        } else {
            match self.store.search(trimmed) {
                Ok(mut found) => {
                    found.truncate(HITS);
                    found
                }
                Err(_) => vec![], // a half-typed query (`before:20`) is not an error worth showing
            }
        };
        self.palette.query = q;
        cx.notify();
    }

    fn palette_items(&self) -> Vec<Item> {
        let words: Vec<String> = self.palette.query.to_lowercase().split_whitespace().map(String::from).collect();
        let item = |group: &str, label: String, cmd: Cmd| Item { group: t(group, &[]), label, hint: String::new(), checked: false, cmd };
        if self.palette.sub == Some(Sub::Models) {
            let ai = &self.ai;
            let current = ai.model_key();
            return ai
                .models
                .iter()
                .map(|m| {
                    let hint = if m.id == current { t("palette.current", &[]) } else { m.description.clone().unwrap_or_default() };
                    Item { hint, ..item("palette.models", ai.model_label(&m.id), Cmd::Model(m.id.clone())) }
                })
                .filter(|it| matches(it, &words))
                .collect();
        }
        if self.palette.sub == Some(Sub::Templates) {
            let builtins = templates::builtins();
            let mine = self.palette.custom.iter().map(|tpl| (tpl, false));
            let all = mine.chain(builtins.iter().map(|tpl| (tpl, true)));
            return all
                .map(|(tpl, builtin)| {
                    let group = if builtin { "templates.builtin" } else { "templates.yours" };
                    item(group, tpl.name.clone(), Cmd::FromTemplate(tpl.clone(), builtin))
                })
                .filter(|it| matches(it, &words))
                .collect();
        }
        let notes = self.palette.hits.iter().map(|n| {
            let title = if n.title.trim().is_empty() { t("untitled", &[]) } else { n.title.clone() };
            let label = if n.conflict_of.is_some() { format!("{title} {}", t("palette.conflictSuffix", &[])) } else { title };
            let hint = if n.locked { String::new() } else { n.snippet.split_whitespace().collect::<Vec<_>>().join(" ") };
            Item { group: t("palette.notes", &[]), label, hint, checked: false, cmd: Cmd::Open(n.id.clone()) }
        });
        let doc = self.current.and_then(|c| self.tabs.get(c));
        let live = doc.filter(|d| d.note.deleted_at.is_none());
        let act = |label: &str, cmd: Cmd| item("palette.actions", t(label, &[]), cmd);
        let mut actions = vec![
            act("note.new", Cmd::New),
            act("palette.showAll", Cmd::Filter(ListFilter::All)),
            act("palette.showPinned", Cmd::Filter(ListFilter::Pinned)),
            act("palette.openTrash", Cmd::Filter(ListFilter::Trash)),
            act("palette.settings", Cmd::Settings),
            act("palette.newFromTemplate", Cmd::Templates),
        ];
        if let Some(d) = doc.filter(|d| !d.note.locked) {
            actions.push(act("palette.exportMd", Cmd::ExportNote(d.note.id.clone(), ExportFormat::Md)));
            actions.push(act("palette.exportTxt", Cmd::ExportNote(d.note.id.clone(), ExportFormat::Txt)));
        }
        actions.extend([act("palette.exportAll", Cmd::ExportAll), act("palette.importFiles", Cmd::ImportFiles), act("palette.backupNow", Cmd::BackupNow)]);
        if let Some(d) = live {
            let pin = if d.note.pinned { "palette.unpinCurrent" } else { "palette.pinCurrent" };
            actions.push(act(pin, Cmd::Pin(d.note.id.clone())));
            actions.push(act("palette.trashCurrent", Cmd::Trash(d.note.id.clone())));
            let id = d.note.id.clone();
            if !d.note.locked {
                actions.push(act("palette.lockNote", Cmd::Lock(id)));
            } else if !d.sealed() {
                actions.push(act("palette.lockNow", Cmd::LockNow(id.clone())));
                actions.push(act("palette.changePassword", Cmd::ChangePassword(id.clone())));
                actions.push(act("palette.removeLock", Cmd::RemoveLock(id)));
            }
        }
        let comp = |label: &str, cmd: Cmd| item("palette.companion", t(label, &[]), cmd);
        actions.push(comp(if self.ai.open { "palette.hideCompanion" } else { "palette.showCompanion" }, Cmd::Companion));
        actions.push(comp("palette.switchModel", Cmd::SwitchModel));
        if let Some(d) = doc.filter(|_| self.ai_ready()) {
            actions.extend([
                comp("palette.rewrite", Cmd::Edit(EditKind::Rewrite)),
                comp("palette.fix", Cmd::Edit(EditKind::Fix)),
                comp("palette.translate", Cmd::Edit(EditKind::Translate)),
                comp("palette.continue", Cmd::Edit(EditKind::Continue)),
                comp("palette.summarize", Cmd::Summarize),
                comp("palette.suggestTags", Cmd::SuggestTags),
                comp("palette.clearHistory", Cmd::ClearHistory(d.note.id.clone())),
            ]);
        }
        let theme = self.setting_str("ui.theme").unwrap_or_else(|| "system".into());
        actions.extend(THEMES.iter().map(|th| Item {
            checked: theme == *th,
            ..item("palette.theme", t("theme.label", &[("name", &t(&format!("theme.{th}"), &[]))]), Cmd::Theme(th))
        }));
        let import = |label: &str, cmd: Cmd| item("palette.import", t(label, &[]), cmd);
        actions.push(import("palette.importV4", Cmd::ImportV4));
        actions.push(import("palette.importFile", Cmd::ImportFile));
        notes.chain(actions.into_iter().filter(|it| matches(it, &words))).collect()
    }

    /// Replaces the results with the template or model list.
    fn enter_sub(&mut self, sub: Sub, window: &mut Window, cx: &mut Context<Self>) {
        if sub == Sub::Models {
            self.refresh_models(window, cx);
        } else {
            let s = &self.store;
            let get = |k: &str| s.setting_get(k).ok().flatten();
            let (custom, seeded) = templates::seed_custom(get("templates.custom").as_ref(), get("import.v4_templates").as_ref());
            if seeded {
                let _ = s.setting_set("templates.custom", &serde_json::json!(custom));
            }
            self.palette.custom = custom;
        }
        self.palette.sub = Some(sub);
        self.palette.state.update(cx, |s, cx| s.set_query("", window, cx));
        self.palette_query(String::new(), cx);
    }

    /// The Companion's model pill: the palette, already on the model list.
    pub(crate) fn open_model_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.palette.open {
            self.toggle_palette(window, cx);
        }
        self.enter_sub(Sub::Models, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn palette_labels(&self) -> Vec<String> {
        self.palette_items().into_iter().map(|i| i.label).collect()
    }

    fn run_cmd(&mut self, cmd: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            Cmd::Templates => return self.enter_sub(Sub::Templates, window, cx),
            Cmd::SwitchModel => return self.enter_sub(Sub::Models, window, cx),
            _ => {}
        }
        self.close_palette(window, cx);
        match cmd {
            Cmd::Open(id) => self.open(&id, window, cx),
            Cmd::New => self.new_note(window, cx),
            Cmd::Filter(f) => self.set_filter(f, cx),
            Cmd::Settings => self.open_settings(window, cx),
            Cmd::FromTemplate(tpl, builtin) => self.new_from_template(&tpl, builtin, window, cx),
            Cmd::Pin(id) => self.toggle_pin(&id, cx),
            Cmd::Trash(id) => self.trash(&id, false, window, cx),
            Cmd::Theme(th) => self.set_theme(th, window, cx),
            Cmd::Lock(id) | Cmd::ChangePassword(id) => self.ask_password(&id, window, cx),
            Cmd::LockNow(id) => self.lock_now(&id, window, cx),
            Cmd::RemoveLock(id) => self.ask_remove_lock(&id, window, cx),
            Cmd::ExportNote(id, format) => self.export_note(&id, format, window, cx),
            Cmd::ExportAll => self.export_all(window, cx),
            Cmd::ImportFiles => self.import_files(window, cx),
            Cmd::BackupNow => self.back_up_now(window, cx),
            Cmd::ImportV4 => self.import_v4(window, cx),
            Cmd::ImportFile => self.import_file(window, cx),
            Cmd::Companion => self.toggle_companion(window, cx),
            Cmd::Model(id) => self.set_model(&id, window, cx),
            Cmd::Edit(kind) => self.ask_edit(kind, window, cx),
            Cmd::Summarize => self.run_quick(cognotez_core::ai::TaskKind::Summarize, window, cx),
            Cmd::SuggestTags => self.suggest_tags(window, cx),
            Cmd::ClearHistory(id) => self.ask_clear_history(Some(id), window, cx),
            Cmd::Templates | Cmd::SwitchModel => unreachable!(),
        }
    }

    pub(crate) fn render_palette(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.palette.open {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let models = self.palette.sub == Some(Sub::Models);
        let mut groups: Vec<(String, Vec<Item>)> = vec![];
        for it in self.palette_items() {
            match groups.last_mut() {
                Some((g, items)) if *g == it.group => items.push(it),
                _ => groups.push((it.group.clone(), vec![it])),
            }
        }
        self.palette.rows = groups.iter().map(|(_, items)| items.iter().map(|it| it.cmd.clone()).collect()).collect();
        let ws = cx.entity().downgrade();
        let (ws1, ws2, ws3) = (ws.clone(), ws.clone(), ws);
        let mut command = Command::new(&self.palette.state)
            .filterable(false)
            .max_h(px(420.))
            .placeholder(match self.palette.sub {
                Some(Sub::Templates) => t("templates.pick", &[]),
                Some(Sub::Models) => t("palette.pickModel", &[]),
                None => t("palette.placeholder", &[]),
            })
            .empty(move |_, _, _| div().py_6().w_full().text_center().text_color(muted).child(t(if models { "palette.noModels" } else { "palette.empty" }, &[])))
            .on_query(move |q, _, cx| {
                let q = q.to_string();
                ws1.update(cx, |this, cx| this.palette_query(q, cx)).ok();
            })
            .on_confirm(move |ix: IndexPath, window, cx| {
                ws2.update(cx, |this, cx| {
                    if let Some(cmd) = this.palette.rows.get(ix.section).and_then(|r| r.get(ix.row)).cloned() {
                        this.run_cmd(cmd, window, cx);
                    }
                })
                .ok();
            })
            // Escape also reaches the workspace's Back in this same dispatch; closing a beat later lets Back see the palette and stay put.
            .on_cancel(move |window, cx| {
                let ws = ws3.clone();
                window.defer(cx, move |window, cx| {
                    ws.update(cx, |this, cx| this.close_palette(window, cx)).ok();
                });
            })
            .footer(move |_, _, _| {
                h_flex()
                    .gap_4()
                    .px_3()
                    .py_2()
                    .text_size(px(12.))
                    .text_color(muted)
                    .child(format!("↑ ↓ {}", t("palette.move", &[])))
                    .child(format!("↵ {}", t("palette.run", &[])))
                    .child(format!("Esc {}", t("palette.close", &[])))
                    .child(div().flex_1())
                    .child(format!("{} tag:work is:pinned before:2026-01-01", t("palette.syntax", &[])))
            });
        for (heading, items) in groups {
            let items = items.into_iter().map(|it| {
                let row = CommandItem::new().label(it.label.clone()).checked(it.checked);
                if it.hint.is_empty() {
                    return row;
                }
                let (label, hint) = (it.label, it.hint);
                row.child(move |_, cx| {
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_3()
                        .child(div().flex_none().max_w(relative(0.6)).truncate().child(label.clone()))
                        .child(div().min_w_0().truncate().text_color(cx.theme().muted_foreground).child(hint.clone()))
                })
            });
            command = command.group(CommandGroup::new().label(heading).items(items));
        }
        let ws = cx.entity().downgrade();
        Some(
            div()
                .id("palette")
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .pt(px(88.))
                .bg(black().opacity(0.25))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    ws.update(cx, |this, cx| this.close_palette(window, cx)).ok();
                })
                .child(
                    div()
                        .w(px(600.))
                        .max_w(relative(0.9))
                        .h_auto()
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(command),
                )
                .into_any_element(),
        )
    }

    pub(crate) fn new_from_template(&mut self, tpl: &Template, builtin: bool, window: &mut Window, cx: &mut Context<Self>) {
        let ymd = chrono::Local::now().format("%Y-%m-%d").to_string();
        let (title, body) = templates::note_from(tpl, builtin, &ymd);
        let input = cognotez_core::model::NoteInput { title: Some(title), body: Some(body), tags: None };
        match self.store.create(input) {
            Ok(n) => {
                if self.filter == ListFilter::Trash {
                    self.filter = ListFilter::All;
                }
                self.reload(cx);
                self.open(&n.id, window, cx);
            }
            Err(e) => self.fail(e, cx),
        }
    }

    pub(crate) fn set_theme(&mut self, pref: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.store.setting_set("ui.theme", &serde_json::json!(pref)) {
            return self.fail(e, cx);
        }
        crate::theme::apply(pref, window, cx);
        cx.notify();
    }
}
