//! Clients for System One–style decision models. Jev (TypeSafe) and Clef
//! (Cloudflare Workers AI) share the `{state, questions} → {answers}` contract.

use std::{
    collections::HashMap,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};

use anyhow::Result;
use reqwest::{Client, StatusCode};
use serde_json::{Map, Value, json};

use crate::{fallback::Fallback, fetch::Served};

const JEV_MODEL: &str = "jev-1.13.0";

const CLEF_MODEL: &str = "clef-flash";

/// A 429 or 529 reply is retried this many times before it is an error.
const MAX_RETRIES: u32 = 2;
/// The wait before a retry when the reply has no `Retry-After`. It doubles on each retry.
const RETRY_BASE: Duration = Duration::from_millis(300);
/// The longest wait before a retry, even when `Retry-After` asks for more.
const RETRY_CAP: Duration = Duration::from_secs(5);
/// How much of a failed reply goes into the error message.
const SNIPPET_CHARS: usize = 400;

/// The Jev and Clef requests this run got replies to, the pages it read, and whether one of them came from the retry
/// with a browser's fingerprint: `usage` in `--json`. Counted per process, so `jurl mcp` (calls side by side) doesn't
/// report it.
pub(crate) static USAGE: Usage = Usage::new();

/// Requests that got a reply. Not counted: failed attempts (a retried 429 or 529 included), and a hedged Clef call
/// cancelled once the other answered. One that reached the server may still be billed: the counts are a floor.
#[derive(Debug, Default)]
pub(crate) struct Usage {
    pub(crate) pages: AtomicU64,
    pub(crate) browser_retry: AtomicBool,
    /// Plain requests (for a page or a site's small file) that got a refusal, and requests sent with the browser client.
    pub(crate) plain_refusals: AtomicU64,
    pub(crate) browser_requests: AtomicU64,
    pub(crate) jev_requests: AtomicU64,
    pub(crate) jev_tokens: AtomicU64,
    /// Whether JURL_JEV_MAX_TOKENS stopped a `--follow` search (see `follow::Search::over_budget`): the usage's `jev.capped`.
    /// A CLI run is one read, so this is that read's.
    pub(crate) jev_capped: AtomicBool,
    pub(crate) clef_requests: AtomicU64,
    pub(crate) clef_tokens: AtomicU64,
    pub(crate) clef_images: AtomicU64,
    /// How the page that answered was served, or the start page of a search that missed: the usage's `route`. None when the run
    /// read no page.
    pub(crate) served: Mutex<Option<Served>>,
}

impl Usage {
    pub(crate) const fn new() -> Self {
        Usage {
            pages: AtomicU64::new(0),
            browser_retry: AtomicBool::new(false),
            plain_refusals: AtomicU64::new(0),
            browser_requests: AtomicU64::new(0),
            jev_requests: AtomicU64::new(0),
            jev_tokens: AtomicU64::new(0),
            jev_capped: AtomicBool::new(false),
            clef_requests: AtomicU64::new(0),
            clef_tokens: AtomicU64::new(0),
            clef_images: AtomicU64::new(0),
            served: Mutex::new(None),
        }
    }

    pub(crate) fn jev(&self, a: &Answers) {
        self.jev_requests.fetch_add(a.requests as u64, Relaxed);
        self.jev_tokens.fetch_add(a.input_tokens, Relaxed);
    }

    pub(crate) fn clef(&self, a: &Answers, images: usize) {
        self.clef_requests.fetch_add(a.requests as u64, Relaxed);
        self.clef_tokens.fetch_add(a.input_tokens, Relaxed);
        self.clef_images.fetch_add(images as u64, Relaxed);
    }

    /// Records how the page that answers was served (see `served`).
    pub(crate) fn record_route(&self, served: Served) {
        *self.served.lock().unwrap_or_else(PoisonError::into_inner) = Some(served);
    }

