#!/usr/bin/env python3
"""One release check per tree: a dispatched check stops when an earlier one
of the SAME TREE is still running.

The workflow's concurrency group is per ref, and a newer dispatch on a ref
cancels the older (`cancel-in-progress` on a dispatch). That leaves one case:
two refs with the same tree (a branch and its squash merge on main, or two
branches at one commit). Two checks of one tree prove the same thing twice,
and each takes about 580 job-minutes of the shared runners (release run
52210917791), so the later one cancels ITSELF and names the earlier one.

A tag run, a dispatch on a tag ref and a cold dispatch are never cancelled:
each proves its tree cold whatever else runs (CLAUDE.md 0.2.1), and an
ordinary check of the same tree proves nothing a cold one needs. Only runs of release.yml in this
repository are read (never a fork). Any API error cancels nothing: the check
then runs, which is the safe direction.

  one-check-per-tree.py --repo R --run ID --event E --ref REF
                        --reuse-allowed true|false --tree T [--dry-run]
"""

import argparse
import json
import subprocess
import sys


def gh_json(path):
    out = subprocess.run(
        ["gh", "api", path], check=True, capture_output=True, timeout=60
    ).stdout
    return json.loads(out)


def earlier_same_tree(own_id, own_created, runs, tree_of, tree, repo, own_branch=None):
    """Pure: the id of an earlier release check of `tree` that is still
    queued or running, else None.

    A run on this run's own ref is skipped: the concurrency group already
    cancels it (it stays `in_progress` while it cancels), and deferring to it
    would leave no check of the tree at all.

    `runs` are workflow-run objects of release.yml; `tree_of(sha)` gives a
    commit's tree (None when it cannot be read)."""
    for r in sorted(runs, key=lambda r: (r.get("created_at", ""), r.get("id", 0))):
        if r.get("id") == own_id:
            continue
        if own_branch is not None and r.get("head_branch") == own_branch:
            continue
        if r.get("status") not in ("queued", "in_progress", "waiting", "pending", "requested"):
            continue
        if (r.get("head_repository") or {}).get("full_name") != repo:
            continue
        if r.get("event") not in ("workflow_dispatch", "push"):
            continue
        created = r.get("created_at", "")
        if not created or created > own_created or (created == own_created and r.get("id", 0) > own_id):
            continue
        if tree_of(r.get("head_sha", "")) == tree:
            return r["id"]
    return None


def exempt(event, ref, reuse_allowed):
    """Pure: why this run is never cancelled, or None."""
    if event != "workflow_dispatch":
        return f"a {event} run is never cancelled"
    if ref.startswith("refs/tags/"):
        return "a run on a tag ref is never cancelled"
    if reuse_allowed != "true":
        return "a cold dispatch is never cancelled (it reuses nothing)"
    return None


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--repo", required=True)
    ap.add_argument("--run", type=int, required=True)
    ap.add_argument("--event", required=True)
    ap.add_argument("--ref", required=True)
    ap.add_argument("--reuse-allowed", required=True)
    ap.add_argument("--tree", required=True)
    ap.add_argument("--dry-run", action="store_true")
    a = ap.parse_args(argv)
    why = exempt(a.event, a.ref, a.reuse_allowed)
    if why:
        print(f"one-check-per-tree: {why}")
        return 0
    try:
        own = gh_json(f"repos/{a.repo}/actions/runs/{a.run}")
        runs = []
        for status in ("in_progress", "queued"):
            runs += gh_json(
                f"repos/{a.repo}/actions/workflows/release.yml/runs?status={status}&per_page=50"
            ).get("workflow_runs", [])
        cache = {}

        def tree_of(sha):
            if sha not in cache:
                try:
                    cache[sha] = gh_json(f"repos/{a.repo}/git/commits/{sha}")["tree"]["sha"]
                except (subprocess.SubprocessError, KeyError, ValueError):
                    cache[sha] = None
            return cache[sha]

        other = earlier_same_tree(a.run, own.get("created_at", ""), runs, tree_of, a.tree, a.repo,
                                  own.get("head_branch"))
    except (subprocess.SubprocessError, KeyError, ValueError) as e:
        print(f"one-check-per-tree: cannot read the release runs ({e}); this check runs")
        return 0
    if other is None:
        print(f"one-check-per-tree: no earlier release check of tree {a.tree} is running")
        return 0
    url = f"https://github.com/{a.repo}/actions/runs/{other}"
    print(f"::warning::release check {other} ({url}) already checks tree {a.tree}; "
          f"this run cancels itself. Its proofs are reused by a later check of this tree.")
    if a.dry_run:
        return 0
    try:
        subprocess.run(["gh", "api", "-X", "POST", f"repos/{a.repo}/actions/runs/{a.run}/cancel"],
                       check=True, capture_output=True, timeout=60)
    except subprocess.SubprocessError as e:
        print(f"one-check-per-tree: the cancel failed ({e}); this check runs")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
