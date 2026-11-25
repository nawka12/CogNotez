//! The AI service, ported from desktop-v5/src/main/ai/{index,config}.ts: config, request validation, chat threads and
//! the run orchestration. Same setting key (`sys.ai_config`), same `ai_messages` rows, same limits and user-facing
//! sentences as v5, so Electron v5 and this app can share one config and one chat history.
//!
//! `Store` is `!Send` and model traffic blocks, so a run is split in three:
//!   1. `prepare(store, secrets, req) -> AiJob`   on the store thread: validates, refuses locked notes, reads the config
//!      and the API key, builds the prompt (chat history included).
//!   2. `AiJob::run(on_chunk, cancel)`            on a background thread: research (when asked), then the streamed reply.
//!      Set `cancel` to abort: `run` then returns `AiError::Cancelled` (v5's `aborted: true`). This replaces v5's
//!      requestId/owner bookkeeping: the app keeps the `Arc<AtomicBool>` of each run.
//!   3. `finish(store, &job, &done)`              on the store thread: stores the chat exchange.
//!
//! `conn(store, secrets)` gives the same kind of Send snapshot for `models()` and `test()`.
pub mod claude;
pub mod client;
pub mod prompts;
pub mod research;
#[cfg(any(test, feature = "test-support"))]
pub mod fake;
#[cfg(test)]
mod claude_tests;
#[cfg(test)]
mod tests;

use crate::bulk::put_settings;
use crate::db::tx;
use crate::guards::{self, invalid};
use crate::import::utf16_len;
use crate::model::SecretName;
use crate::secrets::Secrets;
use crate::store::{Store, system_clock};
use anyhow::{Result, anyhow, bail};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

pub use client::{AiError, Timeouts};
use prompts::{BuildInput, ChatMessage, Role, build};
use research::{Net, format_research, research};

// ---- types (desktop-v5/src/shared/api.ts) --------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Ollama,
    Lmstudio,
    Llamacpp,
    Openrouter,
    Custom,
    /// Runs the user's installed Claude Code CLI (see `claude`). Rust-only: Electron v5 doesn't know this value, reads
    /// the stored config as invalid and shows its own default provider; this app's choice returns when it's reselected.
    #[serde(rename = "claude-code")]
    ClaudeCode,
}

impl Provider {
    pub const ALL: [Provider; 6] =
        [Provider::Ollama, Provider::Lmstudio, Provider::Llamacpp, Provider::Openrouter, Provider::Custom, Provider::ClaudeCode];

    fn parse(s: &str) -> Result<Provider> {
        serde_json::from_value(Value::String(s.into())).map_err(|_| invalid("unknown provider"))
    }

    /// `None` = no preset: the current value is kept.
    pub fn preset(self) -> Option<&'static str> {
        match self {
            Provider::Ollama => Some("http://localhost:11434"),
            Provider::Lmstudio => Some("http://localhost:1234/v1"),
            Provider::Llamacpp => Some("http://localhost:8080/v1"),
            Provider::Openrouter => Some("https://openrouter.ai/api/v1"),
            Provider::Custom | Provider::ClaudeCode => None,
        }
    }

    /// Context window a fresh choice of this provider starts with, when it differs from the current one.
    fn context_preset(self) -> Option<i64> {
        (self == Provider::ClaudeCode).then_some(200_000)
    }
}

