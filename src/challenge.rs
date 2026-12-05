//! Offline challenge solving for the impersonate rungs.
//!
//! A bot check answers a real page with a scripted shell; the script computes a value and then navigates (usually a form
//! submit or a reload with a cookie). [`Solver`] runs those scripts in Lightpanda, the browser jurl already downloads for
//! pages that need JavaScript, with every request blocked: the harness in `challenge_harness.js` fakes the original URL's
//! location and cookies, intercepts the navigation, and reports it. jurl then makes that navigation itself through the
//! Safari-fingerprinted client, which every rung's request goes through.
//!
//! This follows sharp-search's design (MIT; see THIRD_PARTY.md): the scripts are untrusted, so the runtime has no file,
//! process or network access, and it runs under a time and a memory limit. Lightpanda exposes no such APIs to JavaScript;
//! the fetch is started with every http(s)/ws(s) URL blocked and private networks refused, the harness removes external
//! scripts, `--terminate-ms` stops the script, and a watchdog kills the browser if it passes the memory limit.

use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use scraper::{Html, Selector};
use serde_json::Value;
use tokio::process::Command;
use url::Url;

use crate::lightpanda;

/// The harness the page runs in.
const HARNESS: &str = include_str!("challenge_harness.js");

/// The most of a page the harness gets. Challenge shells are small; a page past this is not one.
const MAX_HTML: usize = 1 << 20;

/// How long the browser gets: the harness reports by 6 s, the browser starts in a fraction of that, and this leaves room
/// for a slow machine. A run past it is killed, and the rung goes on to the next one.
const SOLVE_TIMEOUT: Duration = Duration::from_secs(9);

/// The browser's hard JavaScript deadline, a little inside [`SOLVE_TIMEOUT`].
const TERMINATE_MS: u32 = 8_000;

/// The memory the browser may use before it is killed: sharp-search's limit, which leaves its runtime about 400 MB.
const MEMORY_LIMIT_KB: u64 = 768 * 1024;

/// A name for a harness file in the temporary directory: one per solve, so two pages solved at once do not share it.
static HARNESS_FILE: AtomicU64 = AtomicU64::new(0);

/// A navigation the page's scripts asked for, with the cookies they set. The method is GET or POST, the URL is absolute,
/// and the cookies are `name=value` pairs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) method: String,
    pub(crate) url: Url,
    pub(crate) body: Option<String>,
    pub(crate) content_type: Option<String>,
}

/// What a solved challenge asks jurl to do: a navigation and/or the cookies to carry into a retry of the page. A challenge
/// that only sets a cookie (a Cloudflare clearance) has no navigation, and the page is retried as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Solved {
    pub(crate) step: Option<Step>,
    pub(crate) cookies: Vec<String>,
}

/// A harness file that removes itself when the solve ends or is cancelled by the rung's budget.
struct HarnessFile(PathBuf);

impl Drop for HarnessFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The offline solver. It finds Lightpanda as a render does, and downloads the pinned release once if it is not there.
pub(crate) struct Solver {
    /// `JURL_LIGHTPANDA`, when the run names one.
    configured: Option<String>,
}

impl Solver {
    pub(crate) fn new(configured: Option<String>) -> Self {
        Solver { configured }
    }

    /// Solves the challenge on `page` with `html`. None when no browser is available, the browser failed, or the scripts
    /// asked for nothing. The page's HTML is cut to [`MAX_HTML`].
    pub(crate) async fn solve(&self, page: &Url, html: &str, timing: bool) -> Option<Solved> {
        let bin = match lightpanda::ensure(self.configured.clone()).await {
            Ok(bin) => bin,
            Err(e) => {
                note(timing, format!("{page}: the challenge cannot be solved offline: {e:#}"));
                return None;
            }
        };
        let harness = harness_for(page, html);
        let file = match write_harness(&harness) {
            Ok(path) => HarnessFile(path),
            Err(e) => {
                note(timing, format!("{page}: the challenge harness could not be written: {e}"));
                return None;
            }
        };
        let result = self.run(page, &bin, &file.0).await;
        match result {
            Ok(Some(solved)) => {
                note(
                    timing,
                    format!(
                        "{page}: the challenge was solved offline ({} step(s), {} cookie(s))",
                        solved.step.is_some() as usize,
                        solved.cookies.len()
                    ),
                );
                Some(solved)
            }
            Ok(None) => {
                note(timing, format!("{page}: the challenge's scripts asked for no step"));
                None
            }
            Err(e) => {
                note(timing, format!("{page}: the challenge could not be solved offline: {e:#}"));
                None
            }
        }
    }

