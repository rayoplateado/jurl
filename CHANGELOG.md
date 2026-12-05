# Changelog

## Unreleased

- **Two new rungs before the stealth browser: Safari impersonation and link previews.** A page that the plain, browser and proxy rungs still refuse is asked once more with Safari's TLS/HTTP2 fingerprint and no other User-Agent (`impersonate`). A challenge page is not counted as the page: its scripts are run offline in Lightpanda with every request blocked, no file or process access, an 8-second limit and, on macOS and Linux, a 768 MB memory limit, and the navigation they ask for is replayed through the Safari client. If that still gives no real content, the `impersonate-preview` rung retries as Slack's and iMessage's link previews. Each rung has its own switch, `JURL_RUNG_IMPERSONATE=0` and `JURL_RUNG_IMPERSONATE_PREVIEW=0`; both are on by default, and together they get a hard `JURL_RUNG_IMPERSONATE_BUDGET_MS` (4000 ms by default) before the stealth sidecar. A challenge the offline solver cannot pass (Cloudflare managed/turnstile, Akamai, DataDome, PerimeterX, Kasada, Imperva, Vercel, or one that needs external scripts) skips the solver at once. The usage's `route` says which one read the page. The rungs follow sharp-search's design and its MIT notice is in `THIRD_PARTY.md`. See [docs/reference.md](docs/reference.md#reaching-pages-that-refuse-a-plain-fetch). `scripts/measure-rungs.sh` measures the ladder over a list of URLs.
- **A listing's cards are numbered when they have a description, a long venue or a link around inline fields.** A card was one numbered `record` only when it held at most one long line: a show with a long title and a long venue (teatromadrid.com's promotions), a date written out in full, or a description under its title (grupomarquina.es) was left as loose blocks, and a reader took the price or the date of the card next to it. Now such a card keeps the blocks it had and each carries the card's `record` number (the text prints `[record N]` above the first), so a record can be several blocks and the blocks a reader gets are the same as before, except that a card's last block is no longer joined to the next card's first. A card that was one block stays one block. The cards of a listing's other tabs (one or two each, of the shape of the first tab's list) are numbered like the first tab's. A record never holds another (a section of three numbered courses is not one more record over them) and holds at most 24 blocks. A link made of spans (`<a><span>12 Oct</span><span>Jazz</span><span>18€</span></a>`) is a card of its own fields instead of one run of words; a card with a part the others lack (a badge) is in the list; and a grid's last row of one or two cards is read like the rows before it.
- **A product's availability and condition reach `--with-pages` items.** The JSON-LD of a product page says `"availability": "https://schema.org/InStock"`, which jurl dropped as the vocabulary's word, so a sold-out product read like one in stock. It now gives the term (`offers.availability: InStock`, `OutOfStock`, `PreOrder`, `BackOrder`…, and `offers.itemCondition: NewCondition`), and a thing too long for its block (many photos, a long description, reviews) no longer loses its offer, `sku`, `gtin13` or `mpn` to them.

## 0.2.2

Better sizes from shop pages, and fixes for jurl cloud's answers.

- **A product page's size and weight drop-downs are read.** A shop keeps a product's sizes in a `<select>` of the form that buys it, which jurl skipped, so a page showing "from £8.20" gave no size. jurl now adds a line at the end of the page, `Size: 500g (other options: 1kg, 5 Kg)`.
- **A pricing toggle no longer reads as one number.** A page that draws both states of a monthly/yearly toggle in one place, one of them transparent, read as `€3931` (€39 monthly, €31 yearly); jurl now reads only the state the page shows.
- **`chosen` in a `--precise --json` answer**: the options the page was read with selected (`Select payment mode: Pay yearly (other options: Pay monthly)`), so a program can tell a yearly price from a monthly one when the page writes no period beside it.
- **A `-q --follow` read through jurl cloud links the page that answers**, as a local run does, not the page the search started on.
- **`jurl update` on a copy installed with cargo builds the release it announces** (`--tag vX.Y.Z --locked`), not main; when the build fails, it says what is usually missing and gives the ready-built installer command.
- **`--with-line`** (with `--precise -q`): the line of the answer's page a second reading points at, as `line` in `--json`, so a program can check the answer against it.

## 0.2.1

Fixes for `--follow`, with your own keys and with jurl cloud.

- **`--follow` no longer spends its pages on other languages.** A link that says its page is in another language (`<a hreflang>`, as a wiki's links to the same article in a hundred languages) is no longer opened: such a page was skipped anyway, but each one took a step of the `--follow` budget, so a search could end after reading three pages.
- **jurl cloud follows links with `-q` too**, not only with `--precise`. A read jurl cloud doesn't take says it runs on this computer with your own TypeSafe key.

## 0.2.0

jurl can now read with [jurl cloud](https://cloud.jurl.dev) instead of your own API keys, and an answer can become a sheet that jurl cloud keeps up to date. Reads with your own keys need no change.

### New: jurl cloud

- **`jurl login`** signs this computer in to jurl cloud with a code you enter in the browser. From then on, jurl's servers do the reading: same flags, same exit codes, and the same text, except the page's kind line (`· docs (0.84)`), which the server doesn't send. Signing up is free, with a monthly allowance of page reads; paid plans have more. `jurl init` and the first run offer the choice between your own keys and jurl cloud.
- **`jurl status`** says which account reads go to and, for jurl cloud, the plan and the page reads the period has used. **`jurl logout`** signs out and revokes the key.
- **Keep an answer up to date.** At a terminal, a jurl cloud answer to a question (or a miss) ends with a link on stderr: `jurl: keep it up to date in a sheet: …`. It opens the console, where the answer becomes the first row of a sheet, with its proof, and the sheet can add sites, questions and a schedule. A script reading the output doesn't get the line.
- **When the page reads run out**, a read stops with exit code 2 and prints jurl cloud's message, which says how to go on (extra page reads or a bigger plan).
- `jurl mcp` reads with the jurl cloud sign-in too. jurl cloud doesn't take `--image`, `--vision`, `--find`, `--with-image`, `--with-link`, `-r`, `--code` with `--precise`, or `--with-pages`; such a read uses your own keys when they're set up, and says so on stderr.

### Changes that can affect scripts

- **JSON-LD answers.** A `--precise` answer taken from the page's JSON-LD has the kind `structured`, and its `link` is the page itself, with no text fragment.
- **One line per answer.** An answer that spans lines (a table cell's paragraphs, a `<br>`) prints on one line. Code keeps its lines.
- **Markdown pages.** A page served as markdown answers in the words it shows, so `**bold**` and `[links](…)` no longer leak into the answer or its link. When the HTML page it stands for is verified, `url`, `link` and `path` name that HTML page.
- **Default output on lists.** Repeated cards are read as numbered records with their section titles, and with `--pages` the default block count grows with the pages read.
- **Hidden content.** Only `hidden`, `display:none` and `visibility:hidden` hide text now; `aria-hidden` content is read.
- **Cookies.** jurl keeps the cookies a site sets for the length of one run, in memory only, and sends each back only to the host and path that set it.

### Reads more sites

- **A site's own data first.** List reads take what the page's data already lists before reading its text: JSON-LD, a WordPress site's REST API (posts, WooCommerce products, The Events Calendar), app state such as `__NEXT_DATA__`, and the JSON a page fetches from its own site while it renders.
- **Feeds** (RSS, Atom, RDF) read as a page of their entries, each with its link, date, summary and image.
- **Long lists are read to their end** with `--pages`: next pages a page links, numbered pages it doesn't link, offsets (`?offset=24`, `start=`, `skip=`), the next batch a page's data names, and pages that add cards as you scroll.
- **Pages that refuse a plain fetch.** A 403 or 503, or a reset stream, is retried with a browser's TLS fingerprint (`--no-browser-retry` turns that off), a bare domain also tries `www`, and a 202 to a page is treated as a refusal, not as the page. Two optional fallbacks for hosts that still refuse: a residential proxy (`JURL_FALLBACK_PROXY`) and a stealth browser sidecar (`JURL_STEALTH_URL`). See [docs/reference.md](docs/reference.md#reaching-pages-that-refuse-a-plain-fetch) for both.
- **`--follow` searches a site better:** its sitemaps (gzip ones too) and `llms.txt`, the site's own search when nothing is found, and pages in the run's country and languages first (`JURL_COUNTRY`, `JURL_ACCEPT_LANGUAGE`). `JURL_JEV_MAX_TOKENS` caps what a search spends.
- **Cards** are read in more layouts: product cards built as buttons, a photo before its name, fields set on one line, a fee after a "+" beside a price. Links resolve against the page's `<base href>`.

### More precise answers

- **`--precise` answers with the cell** when the answer is in a table, and JSON-LD values come back structured. News front pages answer through their headlines.
- **`--precise --json`** carries the quoted block's kind, level and language, and the whole table or list as `context` when the answer is one of its parts.

### New flags and fields

- **`--with-image`**: the answer and its page's image in one read (`page_images` says how many images the page has). **`--with-link=WHAT`**: the link on the answer's page that WHAT names, under `page_link`.
- **`--with-pages`** puts the text of every page the read loaded in the JSON, with the things its JSON-LD lists as items, its photos, its search forms and its full JSON-LD photo gallery. With it, **`--with-sources`** lists a page's own data, **`--recipe JSON`** takes rows from it with no model, and **`--pages-only`** loads the pages and prints them with no model (the run exits 1, as a miss, with the pages in its JSON).
- **Look at a list of photos:** `-` as the page, with `--image`, `--vision` or `--find`, judges the image addresses given on stdin. One photo served in two formats counts once. `--vision --json` says per image whether its pixels were looked at (`pixels`).
- **`--json` `usage`** gains `bytes` (read directly and through the proxy, and the proxy's wire bytes), the browser-retry and proxy counts, and `jev.capped` when `JURL_JEV_MAX_TOKENS` stopped a search.
- `JURL_PUBLIC_ONLY=1` reads only public addresses, for running jurl as a service.
