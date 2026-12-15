#!/usr/bin/env bash
# Headless-browser screenshots of the web UI after scripts/e2e.sh ran (the
# pages then show only its example data), for the e2e evidence.
#
# Inputs (env):
#   MC_URL          server base URL, e.g. http://127.0.0.1:8080 (required)
#   EVIDENCE_DIR    screenshots go to $EVIDENCE_DIR/screenshots/ (required)
#   E2E_SEARCH_WORD the word to search for (default zephyrgrid, from e2e.sh)
#   E2E_BROWSER     browser binary; default: the first of google-chrome,
#                   chromium, chromium-browser, firefox on PATH
#   E2E_BROWSER_NO_SANDBOX=1  run Chrome/Chromium with --no-sandbox (CI
#                   runners whose kernel policy blocks Chrome's sandbox;
#                   the browser only loads the local example UI)
#
# Any page that does not produce a PNG fails the script (exit 1): a missing
# screenshot is an error, never silently skipped.
set -euo pipefail

: "${MC_URL:?set MC_URL to the server base URL}"
: "${EVIDENCE_DIR:?set EVIDENCE_DIR}"
MC_URL=${MC_URL%/}
word=${E2E_SEARCH_WORD:-zephyrgrid}
out_dir=$EVIDENCE_DIR/screenshots
mkdir -p "$out_dir"

browser=${E2E_BROWSER:-}
if [[ -z $browser ]]; then
  for candidate in google-chrome chromium chromium-browser firefox; do
    if command -v "$candidate" >/dev/null 2>&1; then
      browser=$candidate
      break
    fi
  done
fi
if [[ -z $browser ]] || ! command -v "$browser" >/dev/null 2>&1; then
  echo "screenshots: FAIL: no browser found (google-chrome, chromium, chromium-browser or firefox; or set E2E_BROWSER)" >&2
  exit 1
fi
echo "screenshots: using $("$browser" --version 2>/dev/null | head -n 1 || echo "$browser")"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# shot NAME PATH: screenshot MC_URL/PATH into $out_dir/NAME.png.
shot() {
  local file=$out_dir/$1.png url=$MC_URL$2 profile
  profile=$(mktemp -d "$work/profile.XXXXXX")
  rm -f "$file"
  case $(basename "$browser") in
    firefox*)
      timeout -k 10 90 "$browser" --headless --no-remote --profile "$profile" \
        --window-size=1280,1000 --screenshot "$file" "$url" >"$work/log" 2>&1 || true
      ;;
    *)
      local flags=(--headless=new --disable-gpu --no-first-run --no-default-browser-check
        --hide-scrollbars "--user-data-dir=$profile" "--window-size=1280,1000")
      [[ ${E2E_BROWSER_NO_SANDBOX:-0} != 1 ]] || flags+=(--no-sandbox)
      timeout -k 10 90 "$browser" "${flags[@]}" --screenshot="$file" "$url" >"$work/log" 2>&1 || true
      ;;
  esac
  # A PNG starts with these 8 bytes.
  if [[ -s $file && $(head -c 8 "$file" | od -An -tx1 | tr -d ' \n') == 89504e470d0a1a0a ]]; then
    echo "screenshots: $1.png ($(wc -c <"$file") bytes) <- $2"
    return 0
  fi
  echo "screenshots: FAIL: no PNG for $2; browser output:" >&2
  tail -n 20 "$work/log" >&2 || true
  return 1
}

failed=0
shot documents "/documents" || failed=1
shot search "/?q=$word" || failed=1
exit "$failed"
