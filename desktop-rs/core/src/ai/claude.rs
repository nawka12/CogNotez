//! The "Claude (subscription)" provider: every request runs the user's own, installed Claude Code CLI (`claude`) in
//! print mode, and sign-in/out wrap `claude auth login/status/logout`. Deliberate limits, do not "optimize" them away:
//!   - CogNotez never reads Claude Code's credential files or keychain entries, never calls api.anthropic.com itself and
//!     never sends Claude Code's headers or user agent. Everything goes through the `claude` binary.
//!   - The note and the chat history reach the CLI through stdin only. argv (world-readable in /proc) holds flags, the
//!     model alias and the instructions-only system prompt.
//!   - The CLI runs in an empty private folder (`<data dir>/claude-cwd`, 0700) with `--safe-mode` and no tools, so it
//!     picks up no CLAUDE.md, project settings, hooks, MCP servers or skills, and can't touch the user's files.
//!
//! Output is `--output-format stream-json`: JSON lines. `text_delta` stream events are the chunks, `system/init` names the
//! model, the last `rate_limit_event` carries the 5-hour and weekly usage the CLI itself reports, and `result` ends it.
use super::client::Timeouts;
use super::prompts::{Built, Role};
use super::{AiConfig, AiError, AiModel, AiStatus, Provider};
use crate::import::truncate_utf16;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

/// The entry of the CLI's model list that means "no `--model`": the CLI picks.
pub const DEFAULT_MODEL: &str = "default";

/// `--model` is left out for an empty value and for the list's "default" entry.
pub fn is_default(model: &str) -> bool {
    model.is_empty() || model == DEFAULT_MODEL
}

/// Everything but the model and the system prompt, which follow. The prompt itself goes to stdin.
pub const RUN_ARGS: [&str; 11] = [
    "-p",
    "--output-format",
    "stream-json",
    "--include-partial-messages",
    "--verbose",
    "--safe-mode",
    "--tools",
    "",
    "--disable-slash-commands",
    "--strict-mcp-config",
    "--no-session-persistence",
];

const TICK: Duration = Duration::from_millis(25);
const AUTH_TIMEOUT: Duration = Duration::from_secs(15);
const INSTALL: &str = "Claude Code isn't installed. Install it, then sign in from Settings.";
const SIGN_IN: &str = "You're not signed in to Claude. Sign in from Settings.";

fn err(m: impl Into<String>) -> AiError {
    AiError::Msg(m.into())
}

/// Where to find `claude` and where to run it. The app sets `dir` from its data folder.
#[derive(Debug, Clone)]
pub struct ClaudeEnv {
    /// Tests (and debug builds, through `COGNOTEZ_CLAUDE_BIN`) point this at a fake script. `None` = search for `claude`.
    pub bin: Option<PathBuf>,
    /// The empty working folder. Created (0700) on first use.
    pub dir: PathBuf,
}

impl Default for ClaudeEnv {
    /// Only for callers that have no data folder (core's own tests); the app always passes its own.
    fn default() -> Self {
        Self::new(&std::env::temp_dir().join(format!("cognotez-{}", std::process::id())))
    }
}

