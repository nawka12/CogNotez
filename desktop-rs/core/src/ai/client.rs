//! Talks to model servers, ported from desktop-v5/src/main/ai/client.ts. Ollama uses its native /api (so num_ctx can be
//! set); everything else is OpenAI-compatible. The API key is attached here and never appears in a log line, an error
//! message or a return value: transport errors are mapped to fixed sentences and the reqwest error text is dropped.
//!
//! Differences from v5's fetch: reqwest's blocking client has no separate "time to first byte" and "idle" timers, and
//! no way to abort a blocked read. So each streaming request runs on its own reader thread that forwards the response
//! over a channel, and the calling thread keeps the timers (60 s to the response headers, 120 s between chunks) and the
//! cancel flag (polled every 25 ms). A request abandoned by a timeout or a cancel ends when the server sends or closes
//! (the reader finds the channel gone), or at the latest after `REPLY_CAP`, which is also the longest a single reply
//! can run. System proxy settings are ignored, as in Node's fetch.
use super::prompts::ChatMessage;
use super::{AiConfig, AiStatus, Provider};
use crate::import::truncate_utf16;
use regex::Regex;
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use serde_json::{Value, json};
use std::io::Read;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

/// Its message is written for the user (v5: `AiError`, and the abort reason `USER_ABORT`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiError {
    Msg(String),
    /// The user (or a closing window) cancelled; v5 reports it as `aborted: true`.
    Cancelled,
}

impl std::fmt::Display for AiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AiError::Msg(m) => f.write_str(m),
            AiError::Cancelled => f.write_str("Cancelled."),
        }
    }
}
impl std::error::Error for AiError {}

fn err(m: impl Into<String>) -> AiError {
    AiError::Msg(m.into())
}

#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    pub first_byte: Duration,
    pub idle: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts { first_byte: Duration::from_secs(60), idle: Duration::from_secs(120) }
    }
}

const LISTING: Duration = Duration::from_secs(15);
/// reqwest's blocking client has no read timeout, only a total one: it bounds a reader thread that was abandoned on a dead socket.
const REPLY_CAP: Duration = Duration::from_secs(60 * 60);
const TICK: Duration = Duration::from_millis(25);

impl Provider {
    fn label(self) -> &'static str {
        match self {
            Provider::Ollama => "Ollama",
            Provider::Lmstudio => "LM Studio",
            Provider::Llamacpp => "llama.cpp",
            Provider::Openrouter => "OpenRouter",
            Provider::Custom => "the server",
            Provider::ClaudeCode => "Claude Code",
        }
    }
}

pub fn is_local_url(url: &str) -> bool {
    static LOOPBACK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^127(\.[0-9]{1,3}){3}$").unwrap());
    let Ok(u) = reqwest::Url::parse(url) else { return false };
    let host = u.host_str().unwrap_or("").to_lowercase();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host == "localhost" || host == "::1" || LOOPBACK.is_match(host)
}

/// Ollama's address without a trailing `/v1` or `/api`.
fn base(cfg: &AiConfig) -> String {
    if cfg.provider != Provider::Ollama {
        return cfg.base_url.clone();
    }
    let b = &cfg.base_url;
    b.strip_suffix("/v1").or_else(|| b.strip_suffix("/api")).unwrap_or(b).to_string()
}

fn headers(key: Option<&str>) -> Result<reqwest::header::HeaderMap, AiError> {
    let mut h = reqwest::header::HeaderMap::new();
    h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Some(k) = key.filter(|k| !k.is_empty()) {
        let mut v = HeaderValue::from_str(&format!("Bearer {k}")).map_err(|_| err("The API key contains characters that can't be sent."))?;
        v.set_sensitive(true);
        h.insert(AUTHORIZATION, v);
    }
    Ok(h)
}

// ---- errors -------------------------------------------------------------------------------

pub(crate) fn unreachable(cfg: &AiConfig) -> AiError {
    let at = format!("{} at {}", cfg.provider.label(), base(cfg));
    let hint = if is_local_url(&cfg.base_url) { "Is it running?" } else { "Check the address and your connection." };
    err(format!("Can't reach {at}. {hint}"))
}

/// A failed `send()` or read, reduced to what matters. Never carries the reqwest error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wire {
    Timeout,
    Net,
}

