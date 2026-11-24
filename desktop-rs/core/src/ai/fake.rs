//! A fake model server for tests, ported from desktop-v5/tests/fixtures/fake-ai-server.mjs: OpenAI-style /v1, Ollama
//! /api, SearXNG /search and a few web pages in one process, on 127.0.0.1 only (std sockets, no real network).
//!
//! Triggers (found anywhere in the user's question, i.e. the last user message minus any `<search_results>` block):
//! "SLOW" streams ticks for a long time (to test cancel); "401" answers HTTP 401. Ollama model "missing" answers 404.
//! Replies: edit tasks (system says "Return only the resulting text"): the `<text>` with its first word uppercased and
//! " (edited)" (`continue` answers " ...and then it kept going."); tags: ["fake","test"]; anything else: "Echo: <question>"
//! plus " [N sources]" when search results were in the prompt. Streams 5 chunks, 50 ms apart.
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default, Clone)]
pub struct State {
    pub count: usize,
    pub last_auth: Option<String>,
    pub last_body: Option<Value>,
    /// `{ model, num_ctx, temperature }` of the last Ollama chat.
    pub last_ollama: Option<Value>,
}

pub struct Fake {
    pub port: u16,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port)); // wakes the accept loop
    }
}

/// A loopback port that was just free and has no listener: connecting is refused.
pub fn dead_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

struct Req {
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_request(s: &mut TcpStream) -> Option<Req> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        let n = s.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, target) = (first.next()?.to_string(), first.next()?.to_string());
    let headers: HashMap<String, String> = lines
        .filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string())))
        .collect();
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let n = s.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    let (path, query) = target.split_once('?').map_or((target.clone(), String::new()), |(p, q)| (p.into(), q.into()));
    Some(Req { method, path, query, headers, body })
}

fn respond(s: &mut TcpStream, status: u16, ctype: &str, extra: &[(&str, String)], body: &[u8]) {
    let mut head = format!("HTTP/1.1 {status} X\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n", body.len());
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    let _ = s.write_all(format!("{head}\r\n").as_bytes());
    let _ = s.write_all(body);
}

fn json_response(s: &mut TcpStream, status: u16, v: Value) {
    respond(s, status, "application/json", &[], v.to_string().as_bytes());
}

/// The user's own words: the text after `</search_results>` when research results were prepended.
fn question_of(last: &str) -> String {
    match last.rsplit_once("</search_results>") {
        Some((_, q)) => q.trim().to_string(),
        None => last.to_string(),
    }
}

fn reply_for(messages: &[Value]) -> String {
    let content = |role: &str, rev: bool| {
        let mut it: Box<dyn Iterator<Item = &Value>> = if rev { Box::new(messages.iter().rev()) } else { Box::new(messages.iter()) };
        it.find(|m| m["role"] == role).and_then(|m| m["content"].as_str()).unwrap_or("").to_string()
    };
    let (system, last) = (content("system", false), content("user", true));
    if system.contains("Return only the resulting text") {
        if system.contains("Continue the text naturally") {
            return " ...and then it kept going.".into();
        }
        let text = last
            .split_once("<text>\n")
            .and_then(|(_, r)| r.rsplit_once("\n</text>"))
            .map_or(last.as_str(), |(t, _)| t);
        let ws = text.len() - text.trim_start().len();
        let word_end = text[ws..].find(char::is_whitespace).map_or(text.len(), |i| ws + i);
        return format!("{}{}{} (edited)", &text[..ws], text[ws..word_end].to_uppercase(), &text[word_end..]);
    }
    if system.contains("JSON array") {
        return r#"["fake","test"]"#.into();
    }
    let sources = Regex::new(r"(?m)^\[[0-9]+\] ").unwrap().find_iter(&last).count();
    let mut out = format!("Echo: {}", question_of(&last));
    if last.contains("<search_results>") {
        out.push_str(&format!(" [{sources} sources]"));
    }
    out
}

fn chunks_of(text: &str, n: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let size = chars.len().div_ceil(n).max(1);
    chars.chunks(size).map(|c| c.iter().collect()).collect()
}

