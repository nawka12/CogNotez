//! The "Companion (AI)" section of Settings: provider, address, model, API key, context size, SearXNG, connection test.
//! Ported from v5's SettingsAi.svelte. The key lives in the system keychain and is never shown, only "saved".
use crate::ai::{AiForm, provider_name};
use crate::i18n::t;
use crate::workspace::Workspace;
use cognotez_core::ai::{AiConfigPatch, Provider};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, Disableable, Selectable, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::TestSupportExt;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

type Commit = fn(&mut Workspace, String, &mut Window, &mut Context<Workspace>);

/// Saves a field when Enter is pressed in it or it loses focus.
fn on_commit(input: &Entity<InputState>, window: &mut Window, cx: &mut Context<Workspace>, commit: Commit) -> Subscription {
    cx.subscribe_in(input, window, move |ws, input, ev: &InputEvent, window, cx| {
        if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
            let v = input.read(cx).value().trim().to_string();
            commit(ws, v, window, cx);
        }
    })
}

pub fn subscribe(f: &AiForm, window: &mut Window, cx: &mut Context<Workspace>) -> Vec<Subscription> {
    vec![
        on_commit(&f.base_url, window, cx, |ws, v, window, cx| {
            if v != ws.ai.cfg.base_url {
                ws.save_ai_and_list(AiConfigPatch { base_url: Some(v), ..Default::default() }, window, cx);
            }
        }),
        on_commit(&f.model, window, cx, |ws, v, window, cx| {
            if v != ws.ai.cfg.model {
                ws.save_ai(AiConfigPatch { model: Some(v), ..Default::default() }, window, cx);
            }
        }),
        on_commit(&f.context, window, cx, |ws, v, window, cx| {
            // A non-number is sent as 0, which core refuses with its own range message.
            let n = v.parse::<i64>().unwrap_or(0);
            if n != ws.ai.cfg.context_tokens {
                ws.save_ai(AiConfigPatch { context_tokens: Some(n), ..Default::default() }, window, cx);
            }
        }),
        on_commit(&f.searxng, window, cx, |ws, v, window, cx| {
            if v != ws.ai.cfg.searxng_url {
                ws.save_ai(AiConfigPatch { searxng_url: Some(v), ..Default::default() }, window, cx);
            }
        }),
        cx.subscribe_in(&f.key, window, |ws, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                ws.save_key(window, cx);
            }
        }),
    ]
}

