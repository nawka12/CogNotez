//! v5's Settings page, shown in place of the note. Same setting keys as v5, so both apps share prefs.
use crate::i18n::{LANGS, t};
use crate::palette::THEMES;
use crate::workspace::Workspace;
use cognotez_core::Store;
use cognotez_core::model::BackupInfo;
use cognotez_core::templates::{self, Template};
use gpui_kit::component::IndexPath;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariant, ButtonVariants};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{ActiveTheme, Selectable, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::TestSupportExt;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

/// `ui.font_size`: v5's 1rem / 1.125rem / 1.3rem.
const FONT_SIZES: [(&str, f32); 3] = [("small", 16.), ("medium", 18.), ("large", 20.8)];
/// `ui.note_width`: v5's 42rem / 63rem / none.
const NOTE_WIDTHS: [(&str, Option<f32>); 3] = [("narrow", Some(672.)), ("wide", Some(1008.)), ("full", None)];

type LangSelect = Entity<SelectState<Vec<SharedString>>>;

pub struct Settings {
    pub open: bool,
    pub font_size: &'static str,
    pub note_width: &'static str,
    lang: LangSelect,
    custom: Vec<Template>,
    pub backups: Vec<BackupInfo>,
    pub scroll: ScrollHandle,
    _sub: Subscription,
}

fn pick<T: Copy>(table: &[(&'static str, T)], v: Option<String>, default: &'static str) -> &'static str {
    table.iter().map(|(k, _)| *k).find(|k| Some(*k) == v.as_deref()).unwrap_or(default)
}

/// "System" first, then the languages by their own names.
fn lang_select(pref: &str, window: &mut Window, cx: &mut Context<Workspace>) -> (LangSelect, Subscription) {
    let mut names: Vec<SharedString> = vec![t("settings.languageSystem", &[]).into()];
    names.extend(LANGS.iter().map(|(_, n)| SharedString::from(*n)));
    let ix = LANGS.iter().position(|(c, _)| *c == pref).map_or(0, |i| i + 1);
    let state = cx.new(|cx| SelectState::new(names, Some(IndexPath::new(ix)), window, cx));
    let sub = cx.subscribe_in(&state, window, |ws, _, ev: &SelectEvent<Vec<SharedString>>, window, cx| {
        let SelectEvent::Confirm(Some(name)) = ev else { return };
        let code = LANGS.iter().find(|(_, n)| *n == name.as_ref()).map_or("system", |(c, _)| *c);
        ws.set_language(code, window, cx);
    });
    (state, sub)
}

impl Settings {
    pub fn new(store: &Store, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let get = |k: &str| store.setting_get(k).ok().flatten().and_then(|v| v.as_str().map(String::from));
        let (lang, sub) = lang_select(&get("ui.language").unwrap_or_default(), window, cx);
        Self {
            open: false,
            font_size: pick(&FONT_SIZES, get("ui.font_size"), "medium"),
            note_width: pick(&NOTE_WIDTHS, get("ui.note_width"), "wide"),
            lang,
            custom: vec![],
            backups: vec![],
            scroll: ScrollHandle::new(),
            _sub: sub,
        }
    }

    pub fn font_px(&self) -> f32 {
        FONT_SIZES.iter().find(|(k, _)| *k == self.font_size).map_or(18., |(_, v)| *v)
    }

    pub fn note_max(&self) -> Option<f32> {
        NOTE_WIDTHS.iter().find(|(k, _)| *k == self.note_width).and_then(|(_, v)| *v)
    }
}

impl Workspace {
    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let get = |k: &str| self.store.setting_get(k).ok().flatten();
        let (custom, seeded) = templates::seed_custom(get("templates.custom").as_ref(), get("import.v4_templates").as_ref());
        if seeded {
            let _ = self.store.setting_set("templates.custom", &serde_json::json!(custom));
        }
        self.settings.custom = custom;
        self.settings.backups = cognotez_core::backup::list(&self.dir);
        self.settings.open = true;
        self.open_ai_settings(window, cx);
        cx.notify();
    }

    fn save_pref(&mut self, key: &str, v: &str, cx: &mut Context<Self>) {
        if let Err(e) = self.store.setting_set(key, &serde_json::json!(v)) {
            self.fail(e, cx);
        }
        cx.notify();
    }

    fn set_language(&mut self, code: &str, window: &mut Window, cx: &mut Context<Self>) {
        crate::i18n::set_lang(code);
        self.save_pref("ui.language", code, cx);
        // Its "System" label is in the old language.
        let (lang, sub) = lang_select(code, window, cx);
        self.settings.lang = lang;
        self.settings._sub = sub;
    }

    fn confirm_delete_template(&mut self, tpl: &Template, window: &mut Window, cx: &mut Context<Self>) {
        let (id, name) = (tpl.id.clone(), tpl.name.clone());
        let ws = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (ws, id) = (ws.clone(), id.clone());
            dialog
                .title(t("templates.deleteTitle", &[]))
                .description(t("templates.deleteMessage", &[("name", &name)]))
                .button_props(
                    gpui_kit::component::dialog::DialogButtonProps::default()
                        .ok_text(t("templates.delete", &[]))
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text(t("confirm.cancel", &[]))
                        .show_cancel(true),
                )
                .on_ok(move |_, _, cx| {
                    ws.update(cx, |this, cx| {
                        this.settings.custom.retain(|x| x.id != id);
                        let v = serde_json::json!(this.settings.custom);
                        if let Err(e) = this.store.setting_set("templates.custom", &v) {
                            this.fail(e, cx);
                        }
                        cx.notify();
                    })
                    .ok();
                    true
                })
        });
    }

    pub(crate) fn render_settings(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let h2 = |s: &str| div().pt_6().pb_2().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(t(s, &[]));
        let h3 = |s: &str| div().pt_3().pb_1().text_color(muted).font_weight(FontWeight::SEMIBOLD).child(t(s, &[]));
        let row = |label: String, control: AnyElement| {
            h_flex().py_2().gap_4().border_b_1().border_color(theme.border).child(div().flex_1().child(label)).child(control)
        };
        // A segmented control over one setting; `on` is the current value.
        let seg = |id: &'static str, keys: Vec<&'static str>, labels: Vec<String>, on: &str, cx: &mut Context<Self>, set: fn(&mut Self, &'static str, &mut Window, &mut Context<Self>)| {
            let ws = cx.entity().downgrade();
            let keys2 = keys.clone();
            ButtonGroup::new(id)
                .outline()
                .small()
                .children(keys.iter().zip(labels).enumerate().map(|(i, (k, l))| Button::new((id, i)).label(l).selected(*k == on)))
                .on_click(move |sel: &Vec<usize>, window, cx| {
                    if let Some(k) = sel.first().and_then(|i| keys2.get(*i)).copied() {
                        ws.update(cx, |this, cx| set(this, k, window, cx)).ok();
                    }
                })
                .into_any_element()
        };

        let theme_pref = self.setting_str("ui.theme").unwrap_or_else(|| "system".into());
        let general = v_flex()
            .child(h2("settings.general"))
            .child(row(
                t("settings.theme", &[]),
                seg("theme", THEMES.to_vec(), THEMES.iter().map(|k| t(&format!("theme.{k}"), &[])).collect(), &theme_pref, cx, |ws, k, w, cx| ws.set_theme(k, w, cx)),
            ))
            .child(row(t("settings.language", &[]), div().w(px(200.)).child(Select::new(&self.settings.lang).small()).into_any_element()));

        let sizes: Vec<&str> = FONT_SIZES.iter().map(|(k, _)| *k).collect();
        let widths: Vec<&str> = NOTE_WIDTHS.iter().map(|(k, _)| *k).collect();
        let editor = v_flex()
            .child(h2("settings.editor"))
            .child(row(
                t("settings.fontSize", &[]),
                seg("font-size", sizes.clone(), sizes.iter().map(|k| t(&format!("settings.size.{k}"), &[])).collect(), self.settings.font_size, cx, |ws, k, _, cx| {
                    ws.settings.font_size = k;
                    ws.save_pref("ui.font_size", k, cx);
                }),
            ))
            .child(row(
                t("settings.noteWidth", &[]),
                seg("note-width", widths.clone(), widths.iter().map(|k| t(&format!("settings.width.{k}"), &[])).collect(), self.settings.note_width, cx, |ws, k, _, cx| {
                    ws.settings.note_width = k;
                    ws.save_pref("ui.note_width", k, cx);
                }),
            ));

        let ai = v_flex().child(h2("settings.ai")).child(self.render_ai_settings(cx));
        let custom = self.settings.custom.iter().enumerate().map(|(i, tpl)| {
            let tpl2 = tpl.clone();
            row(
                tpl.name.clone(),
                Button::new(("tpl-delete", i))
                    .danger()
                    .small()
                    .label(t("templates.delete", &[]))
                    .on_click(cx.listener(move |this, _, window, cx| this.confirm_delete_template(&tpl2, window, cx)))
                    .into_any_element(),
            )
        });
        let builtins = templates::builtins();
        let templates = v_flex()
            .child(h2("settings.templates"))
            .child(div().text_color(muted).child(t("templates.help", &[])))
            .child(h3("templates.yours"))
            .children(custom)
            .when(self.settings.custom.is_empty(), |d| d.child(div().text_color(muted).child(t("templates.none", &[]))))
            .child(h3("templates.builtin"))
            .children(builtins.iter().map(|tpl| div().py_1().child(tpl.name.clone())));

        let data = v_flex().child(h2("settings.data")).child(self.render_data(cx));

        let about = v_flex()
            .child(h2("settings.about"))
            .child(row(t("about.version", &[]), div().text_color(muted).child(env!("CARGO_PKG_VERSION")).into_any_element()))
            .child(row(t("about.dataFolder", &[]), div().text_color(muted).child(self.dir.display().to_string()).into_any_element()));

        div().id("settings").test_support().flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.settings.scroll).child(
            div().flex().justify_center().child(
                v_flex()
                    .w_full()
                    .max_w(px(720.))
                    .px_10()
                    .py_8()
                    .child(
                        h_flex()
                            .child(div().flex_1().font_family(crate::theme::READ_FONT).text_size(px(26.)).child(t("settings.title", &[])))
                            .child(
                                Button::new("settings-back")
                                    .small()
                                    .icon(IconName::ArrowLeft)
                                    .label(t("settings.back", &[]))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.settings.open = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(general)
                    .child(editor)
                    .child(ai)
                    .child(templates)
                    .child(data)
                    .child(about),
            ),
        )
    }
}
