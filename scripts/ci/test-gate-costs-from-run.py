#!/usr/bin/env python3
"""Offline contract test for scripts/ci/gate-costs-from-run.py.

The log lines below are the shapes `xtask harness` prints (mod.rs and
falsify.rs::phase_line). A change to those lines must change this test, or
the cost file silently loses gates.
"""
import importlib.util
import os
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("costs", os.path.join(HERE, "gate-costs-from-run.py"))
costs = importlib.util.module_from_spec(spec)
spec.loader.exec_module(costs)

LOG = """\
2026-12-25T19:38:38.8699566Z harness: proving reject …
2026-12-25T19:42:00.0000000Z harness: phases reject / reject.neutralise-axis: baseline 200s, rebuild 0s, mutated 190s, revert-rebuild 0s
2026-12-25T19:46:55.3680050Z harness: reject / reject.neutralise-axis -> PROVEN (496s)
2026-12-25T19:46:55.3681100Z harness: reject / reject.tuple-covers -> PROVEN (496s)
2026-12-25T19:46:55.3682490Z harness: proving canary …
2026-12-25T19:46:55.4000000Z harness: canary / canary.noop -> VACUOUS (0s)
2026-12-25T19:50:00.0000000Z harness: running sky-verify (budget 2400s) …
2026-12-25T19:55:24.0000000Z harness: sky-verify -> Pass (324s)
2026-12-25T19:55:25.0000000Z some unrelated output -> Pass (9s)
"""

JOBS = {"jobs": [{
    "name": "gate-falsifiers-3",
    "startedAt": "2026-12-25T19:33:00Z", "completedAt": "2026-12-25T20:20:00Z",
    "steps": [{"name": "Falsifier verification (group 3)",
               "startedAt": "2026-12-25T19:38:00Z", "completedAt": "2026-12-25T20:19:00Z"}],
}]}


class Parse(unittest.TestCase):
    def test_proof_suite_and_phase_lines(self):
        proofs, suites, phases = costs.parse_log(LOG)
        self.assertEqual(proofs["reject"], 496)
        self.assertEqual(proofs["canary"], 0)
        self.assertEqual(suites, {"sky-verify": 324})
        self.assertEqual(phases[("reject", "reject.neutralise-axis")],
                         {"baseline": 200, "rebuild": 0, "mutated": 190, "revert_rebuild": 0})

    def test_the_plan_is_the_max_of_the_runs_times_the_safety_factor(self):
        slower = LOG.replace("19:46:55.3680050Z", "19:48:38.8699566Z").replace(
            "19:46:55.3681100Z", "19:48:38.8699566Z")
        out = costs.build([("1", {"gate-falsifiers-3": LOG}, JOBS),
                           ("2", {"gate-falsifiers-3": slower}, None)])
        r = out["gates"]["reject"]
        self.assertEqual(r["proof_s"], {"1": 496, "2": 600})
        self.assertEqual(r["plan_proof_s"], 690)  # ceil(600 * 1.15)
        self.assertEqual(r["jobs"], {"1": ["gate-falsifiers-3"], "2": ["gate-falsifiers-3"]})
        self.assertEqual(out["gates"]["sky-verify"]["plan_suite_s"], 373)
        j = out["jobs"]["gate-falsifiers-3"]
        self.assertEqual(j["minutes"], {"1": 47.0})
        self.assertEqual(j["steps_s"]["1"]["Falsifier verification (group 3)"], 2460)
        self.assertEqual(out["runs"], ["1", "2"])
        self.assertEqual(out["schema"], costs.SCHEMA)

    def test_a_line_that_is_not_the_harness_is_ignored(self):
        _, suites, _ = costs.parse_log("2026-12-25T19:55:25.0Z cargo: x -> Pass (9s)\n")
        self.assertEqual(suites, {})


if __name__ == "__main__":
    unittest.main()
