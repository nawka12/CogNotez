//! Research mode, ported from desktop-v5/src/main/ai/research.ts: the app searches SearXNG itself and fetches a few
//! result pages. The model never gets tools. Everything fetched here is untrusted: it is only ever handed to the model
//! inside `<search_results>`.
//!
//! Page fetching is guarded against SSRF: the host is resolved once per hop, every address must be public unicast,
//! and the connection is then pinned to exactly those addresses (`resolve_to_addrs`), so a second, different DNS answer
//! cannot matter. Redirects are followed by hand and re-vetted per hop. The URL's hostname still drives the Host
//! header, TLS SNI and the certificate check; a fresh client per hop means no pooled socket is ever reused.
//! Difference from v5: the 8 s page budget covers connect, headers and body, but not the system DNS lookup
//! (`getaddrinfo` has no timeout); the research call as a whole stays cancellable (see `AiJob::run`).
use anyhow::{Result, anyhow, bail};
use regex::{Captures, Regex};
use reqwest::Url;
use reqwest::blocking::{Client, Response};
use reqwest::redirect::Policy;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use crate::import::truncate_utf16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub result: SearchResult,
    /// Extracted page text; `None` when the page could not be fetched safely (the snippet is used instead).
    pub text: Option<String>,
}

/// Resolves a hostname to ALL its addresses, as strings (like v5, so junk answers are vetted, and refused, too).
pub type Resolver = Arc<dyn Fn(&str) -> std::io::Result<Vec<String>> + Send + Sync>;

/// What page fetching depends on. Tests replace the resolver and may let loopback through the guard.
#[derive(Clone)]
pub struct Net {
    pub resolve: Resolver,
    /// Tests only: lets 127.0.0.0/8 and ::1 pass the guard so local servers can play "public" sites.
    /// Everything else (private ranges, IPv4-mapped addresses, ...) stays blocked.
    pub allow_loopback: bool,
}

impl Default for Net {
    fn default() -> Self {
        Net {
            resolve: Arc::new(|host| Ok((host, 0).to_socket_addrs()?.map(|a| a.ip().to_string()).collect())),
            allow_loopback: false,
        }
    }
}

const SEARCH_RESULTS: usize = 5;
const PAGES: usize = 3;
const MAX_HOPS: usize = 3;
const PAGE_BYTES: u64 = 300 * 1024;
const PAGE_MS: Duration = Duration::from_secs(8);
const SEARCH_MS: Duration = Duration::from_secs(10);
const SEARCH_BYTES: u64 = 2 * 1024 * 1024;
const PAGE_CHARS: usize = 4_000;

// ---- SSRF guard ---------------------------------------------------------------------------

fn in_v4(a: Ipv4Addr, net: [u8; 4], prefix: u32) -> bool {
    let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
    u32::from(a) & mask == u32::from(Ipv4Addr::from(net)) & mask
}

fn in_v6(a: Ipv6Addr, net: u128, prefix: u32) -> bool {
    let mask = if prefix == 0 { 0 } else { u128::MAX << (128 - prefix) };
    u128::from(a) & mask == net & mask
}

fn blocked_v4(a: Ipv4Addr) -> bool {
    const NETS: [([u8; 4], u32); 14] = [
        ([0, 0, 0, 0], 8),
        ([10, 0, 0, 0], 8),
        ([100, 64, 0, 0], 10),
        ([127, 0, 0, 0], 8),
        ([169, 254, 0, 0], 16),
        ([172, 16, 0, 0], 12),
        ([192, 0, 0, 0], 24),
        ([192, 0, 2, 0], 24),
        ([192, 168, 0, 0], 16),
        ([198, 18, 0, 0], 15),
        ([198, 51, 100, 0], 24),
        ([203, 0, 113, 0], 24),
        ([224, 0, 0, 0], 4),
        ([240, 0, 0, 0], 4),
    ];
    NETS.iter().any(|(n, p)| in_v4(a, *n, *p))
}

fn blocked_v6(a: Ipv6Addr) -> bool {
    const NETS: [(u128, u32); 6] = [
        (0, 96),                                     // unspecified, loopback and the deprecated IPv4-compatible range
        (0x0064_ff9b_0000_0000_0000_0000_0000_0000, 96), // NAT64 and 6to4 embed IPv4 addresses
        (0x2002 << 112, 16),
        (0xfc00 << 112, 7),
        (0xfe80 << 112, 10),
        (0xff00 << 112, 8),
    ];
    NETS.iter().any(|(n, p)| in_v6(a, *n, *p))
}

