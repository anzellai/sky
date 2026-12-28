#!/usr/bin/env python3
"""Which release steps a green rust-ci run of THE SAME TREE already ran.

The release check runs on a commit whose per-commit rust-ci run it also
requires green (`verify-ci-green`). Several release jobs run exactly the
commands some rust-ci jobs ran on that tree (the workspace tests, the ty and
sky tests, the codegen build of every example, the corpus gates, the doc
examples). This script finds that run and says, per group of
scripts/ci/rust-ci-reuse.json, whether the release may stand on it.

A group is reused only when ALL of these hold:

* reuse is allowed (`--allowed true`: never on a tag or a cold dispatch);
* a rust-ci.yml run of this repository (never a fork) for this head commit
  has finished with conclusion `success`, and its `ci-green` job succeeded
  (read from the Actions API);
* that run's `ci-verdict` artifact names the same tree as this checkout
  (a pull_request run tests the merge commit: equal only when the branch is
  up to date with its base);
* every rust-ci job of the group is `success` in the verdict (a job the plan
  deselected is `skipped`, which does not count), and the plan selected the
  job groups listed under "plan".

Anything else, including any API or download error, reuses nothing: the
release then runs the steps itself. While a matching rust-ci run is still
queued or running, it waits (up to --wait-min), because the release needs
that run green anyway.

Writes `<group>=true|false` lines and `run=<id>` to --github-output.
"""

import argparse
import io
import json
import subprocess
import sys
import time
import zipfile


def gh_json(path):
    out = subprocess.run(
        ["gh", "api", path], check=True, capture_output=True, timeout=60
    ).stdout
    return json.loads(out)


def gh_bytes(path):
    return subprocess.run(
        ["gh", "api", path], check=True, capture_output=True, timeout=120
    ).stdout


def decide(groups, plan_need, verdict, tree, ci_green_ok):
    """Pure: the per-group answer for one candidate run's verdict."""
    ok = (
        ci_green_ok
        and isinstance(verdict, dict)
        and verdict.get("tree") == tree
        and isinstance(verdict.get("needs"), dict)
    )
    needs = verdict.get("needs", {}) if ok else {}
    plan = verdict.get("plan", {}) if ok else {}
    out = {}
    for g, jobs in groups.items():
        out[g] = bool(
            ok
            and all(
                (needs.get(j) or {}).get("result") == "success" for j in jobs
            )
            and all(plan.get(k) == "true" for k in plan_need.get(g, []))
        )
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True)
    ap.add_argument("--sha", required=True)
    ap.add_argument("--tree", required=True)
    ap.add_argument("--allowed", required=True)
    ap.add_argument("--map", required=True)
    ap.add_argument("--wait-min", type=float, default=35)
    ap.add_argument("--github-output", required=True)
    a = ap.parse_args()
    spec = json.load(open(a.map))
    groups, plan_need = spec["groups"], spec["plan"]
    answer = {g: False for g in groups}
    run_id = ""

    if a.allowed == "true":
        deadline = time.time() + a.wait_min * 60
        while True:
            try:
                runs = gh_json(
                    f"repos/{a.repo}/actions/workflows/rust-ci.yml/runs"
                    f"?head_sha={a.sha}&per_page=20"
                )["workflow_runs"]
            except Exception as e:  # noqa: BLE001 - any failure reuses nothing
                print(f"ci-reuse: cannot list rust-ci runs ({e}); reusing nothing")
                break
            runs = [
                r
                for r in runs
                if (r.get("head_repository") or {}).get("full_name") == a.repo
            ]
            done = [
                r for r in runs if r["status"] == "completed" and r["conclusion"] == "success"
            ]
            pending = [r for r in runs if r["status"] != "completed"]
            if done:
                r = max(done, key=lambda r: r["run_started_at"] or "")
                run_id = str(r["id"])
                try:
                    jobs = gh_json(f"repos/{a.repo}/actions/runs/{run_id}/jobs?per_page=100")
                    green = any(
                        j["name"] == "ci-green" and j["conclusion"] == "success"
                        for j in jobs["jobs"]
                    )
                    arts = gh_json(f"repos/{a.repo}/actions/runs/{run_id}/artifacts")
                    art = [x for x in arts["artifacts"] if x["name"] == "ci-verdict" and not x["expired"]]
                    verdict = {}
                    if art:
                        z = zipfile.ZipFile(io.BytesIO(gh_bytes(f"repos/{a.repo}/actions/artifacts/{art[0]['id']}/zip")))
                        verdict = json.loads(z.read("ci-verdict.json"))
                    answer = decide(groups, plan_need, verdict, a.tree, green)
                    print(
                        f"ci-reuse: rust-ci run {run_id} (event {r['event']}): ci-green "
                        f"{'success' if green else 'NOT success'}, verdict tree "
                        f"{verdict.get('tree', 'absent')}, this tree {a.tree}"
                    )
                except Exception as e:  # noqa: BLE001
                    print(f"ci-reuse: cannot read rust-ci run {run_id} ({e}); reusing nothing")
                break
            if not pending or time.time() > deadline:
                print("ci-reuse: no green rust-ci run of this commit; reusing nothing")
                break
            print(f"ci-reuse: rust-ci run {pending[0]['id']} still {pending[0]['status']}; waiting")
            time.sleep(30)
    else:
        print("ci-reuse: a tag or cold run reuses nothing")

    with open(a.github_output, "a") as f:
        for g, v in answer.items():
            print(f"  {g}: {'REUSED from rust-ci run ' + run_id if v else 'run here'}")
            f.write(f"{g}={'true' if v else 'false'}\n")
        f.write(f"run={run_id}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