    /// One lightpanda fetch of the harness. `stderr` is dropped: a challenge's script error is its own business.
    async fn run(&self, page: &Url, bin: &Path, harness: &Path) -> Result<Option<Solved>> {
        let mut command = Command::new(bin);
        command
            .args(["fetch", "--dump", "html", "--wait-ms", "7000", "--load-resources", "iframe"])
            .args([
                "--wait-script",
                "document.documentElement && document.documentElement.hasAttribute('data-jurl-done')",
            ])
            .args(["--terminate-ms", &TERMINATE_MS.to_string()])
            .args(["--block-private-networks"])
            .args(["--block-urls", "http://*", "--block-urls", "https://*"])
            .args(["--block-urls", "ws://*", "--block-urls", "wss://*"])
            .args(["--inject-script-file"])
            .arg(harness)
            .arg("data:text/html,<html><head></head><body></body></html>")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let child = command.spawn().with_context(|| format!("running {}", bin.display()))?;
        let pid = child.id();
        let done = Arc::new(AtomicBool::new(false));
        let watchdog = watchdog(pid, done.clone());
        let waited = tokio::time::timeout(SOLVE_TIMEOUT, child.wait_with_output()).await;
        done.store(true, Relaxed);
        watchdog.abort();
        let out = match waited {
            Ok(out) => out.with_context(|| format!("running {}", bin.display()))?,
            Err(_) => bail!("the challenge browser timed out"),
        };
        parse_dump(page, &out.stdout)
    }
}

/// Starts the thread that kills the browser when its resident memory passes [`MEMORY_LIMIT_KB`]. On a platform where the
/// process cannot be measured, it does nothing (the time limit still holds).
fn watchdog(pid: Option<u32>, done: Arc<AtomicBool>) -> tokio::task::JoinHandle<()> {
    tokio::task::spawn_blocking(move || {
        let Some(pid) = pid else { return };
        while !done.load(Relaxed) {
            match resident_kb(pid) {
                Some(kb) if kb > MEMORY_LIMIT_KB => {
                    kill(pid);
                    return;
                }
                // The browser is gone (and its pid may be reused): stop watching it.
                None => return,
                Some(_) => std::thread::sleep(Duration::from_millis(250)),
            }
        }
    })
}

