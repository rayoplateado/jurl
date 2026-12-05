//! Rungs A and B of the read ladder, just before the stealth browser.
//!
//! Rung A (`impersonate`) asks for a page with Safari's TLS and HTTP/2 fingerprint and headers, and no other User-Agent. A
//! bot check that answers that request with a scripted shell is solved offline (see `challenge.rs`), and the navigation its
//! scripts asked for is made through the same Safari client. Rung B (`impersonate-preview`) does the same, and then, as
//! sharp-search does, retries as the link previews of Slack and iMessage: some sites serve those agents where they refuse a
//! browser. Neither rung counts a block or challenge page as the page: [`crate::block::looks_real`] decides.
//!
//! The rungs are tried only for a page the earlier rungs refused, and only when `JURL_RUNG_IMPERSONATE` and
//! `JURL_RUNG_IMPERSONATE_PREVIEW` are not `0`. A read through the fallback proxy is the proxy's answer, as it is for the
//! browser retry, so the impersonate rungs are not tried for it: they would go direct.
//!
//! Every request here goes through the run's address guard (`reach::check` before each hop and the guarded client's
//! resolver), so a redirect to localhost or a LAN address is refused as it is on the other rungs. The solver's replay is a
//! request of this module too.

use std::{sync::LazyLock, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use reqwest::{StatusCode, cookie::CookieStore};
use url::Url;

use crate::{
    block,
    challenge::{self, Solver, Step},
    fetch::{self, Page, Retry, Route},
    reach::{self, NotPublic},
};

/// The link previews sharp-search retries as, in its order: Slack's, then iMessage's (which also names Facebook's and
/// Twitter's crawlers, as the agent string a site sees does).
const PREVIEW_AGENTS: &[&str] = &[
    "Slackbot-LinkExpanding 1.0 (+https://api.slack.com/robots)",
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_11_1) AppleWebKit/601.2.4 (KHTML, like Gecko) Version/9.0.1 Safari/601.2.4 facebookexternalhit/1.1 Facebot Twitterbot/1.0",
];

/// The 4a+4b budget a run gets when `JURL_RUNG_IMPERSONATE_BUDGET_MS` says nothing else.
const DEFAULT_BUDGET_MS: u64 = 4_000;

/// The two rungs' settings for a run, the offline solver when the run has one, and the time both rungs may take together.
#[derive(Clone, Copy)]
pub(crate) struct Rung<'a> {
    pub(crate) impersonate: bool,
    pub(crate) preview: bool,
    pub(crate) solver: Option<&'a Solver>,
    pub(crate) budget: Duration,
}

impl<'a> Rung<'a> {
    /// The rungs a run is set up with: both on unless `JURL_RUNG_IMPERSONATE` or `JURL_RUNG_IMPERSONATE_PREVIEW` is `0`;
    /// together they get `JURL_RUNG_IMPERSONATE_BUDGET_MS` milliseconds (4000 when unset or invalid).
    pub(crate) fn for_run(solver: Option<&'a Solver>) -> Self {
        let env = |name: &str| std::env::var(name).ok();
        Rung {
            impersonate: rung_on(env("JURL_RUNG_IMPERSONATE").as_deref()),
            preview: rung_on(env("JURL_RUNG_IMPERSONATE_PREVIEW").as_deref()),
            solver,
            budget: Duration::from_millis(budget_ms(env("JURL_RUNG_IMPERSONATE_BUDGET_MS").as_deref())),
        }
    }

    /// Both rungs off, for a test or a read that has none.
    #[cfg(test)]
    pub(crate) const fn off() -> Self {
        Rung { impersonate: false, preview: false, solver: None, budget: Duration::from_millis(DEFAULT_BUDGET_MS) }
    }
}

/// Whether a rung's switch leaves it on: only the exact value `0` turns it off, as `JURL_PUBLIC_ONLY=1` turns a setting on.
pub(crate) fn rung_on(value: Option<&str>) -> bool {
    !value.is_some_and(|v| v.trim() == "0")
}

/// The budget for both rungs, in milliseconds: a positive integer from the setting, or the 4000 ms default. A missing,
/// empty, non-numeric or zero value is the default.
pub(crate) fn budget_ms(value: Option<&str>) -> u64 {
    value.and_then(|v| v.trim().parse::<u64>().ok()).filter(|ms| *ms > 0).unwrap_or(DEFAULT_BUDGET_MS)
}

