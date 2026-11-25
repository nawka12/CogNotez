//! The Claude Code provider against a fake `claude` script (see fake.rs): no real CLI, no network, no real keyring.
use super::claude::*;
use super::fake::FakeClaude;
use super::*;
use crate::model::NoteInput;
use keyring_core::mock;
use serde_json::json;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const NOTE: &str = "SECRET-NOTE-TEXT about quarterly plans";

fn job_with(fake: &FakeClaude, provider_model: &str, req: impl FnOnce(&str) -> AiRequest) -> (AiJob, Store) {
    let store = Store::open_in_memory().unwrap();
    let secrets = Secrets::with_store(mock::Store::new().unwrap(), "mock");
    set_config(&store, serde_json::from_value(json!({"provider": "claude-code", "model": provider_model})).unwrap()).unwrap();
    let id = store.create(NoteInput { title: Some("t".into()), body: Some(NOTE.into()), tags: None }).unwrap().id;
    let mut job = prepare(&store, &secrets, req(&id)).unwrap();
    job.conn.claude = fake.env();
    (job, store)
}

fn chat(id: &str, input: &str) -> AiRequest {
    AiRequest { kind: TaskKind::Chat, note_id: Some(id.into()), text: NOTE.into(), input: Some(input.into()), research: false }
}

fn run(job: &AiJob) -> (Vec<String>, Result<AiDone, AiError>) {
    let mut chunks = vec![];
    let r = job.run(&mut |d| chunks.push(d.to_string()), &AtomicBool::new(false));
    (chunks, r)
}

#[test]
fn provider_serializes_as_claude_code_with_its_own_preset() {
    assert_eq!(serde_json::to_value(Provider::ClaudeCode).unwrap(), json!("claude-code"));
    assert_eq!(Provider::parse("claude-code").unwrap(), Provider::ClaudeCode);
    assert_eq!(Provider::ClaudeCode.preset(), None);
    let s = Store::open_in_memory().unwrap();
    let c = set_config(&s, AiConfigPatch { provider: Some(Provider::ClaudeCode), ..Default::default() }).unwrap();
    assert_eq!((c.context_tokens, c.model.as_str(), c.is_local()), (200_000, "", false));
    let back = set_config(&s, AiConfigPatch { provider: Some(Provider::Ollama), ..Default::default() }).unwrap();
    assert_eq!(back.context_tokens, 8192);
}

#[test]
fn streams_text_deltas_and_reports_model_and_limits() {
    let fake = FakeClaude::new();
    fake.reply("claude-haiku-5-5", &["Hel", "lo ", "there"]);
    let (job, _s) = job_with(&fake, "", |id| chat(id, "say hello"));
    let (chunks, r) = run(&job);
    assert_eq!(chunks, ["Hel", "lo ", "there"]);
    let done = r.unwrap();
    assert_eq!((done.text.as_str(), done.model.as_str()), ("Hello there", "claude-haiku-5-5"));
    let l = done.limits.unwrap();
    assert_eq!((l.status.as_deref(), l.resets_at), (Some("allowed"), Some(1795583400)));
    let names: Vec<_> = l.windows.iter().map(|w| (w.name.as_str(), w.utilization, w.resets_at, w.status.as_deref())).collect();
    assert_eq!(names, [("five_hour", Some(0.05), Some(1795583400), Some("allowed")), ("seven_day", Some(0.69), Some(1795827600), Some("allowed"))]);
}

#[test]
fn note_text_goes_through_stdin_never_argv_and_the_flags_keep_it_sandboxed() {
    let fake = FakeClaude::new();
    fake.reply("m", &["ok"]);
    let (job, _s) = job_with(&fake, "sonnet", |id| chat(id, "what are the plans?"));
    run(&job).1.unwrap();
    let args = fake.args();
    for flag in ["-p", "--safe-mode", "--disable-slash-commands", "--strict-mcp-config", "--no-session-persistence", "--include-partial-messages", "--verbose"] {
        assert!(args.iter().any(|a| a == flag), "missing {flag} in {args:?}");
    }
    assert!(!args.iter().any(|a| a == "--bare"));
    let pos = |f: &str| args.iter().position(|a| a == f).unwrap();
    assert_eq!(args[pos("--tools") + 1], "");
    assert_eq!(args[pos("--output-format") + 1], "stream-json");
    assert_eq!(args[pos("--model") + 1], "sonnet");
    assert!(args[pos("--system-prompt") + 1].contains("writing companion"));
    let argv = args.join(" ");
    assert!(!argv.contains("SECRET-NOTE-TEXT") && !argv.contains("what are the plans"), "argv: {argv}");
    let stdin = fake.read("stdin.txt");
    assert!(stdin.contains(NOTE) && stdin.contains("what are the plans?"), "stdin: {stdin}");
    assert!(!args[pos("--system-prompt") + 1].contains("SECRET"));
    // The folder it runs in is private and empty.
    assert_eq!(std::fs::read_dir(fake.dir.join("cwd")).unwrap().count(), 0);
    assert!(fake.read("cwd.txt").trim().ends_with("/cwd"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(fake.dir.join("cwd")).unwrap().permissions().mode() & 0o777, 0o700);
    }
}

