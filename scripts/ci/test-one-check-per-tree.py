#!/usr/bin/env python3
"""Offline contract test of scripts/ci/one-check-per-tree.py."""

import importlib.util
import os
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("one", os.path.join(HERE, "one-check-per-tree.py"))
one = importlib.util.module_from_spec(spec)
spec.loader.exec_module(one)

REPO = "o/r"
TREES = {"s1": "T", "s2": "T", "s3": "U"}


def run(i, sha, created, status="in_progress", event="workflow_dispatch", repo=REPO, branch=None):
    return {"id": i, "head_sha": sha, "created_at": created, "status": status,
            "event": event, "head_repository": {"full_name": repo},
            "head_branch": branch or f"b{i}"}


def decide(own_id, own_created, runs, tree="T"):
    return one.earlier_same_tree(own_id, own_created, runs, TREES.get, tree, REPO)


class Decide(unittest.TestCase):
    def test_an_earlier_running_check_of_the_tree_wins(self):
        runs = [run(1, "s1", "2026-12-28T01:00:00Z"), run(2, "s2", "2026-12-28T02:00:00Z")]
        self.assertEqual(decide(2, "2026-12-28T02:00:00Z", runs), 1)

    def test_the_earlier_check_does_not_defer_to_a_later_one(self):
        runs = [run(1, "s1", "2026-12-28T01:00:00Z"), run(2, "s2", "2026-12-28T02:00:00Z")]
        self.assertIsNone(decide(1, "2026-12-28T01:00:00Z", runs))

    def test_a_run_on_the_same_ref_does_not_count(self):
        # The group cancels it; deferring to it would leave no check at all.
        runs = [run(1, "s1", "2026-12-28T01:00:00Z", branch="x")]
        self.assertIsNone(one.earlier_same_tree(2, "2026-12-28T02:00:00Z", runs, TREES.get, "T", REPO, "x"))
        self.assertEqual(one.earlier_same_tree(2, "2026-12-28T02:00:00Z", runs, TREES.get, "T", REPO, "y"), 1)

    def test_another_tree_does_not_count(self):
        runs = [run(1, "s3", "2026-12-28T01:00:00Z")]
        self.assertIsNone(decide(2, "2026-12-28T02:00:00Z", runs))

    def test_a_finished_run_does_not_count(self):
        runs = [run(1, "s1", "2026-12-28T01:00:00Z", status="completed")]
        self.assertIsNone(decide(2, "2026-12-28T02:00:00Z", runs))

    def test_a_tag_run_of_the_tree_counts(self):
        runs = [run(1, "s1", "2026-12-28T01:00:00Z", event="push")]
        self.assertEqual(decide(2, "2026-12-28T02:00:00Z", runs), 1)

    def test_a_fork_or_another_event_does_not_count(self):
        runs = [run(1, "s1", "2026-12-28T01:00:00Z", repo="x/r"),
                run(3, "s1", "2026-12-28T01:00:00Z", event="pull_request")]
        self.assertIsNone(decide(2, "2026-12-28T02:00:00Z", runs))

    def test_an_unreadable_tree_does_not_count(self):
        runs = [run(1, "s9", "2026-12-28T01:00:00Z")]
        self.assertIsNone(decide(2, "2026-12-28T02:00:00Z", runs))

    def test_the_same_second_is_ordered_by_id(self):
        runs = [run(1, "s1", "2026-12-28T01:00:00Z"), run(2, "s2", "2026-12-28T01:00:00Z")]
        self.assertEqual(decide(2, "2026-12-28T01:00:00Z", runs), 1)
        self.assertIsNone(decide(1, "2026-12-28T01:00:00Z", runs))

    def test_a_tag_run_a_tag_dispatch_and_a_cold_dispatch_are_never_cancelled(self):
        self.assertIsNotNone(one.exempt("push", "refs/tags/v1.0.0", "false"))
        self.assertIsNotNone(one.exempt("workflow_dispatch", "refs/tags/v1.0.0", "true"))
        self.assertIsNotNone(one.exempt("workflow_dispatch", "refs/heads/x", "false"))
        self.assertIsNone(one.exempt("workflow_dispatch", "refs/heads/x", "true"))
        # main() returns before any API call for an exempt run.
        self.assertEqual(one.main(["--repo", REPO, "--run", "2", "--event", "push",
                                   "--ref", "refs/tags/v1", "--reuse-allowed", "false",
                                   "--tree", "T"]), 0)


if __name__ == "__main__":
    unittest.main()
