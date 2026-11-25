//! The Companion's state and runs: chat, quick summaries, inline edits, tag suggestions and the model list. Ported from
//! v5's state/{ai,companion,aiedit}.svelte.ts. Core validates and builds a request; here it runs on its own thread (the
//! model client blocks) and a UI task drains its chunks. Dropping a `Run` cancels it, so closing a tab or switching
//! threads is just dropping state.
use crate::i18n::t;
use crate::workspace::Workspace;
use crate::settings_ai::ModelChoice;
use cognotez_core::ai::claude::{self, ClaudeAuth, ClaudeLogin, Limits};
use cognotez_core::ai::{self, AiConfig, AiConn, AiDone, AiError, AiJob, AiMessage, AiModel, AiRequest, AiStatus, Provider, TaskKind};
use cognotez_core::model::SecretName;
use cognotez_core::secrets::Secrets;
use cognotez_core::text::{count_words, merge_tags};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::select::SelectState;
use gpui_kit::component::WindowExt;
use gpui_kit::*;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

const MAX_TAGS: usize = 12;
const POLL: Duration = Duration::from_millis(30);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EditKind {
    Rewrite,
    Fix,
    Translate,
    Continue,
}

pub enum Msg {
    Chunk(String),
    /// The job comes back so the store thread can `finish` it.
    Done(Result<AiDone, AiError>, Box<AiJob>),
}