#[cfg(unix)]
fn is_exec(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
#[cfg(not(unix))]
fn is_exec(p: &Path) -> bool {
    p.is_file()
}

/// Claude Code reads these to decide who is calling and how to meter it. Same environment T3 Code gives its `claude -p`
/// children (pingdotgg/t3code PR #25597): print mode launched as an SDK/print entrypoint drains the 5-hour limit faster,
/// so we name ourselves honestly instead (never "cli", never the interactive TUI), and drop whatever a Claude Code session
/// we may have been started from leaked into our environment, so we aren't treated as its child.
const ENTRYPOINT: &str = "cognotez";
const INHERITED: [&str; 13] = [
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_HOST_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_DESKTOP_APP_VERSION",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
    "CLAUDE_AGENT_SDK_VERSION",
    "ELECTRON_RUN_AS_NODE",
];

/// Applied to every `claude` process we start. Everything else (CLAUDE_CONFIG_DIR, PATH, proxies) is inherited.
pub(crate) fn scrub_env(c: &mut Command) {
    for k in INHERITED {
        c.env_remove(k);
    }
    // A subscription provider must not silently bill an API key that happens to be set.
    c.env_remove("ANTHROPIC_API_KEY").env_remove("ANTHROPIC_AUTH_TOKEN");
    c.env("CLAUDE_CODE_ENTRYPOINT", ENTRYPOINT);
}

impl ClaudeEnv {
    pub fn new(data_dir: &Path) -> Self {
        let bin = if cfg!(debug_assertions) { std::env::var_os("COGNOTEZ_CLAUDE_BIN").map(PathBuf::from) } else { None };
        ClaudeEnv { bin, dir: data_dir.join("claude-cwd") }
    }

    /// PATH first (a GUI app may not have ~/.local/bin on it), then the places the installers use.
    fn binary(&self) -> Result<PathBuf, AiError> {
        if let Some(b) = &self.bin {
            return if is_exec(b) { Ok(b.clone()) } else { Err(err(INSTALL)) };
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut found: Vec<PathBuf> = std::env::split_paths(&path).filter(|p| p.is_absolute()).map(|p| p.join("claude")).collect();
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            found.extend([".local/bin/claude", ".claude/local/claude", ".npm-global/bin/claude"].map(|p| home.join(p)));
        }
        found.extend(["/usr/local/bin/claude", "/opt/homebrew/bin/claude"].map(PathBuf::from));
        found.into_iter().find(|p| is_exec(p)).ok_or_else(|| err(INSTALL))
    }

    fn cwd(&self) -> Result<&Path, AiError> {
        let fail = |_| err("Couldn't prepare the folder Claude Code runs in.");
        std::fs::create_dir_all(&self.dir).map_err(fail)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700)).map_err(fail)?;
        }
        Ok(&self.dir)
    }

    fn command(&self) -> Result<Command, AiError> {
        let mut c = Command::new(self.binary()?);
        c.current_dir(self.cwd()?);
        scrub_env(&mut c);
        Ok(c)
    }
}

/// A freshly written script can briefly be "text file busy" while another thread forks: try again.
fn spawn(c: &mut Command) -> Result<Child, AiError> {
    for _ in 0..10 {
        match c.spawn() {
            Err(e) if e.raw_os_error() == Some(26) => std::thread::sleep(Duration::from_millis(20)),
            r => return r.map_err(spawn_error),
        }
    }
    c.spawn().map_err(spawn_error)
}

fn spawn_error(e: std::io::Error) -> AiError {
    if e.kind() == std::io::ErrorKind::NotFound { err(INSTALL) } else { err("Couldn't start Claude Code.") }
}

/// Kills and reaps the child when dropped, whichever way the caller leaves.
struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn read_all(r: Option<impl Read + Send + 'static>) -> Receiver<String> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = r {
            let _ = r.read_to_end(&mut buf);
        }
        let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
    });
    rx
}

/// stdout line by line on a thread; `None` marks the end of the output.
fn read_lines(out: Option<impl Read + Send + 'static>) -> Receiver<Option<String>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let (mut buf, mut r) = (Vec::new(), out.map(BufReader::new));
        while let Some(r) = r.as_mut() {
            buf.clear();
            if !matches!(r.read_until(b'\n', &mut buf), Ok(n) if n > 0) || tx.send(Some(String::from_utf8_lossy(&buf).into_owned())).is_err() {
                break;
            }
        }
        let _ = tx.send(None);
    });
    rx
}

/// Runs a short command to its end: (success, stdout, stderr).
fn capture(mut c: Command) -> Result<(bool, String, String), AiError> {
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut p = Proc(spawn(&mut c)?);
    let (out, errs) = (read_all(p.0.stdout.take()), read_all(p.0.stderr.take()));
    let end = Instant::now() + AUTH_TIMEOUT;
    let status = loop {
        match p.0.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < end => std::thread::sleep(TICK),
            _ => return Err(err("Claude Code didn't answer in time.")),
        }
    };
    let take = |rx: Receiver<String>| rx.recv_timeout(Duration::from_millis(500)).unwrap_or_default();
    Ok((status.success(), take(out), take(errs)))
}

