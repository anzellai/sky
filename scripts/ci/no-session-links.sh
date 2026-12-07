#!/usr/bin/env bash
# no-session-links.sh — this is a public repository. A commit message or a pull
# request description must never carry an AI tool's session link or its
# attribution lines (a session URL, a "Generated with ..." line, a
# Co-Authored-By / Claude-Session trailer naming the tool) or a path on a
# developer's own machine (a home directory, a tool's scratch directory). They
# point at private tooling and are personal data (v0.33.0).
#
# Usage:
#   no-session-links.sh <base> <head>   check every commit message in base..head
#                                        and, in a pull_request run, the PR body
#   no-session-links.sh --self-test     prove each pattern is caught and a clean
#                                        message passes
set -euo pipefail

# One extended regex. Case-insensitive.
PATTERN='claude\.ai/code|/session_0[0-9A-Za-z]{10,}|generated with \[?claude|co-authored-by:[^\n]*(claude|anthropic)|claude-session:|/private/tmp/claude|/Users/[A-Za-z0-9._-]+/|[Ss]cratchpad/'

offending() { grep -inE "$PATTERN" || true; }

if [ "${1:-}" = "--self-test" ]; then
  bad=(
    "fix: x

Claude-Session: https://claude.ai/code/session_01ABCDEFGHIJKLMN"
    "Co-Authored-By: Claude Opus <noreply@anthropic.com>"
    "🤖 Generated with [Claude Code](https://claude.com/claude-code)"
    "see https://claude.ai/code/session_01ABCDEFGHIJKLMN"
    "logs in /private/tmp/claude-000/example/scratchpad/x"
    "built in /Users""/example/app"   # split so the home-path gate does not read it as a real path
  )
  for b in "${bad[@]}"; do
    if [ -z "$(printf '%s\n' "$b" | offending)" ]; then
      echo "self-test FAILED: not caught: $b" >&2
      exit 1
    fi
  done
  good="fix(v0.33.0): SKY_SPA_SESSION_LIFETIME may only shorten the session
Co-Authored-By: A Person <a@example.test>"
  if [ -n "$(printf '%s\n' "$good" | offending)" ]; then
    echo "self-test FAILED: a clean message was refused" >&2
    exit 1
  fi
  echo "no-session-links self-test: ok"
  exit 0
fi

base="${1:?usage: no-session-links.sh <base> <head>}"
head="${2:?usage: no-session-links.sh <base> <head>}"
found=0

# A first push of a new ref has an all-zero base: check the head commit only.
if [ -z "${base//0/}" ]; then range="$head^!"; else range="$base..$head"; fi
while read -r sha; do
  [ -n "$sha" ] || continue
  hits="$(git log -1 --format=%B "$sha" | offending)"
  if [ -n "$hits" ]; then
    echo "commit $sha carries a tool session link or attribution line:" >&2
    printf '%s\n' "$hits" >&2
    found=1
  fi
done < <(git rev-list "$range")

if [ "${GITHUB_EVENT_NAME:-}" = "pull_request" ] && [ -n "${GITHUB_EVENT_PATH:-}" ]; then
  body="$(python3 -I -c 'import json,sys; print((json.load(open(sys.argv[1])).get("pull_request") or {}).get("body") or "")' "$GITHUB_EVENT_PATH")"
  hits="$(printf '%s\n' "$body" | offending)"
  if [ -n "$hits" ]; then
    echo "the pull request description carries a tool session link or attribution line:" >&2
    printf '%s\n' "$hits" >&2
    found=1
  fi
fi

if [ "$found" -ne 0 ]; then
  echo "Remove these lines: this repository is public, and a tool session link is private data." >&2
  exit 1
fi
echo "no-session-links: ok"