/// A request in flight. Dropping it cancels the request and stops listening to it.
pub struct Run {
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Run {
    pub fn stop(&self) {
        self.cancel.store(true, SeqCst);
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct Chat {
    pub key: Option<String>,
    pub user: String,
    pub text: String,
    pub error: Option<String>,
    pub research: bool,
    pub running: bool,
    /// Some until the run's last message arrived: a stopped chat is still winding down.
    pub run: Option<Run>,
}

/// A summary or key-points answer: shown in the panel, never stored.
pub struct Quick {
    pub id: u64,
    pub doc_id: String,
    pub text: String,
    pub error: Option<String>,
    pub running: bool,
    pub run: Option<Run>,
}

#[derive(PartialEq, Eq)]
pub enum Phase {
    Working,
    Review,
}

/// One inline edit at a time. `text` is the proposal; it only reaches the note on accept.
pub struct Edit {
    pub doc_id: String,
    pub kind: EditKind,
    pub range: Range<usize>,
    /// What was in `range` when the request was sent, so an answer is never applied to different text.
    pub original: String,
    pub text: String,
    pub phase: Phase,
    /// "12 fewer words"
    pub label: String,
    pub run: Option<Run>,
}

/// The Claude (subscription) account row: what `claude auth status` said and a sign-in in progress.
#[derive(Default)]
pub struct ClaudeUi {
    /// `None` until the first check has come back.
    pub auth: Option<ClaudeAuth>,
    pub login: Option<ClaudeLogin>,
    /// The link the CLI printed in case the browser didn't open.
    pub url: Option<String>,
    pub signing_out: bool,
    pub error: Option<String>,
    /// Polls the sign-in; dropping it stops it.
    pub watch: Option<Task<()>>,
}

/// The settings form's own state (inputs, key, model list, test result).
pub struct AiForm {
    pub base_url: Entity<InputState>,
    /// The custom model id: anything the list doesn't have.
    pub model: Entity<InputState>,
    /// The searchable list of the provider's models. Items follow `Ai::models` (see `sync_model_select`).
    pub model_select: Entity<SelectState<Vec<ModelChoice>>>,
    pub context: Entity<InputState>,
    pub searxng: Entity<InputState>,
    pub key: Entity<InputState>,
    pub key_saved: bool,
    pub replacing: bool,
    pub secure: bool,
    pub loading_models: bool,
    pub testing: bool,
    pub result: Option<AiStatus>,
    pub claude: ClaudeUi,
}

pub struct Ai {
    pub open: bool,
    pub cfg: AiConfig,
    /// Result of the last connection test; tells whether the model is on this computer.
    pub status: Option<AiStatus>,
    /// Claude (subscription): usage the CLI reported with the latest reply. Kept in memory only.
    pub limits: Option<Limits>,
    /// The provider's models with their display names; empty until listed.
    pub models: Vec<AiModel>,
    /// Whose thread `thread` is: `Some(None)` is the global one; `None`, none loaded yet.
    pub loaded: Option<Option<String>>,
    pub thread: Vec<AiMessage>,
    pub chat: Option<Chat>,
    pub quick: Vec<Quick>,
    pub edit: Option<Edit>,
    pub tags_run: Option<Run>,
    pub input: Entity<TextareaState>,
    pub research: bool,
    pub scroll: ScrollHandle,
    pub form: AiForm,
    pub last_language: String,
    pub seq: u64,
    pub _subs: Vec<Subscription>,
}

pub fn provider_name(p: Provider) -> &'static str {
    match p {
        Provider::Ollama => "ollama",
        Provider::Lmstudio => "lmstudio",
        Provider::Llamacpp => "llamacpp",
        Provider::Openrouter => "openrouter",
        Provider::Custom => "custom",
        Provider::ClaudeCode => "claude-code",
    }
}

/// "5-hour limit: 5% used", "Weekly: 69% used"...: one per window the CLI reported. The flag marks a window that isn't
/// plainly "allowed", which also carries its reset time (local).
pub fn usage_segments(l: &Limits) -> Vec<(String, bool)> {
    let line = |w: &cognotez_core::ai::claude::LimitWindow| {
        let pct = (w.utilization? * 100.).round().to_string();
        let key = if matches!(w.name.as_str(), "five_hour" | "seven_day") { format!("ai.limit.{}", w.name) } else { "ai.limit.other".into() };
        let text = t(&key, &[("pct", &pct), ("name", &w.name.replace('_', " "))]);
        let at = w.resets_at.filter(|_| w.warns()).map(cognotez_core::ai::claude::reset_time).filter(|s| !s.is_empty());
        Some((at.map_or(text.clone(), |when| t("ai.limit.resets", &[("line", &text), ("when", &when)])), w.warns()))
    };
    l.windows.iter().filter_map(line).collect()
}

/// Who gets the text: a friendly name for OpenRouter, otherwise the server's host name.
pub fn remote_name(cfg: &AiConfig) -> String {
    match cfg.provider {
        Provider::Openrouter => return "OpenRouter".into(),
        Provider::ClaudeCode => return "Anthropic".into(),
        _ => {}
    }
    cfg.base_url.split("//").nth(1).and_then(|r| r.split(['/', ':']).next()).unwrap_or(&cfg.base_url).to_string()
}

/// `end` of the paragraph around `cursor`: blank lines delimit it. None when the cursor's line is blank.
pub fn paragraph(text: &str, cursor: usize) -> Option<Range<usize>> {
    let c = cursor.min(text.len());
    let line_start = |at: usize| text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line_end = |at: usize| text[at..].find('\n').map_or(text.len(), |i| at + i);
    let (mut a, mut b) = (line_start(c), line_end(c));
    if text[a..b].trim().is_empty() {
        return None;
    }
    while a > 0 && !text[line_start(a - 1)..a - 1].trim().is_empty() {
        a = line_start(a - 1);
    }
    while b < text.len() && !text[b + 1..line_end(b + 1)].trim().is_empty() {
        b = line_end(b + 1);
    }
    Some(a..b)
}

/// Makes the model's answer fit where it goes. Rewrites keep the selection's own leading and trailing whitespace
/// (models trim or add newlines at will). A continuation gets a space when it would otherwise glue onto a word.
pub fn fit_result(kind: EditKind, original: &str, before: &str, result: &str) -> String {
    if kind == EditKind::Continue {
        let out = result.trim_end();
        let glue = !before.is_empty() && !before.ends_with(char::is_whitespace) && out.chars().next().is_some_and(char::is_alphanumeric);
        return if glue { format!(" {out}") } else { out.into() };
    }
    let lead = &original[..original.len() - original.trim_start().len()];
    let trail = &original[original.trim_end().len()..];
    format!("{lead}{}{trail}", result.trim())
}

/// "12 fewer words", "1 more word", "Same word count".
pub fn delta_label(before: &str, after: &str) -> String {
    let d = count_words(after) as i64 - count_words(before) as i64;
    match d {
        0 => t("ai.sameWords", &[]),
        d if d < 0 => t("ai.fewer", &[("n", &(-d).to_string())]),
        d => t("ai.more", &[("n", &d.to_string())]),
    }
}

/// Drops a leading "- ", "* ", "• ", "1. " or "1) ".
fn list_mark(s: &str) -> &str {
    let s = s.trim();
    let digits = s.trim_start_matches(|c: char| c.is_ascii_digit());
    let rest = s.strip_prefix(['-', '*', '•']).or_else(|| if digits.len() < s.len() { digits.strip_prefix(['.', ')']) } else { None });
    match rest {
        Some(r) if r.starts_with(char::is_whitespace) => r.trim_start(),
        _ => s,
    }
}

/// Tags from a model answer: the first JSON array of strings if there is one, otherwise comma or line separated words
/// (a prose prefix like "Here are tags: work" is dropped).
pub fn parse_tags(text: &str) -> Vec<String> {
    let mut names: Vec<String> = vec![];
    let (mut from, bytes) = (0, text.as_bytes());
    while let Some(open) = text[from..].find('[').map(|i| from + i) {
        let Some(close) = text[open..].find(']').map(|i| open + i) else { break };
        let inner_open = bytes[open + 1..close].contains(&b'[');
        if !inner_open && let Ok(serde_json::Value::Array(a)) = serde_json::from_str(&text[open..=close]) {
            names = a.into_iter().filter_map(|v| v.as_str().map(String::from)).collect();
            if !names.is_empty() {
                break;
            }
        }
        from = open + 1;
    }
    if names.is_empty() {
        let clean = |s: &str| {
            let s = list_mark(s);
            let s = s.split_once(':').map_or(s, |(_, r)| r);
            s.trim_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '.')).to_string()
        };
        names = text.split([',', '\n']).map(clean).filter(|s| !s.is_empty() && !s.ends_with(':') && s.split_whitespace().count() <= 3).collect();
    }
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    merge_tags(&[], &refs).into_iter().take(MAX_TAGS).collect()
}