#[test]
fn an_empty_model_leaves_out_model_and_history_is_a_labeled_transcript() {
    let fake = FakeClaude::new();
    fake.reply("m", &["ok"]);
    let (mut job, store) = job_with(&fake, "", |id| chat(id, "first"));
    let id = job.req.note_id.clone().unwrap();
    run(&job).1.map(|d| finish(&store, &job, &d).unwrap()).unwrap();
    assert!(!fake.args().iter().any(|a| a == "--model"));
    // The second question sees the first exchange.
    let secrets = Secrets::with_store(mock::Store::new().unwrap(), "mock");
    job = prepare(&store, &secrets, chat(&id, "second")).unwrap();
    job.conn.claude = fake.env();
    run(&job).1.unwrap();
    let stdin = fake.read("stdin.txt");
    let (a, b, c) = (stdin.find("Earlier messages").unwrap(), stdin.find("User: first").unwrap(), stdin.find("Current message from the user:\n\nsecond").unwrap());
    assert!(a < b && b < c && stdin.contains("Assistant: ok"), "stdin: {stdin}");
    assert!(stdin.find("<note>").unwrap() < a, "the note comes first");
}

#[test]
fn the_default_entry_leaves_out_model_like_an_empty_one() {
    let fake = FakeClaude::new();
    fake.reply("m", &["ok"]);
    let (job, _s) = job_with(&fake, "default", |id| chat(id, "hi"));
    run(&job).1.unwrap();
    assert!(!fake.args().iter().any(|a| a == "--model"), "{:?}", fake.args());
    let (job, _s) = job_with(&fake, "claude-opus-4-8", |id| chat(id, "hi"));
    run(&job).1.unwrap();
    assert!(fake.args().windows(2).any(|w| w == ["--model", "claude-opus-4-8"]));
    assert_eq!(job.conn.test().model, "claude-opus-4-8");
    assert!(is_default("") && is_default("default") && !is_default("opus"));
}

#[test]
fn models_come_from_the_cli_in_order_with_labels() {
    let fake = FakeClaude::new();
    fake.models(super::fake::sample_models());
    let cfg = serde_json::from_value(json!({"provider": "claude-code", "model": "", "baseUrl": "http://localhost:1", "contextTokens": 200000, "searxngUrl": ""})).unwrap();
    let conn = AiConn { cfg, key: None, claude: fake.env() };
    let list = conn.models().unwrap();
    let got: Vec<_> = list.iter().map(|m| (m.id.as_str(), m.label.as_deref(), m.description.as_deref())).collect();
    assert_eq!(got.len(), 5);
    assert_eq!(got[0], ("default", Some("Default (recommended)"), Some("Opus 5.5 · Best for everyday, complex tasks")));
    assert_eq!(got[2], ("claude-opus-4-8", Some("Opus 4.8"), Some("Previous Opus")));
    assert_eq!(got[3], ("claude-sonnet-4-6", Some("Sonnet 4.6"), None));
    assert_eq!(got.iter().map(|m| m.0).collect::<Vec<_>>(), ["default", "opus", "claude-opus-4-8", "claude-sonnet-4-6", "claude-fable-5-1"]);

    // One initialize request on stdin, sandboxed like a chat, never a prompt.
    let req: serde_json::Value = serde_json::from_str(fake.read("init-stdin.txt").trim()).unwrap();
    assert_eq!((req["type"].as_str(), req["request"]["subtype"].as_str()), (Some("control_request"), Some("initialize")));
    assert!(req["request_id"].as_str().is_some_and(|s| !s.is_empty()));
    let args = fake.args();
    for flag in ["-p", "--input-format", "--verbose", "--safe-mode", "--disable-slash-commands", "--strict-mcp-config", "--no-session-persistence"] {
        assert!(args.iter().any(|a| a == flag), "missing {flag} in {args:?}");
    }
    let pos = |f: &str| args.iter().position(|a| a == f).unwrap();
    assert_eq!((args[pos("--input-format") + 1].as_str(), args[pos("--output-format") + 1].as_str(), args[pos("--tools") + 1].as_str()), ("stream-json", "stream-json", ""));
    assert!(!args.iter().any(|a| a == "--model" || a == "--system-prompt"));
    assert!(fake.read("env.txt").lines().any(|l| l == "CLAUDE_CODE_ENTRYPOINT=cognotez"));
    assert!(fake.read("cwd.txt").trim().ends_with("cwd"));
    // The CLI stays up after answering: it is killed, not waited for.
    let pid = fake.read("pid.txt").trim().to_string();
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists(), "process {pid} is still running");
}