impl Workspace {
    /// Copies the saved config into the form's inputs.
    pub(crate) fn fill_ai_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (c, f) = (self.ai.cfg.clone(), &self.ai.form);
        for (input, v) in [(&f.base_url, c.base_url), (&f.model, c.model), (&f.context, c.context_tokens.to_string()), (&f.searxng, c.searxng_url)] {
            input.update(cx, |s, cx| s.set_value(v, window, cx));
        }
    }

    /// Re-reads what the settings page shows: the key's state and the saved config.
    pub(crate) fn open_ai_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(c) = cognotez_core::ai::get_config(&self.store) {
            self.ai.cfg = c;
        }
        self.fill_ai_form(window, cx);
        self.load_key_state();
        // Tests never reach for a model server of their own accord.
        if !cfg!(test) {
            self.refresh_models(window, cx);
        }
    }

    fn load_key_state(&mut self) {
        let name = self.api_key_name();
        let secrets = self.secrets();
        let (saved, secure) = (secrets.has(name), secrets.status().secure);
        let f = &mut self.ai.form;
        (f.key_saved, f.secure, f.replacing) = (saved, secure, false);
    }

    /// A new provider or address may list different models.
    pub(crate) fn save_ai_and_list(&mut self, patch: AiConfigPatch, window: &mut Window, cx: &mut Context<Self>) {
        self.save_ai(patch, window, cx);
        self.load_key_state();
        self.refresh_models(window, cx);
    }

    fn save_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.ai.form.key.read(cx).value().trim().to_string();
        if value.is_empty() {
            return;
        }
        let name = self.api_key_name();
        match self.secrets().set(name, &value) {
            Ok(()) => {
                self.ai.form.key.update(cx, |s, cx| s.set_value("", window, cx));
                self.load_key_state();
            }
            Err(e) => window.push_notification(Notification::error(t("toast.error", &[("message", &e.to_string())])), cx),
        }
        cx.notify();
    }

    fn remove_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.api_key_name();
        match self.secrets().delete(name) {
            Ok(()) => self.load_key_state(),
            Err(e) => window.push_notification(Notification::error(t("toast.error", &[("message", &e.to_string())])), cx),
        }
        cx.notify();
    }

    pub(crate) fn test_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let secrets = self.secrets.get_or_insert_with(cognotez_core::secrets::Secrets::system);
        let conn = match cognotez_core::ai::conn(&self.store, secrets) {
            Ok(c) => c,
            Err(e) => return window.push_notification(Notification::error(t("toast.error", &[("message", &e.to_string())])), cx),
        };
        self.ai.form.testing = true;
        self.ai.form.result = None;
        cx.notify();
        let test = cx.background_spawn(async move { conn.test() });
        cx.spawn_in(window, async move |this, cx| {
            let status = test.await;
            this.update(cx, |ws, cx| {
                ws.ai.form.testing = false;
                ws.ai.form.result = Some(status.clone());
                ws.ai.status = Some(status);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn render_ai_settings(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (muted, danger, border) = (theme.muted_foreground, theme.danger, theme.border);
        let (c, f) = (&self.ai.cfg, &self.ai.form);
        let row = |label: String, control: AnyElement| h_flex().py_2().gap_4().border_b_1().border_color(border).child(div().flex_1().child(label)).child(control);
        let field = |input: &Entity<InputState>, id: &'static str, w: f32| div().w(px(w)).child(Input::new(input).id(id)).into_any_element();
        let help = |key: &str| div().pt_2().text_size(px(13.)).text_color(muted).child(t(key, &[]));

        let providers = ButtonGroup::new("ai-provider")
            .outline()
            .small()
            .children(Provider::ALL.iter().enumerate().map(|(i, p)| {
                Button::new(("ai-provider", i)).label(t(&format!("ai.provider.{}", provider_name(*p)), &[])).selected(*p == c.provider)
            }))
            .on_click(cx.listener(|ws, sel: &Vec<usize>, window, cx| {
                if let Some(p) = sel.first().and_then(|i| Provider::ALL.get(*i)).copied()
                    && p != ws.ai.cfg.provider
                {
                    ws.save_ai_and_list(AiConfigPatch { provider: Some(p), model: Some(String::new()), ..Default::default() }, window, cx);
                }
            }))
            .into_any_element();

        let models = {
            let picks = self.ai.models.iter().take(8).enumerate().map(|(i, m)| {
                let id = m.clone();
                Button::new(("ai-model-pick", i))
                    .xsmall()
                    .outline()
                    .label(m.clone())
                    .selected(*m == c.model)
                    .on_click(cx.listener(move |ws, _, window, cx| ws.set_model(&id, window, cx)))
            });
            v_flex()
                .items_end()
                .gap_1()
                .child(
                    h_flex().gap_1().child(field(&f.model, "ai-model", 270.)).child(
                        Button::new("ai-refresh-models")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .tooltip(t("ai.settings.refreshModels", &[]))
                            .disabled(f.loading_models)
                            .on_click(cx.listener(|ws, _, window, cx| ws.refresh_models(window, cx))),
                    ),
                )
                .child(h_flex().flex_wrap().justify_end().max_w(px(330.)).gap_1().children(picks))
                .into_any_element()
        };

        let key = if f.key_saved && !f.replacing {
            h_flex()
                .gap_2()
                .child(div().id("ai-key-saved").test_support().text_color(muted).child(t("ai.settings.keySaved", &[])))
                .child(Button::new("ai-key-replace").small().label(t("ai.settings.replace", &[])).on_click(cx.listener(|ws, _, _, cx| {
                    ws.ai.form.replacing = true;
                    cx.notify();
                })))
                .child(Button::new("ai-key-remove").small().danger().label(t("ai.settings.remove", &[])).on_click(cx.listener(|ws, _, window, cx| ws.remove_key(window, cx))))
                .into_any_element()
        } else {
            h_flex()
                .gap_2()
                .child(field(&f.key, "ai-key", 220.))
                .child(Button::new("ai-key-save").small().label(t("ai.settings.saveKey", &[])).on_click(cx.listener(|ws, _, window, cx| ws.save_key(window, cx))))
                .when(f.replacing, |d| {
                    d.child(Button::new("ai-key-cancel").small().label(t("confirm.cancel", &[])).on_click(cx.listener(|ws, _, _, cx| {
                        ws.ai.form.replacing = false;
                        cx.notify();
                    })))
                })
                .into_any_element()
        };

        let result = f.result.as_ref().map(|r| {
            let (text, color) = if r.ok {
                let place = t(if r.local { "ai.settings.onThisComputer" } else { "ai.settings.overInternet" }, &[]);
                (t("ai.settings.testOk", &[("model", &r.model), ("where", &place)]), muted)
            } else {
                (t("ai.settings.testBad", &[("message", r.error.as_deref().unwrap_or(""))]), danger)
            };
            div().id("ai-test-result").test_support().aria_label(text.clone()).text_color(color).child(text)
        });

        v_flex()
            .child(row(t("ai.settings.provider", &[]), providers))
            .child(row(t("ai.settings.baseUrl", &[]), field(&f.base_url, "ai-base-url", 300.)))
            .child(row(t("ai.settings.model", &[]), models))
            .child(row(t("ai.settings.apiKey", &[]), key))
            .when(!f.secure, |d| d.child(div().pt_2().text_color(danger).child(t("ai.settings.insecure", &[]))))
            .child(row(t("ai.settings.context", &[]), field(&f.context, "ai-context", 300.)))
            .child(row(t("ai.settings.searxng", &[]), field(&f.searxng, "ai-searxng", 300.)))
            .child(help("ai.settings.searxngHelp"))
            .child(
                h_flex()
                    .py_3()
                    .gap_3()
                    .child(
                        Button::new("ai-test")
                            .small()
                            .label(t(if f.testing { "ai.settings.testing" } else { "ai.settings.test" }, &[]))
                            .disabled(f.testing)
                            .on_click(cx.listener(|ws, _, window, cx| ws.test_connection(window, cx))),
                    )
                    .children(result),
            )
            .child(help("ai.settings.privacy"))
    }
}