    /// The usage as `--json` prints it. The bytes, the proxied renders and the proxied hosts are the run's own (see `run`).
    pub(crate) fn json(&self, run: &Fallback) -> Value {
        let n = |c: &AtomicU64| c.load(Relaxed);
        let route = self.served.lock().unwrap_or_else(PoisonError::into_inner).map(Served::name);
        json!({
            "pages": n(&self.pages),
            "browser_retry": self.browser_retry.load(Relaxed),
            "plain_refusals": n(&self.plain_refusals),
            "browser_requests": n(&self.browser_requests),
            "route": route,
            "bytes": {
                "direct": run.bytes(false),
                "proxy": run.bytes(true),
                "proxy_wire": run.proxy_wire().json(),
                "proxy_render_wire": run.render_wire().json(),
            },
            "proxied_renders": run.renders(),
            "proxied_hosts": run.hosts(),
            "jev": { "requests": n(&self.jev_requests), "input_tokens": n(&self.jev_tokens), "capped": self.jev_capped.load(Relaxed) },
            "clef": { "requests": n(&self.clef_requests), "input_tokens": n(&self.clef_tokens), "images": n(&self.clef_images) },
        })
    }
}

#[derive(Debug, Default)]
pub(crate) struct Answers {
    pub(crate) answers: HashMap<String, Value>,
    pub(crate) input_tokens: u64,
    pub(crate) requests: usize,
}

impl Answers {
    pub(crate) fn label(&self) -> String {
        format!("jev({} req, {} tok)", self.requests, self.input_tokens)
    }

    pub(crate) fn noul(&self, id: &str) -> Option<f64> {
        self.answers.get(id)?.get("noul")?.as_f64()
    }

    pub(crate) fn probabilities(&self, id: &str) -> Option<HashMap<String, f64>> {
        let p = self.answers.get(id)?.get("probabilities")?.as_object()?;
        Some(p.iter().filter_map(|(k, v)| Some((k.clone(), v.as_f64()?))).collect())
    }

    pub(crate) fn choice(&self, id: &str) -> Option<(String, f64)> {
        let a = self.answers.get(id)?;
        Some((a.get("choice")?.as_str()?.to_string(), a.get("confidence").and_then(Value::as_f64).unwrap_or(0.0)))
    }
}

pub(crate) fn noul(instructions: impl Into<String>) -> Value {
    json!({ "type": "noul", "instructions": instructions.into() })
}

pub(crate) fn choice(instructions: &str, criteria: Value) -> Value {
    json!({ "type": "choice", "instructions": instructions, "criteria": criteria })
}

/// `JURL_JEV_URL`: another server with Jev's contract (a self-hosted model), when set and not empty.
pub(crate) fn custom_jev_url() -> Option<String> {
    non_empty(std::env::var("JURL_JEV_URL").ok())
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.filter(|u| !u.trim().is_empty())
}

/// Jev's endpoint, or the one in `JURL_JEV_URL`.
pub(crate) fn jev_url() -> String {
    custom_jev_url().unwrap_or_else(|| JEV_URL.to_string())
}

const JEV_URL: &str = "https://api.typesafe.ai/v1/systemone";

pub(crate) async fn jev(client: &Client, key: &str, state: Value, questions: Map<String, Value>) -> Result<Answers> {
    let body = json!({ "state": state, "model": JEV_MODEL, "questions": questions });
    let v = post(client, &jev_url(), key, &body).await?;
    let a = parse(&v);
    USAGE.jev(&a);
    Ok(a)
}

pub(crate) async fn clef(
    client: &Client,
    account: &str,
    token: &str,
    state: Value,
    questions: Map<String, Value>,
    images: Vec<String>,
) -> Result<Answers> {
    let url = format!("https://api.cloudflare.com/client/v4/accounts/{account}/ai/run/@cf/cloudflare/{CLEF_MODEL}");
    let mut body = json!({ "model": CLEF_MODEL, "state": state, "questions": questions });
    if !images.is_empty() {
        body["images"] = json!(&images);
    }
    let v = post(client, &url, token, &body).await?;
    let a = clef_answers(&v);
    USAGE.clef(&a, images.len());
    Ok(a)
}

/// Workers AI wraps the model's reply in `result`; its usage may sit inside it or beside it.
fn clef_answers(v: &Value) -> Answers {
    let mut a = parse(v.get("result").unwrap_or(v));
    if a.input_tokens == 0 {
        a.input_tokens = v.pointer("/usage/input_tokens").and_then(Value::as_u64).unwrap_or(0);
    }
    a
}

fn parse(v: &Value) -> Answers {
    let answers = v
        .get("answers")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let input_tokens = v.pointer("/usage/input_tokens").and_then(Value::as_u64).unwrap_or(0);
    Answers { answers, input_tokens, requests: 1 }
}