#[test]
fn model_list_is_lenient_and_reports_failures_as_sentences() {
    let fake = FakeClaude::new();
    let env = fake.env();
    // Only `value` is needed; entries without one are skipped.
    fake.models(json!([{"value": "a"}, {"displayName": "no value"}, {"value": "b", "displayName": " ", "description": ""}, 7]));
    let list = models(&env).unwrap();
    assert_eq!(list, [AiModel::new("a"), AiModel::new("b")]);
    // No models at all.
    fake.models(json!([]));
    assert_eq!(models(&env).unwrap_err().to_string(), "Claude Code didn't list any models.");
    // An error response.
    fake.set("models.jsonl", "{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"request_id\":\"@ID@\",\"error\":\"Not logged in · Please run /login\"}}\n");
    assert_eq!(models(&env).unwrap_err().to_string(), "You're not signed in to Claude. Sign in from Settings.");
    fake.set("models.jsonl", "{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"request_id\":\"@ID@\",\"error\":\"boom\"}}\n");
    assert_eq!(models(&env).unwrap_err().to_string(), "Claude Code reported an error: boom");
    // A response to another request is ignored; then the CLI exits without answering.
    fake.set("models.jsonl", "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"other\",\"response\":{\"models\":[{\"value\":\"x\"}]}}}\n");
    let t = Instant::now();
    let e = models_within(&env, Duration::from_millis(400)).unwrap_err();
    assert_eq!(e.to_string(), "Claude Code didn't answer in time.");
    assert!(t.elapsed() < Duration::from_secs(5));
    // The CLI exits with nothing to say.
    std::fs::remove_file(fake.dir.join("models.jsonl")).unwrap();
    assert_eq!(models(&env).unwrap_err().to_string(), "Claude Code stopped without a reply.");
    // A silent CLI times out.
    fake.set("hang", "");
    assert_eq!(models_within(&env, Duration::from_millis(300)).unwrap_err().to_string(), "Claude Code didn't answer in time.");
    // Not installed.
    let gone = ClaudeEnv { bin: Some("/nonexistent/claude".into()), dir: fake.dir.join("cwd") };
    assert_eq!(models(&gone).unwrap_err().to_string(), "Claude Code isn't installed. Install it, then sign in from Settings.");
}

#[test]
fn edits_send_only_the_user_prompt_on_stdin() {
    let fake = FakeClaude::new();
    fake.reply("m", &["fixed"]);
    let (job, _s) = job_with(&fake, "", |id| AiRequest { kind: TaskKind::Fix, note_id: Some(id.into()), text: "teh cat".into(), input: None, research: false });
    run(&job).1.unwrap();
    assert_eq!(fake.read("stdin.txt").trim(), "<text>\nteh cat\n</text>");
    let args = fake.args();
    assert!(args[args.iter().position(|a| a == "--system-prompt").unwrap() + 1].contains("Fix spelling"));
}

