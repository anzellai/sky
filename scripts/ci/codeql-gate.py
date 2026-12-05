"""The CodeQL release gate (v0.33.0): no HIGH or CRITICAL result.

    python3 -I scripts/ci/codeql-gate.py <sarif-dir> <false-positives.toml> [--root <checkout>]
    python3 -I scripts/ci/codeql-gate.py <sarif-dir> none

Every result is listed. A result with a security-severity of 7.0 or more fails
the gate unless an entry of the false-positive file names it: the same rule,
the same file, and a flagged source line that contains the entry's `contains`
text. Each entry carries the `line` it was written for (a moved line is a
warning, not a miss, so an unrelated edit above it does not turn the release
red) and a `reason`. There is no other way to silence a result: no inline
comment, no query exclusion, no severity threshold.

An entry that matches nothing in a run of its language fails the gate too,
so a fixed or moved finding cannot leave a stale exception behind. `none`
reads no file (the CodeQL falsifier uses it: a planted HIGH result must fail
the gate on its own).
"""

import glob
import json
import os
import sys
import tomllib

THRESHOLD = 7.0


def load_entries(path):
    if path == "none":
        return []
    with open(path, "rb") as f:
        doc = tomllib.load(f)
    entries = doc.get("result", [])
    bad = []
    for i, e in enumerate(entries):
        for k in ("rule", "file", "line", "contains", "reason"):
            if not e.get(k):
                bad.append("entry %d (%s) has no `%s`" % (i + 1, e.get("rule", "?"), k))
    if bad:
        for b in bad:
            print("::error::codeql-gate: " + b)
        sys.exit(1)
    return entries


def source_line(root, uri, line):
    try:
        with open(os.path.join(root, uri), encoding="utf-8", errors="replace") as f:
            for n, text in enumerate(f, 1):
                if n == line:
                    return text
    except OSError:
        pass
    return ""


def main(argv):
    if len(argv) < 2:
        print(__doc__)
        return 2
    sarif_dir, fp_path = argv[0], argv[1]
    root = "."
    if len(argv) >= 4 and argv[2] == "--root":
        root = argv[3]
    entries = load_entries(fp_path)
    used = [0] * len(entries)
    prefixes = set()
    bad, total, filtered = [], 0, 0
    files = sorted(glob.glob(os.path.join(sarif_dir, "*.sarif")))
    if not files:
        print("::error::codeql-gate: no SARIF file in %s" % sarif_dir)
        return 1
    for f in files:
        with open(f) as fh:
            doc = json.load(fh)
        for run in doc["runs"]:
            sev = {}
            rules = list(run["tool"]["driver"].get("rules", []))
            for ext in run["tool"].get("extensions", []):
                rules.extend(ext.get("rules", []))
            for r in rules:
                sev[r["id"]] = float(r.get("properties", {}).get("security-severity", 0) or 0)
                prefixes.add(r["id"].split("/", 1)[0] + "/")
            for res in run.get("results", []):
                total += 1
                loc = res["locations"][0]["physicalLocation"]
                uri = loc["artifactLocation"]["uri"]
                line = loc.get("region", {}).get("startLine", 0)
                where = "%s:%s" % (uri, line or "?")
                s = sev.get(res["ruleId"], 0.0)
                tag = ""
                if s >= THRESHOLD:
                    text = source_line(root, uri, line)
                    cands = [i for i, e in enumerate(entries)
                             if e["rule"] == res["ruleId"] and e["file"] == uri and e["contains"] in text]
                    # Two sites with the same text: the entry written for this
                    # line, else the entry written for the nearest line, so a
                    # shift of a few lines does not hand one site's result to
                    # the other site's entry.
                    cands.sort(key=lambda i: abs(entries[i]["line"] - line))
                    hit = (cands or [None])[0]
                    if hit is None:
                        bad.append("%s at %s (security-severity %.1f)" % (res["ruleId"], where, s))
                    else:
                        used[hit] += 1
                        filtered += 1
                        tag = "  [false positive, .github/codeql/false-positives.toml entry %d]" % (hit + 1)
                        if entries[hit]["line"] != line:
                            print("::warning::codeql-gate: entry %d (%s %s) was written for line %d, the result is at line %d; update `line`"
                                  % (hit + 1, entries[hit]["rule"], uri, entries[hit]["line"], line))
                print("  %-4.1f %s %s%s" % (s, res["ruleId"], where, tag))
    for i, e in enumerate(entries):
        if used[i] == 0 and any(e["rule"].startswith(p) for p in prefixes):
            bad.append("false-positive entry %d (%s %s:%d) matched no result: remove it" % (i + 1, e["rule"], e["file"], e["line"]))
    print("CodeQL: %d result(s), %d HIGH or CRITICAL filtered as reasoned false positives, %d failing"
          % (total, filtered, len(bad)))
    for b in bad:
        print("::error::CodeQL: " + b)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
