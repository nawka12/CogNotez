//! The Companion side panel: the open note's thread (or the global one), the live reply, quick results, quick
//! actions and the composer. Ported from v5's Companion.svelte.
use crate::ai::{Ai, remote_name, usage_segments};
use crate::i18n::t;
use crate::workspace::Workspace;
use cognotez_core::ai::{Provider, TaskKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::Textarea;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme, Disableable, Sizable, h_flex, v_flex};
use gpui_kit::TestSupportExt;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

pub const PANEL_W: f32 = 340.;

impl Workspace {
    fn render_user_msg(&self, id: impl Into<ElementId>, text: &str, cx: &App) -> impl IntoElement {
        div().w_full().flex().justify_end().child(
            div()
                .id(id)
                .test_support()
                .aria_label(text.to_string())
                .max_w(relative(0.88))
                .px_3()
                .py_2()
                .rounded(px(10.))
                .bg(cx.theme().list_active)
                .child(text.to_string()),
        )
    }

    fn render_reply(&self, id: impl Into<ElementId>, text: &str) -> impl IntoElement {
        let id = id.into();
        div().id(id.clone()).test_support().aria_label(text.to_string()).child(TextView::markdown((id, "md"), text.to_string()).selectable(true))
    }

    pub(crate) fn render_companion(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (muted, border, danger) = (theme.muted_foreground, theme.border, theme.danger);
        let doc = self.current.and_then(|c| self.tabs.get(c));
        let key = doc.map(|d| d.note.id.clone());
        let locked = doc.is_some_and(|d| d.note.locked);
        let ready = self.ai_ready();
        let ai: &Ai = &self.ai;
        let busy = ai.busy();
        let model = ai.model_label(&ai.cfg.model);
        // "Opus 4.8 · High" when Claude runs with an effort set.
        let model = match ai.cfg.effort.as_str() {
            effort if ai.cfg.provider == Provider::ClaudeCode && !effort.is_empty() => format!("{model} · {}", t(&format!("ai.effort.{effort}"), &[])),
            _ => model,
        };
        let live = ai.chat.as_ref().filter(|c| c.key == key);
        let quick: Vec<_> = ai.quick.iter().filter(|q| Some(&q.doc_id) == key.as_ref()).collect();
        let empty = ai.thread.is_empty() && quick.is_empty() && live.is_none();
        let what = t(if key.is_some() { "ai.thisNote" } else { "ai.noNote" }, &[]);
        let searxng = !ai.cfg.searxng_url.is_empty();
        let research = ai.research && searxng;
        let hint = {
            let remote = !ai.local();
            let mut h = vec![];
            if remote {
                h.push(t("ai.hint.remote", &[("provider", &remote_name(&ai.cfg))]));
            } else if !research {
                h.push(t("ai.hint.local", &[]));
            }
            if research {
                h.push(t("ai.hint.research", &[]));
            }
            h.join(" ")
        };
        let (running, has_input) = (live.is_some_and(|c| c.running), !ai.input.read(cx).value().trim().is_empty());

        let mut thread = v_flex().id("ai-thread").flex_1().min_h_0().overflow_y_scroll().track_scroll(&ai.scroll).p_4().gap_4();
        if locked {
            thread = thread.child(div().text_color(muted).child(t("ai.locked", &[])));
        } else {
            for (i, m) in ai.thread.iter().enumerate() {
                if m.role == cognotez_core::ai::prompts::Role::User {
                    thread = thread.child(self.render_user_msg(("ai-user", i), &m.content, cx));
                } else {
                    let ctx = t("ai.used", &[("what", &what), ("model", &m.model.as_deref().filter(|m| !m.is_empty()).map(|m| ai.model_label(m)).unwrap_or_default())]);
                    thread = thread.child(v_flex().gap_1().child(self.render_reply(("ai-reply", i), &m.content)).child(div().text_color(muted).child(ctx)));
                }
            }
            for q in &quick {
                let id = q.id;
                let acts = if q.running {
                    h_flex().gap_2().child(
                        Button::new(("ai-quick-stop", id as usize))
                            .xsmall()
                            .icon(IconName::Square)
                            .label(t("ai.stop", &[]))
                            .on_click(cx.listener(move |ws, _, _, cx| ws.stop_quick(id, cx))),
                    )
                } else {
                    let copy = q.text.clone();
                    h_flex()
                        .gap_2()
                        .when(!q.text.is_empty(), |d| {
                            d.child(
                                Button::new(("ai-insert", id as usize))
                                    .xsmall()
                                    .label(t("ai.insertBelow", &[]))
                                    .on_click(cx.listener(move |ws, _, window, cx| ws.insert_below(id, window, cx))),
                            )
                            .child(
                                Button::new(("ai-copy", id as usize))
                                    .xsmall()
                                    .label(t("ai.copy", &[]))
                                    .on_click(cx.listener(move |ws, _, window, cx| ws.copy_result(copy.clone(), window, cx))),
                            )
                        })
                        .child(Button::new(("ai-dismiss", id as usize)).xsmall().label(t("ai.dismiss", &[])).on_click(cx.listener(move |ws, _, _, cx| ws.dismiss_quick(id, cx))))
                };
                thread = thread.child(
                    v_flex()
                        .gap_2()
                        .when(!q.text.is_empty(), |d| d.child(self.render_reply(("ai-quick", id as usize), &q.text)))
                        .when(q.running && q.text.is_empty(), |d| d.child(div().text_color(muted).child(t("ai.thinking", &[]))))
                        .when_some(q.error.clone(), |d, e| d.child(div().text_color(danger).child(e)))
                        .child(acts)
                        .child(div().text_color(muted).child(t("ai.notStored", &[]))),
                );
            }
            if let Some(c) = live {
                thread = thread.child(self.render_user_msg("ai-live-user", &c.user, cx)).child(
                    v_flex()
                        .gap_1()
                        .when(!c.text.is_empty(), |d| d.child(self.render_reply("ai-live-reply", &c.text)))
                        .when(c.running && c.text.is_empty(), |d| d.child(div().text_color(muted).child(t("ai.thinking", &[]))))
                        .when_some(c.error.clone(), |d, e| d.child(div().id("ai-error").test_support().aria_label(e.clone()).text_color(danger).child(e)))
                        .when(c.running, |d| {
                            let search = t(if c.research { "ai.searchOn" } else { "ai.searchOff" }, &[]);
                            d.child(div().text_color(muted).child(t("ai.usedLive", &[("what", &what), ("search", &search), ("model", &model)])))
                        }),
                );
            }
            if empty {
                thread = thread.child(div().text_color(muted).child(t(if key.is_some() { "ai.emptyNote" } else { "ai.emptyGlobal" }, &[])));
            }
        }

        let usage = (ai.cfg.provider == Provider::ClaudeCode).then(|| ai.limits.as_ref().map(usage_segments)).flatten().filter(|s| !s.is_empty());
        let usage = usage.map(|segs| {
            let label = segs.iter().map(|s| s.0.as_str()).collect::<Vec<_>>().join(" · ");
            let warn = theme.warning;
            let mut line = h_flex().id("ai-usage").test_support().aria_label(label).flex_none().flex_wrap().gap_x_1().px_4().pb_2().text_size(px(12.)).text_color(muted);
            for (i, (text, bad)) in segs.into_iter().enumerate() {
                if i > 0 {
                    line = line.child("·");
                }
                line = line.child(div().text_color(if bad { warn } else { muted }).child(text));
            }
            line
        });
        let chip = |id: &'static str, label: &str| Button::new(id).small().outline().label(t(label, &[])).disabled(!ready || busy);
        let chips = h_flex()
            .flex_wrap()
            .gap_2()
            .px_4()
            .pb_2()
            .child(chip("ai-summarize", "ai.chip.summarize").on_click(cx.listener(|ws, _, window, cx| ws.run_quick(TaskKind::Summarize, window, cx))))
            .child(chip("ai-keypoints", "ai.chip.keyPoints").on_click(cx.listener(|ws, _, window, cx| ws.run_quick(TaskKind::KeyPoints, window, cx))))
            .child(chip("ai-translate", "ai.chip.translate").on_click(cx.listener(|ws, _, window, cx| ws.ask_edit(crate::ai::EditKind::Translate, window, cx))))
            .child(chip("ai-tags", "ai.chip.tags").on_click(cx.listener(|ws, _, window, cx| ws.suggest_tags(window, cx))));

        let send = if running {
            Button::new("ai-stop").small().icon(IconName::Square).label(t("ai.stop", &[])).on_click(cx.listener(|ws, _, _, cx| ws.stop_chat(cx)))
        } else {
            Button::new("ai-send")
                .small()
                .primary()
                .icon(IconName::ArrowUp)
                .tooltip(t("ai.send", &[]))
                .disabled(locked || busy || !has_input)
                .on_click(cx.listener(|ws, _, window, cx| ws.send_chat(window, cx)))
        };
        let composer = v_flex()
            .flex_none()
            .gap_2()
            .px_4()
            .pt_3()
            .pb_3()
            .border_t_1()
            .border_color(border)
            .child(div().id("ai-input").test_support().child(Textarea::new(&ai.input).disabled(locked)))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().when(searxng, |d| {
                        d.child(
                            Checkbox::new("ai-research")
                                .label(t("ai.research", &[]))
                                .checked(ai.research)
                                .on_click(cx.listener(|ws, on: &bool, _, cx| {
                                    ws.ai.research = *on;
                                    cx.notify();
                                })),
                        )
                    }))
                    .child(send),
            )
            .child(div().text_size(px(12.)).text_color(muted).child(hint));

        v_flex()
            .id("companion")
            .w(px(PANEL_W))
            .flex_none()
            .h_full()
            .bg(theme.sidebar)
            .border_l_1()
            .border_color(border)
            .child(
                h_flex()
                    .h(px(44.))
                    .flex_none()
                    .gap_2()
                    .pl_4()
                    .pr_2()
                    .border_b_1()
                    .border_color(border)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(t("ai.title", &[])))
                    .child(
                        h_flex()
                            .id("ai-model-pill")
                            .test_support()
                            .min_w_0()
                            .gap_1()
                            .h(px(26.))
                            .px_2()
                            .rounded_full()
                            .border_1()
                            .border_color(border)
                            .text_size(px(12.))
                            .child(div().size(px(6.)).flex_none().rounded_full().bg(if ai.local() { theme.success } else { danger }))
                            .child(div().truncate().child(model))
                            .on_click(cx.listener(|ws, _, window, cx| ws.open_model_list(window, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("ai-clear")
                            .ghost()
                            .small()
                            .icon(IconName::Trash)
                            .tooltip(t("ai.clear", &[]))
                            .disabled(locked || empty)
                            .on_click(cx.listener(move |ws, _, window, cx| ws.ask_clear_history(key.clone(), window, cx))),
                    )
                    .child(
                        Button::new("ai-close")
                            .ghost()
                            .small()
                            .icon(IconName::X)
                            .tooltip(t("ai.close", &[]))
                            .on_click(cx.listener(|ws, _, window, cx| ws.toggle_companion(window, cx))),
                    ),
            )
            .child(thread)
            .children(usage)
            .child(chips)
            .child(composer)
    }
}