/// What one request of a rung gave, before the page is judged.
struct Sent {
    url: Url,
    status: StatusCode,
    content_type: String,
    body: Vec<u8>,
}

/// What became of one rung's attempt: a page with content, a page too sparse to count (kept so rung B can compare the
/// agents' pages with it), or a failure.
enum Attempt {
    Real { page: Page, text: usize },
    Sparse { text: usize },
    Failed,
}

impl Attempt {
    fn weight(&self) -> usize {
        match self {
            Attempt::Real { text, .. } | Attempt::Sparse { text } => *text,
            Attempt::Failed => 0,
        }
    }
}

/// Tries rungs A and B for `url`, a page the rungs before them refused. Some(page) when one of them found real content;
/// None when they did not, and the caller goes on to the stealth sidecar.
pub(crate) async fn read(url: &str, max: usize, retry: Retry<'_>) -> Result<Option<Page>> {
    let Some(rung) = retry.rung else { return Ok(None) };
    if !rung.impersonate && !rung.preview {
        return Ok(None);
    }
    let budget = rung.budget;
    match tokio::time::timeout(budget, read_within(url, max, retry, rung)).await {
        Ok(result) => result,
        Err(_) => {
            if retry.timing {
                eprintln!("jurl: {url}: the impersonate rungs used their {} ms budget", budget.as_millis());
            }
            Ok(None)
        }
    }
}

/// [`read`] without the budget wrapper: rung 4a, then 4b when 4a did not find real content.
async fn read_within(url: &str, max: usize, retry: Retry<'_>, rung: Rung<'_>) -> Result<Option<Page>> {
    let page_url = Url::parse(url).with_context(|| format!("{url} is not a URL"))?;

    // Rung A. A page it really found ends the ladder; a sparse page is kept for rung B to beat.
    let mut first: Option<Attempt> = None;
    if rung.impersonate {
        first = Some(attempt(&page_url, max, retry, rung, None).await?);
        match first.take() {
            Some(Attempt::Real { page, .. }) => return Ok(Some(done(page, Route::Impersonate, retry))),
            other => first = other,
        }
    }

    // Rung B: the same attempt, then Slack's and iMessage's link previews. With rung A already tried, the first attempt is
    // reused: the same Safari request is not sent twice.
    if rung.preview {
        if first.is_none() {
            first = Some(attempt(&page_url, max, retry, rung, None).await?);
        }
        match first.take() {
            Some(Attempt::Real { page, .. }) => return Ok(Some(done(page, Route::ImpersonatePreview, retry))),
            other => first = other,
        }
        let baseline = first.as_ref().map(Attempt::weight).unwrap_or(0);
        for agent in PREVIEW_AGENTS {
            if let Attempt::Real { page, text } = attempt(&page_url, max, retry, rung, Some(agent)).await?
                && text > baseline
            {
                return Ok(Some(done(page, Route::ImpersonatePreview, retry)));
            }
        }
    }
    Ok(None)
}

/// Sets the page's route and says the rung on stderr under `-t`.
fn done(mut page: Page, route: Route, retry: Retry<'_>) -> Page {
    page.route = route;
    if retry.timing
        && let Some(host) = page.url.host_str()
    {
        eprintln!("jurl: {host}: read with {}", route.name());
    }
    page
}

/// One rung's attempt at `page_url`: a Safari read, the offline solver when the reply is a challenge, and then the judge
/// (`block::looks_real`). `agent` names a preview User-Agent for rung B; rung A passes none.
async fn attempt(page_url: &Url, max: usize, retry: Retry<'_>, rung: Rung<'_>, agent: Option<&str>) -> Result<Attempt> {
    let headers = accept_headers(retry);
    let sent = match send(page_url, max, retry, &headers, agent, "GET", None).await {
        Ok(sent) => sent,
        Err(e) if reach::refused(e.as_ref()) => return Err(e),
        Err(e) => {
            if retry.timing {
                eprintln!("jurl: {page_url}: the {} request failed: {e:#}", agent.unwrap_or("Safari"));
            }
            return Ok(Attempt::Failed);
        }
    };
    judge(page_url, max, retry, rung, agent, sent).await
}

