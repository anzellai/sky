#!/usr/bin/env python3
"""Which rust-ci jobs a run needs, from the paths it changes.

The per-commit workflow (.github/workflows/rust-ci.yml) has one `plan` job.
It runs this script, and every other job carries
`if: needs.plan.outputs.<group> == 'true'`. `ci-green` accepts a skipped job
only when this script deselected it (`deselected` output), so a job cannot
pass by not running.

The rule (the maintainer's decision, 2026-12-26):

* a push to main, a dispatched run and a merge-queue run: EVERY job, but
  one: the MLX native-trainer test (`ai-train-mlx-live`, group `mlx`, about
  14 min of training on a macOS runner, the job that set the wall time of a
  push and of an every-job pull request) runs only when a changed path is one
  of its inputs: MLX_INPUTS, the set-up it uses (MLX_SETUP), or its own job
  block in rust-ci.yml. A path the map does not know no longer selects it
  (2026-12-28, docs/plans/2026-12-28-ci-round-5.md): no such path is read by
  the job. The release check (`gate-ai-train-mlx`) and the nightly run it on
  every run, so no release ships without it;
* a pull request: the jobs the changed paths can affect.
  - only documentation (DOCS below): the `docs` group alone;
  - code the map knows (KNOWN_CODE): the Linux jobs, plus the macOS jobs when
    a path is Apple-specific (APPLE);
  - the npm manifest and lock (LOCKS_READ_BY_ALWAYS_JOBS): the docs group
    and the `always` jobs; the release Dockerfile (LINUX_ONLY_FILES): the
    Linux jobs;
  - ANY other path (workflows, scripts, build files, a new top-level folder):
    every job, macOS included, but the `mlx` group.
  - the `mlx` group as on a push: one of its inputs.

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
    "test-rest-3": "linux",
    "test-sky": "linux",
    "test-sky-heavy": "linux",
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
    "macos-runtime": "macos",
    "macos-conformance": "macos",
    "ai-train-mlx-live": "mlx",
}
# JOB_GROUPS: END

GROUPS = ("docs", "linux", "macos", "mlx")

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

# Files outside those folders whose only per-commit readers are known, so a
# change to them (most often a Dependabot bump) runs only those jobs, not
# everything (2026-12-28, docs/plans/2026-12-28-ci-round-4.md).
# * The npm manifest and lock of the browser test tooling: the browser tiers
#   run only in the release check and the nightly; per commit, only
#   `supply-chain` (an `always` job) reads the lock.
LOCKS_READ_BY_ALWAYS_JOBS = re.compile(r"^package(-lock)?\.json$")
# * The release Dockerfile: per commit only the sky tests read it
#   (rust/crates/sky/tests/install_script_flow.rs), a Linux job.
LINUX_ONLY_FILES = re.compile(r"^(Dockerfile|\.dockerignore)$")

# Apple-specific code: a change here also runs the macOS jobs.
APPLE = re.compile(
    r"(darwin|macos|_mac\b|ios|apple|webview|native|xcode|swift|objc|\.m$|metal|keychain|mlx|"
    r"llama|device)",
    re.IGNORECASE,
)

# The inputs of the MLX native-trainer test (rust/crates/sky/tests/
# ai_train_native_live.rs): the test and its fixture, the Std.Ai stdlib and
# runtime, the `sky ai` sources, the trainer bundle and its pins, the Go
# module set. The compiler it builds the fixture with is checked on every
# push by the Linux jobs, and this test by the release check and the nightly.
MLX_INPUTS = re.compile(
    r"^(rust/crates/sky/tests/ai_train|rust/crates/sky/tests/fixtures/ai-train/|"
    r"rust/crates/sky/src/ai_|sky-stdlib/Std/Ai/|runtime-go/rt/ai_|runtime-go/go\.(mod|sum)$|"
    r"scripts/ai/|\.github/actions/sky-trainer/)"
)


# The set-up the MLX job runs outside its test: the toolchain action and its
# script, and the trainer action (rust-ci.yml `ai-train-mlx-live`). Its own
# job block counts too (MLX_JOB, compared between the base and the head).
MLX_SETUP = re.compile(
    r"^(\.github/actions/(rust-toolchain|sky-trainer)/|scripts/ci/install-rust-toolchain\.sh$)"
)
RUST_CI = ".github/workflows/rust-ci.yml"
MLX_JOB = "ai-train-mlx-live"


def job_block(text, job):
    """The lines of `jobs.<job>` in a workflow, from its key to the next job
    key, without whole-line comments, which change no behaviour (None when
    the job is absent)."""
    lines = text.splitlines()
    start = next((i for i, l in enumerate(lines) if l == f"  {job}:"), None)
    if start is None:
        return None
    end = next((i for i in range(start + 1, len(lines))
                if re.match(r"^  [A-Za-z0-9_-]+:\s*$", lines[i]) or re.match(r"^\S", lines[i])),
               len(lines))
    return "\n".join(l for l in lines[start:end] if not l.lstrip().startswith("#"))


def mlx_selected(paths, mlx_job_changed=True):
    """The `mlx` group: a changed path is an input of the test or of its job's
    set-up, or rust-ci.yml changed and `mlx_job_changed` (its MLX job block
    differs, or that could not be read). No paths read: run it."""
    if not paths:
        return True
    for p in paths:
        if MLX_INPUTS.match(p) or MLX_SETUP.match(p):
            return True
        if p == RUST_CI and mlx_job_changed:
            return True
    return False


def groups_for(paths, mlx_job_changed=True):
    """(set of groups, reason) for a pull request changing `paths`."""
    if not paths:
        return set(GROUPS), "no changed paths could be read: run everything"
    mlx = mlx_selected(paths, mlx_job_changed)
    out = set()
    unknown = []
    for p in paths:
        if any(r.match(p) for r in DOCS) or LOCKS_READ_BY_ALWAYS_JOBS.match(p):
            out.add("docs")
        elif LINUX_ONLY_FILES.match(p):
            out.update({"docs", "linux"})
        elif KNOWN_CODE.match(p):
            out.update({"docs", "linux"})
            if APPLE.search(p):
                out.add("macos")
        else:
            unknown.append(p)
    if unknown:
        out = set(GROUPS) if mlx else set(GROUPS) - {"mlx"}
        why = "unmapped path(s), so everything runs"
        if not mlx:
            why += " but the MLX native-trainer test (no input of it changed)"
        return out, why + ": " + ", ".join(unknown[:5])
    if "macos" in out and mlx:
        out.add("mlx")
    if out == {"docs"}:
        return out, "documentation only"
    return out, "mapped code paths"


def plan(event, paths, mlx_job_changed=True):
    """(groups, deselected jobs, reason). `mlx_job_changed`: the MLX job's
    block in rust-ci.yml differs between the base and the head (or that is
    not known)."""
    if event == "push":
        groups = set(GROUPS)
        reason = "a push runs every job"
        if not mlx_selected(paths, mlx_job_changed):
            groups.discard("mlx")
            reason += " but the MLX native-trainer test (no input of it changed)"
    elif event != "pull_request":
        groups, reason = set(GROUPS), f"a {event} run runs every job"
    else:
        groups, reason = groups_for(paths, mlx_job_changed)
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


def mlx_job_differs(base, head):
    """Does the MLX job of rust-ci.yml differ between `base` and `head`: its
    block, or the workflow's head every job reads? True when either side
    cannot be read."""
    try:
        sides = [subprocess.run(["git", "show", f"{rev}:{RUST_CI}"], check=True,
                                capture_output=True, text=True).stdout
                 for rev in (base, head)]
    except (OSError, subprocess.CalledProcessError):
        return True
    a, b = (job_block(t, MLX_JOB) for t in sides)
    return a is None or b is None or a != b or workflow_head(sides[0]) != workflow_head(sides[1])


def workflow_head(text):
    """What every job of a workflow reads (`on`, `env`, `defaults`,
    `permissions`, `concurrency`): the lines above `jobs:`, without
    whole-line comments."""
    lines = text.splitlines()
    end = next((i for i, l in enumerate(lines) if l.startswith("jobs:")), len(lines))
    return "\n".join(l for l in lines[:end] if not l.lstrip().startswith("#"))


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
    if a.event in ("pull_request", "push"):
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
    mlx_job_changed = True
    if RUST_CI in paths and a.base and a.head and not a.files:
        mlx_job_changed = mlx_job_differs(a.base, a.head)
        print(f"ci-plan: rust-ci.yml changed; its {MLX_JOB} block "
              f"{'changed (or could not be read)' if mlx_job_changed else 'is the same'}")
    groups, deselected, reason = plan(a.event, paths, mlx_job_changed)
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