#[test]
fn child_env_names_cognotez_and_drops_inherited_claude_code_session_vars() {
    // The scrub applied to every claude process, on a Command that has the variables set (not the test process).
    let fake = FakeClaude::new();
    let mut c = Command::new(fake.bin());
    c.args(["x"]).current_dir(&fake.dir).stdin(Stdio::null()).stdout(Stdio::null());
    for k in ["CLAUDECODE", "CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_EXECPATH", "CLAUDE_EFFORT", "ELECTRON_RUN_AS_NODE", "ANTHROPIC_API_KEY"] {
        c.env(k, "leaked");
    }
    c.env("CLAUDE_CODE_ENTRYPOINT", "cli").env("CLAUDE_CONFIG_DIR", "/keep/me");
    scrub_env(&mut c);
    c.status().unwrap();
    let env = fake.read("env.txt");
    assert!(env.lines().any(|l| l == "CLAUDE_CODE_ENTRYPOINT=cognotez"), "{env}");
    assert!(env.lines().any(|l| l == "CLAUDE_CONFIG_DIR=/keep/me"));
    for k in ["CLAUDECODE", "CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_EXECPATH", "CLAUDE_EFFORT", "ELECTRON_RUN_AS_NODE", "ANTHROPIC_API_KEY"] {
        assert!(!env.lines().any(|l| l.starts_with(&format!("{k}="))), "{k} leaked: {env}");
    }
    // And a real run, auth status and login carry the entrypoint too.
    fake.reply("m", &["ok"]).status(r#"{"loggedIn":true}"#);
    let env = fake.env();
    let (job, _s) = job_with(&fake, "", |id| chat(id, "hi"));
    run(&job).1.unwrap();
    assert!(fake.read("env.txt").lines().any(|l| l == "CLAUDE_CODE_ENTRYPOINT=cognotez"));
    claude_status(&env);
    assert!(fake.read("auth-env.txt").lines().any(|l| l == "CLAUDE_CODE_ENTRYPOINT=cognotez"));
    let mut login = claude_login(&env).unwrap();
    let _ = login.url();
    let t = Instant::now();
    while !fake.read("auth-env.txt").contains("cognotez") && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(fake.read("auth-env.txt").lines().any(|l| l == "CLAUDE_CODE_ENTRYPOINT=cognotez"));
}

#[test]
fn cancel_kills_the_process() {
    let fake = FakeClaude::new();
    fake.reply("m", &["partial"]).set("hang", "");
    // The script prints everything then hangs; drop the result line so the run keeps waiting.
    let lines: Vec<String> = fake.read("run.jsonl").lines().filter(|l| !l.contains("\"result\"")).map(String::from).collect();
    fake.set("run.jsonl", &(lines.join("\n") + "\n"));
    let (job, _s) = job_with(&fake, "", |id| chat(id, "hi"));
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let fake_dir = fake.dir.clone();
    let canceller = std::thread::spawn(move || {
        let pid_file = fake_dir.join("pid.txt");
        let t = Instant::now();
        while std::fs::read_to_string(&pid_file).map_or(true, |s| s.trim().is_empty()) && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(200));
        flag.store(true, SeqCst);
    });
    let started = Instant::now();
    let r = job.run(&mut |_| {}, &cancel);
    canceller.join().unwrap();
    assert_eq!(r, Err(AiError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(10), "it did not wait for the sleep");
    let pid = fake.read("pid.txt").trim().to_string();
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists(), "process {pid} is still running");
}

#[test]
fn a_silent_cli_times_out() {
    let fake = FakeClaude::new();
    fake.set("hang", "");
    let (mut job, _s) = job_with(&fake, "", |id| chat(id, "hi"));
    job.timeouts = Timeouts { first_byte: Duration::from_millis(300), idle: Duration::from_millis(300) };
    let e = job.run(&mut |_| {}, &AtomicBool::new(false)).unwrap_err();
    assert!(e.to_string().starts_with("Claude Code didn't respond"), "{e}");
}

fn result_line(is_error: bool, text: &str) -> String {
    json!({"type": "result", "subtype": if is_error { "error_during_execution" } else { "success" }, "is_error": is_error, "result": text}).to_string() + "\n"
}

#[test]
fn error_results_become_sentences() {
    let fake = FakeClaude::new();
    let (job, _s) = job_with(&fake, "", |id| chat(id, "hi"));
    let msg = |out: &str, code: &str| {
        fake.set("run.jsonl", out).set("run.code", code);
        run(&job).1.unwrap_err().to_string()
    };
    assert_eq!(msg(&result_line(true, "Not logged in · Please run /login"), "1"), "You're not signed in to Claude. Sign in from Settings.");
    assert_eq!(msg(&result_line(true, "Something\n  odd   happened"), "1"), "Claude Code reported an error: Something odd happened");
    assert_eq!(msg("", "1"), "Claude Code stopped without a reply.");
    let long = msg(&result_line(true, &"x".repeat(1000)), "1");
    assert!(long.len() < 400, "{}", long.len());
    // Stderr when the CLI printed nothing parseable.
    fake.set("run.jsonl", "garbage\n").set("run.code", "2");
    let (_, r) = run(&job);
    assert_eq!(r.unwrap_err().to_string(), "Claude Code stopped without a reply.");
    // An empty reply is refused like any provider's.
    assert_eq!(msg(&result_line(false, ""), "0"), "The model returned an empty reply.");
}