/// Jev or Clef couldn't be asked (a bad key, no credits, the API down): never mistaken for a page with nothing on it.
#[derive(Debug)]
struct ApiError(String);

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ApiError {}

pub(crate) fn is_api_error(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<ApiError>())
}

/// Plain http to another host: anyone on the network path could read a key sent there.
pub(crate) fn plain_http_off_loopback(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    let loopback = match u.host() {
        Some(url::Host::Domain(d)) => d == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    u.scheme() == "http" && !loopback
}

/// POST with a short backoff on 429/529, honouring `Retry-After`.
async fn post(client: &Client, url: &str, bearer: &str, body: &Value) -> Result<Value> {
    if !bearer.is_empty() && plain_http_off_loopback(url) {
        let msg = format!("not sending a key over plain http to {url}: use https, or localhost");
        return Err(ApiError(msg).into());
    }
    let mut attempt = 0;
    loop {
        let mut req = client.post(url).json(body);
        if !bearer.is_empty() {
            req = req.bearer_auth(bearer);
        }
        let res = req.send().await.map_err(|e| ApiError(format!("{url}: {e}")))?;
        let status = res.status();
        if status.is_success() {
            // A cut-off or garbled reply is a failed call; --follow would otherwise read it as a page with no answer.
            let text = res.text().await.map_err(|e| ApiError(format!("{url}: reading the reply: {e}")))?;
            return parse_reply(url, &text);
        }
        let retryable = status == StatusCode::TOO_MANY_REQUESTS || status.as_u16() == 529;
        if retryable && attempt < MAX_RETRIES {
            let wait = res
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()?.parse::<f64>().ok())
                .map_or(RETRY_BASE * 2u32.pow(attempt), Duration::from_secs_f64);
            tokio::time::sleep(wait.min(RETRY_CAP)).await;
            attempt += 1;
            continue;
        }
        let text = res.text().await.unwrap_or_default();
        return Err(ApiError(format!("{url} → HTTP {status}: {}", snippet(&text))).into());
    }
}

/// A 200's body as JSON. One that doesn't parse is an API failure, not a page with nothing on it.
fn parse_reply(url: &str, text: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|e| ApiError(format!("{url}: bad reply ({e}): {}", snippet(text))).into())
}