fn wire(e: &reqwest::Error) -> Wire {
    if e.is_timeout() { Wire::Timeout } else { Wire::Net }
}

fn wire_error(w: Wire, cfg: &AiConfig) -> AiError {
    match w {
        Wire::Timeout => err("The provider didn't respond in time."),
        Wire::Net => unreachable(cfg),
    }
}

fn http_error(status: u16, body: &str, cfg: &AiConfig) -> AiError {
    let text = truncate_utf16(body, 2000);
    let detail = match serde_json::from_str::<Value>(&text) {
        Ok(j) => match j.get("error") {
            Some(Value::String(s)) => s.clone(),
            e => e
                .and_then(|e| e.get("message"))
                .or_else(|| j.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        },
        Err(_) => text,
    };
    let detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    let detail = truncate_utf16(&detail, 200);
    let with = |head: String| err(format!("{head} {detail}").trim().to_string());
    match status {
        401 | 403 => err("The provider rejected the API key."),
        402 => err("The provider says the account has no credit left."),
        404 if cfg.provider == Provider::Ollama && detail.to_lowercase().contains("model") => {
            err(format!("Model '{}' isn't installed.", cfg.model))
        }
        404 => with("The provider doesn't know that address or model (404).".into()),
        429 => err("The provider is rate-limiting requests. Try again in a moment."),
        _ => with(format!("The provider returned an error ({status}).")),
    }
}

#[cfg(test)]
pub(crate) fn http_error_for_test(status: u16, body: &str, cfg: &AiConfig) -> AiError {
    http_error(status, body, cfg)
}

fn no_proxy_client(b: reqwest::blocking::ClientBuilder) -> Result<Client, AiError> {
    b.no_proxy().build().map_err(|_| err("Couldn't start the network client."))
}

// ---- listing and testing ------------------------------------------------------------------

const NOT_A_SERVER: &str = "That address didn't answer like a model server. Check the base URL.";

pub fn list_models(cfg: &AiConfig, key: Option<&str>) -> Result<Vec<String>, AiError> {
    let ollama = cfg.provider == Provider::Ollama;
    let url = if ollama { format!("{}/api/tags", base(cfg)) } else { format!("{}/models", cfg.base_url) };
    let client = no_proxy_client(Client::builder().timeout(LISTING))?;
    let res = client.get(url).headers(headers(key)?).send().map_err(|e| wire_error(wire(&e), cfg))?;
    let status = res.status();
    let text = res.text().unwrap_or_default();
    if !status.is_success() {
        return Err(http_error(status.as_u16(), &text, cfg));
    }
    let body: Value = serde_json::from_str(&text).map_err(|_| err(NOT_A_SERVER))?;
    let (list, field) = if ollama { (body.get("models"), "name") } else { (body.get("data"), "id") };
    let Some(Value::Array(list)) = list else { return Err(err(NOT_A_SERVER)) };
    let mut ids: Vec<String> = list.iter().filter_map(|m| m.get(field)?.as_str().map(String::from)).collect();
    ids.sort();
    Ok(ids)
}

/// Ollama lists `llama3:latest` for a model the user may have typed as `llama3`.
fn same_model(listed: &str, wanted: &str) -> bool {
    listed == wanted || listed.strip_suffix(":latest") == Some(wanted)
}

pub fn test_connection(cfg: &AiConfig, key: Option<&str>) -> AiStatus {
    let status = AiStatus { ok: false, provider: cfg.provider, model: cfg.model.clone(), local: is_local_url(&cfg.base_url), error: None };
    match list_models(cfg, key) {
        Ok(ids) if !cfg.model.is_empty() && !ids.iter().any(|id| same_model(id, &cfg.model)) => {
            AiStatus { error: Some(format!("Model '{}' isn't installed.", cfg.model)), ..status }
        }
        Ok(_) => AiStatus { ok: true, ..status },
        Err(e) => AiStatus { error: Some(e.to_string()), ..status },
    }
}

// ---- stream parsing -----------------------------------------------------------------------

/// Splits a byte stream into lines, whatever the chunk boundaries.
#[derive(Default)]
pub struct LineBuffer {
    buf: String,
}

impl LineBuffer {
    pub fn push(&mut self, s: &str) -> Vec<String> {
        self.buf.push_str(s);
        let mut parts: Vec<&str> = self.buf.split('\n').collect();
        let rest = parts.pop().unwrap_or("").to_string();
        let lines = parts.into_iter().map(|p| p.strip_suffix('\r').unwrap_or(p).to_string()).collect();
        self.buf = rest;
        lines
    }

    pub fn flush(&mut self) -> Vec<String> {
        let rest = std::mem::take(&mut self.buf);
        if rest.is_empty() { vec![] } else { vec![rest] }
    }
}

/// Like `TextDecoder` with `{ stream: true }`: a character split across two chunks is held back, bad bytes become U+FFFD.
#[derive(Default)]
struct Utf8Stream(Vec<u8>);

impl Utf8Stream {
    fn push(&mut self, bytes: &[u8]) -> String {
        self.0.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.0) {
                Ok(s) => {
                    out.push_str(s);
                    self.0.clear();
                    return out;
                }
                Err(e) => {
                    let n = e.valid_up_to();
                    out.push_str(&String::from_utf8_lossy(&self.0[..n]));
                    match e.error_len() {
                        Some(bad) => {
                            out.push('\u{FFFD}');
                            self.0.drain(..n + bad);
                        }
                        None => {
                            self.0.drain(..n);
                            return out;
                        }
                    }
                }
            }
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    pub delta: Option<String>,
    pub done: bool,
}

/// JS truthiness of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn error_text(e: &Value) -> String {
    match e {
        Value::String(s) => s.clone(),
        _ => match e.get("message") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => "unknown error".into(),
            Some(other) => other.to_string(),
        },
    }
}