// ---- limits -------------------------------------------------------------------------------

/// One usage window the CLI reports (`five_hour`, `seven_day`, ...). Every field is optional in the wire format.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitWindow {
    pub name: String,
    /// 0..1
    pub utilization: Option<f64>,
    /// Unix seconds.
    pub resets_at: Option<i64>,
    /// "allowed", "allowed_warning", "rejected", ...
    pub status: Option<String>,
}

impl LimitWindow {
    /// Anything but a plain "allowed" is worth the user's attention.
    pub fn warns(&self) -> bool {
        self.status.as_deref().is_some_and(|s| s != "allowed")
    }

    /// The window is closed: no more requests until it resets.
    fn reached(&self) -> bool {
        self.status.as_deref().is_some_and(|s| !s.starts_with("allowed"))
    }
}

/// The last `rate_limit_event` of a run.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Limits {
    pub status: Option<String>,
    pub resets_at: Option<i64>,
    pub windows: Vec<LimitWindow>,
}

fn num(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
}

impl Limits {
    /// `event` is the whole JSON line. Lenient: a missing or odd field is just `None`.
    pub fn parse(event: &Value) -> Option<Limits> {
        let info = event.get("rate_limit_info")?;
        let status = info.get("status").and_then(Value::as_str).map(String::from);
        let resets_at = num(info.get("resetsAt")).map(|n| n as i64);
        let mut windows: Vec<LimitWindow> = match info.get("unifiedWindows").and_then(Value::as_object) {
            Some(m) => m
                .iter()
                .map(|(name, w)| LimitWindow {
                    name: name.clone(),
                    utilization: num(w.get("utilization")),
                    resets_at: num(w.get("resetsAt")).map(|n| n as i64),
                    status: w.get("status").and_then(Value::as_str).map(String::from),
                })
                .collect(),
            None => vec![],
        };
        if windows.is_empty()
            && let Some(name) = info.get("rateLimitType").and_then(Value::as_str)
        {
            windows.push(LimitWindow { name: name.into(), utilization: num(info.get("utilization")), resets_at, status: status.clone() });
        }
        Some(Limits { status, resets_at, windows })
    }

    /// The window that has run out, with the time it comes back.
    fn closed(&self) -> Option<(Option<&str>, Option<i64>)> {
        if let Some(w) = self.windows.iter().find(|w| w.reached()) {
            return Some((Some(w.name.as_str()), w.resets_at.or(self.resets_at)));
        }
        self.status.as_deref().filter(|s| !s.starts_with("allowed")).map(|_| (None, self.resets_at))
    }
}

/// "14:30" when it's today, otherwise "Tue 26 Nov, 14:30": local time.
pub fn reset_time(ts: i64) -> String {
    use chrono::{DateTime, Local};
    let Some(t) = DateTime::from_timestamp(ts, 0).map(|t| t.with_timezone(&Local)) else { return String::new() };
    if t.date_naive() == Local::now().date_naive() { t.format("%H:%M").to_string() } else { t.format("%a %-d %b, %H:%M").to_string() }
}

fn window_label(name: &str) -> String {
    match name {
        "five_hour" => "5-hour".into(),
        "seven_day" => "weekly".into(),
        other => other.replace('_', " "),
    }
}

// ---- errors -------------------------------------------------------------------------------

fn limit_error(window: Option<&str>, resets: Option<i64>) -> AiError {
    let what = window.map_or("usage".to_string(), window_label);
    match resets.map(reset_time).filter(|t| !t.is_empty()) {
        Some(t) => err(format!("Your Claude {what} limit is reached. It resets at {t}.")),
        None => err(format!("Your Claude {what} limit is reached. Try again later.")),
    }
}