/// The browser's resident memory in KiB, when the platform can say it.
fn resident_kb(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
        line.split_whitespace().nth(1)?.parse().ok()
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("ps").args(["-o", "rss=", "-p", &pid.to_string()]).output().ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// Kills the browser the watchdog found over its limit.
fn kill(pid: u32) {
    #[cfg(unix)]
    // SAFETY: `kill` takes a pid and a signal; the pid is the browser's, watched from its spawn to its wait, and SIGKILL
    // has no memory to invalidate in this process.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// The harness for `page`, with the URL and HTML embedded as JavaScript string literals.
fn harness_for(page: &Url, html: &str) -> String {
    let html = cut(html, MAX_HTML);
    let url = serde_json::to_string(page.as_str()).expect("a URL is a JSON string");
    let html = serde_json::to_string(html).expect("a page is a JSON string");
    HARNESS.replace("__JURL_URL__", &url).replace("__JURL_HTML__", &html)
}

/// `text` cut to at most `max` bytes, on a character boundary.
fn cut(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = 0;
    for (i, _) in text.char_indices() {
        if i > max {
            break;
        }
        end = i;
    }
    &text[..end]
}

/// Writes `harness` to a new private file in the temporary directory, and returns its path. `create_new` refuses a name
/// another process already made (or a symlink at it), and the file is readable only by its owner on Unix.
fn write_harness(harness: &str) -> io::Result<PathBuf> {
    for _ in 0..32 {
        let path = temp_path();
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(mut file) => {
                file.write_all(harness.as_bytes())?;
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("no temporary file name was free"))
}

/// The next harness file's path, in the temporary directory.
fn temp_path() -> PathBuf {
    let n = HARNESS_FILE.fetch_add(1, Relaxed);
    std::env::temp_dir().join(format!("jurl-challenge-{}-{n}.js", std::process::id()))
}

/// The result in a lightpanda dump: the harness writes it to `data-jurl-done` on `<html>`.
fn parse_dump(page: &Url, stdout: &[u8]) -> Result<Option<Solved>> {
    let dump = String::from_utf8_lossy(stdout);
    let document = Html::parse_document(&dump);
    let selector = Selector::parse("html").expect("a static selector");
    let Some(value) = document.select(&selector).next().and_then(|html| html.value().attr("data-jurl-done")) else {
        return Ok(None);
    };
    let value: Value = serde_json::from_str(value).context("the challenge's result is not JSON")?;
    let mut solved = Solved::default();
    for cookie in value["cookies"].as_array().into_iter().flatten() {
        if let Some(cookie) = cookie.as_str().filter(|c| valid_cookie(c)) {
            solved.cookies.push(cookie.to_string());
        }
    }
    if let Some(step) = value["steps"].as_array().and_then(|steps| steps.first())
        && let Some(step) = step_of(page, step)
    {
        solved.step = Some(step);
    }
    if solved.step.is_none() && solved.cookies.is_empty() {
        return Ok(None);
    }
    Ok(Some(solved))
}

/// A navigation from the harness, when it is one jurl may replay: an http(s) address on the page's own host, and GET or
/// POST. sharp-search refuses a navigation to another host for the same reason: the challenge is the host's, and jurl does
/// not follow a script to another site.
fn step_of(page: &Url, value: &Value) -> Option<Step> {
    let url = Url::parse(value["url"].as_str()?).ok()?;
    // The same host and port, as sharp-search's `netloc` check has it: a challenge is the page's own, and jurl does not
    // follow a script to another site or to another service on the same host.
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str() != page.host_str()
        || url.port_or_known_default() != page.port_or_known_default()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let method = value["method"].as_str()?.to_ascii_uppercase();
    if !matches!(method.as_str(), "GET" | "POST") {
        return None;
    }
    let body = value["body"].as_str().filter(|body| !body.is_empty()).map(str::to_string);
    let content_type = value["type"].as_str().filter(|t| !t.is_empty()).map(str::to_string);
    Some(Step { method, url, body, content_type })
}

/// Whether a `name=value` pair from the harness is safe to put in a Cookie header: a token name, and no control characters
/// or cookie separators in the value.
fn valid_cookie(cookie: &str) -> bool {
    let Some((name, value)) = cookie.split_once('=') else { return false };
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|b| b.is_ascii_graphic() && !b";,=\"'\\".contains(&b))
        && value.len() <= 4096
        && !value
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace() || matches!(b, b';' | b',' | b'"' | b'\\'))
}

/// Says `text` on stderr under `-t`.
fn note(timing: bool, text: String) {
    if timing {
        eprintln!("jurl: {text}");
    }
}

/// The statuses the solver is asked about. It is a conservative list: a 404 is not a challenge, and a page that merely
/// refused is not worth running a browser for.
pub(crate) fn likely(status: StatusCode) -> bool {
    crate::block::is_refusal(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).expect("a test URL")
    }

    #[test]
    fn a_dump_with_a_step_and_cookies_is_read() {
        let dump = r#"<html data-jurl-done="{&quot;steps&quot;:[{&quot;url&quot;:&quot;https://site.test/checked?x=1&quot;,&quot;method&quot;:&quot;GET&quot;,&quot;body&quot;:null,&quot;type&quot;:null}],&quot;cookies&quot;:[&quot;passed=1&quot;],&quot;errors&quot;:[]}"><body></body></html>"#;
        let page = url("https://site.test/checked");
        let solved = parse_dump(&page, dump.as_bytes()).expect("a dump").expect("a solution");
        assert_eq!(solved.step.as_ref().map(|s| s.url.as_str()), Some("https://site.test/checked?x=1"));
        assert_eq!(solved.step.as_ref().map(|s| s.method.as_str()), Some("GET"));
        assert_eq!(solved.cookies, ["passed=1"]);
    }

    #[test]
    fn a_navigation_to_another_host_or_method_is_refused() {
        let page = url("https://site.test/checked");
        let step =
            |url: &str, method: &str| serde_json::json!({ "url": url, "method": method, "body": null, "type": null });
        assert!(step_of(&page, &step("https://other.test/x", "GET")).is_none(), "another host");
        assert!(step_of(&page, &step("https://site.test/x", "PUT")).is_none(), "another method");
        assert!(step_of(&page, &step("javascript:alert(1)", "GET")).is_none(), "not http");
        assert!(step_of(&page, &step("/x", "GET")).is_none(), "not absolute");
        assert!(step_of(&page, &step("https://site.test:8443/x", "GET")).is_none(), "another port");
        assert!(step_of(&page, &step("https://user:pass@site.test/x", "GET")).is_none(), "a credential");
        assert_eq!(step_of(&page, &step("https://site.test/x", "post")).map(|s| s.method), Some("POST".into()));
    }

    #[test]
    fn only_safe_cookie_pairs_are_kept() {
        assert!(valid_cookie("passed=1"));
        assert!(valid_cookie("cf_clearance=abc-_123"));
        for bad in ["=1", "a=b;c", "a=b,c", "a=b\nc", "a b=c", "a=\"b\"", "a=b\\c"] {
            assert!(!valid_cookie(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_dump_with_nothing_to_do_is_no_solution() {
        let page = url("https://site.test/checked");
        let none =
            r#"<html data-jurl-done="{&quot;steps&quot;:[],&quot;cookies&quot;:[],&quot;errors&quot;:[]}"></html>"#;
        assert!(parse_dump(&page, none.as_bytes()).expect("a dump").is_none());
        assert!(parse_dump(&page, b"<html><body>no harness</body></html>").expect("a dump").is_none());
    }

    #[test]
    fn the_harness_embeds_the_page_as_json_and_cuts_it_on_a_character() {
        let page = url("https://site.test/résumé?q=\"x\"");
        let html = format!("<p>{}</p>", "ñ".repeat(MAX_HTML));
        let harness = harness_for(&page, &html);
        assert!(harness.contains(r#"https://site.test/r%C3%A9sum%C3%A9?q=%22x%22"#) || harness.contains("résumé"));
        assert!(!harness.contains("__JURL_URL__") && !harness.contains("__JURL_HTML__"));
        let cut = cut(&html, 10);
        assert!(cut.is_char_boundary(cut.len()));
        assert!(cut.len() <= 10);
    }

    #[cfg(unix)]
    #[test]
    fn a_harness_file_is_private_and_new() {
        use std::os::unix::fs::PermissionsExt;
        let one = write_harness("one").expect("a harness file");
        let two = write_harness("two").expect("another harness file");
        assert_ne!(one, two);
        assert_eq!(std::fs::metadata(&one).expect("its mode").permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_file(one);
        let _ = std::fs::remove_file(two);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_solver_reads_what_the_browser_prints() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("jurl-solver-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        let bin = dir.join("lightpanda");
        std::fs::write(
            &bin,
            "#!/bin/sh\ncat <<'EOF'\n<html data-jurl-done='{&quot;steps&quot;:[{&quot;url&quot;:&quot;https://site.test/ok&quot;,&quot;method&quot;:&quot;GET&quot;}],&quot;cookies&quot;:[]}'></html>\nEOF\n",
        )
        .expect("a fake browser");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("runnable");
        let solver = Solver::new(Some(bin.to_string_lossy().into_owned()));
        let solved = solver.solve(&url("https://site.test/check"), "<html></html>", false).await.expect("a solution");
        assert_eq!(solved.step.map(|s| s.url.to_string()), Some("https://site.test/ok".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
