//! Backups, export, import and pasted images: the Settings "Backups and data" section and the palette actions behind it.
//! Core does the work synchronously (the store is !Send); file pickers are the platform's.
use crate::i18n::t;
use crate::workspace::{Workspace, now_ms};
use chrono::{Local, TimeZone};
use cognotez_core::backup;
use cognotez_core::export::{default_file_name, export_all_markdown, export_note_to};
use cognotez_core::import::files::import_markdown_files;
use cognotez_core::import::v4::V4Result;
use cognotez_core::import::v4_local::read_v4_local_storage;
use cognotez_core::import::v4sync::PassphraseError;
use cognotez_core::import::ImporterDeps;
use cognotez_core::media::Media;
use cognotez_core::model::ExportFormat;
use cognotez_core::secrets::Secrets;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::path::PathBuf;

fn date_time(ms: i64) -> String {
    Local.timestamp_millis_opt(ms).single().map_or_else(String::new, |d| d.format("%b %-d, %Y %H:%M").to_string())
}

fn size(bytes: u64) -> String {
    if bytes < 1 << 20 { format!("{} KB", (bytes / 1024).max(1)) } else { format!("{:.1} MB", bytes as f64 / (1 << 20) as f64) }
}

fn btn(id: impl Into<ElementId>, label: &str) -> Button {
    Button::new(id).small().label(t(label, &[]))
}

fn toast_error(window: &mut Window, e: impl std::fmt::Display, cx: &mut App) {
    window.push_notification(Notification::error(t("toast.error", &[("message", &e.to_string())])), cx);
}

fn import_failed(window: &mut Window, e: &anyhow::Error, cx: &mut App) {
    window.push_notification(Notification::error(t("import.failed", &[("message", &e.to_string())])), cx);
}

/// v5's ImportSummary: label/value rows, then a scrollable list (skipped files, warnings) under `list_title`.
fn summary(window: &mut Window, rows: Vec<(String, String)>, list_title: String, list: Vec<String>, cx: &mut App) {
    window.open_alert_dialog(cx, move |dialog, _, cx| {
        let muted = cx.theme().muted_foreground;
        let body = v_flex()
            .gap_1()
            .children(rows.iter().map(|(k, v)| h_flex().child(div().flex_1().child(k.clone())).child(v.clone())))
            .when(!list.is_empty(), |d| {
                d.child(div().pt_3().font_weight(FontWeight::SEMIBOLD).child(list_title.clone())).child(
                    div()
                        .id("import-details")
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .children(list.iter().map(|l| div().py_0p5().text_size(px(13.)).text_color(muted).child(l.clone()))),
                )
            });
        dialog
            .title(t("import.done", &[]))
            .width(px(480.))
            .child(body)
            .button_props(DialogButtonProps::default().ok_text(t("import.close", &[])))
    });
}

impl Workspace {
    /// Waits for a file picker's answer, then runs `then` with the choice. Cancel does nothing; a picker error is a toast.
    fn ask<T: 'static, E: 'static>(
        rx: impl Future<Output = Result<anyhow::Result<Option<T>>, E>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        cx.spawn_in(window, async move |this, cx| match rx.await {
            Ok(Ok(Some(v))) => {
                this.update_in(cx, |this, window, cx| then(this, v, window, cx)).ok();
            }
            Ok(Err(e)) => {
                this.update_in(cx, |_, window, cx| toast_error(window, e, cx)).ok();
            }
            _ => {}
        })
        .detach();
    }

    fn media(&self) -> anyhow::Result<Media> {
        Media::new(self.dir.join("media"))
    }

    // ---------- backups ----------