/// The Accept header of a page request, as the plain client sends it (the run's markdown or HTML preference).
fn accept_headers(retry: Retry<'_>) -> Vec<(&'static str, String)> {
    vec![("accept", fetch::page_accept(retry.markdown).to_string())]
}

/// Judges one Safari reply: a challenge is solved and its navigation replayed; a real page is Real; a sparse one stays
/// Sparse; a refusal is Failed. The solver is only asked when the reply looks like a challenge.
async fn judge(
    page_url: &Url,
    max: usize,
    retry: Retry<'_>,
    rung: Rung<'_>,
    agent: Option<&str>,
    sent: Sent,
) -> Result<Attempt> {
    let challenge_page = block::detect(sent.status, &sent.content_type, &sent.body).is_some()
        || (block::is_challenge(&sent.content_type, &sent.body)
            && (challenge::likely(sent.status) || fetch::gave_page(sent.status)));
    if challenge_page {
        if let Some(why) = block::solver_cannot_pass(&sent.content_type, &sent.body) {
            if retry.timing {
                eprintln!("jurl: {page_url}: the challenge ({why}) cannot be solved offline; skipping the solver");
            }
            return Ok(Attempt::Failed);
        }
        if let Some(solver) = rung.solver {
            let rounds = if agent.is_some() { 1 } else { 2 };
            if let Some(attempt) = solve_and_replay(page_url, max, retry, solver, agent, sent, rounds).await? {
                return Ok(attempt);
            }
        }
        return Ok(Attempt::Failed);
    }
    if !fetch::gave_page(sent.status) {
        return Ok(Attempt::Failed);
    }
    let text = block::text_len(&sent.content_type, &sent.body);
    if block::looks_real(sent.status, &sent.content_type, &sent.body) {
        let page = fetch::to_page(sent.url, sent.status, &sent.content_type, &sent.body);
        Ok(Attempt::Real { page, text })
    } else {
        Ok(Attempt::Sparse { text })
    }
}

/// Solves the challenge in `sent` and replays what its scripts asked for, up to two rounds, through the Safari client. The
/// reply to the replay is judged as `attempt` judges any response: a real page wins, another challenge is solved again, and
/// a plain refusal ends it.
async fn solve_and_replay(
    page_url: &Url,
    max: usize,
    retry: Retry<'_>,
    solver: &Solver,
    agent: Option<&str>,
    mut sent: Sent,
    rounds: usize,
) -> Result<Option<Attempt>> {
    for _ in 0..rounds {
        let html = fetch::decode(&sent.content_type, &sent.body);
        let Some(solved) = solver.solve(&sent.url, &html, retry.timing).await else { return Ok(None) };
        for cookie in &solved.cookies {
            // The solver only reports name=value; the path is the page's.
            retry.cookies.add_cookie_str(&format!("{cookie}; Path=/"), &sent.url);
        }
        let mut cookie_only = false;
        let step = match solved.step {
            Some(step) => step,
            None => {
                if solved.cookies.is_empty() {
                    return Ok(None);
                }
                // A cookie-only challenge (a clearance): ask for the same page again with it.
                cookie_only = true;
                Step { method: "GET".into(), url: sent.url.clone(), body: None, content_type: None }
            }
        };
        let mut headers = accept_headers(retry);
        // The navigation a browser makes from the challenge page carries that page as the referrer, and a form's POST
        // also names the origin. Some challenge endpoints check either.
        headers.push(("referer", sent.url.as_str().to_string()));
        if step.method == "POST" {
            headers.push(("origin", sent.url.origin().ascii_serialization()));
        }
        let replayed = match send(
            &step.url,
            max,
            retry,
            &headers,
            agent,
            &step.method,
            step.body.as_ref().map(|body| {
                (step.content_type.as_deref().unwrap_or("application/x-www-form-urlencoded"), body.clone())
            }),
        )
        .await
        {
            Ok(sent) => sent,
            Err(e) if reach::refused(e.as_ref()) => return Err(e),
            Err(e) => {
                if retry.timing {
                    eprintln!("jurl: {page_url}: the solved challenge's navigation failed: {e:#}");
                }
                return Ok(None);
            }
        };
        if block::detect(replayed.status, &replayed.content_type, &replayed.body).is_none()
            && fetch::gave_page(replayed.status)
            && block::looks_real(replayed.status, &replayed.content_type, &replayed.body)
        {
            let page = fetch::to_page(replayed.url.clone(), replayed.status, &replayed.content_type, &replayed.body);
            let text = block::text_len(&replayed.content_type, &replayed.body);
            return Ok(Some(Attempt::Real { page, text }));
        }
        if block::detect(replayed.status, &replayed.content_type, &replayed.body).is_none() {
            // The navigation gave a page, but not content enough to count (or a refusal): the rung is done.
            return Ok(None);
        }
        if !block::is_challenge(&replayed.content_type, &replayed.body) {
            return Ok(None);
        }
        // A clearance cookie that did not clear the challenge will not clear it by being sent again.
        if cookie_only {
            return Ok(None);
        }
        sent = replayed;
    }
    Ok(None)
}

