#!/usr/bin/env python3
"""Offline contract of scripts/ci/ci-plan.py: which jobs a change selects."""
import importlib.util
from pathlib import Path
import unittest

SPEC = importlib.util.spec_from_file_location("ci_plan", Path(__file__).with_name("ci-plan.py"))
plan = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(plan)

LINUX = {j for j, g in plan.JOB_GROUPS.items() if g == "linux"}
MACOS = {j for j, g in plan.JOB_GROUPS.items() if g == "macos"}
DOCS = {j for j, g in plan.JOB_GROUPS.items() if g == "docs"}
MLX = {j for j, g in plan.JOB_GROUPS.items() if g == "mlx"}


class Plan(unittest.TestCase):
    def run_plan(self, event, paths):
        groups, deselected, reason = plan.plan(event, paths)
        return groups, set(deselected), reason

    def test_main_and_dispatch_run_everything(self):
        for event in ("workflow_dispatch", "merge_group"):
            groups, desel, _ = self.run_plan(event, ["docs/README.md"])
            self.assertEqual(groups, set(plan.GROUPS), event)
            self.assertEqual(desel, set(), event)
        # A push runs every job; the MLX test only when one of its inputs, its
        # set-up or its job changed (or the paths could not be read).
        for paths in ([], ["sky-stdlib/Std/Ai/Train.sky"], ["runtime-go/rt/ai_train.go"],
                      ["rust/crates/sky/tests/ai_train_native_live.rs"],
                      [".github/workflows/rust-ci.yml"],
                      [".github/actions/sky-trainer/action.yml"],
                      [".github/actions/rust-toolchain/action.yml"],
                      ["scripts/ci/install-rust-toolchain.sh"]):
            groups, desel, _ = self.run_plan("push", paths)
            self.assertEqual(groups, set(plan.GROUPS), paths)
            self.assertEqual(desel, set(), paths)
        for paths in (["docs/README.md"], ["rust/crates/ty/src/lib.rs", "sky-stdlib/Sky/Core/List.sky"],
                      ["scripts/build.sh"], [".github/workflows/release.yml"], ["flake.nix"]):
            groups, desel, reason = self.run_plan("push", paths)
            self.assertEqual(groups, set(plan.GROUPS) - {"mlx"}, paths)
            self.assertEqual(desel, MLX, paths)
            self.assertIn("MLX", reason)
        self.assertEqual(MLX, {"ai-train-mlx-live"})

    def test_a_pull_request_runs_mlx_only_with_macos_and_an_input(self):
        groups, _, _ = self.run_plan("pull_request", ["runtime-go/rt/webview_darwin.go"])
        self.assertIn("macos", groups)
        self.assertNotIn("mlx", groups)
        groups, _, _ = self.run_plan("pull_request", ["runtime-go/rt/ai_train_mlx.go"])
        self.assertIn("mlx", groups)

    def test_docs_only_runs_the_docs_group_alone(self):
        groups, desel, reason = self.run_plan(
            "pull_request", ["docs/skyui/overview.md", "README.md", "examples/13-skyshop/README.md"]
        )
        self.assertEqual(groups, {"docs"})
        self.assertEqual(desel, LINUX | MACOS | MLX)
        self.assertIn("documentation", reason)

    def test_the_docs_files_gates_read_are_not_documentation(self):
        for p in ("docs/coverage/ledger.md", "docs/errors/E2001.md", "docs/perf/sizing.md",
                  "templates/CLAUDE.md"):
            groups, _, _ = self.run_plan("pull_request", [p])
            self.assertIn("linux", groups, p)

    def test_a_stdlib_change_runs_linux_not_macos(self):
        groups, desel, _ = self.run_plan("pull_request", ["sky-stdlib/Sky/Core/List.sky"])
        self.assertEqual(groups, {"docs", "linux"})
        self.assertEqual(desel, MACOS | MLX)

    def test_an_apple_path_adds_macos(self):
        for p in ("runtime-go/rt/webview_darwin.go", "rust/crates/sky/src/native_ios.rs",
                  "scripts/ai/device/ios/build.sh"):
            groups, _, _ = self.run_plan("pull_request", [p])
            self.assertIn("macos", groups, p)

    def test_a_dependency_bump_outside_the_code_runs_only_its_readers(self):
        # Dependabot's npm group touches the browser tooling's manifest and
        # lock: only `supply-chain` (always) reads them per commit.
        groups, desel, _ = self.run_plan("pull_request", ["package.json", "package-lock.json"])
        self.assertEqual(groups, {"docs"})
        self.assertEqual(desel, LINUX | MACOS | MLX)
        # Its docker group moves the release Dockerfile's base image: the sky
        # tests read it, the macOS jobs do not.
        groups, desel, _ = self.run_plan("pull_request", ["Dockerfile"])
        self.assertEqual(groups, {"docs", "linux"})
        self.assertEqual(desel, MACOS | MLX)
        # Its cargo and gomod groups touch code the map knows.
        for p in ("rust/Cargo.lock", "runtime-go/go.sum", "tools/sky-ffi-inspect/go.mod"):
            groups, _, _ = self.run_plan("pull_request", [p])
            self.assertEqual(groups, {"docs", "linux"}, p)
        # A file of the same name in another folder is not the same file.
        for p in ("examples/x/package.json", "docs/Dockerfile", "package.json.bak"):
            groups, _, _ = self.run_plan("pull_request", [p])
            self.assertNotEqual(groups, {"docs"}, p)
        # On a push, neither selects the MLX test.
        groups, _, _ = self.run_plan("push", ["package-lock.json", "Dockerfile"])
        self.assertNotIn("mlx", groups)

    def test_an_unknown_path_runs_everything_but_mlx(self):
        for p in ("scripts/build.sh", "flake.nix", "newdir/x", ".github/workflows/release.yml"):
            groups, desel, reason = self.run_plan("pull_request", ["docs/a.md", p])
            self.assertEqual(groups, set(plan.GROUPS) - {"mlx"}, p)
            self.assertEqual(desel, MLX, p)
            self.assertIn("unmapped", reason)
            self.assertIn("MLX", reason)
        # rust-ci.yml selects it only when its MLX job (or the workflow head)
        # changed, or that could not be read.
        groups, desel, _ = self.run_plan("pull_request", [".github/workflows/rust-ci.yml"])
        self.assertEqual(groups, set(plan.GROUPS))
        self.assertEqual(desel, set())
        groups, desel, _ = plan.plan("pull_request", [".github/workflows/rust-ci.yml"], False)
        self.assertEqual(groups, set(plan.GROUPS) - {"mlx"})
        self.assertEqual(set(desel), MLX)

    def test_the_mlx_job_block_is_compared_with_its_comments(self):
        wf = ("on: push\nenv:\n  A: 1\njobs:\n  x:\n    runs-on: a\n"
              "  ai-train-mlx-live:\n    runs-on: macos-latest\n    # why\n"
              "    steps:\n      - run: t\n  # next job\n  leak-gate:\n    runs-on: b\n")
        block = plan.job_block(wf, "ai-train-mlx-live")
        self.assertIn("runs-on: macos-latest", block)
        self.assertNotIn("leak-gate", block)
        self.assertIn("# why", block)
        self.assertNotEqual(block, plan.job_block(wf.replace("# why", "# other"), "ai-train-mlx-live"))
        self.assertNotEqual(block, plan.job_block(wf.replace("run: t", "run: u"), "ai-train-mlx-live"))
        self.assertEqual(block, plan.job_block(wf.replace("runs-on: b", "runs-on: c"), "ai-train-mlx-live"))
        self.assertIsNone(plan.job_block(wf, "absent"))
        # A comment at column 0 inside the block does not end it.
        wf0 = wf.replace("    # why\n", "# why\n")
        self.assertNotEqual(plan.job_block(wf0, "ai-train-mlx-live"),
                            plan.job_block(wf0.replace("run: t", "run: u"), "ai-train-mlx-live"))
        self.assertNotEqual(plan.workflow_head(wf), plan.workflow_head(wf.replace("A: 1", "A: 2")))
        self.assertEqual(plan.workflow_head(wf), plan.workflow_head(wf.replace("run: t", "run: u")))

    def test_no_paths_runs_everything(self):
        groups, desel, _ = self.run_plan("pull_request", [])
        self.assertEqual(groups, set(plan.GROUPS))
        self.assertEqual(desel, set())

    def test_the_always_jobs_are_never_deselected(self):
        _, desel, _ = self.run_plan("pull_request", ["docs/a.md"])
        for j, g in plan.JOB_GROUPS.items():
            if g == "always":
                self.assertNotIn(j, desel)
        self.assertTrue(DOCS)


if __name__ == "__main__":
    unittest.main()
