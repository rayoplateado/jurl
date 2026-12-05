//! Bot-check and challenge pages, told from the page a site really served.
//!
//! A bot check often answers 200 with a scripted shell ("Just a moment...", an Anubis proof of work, a WAF captcha), so the
//! read ladder cannot judge a reply by its status alone. [`detect`] is the deterministic check the fetch rungs use: a marker
//! of a known challenge system, or, for a refusal status, a scripted page with almost no text and no links (the heuristic
//! sharp-search uses). It is deliberately conservative: it must not send an ordinary sparse page to the next rung.
//!
//! [`looks_real`] is the other half: a rung may only count a reply as the page when it has text (or links) to read and no
//! challenge marker. A CAPTCHA is a block page here too; the stealth sidecar is the rung that says a CAPTCHA needs a person.

use reqwest::StatusCode;

/// How much of a reply is scanned. A challenge page is small, and a page whose first half megabyte is ordinary text is not
/// one.
const SCAN: usize = 512 << 10;

/// A scripted page below this much text and this many links, answered by a refusal, is a challenge shell (sharp-search's
/// `SPARSE` and `SPARSE_LINKS`).
const SPARSE_TEXT: usize = 1_000;
const SPARSE_LINKS: usize = 10;

/// A reply with this much text, or this many links, is content enough for a rung to count as the page.
const REAL_TEXT: usize = 200;
const REAL_LINKS: usize = 3;

/// The markers of bot-check and challenge systems, and the name of the system, in lower case. Each is specific enough that
/// an ordinary page about the system does not carry it; a page that quotes one in a code sample and is tiny may still be
/// classified, which is the safe direction (the page is still read, by a browser).
const MARKERS: &[(&str, &str)] = &[
    ("cf_chl_opt", "Cloudflare challenge"),
    ("cf_chl_", "Cloudflare challenge"),
    ("challenge-platform", "Cloudflare challenge"),
    ("attention required! | cloudflare", "Cloudflare block"),
    ("enable javascript and cookies to continue", "Cloudflare challenge"),
    ("_sec/cp_challenge", "Akamai challenge"),
    ("sec-if-cpt-container", "Akamai challenge"),
    ("window._sec_cpt", "Akamai challenge"),
    ("anubis_version", "Anubis challenge"),
    ("anubis_challenge", "Anubis challenge"),
    ("captcha-delivery.com", "DataDome challenge"),
    ("px-captcha", "PerimeterX challenge"),
    ("_pxcaptcha", "PerimeterX challenge"),
    ("aws-waf-token", "AWS WAF challenge"),
    ("awswafintegration", "AWS WAF challenge"),
    ("_incapsula_resource", "Imperva challenge"),
    ("incapsula incident", "Imperva challenge"),
    ("kpsdk", "Kasada challenge"),
    ("vercel security checkpoint", "Vercel challenge"),
    ("checking your browser before accessing", "browser check"),
    ("please wait while we verify your browser", "browser check"),
];

/// Challenge types the offline solver cannot pass: the browser checks of systems whose scripts need the real browser
/// (a managed challenge, a CAPTCHA, a fingerprinting bundle), not the small form-and-cookie scripts the solver runs.
const HARD_CHALLENGES: &[&str] = &[
    "Cloudflare challenge",
    "Cloudflare block",
    "Akamai challenge",
    "Akamai block",
    "DataDome challenge",
    "PerimeterX challenge",
    "Kasada challenge",
    "Imperva challenge",
    "Vercel challenge",
];

/// Why the offline solver should not be asked about a challenge page: a challenge type it cannot pass, or a page that
/// loads an external script (the harness removes those, as sharp-search does). None when the solver may try. The caller
/// asks this only after the reply is known to be a challenge; an ordinary page with an external script is not one.
pub(crate) fn solver_cannot_pass(content_type: &str, body: &[u8]) -> Option<&'static str> {
    if !is_html(content_type, body) {
        return None;
    }
    let text = scan_text(body);
    if let Some(name) = marker(content_type, body)
        && HARD_CHALLENGES.contains(&name)
    {
        return Some(name);
    }
    if has_external_script(&text) {
        return Some("external script");
    }
    None
}

