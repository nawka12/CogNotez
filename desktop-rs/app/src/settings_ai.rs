//! The "Companion (AI)" section of Settings: provider, address, model, API key, context size, SearXNG, connection test.
//! Ported from v5's SettingsAi.svelte. The key lives in the system keychain and is never shown, only "saved".
use crate::ai::{AiForm, ClaudeUi, provider_name};
use crate::i18n::t;
use crate::workspace::Workspace;
use cognotez_core::ai::claude::{ClaudeAuth, claude_login, claude_logout, claude_status, plan_name};
use cognotez_core::ai::{AiConfigPatch, Provider};
use std::time::Duration;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::select::{Select, SelectEvent, SelectItem};
use gpui_kit::component::{ActiveTheme, Disableable, Selectable, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::TestSupportExt;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

/// One row of the model dropdown: the display name, with the description muted after it.
#[derive(Clone)]
pub struct ModelChoice {
    id: String,
    label: SharedString,
    description: Option<SharedString>,
}

impl ModelChoice {
    pub fn new(id: &str, label: &str, description: Option<String>) -> Self {
        ModelChoice { id: id.into(), label: label.to_string().into(), description: description.map(Into::into) }
    }
}

impl SelectItem for ModelChoice {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &String {
        &self.id
    }

    /// Searches the id and the description too, so "4-8" and "everyday" both find something.
    fn matches(&self, query: &str) -> bool {
        let hay = format!("{} {} {}", self.label, self.id, self.description.as_deref().unwrap_or("")).to_lowercase();
        query.to_lowercase().split_whitespace().all(|w| hay.contains(w))
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        h_flex()
            .min_w_0()
            .gap_2()
            .child(div().flex_none().child(self.label.clone()))
            .children(self.description.clone().map(|d| div().min_w_0().truncate().text_sm().opacity(0.6).child(d)))
    }
}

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
                ws.save_ai(ws.ai.model_patch(v), window, cx);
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
        cx.subscribe_in(&f.model_select, window, |ws, _, ev: &SelectEvent<Vec<ModelChoice>>, window, cx| {
            let SelectEvent::Confirm(Some(id)) = ev else { return };
            let id = ws.ai.model_value(id);
            if id != ws.ai.cfg.model {
                ws.save_ai(ws.ai.model_patch(id), window, cx);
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
        // Not now: this runs from inside the dropdown's own confirm.
        cx.defer_in(window, |ws, window, cx| ws.sync_model_select(window, cx));
    }

    /// Puts the listed models in the dropdown and marks the saved one (none marked for a custom id).
    pub(crate) fn sync_model_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items: Vec<ModelChoice> = self
            .ai
            .models
            .iter()
            .map(|m| ModelChoice::new(&m.id, &self.ai.model_label(&m.id), m.description.clone()))
            .collect();
        let key = self.ai.model_key();
        let select = self.ai.form.model_select.clone();
        select.update(cx, |s, cx| {
            s.set_items(items, window, cx);
            s.set_selected_value(&key, window, cx);
        });
        cx.notify();
    }

    /// Re-reads what the settings page shows: the key's state and the saved config.
    pub(crate) fn open_ai_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(c) = cognotez_core::ai::get_config(&self.store) {
            self.ai.cfg = c;
        }
        self.fill_ai_form(window, cx);
        self.load_key_state();
        self.sync_claude(window, cx);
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
        self.sync_claude(window, cx);
        self.refresh_models(window, cx);
    }

    /// The account row only exists for Claude (subscription): look who is signed in, or drop any sign-in in progress.
    fn sync_claude(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai.cfg.provider == Provider::ClaudeCode {
            self.refresh_claude(window, cx);
        } else {
            self.ai.form.claude = ClaudeUi::default(); // kills a running `claude auth login`
        }
    }

    fn refresh_claude(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let env = self.claude.clone();
        let status = cx.background_spawn(async move { claude_status(&env) });
        cx.spawn_in(window, async move |this, cx| {
            let a = status.await;
            this.update(cx, |ws, cx| {
                ws.ai.form.claude.auth = Some(a);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Runs `claude auth login --claudeai` (it opens the browser itself) and watches it: the link it printed shows up as a
    /// fallback, and `claude auth status` is asked every 2 s until it says signed in or the process ends.
    fn claude_sign_in(&mut self, cx: &mut Context<Self>) {
        let login = claude_login(&self.claude);
        let c = &mut self.ai.form.claude;
        c.error = None;
        c.url = None;
        match login {
            Ok(l) => c.login = Some(l),
            Err(e) => c.error = Some(e.to_string()),
        }
        if c.login.is_none() {
            return cx.notify();
        }
        let env = self.claude.clone();
        c.watch = Some(cx.spawn(async move |this, cx| {
            let mut tick = 0u32;
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                tick += 1;
                let seen = this.update(cx, |ws, cx| {
                    let c = &mut ws.ai.form.claude;
                    let login = c.login.as_mut()?;
                    let url = login.url().map(String::from);
                    let exited = login.exited();
                    c.url = url.or(c.url.take());
                    cx.notify();
                    Some(exited)
                });
                let Ok(Some(exited)) = seen else { break };
                if exited.is_none() && !tick.is_multiple_of(4) {
                    continue;
                }
                let env = env.clone();
                let a = cx.background_executor().spawn(async move { claude_status(&env) }).await;
                let signed_in = a.logged_in;
                let over = this.update(cx, |ws, cx| {
                    let c = &mut ws.ai.form.claude;
                    if c.login.is_none() {
                        return true; // cancelled meanwhile
                    }
                    c.auth = Some(a);
                    let over = signed_in || exited.is_some();
                    if over {
                        c.login = None;
                        c.url = None;
                        c.error = (!signed_in).then(|| t("ai.claude.loginFailed", &[]));
                    }
                    cx.notify();
                    over
                });
                if over.unwrap_or(true) {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn claude_cancel_sign_in(&mut self, cx: &mut Context<Self>) {
        let c = &mut self.ai.form;
        (c.claude.login, c.claude.url, c.claude.watch) = (None, None, None);
        cx.notify();
    }

    fn claude_sign_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ai.form.claude.signing_out = true;
        self.ai.form.claude.error = None;
        cx.notify();
        let env = self.claude.clone();
        let job = cx.background_spawn(async move { (claude_logout(&env), claude_status(&env)) });
        cx.spawn_in(window, async move |this, cx| {
            let (out, status) = job.await;
            this.update_in(cx, |ws, window, cx| {
                let c = &mut ws.ai.form.claude;
                (c.signing_out, c.auth) = (false, Some(status));
                if let Err(e) = out {
                    window.push_notification(Notification::error(t("toast.error", &[("message", &e.to_string())])), cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// "Signed in as me@example.com · Pro plan" + Sign out; or Sign in; or waiting for the browser; or not installed.
    fn render_claude_account(&self, cx: &mut Context<Self>) -> AnyElement {
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let c = &self.ai.form.claude;
        let status = |text: String| div().id("ai-claude-account").test_support().aria_label(text.clone()).text_color(muted).child(text);
        let sign_in = || Button::new("ai-claude-sign-in").small().primary().label(t("ai.claude.signIn", &[])).on_click(cx.listener(|ws, _, _, cx| ws.claude_sign_in(cx)));
        if c.login.is_some() {
            return h_flex()
                .gap_2()
                .flex_wrap()
                .justify_end()
                .child(status(t("ai.claude.waiting", &[])))
                .child(Button::new("ai-claude-cancel").small().label(t("confirm.cancel", &[])).on_click(cx.listener(|ws, _, _, cx| ws.claude_cancel_sign_in(cx))))
                .children(c.url.clone().map(|url| {
                    Button::new("ai-claude-link").small().link().label(t("ai.claude.openLink", &[])).on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url)))
                }))
                .into_any_element();
        }
        match &c.auth {
            None => status(t("ai.claude.checking", &[])).into_any_element(),
            Some(ClaudeAuth { installed: false, .. }) => h_flex()
                .gap_2()
                .child(status(t("ai.claude.notInstalled", &[])))
                .child(Button::new("ai-claude-install").small().link().label(t("ai.claude.install", &[])).on_click(cx.listener(|_, _, _, cx| cx.open_url("https://claude.com/claude-code"))))
                .into_any_element(),
            Some(a) if a.logged_in => {
                let who = a.email.clone().unwrap_or_else(|| "Claude".into());
                let text = match &a.plan {
                    Some(p) => t("ai.claude.signedIn", &[("who", &who), ("plan", &plan_name(p))]),
                    None => t("ai.claude.signedInNoPlan", &[("who", &who)]),
                };
                h_flex()
                    .gap_2()
                    .child(status(text))
                    .child(
                        Button::new("ai-claude-sign-out")
                            .small()
                            .label(t("ai.claude.signOut", &[]))
                            .disabled(c.signing_out)
                            .on_click(cx.listener(|ws, _, window, cx| ws.claude_sign_out(window, cx))),
                    )
                    .into_any_element()
            }
            Some(_) => v_flex()
                .items_end()
                .gap_1()
                .child(sign_in())
                .children(c.error.clone().map(|e| div().id("ai-claude-error").test_support().aria_label(e.clone()).text_color(danger).child(e)))
                .into_any_element(),
        }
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
        let conn = match self.ai_conn() {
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
            let (loading, listed) = (f.loading_models, self.ai.models.iter().any(|m| m.id == self.ai.model_key()));
            // A model the list doesn't have (a custom id) is shown as typed; so is the wait.
            let placeholder = match () {
                _ if loading => t("ai.settings.loadingModels", &[]),
                _ if !listed && !c.model.is_empty() => c.model.clone(),
                _ => t("ai.settings.chooseModel", &[]),
            };
            h_flex()
                .items_start()
                .gap_1()
                .child(
                    v_flex()
                        .w(px(270.))
                        .gap_1()
                        .child(
                            Select::new(&f.model_select)
                                .id("ai-model-select")
                                .small()
                                .placeholder(placeholder)
                                .search_placeholder(t("ai.settings.searchModels", &[]))
                                .menu_width(px(400.))
                                .menu_max_h(px(320.))
                                .disabled(loading)
                                .empty(move |_, _| div().py_6().text_center().text_color(muted).child(t("palette.noModels", &[]))),
                        )
                        .child(Input::new(&f.model).id("ai-model").small()),
                )
                .child(
                    Button::new("ai-refresh-models")
                        .ghost()
                        .small()
                        .icon(IconName::RefreshCw)
                        .tooltip(t("ai.settings.refreshModels", &[]))
                        .loading(loading)
                        .disabled(loading)
                        .on_click(cx.listener(|ws, _, window, cx| ws.refresh_models(window, cx))),
                )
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

        let claude = c.provider == Provider::ClaudeCode;
        let account = claude.then(|| self.render_claude_account(cx));
        // Only the levels the selected model takes; Default (no `--effort`) first.
        let levels = self.ai.effort_levels(&c.model);
        let effort = (claude && !levels.is_empty()).then(|| {
            let options: Vec<(String, String)> = std::iter::once(String::new())
                .chain(levels.iter().map(|l| l.to_string()))
                .map(|v| {
                    let label = if v.is_empty() { t("ai.effort.default", &[]) } else { t(&format!("ai.effort.{v}"), &[]) };
                    (v, label)
                })
                .collect();
            let selected = |v: &str| v == c.effort || (v.is_empty() && !levels.contains(&c.effort.as_str()));
            let picked = options.iter().map(|(v, _)| selected(v)).collect::<Vec<_>>();
            ButtonGroup::new("ai-effort")
                .outline()
                .small()
                .children(options.iter().enumerate().map(|(i, (_, label))| Button::new(("ai-effort", i)).label(label.clone()).selected(picked[i])))
                .on_click(cx.listener(move |ws, sel: &Vec<usize>, window, cx| {
                    if let Some((v, _)) = sel.first().and_then(|i| options.get(*i))
                        && *v != ws.ai.cfg.effort
                    {
                        ws.save_ai(AiConfigPatch { effort: Some(v.clone()), ..Default::default() }, window, cx);
                    }
                }))
                .into_any_element()
        });
        v_flex()
            .child(row(t("ai.settings.provider", &[]), providers))
            .children(account.map(|a| row(t("ai.settings.account", &[]), a)))
            .when(!claude, |d| d.child(row(t("ai.settings.baseUrl", &[]), field(&f.base_url, "ai-base-url", 300.))))
            .child(row(t("ai.settings.model", &[]), models))
            .children(effort.map(|e| row(t("ai.settings.effort", &[]), e)))
            .when(!claude, |d| d.child(row(t("ai.settings.apiKey", &[]), key)))
            .when(!f.secure && !claude, |d| d.child(div().pt_2().text_color(danger).child(t("ai.settings.insecure", &[]))))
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