fn reported(j: &Value) -> Result<(), AiError> {
    match j.get("error") {
        Some(e) if truthy(e) => Err(err(truncate_utf16(&format!("The provider reported an error: {}", error_text(e)), 300))),
        _ => Ok(()),
    }
}

/// One SSE line. `None` = nothing to act on (comments, blank lines, role-only deltas, junk).
pub fn parse_sse_line(line: &str) -> Result<Option<Parsed>, AiError> {
    let Some(data) = line.strip_prefix("data:") else { return Ok(None) };
    let data = data.trim();
    if data == "[DONE]" {
        return Ok(Some(Parsed { delta: None, done: true }));
    }
    let Ok(j) = serde_json::from_str::<Value>(data) else { return Ok(None) };
    reported(&j)?;
    let c = j.pointer("/choices/0/delta/content").and_then(Value::as_str).filter(|c| !c.is_empty());
    Ok(c.map(|c| Parsed { delta: Some(c.into()), done: false }))
}

/// One line of Ollama's NDJSON stream.
pub fn parse_ndjson_line(line: &str) -> Result<Option<Parsed>, AiError> {
    if line.trim().is_empty() {
        return Ok(None);
    }
    let Ok(j) = serde_json::from_str::<Value>(line) else { return Ok(None) };
    reported(&j)?;
    let delta = j.pointer("/message/content").and_then(Value::as_str).filter(|c| !c.is_empty()).map(String::from);
    let done = j.get("done").is_some_and(truthy);
    Ok((delta.is_some() || done).then_some(Parsed { delta, done }))
}

// ---- streaming ----------------------------------------------------------------------------

enum Item {
    Head(u16),
    Data(Vec<u8>),
    End,
    Failed(Wire),
}

/// Sends the request and forwards the response (status, then body chunks) over a channel. See the module comment.
fn spawn_request(req: RequestBuilder) -> Receiver<Item> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut res = match req.send() {
            Ok(r) => r,
            Err(e) => {
                let _ = tx.send(Item::Failed(wire(&e)));
                return;
            }
        };
        if tx.send(Item::Head(res.status().as_u16())).is_err() {
            return;
        }
        let mut buf = [0u8; 8192];
        loop {
            let item = match res.read(&mut buf) {
                Ok(0) => Item::End,
                Ok(n) => Item::Data(buf[..n].to_vec()),
                Err(e) => Item::Failed(if e.kind() == std::io::ErrorKind::TimedOut { Wire::Timeout } else { Wire::Net }),
            };
            let last = !matches!(item, Item::Data(_));
            if tx.send(item).is_err() || last {
                return;
            }
        }
    });
    rx
}

enum Wait {
    Item(Item),
    Timeout,
    Cancelled,
    Gone,
}

