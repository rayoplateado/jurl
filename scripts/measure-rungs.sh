#!/usr/bin/env bash
# Measures which read-ladder rung read each URL, how long it took, and whether the page it returned has real content.
#
# Usage:
#   scripts/measure-rungs.sh URL [URL ...]
#   printf '%s\n' URL ... | scripts/measure-rungs.sh
#
# Each URL is read with `jurl --json --with-pages --pages-only`, which loads the page and its data without asking a model.
# The rung is `usage.route` (`direct`, `browser`, `impersonate`, `impersonate-preview`, `proxy`, `stealth`, with `+render`).
# "Real" is a page with at least 40 characters of block text and no bot-check error: a challenge page is not content.
#
# Politeness: the script waits one second between URLs, and one more when the next URL is on the same domain. jurl may
# itself make a few requests while it climbs the ladder for one URL; that is the read being measured.
#
# Requires python3 (stdlib only) to parse jurl's JSON and a `jurl` on PATH, or JURL_BIN set to the binary to measure.

set -u

JURL="${JURL_BIN:-jurl}"
now() { python3 -c 'import time; print(f"{time.time():.3f}")'; }

if [ "$#" -eq 0 ]; then
  if [ -t 0 ]; then
    echo "usage: $0 URL [URL ...]   (or one URL per line on stdin)" >&2
    exit 2
  fi
  urls=()
  while IFS= read -r line; do
    [ -n "$line" ] && urls+=("$line")
  done
else
  urls=("$@")
fi

if [ "${#urls[@]}" -eq 0 ]; then
  echo "no URLs" >&2
  exit 2
fi

tmp="$(mktemp "${TMPDIR:-/tmp}/jurl-measure.XXXXXX.json")"
trap 'rm -f "$tmp"' EXIT

echo "| URL | Rung | Seconds | Real content |"
echo "|---|---|---:|---|"

last_host=""
for url in "${urls[@]}"; do
  host="$(python3 -c 'import sys,urllib.parse; print(urllib.parse.urlsplit(sys.argv[1]).hostname or "")' "$url" 2>/dev/null || true)"
  if [ -n "$last_host" ] && [ "$host" = "$last_host" ]; then
    sleep 1
  fi
  start="$(now)"
  "$JURL" --json --with-pages --pages-only "$url" >"$tmp" 2>/dev/null
  end="$(now)"
  read -r route real < <(python3 - "$tmp" <<'PY'
import json, sys
try:
    with open(sys.argv[1], encoding="utf-8") as f:
        answer = json.load(f)
except Exception:
    print("- no")
    raise SystemExit
route = (answer.get("usage") or {}).get("route") or ""
pages = answer.get("pages") or []
text = " ".join(
    block.get("text", "")
    for page in pages
    for block in (page.get("blocks") or [])
)
error = (answer.get("error") or "").lower()
real = bool(route) and len(text.strip()) >= 40 and "bot-check page" not in error
print((route or "-") + " " + ("yes" if real else "no"))
PY
)
  seconds="$(python3 -c 'import sys; print(f"{max(0.0, float(sys.argv[2]) - float(sys.argv[1])):.2f}")' "$start" "$end")"
  printf '| %s | %s | %s | %s |\n' "$url" "$route" "$seconds" "$real"
  last_host="$host"
  sleep 1
done