#[test]
fn a_closed_window_says_when_it_resets() {
    let fake = FakeClaude::new();
    let (job, _s) = job_with(&fake, "", |id| chat(id, "hi"));
    let limit = json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "resetsAt": 1795583400, "unifiedWindows": {
        "five_hour": {"utilization": 1.0, "resetsAt": 1795583400, "status": "rejected"}, "seven_day": {"utilization": 0.3, "status": "allowed"}}}});
    fake.set("run.jsonl", &format!("{limit}\n{}", result_line(true, "5-hour limit reached ∙ resets 3pm"))).set("run.code", "1");
    let e = run(&job).1.unwrap_err().to_string();
    assert!(e.starts_with("Your Claude 5-hour limit is reached. It resets at "), "{e}");
    assert!(e.contains(&reset_time(1795583400)), "{e}");
    // Without the event, the message alone is enough to say so.
    fake.set("run.jsonl", &result_line(true, "Claude AI usage limit reached"));
    assert_eq!(run(&job).1.unwrap_err().to_string(), "Your Claude usage limit is reached. Try again later.");
}

#[test]
fn limits_parse_leniently() {
    let p = |v: Value| Limits::parse(&v);
    assert_eq!(p(json!({"type": "rate_limit_event"})), None);
    assert_eq!(p(json!({"rate_limit_info": {}})), Some(Limits::default()));
    let l = p(json!({"rate_limit_info": {"status": "allowed_warning", "rateLimitType": "seven_day", "resetsAt": 5, "utilization": 0.9}})).unwrap();
    assert_eq!(l.windows, [LimitWindow { name: "seven_day".into(), utilization: Some(0.9), resets_at: Some(5), status: Some("allowed_warning".into()) }]);
    assert!(l.windows[0].warns());
    let l = p(json!({"rate_limit_info": {"unifiedWindows": {"five_hour": {"utilization": "bad"}}}})).unwrap();
    assert_eq!((l.windows[0].utilization, l.windows[0].warns()), (None, false));
}

#[test]
fn a_missing_binary_says_to_install_it() {
    let env = ClaudeEnv { bin: Some("/nonexistent/claude".into()), dir: std::env::temp_dir().join("cognotez-no-claude") };
    let fake = FakeClaude::new();
    let (mut job, _s) = job_with(&fake, "", |id| chat(id, "hi"));
    job.conn.claude = env.clone();
    assert_eq!(run(&job).1.unwrap_err().to_string(), "Claude Code isn't installed. Install it, then sign in from Settings.");
    assert_eq!(claude_status(&env), ClaudeAuth::default());
    assert!(claude_login(&env).is_err() && claude_logout(&env).is_err());
    let conn = AiConn { cfg: job.conn.cfg.clone(), key: None, claude: env };
    let s = conn.test();
    assert_eq!((s.ok, s.error.as_deref()), (false, Some("Claude Code isn't installed. Install it, then sign in from Settings.")));
}

