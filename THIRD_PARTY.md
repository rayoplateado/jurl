# Third-party notices

## sharp-search

jurl's Safari impersonation rungs and offline challenge solving follow sharp-search:
<https://github.com/Belluxx/sharp-search>.

MIT License

Copyright (c) 2026 Belluxx

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

### Files it covers

- `src/challenge_harness.js` — adapted from sharp-search's `challenge/challenge.mjs`: running a page's scripts without a
  network, intercepting the navigation they trigger, and normalising a form's submission.
- `src/challenge.rs` — the sandbox around that harness, adapted from the challenge parts of sharp-search's `src/fetch.py`
  (`run_scripts`, `challenge`, `public`, `pin`, and the size and time limits).
- `src/impersonate.rs` — the link-preview User-Agents and the fallback order, adapted from `src/fetch.py`'s `AGENTS`,
  `fetch_in` and `fetch`.
- `src/block.rs` — the bot-check markers and the sparse-page heuristic, adapted from `src/fetch.py`'s `BOT_CHECKS`,
  `REFUSALS`, `SPARSE` and `SPARSE_LINKS`.