/// Runs `job` on its own thread and feeds its messages to `on` on the UI thread.
fn start(job: AiJob, window: &mut Window, cx: &mut Context<Workspace>, on: impl Fn(&mut Workspace, Msg, &mut Window, &mut Context<Workspace>) + 'static) -> Run {
    let (tx, rx) = std::sync::mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    std::thread::spawn(move || {
        let r = job.run(&mut |d| drop(tx.send(Msg::Chunk(d.into()))), &flag);
        drop(tx.send(Msg::Done(r, Box::new(job))));
    });
    // Polled, not woken: GPUI's test scheduler refuses wake-ups from foreign threads, and 30 ms is below what the eye sees.
    let task = cx.spawn_in(window, async move |this, cx| loop {
        cx.background_executor().timer(POLL).await;
        let batch: Vec<Msg> = rx.try_iter().collect();
        let last = batch.iter().any(|m| matches!(m, Msg::Done(..)));
        if batch.is_empty() {
            continue;
        }
        let applied = this.update_in(cx, |ws, window, cx| {
            for msg in batch {
                if let Msg::Done(Ok(AiDone { limits: Some(l), .. }), _) = &msg {
                    ws.ai.limits = Some(l.clone());
                }
                on(ws, msg, window, cx);
            }
        });
        if applied.is_err() || last {
            break;
        }
    });
    Run { cancel, _task: task }
}

fn toast(window: &mut Window, n: Notification, cx: &mut App) {
    window.push_notification(n, cx);
}

impl Ai {
    /// What the config stores for a list entry.
    pub fn model_value(&self, id: &str) -> String {
        if self.cfg.provider == Provider::ClaudeCode && id == claude::DEFAULT_MODEL { String::new() } else { id.into() }
    }

    /// The list entry that stands for the saved model: for Claude, no model is the "default" entry.
    pub fn model_key(&self) -> String {
        if self.cfg.provider == Provider::ClaudeCode && claude::is_default(&self.cfg.model) { claude::DEFAULT_MODEL.into() } else { self.cfg.model.clone() }
    }

    /// The effort levels a model offers (none unless it takes `--effort`). Empty for an unknown model.
    pub fn effort_levels(&self, model: &str) -> Vec<&str> {
        let id = if claude::is_default(model) { claude::DEFAULT_MODEL } else { model };
        self.models.iter().find(|m| m.id == id).map_or_else(Vec::new, |m| m.effort_levels())
    }

    /// Saves `id` as the model. A saved effort that the new model doesn't offer is reset to Default.
    pub fn model_patch(&self, id: String) -> ai::AiConfigPatch {
        let keep = self.effort_levels(&id).contains(&self.cfg.effort.as_str());
        ai::AiConfigPatch { model: Some(id), effort: (!keep).then(String::new), ..Default::default() }
    }

    /// What the user reads for a model id: the display name its provider gave, else the id itself.
    pub fn model_label(&self, id: &str) -> String {
        let claude = self.cfg.provider == Provider::ClaudeCode;
        let id = if claude && claude::is_default(id) { claude::DEFAULT_MODEL } else { id };
        match self.models.iter().find(|m| m.id == id).and_then(|m| m.label.clone()) {
            Some(label) => label,
            None if id.is_empty() => t("ai.noModel", &[]),
            None if claude && id == claude::DEFAULT_MODEL => t("ai.claudeDefault", &[]),
            None => id.to_string(),
        }
    }

    pub fn new(store: &cognotez_core::Store, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let cfg = ai::get_config(store).unwrap_or_else(|_| ai::default_config());
        let open = store.setting_get("ui.companion").ok().flatten() == Some(serde_json::json!(true));
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 6).submit_on_enter(true));
        let line = |cx: &mut Context<Workspace>, window: &mut Window| cx.new(|cx| InputState::new(window, cx));
        let form = AiForm {
            base_url: line(cx, window),
            model: cx.new(|cx| InputState::new(window, cx).placeholder(t("ai.settings.customModel", &[]))),
            model_select: cx.new(|cx| SelectState::new(vec![], None, window, cx).searchable(true)),
            context: line(cx, window),
            searxng: line(cx, window),
            key: cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(t("ai.settings.keyPlaceholder", &[]))),
            key_saved: false,
            replacing: false,
            secure: true,
            loading_models: false,
            testing: false,
            result: None,
            claude: ClaudeUi::default(),
        };
        let mut subs = vec![cx.subscribe_in(&input, window, |ws, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { shift: false, .. } => ws.send_chat(window, cx),
            InputEvent::Change => cx.notify(), // the send button follows the text
            _ => {}
        })];
        subs.extend(crate::settings_ai::subscribe(&form, window, cx));
        Self {
            open,
            cfg,
            status: None,
            limits: None,
            models: vec![],
            loaded: None,
            thread: vec![],
            chat: None,
            quick: vec![],
            edit: None,
            tags_run: None,
            input,
            research: false,
            scroll: ScrollHandle::new(),
            form,
            last_language: String::new(),
            seq: 0,
            _subs: subs,
        }
    }

    /// Does the model run on this computer?
    pub fn local(&self) -> bool {
        self.status.as_ref().map_or_else(|| self.cfg.is_local(), |s| s.local)
    }

    pub fn busy(&self) -> bool {
        self.chat.as_ref().is_some_and(|c| c.running) || self.quick.iter().any(|q| q.running)
    }
}

