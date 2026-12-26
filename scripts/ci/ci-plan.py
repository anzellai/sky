#!/usr/bin/env python3
"""Which rust-ci jobs a run needs, from the paths it changes.

The per-commit workflow (.github/workflows/rust-ci.yml) has one `plan` job.
It runs this script, and every other job carries
`if: needs.plan.outputs.<group> == 'true'`. `ci-green` accepts a skipped job
only when this script deselected it (`deselected` output), so a job cannot
pass by not running.

The rule (the maintainer's decision, 2026-12-26):

* a push to main, a dispatched run and a merge-queue run: EVERY job;
* a pull request: the jobs the changed paths can affect.
  - only documentation (DOCS below): the `docs` group alone;
  - code the map knows (KNOWN_CODE): the Linux jobs, plus the macOS jobs when
    a path is Apple-specific (APPLE);
  - ANY other path (workflows, scripts, build files, a new top-level folder):
    every job, macOS included. An unknown path runs everything.

The local half of the same policy is scripts/gates-for-change.sh, which maps
changed paths to the narrowest local gates; this script maps them to CI jobs.

  ci-plan.py --event E [--base SHA --head SHA] [--files FILE] [--github-output FILE]
  ci-plan.py --print-jobs     the job -> group map, one `job group` per line
"""
import argparse
import json
import re
import subprocess
import sys

# Every rust-ci job but `plan` and `ci-green`, with the group that selects it.
# `always`: the job runs on every run (it is cheap, or it filters by path
# itself, as build-perf does, or it must not wait on another job, as the
# supply-chain gate must not).
# `tests/workflows_parse.rs::every_rust_ci_job_runs_under_its_planned_group`
# reads this block and the workflow's `if:` lines and fails when they differ.
# JOB_GROUPS: BEGIN
JOB_GROUPS = {
    "setup": "always",
    "behaviour-docs": "docs",
    "no-session-links": "docs",
    "build-tests": "linux",
    "test-ty": "linux",
    "test-ty-2": "linux",
    "test-rest": "linux",
    "test-rest-2": "linux",
    "test-sky": "linux",
    "parity-accept": "linux",
    "parity-reject": "linux",
    "repro": "linux",
    "repro-2": "linux",
    "codegen-build": "linux",
    "runtime-rt": "linux",
    "build-corpus": "linux",
    "build-corpus-2": "linux",
    "build-corpus-3": "linux",
    "build-corpus-4": "linux",
    "erasure-fuzz": "linux",
    "erasure-fuzz-2": "linux",
    "config-gates": "linux",
    "config-gates-2": "linux",
    "build-perf": "always",
    "build-perf-2": "always",
    "lsp-fuzz": "linux",
    "licence-gate-linux": "linux",
    "integration-postgres": "linux",
    "integration-postgres-2": "linux",
    "integration-postgres-3": "linux",
    "ai-local-live": "linux",
    "ai-train-live": "linux",
    "leak-gate": "linux",
    "supply-chain": "always",
    "macos-determinism": "macos",
    "macos-determinism-2": "macos",
    "macos-determinism-3": "macos",
    "macos-runtime": "macos",
    "macos-behaviour": "macos",
    "macos-behaviour-2": "macos",
    "macos-conformance": "macos",
    "ai-train-mlx-live": "macos",
}
# JOB_GROUPS: END

GROUPS = ("docs", "linux", "macos")

# Documentation a reader reads and no build embeds. `docs/errors/` (error
# pages the compiler links and tests check), `docs/coverage/` and `docs/perf/`
# (ledgers and budgets gates read) are NOT documentation here: they run
# everything. `templates/` is embedded by `sky init`.
DOCS = [
    re.compile(r"^docs/(?!errors/|coverage/|perf/)[^ ]*\.md$"),
    re.compile(r"^[^/]+\.md$"),
    re.compile(r"^examples/[^/]+/README\.md$"),
]

# Code the map knows: a change here runs the Linux jobs.
KNOWN_CODE = re.compile(
    r"^(rust|sky-stdlib|runtime-go|examples|tests|corpus|apps|sky-bundled|templates|tools)/"
)

# Apple-specific code: a change here also runs the macOS jobs.
APPLE = re.compile(
    r"(darwin|macos|_mac\b|ios|apple|webview|native|xcode|swift|objc|\.m$|metal|keychain|mlx|"
    r"llama|device)",
    re.IGNORECASE,
)


def groups_for(paths):
    """(set of groups, reason) for a pull request changing `paths`."""
    if not paths:
        return set(GROUPS), "no changed paths could be read: run everything"
    out = set()
    unknown = []
    for p in paths:
        if any(r.match(p) for r in DOCS):
            out.add("docs")
        elif KNOWN_CODE.match(p):
            out.update({"docs", "linux"})
            if APPLE.search(p):
                out.add("macos")
        else:
            unknown.append(p)
    if unknown:
        return set(GROUPS), "unmapped path(s), so everything runs: " + ", ".join(unknown[:5])
    if out == {"docs"}:
        return out, "documentation only"
    return out, "mapped code paths"


def plan(event, paths):
    """(groups, deselected jobs, reason)."""
    if event != "pull_request":
        groups, reason = set(GROUPS), f"a {event} run runs every job"
    else:
        groups, reason = groups_for(paths)
    deselected = sorted(
        j for j, g in JOB_GROUPS.items() if g != "always" and g not in groups
    )
    return groups, deselected, reason


def changed_paths(base, head):
    out = subprocess.run(
        ["git", "diff", "--name-only", f"{base}...{head}"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return [l for l in out.splitlines() if l.strip()]


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--event", default="push")
    ap.add_argument("--base")
    ap.add_argument("--head")
    ap.add_argument("--files", help="a file of changed paths, one per line")
    ap.add_argument("--github-output")
    ap.add_argument("--print-jobs", action="store_true")
    a = ap.parse_args(argv)
    if a.print_jobs:
        for j, g in JOB_GROUPS.items():
            print(j, g)
        return 0
    paths = []
    if a.event == "pull_request":
        try:
            if a.files:
                with open(a.files) as f:
                    paths = [l.strip() for l in f if l.strip()]
            else:
                paths = changed_paths(a.base, a.head)
        except (OSError, subprocess.CalledProcessError) as e:
            print(f"ci-plan: cannot read the changed paths ({e}); running everything",
                  file=sys.stderr)
            paths = []
    groups, deselected, reason = plan(a.event, paths)
    lines = [f"{g}={'true' if g in groups else 'false'}" for g in GROUPS]
    lines.append("deselected=" + " ".join(deselected))
    lines.append("reason=" + reason)
    print(f"ci-plan: {reason}")
    print(f"ci-plan: groups {sorted(groups)}; {len(paths)} changed path(s)")
    if deselected:
        print("ci-plan: deselected " + " ".join(deselected))
    if a.github_output:
        with open(a.github_output, "a") as f:
            f.write("\n".join(lines) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