/// The CLI's own message, reduced to a sentence for the user. The prompt is never part of it.
fn failure(msg: &str, limits: Option<&Limits>) -> AiError {
    if let Some((w, at)) = limits.and_then(Limits::closed) {
        return limit_error(w, at);
    }
    let lower = msg.to_lowercase();
    if ["not logged in", "/login", "invalid api key", "authentication", "oauth token", "401"].iter().any(|k| lower.contains(k)) {
        return err(SIGN_IN);
    }
    if lower.contains("limit") && ["reached", "exceeded", "resets", "usage limit", "rate limit"].iter().any(|k| lower.contains(k)) {
        return limit_error(None, limits.and_then(|l| l.resets_at));
    }
    let clean = truncate_utf16(&msg.split_whitespace().collect::<Vec<_>>().join(" "), 300);
    if clean.is_empty() { err("Claude Code stopped without a reply.") } else { err(format!("Claude Code reported an error: {clean}")) }
}

// ---- running ------------------------------------------------------------------------------

/// What goes to stdin: the note block, the earlier turns as a labeled transcript, then the current message.
pub fn stdin_for(b: &Built) -> String {
    let (last, earlier) = match b.messages.split_last() {
        Some((last, rest)) => (last.content.as_str(), rest.get(1..).unwrap_or_default()),
        None => ("", &[][..]),
    };
    let mut parts: Vec<String> = vec![];
    if !b.context.is_empty() {
        parts.push(b.context.clone());
    }
    if !earlier.is_empty() {
        let turns: Vec<String> = earlier.iter().map(|m| format!("{}: {}", if m.role == Role::Assistant { "Assistant" } else { "User" }, m.content)).collect();
        parts.push(format!("Earlier messages in this conversation:\n\n{}", turns.join("\n\n")));
        parts.push(format!("Current message from the user:\n\n{last}"));
    } else {
        parts.push(last.to_string());
    }
    parts.join("\n\n")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub text: String,
    /// From the init event; empty if the CLI never said.
    pub model: String,
    pub limits: Option<Limits>,
}

#[derive(Default)]
struct Stream {
    model: String,
    text: String,
    limits: Option<Limits>,
    /// (is_error, result)
    result: Option<(bool, String)>,
}

impl Stream {
    fn feed(&mut self, line: &str, on_delta: &mut dyn FnMut(&str)) {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        let s = |p: &str| v.pointer(p).and_then(Value::as_str);
        match s("/type") {
            Some("system") if s("/subtype") == Some("init") => self.model = s("/model").unwrap_or_default().into(),
            Some("stream_event") if s("/event/type") == Some("content_block_delta") && s("/event/delta/type") == Some("text_delta") => {
                if let Some(t) = s("/event/delta/text").filter(|t| !t.is_empty()) {
                    self.text.push_str(t);
                    on_delta(t);
                }
            }
            Some("rate_limit_event") => self.limits = Limits::parse(&v).or(self.limits.take()),
            Some("result") => {
                let bad = v.get("is_error").and_then(Value::as_bool).unwrap_or_else(|| s("/subtype").is_some_and(|t| t != "success"));
                self.result = Some((bad, s("/result").unwrap_or_default().into()));
            }
            _ => {}
        }
    }
}