    pub(crate) fn back_up_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match backup::create(&self.store, &self.dir, false, Local::now().naive_local()) {
            Ok(_) => {
                self.settings.backups = backup::list(&self.dir);
                window.push_notification(Notification::success(t("toast.backedUp", &[])), cx);
                cx.notify();
            }
            Err(e) => toast_error(window, e, cx),
        }
    }

    fn reveal_backups(&self, cx: &mut Context<Self>) {
        let dir = backup::backups_dir(&self.dir);
        let _ = std::fs::create_dir_all(&dir);
        cx.reveal_path(&dir);
    }

    fn ask_restore(&mut self, id: String, created_at: i64, window: &mut Window, cx: &mut Context<Self>) {
        let ws = cx.entity().downgrade();
        let date = date_time(created_at);
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (ws, id) = (ws.clone(), id.clone());
            dialog
                .title(t("backups.restoreTitle", &[]))
                .description(t("backups.restoreMessage", &[("date", &date)]))
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(t("backups.restore", &[]))
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text(t("confirm.cancel", &[]))
                        .show_cancel(true),
                )
                .on_ok(move |_, window, cx| {
                    ws.update(cx, |this, cx| this.restore(&id, window, cx)).ok();
                    true
                })
        });
    }

    /// Leaves a marker and relaunches; main applies it before the database is opened.
    fn restore(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_all(cx);
        match backup::request_restore(&self.dir, id) {
            Ok(()) => cx.restart(),
            Err(e) => toast_error(window, e, cx),
        }
    }

    // ---------- export ----------

    pub(crate) fn export_note(&mut self, id: &str, format: ExportFormat, window: &mut Window, cx: &mut Context<Self>) {
        self.flush(id, cx);
        let Some(i) = self.doc_index(id) else { return };
        let name = default_file_name(&self.tabs[i].note.title, format);
        let dir = dirs::document_dir().or_else(dirs::home_dir).unwrap_or_default();
        let id = id.to_string();
        Self::ask(cx.prompt_for_new_path(&dir, Some(&name)), window, cx, move |this, path, window, cx| {
            match export_note_to(&this.store, &id, format, &path) {
                Ok(()) => window.push_notification(Notification::success(t("toast.exported", &[("path", &path.display().to_string())])), cx),
                Err(e) => toast_error(window, e, cx),
            }
        });
    }

    pub(crate) fn export_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_all(cx);
        let options = PathPromptOptions { files: false, directories: true, multiple: false, prompt: None };
        Self::ask(cx.prompt_for_paths(options), window, cx, |this, dirs, window, cx| {
            let Some(dir) = dirs.first() else { return };
            match export_all_markdown(&this.store, &this.dir.join("media"), dir) {
                Ok(r) => window.push_notification(Notification::success(t("toast.exportedAll", &[("path", &r.dir.display().to_string())])), cx),
                Err(e) => toast_error(window, e, cx),
            }
        });
    }

    // ---------- import ----------

    pub(crate) fn import_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = PathPromptOptions { files: true, directories: false, multiple: true, prompt: None };
        Self::ask(cx.prompt_for_paths(options), window, cx, |this, paths, window, cx| {
            let done = this.media().and_then(|m| import_markdown_files(&this.store, &m, &paths, now_ms()));
            let r = match done {
                Ok(r) => r,
                Err(e) => return import_failed(window, &e, cx),
            };
            this.reload(cx);
            let n = r.ids.len().to_string();
            if r.skipped.is_empty() {
                return window.push_notification(Notification::success(t("toast.importedFiles", &[("n", &n)])), cx);
            }
            let skipped = r.skipped.iter().map(|k| format!("{}: {}", k.name, k.reason)).collect();
            let title = t("import.filesSkipped", &[("n", &r.skipped.len().to_string())]);
            summary(window, vec![(t("import.notes", &[]), n)], title, skipped, cx);
        });
    }

    /// Runs one v4 importer, then shows the summary. The error is the caller's: an encrypted file asks for its passphrase.
    fn run_v4(&mut self, window: &mut Window, cx: &mut Context<Self>, run: impl FnOnce(&ImporterDeps, i64) -> anyhow::Result<V4Result>) -> anyhow::Result<()> {
        let media = self.media()?;
        // An empty path would read v4 files relative to the working folder.
        let v4_dir = self.v4_dir.clone().ok_or_else(|| anyhow::anyhow!("no home folder"))?;
        // Secrets::system() registers the platform keyring, so it is only built when no test has set one.
        let system;
        let secrets = match &self.secrets {
            Some(s) => s,
            None => {
                system = Secrets::system();
                &system
            }
        };
        let read = || read_v4_local_storage(&v4_dir);
        let deps = ImporterDeps { store: &self.store, secrets, media: &media, v4_dir: &v4_dir, read_local_storage: &read };
        let stats = run(&deps, now_ms())?.stats;
        self.reload(cx);
        let mut rows = vec![
            (t("import.notes", &[]), stats.notes.to_string()),
            (t("import.media", &[]), stats.media.to_string()),
            (t("import.locked", &[]), stats.locked.to_string()),
        ];
        if stats.skipped_existing > 0 {
            rows.push((t("import.skipped", &[]), stats.skipped_existing.to_string()));
        }
        let title = t("import.warnings", &[("n", &stats.warnings.len().to_string())]);
        summary(window, rows, title, stats.warnings, cx);
        Ok(())
    }

    pub(crate) fn import_v4(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.run_v4(window, cx, |d, now| d.run(None, now)) {
            import_failed(window, &e, cx);
        }
    }

    pub(crate) fn import_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = PathPromptOptions { files: true, directories: false, multiple: false, prompt: None };
        Self::ask(cx.prompt_for_paths(options), window, cx, |this, paths, window, cx| {
            if let Some(path) = paths.into_iter().next() {
                this.import_path(path, None, window, cx);
            }
        });
    }

    fn import_path(&mut self, path: PathBuf, passphrase: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let p = path.clone();
        let Err(e) = self.run_v4(window, cx, move |d, now| d.from_file(&p, passphrase.as_deref(), now)) else { return };
        match e.downcast_ref::<PassphraseError>() {
            Some(pe) => self.ask_passphrase(path, *pe == PassphraseError::Wrong, window, cx),
            None => import_failed(window, &e, cx),
        }
    }

    fn ask_passphrase(&mut self, path: PathBuf, wrong: bool, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let (ws, first) = (cx.entity().downgrade(), input.clone());
        window.open_alert_dialog(cx, move |dialog, _, cx| {
            let (ws, path, input) = (ws.clone(), path.clone(), input.clone());
            let danger = cx.theme().danger;
            let form = v_flex()
                .gap_2()
                .pt_2()
                .child(t("import.passLabel", &[]))
                .child(Input::new(&input).id("import-passphrase"))
                .when(wrong, |d| d.child(div().text_color(danger).child(t("import.passWrong", &[]))));
            let field = input.clone();
            dialog
                .title(t("import.passTitle", &[]))
                .description(t("import.passBody", &[]))
                .width(px(420.))
                .child(form)
                .button_props(DialogButtonProps::default().ok_text(t("import.button", &[])).cancel_text(t("confirm.cancel", &[])).show_cancel(true))
                .on_ok(move |_, window, cx| {
                    let pass = field.read(cx).value().to_string();
                    if pass.is_empty() {
                        return false;
                    }
                    // Run once this dialog has closed, so a "wrong passphrase" dialog isn't closed with it.
                    let (ws, path) = (ws.clone(), path.clone());
                    window.defer(cx, move |window, cx| {
                        ws.update(cx, |this, cx| this.import_path(path, Some(pass), window, cx)).ok();
                    });
                    true
                })
        });
        first.update(cx, |s, cx| s.focus(window, cx));
    }

    // ---------- images ----------

    /// The editor's paste hook: an image on the clipboard becomes a media file and a Markdown link at the cursor.
    /// False (not an image) leaves the paste to the editor.
    pub(crate) fn paste_image(&mut self, id: &str, item: &ClipboardItem, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(img) = item.entries().iter().find_map(|e| if let ClipboardEntry::Image(i) = e { Some(i) } else { None }) else {
            return false;
        };
        let Some(i) = self.doc_index(id) else { return false };
        match self.media().and_then(|m| m.import_bytes(&self.store, &img.bytes, img.format.mime_type())) {
            Ok(r) => self.tabs[i].body.update(cx, |s, cx| s.insert(format!("![]({})", r.url), window, cx)),
            Err(_) => window.push_notification(Notification::error(t("toast.imageFailed", &[])), cx),
        }
        true
    }

    // ---------- settings section ----------

    pub(crate) fn render_data(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let backups = self.settings.backups.iter().enumerate().map(|(i, b)| {
            let (id, at) = (b.id.clone(), b.created_at);
            let kind = t(if b.auto { "backups.auto" } else { "backups.manual" }, &[]);
            h_flex()
                .py_2()
                .gap_4()
                .border_b_1()
                .border_color(theme.border)
                .child(div().flex_1().child(date_time(at)))
                .child(div().text_color(muted).child(format!("{kind} · {}", size(b.bytes))))
                .child(btn(("backup-restore", i), "backups.restore").on_click(cx.listener(move |this, _, window, cx| this.ask_restore(id.clone(), at, window, cx))))
        });
        v_flex()
            .child(div().text_size(px(13.)).text_color(muted).child(t("backups.help", &[])))
            .child(
                h_flex()
                    .py_3()
                    .gap_2()
                    .child(btn("backup-now", "backups.now").primary().on_click(cx.listener(|this, _, window, cx| this.back_up_now(window, cx))))
                    .child(btn("backup-reveal", "backups.reveal").on_click(cx.listener(|this, _, _, cx| this.reveal_backups(cx)))),
            )
            .children(backups)
            .when(self.settings.backups.is_empty(), |d| d.child(div().text_color(muted).child(t("backups.none", &[]))))
            .child(div().pt_3().pb_1().text_color(muted).font_weight(FontWeight::SEMIBOLD).child(t("settings.moveData", &[])))
            .child(
                h_flex()
                    .py_2()
                    .gap_2()
                    .flex_wrap()
                    .child(btn("export-all", "data.exportAll").on_click(cx.listener(|this, _, window, cx| this.export_all(window, cx))))
                    .child(btn("import-files", "data.importFiles").on_click(cx.listener(|this, _, window, cx| this.import_files(window, cx))))
                    .child(btn("import-v4", "data.importV4").on_click(cx.listener(|this, _, window, cx| this.import_v4(window, cx))))
                    .child(btn("import-file", "import.driveButton").on_click(cx.listener(|this, _, window, cx| this.import_file(window, cx)))),
            )
            .child(div().text_size(px(13.)).text_color(muted).child(t("import.driveHint", &[])))
    }
}