/// True for anything that is not a plain public unicast address (unparsable input counts as blocked).
/// IPv4-mapped IPv6 is checked as its IPv4 address.
pub fn is_blocked_ip(ip: &str) -> bool {
    let h = ip.strip_prefix('[').unwrap_or(ip);
    let h = h.strip_suffix(']').unwrap_or(h);
    let h = h.split('%').next().unwrap_or("");
    match h.parse::<IpAddr>() {
        Err(_) => true,
        Ok(IpAddr::V4(a)) => blocked_v4(a),
        Ok(IpAddr::V6(a)) => a.to_ipv4_mapped().map_or_else(|| blocked_v6(a), blocked_v4),
    }
}

fn blocked(ip: &str, net: &Net) -> bool {
    is_blocked_ip(ip) && !(net.allow_loopback && ip.parse::<IpAddr>().is_ok_and(|a| a.is_loopback()))
}

/// Resolves a domain once and returns the addresses if every one of them is public; the connection is then pinned to them.
fn assert_public(host: &str, net: &Net) -> Result<Vec<IpAddr>> {
    if host == "localhost" || host.ends_with(".localhost") {
        bail!("blocked host");
    }
    let answers = (net.resolve)(host).map_err(|e| anyhow!("DNS failed: {e}"))?;
    if answers.is_empty() || answers.iter().any(|a| blocked(a, net)) {
        bail!("blocked address");
    }
    Ok(answers.iter().filter_map(|a| a.parse().ok()).collect())
}

/// One GET, connecting only to `addrs` (the vetted DNS answer) whatever the hostname says. No redirects, no proxy.
pub fn pinned_fetch(u: &Url, addrs: &[IpAddr], timeout: Duration) -> Result<Response> {
    let mut b = Client::builder().no_proxy().redirect(Policy::none()).timeout(timeout);
    if let Some(url::Host::Domain(d)) = u.host() {
        let port = u.port_or_known_default().unwrap_or(80);
        let sockets: Vec<SocketAddr> = addrs.iter().map(|ip| SocketAddr::new(*ip, port)).collect();
        b = b.resolve_to_addrs(d, &sockets);
    }
    Ok(b.build()?
        .get(u.clone())
        .header("accept", "text/html,text/plain;q=0.9")
        .header("user-agent", "CogNotez")
        .send()?)
}

// ---- fetching -----------------------------------------------------------------------------

/// Reads at most `max` bytes, then stops the download.
fn read_capped(res: &mut Response, max: u64) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    res.by_ref().take(max).read_to_end(&mut buf)?;
    Ok(buf)
}

pub fn html_to_text(html: &str) -> String {
    static OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<(script|style|noscript|template)(?-u:\b)").unwrap());
    static CUT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<(?:script|style)(?-u:\b).*$").unwrap());
    static COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").unwrap());
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)</?(p|div|br|li|ul|ol|h[1-6]|tr|table|section|article|header|footer|blockquote|pre)(?-u:\b)[^>]*>").unwrap()
    });
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
    static ENTITY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i-u)&(#x[0-9a-f]+|#[0-9]+|[a-z]+);").unwrap());
    static BLANKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t\x0c\x0b\u{a0}]+").unwrap());
    static AROUND_NL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*\n\s*").unwrap());

    // JS: /<(script|style|noscript|template)\b[\s\S]*?<\/\1\s*>/gi. The regex crate has no backreferences, so the
    // closing tag is searched for separately; an opener that never closes is skipped, like a failed match.
    let mut s = String::with_capacity(html.len());
    let mut at = 0;
    let mut scan = 0;
    while let Some(m) = OPEN.captures_at(html, scan) {
        let (whole, tag) = (m.get(0).unwrap(), m[1].to_lowercase());
        let close = Regex::new(&format!(r"(?i)</{tag}\s*>")).unwrap();
        match close.find_at(html, whole.end()) {
            Some(c) => {
                s.push_str(&html[at..whole.start()]);
                s.push(' ');
                at = c.end();
                scan = at;
            }
            None => scan = whole.end(),
        }
    }
    s.push_str(&html[at..]);

    let s = CUT.replace(&s, " "); // cut off by the size cap before it closed
    let s = COMMENT.replace_all(&s, " ");
    let s = BLOCK.replace_all(&s, "\n");
    let s = TAG.replace_all(&s, " ");
    let s = ENTITY.replace_all(&s, |c: &Captures| {
        let e = &c[1];
        if !e.starts_with('#') {
            return match e.to_lowercase().as_str() {
                "amp" => "&",
                "lt" => "<",
                "gt" => ">",
                "quot" => "\"",
                "apos" => "'",
                "nbsp" => " ",
                _ => return c[0].to_string(),
            }
            .to_string();
        }
        let n = match e[1..].strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => e[1..].parse(),
        };
        n.ok().filter(|n| *n > 0).and_then(char::from_u32).map_or_else(|| c[0].to_string(), String::from)
    });
    let s = BLANKS.replace_all(&s, " ");
    AROUND_NL.replace_all(&s, "\n").trim().to_string()
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Fetches one result page as text. Only http(s); every hop (at most 3 redirects) is resolved and checked.
pub fn fetch_page_text(url: &str, net: &Net) -> Result<String> {
    let deadline = Instant::now() + PAGE_MS;
    let mut current = Url::parse(url)?;
    for _ in 0..=MAX_HOPS {
        let u = current;
        if u.scheme() != "http" && u.scheme() != "https" {
            bail!("only http(s) pages can be fetched");
        }
        if !u.username().is_empty() || u.password().is_some() {
            bail!("credentials in URL");
        }
        let addrs = match u.host() {
            Some(url::Host::Domain(d)) => assert_public(d, net)?,
            Some(url::Host::Ipv4(a)) if !blocked(&a.to_string(), net) => vec![IpAddr::V4(a)],
            Some(url::Host::Ipv6(a)) if !blocked(&a.to_string(), net) => vec![IpAddr::V6(a)],
            _ => bail!("blocked address"),
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            bail!("timed out");
        }
        let mut res = pinned_fetch(&u, &addrs, left)?;
        let status = res.status();
        let location = res.headers().get("location").and_then(|l| l.to_str().ok()).map(String::from);
        if let (true, Some(location)) = (status.is_redirection(), location) {
            current = u.join(&location)?; // re-checked at the top of the next hop
            continue;
        }
        if !status.is_success() {
            bail!("HTTP {}", status.as_u16());
        }
        let ctype = res.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
        let ctype = ctype.split(';').next().unwrap_or("").trim().to_lowercase();
        if ctype != "text/html" && ctype != "text/plain" {
            bail!("not a text page");
        }
        let raw = String::from_utf8_lossy(&read_capped(&mut res, PAGE_BYTES)?).into_owned();
        let text = if ctype == "text/html" { html_to_text(&raw) } else { collapse_ws(&raw) };
        return Ok(truncate_utf16(&text, PAGE_CHARS));
    }
    bail!("too many redirects")
}