impl AiConfig {
    /// Does the text stay on this computer? Never for Claude Code: the CLI sends it to Anthropic.
    pub fn is_local(&self) -> bool {
        self.provider != Provider::ClaudeCode && client::is_local_url(&self.base_url)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiConfig {
    pub provider: Provider,
    /// OpenAI-compatible base URL, e.g. http://localhost:11434 (Ollama) or https://openrouter.ai/api/v1.
    pub base_url: String,
    pub model: String,
    /// Context window to budget prompts against (and to request from Ollama).
    pub context_tokens: i64,
    /// Empty = research mode unavailable.
    pub searxng_url: String,
    /// Claude Code only: one of `EFFORT_LEVELS`, or empty for the CLI's default (no `--effort`).
    #[serde(default)]
    pub effort: String,
}

/// The levels `claude --effort` takes, lowest first.
pub const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// v5's `Partial<AiConfig>`: only the fields that are set change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiConfigPatch {
    pub provider: Option<Provider>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub context_tokens: Option<i64>,
    pub searxng_url: Option<String>,
    pub effort: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskKind {
    Chat,
    Summarize,
    KeyPoints,
    Rewrite,
    Fix,
    Translate,
    Continue,
    Tags,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiRequest {
    pub kind: TaskKind,
    /// Locked notes are refused, even while unlocked. `None` = no note (chat only).
    pub note_id: Option<String>,
    /// The selection, or the whole note when nothing is selected. For chat: the current note text.
    pub text: String,
    /// Chat message, rewrite instruction, or target language for translate.
    #[serde(default)]
    pub input: Option<String>,
    /// Chat only: search SearXNG first and pass results as untrusted context. Never used for edits.
    #[serde(default)]
    pub research: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiMessage {
    pub id: String,
    pub note_id: Option<String>,
    pub role: Role,
    pub content: String,
    pub model: Option<String>,
    pub created_at: i64,
}

/// One entry of a provider's model list. `id` is what the config stores and the request sends; the rest is for display.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AiModel {
    pub id: String,
    /// "Opus 4.8"
    pub label: Option<String>,
    /// "For complex work and everyday tasks"
    pub description: Option<String>,
    /// Claude Code: whether `--effort` applies to this model.
    pub supports_effort: Option<bool>,
    /// Claude Code: the `--effort` levels this model takes (a subset of `EFFORT_LEVELS`).
    pub supported_effort_levels: Option<Vec<String>>,
}

impl AiModel {
    pub fn new(id: impl Into<String>) -> Self {
        AiModel { id: id.into(), ..Default::default() }
    }

    /// The effort levels to offer for this model: none unless it supports effort. A model that
    /// supports effort but names no levels gets all of them.
    pub fn effort_levels(&self) -> Vec<&str> {
        if self.supports_effort != Some(true) {
            return vec![];
        }
        match &self.supported_effort_levels {
            Some(levels) => EFFORT_LEVELS.into_iter().filter(|l| levels.iter().any(|m| m == l)).collect(),
            None => EFFORT_LEVELS.to_vec(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiStatus {
    pub ok: bool,
    pub provider: Provider,
    pub model: String,
    /// True when `base_url` points at this computer (localhost / 127.0.0.1 / ::1).
    pub local: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// v5's `done` event.
#[derive(Debug, Clone, PartialEq)]
pub struct AiDone {
    pub text: String,
    pub model: String,
    /// Claude Code only: the 5-hour and weekly usage the CLI reported with this reply.
    pub limits: Option<claude::Limits>,
}

// ---- config -------------------------------------------------------------------------------

pub fn default_config() -> AiConfig {
    AiConfig {
        provider: Provider::Ollama,
        base_url: Provider::Ollama.preset().unwrap_or_default().into(),
        model: String::new(),
        context_tokens: 8192,
        searxng_url: String::new(),
        effort: String::new(),
    }
}

const KEY: &str = "sys.ai_config";

fn http_url(v: &str, name: &str, allow_empty: bool) -> Result<String> {
    let s = v.trim();
    if s.is_empty() && allow_empty {
        return Ok(String::new());
    }
    if utf16_len(s) > 500 {
        return Err(invalid(format!("{name} is too long (max 500)")));
    }
    let u = reqwest::Url::parse(s).ok().filter(|u| matches!(u.scheme(), "http" | "https"));
    let Some(u) = u else { return Err(invalid(format!("{name} must be an http(s) URL"))) };
    if !u.username().is_empty() || u.password().is_some() {
        return Err(invalid(format!("{name} must not contain credentials")));
    }
    Ok(s.trim_end_matches('/').to_string())
}

fn model(v: &str) -> Result<String> {
    let s = v.trim();
    if utf16_len(s) > 200 {
        return Err(invalid("model is too long (max 200)"));
    }
    Ok(s.to_string())
}

fn effort(v: &str) -> Result<String> {
    let s = v.trim();
    if !s.is_empty() && !EFFORT_LEVELS.contains(&s) {
        return Err(invalid(format!("effort must be one of {} or empty", EFFORT_LEVELS.join(", "))));
    }
    Ok(s.to_string())
}

fn context_tokens(n: i64) -> Result<i64> {
    if !(1024..=262_144).contains(&n) {
        return Err(invalid("contextTokens must be an integer from 1024 to 262144"));
    }
    Ok(n)
}

/// JS `Number.isInteger`.
fn as_integer(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9e15).map(|f| f as i64))
}

/// Field by field, so one bad stored value falls back to its default instead of losing the whole config.
fn sanitize(raw: &Map<String, Value>) -> AiConfig {
    let d = default_config();
    let str_of = |k: &str| raw.get(k).and_then(Value::as_str);
    let provider = str_of("provider").and_then(|s| Provider::parse(s).ok()).unwrap_or(d.provider);
    AiConfig {
        provider,
        base_url: str_of("baseUrl")
            .and_then(|s| http_url(s, "baseUrl", false).ok())
            .unwrap_or_else(|| provider.preset().map_or(d.base_url, String::from)),
        model: str_of("model").and_then(|s| model(s).ok()).unwrap_or(d.model),
        context_tokens: raw.get("contextTokens").and_then(as_integer).and_then(|n| context_tokens(n).ok()).unwrap_or(d.context_tokens),
        searxng_url: str_of("searxngUrl").and_then(|s| http_url(s, "searxngUrl", true).ok()).unwrap_or(d.searxng_url),
        effort: str_of("effort").and_then(|s| effort(s).ok()).unwrap_or(d.effort),
    }
}

/// Settings that v4 stored as plain localStorage strings are only trusted after the same validation.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() == Some(1.0),
        Some(Value::String(s)) => s == "true" || s == "1",
        _ => false,
    }
}

/// v4 stored `ai_backend`, `ollama_*`, `openrouter_model` and `searxng_*`; the importer kept the non-secret ones.
fn seed(store: &Store) -> Result<AiConfig> {
    let Some(Value::Object(s)) = store.setting_get("import.v4_settings")? else { return Ok(default_config()) };
    let mut raw = Map::new();
    let mut put = |k: &str, v: Option<&Value>| {
        raw.insert(k.into(), v.cloned().unwrap_or(Value::Null));
    };
    let backend = s.get("ai_backend").and_then(Value::as_str);
    if backend == Some("openrouter") {
        put("provider", Some(&Value::String("openrouter".into())));
        put("baseUrl", Some(&Value::String(Provider::Openrouter.preset().unwrap_or_default().into())));
        put("model", s.get("openrouter_model"));
    } else if backend == Some("ollama") || s.contains_key("ollama_endpoint") || s.contains_key("ollama_model") {
        put("provider", Some(&Value::String("ollama".into())));
        put("baseUrl", s.get("ollama_endpoint"));
        put("model", s.get("ollama_model"));
    }
    if truthy(s.get("searxng_enabled")) {
        put("searxngUrl", s.get("searxng_url"));
    }
    Ok(sanitize(&raw))
}

fn save_config(store: &Store, cfg: &AiConfig) -> Result<()> {
    put_settings(store, &BTreeMap::from([(KEY.to_string(), serde_json::to_value(cfg)?)]))
}

/// Stored under `sys.ai_config` (reserved prefix), so callers can only change it through `set_config`.
/// The first read seeds it from imported v4 settings (once: later v4 settings never override a saved config).
pub fn get_config(store: &Store) -> Result<AiConfig> {
    if let Some(Value::Object(stored)) = store.setting_get(KEY)? {
        return Ok(sanitize(&stored));
    }
    let seeded = seed(store)?;
    save_config(store, &seeded)?;
    Ok(seeded)
}

pub fn set_config(store: &Store, patch: AiConfigPatch) -> Result<AiConfig> {
    let cur = get_config(store)?;
    let mut next = cur.clone();
    if let Some(p) = patch.provider {
        next.provider = p;
    }
    if let Some(u) = &patch.base_url {
        next.base_url = http_url(u, "baseUrl", false)?;
    } else if next.provider != cur.provider {
        next.base_url = next.provider.preset().map_or(cur.base_url.clone(), String::from);
    }
    if let Some(m) = &patch.model {
        next.model = model(m)?;
    }
    if let Some(n) = patch.context_tokens {
        next.context_tokens = context_tokens(n)?;
    } else if next.provider != cur.provider {
        // Claude's window is far bigger than a local model's default; leaving Claude restores that default.
        if let Some(n) = next.provider.context_preset() {
            next.context_tokens = n;
        } else if cur.provider.context_preset() == Some(cur.context_tokens) {
            next.context_tokens = default_config().context_tokens;
        }
    }
    if let Some(u) = &patch.searxng_url {
        next.searxng_url = http_url(u, "searxngUrl", true)?;
    }
    if let Some(e) = &patch.effort {
        next.effort = effort(e)?;
    }
    save_config(store, &next)?;
    Ok(next)
}

/// Openrouter has its own key; every other provider uses the generic one, if set.
fn key_for(secrets: &Secrets, cfg: &AiConfig) -> Option<String> {
    if cfg.provider == Provider::ClaudeCode {
        return None; // the CLI signs in by itself
    }
    let name = if cfg.provider == Provider::Openrouter { SecretName::OpenrouterApiKey } else { SecretName::AiApiKey };
    secrets.get(name).ok().flatten()
}

// ---- threads ------------------------------------------------------------------------------
// v4's imported conversations live in `v4-<id>` threads; they are shown with the note's own.

fn threads(note_id: Option<&str>) -> [String; 2] {
    let id = note_id.unwrap_or("global");
    [id.to_string(), format!("v4-{id}")]
}

/// A note's chat thread (`None` = the global one), oldest first.
pub fn thread(store: &Store, note_id: Option<&str>) -> Result<Vec<AiMessage>> {
    let [a, b] = threads(note_id);
    let mut st = store.db.prepare(
        "SELECT id, note_id, role, content, model, created_at FROM ai_messages
         WHERE thread_id IN (?, ?) AND role IN ('user', 'assistant') ORDER BY created_at, rowid",
    )?;
    let rows = st.query_map([a, b], |r| {
        let role: String = r.get(2)?;
        Ok(AiMessage {
            id: r.get(0)?,
            note_id: r.get(1)?,
            role: if role == "user" { Role::User } else { Role::Assistant },
            content: r.get(3)?,
            model: r.get(4)?,
            created_at: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn clear_thread(store: &Store, note_id: Option<&str>) -> Result<()> {
    let [a, b] = threads(note_id);
    store.db.execute("DELETE FROM ai_messages WHERE thread_id IN (?, ?)", [a, b])?;
    Ok(())
}

fn save_exchange(store: &Store, note_id: Option<&str>, user: &str, assistant: &str, model: &str, at: i64) -> Result<()> {
    let thread_id = threads(note_id)[0].clone();
    let now = system_clock()();
    tx(&store.db, || {
        let ins = "INSERT INTO ai_messages(id, note_id, thread_id, role, content, model, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)";
        let id = || uuid::Uuid::new_v4().to_string();
        store.db.execute(ins, params![id(), note_id, thread_id, "user", user, None::<&str>, at])?;
        let model = (!model.is_empty()).then_some(model);
        store.db.execute(ins, params![id(), note_id, thread_id, "assistant", assistant, model, now.max(at + 1)])?;
        Ok(())
    })
}

// ---- requests -----------------------------------------------------------------------------

const MAX_TEXT: usize = 2 * 1024 * 1024;
const MAX_INPUT: usize = 4_000;

/// v5's `parseRequest` (the shape checks live in the types).
pub fn validate_request(req: &AiRequest) -> Result<()> {
    if utf16_len(&req.text) > MAX_TEXT {
        return Err(invalid("text is too long (max 2 MB)"));
    }
    let input = req.input.as_deref().unwrap_or("");
    if utf16_len(input) > MAX_INPUT {
        return Err(invalid(format!("input is too long (max {MAX_INPUT})")));
    }
    match &req.note_id {
        Some(id) => {
            guards::id(id)?;
        }
        None if req.kind != TaskKind::Chat => return Err(invalid("noteId is required")),
        None => {}
    }
    if matches!(req.kind, TaskKind::Chat | TaskKind::Translate) && input.trim().is_empty() {
        return Err(invalid("input is required"));
    }
    Ok(())
}

fn check_note(store: &Store, note_id: Option<&str>) -> Result<()> {
    let Some(id) = note_id else { return Ok(()) };
    let locked: Option<i64> = store.db.query_row("SELECT locked FROM notes WHERE id = ?", [id], |r| r.get(0)).optional()?;
    match locked {
        None => bail!("note not found"),
        // Even while it is unlocked: the model would otherwise be handed plaintext of a note the user locked.
        Some(l) if l != 0 => bail!("note is locked"),
        Some(_) => Ok(()),
    }
}

/// Config and API key, copied out of the store: what a background thread needs to list models or test the connection.
/// No `Debug`: it holds the key.
pub struct AiConn {
    pub cfg: AiConfig,
    key: Option<String>,
    /// Where `claude` is and where it runs. The app sets it from its data folder; tests point `bin` at a fake script.
    pub claude: claude::ClaudeEnv,
}

pub fn conn(store: &Store, secrets: &Secrets) -> Result<AiConn> {
    let cfg = get_config(store)?;
    let key = key_for(secrets, &cfg);
    Ok(AiConn { cfg, key, claude: claude::ClaudeEnv::default() })
}

impl AiConn {
    pub fn models(&self) -> Result<Vec<AiModel>, AiError> {
        if self.cfg.provider == Provider::ClaudeCode {
            return claude::models(&self.claude);
        }
        Ok(client::list_models(&self.cfg, self.key.as_deref())?.into_iter().map(AiModel::new).collect())
    }

    pub fn test(&self) -> AiStatus {
        if self.cfg.provider == Provider::ClaudeCode {
            return claude::test(&self.cfg, &self.claude);
        }
        client::test_connection(&self.cfg, self.key.as_deref())
    }
}

/// A validated, ready-to-run request. `Send`, so it can move to a background thread. No `Debug`: it holds the key.
pub struct AiJob {
    pub conn: AiConn,
    pub req: AiRequest,
    pub timeouts: Timeouts,
    /// Resolver and guard hook for research (tests replace them).
    pub net: Net,
    history: Vec<ChatMessage>,
    first: prompts::Built,
    researching: bool,
    started: i64,
}

/// Store thread. Everything that can be refused is refused here, before anything touches the network.
pub fn prepare(store: &Store, secrets: &Secrets, req: AiRequest) -> Result<AiJob> {
    validate_request(&req)?;
    check_note(store, req.note_id.as_deref())?;
    let conn = conn(store, secrets)?;
    let cfg = &conn.cfg;
    if cfg.model.is_empty() && matches!(cfg.provider, Provider::Ollama | Provider::Openrouter) {
        bail!("Choose a model in Settings first.");
    }
    let researching = req.kind == TaskKind::Chat && req.research;
    if researching && cfg.searxng_url.is_empty() {
        bail!("Research needs a SearXNG address in Settings.");
    }
    let history: Vec<ChatMessage> = if req.kind == TaskKind::Chat {
        thread(store, req.note_id.as_deref())?.into_iter().map(|m| ChatMessage { role: m.role, content: m.content }).collect()
    } else {
        vec![]
    };
    let input = BuildInput { req: &req, context_tokens: cfg.context_tokens, history: &history, research: None };
    let first = build(input)?; // rejects an oversized edit right here
    Ok(AiJob { conn, req, timeouts: Timeouts::default(), net: Net::default(), history, first, researching, started: system_clock()(), })
}

impl AiJob {
    /// Background thread. Research first when asked, then the reply, streamed through `on_chunk`.
    /// Sets nothing in the store: call `finish` with the result.
    pub fn run(&self, on_chunk: &mut dyn FnMut(&str), cancel: &AtomicBool) -> Result<AiDone, AiError> {
        // Whatever went wrong while the user was cancelling is just a cancel.
        self.run_inner(on_chunk, cancel).map_err(|e| if cancel.load(SeqCst) { AiError::Cancelled } else { e })
    }

    fn run_inner(&self, on_chunk: &mut dyn FnMut(&str), cancel: &AtomicBool) -> Result<AiDone, AiError> {
        let cfg = &self.conn.cfg;
        let mut researched = None;
        if self.researching {
            let (url, query, net) = (cfg.searxng_url.clone(), self.req.input.clone().unwrap_or_default(), self.net.clone());
            let sources = client::cancellable(cancel, move || research(&url, &query, &net))?;
            let sources = sources.map_err(|_| AiError::Msg(format!("Couldn't search the web through SearXNG at {}.", cfg.searxng_url)))?;
            let input = BuildInput {
                req: &self.req,
                context_tokens: cfg.context_tokens,
                history: &self.history,
                research: Some(&format_research(&sources)),
            };
            researched = Some(build(input).map_err(|e| AiError::Msg(e.to_string()))?);
        }
        let built = researched.as_ref().unwrap_or(&self.first);
        let mut text = String::new();
        let mut each = |d: &str| {
            text.push_str(d);
            on_chunk(d);
        };
        if cfg.provider == Provider::ClaudeCode {
            let (system, input) = (&built.instructions, claude::stdin_for(built));
            let r = claude::run(&self.conn.claude, &cfg.model, &cfg.effort, system, &input, cancel, self.timeouts, &mut each)?;
            if text.trim().is_empty() {
                return Err(AiError::Msg("The model returned an empty reply.".into()));
            }
            let model = if r.model.is_empty() { cfg.model.clone() } else { r.model };
            return Ok(AiDone { text, model, limits: r.limits });
        }
        client::stream_chat(cfg, self.conn.key.as_deref(), &built.messages, built.temperature, cancel, self.timeouts, &mut each)?;
        if text.trim().is_empty() {
            return Err(AiError::Msg("The model returned an empty reply.".into()));
        }
        Ok(AiDone { text, model: cfg.model.clone(), limits: None })
    }
}

/// Store thread, after a successful `run`: a chat exchange is kept in the thread (edits never are). An error here (the
/// note was deleted meanwhile, say) leaves the reply valid: log it and show the reply anyway, as v5 does.
pub fn finish(store: &Store, job: &AiJob, done: &AiDone) -> Result<()> {
    if job.req.kind != TaskKind::Chat {
        return Ok(());
    }
    let user = job.req.input.as_deref().unwrap_or("").trim();
    save_exchange(store, job.req.note_id.as_deref(), user, &done.text, &done.model, job.started).map_err(|e| anyhow!("could not store the chat exchange: {e}"))
}