#[test]
fn auth_status_logged_in_and_out() {
    let fake = FakeClaude::new();
    fake.status(r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty","email":"me@example.com","subscriptionType":"pro","planTier":"pro"}"#);
    let a = claude_status(&fake.env());
    assert_eq!(a, ClaudeAuth { installed: true, logged_in: true, email: Some("me@example.com".into()), plan: Some("pro".into()) });
    assert_eq!(fake.read("auth-args.bin"), "auth\0status\0--json\0");
    // Signed out: the CLI exits 1 and still prints JSON.
    fake.status(r#"{"loggedIn":false,"authMethod":"none"}"#).set("status.code", "1");
    assert_eq!(claude_status(&fake.env()), ClaudeAuth { installed: true, ..Default::default() });
    // Unparseable output is "installed, not signed in".
    fake.status("boom").set("status.code", "0");
    assert_eq!(claude_status(&fake.env()), ClaudeAuth { installed: true, ..Default::default() });
    assert_eq!(plan_name("max"), "Max");
}

#[test]
fn test_connection_reports_the_plan_or_that_you_are_signed_out() {
    let fake = FakeClaude::new();
    fake.status(r#"{"loggedIn":true,"subscriptionType":"max"}"#);
    let (mut job, _s) = job_with(&fake, "sonnet", |id| chat(id, "hi"));
    job.conn.claude = fake.env();
    let s = job.conn.test();
    assert_eq!((s.ok, s.local, s.model.as_str(), s.error), (true, false, "sonnet (Max plan)", None));
    fake.status(r#"{"loggedIn":false}"#);
    let s = job.conn.test();
    assert_eq!((s.ok, s.error.as_deref()), (false, Some("You're not signed in to Claude. Sign in from Settings.")));
}

#[test]
fn login_exposes_the_fallback_url_and_can_be_cancelled_and_logout_works() {
    let fake = FakeClaude::new();
    fake.set("login.txt", "Opening browser to sign in…\nIf the browser didn't open, visit:\nhttps://claude.ai/oauth/authorize?abc\n");
    let mut login = claude_login(&fake.env()).unwrap();
    let t = Instant::now();
    let url = loop {
        if let Some(u) = login.url() {
            break u.to_string();
        }
        assert!(t.elapsed() < Duration::from_secs(5), "no url");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(url, "https://claude.ai/oauth/authorize?abc");
    assert_eq!(login.exited(), None, "still waiting for the browser");
    assert_eq!(fake.read("auth-args.bin"), "auth\0login\0--claudeai\0");
    login.cancel();
    claude_logout(&fake.env()).unwrap();
    fake.set("logout-fails", "");
    assert!(claude_logout(&fake.env()).unwrap_err().to_string().contains("logout failed"));
}

/// Runs one chat with `effort` saved in the config and returns the CLI's argv.
fn args_with_effort(fake: &FakeClaude, effort: &str) -> Vec<String> {
    let store = Store::open_in_memory().unwrap();
    let secrets = Secrets::with_store(mock::Store::new().unwrap(), "mock");
    set_config(&store, serde_json::from_value(json!({"provider": "claude-code", "model": "opus", "effort": effort})).unwrap()).unwrap();
    let id = store.create(NoteInput { title: Some("t".into()), body: Some(NOTE.into()), tags: None }).unwrap().id;
    let mut job = prepare(&store, &secrets, chat(&id, "hi")).unwrap();
    job.conn.claude = fake.env();
    run(&job).1.unwrap();
    fake.args()
}

#[test]
fn effort_is_passed_to_the_cli_only_when_set() {
    let fake = FakeClaude::new();
    fake.reply("m", &["ok"]);
    let args = args_with_effort(&fake, "high");
    assert!(args.windows(2).any(|w| w == ["--effort", "high"]), "{args:?}");
    let args = args_with_effort(&fake, "");
    assert!(!args.iter().any(|a| a == "--effort"), "{args:?}");
}

#[test]
fn effort_is_validated_and_defaults_to_empty() {
    let s = Store::open_in_memory().unwrap();
    assert_eq!(get_config(&s).unwrap().effort, "");
    for bad in ["ultra", "High", "1"] {
        let r = set_config(&s, AiConfigPatch { effort: Some(bad.into()), ..Default::default() });
        assert!(r.is_err(), "{bad:?} should be rejected");
    }
    assert_eq!(set_config(&s, AiConfigPatch { effort: Some(" max ".into()), ..Default::default() }).unwrap().effort, "max");
    assert_eq!(set_config(&s, AiConfigPatch { effort: Some("xhigh".into()), ..Default::default() }).unwrap().effort, "xhigh");
    assert_eq!(set_config(&s, AiConfigPatch { effort: Some(String::new()), ..Default::default() }).unwrap().effort, "");
}

#[test]
fn model_effort_fields_are_parsed_and_limit_the_levels() {
    let fake = FakeClaude::new();
    fake.models(super::fake::sample_models());
    let list = models(&fake.env()).unwrap();
    assert_eq!(list[0].effort_levels(), ["low", "medium", "high", "xhigh", "max"]);
    assert_eq!(list[1].supports_effort, Some(true));
    assert_eq!(list[1].effort_levels(), ["low", "high"]);
    assert_eq!(list[2].supports_effort, None);
    assert!(list[2].effort_levels().is_empty());
}
