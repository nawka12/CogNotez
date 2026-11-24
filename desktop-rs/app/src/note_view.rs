//! One open note (a tab): its own title input and editor (undo history, selection), and how it renders.
use crate::i18n::{relative_time, t};
use crate::workspace::Workspace;
use cognotez_core::model::{Note, NotePatch};
use cognotez_core::text::{count_words, parse_tag_input, reading_minutes};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, h_flex, v_flex};
use gpui_kit::TestSupportExt;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

pub struct Doc {
    pub note: Note,
    pub title: Entity<InputState>,
    pub body: Entity<EditorState>,
    tag_input: Entity<InputState>,
    adding_tag: bool,
    /// The lock panel's password field.
    pub pw: Entity<InputState>,
    pub unlock_error: String,
    pub unlocking: bool,
    saved_title: String,
    saved_body: String,
    words: usize,
    pub pending: Option<Task<()>>,
    pub failed: bool,
    _subs: Vec<Subscription>,
}

impl Doc {
    pub fn new(note: Note, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let sealed = note.locked && note.unlocked != Some(true);
        let body_text = if sealed { String::new() } else { note.body.clone() };
        let title = cx.new(|cx| InputState::new(window, cx).placeholder(t("untitled", &[])).default_value(note.title.clone()));
        let body = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("markdown")
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .soft_wrap(true)
                .default_value(body_text.clone())
        });
        let tag_input = cx.new(|cx| InputState::new(window, cx).placeholder(t("meta.tagPlaceholder", &[])));
        let pw = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(t("locked.password", &[])));
        let id = note.id.clone();
        let subs = vec![
            cx.subscribe_in(&title, window, {
                let id = id.clone();
                move |ws, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::Change => ws.schedule_save(&id, cx),
                    InputEvent::PressEnter { .. } => {
                        if let Some(i) = ws.doc_index(&id) {
                            ws.tabs[i].body.update(cx, |s, cx| s.focus(window, cx));
                        }
                    }
                    _ => {}
                }
            }),
            cx.subscribe_in(&body, window, {
                let id = id.clone();
                move |ws, _, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::Change) {
                        ws.schedule_save(&id, cx);
                    }
                }
            }),
            cx.subscribe_in(&pw, window, {
                let id = id.clone();
                move |ws, _, ev: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = ev {
                        ws.unlock(&id, window, cx);
                    }
                }
            }),
            cx.subscribe_in(&tag_input, window, move |ws, input, ev: &InputEvent, window, cx| {
                let text = input.read(cx).value().to_string();
                let commit = |ws: &mut Workspace, text: &str, cx: &mut Context<Workspace>| {
                    let names = parse_tag_input(text);
                    if !names.is_empty() {
                        ws.add_tags(&id, &names, cx);
                    }
                };
                match ev {
                    // A comma commits what came before it and keeps typing the rest.
                    InputEvent::Change if text.contains(',') => {
                        let (done, rest) = text.rsplit_once(',').unwrap_or_default();
                        commit(ws, done, cx);
                        let rest = rest.to_string();
                        input.update(cx, |s, cx| s.set_value(rest, window, cx));
                    }
                    InputEvent::PressEnter { .. } => {
                        commit(ws, &text, cx);
                        input.update(cx, |s, cx| s.set_value("", window, cx));
                    }
                    InputEvent::Blur => {
                        commit(ws, &text, cx);
                        input.update(cx, |s, cx| s.set_value("", window, cx));
                        if let Some(i) = ws.doc_index(&id) {
                            ws.tabs[i].adding_tag = false;
                        }
                        cx.notify();
                    }
                    _ => {}
                }
            }),
        ];
        Self {
            words: count_words(&body_text),
            saved_title: note.title.clone(),
            saved_body: body_text,
            note,
            title,
            body,
            tag_input,
            adding_tag: false,
            pw,
            unlock_error: String::new(),
            unlocking: false,
            pending: None,
            failed: false,
            _subs: subs,
        }
    }

    /// Locked, and no key is held: there is no text to show.
    pub fn sealed(&self) -> bool {
        self.note.locked && self.note.unlocked != Some(true)
    }

    pub fn read_only(&self) -> bool {
        self.sealed() || self.note.deleted_at.is_some()
    }

    pub fn dirty(&self, _: &App) -> bool {
        self.pending.is_some() || self.failed
    }

    pub fn tab_title(&self, cx: &App) -> String {
        let s = self.title.read(cx).value().to_string();
        if s.trim().is_empty() { t("untitled", &[]) } else { s }
    }

    /// What changed since the last save, or None.
    pub fn patch(&self, cx: &App) -> Option<NotePatch> {
        if self.read_only() {
            return None;
        }
        let title = self.title.read(cx).value().to_string();
        let body = self.body.read(cx).value().to_string();
        let patch = NotePatch {
            id: self.note.id.clone(),
            title: (title != self.saved_title).then_some(title),
            body: (body != self.saved_body).then_some(body),
            ..Default::default()
        };
        (patch.title.is_some() || patch.body.is_some()).then_some(patch)
    }

    pub fn saved(&mut self, note: Note, _: &App) {
        self.saved_title = note.title.clone();
        if !self.sealed() {
            self.saved_body = note.body.clone();
            self.words = count_words(&self.saved_body);
        }
        self.failed = false;
        self.note = note;
    }
}