impl Workspace {
    pub(crate) fn secrets(&mut self) -> &Secrets {
        self.secrets.get_or_insert_with(Secrets::system)
    }

    /// `ai::prepare` with the Claude Code CLI's whereabouts filled in.
    fn prepare_ai(&mut self, req: AiRequest) -> anyhow::Result<AiJob> {
        let secrets = self.secrets.get_or_insert_with(Secrets::system);
        let mut job = ai::prepare(&self.store, secrets, req)?;
        job.conn.claude = self.claude.clone();
        Ok(job)
    }

    /// `ai::conn` with the same.
    pub(crate) fn ai_conn(&mut self) -> anyhow::Result<AiConn> {
        let secrets = self.secrets.get_or_insert_with(Secrets::system);
        let mut conn = ai::conn(&self.store, secrets)?;
        conn.claude = self.claude.clone();
        Ok(conn)
    }

    pub(crate) fn api_key_name(&self) -> SecretName {
        if self.ai.cfg.provider == Provider::Openrouter { SecretName::OpenrouterApiKey } else { SecretName::AiApiKey }
    }

    /// Can the Companion work on the open note? Never for locked notes, even while unlocked.
    pub(crate) fn ai_ready(&self) -> bool {
        self.current.and_then(|c| self.tabs.get(c)).is_some_and(|d| !d.note.locked && !d.sealed() && d.note.deleted_at.is_none())
    }