fn stream(s: &mut TcpStream, sse: bool, parts: &[String], slow: bool) {
    let ctype = if sse { "text/event-stream" } else { "application/x-ndjson" };
    if s.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: {ctype}\r\nconnection: close\r\n\r\n").as_bytes()).is_err() {
        return;
    }
    let mut write = |content: &str| -> bool {
        let line = if sse && content.is_empty() {
            format!("data: {}\n\n", json!({"choices": [{"delta": {"role": "assistant"}}]}))
        } else if sse {
            format!("data: {}\n\n", json!({"choices": [{"delta": {"content": content}}]}))
        } else {
            format!("{}\n", json!({"message": {"role": "assistant", "content": content}, "done": false}))
        };
        s.write_all(line.as_bytes()).is_ok()
    };
    if sse && !write("") {
        return;
    }
    if slow {
        for i in 0..300 {
            if !write(&format!("tick{i} ")) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    } else {
        for p in parts {
            if !write(p) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let end = if sse { "data: [DONE]\n\n".to_string() } else { format!("{}\n", json!({"message": {"role": "assistant", "content": ""}, "done": true})) };
    let _ = s.write_all(end.as_bytes());
}

fn handle(mut s: TcpStream, state: &Mutex<State>, port: u16, public_host: &Option<String>) {
    let Some(req) = read_request(&mut s) else { return };
    state.lock().unwrap().count += 1;
    let auth = req.headers.get("authorization").cloned();
    let path = req.path.as_str();
    match (req.method.as_str(), path) {
        (_, "/__state") => json_response(&mut s, 200, json!({"count": state.lock().unwrap().count})),
        ("GET", "/v1/models") => {
            state.lock().unwrap().last_auth = auth;
            json_response(&mut s, 200, json!({"data": [{"id": "fake-large"}, {"id": "fake"}]}));
        }
        ("GET", "/api/tags") => {
            state.lock().unwrap().last_auth = auth;
            json_response(&mut s, 200, json!({"models": [{"name": "fake-small:latest"}, {"name": "fake:latest"}]}));
        }
        (_, "/search") => {
            let origin = format!("http://{}:{port}", public_host.as_deref().unwrap_or("127.0.0.1"));
            json_response(
                &mut s,
                200,
                json!({"query": req.query, "results": [
                    {"title": "Fake result one", "url": format!("{origin}/page/1"), "content": "Snippet one."},
                    {"title": "Fake result two", "url": format!("{origin}/page/2"), "content": "Snippet two."}]}),
            );
        }
        (_, "/page/redirect") => respond(&mut s, 302, "text/plain", &[("location", "http://169.254.169.254/latest/meta-data/".into())], b""),
        (_, "/page/json") => json_response(&mut s, 200, json!({"not": "text"})),
        (_, p) if p.starts_with("/page/") => {
            let name = &p[6..];
            let html = format!(
                "<html><head><style>p{{}}</style><script>alert(1)</script></head><body><h1>Page {name}</h1><p>Fake &amp; useful text.</p></body></html>"
            );
            respond(&mut s, 200, "text/html; charset=utf-8", &[], html.as_bytes());
        }
        (_, "/loop") => respond(&mut s, 302, "text/plain", &[("location", "/loop".into())], b""),
        (_, "/big") => respond(&mut s, 200, "text/plain", &[], "x".repeat(1_000_000).as_bytes()),
        (_, "/hop" | "/hop2") => respond(&mut s, 302, "text/plain", &[("location", format!("http://other.test:{port}/page/ok"))], b""),
        (_, "/hop6") => respond(&mut s, 302, "text/plain", &[("location", format!("http://[::ffff:127.0.0.1]:{port}/page/ok"))], b""),
        ("POST", "/api/chat" | "/v1/chat/completions") => {
            let ollama = path == "/api/chat";
            let body: Value = serde_json::from_slice(&req.body).unwrap_or(json!({}));
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let last = messages.iter().rev().find(|m| m["role"] == "user").and_then(|m| m["content"].as_str()).unwrap_or("");
            let question = question_of(last);
            {
                let mut st = state.lock().unwrap();
                st.last_auth = auth;
                if ollama {
                    st.last_ollama = Some(json!({"model": body["model"], "num_ctx": body["options"]["num_ctx"], "temperature": body["options"]["temperature"]}));
                }
                st.last_body = Some(body.clone());
            }
            if question.contains("401") {
                return json_response(&mut s, 401, json!({"error": {"message": "Invalid API key"}}));
            }
            if ollama && body["model"] == "missing" {
                return json_response(&mut s, 404, json!({"error": "model 'missing' not found"}));
            }
            stream(&mut s, !ollama, &chunks_of(&reply_for(&messages), 5), question.contains("SLOW"));
        }
        _ => json_response(&mut s, 404, json!({"error": "not found"})),
    }
}

impl Fake {
    pub fn start() -> Fake {
        Fake::start_as(None)
    }

    /// `/search` then answers with result URLs on `public_host` (tests point it at 127.0.0.1 through their resolver).
    pub fn start_as(public_host: Option<&str>) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (state, stop) = (Arc::new(Mutex::new(State::default())), Arc::new(AtomicBool::new(false)));
        let (st, sp, host) = (state.clone(), stop.clone(), public_host.map(String::from));
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                if sp.load(SeqCst) {
                    return;
                }
                let Ok(conn) = conn else { continue };
                let (st, host) = (st.clone(), host.clone());
                std::thread::spawn(move || handle(conn, &st, port, &host));
            }
        });
        Fake { port, state, stop }
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }
}

/// A server that stalls: `/silent...` never answers; anything else sends one SSE event and then nothing.
pub fn stalling_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut s) = conn else { continue };
            std::thread::spawn(move || {
                let Some(req) = read_request(&mut s) else { return };
                if !req.path.starts_with("/silent") {
                    let ev = format!("data: {}\n\n", json!({"choices": [{"delta": {"content": "one"}}]}));
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n{ev}").as_bytes());
                }
                std::thread::sleep(Duration::from_secs(120)); // holds the connection open
            });
        }
    });
    port
}
