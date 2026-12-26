#!/usr/bin/env python3
"""Measure what each release gate costs, from CI job logs.

Writes docs/perf/ci-gate-costs.json: per gate, the seconds its falsifier
proof took (from `harness: proving <gate>` to its last mutation line), the
seconds its suite run took (`harness: <gate> -> <State> (<n>s)`), each proof
phase (`harness: phases ...`, printed by falsify.rs since Phase 0), and per job
the minutes and step seconds. Later phases pack CI shards from this file, on
the max of the measured runs times SAFETY (1.15), so the file states its
method and its runs.

  gate-costs-from-run.py [--repo OWNER/REPO] [--out FILE] RUN_ID...
      fetch the jobs and logs of each run with `gh` (read-only)
  gate-costs-from-run.py --logs DIR=RUN_ID [--jobs FILE=RUN_ID] [--out FILE]
      read <job>.log files already downloaded into DIR, and the
      `gh run view --json jobs` document of that run

It reads only the `harness:` lines and the timestamps; it prints nothing from
a log but the counts it found.
"""
import argparse
import json
import math
import os
import re
import subprocess
import sys
from datetime import datetime

SAFETY = 1.15
SCHEMA = 1

TS = r"^(?P<ts>\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z) "
PROVING = re.compile(TS + r"harness: proving (?P<gate>\S+) …")
MUTATION = re.compile(TS + r"harness: (?P<gate>\S+) / (?P<mut>\S+) -> (?P<out>[A-Z]+) \((?P<s>\d+)s\)")
PHASES = re.compile(
    TS + r"harness: phases (?P<gate>\S+) / (?P<mut>\S+): baseline (?P<b>\d+)s, "
    r"rebuild (?P<r>\d+)s, mutated (?P<m>\d+)s, revert-rebuild (?P<v>\d+)s"
)
SUITE = re.compile(TS + r"harness: (?P<gate>[^\s/]+) -> (?P<state>[A-Za-z]+) \((?P<s>\d+)s\)")


def ts(text):
    # Python before 3.11 cannot read 7 fractional digits; keep 6.
    head, _, frac = text.rstrip("Z").partition(".")
    return datetime.fromisoformat(head + ("." + frac[:6] if frac else "")).timestamp()


def parse_log(text):
    """(proofs, suites, phases) of one job log.

    proofs: gate -> seconds from its proving line to its last mutation line.
    suites: gate -> seconds of its suite run.
    phases: (gate, mutation) -> {baseline, rebuild, mutated, revert_rebuild}.
    """
    proofs, suites, phases = {}, {}, {}
    start = {}
    for line in text.splitlines():
        m = PROVING.match(line)
        if m:
            start[m["gate"]] = ts(m["ts"])
            continue
        m = PHASES.match(line)
        if m:
            phases[(m["gate"], m["mut"])] = {
                "baseline": int(m["b"]), "rebuild": int(m["r"]),
                "mutated": int(m["m"]), "revert_rebuild": int(m["v"]),
            }
            continue
        m = MUTATION.match(line)
        if m:
            g = m["gate"]
            if g in start:
                proofs[g] = round(ts(m["ts"]) - start[g])
            continue
        m = SUITE.match(line)
        if m:
            suites[m["gate"]] = int(m["s"])
    return proofs, suites, phases


def job_times(jobs_doc):
    """job name -> (minutes, {step name: seconds})."""
    out = {}
    for j in jobs_doc.get("jobs", []):
        if not j.get("startedAt") or not j.get("completedAt"):
            continue
        mins = round((ts(j["completedAt"]) - ts(j["startedAt"])) / 60, 1)
        steps = {}
        for s in j.get("steps", []):
            if s.get("startedAt") and s.get("completedAt"):
                steps[s["name"]] = round(ts(s["completedAt"]) - ts(s["startedAt"]))
        out[j["name"]] = (mins, steps)
    return out


def plan(values):
    return math.ceil(max(values) * SAFETY) if values else None


