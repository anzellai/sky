# Class every effectful stdlib function, and run the relay probes on each commit

Type: test

## Goal

`sky check --security` (#528, #538) knows its sinks from a hand list. A
stdlib function that reads a file, starts a process or opens a connection,
and is not on the list, is a silent gap: `Csv.parseStreamFromFile` was one.
This change adds a lasting test. It finds every exposed stdlib function that
takes a `String` and reaches the file system, a process or the network, and
fails until each is a sink or listed as safe with a reason. It also runs the
`apps-relay` security probes on every commit, and records the cost data that
does not exist yet.

This change is based on #538 (and so on #528). It targets `main`, because
`rust-ci` runs only for a pull request into `main`. Merge it after #538.

## Facts

1. A stdlib function bound as `name = Ffi.kernel "X_y"` keeps no HIR body:
   the resolver binds its references to the kernel. Its kernel name is in the
   source text. Command:
   `grep -n '^readFile' -A2 sky-stdlib/Sky/Core/File.sky`.
2. Kernels are Go functions of `runtime-go/rt` named after the kernel
   (`File_readFile` in `rt.go`). Command:
   `grep -n 'func File_readFile(' runtime-go/rt/*.go`.
3. Kernel families named `File_`, `Process_`, `Subprocess_`, `Http_`,
   `HttpStream_` and `WebSocket_` work on files, processes or the network.
   Other kernels do it in their own body or a helper (`Audit_verifyFile`
   calls `verifyAuditFile`, which calls `os.Open`). Command:
   `grep -n 'func verifyAuditFile' -A30 runtime-go/rt/audit.go | grep os.Open`.
4. `Audit.verifyFile`, `Ai.Cloud.Google.keyFileAt` and
   `Ai.Train.readCloudFile` are not exposed by their modules, so app code
   cannot call them. Their exposed callers take no `String` path
   (`Audit.verify`, `Google.keyFile`). Command: the module headers of
   `sky-stdlib/Std/Audit.sky`, `Std/Ai/Cloud/Google.sky`, `Std/Ai/Train.sky`.
5. The `leak-gate` job of `rust-ci.yml` installs `sky-out/sky` with
   `scripts/build.sh` and runs `harness --only leak-idle` on every commit.
   The `apps-relay` gate needs the same compiler and takes about 20 s.
   Command: `grep -n '^  leak-gate:' -A45 .github/workflows/rust-ci.yml`.
6. `docs/perf/ci-gate-costs.json` holds costs measured in release runs
   (keyed by run id). For `apps-relay` it has two runs, both with two
   mutations. No run with five mutations exists yet. Command:
   `python3 -c "import json;print(json.load(open('docs/perf/ci-gate-costs.json'))['gates']['apps-relay']['phases_s'].keys())"`.

## Design

1. `project::security::effects::stdlib_effects` lists every exposed stdlib
   function that reaches an effect: a kernel of an effect family, or a
   kernel whose Go body or a helper it calls (two levels, helpers with a fan-in
   of at most 6) calls an `os` file function, `exec.Command` or opens a
   network connection; and, to a fixed point, a stdlib function whose body
   references one. It also says whether a parameter is a `String` or a
   `Maybe String`.
2. The test `every_effectful_stdlib_function_is_classed` fails for each such
   function with a `String` parameter that is not a sink, not a sanitiser and
   not in `SAFE_EFFECTS` (a module and names, or `"*"` for a module, with the
   reason). It also fails for a stale `SAFE_EFFECTS` entry.
3. New sinks from the first run: `Image.Canvas.loadFont`,
   `Ai.Dataset.fromJsonLines`, `fromJsonl`, `fromCsv`, `writeJsonl` (paths)
   and `WebSocket.connect` (URL). The rest are listed as safe with reasons:
   developer configuration of the AI lifecycle, in-memory functions the
   detector reaches through a shared helper, data on a connection a sink
   already covers, browser calls to the same site.
4. The three functions the owner named are not exposed (fact 4), so they
   are not in the list. The test covers them through their exposed callers.
5. `leak-gate` runs `harness --only leak-idle,apps-relay`. No path filter:
   the job already builds the compiler, the gate costs about 20 s, and a
   filter would add a rule to `scripts/ci/ci-plan.py`.
6. `ci-gate-costs.json` is not changed: the five-mutation cost is measured
   by the first release check after the merge. Open item O1.

## Risks and rollback

- The Go scan is text-based. It can miss an effect behind a shared helper,
  or flag a pure function through one. A miss stays a gap. A false flag
  needs a safe entry with its reason. The test catches new functions only
  as well as the scan sees them.
- `"*"` entries class a whole module: a new path-taking function there is
  not flagged. The modules so classed are the AI lifecycle modules, whose
  names come from the developer's configuration.
- `leak-gate` takes about 20 s longer. Its timeout is 25 min.
- Rollback: revert the commit.

## Tests

- `every_effectful_stdlib_function_is_classed`: it fails when a safe entry
  is removed (checked: removing `Std.Webview` names `Std.Webview.bundled`).
- Unit tests in `effects.rs`: the Go call matcher, the module header
  reader, the kernel-bound definition reader and the annotation reader.
- The rules and corpus tests still pass with the new sinks.

## Done criteria

1. `cd rust && cargo test -p project --test security_rules` passes.
2. `cd rust && cargo test -p project --lib security` passes.
3. `cd rust && cargo test -p project --test security_corpus` passes.
4. `cd rust && cargo test -p xtask --test workflows_parse` passes.
5. The `leak-gate` job of the pull request runs `apps-relay` and passes:
   `gh run view <id> -R anzellai/sky --log | grep 'apps-relay'`.
6. `python3 -I piv.pyz validate` passes after the final record, and every
   check of the pull request is green.

## Progress log

- 2026-12-29: the detector, the test, the sinks and the CI step are written.
  O1: the `apps-relay` cost in `docs/perf/ci-gate-costs.json` waits for the
  first release check with five mutations.
