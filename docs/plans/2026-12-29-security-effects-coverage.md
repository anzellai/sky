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
   (`Audit.verify`; for `keyFileAt`, `Google.accessToken` and its relatives). Command: the module headers of
   `sky-stdlib/Std/Audit.sky`, `Std/Ai/Cloud/Google.sky`, `Std/Ai/Train.sky`.
5. The `leak-gate` job of `rust-ci.yml` installs `sky-out/sky` with
   `scripts/build.sh` and runs `harness --only leak-idle` on every commit.
   The `apps-relay` gate needs the same compiler. Its release runs measured
   8 to 18 s per baseline (`docs/perf/ci-gate-costs.json`, fact 6).
   Command: `grep -n '^  leak-gate:' -A45 .github/workflows/rust-ci.yml`.
6. `docs/perf/ci-gate-costs.json` holds costs measured in release runs
   (keyed by run id). For `apps-relay` it has two runs, both with two
   mutations. No run with five mutations exists yet. Command:
   `python3 -c "import json;print(json.load(open('docs/perf/ci-gate-costs.json'))['gates']['apps-relay']['phases_s'].keys())"`.

## Design

1. `project::security::effects::stdlib_effects` lists every exposed stdlib
   function that reaches an effect: a kernel of an effect family, or a
   kernel whose Go body or a helper it calls (two levels, helpers with a fan-in
   of at most 6, calls into the subpackages of `runtime-go/rt` included)
   calls an `os` file function, `os.Link` or `filepath.Walk`, `exec.Command`,
   opens or listens on a network connection (HTTP, `net`, TLS, SMTP,
   WebSocket) or opens a database (`sql.Open`, Redis, `pgxpool`); and, to a
   fixed point, a stdlib function whose body references one. Three shared
   helpers whose job is an effect (`aiFileSha256`, `aiWriteFileAtomic`,
   `fileExists`) are followed by name. It also says whether a parameter is a `String` or a
   `Maybe String`.
2. The test `every_effectful_stdlib_function_is_classed` fails for each such
   function with a `String` parameter that is not a sink, not a sanitiser and
   not in `SAFE_EFFECTS` (a module and its function names, each by name, with
   the reason). It also fails for a stale `SAFE_EFFECTS` entry, and when the
   Go scan sees none of `Csv.parseStreamFromFile`, `Db.open` and
   `Image.Canvas.loadFont`, which reach an effect only through Go code.