def build(runs):
    """runs: list of (run_id, {job: log text}, jobs_doc or None)."""
    gates, jobs = {}, {}
    for run_id, logs, jobs_doc in runs:
        rid = str(run_id)
        for job, text in sorted(logs.items()):
            proofs, suites, phases = parse_log(text)
            for g, s in proofs.items():
                e = gates.setdefault(g, {"proof_s": {}, "suite_s": {}, "jobs": {}, "phases_s": {}})
                e["proof_s"][rid] = s
                e["jobs"].setdefault(rid, []).append(job)
            for g, s in suites.items():
                e = gates.setdefault(g, {"proof_s": {}, "suite_s": {}, "jobs": {}, "phases_s": {}})
                e["suite_s"][rid] = s
                e["jobs"].setdefault(rid, []).append(job)
            for (g, m), p in phases.items():
                e = gates.setdefault(g, {"proof_s": {}, "suite_s": {}, "jobs": {}, "phases_s": {}})
                e["phases_s"].setdefault(m, {})[rid] = p
        if jobs_doc:
            for name, (mins, steps) in job_times(jobs_doc).items():
                e = jobs.setdefault(name, {"minutes": {}, "steps_s": {}})
                e["minutes"][rid] = mins
                e["steps_s"][rid] = steps
    for e in gates.values():
        e["plan_proof_s"] = plan(list(e["proof_s"].values()))
        e["plan_suite_s"] = plan(list(e["suite_s"].values()))
        for k in e["jobs"]:
            e["jobs"][k] = sorted(set(e["jobs"][k]))
    for e in jobs.values():
        e["plan_minutes"] = round(max(e["minutes"].values()) * SAFETY, 1)
    return {
        "schema": SCHEMA,
        "generated_by": "scripts/ci/gate-costs-from-run.py",
        "method": "proof_s: time from a gate's `harness: proving` line to its last mutation "
                  "line (baseline, mutated runs and rebuilds). suite_s: the `(Ns)` of its "
                  "`harness: <gate> -> <State>` line. phases_s: the `harness: phases` lines. "
                  "plan_*: the max over the runs times safety_factor, rounded up.",
        "safety_factor": SAFETY,
        "runs": [str(r[0]) for r in runs],
        "gates": dict(sorted(gates.items())),
        "jobs": dict(sorted(jobs.items())),
    }


def gh(args):
    return subprocess.run(["gh"] + args, check=True, capture_output=True, text=True).stdout


def fetch(repo, run_id):
    doc = json.loads(gh(["run", "view", str(run_id), "-R", repo, "--json", "jobs"]))
    logs = {}
    for j in doc.get("jobs", []):
        if not j["name"].startswith("gate-"):
            continue
        try:
            # A job log carries terminal escapes (ANSI colour); newer gh refuses to
            # print them unless told to. Only the `harness:` lines are read.
            logs[j["name"]] = gh(
                ["api", "--allow-escape-sequences", f"repos/{repo}/actions/jobs/{j['databaseId']}/logs"]
            )
        except subprocess.CalledProcessError:
            print(f"warning: no log for job {j['name']} of run {run_id}", file=sys.stderr)
    return logs, doc


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("runs", nargs="*")
    ap.add_argument("--repo", default="anzellai/sky")
    ap.add_argument("--out", default="docs/perf/ci-gate-costs.json")
    ap.add_argument("--logs", action="append", default=[], help="DIR=RUN_ID")
    ap.add_argument("--jobs", action="append", default=[], help="FILE=RUN_ID")
    a = ap.parse_args(argv)
    if not a.runs and not a.logs:
        ap.error("give RUN_ID(s) or --logs DIR=RUN_ID")
    jobs_files = dict(reversed(j.split("=", 1)) for j in a.jobs)
    runs = []
    for spec in a.logs:
        d, rid = spec.rsplit("=", 1)
        logs = {}
        for f in sorted(os.listdir(d)):
            if f.endswith(".log"):
                with open(os.path.join(d, f), encoding="utf-8", errors="replace") as fh:
                    logs[f[:-4]] = fh.read()
        jd = None
        if rid in jobs_files:
            with open(jobs_files[rid], encoding="utf-8") as fh:
                jd = json.load(fh)
        runs.append((rid, logs, jd))
    for rid in a.runs:
        logs, doc = fetch(a.repo, rid)
        runs.append((rid, logs, doc))
    out = build(runs)
    with open(a.out, "w", encoding="utf-8") as fh:
        json.dump(out, fh, indent=2, sort_keys=False)
        fh.write("\n")
    print(f"{a.out}: {len(out['gates'])} gate(s), {len(out['jobs'])} job(s), "
          f"from run(s) {', '.join(out['runs'])}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