/// Whether the lower-cased HTML has a `<script src=…>` tag. The solver's harness drops those, so a challenge that needs
/// one cannot be solved offline.
fn has_external_script(lower: &str) -> bool {
    let mut rest = lower;
    while let Some(open) = rest.find("<script") {
        let tag = &rest[open..];
        let end = tag.find('>').unwrap_or(tag.len());
        let head: String = tag[..end].chars().filter(|c| !c.is_whitespace()).collect();
        if head.contains("src=") {
            return true;
        }
        if end == tag.len() {
            return false;
        }
        rest = &tag[end + 1..];
    }
    false
}

/// The challenge system `body` carries a marker of, when it is an HTML page.
pub(crate) fn marker(content_type: &str, body: &[u8]) -> Option<&'static str> {
    if !is_html(content_type, body) {
        return None;
    }
    let text = scan_text(body);
    for (needle, name) in MARKERS {
        if text.contains(needle) {
            return Some(name);
        }
    }
    // Akamai's access-denied page, whose marker is the reference number it prints rather than a script path.
    if text.contains("access denied") && (text.contains("reference #") || text.contains("akamaighost")) {
        return Some("Akamai block");
    }
    None
}

/// Whether a reply is a block page: a known challenge marker, or a refusal status whose HTML is a scripted shell with
/// almost no text and links. A 200 with no marker is not a block page, however sparse: a small site and a JavaScript app
/// look the same, and the ladder must not send them to a browser on a guess.
pub(crate) fn detect(status: StatusCode, content_type: &str, body: &[u8]) -> Option<&'static str> {
    if let Some(name) = marker(content_type, body) {
        return Some(name);
    }
    if !is_refusal(status) || !is_html(content_type, body) {
        return None;
    }
    let text = scan_text(body);
    let (chars, links) = visible_counts(&text);
    (text.contains("<script") && chars < SPARSE_TEXT && links < SPARSE_LINKS).then_some("scripted challenge")
}

/// Whether a reply may be a challenge that the offline solver can try: a marker, or a scripted page with almost no text
/// and links, whatever its status. This is the wider test, used by the impersonate rung (sharp-search runs its solver on
/// exactly such a page).
pub(crate) fn is_challenge(content_type: &str, body: &[u8]) -> bool {
    if marker(content_type, body).is_some() {
        return true;
    }
    if !is_html(content_type, body) {
        return false;
    }
    let text = scan_text(body);
    let (chars, links) = visible_counts(&text);
    text.contains("<script") && chars < SPARSE_TEXT && links < SPARSE_LINKS
}

/// How much text a reply has to read: the visible text of an HTML page, or the non-whitespace bytes of any other reply.
pub(crate) fn text_len(content_type: &str, body: &[u8]) -> usize {
    if !is_html(content_type, body) {
        return body.iter().filter(|b| !b.is_ascii_whitespace()).count();
    }
    visible_counts(&scan_text(body)).0
}

/// Whether a reply is real content: the status gave a page, no challenge marker is in it, and it has text or links to read.
/// A CAPTCHA page is not real content: its text is an instruction to a person, and the stealth sidecar is what hands it to
/// one.
pub(crate) fn looks_real(status: StatusCode, content_type: &str, body: &[u8]) -> bool {
    if !gave_page(status) || marker(content_type, body).is_some() || body_is_empty(body) {
        return false;
    }
    if !is_html(content_type, body) {
        // JSON, text and the other non-HTML replies a page GET can get: any text is content.
        return body.iter().filter(|b| !b.is_ascii_whitespace()).count() >= REAL_TEXT;
    }
    let text = scan_text(body);
    let (chars, links) = visible_counts(&text);
    chars >= REAL_TEXT || links >= REAL_LINKS
}

/// Whether a status is the kind of refusal bot protection answers with. A 202 is no page (RFC 9110 §15.3.3); a 405 is AWS
/// WAF's challenge; 202, 401, 403, 429 and 503 are the statuses the read ladder already treats as refusals.
pub(crate) fn is_refusal(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::ACCEPTED
            | StatusCode::UNAUTHORIZED
            | StatusCode::FORBIDDEN
            | StatusCode::METHOD_NOT_ALLOWED
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::SERVICE_UNAVAILABLE
    )
}