/// JS `encodeURIComponent`.
fn encode_component(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// SearXNG may be on localhost or the LAN: the user configured it, so it is not subject to the guard.
pub fn search_web(searxng_url: &str, query: &str) -> Result<Vec<SearchResult>> {
    let url = format!("{}/search?q={}&format=json", searxng_url.trim_end_matches('/'), encode_component(query));
    let client = Client::builder().no_proxy().timeout(SEARCH_MS).build()?;
    let mut res = client.get(url).header("accept", "application/json").send()?;
    if !res.status().is_success() {
        bail!("SearXNG answered HTTP {}", res.status().as_u16());
    }
    let body: serde_json::Value = serde_json::from_slice(&read_capped(&mut res, SEARCH_BYTES)?)?;
    let Some(results) = body.get("results").and_then(|r| r.as_array()) else { bail!("SearXNG answered without results") };
    let mut out = Vec::new();
    for r in results {
        let Some(url) = r.get("url").and_then(|u| u.as_str()) else { continue };
        let lower = url.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            continue;
        }
        let text = |k: &str| r.get(k).and_then(|v| v.as_str());
        out.push(SearchResult { title: text("title").unwrap_or(url).into(), url: url.into(), content: text("content").unwrap_or("").into() });
        if out.len() == SEARCH_RESULTS {
            break;
        }
    }
    Ok(out)
}

/// Search, then fetch the first few result pages (never any other URL), in parallel.
/// A failed page just keeps its snippet.
pub fn research(searxng_url: &str, query: &str, net: &Net) -> Result<Vec<Source>> {
    let results = search_web(searxng_url, &truncate_utf16(query, 400))?;
    let pages: Vec<Option<String>> = std::thread::scope(|s| {
        let jobs: Vec<_> = results.iter().take(PAGES).map(|r| s.spawn(move || fetch_page_text(&r.url, net).ok().filter(|t| !t.is_empty()))).collect();
        jobs.into_iter().map(|j| j.join().ok().flatten()).collect()
    });
    Ok(results
        .into_iter()
        .enumerate()
        .map(|(i, result)| Source { result, text: pages.get(i).cloned().flatten() })
        .collect())
}

/// The body of the `<search_results>` block. Prompts frame it as untrusted.
pub fn format_research(sources: &[Source]) -> String {
    if sources.is_empty() {
        return "(no results)".into();
    }
    let one = |(i, s): (usize, &Source)| {
        let body = s.text.as_deref().filter(|t| !t.is_empty()).unwrap_or(&s.result.content);
        format!("[{}] {}\nURL: {}\n{}", i + 1, s.result.title, s.result.url, body)
    };
    sources.iter().enumerate().map(one).collect::<Vec<_>>().join("\n\n")
}