fn wait(rx: &Receiver<Item>, deadline: Instant, cancel: &AtomicBool) -> Wait {
    loop {
        if cancel.load(SeqCst) {
            return Wait::Cancelled;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Wait::Timeout;
        }
        match rx.recv_timeout(left.min(TICK)) {
            Ok(i) => return Wait::Item(i),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Wait::Gone,
        }
    }
}

/// Runs `f` on its own thread and waits for it, giving up as soon as `cancel` is set (the thread then finishes on its own).
pub(crate) fn cancellable<T: Send + 'static>(cancel: &AtomicBool, f: impl FnOnce() -> T + Send + 'static) -> Result<T, AiError> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    loop {
        if cancel.load(SeqCst) {
            return Err(AiError::Cancelled);
        }
        match rx.recv_timeout(TICK) {
            Ok(v) => return Ok(v),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(interrupted()),
        }
    }
}

fn interrupted() -> AiError {
    err("The connection to the provider was interrupted.")
}

/// Streams the reply text through `on_delta`. Errors carry a sentence for the user; `Cancelled` when `cancel` was set.
pub fn stream_chat(
    cfg: &AiConfig,
    key: Option<&str>,
    messages: &[ChatMessage],
    temperature: f64,
    cancel: &AtomicBool,
    timeouts: Timeouts,
    on_delta: &mut dyn FnMut(&str),
) -> Result<(), AiError> {
    let ollama = cfg.provider == Provider::Ollama;
    let model = (!cfg.model.is_empty()).then_some(cfg.model.as_str());
    let mut body = json!({ "messages": messages, "stream": true });
    if let Some(m) = model {
        body["model"] = json!(m); // JS drops `model: undefined`
    }
    if ollama {
        body["options"] = json!({ "num_ctx": cfg.context_tokens, "temperature": temperature });
    } else {
        body["temperature"] = json!(temperature);
    }
    let url = if ollama { format!("{}/api/chat", base(cfg)) } else { format!("{}/chat/completions", cfg.base_url) };
    let client = no_proxy_client(Client::builder().connect_timeout(timeouts.first_byte + Duration::from_secs(1)).timeout(REPLY_CAP))?;
    let req = client.post(url).headers(headers(key)?).body(body.to_string());

    let rx = spawn_request(req);
    let first = Instant::now() + timeouts.first_byte;
    let status = match wait(&rx, first, cancel) {
        Wait::Item(Item::Head(s)) => s,
        Wait::Item(Item::Failed(w)) => return Err(wire_error(w, cfg)),
        Wait::Cancelled => return Err(AiError::Cancelled),
        Wait::Timeout => return Err(err("The provider didn't respond within 60 seconds.")),
        Wait::Item(_) | Wait::Gone => return Err(interrupted()),
    };
    if !(200..300).contains(&status) {
        // Read what the provider says about it (as much as the first-byte clock allows).
        let mut bytes = Vec::new();
        while bytes.len() < 16 * 1024 {
            match wait(&rx, first, cancel) {
                Wait::Item(Item::Data(d)) => bytes.extend(d),
                Wait::Cancelled => return Err(AiError::Cancelled),
                _ => break,
            }
        }
        return Err(http_error(status, &String::from_utf8_lossy(&bytes), cfg));
    }

    let parse = if ollama { parse_ndjson_line } else { parse_sse_line };
    let (mut utf8, mut lines) = (Utf8Stream::default(), LineBuffer::default());
    loop {
        let (batch, finished) = match wait(&rx, Instant::now() + timeouts.idle, cancel) {
            Wait::Item(Item::Data(d)) => (lines.push(&utf8.push(&d)), false),
            Wait::Item(Item::End) => (lines.flush(), true),
            Wait::Item(_) | Wait::Gone => return Err(interrupted()),
            Wait::Cancelled => return Err(AiError::Cancelled),
            Wait::Timeout => return Err(err("The provider stopped responding.")),
        };
        for line in batch {
            if cancel.load(SeqCst) {
                return Err(AiError::Cancelled);
            }
            if let Some(p) = parse(&line)? {
                if let Some(d) = &p.delta {
                    on_delta(d);
                }
                if p.done {
                    return Ok(());
                }
            }
        }
        if finished {
            return Ok(());
        }
    }
}