/// Runs one request through the CLI. Chunks go to `on_delta`; the timers are the HTTP path's (`first_byte` until the
/// first line of output, `idle` between lines) and `cancel` kills the process.
#[allow(clippy::too_many_arguments)] // ponytail: a Run struct would be cleaner; the call site has one caller
pub fn run(env: &ClaudeEnv, model: &str, effort: &str, system: &str, input: &str, cancel: &AtomicBool, t: Timeouts, on_delta: &mut dyn FnMut(&str)) -> Result<Reply, AiError> {
    let mut cmd = env.command()?;
    cmd.args(RUN_ARGS);
    if !is_default(model) {
        cmd.args(["--model", model]);
    }
    if !effort.is_empty() {
        cmd.args(["--effort", effort]);
    }
    cmd.args(["--system-prompt", system]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut p = Proc(spawn(&mut cmd)?);

    if let Some(mut stdin) = p.0.stdin.take() {
        let input = input.to_string();
        // A thread: a note can be bigger than the pipe, and the child may exit before reading it all.
        std::thread::spawn(move || drop(stdin.write_all(input.as_bytes())));
    }
    let rx = read_lines(p.0.stdout.take());
    let errs = read_all(p.0.stderr.take());

    let mut st = Stream::default();
    let (mut deadline, mut first) = (Instant::now() + t.first_byte, true);
    loop {
        if cancel.load(SeqCst) {
            return Err(AiError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(err(if first {
                format!("Claude Code didn't respond within {} seconds.", t.first_byte.as_secs())
            } else {
                "Claude Code stopped responding.".to_string()
            }));
        }
        match rx.recv_timeout(TICK) {
            Ok(Some(line)) => {
                (first, deadline) = (false, Instant::now() + t.idle);
                st.feed(&line, on_delta);
            }
            Ok(None) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }

    // Output is closed: it should exit right away.
    let end = Instant::now() + Duration::from_secs(3);
    let exit_ok = loop {
        match p.0.try_wait() {
            Ok(Some(s)) => break Some(s.success()),
            _ if Instant::now() >= end || cancel.load(SeqCst) => break None,
            _ => std::thread::sleep(TICK),
        }
    };
    let stderr = errs.recv_timeout(Duration::from_millis(300)).unwrap_or_default();
    let model = std::mem::take(&mut st.model);
    match st.result.take() {
        Some((true, msg)) => Err(failure(if msg.trim().is_empty() { &stderr } else { &msg }, st.limits.as_ref())),
        Some((false, res)) => {
            if st.text.is_empty() && !res.is_empty() {
                on_delta(&res); // no partial messages came through: the answer arrives whole
                st.text = res;
            }
            Ok(Reply { text: st.text, model, limits: st.limits })
        }
        None if exit_ok != Some(false) && !st.text.is_empty() => Ok(Reply { text: st.text, model, limits: st.limits }),
        None => Err(failure(&stderr, st.limits.as_ref())),
    }
}

// ---- models -------------------------------------------------------------------------------

/// The models this CLI offers, as it reports them to its SDK clients. `initialize` is answered from local data: no model
/// call is made, so it costs no usage. The CLI runs sandboxed like a chat does; stdin stays open until the answer is in.
pub fn models(env: &ClaudeEnv) -> Result<Vec<AiModel>, AiError> {
    models_within(env, AUTH_TIMEOUT)
}

const INIT_ID: &str = "cognotez-init";

pub(crate) fn models_within(env: &ClaudeEnv, limit: Duration) -> Result<Vec<AiModel>, AiError> {
    let mut cmd = env.command()?;
    cmd.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"]);
    cmd.args(&RUN_ARGS[5..]) // the sandbox flags: same as a chat's
       .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut p = Proc(spawn(&mut cmd)?);
    let mut stdin = p.0.stdin.take();
    let request = json!({"type": "control_request", "request_id": INIT_ID, "request": {"subtype": "initialize"}});
    if stdin.as_mut().is_none_or(|s| writeln!(s, "{request}").is_err()) {
        return Err(err("Couldn't start Claude Code."));
    }
    let (rx, errs) = (read_lines(p.0.stdout.take()), read_all(p.0.stderr.take()));
    let end = Instant::now() + limit;
    loop {
        if Instant::now() >= end {
            return Err(err("Claude Code didn't answer in time."));
        }
        match rx.recv_timeout(TICK) {
            Ok(Some(line)) => {
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                if v.pointer("/type").and_then(Value::as_str) != Some("control_response") || v.pointer("/response/request_id").and_then(Value::as_str) != Some(INIT_ID) {
                    continue;
                }
                if v.pointer("/response/subtype").and_then(Value::as_str) != Some("success") {
                    return Err(failure(v.pointer("/response/error").and_then(Value::as_str).unwrap_or_default(), None));
                }
                return parse_models(&v);
            }
            Ok(None) | Err(RecvTimeoutError::Disconnected) => return Err(failure(&errs.recv_timeout(Duration::from_millis(300)).unwrap_or_default(), None)),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// `response.response.models` of the initialize answer. Lenient: only `value` is needed.
fn parse_models(v: &Value) -> Result<Vec<AiModel>, AiError> {
    let text = |m: &Value, k: &str| m.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let list: Vec<AiModel> = v
        .pointer("/response/response/models")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|m| {
                    Some(AiModel {
                        id: text(m, "value")?,
                        label: text(m, "displayName"),
                        description: text(m, "description"),
                        supports_effort: m.get("supportsEffort").and_then(Value::as_bool),
                        supported_effort_levels: m
                            .get("supportedEffortLevels")
                            .and_then(Value::as_array)
                            .map(|l| l.iter().filter_map(Value::as_str).map(String::from).collect()),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if list.is_empty() { Err(err("Claude Code didn't list any models.")) } else { Ok(list) }
}

// ---- account ------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClaudeAuth {
    pub installed: bool,
    pub logged_in: bool,
    pub email: Option<String>,
    /// "pro", "max", ... as the CLI says it.
    pub plan: Option<String>,
}

/// `claude auth status --json`. Blocks for up to 15 s: call it from a background thread.
pub fn claude_status(env: &ClaudeEnv) -> ClaudeAuth {
    let Ok(mut cmd) = env.command() else { return ClaudeAuth::default() };
    cmd.args(["auth", "status", "--json"]);
    let installed = ClaudeAuth { installed: true, ..Default::default() };
    // Signed out, the CLI exits 1 and still prints the JSON.
    let Ok((_, out, _)) = capture(cmd) else { return installed };
    let Ok(v) = serde_json::from_str::<Value>(&out) else { return installed };
    let text = |k: &str| v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
    ClaudeAuth {
        installed: true,
        logged_in: v.get("loggedIn").and_then(Value::as_bool) == Some(true),
        email: text("email"),
        plan: text("subscriptionType").or_else(|| text("planTier")),
    }
}

/// `claude auth logout`. Blocks: background thread.
pub fn claude_logout(env: &ClaudeEnv) -> Result<(), AiError> {
    let mut cmd = env.command()?;
    cmd.args(["auth", "logout"]);
    let (ok, out, e) = capture(cmd)?;
    if ok { Ok(()) } else { Err(failure(&format!("{e} {out}"), None)) }
}

/// A running `claude auth login --claudeai`. It opens the browser itself and prints a link as a fallback, then waits
/// for the browser flow to finish. Dropping it (or `cancel`) kills the process.
pub struct ClaudeLogin {
    p: Proc,
    lines: Receiver<String>,
    url: Option<String>,
}

pub fn claude_login(env: &ClaudeEnv) -> Result<ClaudeLogin, AiError> {
    let mut cmd = env.command()?;
    cmd.args(["auth", "login", "--claudeai"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut p = Proc(spawn(&mut cmd)?);
    let (tx, lines) = channel();
    if let Some(out) = p.0.stdout.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
    }
    Ok(ClaudeLogin { p, lines, url: None })
}

impl ClaudeLogin {
    /// The sign-in link the CLI printed ("If the browser didn't open, visit: <url>"), once it has.
    pub fn url(&mut self) -> Option<&str> {
        while let Ok(line) = self.lines.try_recv() {
            if self.url.is_none() {
                self.url = line.split_whitespace().find(|w| w.starts_with("https://")).map(String::from);
            }
        }
        self.url.as_deref()
    }

    /// `Some(success)` once the process has exited.
    pub fn exited(&mut self) -> Option<bool> {
        self.p.0.try_wait().ok().flatten().map(|s| s.success())
    }

    pub fn cancel(self) {}
}

/// "pro" -> "Pro".
pub fn plan_name(plan: &str) -> String {
    let mut c = plan.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// `AiConn::test` for this provider.
pub(crate) fn test(cfg: &AiConfig, env: &ClaudeEnv) -> AiStatus {
    let a = claude_status(env);
    let status = AiStatus { ok: false, provider: Provider::ClaudeCode, model: cfg.model.clone(), local: false, error: None };
    if a.logged_in {
        let model = if is_default(&cfg.model) { "Claude" } else { cfg.model.as_str() };
        let plan = a.plan.map(|p| format!(" ({} plan)", plan_name(&p))).unwrap_or_default();
        AiStatus { ok: true, model: format!("{model}{plan}"), ..status }
    } else {
        AiStatus { error: Some(if a.installed { SIGN_IN } else { INSTALL }.into()), ..status }
    }
}
