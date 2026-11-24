//! Locked notes: unlock panel, set/change password, lock now, remove lock, idle auto-lock. Ported from v5's
//! LockedPanel, PasswordDialog and actions.ts. Key derivation (600k PBKDF2 rounds) runs on a background thread.
use crate::i18n::t;
use crate::workspace::Workspace;
use cognotez_core::crypto::notecrypto::WrongPassword;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, Disableable, WindowExt, h_flex, v_flex};
use gpui_kit::*;

/// v5's PasswordDialog MIN.
const PW_MIN: usize = 8;

/// The set/change password form, shown in a dialog. Its own entity so it re-renders while the key is derived.
pub struct PasswordForm {
    ws: WeakEntity<Workspace>,
    id: String,
    set: bool,
    pw: Entity<InputState>,
    confirm: Entity<InputState>,
    error: String,
    busy: bool,
    _subs: Vec<Subscription>,
}

impl PasswordForm {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let (pw, confirm) = (self.pw.read(cx).value().to_string(), self.confirm.read(cx).value().to_string());
        self.error = if pw.encode_utf16().count() < PW_MIN {
            t("pw.tooShort", &[])
        } else if pw != confirm {
            t("pw.mismatch", &[])
        } else {
            String::new()
        };
        if !self.error.is_empty() {
            return cx.notify();
        }
        let Some(ws) = self.ws.upgrade() else { return };
        // The store encrypts what is stored, so store the latest text first.
        let job = ws.update(cx, |ws, cx| {
            ws.flush(&self.id, cx);
            ws.store.password_job(&self.id, &pw)
        });
        let job = match job {
            Ok(j) => j,
            Err(e) => {
                self.error = t("pw.failed", &[("message", &e.to_string())]);
                return cx.notify();
            }
        };
        self.busy = true;
        cx.notify();
        let (id, set, ws) = (self.id.clone(), self.set, self.ws.clone());
        let derive = cx.background_spawn(async move { job.run() });
        cx.spawn_in(window, async move |form, cx| {
            let key = derive.await;
            let done = ws.update_in(cx, |ws, window, cx| {
                let r = ws.store.set_password_finish(key);
                if r.is_ok() {
                    ws.adopt(&id, window, cx);
                    window.close_dialog(cx);
                    window.push_notification(Notification::success(t(if set { "toast.lockSet" } else { "toast.passwordChanged" }, &[])), cx);
                }
                r
            });
            form.update(cx, |form, cx| {
                form.busy = false;
                if let Ok(Err(e)) = done {
                    form.error = t("pw.failed", &[("message", &e.to_string())]);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for PasswordForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let ok = if self.busy {
            t("pw.working", &[])
        } else {
            t(if self.set { "pw.setOk" } else { "pw.changeOk" }, &[])
        };
        v_flex()
            .id("password-form")
            .gap_2()
            .child(div().text_color(theme.danger).child(t("pw.warning", &[])))
            .child(div().pt_2().child(t("pw.password", &[])))
            .child(Input::new(&self.pw).id("pw-new").disabled(self.busy))
            .child(div().text_size(px(12.)).text_color(theme.muted_foreground).child(t("pw.hint", &[])))
            .child(div().pt_2().child(t("pw.confirm", &[])))
            .child(Input::new(&self.confirm).id("pw-confirm").disabled(self.busy))
            .child(div().id("pw-error").min_h(px(20.)).text_color(theme.danger).child(self.error.clone()))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("pw-cancel")
                            .label(t("pw.cancel", &[]))
                            .disabled(self.busy)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("pw-ok")
                            .primary()
                            .label(ok)
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

impl Workspace {
    /// Rebuilds the open tab from the store, e.g. after its key came or went.
    pub(crate) fn adopt(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.doc_index(id) else { return };
        match self.store.get(id) {
            Ok(note) => self.tabs[i] = crate::note_view::Doc::new(note, window, cx),
            Err(e) => self.fail(e, cx),
        }
        self.reload(cx);
    }

    pub(crate) fn unlock(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.doc_index(id) else { return };
        let doc = &mut self.tabs[i];
        let pw = doc.pw.read(cx).value().to_string();
        if doc.unlocking || pw.is_empty() {
            return;
        }
        let job = match self.store.unlock_job(id, &pw) {
            Ok(j) => j,
            Err(e) => {
                doc.unlock_error = t("locked.failed", &[("message", &e.to_string())]);
                return cx.notify();
            }
        };
        doc.unlocking = true;
        doc.unlock_error.clear();
        cx.notify();
        let id = id.to_string();
        let derive = cx.background_spawn(async move { job.run() });
        cx.spawn_in(window, async move |this, cx| {
            let opened = derive.await;
            this.update_in(cx, |this, window, cx| {
                match opened.and_then(|u| this.store.unlock_finish(u)) {
                    Ok(_) => {
                        this.adopt(&id, window, cx);
                        if let Some(i) = this.doc_index(&id) {
                            this.tabs[i].body.update(cx, |s, cx| s.focus(window, cx));
                        }
                    }
                    Err(e) => {
                        if let Some(i) = this.doc_index(&id) {
                            let doc = &mut this.tabs[i];
                            doc.unlocking = false;
                            doc.unlock_error = if e.downcast_ref::<WrongPassword>().is_some() {
                                t("locked.wrong", &[])
                            } else {
                                t("locked.failed", &[("message", &e.to_string())])
                            };
                            doc.pw.update(cx, |s, cx| s.set_value("", window, cx));
                        }
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// v5's askPassword: set on a plain note, change on an unlocked one.
    pub(crate) fn ask_password(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.doc_index(id) else { return };
        let set = !self.tabs[i].note.locked;
        let ws = cx.entity().downgrade();
        let id = id.to_string();
        let form = cx.new(|cx| {
            let mut input = |cx: &mut Context<PasswordForm>| cx.new(|cx| InputState::new(window, cx).masked(true));
            let (pw, confirm) = (input(cx), input(cx));
            let enter = |this: &mut PasswordForm, _: &Entity<InputState>, ev: &InputEvent, window: &mut Window, cx: &mut Context<PasswordForm>| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.submit(window, cx);
                }
            };
            let subs = vec![cx.subscribe_in(&pw, window, enter), cx.subscribe_in(&confirm, window, enter)];
            PasswordForm { ws, id, set, pw, confirm, error: String::new(), busy: false, _subs: subs }
        });
        let first = form.read(cx).pw.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title(t(if set { "pw.setTitle" } else { "pw.changeTitle" }, &[])).w(px(420.)).child(form.clone())
        });
        first.update(cx, |s, cx| s.focus(window, cx));
    }

    /// Saves, then drops the key; the tab goes back to the lock panel.
    pub(crate) fn lock_now(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.flush(id, cx);
        if self.doc_index(id).is_some_and(|i| self.tabs[i].failed) {
            let msg = t("toast.error", &[("message", &t("save.failed", &[]))]);
            return window.push_notification(Notification::error(msg), cx);
        }
        self.store.lock(id);
        self.adopt(id, window, cx);
        window.push_notification(Notification::info(t("toast.locked", &[])), cx);
    }

    pub(crate) fn ask_remove_lock(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.doc_index(id) else { return };
        let title = self.tabs[i].tab_title(cx);
        let (ws, id) = (cx.entity().downgrade(), id.to_string());
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (ws, id) = (ws.clone(), id.clone());
            dialog
                .title(t("confirm.removeLock.title", &[]))
                .description(t("confirm.removeLock.message", &[("title", &title)]))
                .button_props(
                    gpui_kit::component::dialog::DialogButtonProps::default()
                        .ok_text(t("confirm.removeLock.ok", &[]))
                        .cancel_text(t("confirm.cancel", &[]))
                        .show_cancel(true),
                )
                .on_ok(move |_, window, cx| {
                    ws.update(cx, |this, cx| {
                        this.flush(&id, cx);
                        match this.store.remove_lock(&id) {
                            Ok(_) => {
                                this.adopt(&id, window, cx);
                                window.push_notification(Notification::success(t("toast.lockRemoved", &[])), cx);
                            }
                            Err(e) => this.fail(e, cx),
                        }
                    })
                    .ok();
                    true
                })
        });
    }

    /// Idle auto-lock (v5: 30 s key sweep). Open tabs whose key went back to the lock panel.
    pub(crate) fn sweep_locks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Unsaved edits to a locked note count as activity: save them before the sweep can drop the key.
        let locked: Vec<String> = self.tabs.iter().filter(|d| d.note.locked && d.pending.is_some()).map(|d| d.note.id.clone()).collect();
        for id in locked {
            self.flush(&id, cx);
        }
        for id in self.store.sweep_locks() {
            if let Some(i) = self.doc_index(&id) {
                let lost = self.tabs[i].failed;
                self.adopt(&id, window, cx);
                if lost {
                    window.push_notification(Notification::warning(t("toast.lockedUnsaved", &[])), cx);
                }
            }
        }
    }
}

/// The lock panel's password row (sealed notes).
pub fn unlock_form(ws: &Workspace, i: usize, cx: &mut Context<Workspace>) -> impl IntoElement {
    let doc = &ws.tabs[i];
    let id = doc.note.id.clone();
    let label = t(if doc.unlocking { "locked.unlocking" } else { "locked.unlock" }, &[]);
    v_flex()
        .w(px(360.))
        .gap_2()
        .pt_3()
        .child(
            h_flex()
                .gap_2()
                .child(div().flex_1().child(Input::new(&doc.pw).id("unlock-password").disabled(doc.unlocking)))
                .child(
                    Button::new("unlock")
                        .primary()
                        .label(label)
                        .disabled(doc.unlocking)
                        .on_click(cx.listener(move |ws, _, window, cx| ws.unlock(&id, window, cx))),
                ),
        )
        .child(div().id("unlock-error").min_h(px(20.)).text_color(cx.theme().danger).child(doc.unlock_error.clone()))
}
