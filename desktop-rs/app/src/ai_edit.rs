//! The Companion's inline edits: the small input dialog (rewrite instruction, translate language), the proposal card
//! with accept / reject, and the tag picker. Ported from v5's Prompt, AiReviewBar and TagSuggest. The proposal is shown
//! above the note and only reaches the text on accept, so a rejected one leaves nothing to undo.
use crate::ai::{EditKind, Phase};
use crate::i18n::t;
use crate::workspace::{MOD, Workspace};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Disableable, Selectable, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::TestSupportExt;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

/// v5's Prompt: one line of text, then run.
struct PromptForm {
    ws: WeakEntity<Workspace>,
    kind: EditKind,
    label: String,
    ok: String,
    input: Entity<InputState>,
    _sub: Subscription,
}

impl PromptForm {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.input.read(cx).value().trim().to_string();
        if value.is_empty() {
            return;
        }
        window.close_dialog(cx);
        let kind = self.kind;
        self.ws
            .update(cx, |ws, cx| {
                if kind == EditKind::Translate {
                    ws.ai.last_language = value.clone();
                }
                ws.start_edit(kind, Some(value), window, cx);
            })
            .ok();
    }
}

impl Render for PromptForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.input.read(cx).value().trim().is_empty();
        v_flex()
            .gap_2()
            .child(self.label.clone())
            .child(Input::new(&self.input).id("ai-prompt-input"))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .pt_2()
                    .child(Button::new("ai-prompt-cancel").label(t("confirm.cancel", &[])).on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(
                        Button::new("ai-prompt-ok")
                            .primary()
                            .label(self.ok.clone())
                            .disabled(empty)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

/// Asks how to rewrite, or which language to translate into.
pub fn ask_input(ws: &mut Workspace, kind: EditKind, window: &mut Window, cx: &mut Context<Workspace>) {
    let rewrite = kind == EditKind::Rewrite;
    let initial = if rewrite { t("ai.rewriteDefault", &[]) } else { ws.ai.last_language.clone() };
    let (weak, label) = (cx.entity().downgrade(), t(if rewrite { "ai.rewriteLabel" } else { "ai.translateLabel" }, &[]));
    let ok = t(if rewrite { "ai.rewriteOk" } else { "ai.translateOk" }, &[]);
    let form = cx.new(|cx| {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial));
        let sub = cx.subscribe_in(&input, window, |this: &mut PromptForm, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.submit(window, cx);
            }
        });
        // The dialog's own re-render follows the text, so the OK button enables as soon as there is some.
        cx.observe(&input, |_, _, cx| cx.notify()).detach();
        PromptForm { ws: weak, kind, label, ok, input, _sub: sub }
    });
    let first = form.read(cx).input.clone();
    let title = t(if rewrite { "ai.rewriteTitle" } else { "ai.translateTitle" }, &[]);
    window.open_dialog(cx, move |dialog, _, _| dialog.title(title.clone()).w(px(420.)).child(form.clone()));
    first.update(cx, |s, cx| {
        s.focus(window, cx);
        s.select_all(window, cx);
    });
}

/// v5's TagSuggest: the suggestions as toggles, then add the picked ones.
struct TagPick {
    ws: WeakEntity<Workspace>,
    doc_id: String,
    tags: Vec<(String, bool)>,
}

impl Render for TagPick {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let none = !self.tags.iter().any(|(_, on)| *on);
        v_flex()
            .gap_2()
            .child(div().text_color(cx.theme().muted_foreground).child(t("ai.tagsHelp", &[])))
            .child(h_flex().flex_wrap().gap_2().py_2().children(self.tags.iter().enumerate().map(|(i, (tag, on))| {
                Button::new(("ai-tag", i))
                    .small()
                    .label(format!("#{tag}"))
                    .selected(*on)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tags[i].1 = !this.tags[i].1;
                        cx.notify();
                    }))
            })))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("ai-tags-cancel").label(t("confirm.cancel", &[])).on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("ai-tags-add").primary().label(t("ai.tagsAdd", &[])).disabled(none).on_click(cx.listener(|this, _, window, cx| {
                        let picked: Vec<String> = this.tags.iter().filter(|(_, on)| *on).map(|(t, _)| t.clone()).collect();
                        window.close_dialog(cx);
                        let id = this.doc_id.clone();
                        this.ws.update(cx, |ws, cx| ws.add_tags(&id, &picked, cx)).ok();
                    }))),
            )
    }
}

pub fn pick_tags(doc_id: &str, tags: Vec<String>, window: &mut Window, cx: &mut Context<Workspace>) {
    let ws = cx.entity().downgrade();
    let form = cx.new(|_| TagPick { ws, doc_id: doc_id.into(), tags: tags.into_iter().map(|t| (t, true)).collect() });
    window.open_dialog(cx, move |dialog, _, _| dialog.title(t("ai.tagsTitle", &[])).w(px(420.)).child(form.clone()));
}

/// The proposal card above the note: working (with Stop) or ready (Accept / Reject).
pub fn review_card(ws: &Workspace, doc_id: &str, cx: &mut Context<Workspace>) -> Option<impl IntoElement> {
    let e = ws.ai.edit.as_ref().filter(|e| e.doc_id == doc_id)?;
    let theme = cx.theme();
    let (border, muted, working) = (theme.border, theme.muted_foreground, e.phase == Phase::Working);
    Some(
        v_flex()
            .id("ai-review")
            .test_support()
            .mb_3()
            .p_3()
            .gap_2()
            .rounded(px(8.))
            .border_1()
            .border_color(border)
            .bg(theme.secondary)
            .child(
                h_flex()
                    .gap_3()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(t("ai.suggestion", &[])))
                    .child(div().text_color(muted).child(if working { t("ai.workingInline", &[]) } else { e.label.clone() }))
                    .child(div().flex_1())
                    .when(working, |d| {
                        d.child(Button::new("ai-edit-stop").small().icon(IconName::Square).label(t("ai.stop", &[])).on_click(cx.listener(|ws, _, _, cx| {
                            ws.drop_edit(cx);
                        })))
                    })
                    .when(!working, |d| {
                        d.child(
                            Button::new("ai-accept")
                                .primary()
                                .small()
                                .label(format!("{} ({MOD} ↵)", t("ai.acceptAll", &[])))
                                .on_click(cx.listener(|ws, _, window, cx| {
                                    ws.accept_edit(window, cx);
                                })),
                        )
                        .child(Button::new("ai-reject").small().label(format!("{} (Esc)", t("ai.rejectAll", &[]))).on_click(cx.listener(|ws, _, _, cx| {
                            ws.drop_edit(cx);
                        })))
                    }),
            )
            .when(!e.text.is_empty(), |d| {
                d.child(
                    div()
                        .id("ai-proposal")
                        .test_support()
                        .aria_label(e.text.clone())
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .whitespace_normal()
                        .child(e.text.clone()),
                )
            }),
    )
}