pub fn render(ws: &mut Workspace, i: usize, window: &mut Window, cx: &mut Context<Workspace>) -> impl IntoElement {
    let theme = cx.theme().clone();
    let doc = &ws.tabs[i];
    let note = &doc.note;
    let id = note.id.clone();
    let trashed = note.deleted_at.is_some();
    let read_only = doc.read_only();
    let muted = theme.muted_foreground;

    let banner = trashed.then(|| {
        let (id1, id2) = (id.clone(), id.clone());
        h_flex()
            .gap_3()
            .p_3()
            .mb_4()
            .rounded(px(8.))
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.border)
            .child(Icon::new(IconName::Trash).text_color(muted))
            .child(
                v_flex()
                    .flex_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(t("trash.title", &[])))
                    .child(div().text_color(muted).child(t("trash.body", &[]))),
            )
            .child(
                Button::new("restore")
                    .primary()
                    .small()
                    .icon(IconName::ArchiveRestore)
                    .label(t("trash.restore", &[]))
                    .on_click(cx.listener(move |ws, _, window, cx| ws.trash(&id1, true, window, cx))),
            )
            .child(
                Button::new("delete-forever")
                    .danger()
                    .small()
                    .label(t("trash.delete", &[]))
                    .on_click(cx.listener(move |ws, _, window, cx| ws.confirm_delete(&id2, window, cx))),
            )
    });

    let card = crate::ai_edit::review_card(ws, &id, cx).map(IntoElement::into_any_element);
    let tags = note.tags.iter().enumerate().map(|(n, tag)| {
        let (id, tag1, tag2) = (id.clone(), tag.clone(), tag.clone());
        h_flex()
            .h(px(24.))
            .pl_2()
            .rounded(px(12.))
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .id(("tag-chip", n))
                    .text_size(px(12.))
                    .pr_1()
                    .child(format!("#{tag}"))
                    .on_click(cx.listener(move |ws, _, window, cx| ws.open_tag(&tag1, window, cx))),
            )
            .when(!trashed, |d| {
                d.child(
                    Button::new(("tag-x", n))
                        .icon(IconName::X)
                        .ghost()
                        .xsmall()
                        .tooltip(t("meta.removeTag", &[("tag", &tag2)]))
                        .on_click(cx.listener(move |ws, _, _, cx| ws.remove_tag(&id, &tag2, cx))),
                )
            })
            .when(trashed, |d| d.pr_2())
    });

    let words = doc.words;
    let mut stats = vec![t("meta.edited", &[("time", &relative_time(note.updated_at, ws.now))])];
    if !doc.sealed() {
        stats.push(t("meta.words", &[("n", &words.to_string())]));
        stats.push(t("meta.minutes", &[("n", &reading_minutes(words).to_string())]));
        if note.locked && !trashed {
            stats.push(t("meta.unlocked", &[]));
        }
    } else {
        stats.push(t("meta.locked", &[]));
    }

    let (id_add, id_pin, id_trash, id_lock) = (id.clone(), id.clone(), id.clone(), id.clone());
    let unlocked = note.locked && !doc.sealed();
    let meta = h_flex()
        .flex_wrap()
        .gap_2()
        .mb_4()
        .text_size(px(12.5))
        .text_color(muted)
        .children(tags)
        .when(!trashed && !doc.adding_tag, |d| {
            d.child(
                Button::new("add-tag")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Tag)
                    .label(t("meta.addTag", &[]))
                    .on_click(cx.listener(move |ws, _, window, cx| {
                        if let Some(i) = ws.doc_index(&id_add) {
                            ws.tabs[i].adding_tag = true;
                            ws.tabs[i].tag_input.update(cx, |s, cx| s.focus(window, cx));
                            cx.notify();
                        }
                    })),
            )
        })
        .when(doc.adding_tag, |d| d.child(div().w(px(200.)).child(Input::new(&doc.tag_input).id("tag-input").xsmall())))
        .child(div().child(stats.join(" · ")))
        .child(div().flex_1())
        .when(!trashed && unlocked, |d| {
            d.child(
                Button::new("lock-now")
                    .small()
                    .icon(IconName::Lock)
                    .label(t("meta.lockNow", &[]))
                    .on_click(cx.listener(move |ws, _, window, cx| ws.lock_now(&id_lock, window, cx))),
            )
        })
        .when(!trashed && !note.locked, |d| {
            let id = id.clone();
            d.child(
                Button::new("lock")
                    .ghost()
                    .small()
                    .icon(IconName::Lock)
                    .tooltip(t("palette.lockNote", &[]))
                    .on_click(cx.listener(move |ws, _, window, cx| ws.ask_password(&id, window, cx))),
            )
        })
        .when(!trashed, |d| {
            d.child(
                Button::new("pin")
                    .ghost()
                    .small()
                    .icon(if note.pinned { IconName::PinOff } else { IconName::Pin })
                    .tooltip(t(if note.pinned { "note.unpin" } else { "note.pin" }, &[]))
                    .on_click(cx.listener(move |ws, _, _, cx| ws.toggle_pin(&id_pin, cx))),
            )
            .child(
                Button::new("trash")
                    .ghost()
                    .small()
                    .icon(IconName::Trash)
                    .tooltip(t("note.trash", &[]))
                    .on_click(cx.listener(move |ws, _, window, cx| ws.trash(&id_trash, false, window, cx))),
            )
        });

    let content = if doc.sealed() {
        v_flex()
            .items_center()
            .gap_2()
            .pt_12()
            .child(Icon::new(IconName::Lock).large().text_color(muted))
            .child(div().text_size(px(18.)).font_family(crate::theme::READ_FONT).child(t("locked.title", &[])))
            .child(div().text_color(muted).child(t("locked.body", &[])))
            .when(!trashed, |d| d.child(crate::locks::unlock_form(ws, i, cx)))
            .into_any_element()
    } else {
        div()
            .id("note-body")
            .test_support()
            .flex_1()
            .min_h_0()
            .child(
                Editor::new(&doc.body)
                    .appearance(false)
                    .readonly(read_only)
                    .font_family(crate::theme::READ_FONT)
                    .text_size(px(ws.settings.font_px()))
                    .line_height(relative(1.65))
                    .on_paste({
                        let (ws, id) = (cx.entity().downgrade(), doc.note.id.clone());
                        move |item, window, cx| ws.update(cx, |ws, cx| ws.paste_image(&id, item, window, cx)).unwrap_or(false)
                    })
                    .h_full(),
            )
            .into_any_element()
    };
    let _ = window;

    div().flex_1().min_h_0().flex().justify_center().child(
        v_flex()
            .w_full()
            .when_some(ws.settings.note_max(), |d, w| d.max_w(px(w)))
            .h_full()
            .px_10()
            .pt_8()
            .children(banner)
            .child(
                Input::new(&doc.title)
                    .id("note-title")
                    .appearance(false)
                    .disabled(read_only)
                    .font_family(crate::theme::READ_FONT)
                    .text_size(px(30.))
                    .line_height(px(40.))
                    // Input::h only sizes multi-line inputs; the frame height comes from the style.
                    .map(|i| Styled::h(i, px(48.)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .mb_2(),
            )
            .child(meta)
            .children(card)
            .child(content),
    )
}

impl Workspace {
    pub(crate) fn open_tag(&mut self, tag: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.set_filter(cognotez_core::model::ListFilter::Tag(tag.to_string()), cx);
    }
}