/// One request with the Safari client, following redirects here so each hop is checked and carries the run's cookies.
/// `agent` is rung B's preview User-Agent; None sends Safari's own, which the emulation profile sets.
async fn send(
    url: &Url,
    max: usize,
    retry: Retry<'_>,
    headers: &[(&str, String)],
    agent: Option<&str>,
    method: &str,
    body: Option<(&str, String)>,
) -> Result<Sent> {
    if crate::frozen::replaying() {
        return Err(crate::frozen::no_network(url.as_str()));
    }
    let client = safari_for(retry.reach)?;
    let mut target = url.clone();
    let mut method = method.to_string();
    let mut body = body;
    for _ in 0..=reach::MAX_REDIRECTS {
        reach::check(&target, retry.reach).await?;
        if retry.fallback.uses(&target) {
            bail!("{target}: on the fallback proxy, which the impersonate rungs do not use");
        }
        let mut request = if method == "POST" { client.post(target.as_str()) } else { client.get(target.as_str()) };
        for (name, value) in headers {
            request = request.header(*name, value.as_str());
        }
        if let Some(agent) = agent {
            request = request.header(wreq::header::USER_AGENT, agent);
        }
        if let Some((content_type, body)) = &body {
            request = request.header(wreq::header::CONTENT_TYPE, *content_type).body(body.clone());
        }
        if let Some(cookie) = retry.cookies.cookies(&target) {
            request = request.header(wreq::header::COOKIE, cookie);
        }
        let res = match request.send().await {
            Ok(res) => res,
            Err(e) if reach::refused(&e) => return Err(NotPublic.into()),
            Err(e) => return Err(anyhow::Error::new(e).context(format!("fetching {target} with a Safari fingerprint"))),
        };
        retry.cookies.set_cookies(&mut res.headers().get_all(wreq::header::SET_COOKIE).iter(), &target);
        let status = res.status();
        let location = res.headers().get(wreq::header::LOCATION).and_then(|v| v.to_str().ok()).map(str::to_string);
        let next = match status.as_u16() {
            301 | 302 | 303 | 307 | 308 => location.and_then(|location| target.join(&location).ok()),
            _ => None,
        };
        if let Some(next) = next {
            if status == StatusCode::SEE_OTHER || (method == "POST" && matches!(status.as_u16(), 301 | 302)) {
                method = "GET".to_string();
                body = None;
            }
            target = next;
            continue;
        }
        let content_type =
            res.headers().get(wreq::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        let Some(bytes) = fetch::read_stream_capped(res.content_length(), res.bytes_stream(), max).await? else {
            bail!("{target}: page larger than {}", fetch::size_label(max));
        };
        retry.fallback.count(false, bytes.len());
        return Ok(Sent { url: target, status, content_type, body: bytes });
    }
    bail!("{url}: too many redirects")
}

/// The Safari client of a run with `reach`: a private run's unguarded one, or the guarded one that resolves only public
/// addresses.
fn safari_for(reach: &reach::Reach) -> Result<wreq::Client> {
    let shared = match reach {
        reach::Reach::Private => &SAFARI,
        reach::Reach::Public { .. } => &GUARDED_SAFARI,
    };
    shared.as_ref().cloned().map_err(|e| anyhow!("{e}"))
}

fn safari_builder() -> wreq::ClientBuilder {
    wreq::Client::builder()
        .emulation(wreq_util::Emulation::Safari26_4)
        .default_headers(fetch::browser_language_headers())
        .timeout(crate::HTTP_TIMEOUT)
        .pool_idle_timeout(crate::POOL_IDLE_TIMEOUT)
}

/// The Safari client, built on first use and shared. It follows no redirects: [`send`] follows them so each hop is checked
/// and carries the run's cookies. The tests' loopback servers are reached directly.
static SAFARI: LazyLock<std::result::Result<wreq::Client, String>> = LazyLock::new(|| {
    let builder = safari_builder().redirect(wreq::redirect::Policy::none());
    #[cfg(test)]
    let builder = builder.no_proxy();
    builder.build().map_err(|e| format!("building the Safari client: {e}"))
});

/// The Safari client of a public run: every connection is checked by the resolver, as the guarded browser client's are.
static GUARDED_SAFARI: LazyLock<std::result::Result<wreq::Client, String>> = LazyLock::new(|| {
    let builder = safari_builder()
        .redirect(wreq::redirect::Policy::none())
        .dns_resolver(reach::GlobalOnly::new(reach::proxy_hosts(env_var)));
    #[cfg(test)]
    let builder = builder.no_proxy();
    builder.build().map_err(|e| format!("building the guarded Safari client: {e}"))
});

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, net::IpAddr};

    use super::*;
    use crate::{
        fallback::Fallback,
        fetch::{
            Memo,
            test_server::{PRIVATE, reply, serve_routed},
        },
    };

    /// A page with enough text to be real.
    fn real_page() -> Vec<u8> {
        reply(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            format!("<html><body><p>{}</p></body></html>", "real content ".repeat(30)).as_bytes(),
        )
    }

    /// A 403 that is not a challenge page: the plain and browser rungs are refused, and the impersonate rungs get their
    /// own answer.
    fn refused() -> Vec<u8> {
        reply("403 Forbidden", "Content-Type: text/html\r\n", b"<html><body>denied</body></html>")
    }

    /// A challenge type the offline solver cannot pass (an external script and a Cloudflare marker).
    fn cloudflare_page() -> Vec<u8> {
        reply(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            br#"<html><head><title>Just a moment...</title><script src="/cdn-cgi/challenge-platform/x.js"></script></head><body><script>location.reload()</script></body></html>"#,
        )
    }

    /// A sparse inline challenge the solver may try.
    fn inline_challenge_page() -> Vec<u8> {
        reply(
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\n",
            br#"<html><body><script>location.href = "/solved"</script></body></html>"#,
        )
    }

    /// A retry with `rung` and the browser retry on, for a private test run.
    fn retry_with<'a>(memo: &'a Memo, rung: Option<Rung<'a>>) -> Retry<'a> {
        static NO_COOKIES: LazyLock<reqwest::cookie::Jar> = LazyLock::new(Default::default);
        static NO_FALLBACK: LazyLock<Fallback> = LazyLock::new(Fallback::new);
        Retry {
            on: true,
            memo,
            timing: false,
            reach: &PRIVATE,
            cookies: &NO_COOKIES,
            stealth: None,
            fallback: &NO_FALLBACK,
            markdown: true,
            rung,
        }
    }

    fn ua_of(head: &str) -> &str {
        head.lines().find(|line| line.to_ascii_lowercase().starts_with("user-agent:")).unwrap_or_default()
    }

    #[test]
    fn the_budget_is_a_positive_integer_or_four_seconds() {
        assert_eq!(budget_ms(None), 4_000);
        assert_eq!(budget_ms(Some("")), 4_000);
        assert_eq!(budget_ms(Some("0")), 4_000);
        assert_eq!(budget_ms(Some("lots")), 4_000);
        assert_eq!(budget_ms(Some(" 2500 ")), 2_500);
        assert_eq!(budget_ms(Some("4000")), 4_000);
    }

    #[test]
    fn only_zero_turns_a_rung_off() {
        assert!(rung_on(None));
        assert!(rung_on(Some("1")));
        assert!(rung_on(Some("true")));
        assert!(!rung_on(Some("0")));
        assert!(!rung_on(Some(" 0 ")));
    }

    #[tokio::test]
    async fn rung_a_reads_with_safari_and_saves_the_browser_launch() {
        let (base, served) = serve_routed(|head| {
            Some(if head.contains("Safari/") && !head.contains("Chrome/") { real_page() } else { refused() })
        });
        let memo = Memo::default();
        let retry = retry_with(
            &memo,
            Some(Rung { impersonate: true, preview: true, solver: None, budget: Duration::from_secs(4) }),
        );
        let page = fetch::fetch(&format!("{base}/page"), retry).await.expect("the page");
        assert_eq!(page.route, Route::Impersonate);
        assert_eq!(served.count(), 3, "plain, browser, Safari");
        assert!(ua_of(&served.heads()[2]).contains("Safari/"), "{}", served.heads()[2]);
        assert!(!ua_of(&served.heads()[2]).contains("Chrome/"));
    }

    #[tokio::test]
    async fn rung_b_reads_as_slacks_link_preview_after_rung_a_fails() {
        let (base, served) =
            serve_routed(|head| Some(if head.contains("Slackbot-LinkExpanding") { real_page() } else { refused() }));
        let memo = Memo::default();
        let retry = retry_with(
            &memo,
            Some(Rung { impersonate: true, preview: true, solver: None, budget: Duration::from_secs(4) }),
        );
        let page = fetch::fetch(&format!("{base}/page"), retry).await.expect("the page");
        assert_eq!(page.route, Route::ImpersonatePreview);
        assert_eq!(served.count(), 4, "plain, browser, Safari, Slack");
        assert!(ua_of(&served.heads()[3]).contains("Slackbot"), "{}", served.heads()[3]);
    }

    #[tokio::test]
    async fn each_switch_skips_its_own_rung() {
        let (base, served) =
            serve_routed(|head| Some(if head.contains("Slackbot-LinkExpanding") { real_page() } else { refused() }));
        let memo = Memo::default();
        // Both off: the existing rungs only, then the refusal.
        let off = retry_with(&memo, Some(Rung::off()));
        assert!(fetch::fetch(&format!("{base}/page"), off).await.is_err());
        assert_eq!(served.count(), 2, "plain and browser only");
        // A off, B on: B still makes the Safari read and then the previews.
        let memo = Memo::default();
        let preview = retry_with(
            &memo,
            Some(Rung { impersonate: false, preview: true, solver: None, budget: Duration::from_secs(4) }),
        );
        let page = fetch::fetch(&format!("{base}/page"), preview).await.expect("the page");
        assert_eq!(page.route, Route::ImpersonatePreview);
        assert_eq!(served.count(), 6, "plain, browser, Safari, Slack (then another run's plain and browser)");
    }

    #[tokio::test]
    async fn a_page_that_is_a_challenge_is_not_a_success() {
        let (base, _) = serve_routed(|_| Some(cloudflare_page()));
        let memo = Memo::default();
        let retry = retry_with(
            &memo,
            Some(Rung { impersonate: true, preview: true, solver: None, budget: Duration::from_secs(4) }),
        );
        let err = fetch::fetch(&format!("{base}/page"), retry).await.err().expect("not a page");
        assert!(format!("{err:#}").contains("bot-check"), "{err:#}");
    }

    #[tokio::test]
    async fn a_redirect_to_a_private_address_is_refused_after_the_first_hop() {
        let (base, served) = serve_routed(|_| {
            Some(reply("302 Found", "Location: http://10.0.0.1/secret\r\nContent-Type: text/html\r\n", b""))
        });
        let memo = Memo::default();
        let reach = reach::Reach::Public { allowed: HashSet::from([IpAddr::from([127, 0, 0, 1])]) };
        let retry = Retry { reach: &reach, ..retry_with(&memo, Some(Rung::off())) };
        let url = Url::parse(&format!("{base}/start")).expect("a URL");
        let err = send(&url, 1 << 20, retry, &[], None, "GET", None).await.err().expect("refused");
        assert!(reach::refused(err.as_ref()), "{err:#}");
        assert_eq!(served.count(), 1, "the private address was never connected to");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_hard_challenge_skips_the_solver() {
        use std::os::unix::fs::PermissionsExt;
        let (base, _) = serve_routed(|head| {
            Some(if head.contains("Safari/") && !head.contains("Chrome/") { cloudflare_page() } else { refused() })
        });
        let dir = std::env::temp_dir().join(format!("jurl-fast-fail-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let marker = dir.join("solver-ran");
        let bin = dir.join("lightpanda");
        std::fs::write(&bin, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).expect("a fake browser");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("runnable");
        let solver = Solver::new(Some(bin.to_string_lossy().into_owned()));
        let memo = Memo::default();
        let retry = retry_with(
            &memo,
            Some(Rung { impersonate: true, preview: false, solver: Some(&solver), budget: Duration::from_secs(4) }),
        );
        let started = std::time::Instant::now();
        let err = fetch::fetch(&format!("{base}/page"), retry).await.err().expect("refused");
        assert!(format!("{err:#}").contains("403"), "{err:#}");
        assert!(!marker.exists(), "the solver ran for a challenge it cannot pass");
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_budget_stops_a_slow_solver() {
        use std::os::unix::fs::PermissionsExt;
        let (base, _) = serve_routed(|head| {
            Some(if head.contains("Safari/") && !head.contains("Chrome/") {
                inline_challenge_page()
            } else {
                refused()
            })
        });
        let dir = std::env::temp_dir().join(format!("jurl-budget-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let bin = dir.join("lightpanda");
        std::fs::write(&bin, "#!/bin/sh\nsleep 2\n").expect("a fake browser");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("runnable");
        let solver = Solver::new(Some(bin.to_string_lossy().into_owned()));
        let memo = Memo::default();
        let retry = retry_with(
            &memo,
            Some(Rung { impersonate: true, preview: false, solver: Some(&solver), budget: Duration::from_millis(100) }),
        );
        let started = std::time::Instant::now();
        let err = fetch::fetch(&format!("{base}/page"), retry).await.err().expect("refused");
        assert!(format!("{err:#}").contains("403"), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_solved_challenge_is_replayed_and_read() {
        use std::os::unix::fs::PermissionsExt;
        let (base, served) = serve_routed(|head| {
            Some(if head.contains("GET /solved") {
                real_page()
            } else if head.contains("Safari/") && !head.contains("Chrome/") {
                inline_challenge_page()
            } else {
                refused()
            })
        });
        let dir = std::env::temp_dir().join(format!("jurl-impersonate-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let bin = dir.join("lightpanda");
        let dump = format!(
            "<html data-jurl-done='{{&quot;steps&quot;:[{{&quot;url&quot;:&quot;{base}/solved&quot;,&quot;method&quot;:&quot;GET&quot;}}],&quot;cookies&quot;:[]}}'></html>"
        );
        std::fs::write(&bin, format!("#!/bin/sh\ncat <<'EOF'\n{dump}\nEOF\n")).expect("a fake browser");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("runnable");
        let solver = Solver::new(Some(bin.to_string_lossy().into_owned()));
        let memo = Memo::default();
        let retry = retry_with(
            &memo,
            Some(Rung { impersonate: true, preview: false, solver: Some(&solver), budget: Duration::from_secs(4) }),
        );
        let page = fetch::fetch(&format!("{base}/page"), retry).await.expect("the page");
        assert_eq!(page.route, Route::Impersonate);
        assert!(page.body.contains("real content"));
        assert_eq!(served.count(), 4, "plain, browser, challenge, replay");
        assert!(served.heads()[3].starts_with("GET /solved"), "{}", served.heads()[3]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_rung_record_is_the_name_the_usage_uses() {
        assert_eq!(Route::Impersonate.name(), "impersonate");
        assert_eq!(Route::ImpersonatePreview.name(), "impersonate-preview");
        assert_eq!(Route::from_name("impersonate"), Route::Impersonate);
        assert_eq!(Route::from_name("impersonate-preview"), Route::ImpersonatePreview);
    }

    #[test]
    fn the_preview_agents_are_slacks_and_imessages_in_that_order() {
        assert!(PREVIEW_AGENTS[0].starts_with("Slackbot"));
        assert!(PREVIEW_AGENTS[1].contains("facebookexternalhit"));
    }
}