/// Whether a status gave what a GET asked for: a 2xx other than 202 Accepted (as `fetch::gave_page`).
fn gave_page(status: StatusCode) -> bool {
    status.is_success() && status != StatusCode::ACCEPTED
}

fn body_is_empty(body: &[u8]) -> bool {
    body.iter().all(|b| b.is_ascii_whitespace())
}

/// Whether a body is an HTML page, by its Content-Type or, when that says nothing useful, its first non-whitespace byte.
fn is_html(content_type: &str, body: &[u8]) -> bool {
    let ct = content_type.trim().to_ascii_lowercase();
    if ct.starts_with("text/html") || ct.starts_with("application/xhtml+xml") {
        return true;
    }
    if !ct.is_empty() && !ct.starts_with("text/plain") && !ct.starts_with("application/octet-stream") {
        return false;
    }
    matches!(body.iter().find(|b| !b.is_ascii_whitespace()), Some(b'<'))
}

/// The text of a reply, lower-cased, cut to [`SCAN`] bytes on a character boundary. A marker is matched here.
fn scan_text(body: &[u8]) -> String {
    let end = body.len().min(SCAN);
    let end = (0..=end).rev().find(|&i| std::str::from_utf8(&body[..i]).is_ok()).unwrap_or(0);
    String::from_utf8_lossy(&body[..end]).to_ascii_lowercase()
}

