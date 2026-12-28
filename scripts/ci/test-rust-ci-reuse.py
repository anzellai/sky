#!/usr/bin/env python3
"""Offline contract test of scripts/ci/rust-ci-reuse.py `decide`."""

import importlib.util
import os
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("reuse", os.path.join(HERE, "rust-ci-reuse.py"))
reuse = importlib.util.module_from_spec(spec)
spec.loader.exec_module(reuse)

GROUPS = {"core": ["a", "b"], "docs": ["d"]}
PLAN = {"core": ["linux"], "docs": ["linux", "docs"]}


def verdict(tree="T", **results):
    return {
        "tree": tree,
        "needs": {k: {"result": v} for k, v in results.items()},
        "plan": {"linux": "true", "docs": "true"},
    }


class Decide(unittest.TestCase):
    def test_all_green_same_tree_reuses(self):
        v = verdict(a="success", b="success", d="success")
        self.assertEqual(reuse.decide(GROUPS, PLAN, v, "T", True), {"core": True, "docs": True})

    def test_another_tree_reuses_nothing(self):
        v = verdict("U", a="success", b="success", d="success")
        self.assertEqual(reuse.decide(GROUPS, PLAN, v, "T", True), {"core": False, "docs": False})

    def test_ci_green_not_green_reuses_nothing(self):
        v = verdict(a="success", b="success", d="success")
        self.assertEqual(reuse.decide(GROUPS, PLAN, v, "T", False), {"core": False, "docs": False})

    def test_a_skipped_job_is_not_a_pass(self):
        v = verdict(a="success", b="skipped", d="success")
        self.assertEqual(reuse.decide(GROUPS, PLAN, v, "T", True), {"core": False, "docs": True})

    def test_a_missing_job_is_not_a_pass(self):
        v = verdict(a="success", d="success")
        self.assertFalse(reuse.decide(GROUPS, PLAN, v, "T", True)["core"])

    def test_a_deselected_plan_group_is_not_a_pass(self):
        v = verdict(a="success", b="success", d="success")
        v["plan"]["docs"] = "false"
        self.assertEqual(reuse.decide(GROUPS, PLAN, v, "T", True), {"core": True, "docs": False})

    def test_no_verdict_reuses_nothing(self):
        self.assertEqual(reuse.decide(GROUPS, PLAN, {}, "T", True), {"core": False, "docs": False})


if __name__ == "__main__":
    unittest.main()