/// The start of a reply, for an error message.
pub(crate) fn snippet(text: &str) -> String {
    text.chars().take(SNIPPET_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_usage_names_the_route_the_answer_was_served_by() {
        use crate::fetch::Route;
        let usage = Usage::new();
        let run = Fallback::default();
        assert_eq!(usage.json(&run)["route"], Value::Null, "no page read: no route");
        usage.record_route(Served { route: Route::Stealth, rendered: true });
        assert_eq!(usage.json(&run)["route"], "stealth+render");
        usage.record_route(Served { route: Route::Proxy, rendered: true });
        assert_eq!(usage.json(&run)["route"], "proxy+render");
        usage.record_route(Served { route: Route::Browser, rendered: false });
        assert_eq!(usage.json(&run)["route"], "browser");
        usage.record_route(Served { route: Route::Impersonate, rendered: false });
        assert_eq!(usage.json(&run)["route"], "impersonate");
        usage.record_route(Served { route: Route::ImpersonatePreview, rendered: false });
        assert_eq!(usage.json(&run)["route"], "impersonate-preview");
        usage.record_route(Served { route: Route::Direct, rendered: false });
        assert_eq!(usage.json(&run)["route"], "direct");
    }

    #[test]
    fn the_usage_reports_the_wire_bytes_the_run_measured_through_the_proxy() {
        let u = Usage::new();
        let run = Fallback::with(Some("http://user:s3cret@proxy.test:8080"), false);
        run.count_render_wire(crate::meter::Wire { up: 11, down: 22 });
        let bytes = &u.json(&run)["bytes"];
        assert_eq!(bytes["proxy_wire"], json!({ "up": 11, "down": 22 }));
        assert_eq!(bytes["proxy_render_wire"], json!({ "up": 11, "down": 22 }));
        assert_eq!(bytes["proxy"], json!(0), "the decoded body count is kept as it was");
    }

    #[test]
    fn usage_adds_up_jev_and_clef() {
        let u = Usage::new();
        u.pages.fetch_add(2, Relaxed);
        u.jev(&parse(&json!({ "answers": {}, "usage": { "input_tokens": 1200 } })));
        u.jev(&Answers { requests: 3, input_tokens: 800, ..Answers::default() });
        u.clef(&clef_answers(&json!({ "result": { "answers": {}, "usage": { "input_tokens": 90 } } })), 1);
        u.clef(&clef_answers(&json!({ "result": { "answers": {} }, "usage": { "input_tokens": 70 } })), 1);
        assert_eq!(
            u.json(&Fallback::default()),
            json!({
                "pages": 2,
                "browser_retry": false,
                "plain_refusals": 0,
                "browser_requests": 0,
                "route": null,
                "bytes": {
                    "direct": 0,
                    "proxy": 0,
                    "proxy_wire": { "up": 0, "down": 0 },
                    "proxy_render_wire": { "up": 0, "down": 0 },
                },
                "proxied_renders": 0,
                "proxied_hosts": [],
                "jev": { "requests": 4, "input_tokens": 2000, "capped": false },
                "clef": { "requests": 2, "input_tokens": 160, "images": 2 },
            })
        );
    }

    #[test]
    fn usage_says_when_the_jev_cap_stopped_the_search() {
        let u = Usage::new();
        assert_eq!(u.json(&Fallback::default())["jev"]["capped"], false);
        u.jev_capped.store(true, Relaxed);
        assert_eq!(u.json(&Fallback::default())["jev"]["capped"], true);
    }

    #[test]
    fn jurl_jev_url_counts_only_when_not_empty() {
        assert_eq!(non_empty(None), None);
        assert_eq!(non_empty(Some(String::new())), None);
        assert_eq!(non_empty(Some("  ".into())), None);
        let url = "http://127.0.0.1:8000/v1/systemone";
        assert_eq!(non_empty(Some(url.into())).as_deref(), Some(url));
    }

    #[test]
    fn a_key_goes_only_over_https_or_to_loopback() {
        for url in [
            "https://api.typesafe.ai/v1/systemone",
            "https://10.0.0.5:8000/v1",
            "http://127.0.0.1:8000/v1/systemone",
            "http://127.0.0.2:8000/v1",
            "http://localhost:18100/v1",
            "http://LOCALHOST:8000/v1",
            "http://[::1]:8000/v1",
            "not a url", // unparseable: reqwest fails it before sending
        ] {
            assert!(!plain_http_off_loopback(url), "{url}");
        }
        for url in [
            "http://10.0.0.5:8000/v1/systemone",
            "http://example.com/v1",
            "http://localhost.example.com/v1",
            "http://127.0.0.1.nip.io/v1",
            "http://[2001:db8::1]:8000/v1",
        ] {
            assert!(plain_http_off_loopback(url), "{url}");
        }
    }

    #[test]
    fn a_reply_that_does_not_parse_is_an_api_error() {
        let e = parse_reply("https://x/v1", "{\"answers\":").unwrap_err();
        assert!(is_api_error(&e), "{e:#}");
        assert!(parse_reply("https://x/v1", r#"{"answers":{}}"#).is_ok());
    }

    #[tokio::test]
    async fn a_reply_cut_off_mid_body_is_an_api_error() {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/systemone", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            // Read the whole request first, so closing the socket doesn't reset the connection.
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut len = 0;
            for line in r.by_ref().lines().map_while(Result::ok) {
                if line.is_empty() {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = n.trim().parse().unwrap();
                }
            }
            r.read_exact(&mut vec![0; len]).unwrap();
            // Promises 100 bytes, sends 10, then closes.
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{\"answers\"").unwrap();
        });
        let e = post(&Client::new(), &url, "", &json!({})).await.unwrap_err();
        assert!(is_api_error(&e), "{e:#}");
        assert!(format!("{e:#}").contains("reading the reply"), "{e:#}");
    }

    #[tokio::test]
    async fn a_refused_model_request_is_final_and_asked_once() {
        // Jev and Clef are not pages: a 403 is an error at once, and nothing asks again with a browser's fingerprint.
        let replies = vec![Some(crate::fetch::test_server::reply("403 Forbidden", "", b""))];
        let (url, served) = crate::fetch::test_server::serve_replies(replies);
        let e = post(&crate::fetch::test_server::client(), &url, "", &json!({})).await.unwrap_err();
        assert!(format!("{e:#}").contains("HTTP 403 Forbidden"), "{e:#}");
        assert_eq!(served.count(), 1);
    }
}