/// The visible characters (outside tags, scripts and styles) and the links of an already lower-cased HTML text.
fn visible_counts(lower: &str) -> (usize, usize) {
    let mut chars = 0usize;
    let mut links = 0usize;
    let mut i = 0usize;
    while i < lower.len() {
        let rest = &lower[i..];
        if let Some(after) = rest.strip_prefix("<script") {
            let end = after.find("</script>").map(|n| n + "</script>".len()).unwrap_or(after.len());
            i += "<script".len() + end;
            continue;
        }
        if let Some(after) = rest.strip_prefix("<style") {
            let end = after.find("</style>").map(|n| n + "</style>".len()).unwrap_or(after.len());
            i += "<style".len() + end;
            continue;
        }
        if rest.starts_with("<a ") || rest.starts_with("<a>") {
            links += 1;
        }
        if rest.starts_with('<') {
            match rest.find('>') {
                Some(end) => i += end + 1,
                None => break,
            }
            continue;
        }
        match rest.chars().next() {
            Some(c) => {
                if !c.is_whitespace() {
                    chars += 1;
                }
                i += c.len_utf8();
            }
            None => break,
        }
    }
    (chars, links)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLOUDFLARE: &str = include_str!("../tests/fragments/blocks/cloudflare.html");
    const AKAMAI: &str = include_str!("../tests/fragments/blocks/akamai.html");
    const ANUBIS: &str = include_str!("../tests/fragments/blocks/anubis.html");
    const DATADOME: &str = include_str!("../tests/fragments/blocks/datadome.html");
    const AWS: &str = include_str!("../tests/fragments/blocks/aws-waf.html");
    const SPARSE: &str = include_str!("../tests/fragments/blocks/sparse-refusal.html");
    const NORMAL: &str = include_str!("../tests/fragments/blocks/normal.html");

    fn code(n: u16) -> StatusCode {
        StatusCode::from_u16(n).expect("a status")
    }

    #[test]
    fn known_challenges_are_found_whatever_the_status() {
        for (html, name) in [
            (CLOUDFLARE, "Cloudflare challenge"),
            (AKAMAI, "Akamai challenge"),
            (ANUBIS, "Anubis challenge"),
            (DATADOME, "DataDome challenge"),
            (AWS, "AWS WAF challenge"),
        ] {
            assert_eq!(marker("text/html; charset=utf-8", html.as_bytes()), Some(name), "{name}");
            assert_eq!(detect(code(200), "text/html", html.as_bytes()), Some(name), "a 200 challenge is not the page");
            assert!(!looks_real(code(200), "text/html", html.as_bytes()), "{name} is not content");
        }
    }

    #[test]
    fn challenges_the_offline_solver_cannot_pass_are_named() {
        assert_eq!(solver_cannot_pass("text/html", CLOUDFLARE.as_bytes()), Some("Cloudflare challenge"));
        assert_eq!(solver_cannot_pass("text/html", AKAMAI.as_bytes()), Some("Akamai challenge"));
        assert_eq!(solver_cannot_pass("text/html", DATADOME.as_bytes()), Some("DataDome challenge"));
        assert_eq!(solver_cannot_pass("text/html", ANUBIS.as_bytes()), Some("external script"));
        assert_eq!(solver_cannot_pass("text/html", AWS.as_bytes()), Some("external script"));
        assert_eq!(solver_cannot_pass("text/html", SPARSE.as_bytes()), None, "an inline form script is worth trying");
        assert_eq!(solver_cannot_pass("text/html", NORMAL.as_bytes()), None);
        assert_eq!(
            solver_cannot_pass("text/html", br#"<html><body><script src = "x.js"></script></body></html>"#),
            Some("external script")
        );
    }

    #[test]
    fn an_ordinary_page_is_not_a_block_page() {
        assert_eq!(marker("text/html", NORMAL.as_bytes()), None);
        assert_eq!(detect(code(200), "text/html", NORMAL.as_bytes()), None);
        assert!(looks_real(code(200), "text/html", NORMAL.as_bytes()));
        let (chars, links) = visible_counts(&NORMAL.to_ascii_lowercase());
        assert!(chars > REAL_TEXT, "{chars} visible characters");
        assert!(links >= 3, "{links} links");
    }

    #[test]
    fn a_scripted_refusal_with_no_text_is_a_challenge_but_a_200_is_not() {
        assert_eq!(detect(code(403), "text/html", SPARSE.as_bytes()), Some("scripted challenge"));
        assert_eq!(detect(code(200), "text/html", SPARSE.as_bytes()), None, "a sparse app is left to the read");
        assert!(is_challenge("text/html", SPARSE.as_bytes()), "the solver may try a sparse page");
        assert!(!looks_real(code(200), "text/html", SPARSE.as_bytes()));
    }

    #[test]
    fn a_non_html_reply_is_not_scanned_for_markers() {
        let json = br#"{"error":"cf_chl_opt","title":"Just a moment..."}"#;
        assert_eq!(marker("application/json", json), None);
        assert_eq!(detect(code(403), "application/json", json), None);
        assert!(!looks_real(code(403), "application/json", json));
        assert!(!looks_real(code(200), "application/json", br#"{"name":"a product","price":12}"#));
        assert!(looks_real(code(200), "application/json", format!(r#"{{"name":"{}"}}"#, "a".repeat(300)).as_bytes()));
    }

    #[test]
    fn an_empty_or_refused_reply_is_not_content() {
        assert!(!looks_real(code(200), "text/html", b""));
        assert!(!looks_real(code(200), "text/html", b"   \n"));
        assert!(!looks_real(code(403), "text/html", NORMAL.as_bytes()), "the status refused it");
        assert!(!looks_real(code(202), "text/html", NORMAL.as_bytes()), "a 202 is no page");
    }

    #[test]
    fn text_in_scripts_and_styles_is_not_visible_text() {
        let page = format!(
            "<html><head><style>{}</style></head><body><p>Hi</p><script>{}</script></body></html>",
            "x".repeat(5_000),
            "y".repeat(5_000)
        );
        let (chars, links) = visible_counts(&page.to_ascii_lowercase());
        assert_eq!(chars, 2, "only the paragraph's text counts");
        assert_eq!(links, 0);
    }

    #[test]
    fn a_truncated_multibyte_page_is_scanned_without_panicking() {
        let mut body = "<p>ok</p>".as_bytes().to_vec();
        body.extend(std::iter::repeat_n(0xE2, SCAN));
        let _ = marker("text/html", &body);
        let _ = looks_real(code(200), "text/html", &body);
    }
}