    /// Called every frame, like `remember`: keeps the panel's thread on the open note, and drops runs whose note is gone.
    pub(crate) fn sync_ai(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open_ids: Vec<&String> = self.tabs.iter().map(|d| &d.note.id).collect();
        self.ai.quick.retain(|q| open_ids.contains(&&q.doc_id));
        if self.ai.edit.as_ref().is_some_and(|e| !open_ids.contains(&&e.doc_id)) {
            self.ai.edit = None;
        }
        if !self.ai.open {
            return;
        }
        let key = self.current_id();
        if self.ai.loaded.as_ref() == Some(&key) {
            return;
        }
        // A request belongs to its thread: switching threads cancels it.
        if self.ai.chat.as_ref().is_some_and(|c| c.key != key) {
            self.ai.chat = None;
        }
        let placeholder = t(if key.is_some() { "ai.placeholderNote" } else { "ai.placeholderGlobal" }, &[]);
        self.ai.input.update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));
        self.load_thread(key);
    }

    fn load_thread(&mut self, key: Option<String>) {
        self.ai.thread = ai::thread(&self.store, key.as_deref()).unwrap_or_default();
        self.ai.loaded = Some(key);
    }

    pub(crate) fn toggle_companion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ai.open = !self.ai.open;
        let _ = self.store.setting_set("ui.companion", &serde_json::json!(self.ai.open));
        self.ai.loaded = None;
        if self.ai.open {
            self.ai.input.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    // ---------- chat ----------

    pub(crate) fn send_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.ai.input.read(cx).value().trim().to_string();
        let doc = self.current.and_then(|c| self.tabs.get(c));
        if text.is_empty() || self.ai.busy() || doc.is_some_and(|d| d.note.locked) {
            return;
        }
        let key = doc.map(|d| d.note.id.clone());
        let note_text = doc.filter(|d| !d.sealed()).map(|d| d.body.read(cx).value().to_string()).unwrap_or_default();
        self.ai.input.update(cx, |s, cx| s.set_value("", window, cx));
        let research = self.ai.research && !self.ai.cfg.searxng_url.is_empty();
        let mut chat = Chat { key: key.clone(), user: text.clone(), text: String::new(), error: None, research, running: true, run: None };
        let req = AiRequest { kind: TaskKind::Chat, note_id: key, text: note_text, input: Some(text), research };
        match self.prepare_ai(req) {
            Ok(job) => chat.run = Some(start(job, window, cx, |ws, msg, _, cx| ws.on_chat(msg, cx))),
            Err(e) => {
                chat.running = false;
                chat.error = Some(e.to_string());
            }
        }
        self.ai.chat = Some(chat);
        self.scroll_down();
        cx.notify();
    }

    fn on_chat(&mut self, msg: Msg, cx: &mut Context<Self>) {
        let Some(c) = self.ai.chat.as_mut() else { return };
        match msg {
            Msg::Chunk(d) => c.text.push_str(&d),
            Msg::Done(r, job) => {
                c.running = false;
                c.run = None;
                match r {
                    Ok(done) => {
                        if let Err(e) = ai::finish(&self.store, &job, &done) {
                            eprintln!("cognotez: {e}");
                        }
                        // The stored thread now holds the exchange, so the live one goes.
                        let key = c.key.clone();
                        self.ai.chat = None;
                        self.load_thread(key);
                    }
                    Err(AiError::Cancelled) => {}
                    Err(AiError::Msg(m)) => c.error = Some(m),
                }
            }
        }
        self.scroll_down();
        cx.notify();
    }

    pub(crate) fn stop_chat(&mut self, cx: &mut Context<Self>) {
        if let Some(c) = self.ai.chat.as_mut().filter(|c| c.running) {
            c.running = false;
            if let Some(r) = &c.run {
                r.stop();
            }
            cx.notify();
        }
    }

    /// Keeps the newest text in view, unless the reader scrolled up.
    fn scroll_down(&self) {
        let h = &self.ai.scroll;
        if h.max_offset().y + h.offset().y < px(120.) {
            h.scroll_to_bottom();
        }
    }

    pub(crate) fn ask_clear_history(&mut self, key: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let ws = cx.entity().downgrade();
        let message = t(if key.is_some() { "ai.clearNote" } else { "ai.clearGlobal" }, &[]);
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (ws, key) = (ws.clone(), key.clone());
            dialog
                .title(t("ai.clearTitle", &[]))
                .description(message.clone())
                .button_props(
                    gpui_kit::component::dialog::DialogButtonProps::default()
                        .ok_text(t("ai.clearOk", &[]))
                        .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                        .cancel_text(t("confirm.cancel", &[]))
                        .show_cancel(true),
                )
                .on_ok(move |_, window, cx| {
                    ws.update(cx, |this, cx| this.clear_history(key.clone(), window, cx)).ok();
                    true
                })
        });
    }

    fn clear_history(&mut self, key: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = ai::clear_thread(&self.store, key.as_deref()) {
            return toast(window, Notification::error(t("toast.error", &[("message", &e.to_string())])), cx);
        }
        self.ai.quick.retain(|q| key.as_deref() != Some(q.doc_id.as_str()));
        if self.ai.chat.as_ref().is_some_and(|c| c.key == key && !c.running) {
            self.ai.chat = None;
        }
        self.load_thread(self.ai.loaded.clone().flatten());
        toast(window, Notification::success(t("ai.cleared", &[])), cx);
        cx.notify();
    }

    // ---------- quick results ----------

    /// What the model reads: the selection, or the whole note.
    fn selection_or_all(&self, cx: &App) -> Option<String> {
        let doc = self.current.and_then(|c| self.tabs.get(c))?;
        let body = doc.body.read(cx);
        let (value, sel) = (body.value(), body.selected_range());
        Some(if sel.is_empty() { value.to_string() } else { value.get(sel)?.to_string() })
    }

    pub(crate) fn run_quick(&mut self, kind: TaskKind, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ai_ready() || self.ai.busy() {
            return;
        }
        let Some(text) = self.selection_or_all(cx).filter(|s| !s.trim().is_empty()) else {
            return toast(window, Notification::info(t("ai.nothingToRead", &[])), cx);
        };
        let Some(doc_id) = self.current_id() else { return };
        self.ai.seq += 1;
        let id = self.ai.seq;
        let mut q = Quick { id, doc_id: doc_id.clone(), text: String::new(), error: None, running: true, run: None };
        let req = AiRequest { kind, note_id: Some(doc_id), text, input: None, research: false };
        match self.prepare_ai(req) {
            Ok(job) => q.run = Some(start(job, window, cx, move |ws, msg, _, cx| ws.on_quick(id, msg, cx))),
            Err(e) => {
                q.running = false;
                q.error = Some(e.to_string());
            }
        }
        self.ai.quick.push(q);
        self.ai.open = true;
        self.ai.loaded = None;
        self.scroll_down();
        cx.notify();
    }

    fn on_quick(&mut self, id: u64, msg: Msg, cx: &mut Context<Self>) {
        let Some(q) = self.ai.quick.iter_mut().find(|q| q.id == id) else { return };
        match msg {
            Msg::Chunk(d) => q.text.push_str(&d),
            Msg::Done(r, _) => {
                q.running = false;
                q.run = None;
                match r {
                    Ok(done) => q.text = done.text,
                    Err(AiError::Cancelled) => {}
                    Err(AiError::Msg(m)) => q.error = Some(m),
                }
            }
        }
        self.scroll_down();
        cx.notify();
    }

    pub(crate) fn stop_quick(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(q) = self.ai.quick.iter_mut().find(|q| q.id == id) {
            q.running = false;
            if let Some(r) = &q.run {
                r.stop();
            }
            cx.notify();
        }
    }

    pub(crate) fn dismiss_quick(&mut self, id: u64, cx: &mut Context<Self>) {
        self.ai.quick.retain(|q| q.id != id);
        cx.notify();
    }

    /// Puts a result under the selection (or the cursor's line).
    pub(crate) fn insert_below(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(q) = self.ai.quick.iter().find(|q| q.id == id) else { return };
        let Some(i) = self.doc_index(&q.doc_id) else { return };
        if self.tabs[i].read_only() {
            return toast(window, Notification::info(t("ai.cantInsert", &[])), cx);
        }
        let insert = format!("\n\n{}", q.text.trim());
        let (body, id) = (self.tabs[i].body.clone(), self.tabs[i].note.id.clone());
        body.update(cx, |s, cx| {
            let (value, at) = (s.value(), s.selected_range().end);
            let at = value[at..].find('\n').map_or(value.len(), |n| at + n);
            s.set_selected_range(at..at, cx);
            s.insert(insert, window, cx);
            s.focus(window, cx);
        });
        self.schedule_save(&id, cx);
    }

    pub(crate) fn copy_result(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        toast(window, Notification::success(t("ai.copied", &[])), cx);
    }

    // ---------- inline edits ----------

    /// The selection, else (fix) the paragraph, else (continue) the text before the cursor.
    fn target_for(&self, kind: EditKind, cx: &App) -> Option<(Range<usize>, String)> {
        let body = self.tabs.get(self.current?)?.body.read(cx);
        let (value, sel) = (body.value(), body.selected_range());
        let range = match (kind, sel.is_empty()) {
            (EditKind::Continue, _) => sel.end..sel.end,
            (_, false) => sel,
            (EditKind::Fix, true) => paragraph(&value, sel.start)?,
            (_, true) => return None,
        };
        let text = if kind == EditKind::Continue { value.get(..range.end)? } else { value.get(range.clone())? };
        (!text.trim().is_empty()).then(|| (range, text.to_string()))
    }

    fn edit_target_missing(&self, kind: EditKind, window: &mut Window, cx: &mut Context<Self>) {
        let key = if kind == EditKind::Continue { "ai.writeFirst" } else { "ai.selectFirst" };
        toast(window, Notification::info(t(key, &[])), cx);
    }

    /// The entry point for the palette and the panel: asks for what's missing, then runs.
    pub(crate) fn ask_edit(&mut self, kind: EditKind, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ai_ready() {
            return;
        }
        if self.ai.edit.is_some() {
            return toast(window, Notification::info(t("ai.busy", &[])), cx);
        }
        if self.target_for(kind, cx).is_none() {
            return self.edit_target_missing(kind, window, cx);
        }
        match kind {
            EditKind::Rewrite | EditKind::Translate => crate::ai_edit::ask_input(self, kind, window, cx),
            _ => self.start_edit(kind, None, window, cx),
        }
    }

    pub(crate) fn start_edit(&mut self, kind: EditKind, input: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai.edit.is_some() {
            return toast(window, Notification::info(t("ai.busy", &[])), cx);
        }
        // Read again: the cursor may have moved while the prompt was open.
        let (Some((range, text)), Some(doc_id)) = (self.target_for(kind, cx), self.current_id()) else {
            return self.edit_target_missing(kind, window, cx);
        };
        let task = match kind {
            EditKind::Rewrite => TaskKind::Rewrite,
            EditKind::Fix => TaskKind::Fix,
            EditKind::Translate => TaskKind::Translate,
            EditKind::Continue => TaskKind::Continue,
        };
        let original = if kind == EditKind::Continue { String::new() } else { text.clone() };
        let req = AiRequest { kind: task, note_id: Some(doc_id.clone()), text, input, research: false };
        let job = match self.prepare_ai(req) {
            Ok(j) => j,
            Err(e) => return toast(window, Notification::error(t("ai.error", &[("message", &e.to_string())])), cx),
        };
        let run = start(job, window, cx, move |ws, msg, window, cx| ws.on_edit(msg, window, cx));
        self.ai.edit = Some(Edit { doc_id, kind, range, original, text: String::new(), phase: Phase::Working, label: String::new(), run: Some(run) });
        cx.notify();
    }

    /// Is the text the request was about still where it was?
    fn edit_still_fits(&self, e: &Edit, cx: &App) -> bool {
        let Some(i) = self.doc_index(&e.doc_id) else { return false };
        let value = self.tabs[i].body.read(cx).value();
        value.get(e.range.clone()).is_some_and(|s| e.kind == EditKind::Continue || s == e.original)
    }

    fn on_edit(&mut self, msg: Msg, window: &mut Window, cx: &mut Context<Self>) {
        let Some(e) = self.ai.edit.as_mut() else { return };
        match msg {
            Msg::Chunk(d) => e.text.push_str(&d),
            Msg::Done(r, _) => {
                e.run = None;
                match r {
                    Ok(done) => {
                        let e = self.ai.edit.take().expect("checked above");
                        let notice = if !self.edit_still_fits(&e, cx) {
                            Some(t("ai.changed", &[]))
                        } else {
                            let before = self.edit_prefix(&e, cx);
                            let result = fit_result(e.kind, &e.original, &before, &done.text);
                            if result.trim().is_empty() || result == e.original {
                                Some(t("ai.noChange", &[]))
                            } else {
                                let label = delta_label(&e.original, &result);
                                self.ai.edit = Some(Edit { text: result, phase: Phase::Review, label, ..e });
                                None
                            }
                        };
                        if let Some(n) = notice {
                            toast(window, Notification::info(n), cx);
                        }
                    }
                    Err(AiError::Cancelled) => self.ai.edit = None,
                    Err(AiError::Msg(m)) => {
                        self.ai.edit = None;
                        toast(window, Notification::error(t("ai.error", &[("message", &m)])), cx);
                    }
                }
            }
        }
        cx.notify();
    }

    /// Continue: the note's text before the cursor (the model's reply may need a space in front).
    fn edit_prefix(&self, e: &Edit, cx: &App) -> String {
        let value = self.doc_index(&e.doc_id).map(|i| self.tabs[i].body.read(cx).value()).unwrap_or_default();
        if e.kind == EditKind::Continue { value.get(..e.range.end).unwrap_or("").to_string() } else { String::new() }
    }

    pub(crate) fn accept_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.ai.edit.as_ref().is_some_and(|e| e.phase == Phase::Review) {
            return false;
        }
        let e = self.ai.edit.take().expect("checked above");
        if !self.edit_still_fits(&e, cx) {
            toast(window, Notification::info(t("ai.changed", &[])), cx);
        } else if let Some(i) = self.doc_index(&e.doc_id) {
            let body = self.tabs[i].body.clone();
            body.update(cx, |s, cx| {
                s.set_selected_range(e.range.clone(), cx);
                s.replace(e.text.clone(), window, cx);
                s.focus(window, cx);
            });
            self.schedule_save(&e.doc_id, cx);
        }
        cx.notify();
        true
    }

    /// Reject while reviewing, stop while working. The note was never touched, so there is nothing to put back.
    pub(crate) fn drop_edit(&mut self, cx: &mut Context<Self>) -> bool {
        let had = self.ai.edit.take().is_some();
        if had {
            cx.notify();
        }
        had
    }

    // ---------- tags ----------

    pub(crate) fn suggest_tags(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ai_ready() || self.ai.tags_run.is_some() {
            return;
        }
        let (Some(doc_id), Some(i)) = (self.current_id(), self.current) else { return };
        let text = self.tabs[i].body.read(cx).value().to_string();
        if text.trim().is_empty() {
            return toast(window, Notification::info(t("ai.writeFirst", &[])), cx);
        }
        let req = AiRequest { kind: TaskKind::Tags, note_id: Some(doc_id.clone()), text, input: None, research: false };
        match self.prepare_ai(req) {
            Ok(job) => self.ai.tags_run = Some(start(job, window, cx, move |ws, msg, window, cx| ws.on_tags(&doc_id, msg, window, cx))),
            Err(e) => toast(window, Notification::error(t("ai.error", &[("message", &e.to_string())])), cx),
        }
    }

    fn on_tags(&mut self, doc_id: &str, msg: Msg, window: &mut Window, cx: &mut Context<Self>) {
        let Msg::Done(r, _) = msg else { return };
        self.ai.tags_run = None;
        match r {
            Ok(done) => {
                let Some(i) = self.doc_index(doc_id) else { return };
                let have: Vec<String> = self.tabs[i].note.tags.iter().map(|t| t.to_lowercase()).collect();
                let tags: Vec<String> = parse_tags(&done.text).into_iter().filter(|x| !have.contains(&x.to_lowercase())).collect();
                if tags.is_empty() {
                    toast(window, Notification::info(t("ai.noTags", &[])), cx);
                } else {
                    crate::ai_edit::pick_tags(doc_id, tags, window, cx);
                }
            }
            Err(AiError::Cancelled) => {}
            Err(AiError::Msg(m)) => toast(window, Notification::error(t("ai.error", &[("message", &m)])), cx),
        }
    }

    // ---------- keys ----------

    /// Escape: stops a working edit, rejects a proposal, stops a chat (when typing in its box).
    pub(crate) fn ai_escape(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        if self.palette.open {
            return false;
        }
        if self.drop_edit(cx) {
            return true;
        }
        let typing = self.ai.input.read(cx).focus_handle(cx).is_focused(window);
        if typing && self.ai.chat.as_ref().is_some_and(|c| c.running) {
            self.stop_chat(cx);
            return true;
        }
        false
    }

    // ---------- model list ----------

    /// The server's models, for the settings suggestions and the palette's switcher.
    pub(crate) fn refresh_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let conn = match self.ai_conn() {
            Ok(c) => c,
            Err(e) => return toast(window, Notification::error(t("toast.error", &[("message", &e.to_string())])), cx),
        };
        self.ai.form.loading_models = true;
        cx.notify();
        let list = cx.background_spawn(async move { conn.models() });
        cx.spawn_in(window, async move |this, cx| {
            let r = list.await;
            this.update_in(cx, |ws, window, cx| {
                ws.ai.form.loading_models = false;
                match r {
                    Ok(m) => ws.ai.models = m,
                    Err(e) => {
                        ws.ai.models.clear();
                        toast(window, Notification::error(t("ai.modelsFailed", &[("message", &e.to_string())])), cx);
                    }
                }
                ws.sync_model_select(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Picks a model from a list: the Claude list's "default" entry is stored as no model at all.
    pub(crate) fn set_model(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.ai.model_value(id);
        self.save_ai(self.ai.model_patch(id.clone()), window, cx);
        if self.ai.cfg.model == id {
            toast(window, Notification::success(t("ai.modelSet", &[("model", &self.ai.model_label(&id))])), cx);
        }
    }

    /// Saves a config change. Core fills in a provider's preset address, so the form is re-read afterwards.
    pub(crate) fn save_ai(&mut self, patch: ai::AiConfigPatch, window: &mut Window, cx: &mut Context<Self>) {
        match ai::set_config(&self.store, patch) {
            Ok(c) => {
                if c.provider != self.ai.cfg.provider {
                    self.ai.limits = None;
                }
                self.ai.cfg = c;
                self.ai.status = None;
                self.ai.form.result = None;
            }
            Err(e) => toast(window, Notification::error(t("toast.error", &[("message", &e.to_string())])), cx),
        }
        self.fill_ai_form(window, cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{EditKind, delta_label, fit_result, paragraph, parse_tags, usage_segments};
    use cognotez_core::ai::claude::{LimitWindow, Limits};

    #[test]
    fn usage_reads_in_rounded_percent_and_flags_windows_that_are_not_allowed() {
        let w = |name: &str, u: Option<f64>, status: &str, at: Option<i64>| LimitWindow { name: name.into(), utilization: u, resets_at: at, status: Some(status.into()) };
        let l = Limits {
            status: None,
            resets_at: None,
            windows: vec![w("five_hour", Some(0.054), "allowed", Some(1)), w("seven_day", Some(0.695), "allowed", None), w("none", None, "allowed", None), w("seven_day_opus", Some(1.0), "rejected", None)],
        };
        let s = usage_segments(&l);
        assert_eq!(s, [("5-hour limit: 5% used".to_string(), false), ("Weekly: 70% used".to_string(), false), ("seven day opus: 100% used".to_string(), true)]);
        let warn = Limits { windows: vec![w("five_hour", Some(0.9), "allowed_warning", Some(1795583400))], ..Default::default() };
        let line = &usage_segments(&warn)[0];
        assert!(line.1 && line.0.starts_with("5-hour limit: 90% used, resets ") && line.0.len() > 31, "{}", line.0);
    }

    #[test]
    fn paragraph_is_the_blank_line_delimited_block() {
        let t = "one\ntwo\n\nthree\nfour\n\nfive";
        assert_eq!(paragraph(t, 5).map(|r| &t[r]), Some("one\ntwo"));
        assert_eq!(paragraph(t, 12).map(|r| &t[r]), Some("three\nfour"));
        assert_eq!(paragraph(t, t.len()).map(|r| &t[r]), Some("five"));
        assert_eq!(paragraph(t, 8), None, "a blank line has no paragraph");
    }

    #[test]
    fn results_keep_the_selections_edge_whitespace() {
        assert_eq!(fit_result(EditKind::Fix, "  teh cat\n", "", "\nthe cat \n"), "  the cat\n");
        assert_eq!(fit_result(EditKind::Continue, "", "hello", "world.  "), " world.");
        assert_eq!(fit_result(EditKind::Continue, "", "hello ", "world"), "world");
        assert_eq!(fit_result(EditKind::Continue, "", "hello", ", and"), ", and");
    }

    #[test]
    fn tags_come_from_a_json_array_or_a_plain_list() {
        assert_eq!(parse_tags(r#"Here you go: ["Work", "to-do", "work"]"#), ["Work", "to-do"]);
        assert_eq!(parse_tags("- alpha\n2) beta gamma\n* \"delta\".\nTags: epsilon"), ["alpha", "beta-gamma", "delta", "epsilon"]);
        assert_eq!(parse_tags("2024plans, this is a long sentence of prose"), ["2024plans"]);
        assert!(parse_tags("   ").is_empty());
    }

    #[test]
    fn word_count_change_reads_in_words() {
        assert_eq!(delta_label("a b c", "a"), "2 fewer words");
        assert_eq!(delta_label("a", "a b"), "1 more word");
        assert_eq!(delta_label("a b", "c d"), "Same word count");
    }
}
