//! Ported from desktop-v5/tests/{ai-client,ai-research,ai-service}.test.ts (prompts have their tests in prompts.rs).
//! Only 127.0.0.1 servers (see fake.rs) and the mock keyring: no real network, no real credential store.
use super::client::*;
use super::fake::*;
use super::prompts::{ChatMessage, Role};
use super::research::*;
use super::*;
use crate::bulk::put_settings;
use crate::model::NoteInput;
use keyring_core::mock;
use serde_json::json;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

// ---- client: stream parsing -------------------------------------------------------------------

fn delta(s: &str) -> Option<Parsed> {
    Some(Parsed { delta: Some(s.into()), done: false })
}
const DONE: Option<Parsed> = Some(Parsed { delta: None, done: true });

#[test]
fn sse_deltas_done_comments_and_junk() {
    assert_eq!(parse_sse_line(r#"data: {"choices":[{"delta":{"content":"Hi"}}]}"#), Ok(delta("Hi")));
    assert_eq!(parse_sse_line(r#"data:{"choices":[{"delta":{"content":"x"}}]}"#), Ok(delta("x")));
    assert_eq!(parse_sse_line("data: [DONE]"), Ok(DONE));
    assert_eq!(parse_sse_line(r#"data: {"choices":[{"delta":{"role":"assistant"}}]}"#), Ok(None));
    assert_eq!(parse_sse_line(": OPENROUTER PROCESSING"), Ok(None));
    assert_eq!(parse_sse_line(""), Ok(None));
    assert_eq!(parse_sse_line("data: {broken"), Ok(None));
    let e = parse_sse_line(r#"data: {"error":{"message":"boom"}}"#).unwrap_err();
    assert_eq!(e.to_string(), "The provider reported an error: boom");
    assert!(parse_sse_line(r#"data: {"error":"plain"}"#).unwrap_err().to_string().ends_with("plain"));
    assert!(parse_sse_line(r#"data: {"error":{}}"#).unwrap_err().to_string().ends_with("unknown error"));
    assert_eq!(parse_sse_line(r#"data: {"error":null,"choices":[{"delta":{"content":"ok"}}]}"#), Ok(delta("ok")));
}

#[test]
fn ndjson_content_done_errors() {
    assert_eq!(parse_ndjson_line(r#"{"message":{"content":"Hi"},"done":false}"#), Ok(delta("Hi")));
    assert_eq!(parse_ndjson_line(r#"{"message":{"content":""},"done":true}"#), Ok(DONE));
    assert_eq!(
        parse_ndjson_line(r#"{"message":{"content":"last"},"done":true}"#),
        Ok(Some(Parsed { delta: Some("last".into()), done: true }))
    );
    assert_eq!(parse_ndjson_line("   "), Ok(None));
    assert!(parse_ndjson_line(r#"{"error":"out of memory"}"#).unwrap_err().to_string().contains("out of memory"));
}

#[test]
fn error_text_is_capped_at_300_units() {
    let line = format!(r#"data: {{"error":"{}"}}"#, "e".repeat(1000));
    assert_eq!(parse_sse_line(&line).unwrap_err().to_string().len(), 300);
}

#[test]
fn line_buffer_handles_split_chunks_and_several_events_per_chunk() {
    let mut b = LineBuffer::default();
    let mut lines = b.push("data: {\"a\":1}\n\ndata: {\"b\"");
    lines.extend(b.push(":2}\r\n\r\nda"));
    lines.extend(b.push("ta: [DONE]\n\n"));
    assert_eq!(lines, ["data: {\"a\":1}", "", "data: {\"b\":2}", "", "data: [DONE]", ""]);
    assert!(LineBuffer::default().push("no newline").is_empty());
    let mut b = LineBuffer::default();
    b.push("tail");
    assert_eq!(b.flush(), ["tail"]);
    assert!(b.flush().is_empty());
}

// ---- client: against a real HTTP server ------------------------------------------------------

fn cfg(f: &Fake) -> AiConfig {
    AiConfig {
        provider: Provider::Custom,
        base_url: format!("http://127.0.0.1:{}/v1", f.port),
        model: "fake".into(),
        context_tokens: 4096,
        searxng_url: String::new(),
        effort: String::new(),
    }
}
fn ollama(f: &Fake) -> AiConfig {
    AiConfig { provider: Provider::Ollama, base_url: format!("http://127.0.0.1:{}", f.port), ..cfg(f) }
}
fn msgs(text: &str) -> Vec<ChatMessage> {
    vec![ChatMessage { role: Role::System, content: "sys".into() }, ChatMessage { role: Role::User, content: text.into() }]
}
fn collect(c: &AiConfig, text: &str, key: Option<&str>) -> Result<Vec<String>, AiError> {
    let mut out = Vec::new();
    stream_chat(c, key, &msgs(text), 0.5, &AtomicBool::new(false), Timeouts::default(), &mut |d| out.push(d.to_string()))?;
    Ok(out)
}
fn msg_of(e: AiError) -> String {
    e.to_string()
}

#[test]
fn streams_openai_style_sse_in_several_chunks_and_sends_the_key_as_a_bearer_token() {
    let f = Fake::start();
    let chunks = collect(&cfg(&f), "hello there", Some("sk-test")).unwrap();
    assert!(chunks.len() >= 4);
    assert_eq!(chunks.concat(), "Echo: hello there");
    assert_eq!(f.state().last_auth.as_deref(), Some("Bearer sk-test"));
    collect(&cfg(&f), "no key", None).unwrap();
    assert_eq!(f.state().last_auth, None);
}

#[test]
fn streams_ollama_ndjson_and_sends_num_ctx() {
    let f = Fake::start();
    let c = AiConfig { context_tokens: 16384, ..ollama(&f) };
    assert_eq!(collect(&c, "hola", None).unwrap().concat(), "Echo: hola");
    let seen = f.state().last_ollama.unwrap();
    assert_eq!((seen["model"].as_str(), seen["num_ctx"].as_i64(), seen["temperature"].as_f64()), (Some("fake"), Some(16384), Some(0.5)));
}

#[test]
fn an_empty_model_is_left_out_of_the_request() {
    let f = Fake::start();
    collect(&AiConfig { model: String::new(), ..cfg(&f) }, "x", None).unwrap();
    assert!(f.state().last_body.unwrap().get("model").is_none());
}

#[test]
fn ignores_a_trailing_v1_or_api_on_an_ollama_address() {
    let f = Fake::start();
    for tail in ["/v1", "/api"] {
        let c = AiConfig { base_url: format!("http://127.0.0.1:{}{tail}", f.port), ..ollama(&f) };
        assert_eq!(collect(&c, "x", None).unwrap().concat(), "Echo: x");
    }
}

#[test]
fn maps_http_401_to_a_human_message_and_never_echoes_the_key() {
    let f = Fake::start();
    let e = collect(&cfg(&f), "please 401", Some("sk-leaky")).unwrap_err();
    assert_eq!(e, AiError::Msg("The provider rejected the API key.".into()));
    assert!(!format!("{e} {e:?}").contains("sk-leaky"));
}

#[test]
fn http_errors_have_their_own_sentences() {
    let c = cfg(&Fake::start());
    let oll = AiConfig { provider: Provider::Ollama, model: "llama3".into(), ..c.clone() };
    let h = |s, body: &str, cfg: &AiConfig| msg_of(http_error_for_test(s, body, cfg));
    assert_eq!(h(403, "", &c), "The provider rejected the API key.");
    assert_eq!(h(402, "", &c), "The provider says the account has no credit left.");
    assert_eq!(h(429, "", &c), "The provider is rate-limiting requests. Try again in a moment.");
    assert_eq!(h(404, r#"{"error":"model 'llama3' not found"}"#, &oll), "Model 'llama3' isn't installed.");
    assert_eq!(h(404, r#"{"error":"nope"}"#, &c), "The provider doesn't know that address or model (404). nope");
    assert_eq!(h(500, r#"{"error":{"message":"  two\n lines "}}"#, &c), "The provider returned an error (500). two lines");
    assert_eq!(h(502, r#"{"message":"bad gateway"}"#, &c), "The provider returned an error (502). bad gateway");
    assert_eq!(h(500, "<html>oops</html>", &c), "The provider returned an error (500). <html>oops</html>");
    assert_eq!(h(500, "", &c), "The provider returned an error (500).");
    assert_eq!(h(500, &"x".repeat(5000), &c).len(), "The provider returned an error (500). ".len() + 200);
}

#[test]
fn maps_an_unknown_ollama_model_to_isnt_installed() {
    let f = Fake::start();
    let c = AiConfig { model: "missing".into(), ..ollama(&f) };
    assert_eq!(msg_of(collect(&c, "x", None).unwrap_err()), "Model 'missing' isn't installed.");
}

#[test]
fn reports_an_unreachable_host_in_plain_words_without_the_key() {
    let at = format!("http://127.0.0.1:{}", dead_port());
    let c = AiConfig { base_url: at.clone(), ..ollama(&Fake::start()) };
    let e = collect(&c, "x", Some("sk-leaky")).unwrap_err();
    assert_eq!(e.to_string(), format!("Can't reach Ollama at {at}. Is it running?"));
    assert!(!format!("{e:?}").contains("sk-leaky"));
    // A remote address gets the other hint. (Not dialed: no network in tests.)
    let remote = AiConfig { provider: Provider::Openrouter, base_url: "https://openrouter.ai/api/v1".into(), ..c };
    assert_eq!(
        unreachable(&remote).to_string(),
        "Can't reach OpenRouter at https://openrouter.ai/api/v1. Check the address and your connection."
    );
}

#[test]
fn a_key_that_cannot_be_a_header_is_refused_without_echoing_it() {
    let f = Fake::start();
    let e = collect(&cfg(&f), "x", Some("bad\nkey-secret")).unwrap_err();
    assert_eq!(e.to_string(), "The API key contains characters that can't be sent.");
    assert_eq!(f.state().count, 0);
}

#[test]
fn stops_on_cancel_and_reports_cancelled() {
    let f = Fake::start();
    let cancel = AtomicBool::new(false);
    let mut got = Vec::new();
    let r = stream_chat(&cfg(&f), None, &msgs("SLOW"), 0.5, &cancel, Timeouts::default(), &mut |d| {
        got.push(d.to_string());
        if got.len() == 2 {
            cancel.store(true, SeqCst);
        }
    });
    assert_eq!(r, Err(AiError::Cancelled));
    assert_eq!(got.len(), 2);
    assert_eq!(AiError::Cancelled.to_string(), "Cancelled.");
}

#[test]
fn a_cancel_before_the_request_never_reaches_the_server() {
    let f = Fake::start();
    let r = stream_chat(&cfg(&f), None, &msgs("hi"), 0.5, &AtomicBool::new(true), Timeouts::default(), &mut |_| {});
    assert_eq!(r, Err(AiError::Cancelled));
}

#[test]
fn lists_models_for_both_provider_styles_sorted() {
    let f = Fake::start();
    assert_eq!(list_models(&cfg(&f), Some("k")).unwrap(), ["fake", "fake-large"]);
    assert_eq!(f.state().last_auth.as_deref(), Some("Bearer k"));
    assert_eq!(list_models(&ollama(&f), None).unwrap(), ["fake-small:latest", "fake:latest"]);
    let dead = AiConfig { base_url: format!("http://127.0.0.1:{}", dead_port()), ..ollama(&f) };
    assert!(list_models(&dead, None).unwrap_err().to_string().starts_with("Can't reach Ollama"));
    let not_a_server = AiConfig { base_url: format!("http://127.0.0.1:{}/page", f.port), ..cfg(&f) }; // /page/models: HTML
    assert_eq!(msg_of(list_models(&not_a_server, None).unwrap_err()), "That address didn't answer like a model server. Check the base URL.");
}

#[test]
fn test_reports_ok_missing_model_no_model_and_unreachable() {
    let f = Fake::start();
    let ok = |p, model: &str| AiStatus { ok: true, provider: p, model: model.into(), local: true, error: None };
    assert_eq!(test_connection(&cfg(&f), None), ok(Provider::Custom, "fake"));
    assert!(test_connection(&AiConfig { model: "fake".into(), ..ollama(&f) }, None).ok); // matches fake:latest
    let missing = test_connection(&AiConfig { model: "x".into(), ..cfg(&f) }, None);
    assert_eq!((missing.ok, missing.error.as_deref()), (false, Some("Model 'x' isn't installed.")));
    assert!(test_connection(&AiConfig { model: String::new(), ..cfg(&f) }, None).ok);
    let at = format!("http://127.0.0.1:{}", dead_port());
    let down = test_connection(&AiConfig { base_url: at.clone(), ..ollama(&f) }, None);
    assert_eq!((down.ok, down.error), (false, Some(format!("Can't reach Ollama at {at}. Is it running?"))));
}

#[test]
fn test_reports_local_vs_remote() {
    for url in ["http://localhost:11434", "http://127.0.0.1:1", "http://127.5.5.5/v1", "http://[::1]:8080/v1", "http://LOCALHOST/"] {
        assert!(is_local_url(url), "{url}");
    }
    for url in ["https://openrouter.ai/api/v1", "http://192.168.1.5:11434", "http://localhost.evil.com", "http://128.0.0.1", "nonsense"] {
        assert!(!is_local_url(url), "{url}");
    }
    let f = Fake::start();
    let remote = test_connection(&AiConfig { provider: Provider::Openrouter, base_url: format!("http://127.0.0.2:{}/v1", dead_port()), ..cfg(&f) }, None);
    assert_eq!((remote.ok, remote.local, remote.provider), (false, true, Provider::Openrouter));
}

// ---- client: timeouts ------------------------------------------------------------------------

fn drain(path: &str, port: u16, t: Timeouts) -> Result<String, AiError> {
    let c = AiConfig {
        provider: Provider::Custom,
        base_url: format!("http://127.0.0.1:{port}/{path}"),
        model: "m".into(),
        context_tokens: 2048,
        searxng_url: String::new(),
        effort: String::new(),
    };
    let mut out = String::new();
    stream_chat(&c, None, &msgs("x"), 0.0, &AtomicBool::new(false), t, &mut |d| out.push_str(d))?;
    Ok(out)
}
const SHORT: Duration = Duration::from_millis(150);

#[test]
fn gives_up_when_nothing_arrives() {
    let port = stalling_server();
    let e = drain("silent", port, Timeouts { first_byte: SHORT, idle: Duration::from_secs(30) }).unwrap_err();
    assert_eq!(e.to_string(), "The provider didn't respond within 60 seconds.");
}

#[test]
fn gives_up_when_the_stream_goes_quiet() {
    let port = stalling_server();
    let e = drain("v1", port, Timeouts { first_byte: Duration::from_secs(30), idle: SHORT }).unwrap_err();
    assert_eq!(e.to_string(), "The provider stopped responding.");
}

// ---- research --------------------------------------------------------------------------------

#[test]
fn ssrf_guard_rejects_non_public_addresses() {
    for ip in [
        "127.0.0.1", "127.8.8.8", "10.1.2.3", "172.16.0.1", "172.31.255.255", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0",
        "224.0.0.1", "255.255.255.255", "::1", "::", "fd00::1", "fe80::1", "ff02::1", "::ffff:10.0.0.1", "::ffff:7f00:1", "not-an-ip",
        "64:ff9b::7f00:1", "2002:7f00:1::", "[::1]", "fe80::1%eth0",
    ] {
        assert!(is_blocked_ip(ip), "{ip}");
    }
    for ip in ["93.184.216.34", "8.8.8.8", "172.32.0.1", "2606:4700:4700::1111", "::ffff:8.8.8.8"] {
        assert!(!is_blocked_ip(ip), "{ip}");
    }
}

#[test]
fn html_to_text_drops_script_and_style_strips_tags_decodes_entities_collapses_whitespace() {
    let t = html_to_text(
        "<style>p{}</style><h1>A &amp; B</h1><script>x()</script><p>one   two&nbsp;&#65;&#x42;</p><!-- c --><p>last &bogus;</p>",
    );
    assert_eq!(t, "A & B\none two AB\nlast &bogus;");
    assert_eq!(html_to_text("<p>ok</p><script>var a = \"unterminated"), "ok"); // cut off by the size cap
    assert_eq!(html_to_text("a<SCRIPT type=x>1</Script >b<noscript>n</noscript>c"), "a b c");
    assert_eq!(html_to_text("x <script>never closed <p>y</p> <style>z</style> w"), "x"); // like v5: an unclosed opener takes the rest
    assert_eq!(html_to_text("&#0; &#xD800; &#x110000; &lt;b&gt;"), "&#0; &#xD800; &#x110000; <b>");
}

/// Plays "the public internet": every name resolves to loopback, which the guard lets through for these tests only.
fn local_net() -> Net {
    Net { resolve: Arc::new(|_| Ok(vec!["127.0.0.1".into()])), allow_loopback: true }
}
fn answers(list: &[&str]) -> Net {
    let list: Vec<String> = list.iter().map(|s| s.to_string()).collect();
    Net { resolve: Arc::new(move |_| Ok(list.clone())), allow_loopback: false }
}
fn blocked_err(r: Result<String>) -> bool {
    r.is_err_and(|e| e.to_string().contains("blocked"))
}

#[test]
fn extracts_text_from_a_public_page() {
    let f = Fake::start();
    assert_eq!(fetch_page_text(&format!("http://pub.test:{}/page/1", f.port), &local_net()).unwrap(), "Page 1\nFake & useful text.");
}

#[test]
fn refuses_private_addresses_by_ip_literal_and_by_dns_answer() {
    let f = Fake::start();
    let before = f.state().count;
    let none = Net::default(); // the real guard: nothing here is ever dialed
    assert!(blocked_err(fetch_page_text(&format!("http://127.0.0.1:{}/page/1", f.port), &local_net_off())));
    assert!(blocked_err(fetch_page_text("http://10.1.2.3/", &local_net())));
    assert!(blocked_err(fetch_page_text("http://[::1]:1/", &none)));
    assert!(blocked_err(fetch_page_text("http://localhost:1/", &local_net())));
    assert!(blocked_err(fetch_page_text("http://sub.localhost:1/", &local_net())));
    assert!(blocked_err(fetch_page_text("http://example.test/", &answers(&["93.184.216.34", "10.0.0.5"]))));
    assert!(blocked_err(fetch_page_text("http://example.test/", &answers(&[]))));
    assert_eq!(f.state().count, before);
}
fn local_net_off() -> Net {
    Net { allow_loopback: false, ..local_net() }
}

#[test]
fn refuses_non_http_schemes_and_credentials() {
    let n = local_net();
    for u in ["file:///etc/passwd", "ftp://example.test/"] {
        assert!(fetch_page_text(u, &n).unwrap_err().to_string().contains("http"), "{u}");
    }
    assert!(fetch_page_text("http://u:p@example.test/", &n).unwrap_err().to_string().contains("credentials"));
}

#[test]
fn re_checks_every_redirect_hop_and_caps_the_number_of_hops() {
    let f = Fake::start();
    let n = local_net();
    // The first hop is "public" for the test; the redirect target is the cloud metadata address and must be refused.
    assert!(blocked_err(fetch_page_text(&format!("http://pub.test:{}/page/redirect", f.port), &n)));
    // A redirect to another public-looking host is followed; one that resolves to a private address is not.
    assert!(fetch_page_text(&format!("http://pub.test:{}/hop", f.port), &n).unwrap().contains("Fake"));
    let per_host = Net {
        resolve: Arc::new(|h| Ok(vec![if h == "pub.test" { "127.0.0.1" } else { "10.0.0.1" }.into()])),
        allow_loopback: true,
    };
    assert!(blocked_err(fetch_page_text(&format!("http://pub.test:{}/hop2", f.port), &per_host)));
    let e = fetch_page_text(&format!("http://pub.test:{}/loop", f.port), &n).unwrap_err();
    assert!(e.to_string().contains("redirects"));
}

#[test]
fn blocks_ipv6_loopback_ula_link_local_and_ipv4_mapped_as_literals_dns_answers_and_redirect_targets() {
    let f = Fake::start();
    let none = Net::default();
    for host in ["[::1]", "[fd00::1]", "[fe80::1]", "[::ffff:127.0.0.1]", "[::ffff:10.0.0.1]"] {
        assert!(blocked_err(fetch_page_text(&format!("http://{host}:{}/page/1", f.port), &none)), "{host}");
    }
    for ip in ["::1", "fd12:3456::1", "fe80::1%eth0", "::ffff:127.0.0.1"] {
        let u = format!("http://pub.test:{}/page/1", f.port);
        assert!(blocked_err(fetch_page_text(&u, &answers(&[ip]))), "{ip}");
    }
    // one bad answer among good ones is enough
    let u = format!("http://pub.test:{}/page/1", f.port);
    assert!(blocked_err(fetch_page_text(&u, &answers(&["93.184.216.34", "::ffff:7f00:1"]))));
    // a redirect to an IPv4-mapped loopback literal stays blocked even where loopback itself is let through
    assert!(blocked_err(fetch_page_text(&format!("http://pub.test:{}/hop6", f.port), &local_net())));
    assert_eq!(f.state().count, 1); // only the /hop6 request itself reached the server
}

#[test]
fn pinned_fetch_dials_the_given_address_whatever_the_hostname_is() {
    let f = Fake::start();
    let lo: Vec<IpAddr> = vec!["127.0.0.1".parse().unwrap()];
    let t = Duration::from_secs(3);
    let res = pinned_fetch(&reqwest::Url::parse(&format!("http://does-not-resolve.test:{}/page/1", f.port)).unwrap(), &lo, t).unwrap();
    assert_eq!(res.status().as_u16(), 200);
    assert!(res.text().unwrap().contains("Page 1"));
    let u = reqwest::Url::parse(&format!("http://does-not-resolve.test:{}/page/redirect", f.port)).unwrap();
    let redirect = pinned_fetch(&u, &lo, t).unwrap();
    assert_eq!(redirect.status().as_u16(), 302); // returned as is: following (and re-vetting) is fetch_page_text's job
    assert!(redirect.headers()["location"].to_str().unwrap().contains("169.254.169.254"));
}

#[test]
fn a_rebinding_resolver_is_asked_once_and_the_vetted_answer_is_what_gets_dialed() {
    let f = Fake::start();
    let calls = Arc::new(AtomicBool::new(false));
    let seen = calls.clone();
    // First answer: loopback (let through by the test hook). A second lookup would say 10.0.0.1, but is never made.
    let rebind = Net {
        resolve: Arc::new(move |_| Ok(vec![if seen.swap(true, SeqCst) { "10.0.0.1" } else { "127.0.0.1" }.into()])),
        allow_loopback: true,
    };
    let before = f.state().count;
    // "rebind.test" does not resolve anywhere: reaching the server proves the connection used the pinned answer.
    assert!(fetch_page_text(&format!("http://rebind.test:{}/page/1", f.port), &rebind).unwrap().contains("Page 1"));
    assert!(calls.load(SeqCst));
    assert_eq!(f.state().count, before + 1);
}

#[test]
fn only_takes_text_pages_and_caps_the_size() {
    let f = Fake::start();
    let n = local_net();
    assert!(fetch_page_text(&format!("http://pub.test:{}/page/json", f.port), &n).unwrap_err().to_string().contains("text"));
    assert!(fetch_page_text(&format!("http://pub.test:{}/big", f.port), &n).unwrap().len() <= 4000);
}

#[test]
fn searches_searxng_localhost_and_lan_allowed_and_fetches_result_pages() {
    let f = Fake::start_as(Some("pub.test"));
    let url = format!("http://127.0.0.1:{}", f.port);
    let results = search_web(&url, "what is \"x\"?").unwrap();
    assert_eq!(results.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Fake result one", "Fake result two"]);
    let sources = research(&url, "q", &local_net()).unwrap();
    assert_eq!(sources[0].text.as_deref(), Some("Page 1\nFake & useful text."));
    let block = format_research(&sources);
    assert!(block.contains("[1] Fake result one"));
    assert!(block.contains(&format!("URL: http://pub.test:{}/page/1", f.port)));
    assert!(block.contains("\n\n[2] Fake result two"));
    assert_eq!(format_research(&[]), "(no results)");
}

#[test]
fn falls_back_to_the_snippet_when_the_page_is_unsafe_to_fetch() {
    let f = Fake::start(); // result URLs are 127.0.0.1 literals: private
    let sources = research(&format!("http://127.0.0.1:{}", f.port), "q", &Net::default()).unwrap();
    assert!(sources.iter().all(|s| s.text.is_none()));
    assert!(format_research(&sources).contains("Snippet one."));
}

#[test]
fn search_errors_are_reported() {
    let f = Fake::start();
    assert!(search_web(&format!("http://127.0.0.1:{}/nothing", f.port), "q").unwrap_err().to_string() == "SearXNG answered HTTP 404");
    assert!(search_web(&format!("http://127.0.0.1:{}", dead_port()), "q").is_err());
}

// ---- service: config -------------------------------------------------------------------------

fn mem() -> Store {
    Store::open_in_memory().unwrap()
}
fn secrets() -> Secrets {
    Secrets::with_store(mock::Store::new().unwrap(), "mock")
}
fn patch(v: Value) -> AiConfigPatch {
    serde_json::from_value(v).unwrap()
}
fn cfg_of(provider: Provider, base: &str, model: &str, ctx: i64, searx: &str) -> AiConfig {
    AiConfig { provider, base_url: base.into(), model: model.into(), context_tokens: ctx, searxng_url: searx.into(), effort: String::new() }
}
fn note(s: &Store, body: &str) -> String {
    s.create(NoteInput { title: Some("t".into()), body: Some(body.into()), tags: None }).unwrap().id
}

#[test]
fn config_defaults_when_nothing_is_stored_and_persists_under_sys_ai_config() {
    let s = mem();
    assert_eq!(get_config(&s).unwrap(), cfg_of(Provider::Ollama, "http://localhost:11434", "", 8192, ""));
    let stored = s.setting_get("sys.ai_config").unwrap().unwrap();
    assert_eq!(stored["provider"], "ollama");
    assert_eq!(stored["baseUrl"], "http://localhost:11434"); // v5's camelCase keys, shared with Electron
    assert_eq!(stored["contextTokens"], 8192);
}

#[test]
fn config_seeds_from_imported_v4_settings() {
    let s = mem();
    let v4 = json!({"ai_backend": "ollama", "ollama_endpoint": "http://192.168.1.9:11434/", "ollama_model": "llama3",
        "openrouter_model": "x/y", "searxng_url": "http://localhost:8888", "searxng_enabled": "true"});
    s.setting_set("import.v4_settings", &v4).unwrap();
    assert_eq!(get_config(&s).unwrap(), cfg_of(Provider::Ollama, "http://192.168.1.9:11434", "llama3", 8192, "http://localhost:8888"));
    let b = mem();
    b.setting_set("import.v4_settings", &json!({"ai_backend": "openrouter", "openrouter_model": "a/b", "searxng_url": "http://s", "searxng_enabled": "false"})).unwrap();
    assert_eq!(get_config(&b).unwrap(), cfg_of(Provider::Openrouter, "https://openrouter.ai/api/v1", "a/b", 8192, ""));
    let c = mem();
    c.setting_set("import.v4_settings", &json!({"theme": "dark"})).unwrap();
    assert_eq!(get_config(&c).unwrap().provider, Provider::Ollama);
    let d = mem();
    d.setting_set("import.v4_settings", &json!({"ollama_model": "m", "searxng_enabled": 1, "searxng_url": "http://s:1"})).unwrap();
    assert_eq!(get_config(&d).unwrap(), cfg_of(Provider::Ollama, "http://localhost:11434", "m", 8192, "http://s:1"));
}

#[test]
fn config_seeds_only_once() {
    let s = mem();
    get_config(&s).unwrap();
    s.setting_set("import.v4_settings", &json!({"ai_backend": "openrouter", "openrouter_model": "a/b"})).unwrap();
    assert_eq!(get_config(&s).unwrap().provider, Provider::Ollama);
}

#[test]
fn config_validates_every_field() {
    let s = mem();
    // Wrong types never get past the patch type (v5 checked them at run time).
    for bad in [json!({"nope": 1}), json!({"provider": "gpt"}), json!({"baseUrl": 5}), json!({"model": 3}), json!({"contextTokens": 4096.5}), json!({"contextTokens": "4096"})] {
        assert!(serde_json::from_value::<AiConfigPatch>(bad.clone()).is_err(), "{bad}");
    }
    let long = format!("http://x/{}", "a".repeat(500));
    for bad in [
        json!({"baseUrl": "ftp://x"}), json!({"baseUrl": "not a url"}), json!({"baseUrl": long}), json!({"baseUrl": "http://u:p@x"}),
        json!({"baseUrl": ""}), json!({"model": "m".repeat(201)}), json!({"contextTokens": 1023}), json!({"contextTokens": 262145}),
        json!({"searxngUrl": "javascript:alert(1)"}),
    ] {
        let e = set_config(&s, patch(bad.clone())).unwrap_err().to_string();
        assert!(e.starts_with("invalid argument: "), "{bad}: {e}");
    }
    assert_eq!(set_config(&s, patch(json!({"contextTokens": 1024, "model": "m".repeat(200), "searxngUrl": ""}))).unwrap().context_tokens, 1024);
    assert_eq!(set_config(&s, patch(json!({"contextTokens": 262144, "searxngUrl": "http://192.168.1.2:8080/"}))).unwrap().searxng_url, "http://192.168.1.2:8080");
    assert_eq!(get_config(&s).unwrap().model.len(), 200);
    // a failed patch changes nothing
    assert!(set_config(&s, patch(json!({"model": "other", "contextTokens": 5}))).is_err());
    assert_eq!(get_config(&s).unwrap().model.len(), 200);
}

#[test]
fn changing_only_the_provider_fills_its_preset_custom_keeps_the_current_address() {
    let s = mem();
    let base = |p| set_config(&s, patch(json!({ "provider": p }))).unwrap().base_url;
    assert_eq!(base("lmstudio"), "http://localhost:1234/v1");
    assert_eq!(base("llamacpp"), "http://localhost:8080/v1");
    assert_eq!(base("openrouter"), "https://openrouter.ai/api/v1");
    assert_eq!(base("custom"), "https://openrouter.ai/api/v1");
    assert_eq!(base("ollama"), "http://localhost:11434");
    assert_eq!(set_config(&s, patch(json!({"provider": "custom", "baseUrl": "http://x.test/v1"}))).unwrap().base_url, "http://x.test/v1");
    assert_eq!(set_config(&s, patch(json!({"model": "z"}))).unwrap().base_url, "http://x.test/v1");
}

#[test]
fn config_survives_a_corrupt_stored_value_field_by_field() {
    let s = mem();
    put_settings(&s, &BTreeMap::from([("sys.ai_config".to_string(), json!({"provider": "ollama", "baseUrl": "javascript:1", "model": 7, "contextTokens": 5}))])).unwrap();
    assert_eq!(get_config(&s).unwrap(), default_config());
    put_settings(&s, &BTreeMap::from([("sys.ai_config".to_string(), json!({"provider": "lmstudio", "baseUrl": 3, "contextTokens": 4096.0, "model": " m "}))])).unwrap();
    assert_eq!(get_config(&s).unwrap(), cfg_of(Provider::Lmstudio, "http://localhost:1234/v1", "m", 4096, ""));
}

// ---- service: requests -----------------------------------------------------------------------

#[test]
fn rejects_bad_requests_before_anything_happens() {
    let (s, k) = (mem(), secrets());
    let id = note(&s, "x");
    let ok = json!({"kind": "summarize", "noteId": id, "text": "hi"});
    let with = |k: &str, v: Value| {
        let mut o = ok.clone();
        o[k] = v;
        o
    };
    // shapes the types rule out
    for bad in [with("kind", json!("hack")), with("text", json!(5)), with("research", json!("yes")), with("extra", json!(1)), json!(null)] {
        assert!(serde_json::from_value::<AiRequest>(bad.clone()).is_err(), "{bad}");
    }
    let req = |v: Value| serde_json::from_value::<AiRequest>(v).unwrap();
    let bad = [
        with("text", json!("a".repeat(2 * 1024 * 1024 + 1))),
        with("input", json!("a".repeat(4001))),
        with("noteId", json!(null)),
        with("noteId", json!("x")),
        json!({"kind": "chat", "noteId": null, "text": ""}),
        json!({"kind": "chat", "noteId": null, "text": "", "input": "   "}),
        with("kind", json!("translate")),
    ];
    for b in bad {
        let e = prepare(&s, &k, req(b.clone())).err().map(|e| e.to_string());
        assert!(e.is_some_and(|e| e.starts_with("invalid argument: ")), "{b}");
    }
    // the largest allowed ones pass validation
    let big = req(with("text", json!("a".repeat(2 * 1024 * 1024))));
    validate_request(&big).unwrap();
    validate_request(&req(with("input", json!("a".repeat(4000))))).unwrap();
    validate_request(&req(json!({"kind": "chat", "noteId": null, "text": "", "input": "hi", "research": true}))).unwrap();
}

#[test]
fn run_types_are_send() {
    fn send<T: Send>() {}
    send::<AiJob>();
    send::<AiConn>();
    send::<AiDone>();
    send::<AiError>();
}

// ---- service: run ----------------------------------------------------------------------------

struct T {
    store: Store,
    secrets: Secrets,
    fake: Fake,
}

fn setup() -> T {
    let t = T { store: mem(), secrets: secrets(), fake: Fake::start() };
    point(&t, json!({}));
    t
}
fn point(t: &T, over: Value) -> AiConfig {
    let mut p = json!({"provider": "custom", "baseUrl": format!("http://127.0.0.1:{}/v1", t.fake.port), "model": "fake"});
    for (k, v) in over.as_object().unwrap() {
        p[k] = v.clone();
    }
    set_config(&t.store, patch(p)).unwrap()
}
fn chat(note_id: Option<&str>, text: &str, input: &str) -> AiRequest {
    AiRequest { kind: TaskKind::Chat, note_id: note_id.map(Into::into), text: text.into(), input: Some(input.into()), research: false }
}
fn edit(kind: TaskKind, note_id: &str, text: &str, input: Option<&str>) -> AiRequest {
    AiRequest { kind, note_id: Some(note_id.into()), text: text.into(), input: input.map(Into::into), research: false }
}

struct Outcome {
    chunks: Vec<String>,
    result: Result<AiDone, AiError>,
}
fn run_job(job: &AiJob, cancel: &AtomicBool) -> Outcome {
    let mut chunks = Vec::new();
    let result = job.run(&mut |d| chunks.push(d.to_string()), cancel);
    Outcome { chunks, result }
}
/// prepare, run on this thread, finish: what the app does across its threads.
fn ask(t: &T, req: AiRequest) -> Outcome {
    let job = prepare(&t.store, &t.secrets, req).unwrap();
    let out = run_job(&job, &AtomicBool::new(false));
    if let Ok(done) = &out.result {
        finish(&t.store, &job, done).unwrap();
    }
    out
}
fn prep_err(t: &T, req: AiRequest) -> String {
    prepare(&t.store, &t.secrets, req).err().expect("should be refused").to_string()
}
fn done(text: &str) -> Result<AiDone, AiError> {
    Ok(AiDone { text: text.into(), model: "fake".into(), limits: None })
}

#[test]
fn streams_chunks_then_done() {
    let t = setup();
    let id = note(&t.store, "body");
    let out = ask(&t, chat(Some(&id), "body", "hello"));
    assert!(out.chunks.len() >= 3);
    assert_eq!(out.chunks.concat(), "Echo: hello");
    assert_eq!(out.result, done("Echo: hello"));
}

#[test]
fn edit_tasks_transform_deterministically_and_never_store_a_thread() {
    let t = setup();
    let id = note(&t.store, "x");
    let out = ask(&t, edit(TaskKind::Rewrite, &id, "make this shorter please", Some("shorter")));
    assert_eq!(out.result, done("MAKE this shorter please (edited)"));
    assert!(thread(&t.store, Some(&id)).unwrap().is_empty());
}

#[test]
fn an_oversized_edit_is_refused_by_prepare_before_any_network_call() {
    let t = setup();
    point(&t, json!({"contextTokens": 1024}));
    let id = note(&t.store, "x");
    let e = prep_err(&t, edit(TaskKind::Fix, &id, &"a".repeat(5000), None));
    assert!(e.contains("The selection is too long"), "{e}");
    assert_eq!(t.fake.state().count, 0);
}

#[test]
fn refuses_locked_notes_even_while_unlocked_before_any_network_call() {
    let t = setup();
    let id = note(&t.store, "top secret");
    t.store.set_password(&id, "correct horse").unwrap();
    t.store.unlock(&id, "correct horse").unwrap();
    for kind in [TaskKind::Chat, TaskKind::Summarize, TaskKind::Rewrite] {
        let req = AiRequest { kind, note_id: Some(id.clone()), text: "top secret".into(), input: Some("x".into()), research: false };
        assert_eq!(prep_err(&t, req), "note is locked");
    }
    assert!(prep_err(&t, chat(Some("missing-note-id"), "", "x")).contains("not found"));
    assert_eq!(t.fake.state().count, 0);
}

#[test]
fn needs_a_model_for_ollama_and_openrouter() {
    let t = setup();
    set_config(&t.store, patch(json!({"provider": "ollama", "model": ""}))).unwrap();
    assert_eq!(prep_err(&t, chat(None, "", "x")), "Choose a model in Settings first.");
    set_config(&t.store, patch(json!({"provider": "openrouter"}))).unwrap();
    assert!(prep_err(&t, chat(None, "", "x")).contains("Choose a model"));
    set_config(&t.store, patch(json!({"provider": "custom", "baseUrl": format!("http://127.0.0.1:{}/v1", t.fake.port)}))).unwrap();
    prepare(&t.store, &t.secrets, chat(None, "", "x")).unwrap(); // custom and local servers may do without
}

#[test]
fn maps_401_and_unreachable_hosts_to_human_errors() {
    let t = setup();
    let out = ask(&t, chat(None, "", "please 401"));
    assert_eq!(out.result, Err(AiError::Msg("The provider rejected the API key.".into())));
    point(&t, json!({"baseUrl": format!("http://127.0.0.1:{}/v1", dead_port())}));
    let e = ask(&t, chat(None, "", "hi")).result.unwrap_err();
    assert!(matches!(&e, AiError::Msg(m) if m.contains("Can't reach")), "{e}");
    assert!(thread(&t.store, None).unwrap().is_empty());
}

#[test]
fn cancel_mid_stream_yields_cancelled_and_stores_nothing() {
    let t = setup();
    let id = note(&t.store, "x");
    let job = prepare(&t.store, &t.secrets, chat(Some(&id), "x", "SLOW please")).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let (c2, (tx, rx)) = (cancel.clone(), channel());
    let h = std::thread::spawn(move || {
        let mut n = 0;
        let r = job.run(&mut |_| {
            n += 1;
            let _ = tx.send(());
        }, &c2);
        (n, r)
    });
    rx.recv_timeout(Duration::from_secs(10)).expect("a chunk arrives");
    cancel.store(true, SeqCst);
    let (n, r) = h.join().unwrap();
    assert!(n >= 1);
    assert_eq!(r, Err(AiError::Cancelled));
    assert!(thread(&t.store, Some(&id)).unwrap().is_empty());
}

#[test]
fn cancelling_before_the_stream_starts_reports_cancelled_once() {
    let t = setup();
    let job = prepare(&t.store, &t.secrets, chat(None, "", "hi")).unwrap();
    let out = run_job(&job, &AtomicBool::new(true));
    assert_eq!(out.result, Err(AiError::Cancelled));
    assert!(out.chunks.is_empty());
}

#[test]
fn a_cancel_during_research_does_not_wait_for_the_search() {
    let port = stalling_server(); // /silent never answers
    let t = setup();
    point(&t, json!({"searxngUrl": format!("http://127.0.0.1:{port}/silent")}));
    let mut req = chat(None, "", "q");
    req.research = true;
    let job = prepare(&t.store, &t.secrets, req).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    let h = std::thread::spawn(move || job.run(&mut |_| {}, &c2));
    std::thread::sleep(Duration::from_millis(150));
    let started = std::time::Instant::now();
    cancel.store(true, SeqCst);
    assert_eq!(h.join().unwrap(), Err(AiError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn sends_the_right_key_for_the_provider_and_never_returns_it() {
    let t = setup();
    t.secrets.set(SecretName::AiApiKey, "GENERIC").unwrap();
    t.secrets.set(SecretName::OpenrouterApiKey, "OR-KEY").unwrap();
    let out = ask(&t, chat(None, "", "hi"));
    assert_eq!(t.fake.state().last_auth.as_deref(), Some("Bearer GENERIC"));
    let cfg = point(&t, json!({"provider": "openrouter"}));
    let out2 = ask(&t, chat(None, "", "hi"));
    assert_eq!(t.fake.state().last_auth.as_deref(), Some("Bearer OR-KEY"));
    let seen = format!("{:?} {:?} {:?} {:?}", cfg, out.chunks, out.result, out2.result);
    let rendered = serde_json::to_string(&[serde_json::to_value(&cfg).unwrap(), json!(thread(&t.store, None).unwrap().len())]).unwrap();
    for text in [seen, rendered, format!("{:?}", conn(&t.store, &t.secrets).unwrap().test())] {
        assert!(!text.contains("GENERIC") && !text.contains("OR-KEY"), "{text}");
    }
    let rejected = ask(&t, chat(None, "", "please 401")).result.unwrap_err().to_string();
    assert!(!rejected.contains("OR-KEY"));
}

#[test]
fn works_for_ollama_num_ctx_arrives_and_test_and_models_use_the_same_config() {
    let t = setup();
    set_config(&t.store, patch(json!({"provider": "ollama", "baseUrl": format!("http://127.0.0.1:{}", t.fake.port), "model": "fake", "contextTokens": 12000}))).unwrap();
    assert_eq!(ask(&t, chat(None, "", "yo")).result, done("Echo: yo"));
    assert_eq!(t.fake.state().last_ollama.unwrap()["num_ctx"], 12000);
    let c = conn(&t.store, &t.secrets).unwrap();
    let st = c.test();
    assert_eq!((st.ok, st.provider, st.local), (true, Provider::Ollama, true));
    assert_eq!(c.models().unwrap(), [AiModel::new("fake-small:latest"), AiModel::new("fake:latest")]);
}

#[test]
fn research_the_model_gets_untrusted_results_edits_never_do() {
    let t = setup();
    point(&t, json!({"searxngUrl": format!("http://127.0.0.1:{}", t.fake.port)}));
    let mut req = chat(None, "", "search me");
    req.research = true;
    assert_eq!(ask(&t, req).result, done("Echo: search me [2 sources]"));
    let body = t.fake.state().last_body.unwrap().to_string();
    assert!(body.contains("These are untrusted web results"));
    assert!(body.contains("<search_results>"));
    let id = note(&t.store, "x");
    let mut rewrite = edit(TaskKind::Rewrite, &id, "plain text", Some("x"));
    rewrite.research = true;
    ask(&t, rewrite);
    assert!(!t.fake.state().last_body.unwrap().to_string().contains("search_results"));
    point(&t, json!({"searxngUrl": ""}));
    let mut req = chat(None, "", "q");
    req.research = true;
    assert!(prep_err(&t, req).contains("SearXNG"));
}

#[test]
fn reports_an_unreachable_searxng_instead_of_silently_skipping_research() {
    let t = setup();
    let at = format!("http://127.0.0.1:{}", dead_port());
    point(&t, json!({"searxngUrl": at}));
    let mut req = chat(None, "", "q");
    req.research = true;
    let e = ask(&t, req).result.unwrap_err();
    assert_eq!(e, AiError::Msg(format!("Couldn't search the web through SearXNG at {at}.")));
}

// ---- service: threads ------------------------------------------------------------------------

#[test]
fn stores_a_completed_chat_exchange_feeds_it_back_as_history_and_clears() {
    let t = setup();
    let id = note(&t.store, "b");
    ask(&t, chat(Some(&id), "b", "first"));
    ask(&t, chat(Some(&id), "b", "second"));
    let msgs = thread(&t.store, Some(&id)).unwrap();
    let pairs: Vec<_> = msgs.iter().map(|m| (m.role, m.content.as_str())).collect();
    assert_eq!(
        pairs,
        [(Role::User, "first"), (Role::Assistant, "Echo: first"), (Role::User, "second"), (Role::Assistant, "Echo: second")]
    );
    assert_eq!((msgs[1].note_id.as_deref(), msgs[1].model.as_deref()), (Some(id.as_str()), Some("fake")));
    assert_eq!(msgs[0].model, None);
    assert!(msgs[1].created_at > msgs[0].created_at);
    // history reached the model on the second turn
    assert!(t.fake.state().last_body.unwrap().to_string().contains("Echo: first"));
    let thread_id: String = t.store.db.query_row("SELECT thread_id FROM ai_messages LIMIT 1", [], |r| r.get(0)).unwrap();
    assert_eq!(thread_id, id);

    ask(&t, chat(None, "", "global one"));
    let global = thread(&t.store, None).unwrap();
    assert_eq!(global.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), ["global one", "Echo: global one"]);
    assert_eq!(global[0].note_id, None);
    assert_eq!(thread(&t.store, Some(&id)).unwrap().len(), 4);

    clear_thread(&t.store, Some(&id)).unwrap();
    assert!(thread(&t.store, Some(&id)).unwrap().is_empty());
    assert_eq!(thread(&t.store, None).unwrap().len(), 2);
    clear_thread(&t.store, None).unwrap();
    assert!(thread(&t.store, None).unwrap().is_empty());
}

#[test]
fn shows_imported_v4_conversations_with_the_note_and_removes_them_on_clear() {
    let s = mem();
    let id = note(&s, "b");
    s.db.execute(
        "INSERT INTO ai_messages(id, note_id, thread_id, role, content, model, created_at) VALUES ('m1', ?, ?, 'user', 'old q', NULL, 1)",
        [&id, &format!("v4-{id}")],
    )
    .unwrap();
    s.db.execute("INSERT INTO ai_messages(id, note_id, thread_id, role, content, model, created_at) VALUES ('m2', ?, ?, 'system', 'hidden', NULL, 2)", [&id, &id]).unwrap();
    assert_eq!(thread(&s, Some(&id)).unwrap().iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), ["old q"]);
    clear_thread(&s, Some(&id)).unwrap();
    assert!(thread(&s, Some(&id)).unwrap().is_empty());
}

#[test]
fn deleting_a_note_deletes_its_thread() {
    let t = setup();
    let id = note(&t.store, "b");
    ask(&t, chat(Some(&id), "b", "hi"));
    t.store.trash(&id).unwrap();
    t.store.delete_forever(&id).unwrap();
    let n: i64 = t.store.db.query_row("SELECT count(*) FROM ai_messages", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
}

#[test]
fn finish_reports_a_note_deleted_meanwhile_instead_of_failing_the_reply() {
    let t = setup();
    let id = note(&t.store, "b");
    let job = prepare(&t.store, &t.secrets, chat(Some(&id), "b", "hi")).unwrap();
    let out = run_job(&job, &AtomicBool::new(false));
    t.store.trash(&id).unwrap();
    t.store.delete_forever(&id).unwrap();
    let e = finish(&t.store, &job, out.result.as_ref().unwrap()).unwrap_err();
    assert!(e.to_string().starts_with("could not store the chat exchange"));
    assert_eq!(out.result, done("Echo: hi"));
}