3. New sinks from the first run: `Image.Canvas.loadFont`,
   `Ai.Dataset.fromJsonLines`, `fromJsonl`, `fromCsv`, `writeJsonl` (paths)
   and `WebSocket.connect` (URL), and the builder `Audit.jsonLines` (the path
   of an audit log that a later call opens). The rest are listed as safe with
   reasons, by name, `Db.open` among them (the operator's DSN). The AI
   artefact store joins a key onto its folder without refusing `..`
   (`Store.localPath`), so the key-taking functions of `Std.Ai.Store`, the
   run-folder functions of `Std.Ai.Train`, the name-taking reads of
   `Std.Ai.Registry`, and `Process.withCwd` are path sinks too. The
   remaining safe entries are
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
- A builder or a config value that carries the path or URL to a later
  effectful call is not flagged: the detector sees only a function that
  takes the `String` and reaches the effect itself (a `String` inside a
  record or an opaque type is not seen either). Such builders stay in the
  hand list (`Http.withUrl`, `WebSocket.defaultCfg`, `Audit.jsonLines`).
- A sink entry classes the whole function, whichever `String` parameter it
  names. A second path parameter of a sink function is not flagged apart.
- The fan-in cut-off (6) is a fixed setting. A helper that gains callers can
  stop being followed: a function then drops out of the list, its safe entry
  turns stale, and the test goes red on an unrelated change. That is noise,
  not a hole: the entry is then removed with a look at the function.
- Anyone who can change the test can add a safe entry. Review of the diff is
  the guard.
- `leak-gate` takes about 20 s longer. The binding limit is the T1 tier
  budget (`T1_CEILING_SECONDS` 900 s plus 10 %, 1200 s with a cold Go
  cache, checked by `assert-tier-budget.sh`). The last green runs took 567
  to 678 s. It runs on every code change (the plan's `linux` group), not on
  a change to docs only.
- A function whose path or URL is a field of a record-alias parameter
  (`Http.request { base | url = … }`, `Process.runCommand`,
  `WebSocket.connectWith`) has no `String` parameter, so the test does not
  see it. This gap is older than this change. Open item O2.
- `Store.localPath` itself still accepts `..`. The analysis now reports a
  flow to it, but the stdlib does not refuse it. Open item O3: refuse `..`
  and absolute keys in `localPath`, with a test.
- The Go call list is fixed. A call outside it (a request sent with
  `client.Do` from a request another function built) is not seen.
- SQL run on a `Db` handle stays in the hand list (the SQL sinks). The
  detector sees only the open of a database.
- Rollback: revert the commit.

## Tests

- `every_effectful_stdlib_function_is_classed`: it fails when a safe entry
  is removed (checked: removing `Std.Webview` names `Std.Webview.bundled`).
- Unit tests in `effects.rs`: the Go call matcher, the module header
  reader, the kernel-bound definition reader and the annotation reader.
- `store_keys_and_working_folders_are_paths`: `Store.putAt store req.body`
  and `Process.withCwd req.body` fire `sky/path-traversal`.
- The rules and corpus tests still pass with the new sinks.

## Done criteria

1. `cd rust && cargo test -p project --test security_rules` passes.
2. `cd rust && cargo test -p project --lib security` passes.
3. `cd rust && cargo test -p project --test security_corpus` passes.
4. `cd rust && cargo test -p xtask --test workflows_parse` passes.
5. The `leak-gate` job of the pull request runs `apps-relay` and it passes:
   `gh run view <id> -R anzellai/sky --job <leak-gate job id> --log | grep -E 'harness: apps-relay -> Pass|HARNESS VERDICT: PASS'`
   prints both lines.
6. `python3 -I piv.pyz validate` passes after the final record (`piv.pyz`
   from the kit's `dist/v1`, as AGENTS.md says), and
   `gh pr checks <n> -R anzellai/sky` shows every check passed or skipped.

## Progress log

- 2026-12-29: the detector, the test, the sinks and the CI step are written.
  O1: the `apps-relay` cost in `docs/perf/ci-gate-costs.json` waits for the
  first release check with five mutations.
- 2026-12-29: design review round 1: CHANGES (2 blocker, 3 major, 5 minor).
  Fixed: the Go scan now knows `sql.Open`, Redis, SMTP, WebSocket and
  `filepath.Walk`, and follows calls into the rt subpackages (it then flags
  `Db.open`, classed as safe); criterion 5 greps the harness verdict lines;
  the AI modules are listed by name, not `"*"`; `Audit.jsonLines` is a
  sink; the builder gap, the parameter-index limit, the fan-in setting and
  the review guard are written in Risks; the test asserts that the Go scan
  ran.
- 2026-12-29: design review round 2: CHANGES (1 blocker, 3 major, 5 minor).
  Fixed: the key, folder and name parameters of `Std.Ai.Store`,
  `Std.Ai.Train` and `Std.Ai.Registry`, and `Process.withCwd`, are path
  sinks, with a flow test; `os.Link`, `net.Listen` and `pgxpool.New` are
  known calls; three effectful shared helpers are followed by name (following
  every effectful helper flagged 663 functions, mostly through a panic
  logger); record-alias parameters (O2), `Store.localPath` (O3), the fixed
  call list and SQL are written in Risks; the tier budget, the job scope of
  criterion 5 and fact 4 are corrected.
- 2026-12-29: design review round 3: CHANGES (1 blocker, 3 major, 7 minor).
  Fixed in code: `Ai.Dataset.load` and `loadJson` are path sinks (the
  digest is joined into a path unchecked); `Registry.resolve` and `version`
  are back in the safe list (they look the name up by SQL); a
  `workflows_parse` assertion keeps `apps-relay` in a per-commit job that
  `ci-green` needs (checked: removing it turns the test red). Not fixed, for
  the owner: a reconciliation pass with no fan-in cut and a deeper call
  depth (the reviewer's copy of the scan finds about 56 more kernels, among
  them `Webview.url`), the one-level subpackage read, comment-aware header
  reading, `List String` parameters, and O3 (`Store.localPath`). Three
  rounds are spent, so by PIV the owner decides how to go on.
- 2026-12-29: the owner accepts the change as it is and asks to go on. The
  open items are recorded here and stay open after the merge:
  - R1. A deeper reconciliation pass: with no fan-in cut, following every
    shared Go helper that has an effect flags 663 functions, mostly through
    a panic logger; a reviewer's copy of the scan with a deeper call depth
    finds about 56 more kernels (for example `Webview.url`). It needs a
    design choice before it can be a test.
  - O2. A path or URL inside a record-alias parameter
    (`Http.request { base | url = … }`, `Process.runCommand`,
    `WebSocket.connectWith`) is not seen by the test.
  - O3. `Ai.Store.localPath` should refuse `..` and absolute keys at run
    time; today only the analysis reports a flow to it.
  - O1. The `apps-relay` cost in `docs/perf/ci-gate-costs.json` waits for
    the first release check with five mutations.
  #528 and #538 are merged; `main` is merged into this branch.
