#!/usr/bin/env bash
#
# The repository's own security settings stay on (v0.33.0, P1a).
#
# Secret scanning, push protection and Dependabot security updates are
# repository settings, outside this tree, so a click in the settings page could
# turn one off and no commit would show it. This reads them with
# `gh api repos/anzellai/sky` and fails when one is off.
#
# The `security_and_analysis` block is only returned to a caller with
# administration read access, which the workflow's GITHUB_TOKEN does not have.
# So this runs in the tag preflight (scripts/preflight-tag.sh --ci-run), with
# the maintainer's own `gh` login, and needs no stored token. A login without
# that access gets no `security_and_analysis` block, and the check FAILS; it
# is never skipped.
#
# Non-provider patterns and validity checks are not available on this
# repository's plan, so they are not checked.
#
# Usage: repo-settings-check.sh [settings.json]
#   With a file, checks that JSON (the falsifier's fixtures); without one,
#   fetches the live settings with the caller's gh login.
set -euo pipefail
REPO="${SKY_REPO:-anzellai/sky}"

if [ "$#" -ge 1 ]; then
  json="$(cat "$1")"
else
  json="$(gh api "repos/$REPO")" \
    || { echo "::error::repo-settings-check: gh api repos/$REPO failed" >&2; exit 1; }
fi

printf '%s' "$json" | "${PYTHON:-python3}" -I -c '
import json, sys
d = json.load(sys.stdin)
sa = d.get("security_and_analysis")
if not isinstance(sa, dict):
    print("::error::repo-settings-check: the response has no security_and_analysis block; the gh login lacks administration read access to the repository")
    sys.exit(1)
want = {
    "secret_scanning": "secret scanning",
    "secret_scanning_push_protection": "push protection for secrets",
    "dependabot_security_updates": "Dependabot security updates",
}
bad = 0
for key, label in want.items():
    status = (sa.get(key) or {}).get("status", "absent")
    ok = status == "enabled"
    print("  %-34s %s" % (label, status))
    if not ok:
        print("::error::repo-settings-check: %s is %s on %s" % (label, status, d.get("full_name", "?")))
        bad += 1
sys.exit(1 if bad else 0)
'
