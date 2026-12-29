# Plan: `sky check --security`, a source-level security analyser with SARIF output

Type: feat

## Goal

The goal as the owner gave it:

> add a source-level security analyser to the Sky compiler, `sky check
> --security`, that writes SARIF 2.1.0 which GitHub code scanning accepts
> (upload with `github/codeql-action/upload-sarif`), with results on exact
> `.sky` file lines.

When this is done, `sky check --security --format sarif --out sky.sarif`
reads the type-checked program of a project, finds flows of untrusted data
to dangerous calls, hard-coded secrets and revealed secrets in logs, and
writes a SARIF 2.1.0 file. Each result points at the exact `.sky` line and
column. The file validates against the SARIF 2.1.0 schema and stays inside
GitHub's upload limits. `--format text` (the default) and `--format json`
print the same findings. The first version is precise and low-noise: it
reports a flow only when the analysis can see the whole path.

## Facts

1. The type-checked program is available to an analysis without a Go build.
   `posture_facts::program_facts` loads the project with
   `build::load_source_db`, runs `ty::check_modules`, refuses a program with a
   build error, and walks `db.elaborated_body_of(module, def)`. Command:
   `sed -n 60,90p rust/crates/project/src/posture_facts.rs`.
2. The HIR is a small expression tree: `Var(Res)`, `Call`, `Binop` (pipes
   `|>` and `<|` and `++` are `Binop` nodes with the operator name), `Lambda`,
   `Let`, `Case`, `If`, `Record`, `Update`, `Access`, `List`, `Tuple` and
   literals. A bind line `p <- e` is `Call(Var(BindAndThen), [\p -> rest, e])`.
   Command: `sed -n 15,63p rust/crates/hir/src/hir.rs` and
   `sed -n 28,50p rust/crates/hir/src/ids.rs`.
3. Every expression and every local has its inferred type after the check:
   `db.body_types_of(module, def)` gives `BodyTypes::expr(e)` and
   `BodyTypes::local(l)`. `String.length q` is `Int`, and
   `Server.get :: String -> (Request -> Task Error Response) -> Route` has
   `Request` expanded to its record. Command:
   `grep -n 'pub fn expr\|pub fn local' rust/crates/ty/src/check.rs`, and
   the committed test `cd rust && cargo test -p project --test security_rules flows_through_helpers_lambdas_and_pipes`
   (a handler annotated `Handler`, a lambda handler, a partly applied
   handler `handle db`).
4. A parameter annotated `Handler` has only the inferred row type inside its
   own body (`{ body : String | r5 }`), not the full `Request` record. The
   full record shows at each reference of the def and on a lambda handler.
   The HIR body of a top-level definition does not keep its annotation
   (`finish_body` replaces the annotation body with the value body), so the
   annotation is read from the syntax with the resolver's `type_occs`.
   Command: `sed -n 2885,2897p rust/crates/hir/src/resolve.rs`, and the
   committed test `cargo test -p project --test security_rules suppression_needs_a_reason`
   (an unreferenced handler annotated `Handler`).
5. The HTTP request is a plain record: `type alias Request = { method, path,
   body, headers, params, query, cookies, remoteAddr, host }`. Handlers read it
   by field (`req.body`) and by accessor (`Server.param`, `queryParam`,
   `header`, `getCookie`, `body`, `formValue`, `uploads`, `headerValues`).
   `App.api` and `App.withRequest` use the same type. Command:
   `sed -n 99,110p sky-stdlib/Sky/Http/Server.sky` and
   `grep -n 'Request' sky-stdlib/Std/App.sky | head`.
6. Some prelude names resolve to `Res::Kernel { module, func }` (for example
   `Maybe.withDefault`), not to a `DefId`. Command: the committed test
   `cargo test -p project --test security_rules true_positives_and_negatives`
   (the `sky/open-redirect` case reads `Maybe.withDefault`).
7. The dangerous calls of the stdlib, with their argument positions:
   `Std.Db.exec`, `execRaw`, `query`, `queryDecode` (SQL text, argument 2)
   and `unsafeFindWhere` (the `WHERE` text, argument 3);
   `Sky.Core.Process.run` (command and arguments) and `Process.command`;
   the path argument of `Sky.Core.File` reads, writes, removes, copies and
   renames; `Sky.Http.Server.redirect`; `Std.Html.raw` and
   `Sky.Http.Server.html`; the URL of `Sky.Core.Http.get`, `post`,
   `defaultRequest` and `withUrl`; the message of `Std.Log`. Command:
   `grep -nE '^[a-z][A-Za-z0-9_]* *:' sky-stdlib/Std/Db.sky sky-stdlib/Sky/Core/Process.sky sky-stdlib/Sky/Core/File.sky sky-stdlib/Sky/Http/Server.sky sky-stdlib/Sky/Core/Http.sky sky-stdlib/Std/Log.sky`.
8. What is safe by construction, so no rule is needed: the parameter list of
   `Db.exec` and `Db.query` is bound, not spliced. `Std.Ui` escapes all text,
   and `Ui.html` takes a typed `Html msg` since v0.29.11. Decoders
   (`Json.Decode`, `Codec`, `Xml.Decode`) are typed, so there is no
   deserialisation of code. `Server.redirectLocal` refuses an off-site
   target. A `Secret` redacts itself in every print and log path. Command:
   `sed -n 100,145p sky-stdlib/Std/Db.sky`, `sed -n 1260,1275p sky-stdlib/Std/Ui.sky`,
   `sed -n 495,505p sky-stdlib/Sky/Http/Server.sky`.
9. The stdlib has sanitisers: `Path.safeJoin`, `File.resolveWithin`,
   `Path.base` (paths), `String.htmlEscape`, `Html.escapeHtml`,
   `Html.escapeAttr` (HTML). `Http.publicOnly` and `App.withPublicEgress`
   (also `Live.` and `Server.withPublicEgress`) refuse private addresses.
   Command: `grep -rnE '^(safeJoin|resolveWithin|base|htmlEscape|escapeHtml|escapeAttr|publicOnly|withPublicEgress) *:' sky-stdlib`.
10. A Go FFI call is `Res::Foreign { package, name }`. The Sky module name of a
    Go package is its path in title case (`os/exec` is `Os.Exec`). Command:
    `sed -n 40,70p docs/ffi/go-interop.md` and `sed -n 38,43p rust/crates/hir/src/ids.rs`.
11. Existing lints overlap in part and stay: `[E2021]` (a credential held as
    a `String`, `credential_lint.rs`) and the SQL-text lint in
    `lower/src/store_lint.rs` (SQL text that is not a constant). Neither has
    a source, a flow or SARIF. Command:
    `sed -n 30,40p rust/crates/lower/src/store_lint.rs`.
12. `--format json` is NDJSON with `schema`, `kind` and a last `summary`
    line (`json_out.rs`). `take_format` accepts only `text` and `json`, so
    `sarif` needs its own flag handling for `--security`. Command:
    `sed -n 60,85p rust/crates/sky/src/json_out.rs`.
13. `sky check` dispatches to `cmd_build_verb(&args[1..], true)`. Command:
    `grep -n '"check") =>' rust/crates/sky/src/main.rs`.
14. The sky crate already validates published JSON schemas in tests with the
    `boon` crate and vendored schemas in `tests/fixtures/schemas`
    (`SOURCES.txt` names each source). Command:
    `cat rust/crates/sky/tests/fixtures/schemas/SOURCES.txt`.
15. The PIV scan-suppression check matches `gitleaks:allow`,
    `osv-scanner: ignore`, `nosec`, `noqa: S…`, `semgrep: ignore` and
    `codeql[`. The new suppression comment must match none of them.
    Command: `grep -n SUPPRESS_RE` in the kit's `runner/pivkit/checks/suppression.py`.
16. GitHub code scanning reads `properties.security-severity` on a rule (a
    number as a string, 0.0 to 10.0) to rank security alerts, reads
    `partialFingerprints` to match an alert across runs, and limits an upload
    to 10 MB gzip, 25,000 results a run and 1,000 locations per result. Command:
    the GitHub documentation page "SARIF support for code scanning".

17. Every example and app of this repository loads and type-checks for the
    analysis, except `examples/13-skyshop`, which needs a fetched Sky
    package. Over the rest the analysis reports one finding, a true positive
    in `apps/relay` (`/api/fetch?url=…` fetches any URL, with private
    addresses allowed). Command:
    `cd rust && cargo test -p project --test security_corpus`.
18. The gitleaks allowlist names `(^|/)tests/security-fixtures/` for
    planted test data. A change to `.gitleaks.toml` is R2. Command:
    `sed -n 14,17p .gitleaks.toml`.

Open items: none.

## Design

1. Engine: `rust/crates/project/src/security/` loads and checks the program,
   finds sources (request records, page-sent message payloads, uploads,
   `Secret.reveal`), propagates taint with per-definition summaries to a fixed
   point, and checks sinks and sanitisers. Hard-coded secret scan. Suppression
   comments. Unit tests per rule.
2. CLI: `sky check --security [--format text|json|sarif] [--out <file>]
   [path]` in `rust/crates/sky/src/security.rs`. Renders text, NDJSON and
   SARIF 2.1.0 (rules with help, `security-severity`, CWE tags, precision,
   `partialFingerprints`, `codeFlows`, `automationDetails`). Exit codes: 0 no
   finding, 1 one or more findings, 2 a usage error or a program that does not
   type-check.
3. Tests: true-positive and true-negative fixture projects under
   `rust/crates/sky/tests/security-fixtures/` (`expected.txt` lists each
   finding as `file:line:col rule`), a SARIF schema test (vendored
   `sarif-schema-2.1.0.json`), an end-to-end test of the binary (text,
   json, sarif, exit codes, no Go on `PATH`, a non-ASCII line), a mutation
   test per rule, a catalogue test (every `String` function of the File,
   Process, Http, Db, Server and WebSocket modules is a sink or listed as
   safe with a reason), and the corpus noise test over `examples/` and
   `apps/`.
4. Docs: `docs/security/check-security.md` (rules, sources, sinks,
   sanitisers, suppression, limits, the GitHub Actions example job), and the
   synced pages listed under blast radius.

The rules:

| Rule id | CWE | security-severity | Level |
| ------- | --- | ----------------- | ----- |
| `sky/sql-injection` | 89 | 8.8 | error |
| `sky/command-injection` | 78 | 9.8 | error |
| `sky/path-traversal` | 22 | 7.5 | error |
| `sky/ssrf` | 918 | 9.1 | error |
| `sky/xss` | 79 | 6.1 | warning |
| `sky/open-redirect` | 601 | 6.1 | warning |
| `sky/ffi-untrusted-input` | 20 | 8.1 | error |
| `sky/secret-in-log` | 532 | 7.5 | error |
| `sky/hardcoded-secret` | 798 | 7.5 | error |

`sky/ffi-untrusted-input` covers untrusted data passed to a Go FFI function
of a dangerous Go package (`os`, `os/exec`, `syscall`, `database/sql`,
`html/template`, `text/template`, `net/http`, `plugin`, `unsafe`). Other Go
packages are not reported in this version, to keep the noise low.

Suppression: a comment `-- sky-security: ignore[<rule-id>] <reason>` on
the line of the finding or on the line above it. The reason is required. A
comment with no reason, an unknown rule id, or that hides nothing is listed
in the report and in the SARIF run's notifications.

`sky/hardcoded-secret` has two exact patterns: a non-empty literal given to
`Secret.fromString` (directly or through a top-level constant), and a
literal with the exact shape of an AWS access key id, a GitHub token, a
Slack token, a Stripe live key, a Google API key or a PEM private key. It
does not repeat `[E2021]`, which is about a credential typed `String`.

`sky/command-injection` reports tainted arguments only for a shell (`sh`,
`bash`, `cmd`, `powershell` and the others) or a tainted program name.

`--security` runs before the Go toolchain checks of `sky check`, so it needs
no Go on `PATH`.

### Trade-offs with cost

- `sky check --security` versus `sky audit --security`. The CLI rules say a
  gate belongs in `sky audit`. The owner named `sky check --security`, and the
  mode reads the source exactly as `sky check` does, without a Go build. It
  is a check of the source, like `[E2021]`. Chosen: `sky check --security`.
- Summary-based taint (each function summarised once, symbolic parameters)
  versus inlining every call. Summaries converge on recursion and cost one
  pass per definition per round. Chosen.
- The default rule for a call the catalogue does not name: the result
  carries the data of every argument (and of every function argument's
  result) when the result type can carry text. Exceptions: an effect's
  result, a Go FFI result, a sanitiser's result and a typed view (`Html`,
  `Element`, `Attribute`) are clean. Tested by the flow cases
  (`bind_lines_and_type_filter`, `local_redirects_and_typed_views_are_quiet`).
- Exit 1 on findings, no `--exit-zero` flag. The example job writes
  `sky check --security … || [ $? -eq 1 ]`, so findings still upload and a
  missing report (exit 2) fails the job. No new flag.
- Field-insensitive records, filtered by type. A record with one tainted
  field is tainted, but reading an `Int` field of it is clean. Cheaper than
  field-sensitive tracking, and the type filter removes most of the noise.
- The environment is not a source. It is set by the operator, as CodeQL's
  default "remote" source set also treats it. Reported flows stay
  attacker-controlled.
- A Live or Spa message is a source only when its constructor is given
  unapplied to a `Std.Ui` / `Std.Html` / `Std.Live` / `Std.App` call (the
  page supplies the payload: `Ui.onInput SetName`) or applied in a lambda
  there to the lambda's parameter. `Ui.onClick (Delete id)` is not a source:
  the server chose `id`.
- No unsafe-deserialisation rule: Sky decoders are typed (fact 8).

## Risks and rollback

### Consumers and blast radius

- Users of `sky check`. The new mode runs only with `--security`. Plain
  `sky check` is unchanged.
- The `project` crate gains a module. No other crate reads it.
- The CLI census (`xtask` coverage ledger, config-surface) may count the new
  flag. The gates run locally before the push.
- Docs: `docs/tooling/cli.md`, a new `docs/security/check-security.md`,
  `docs/security/README.md`, `docs/README.md`, `README.md`, `AGENTS.md`,
  `templates/AGENTS.md`, `templates/CLAUDE.md`.
- No `CHANGELOG.md` entry in this change. `piv validate` scans every link of
  a changed Markdown file, and it reads code spans in older entries of the
  changelog as broken links (eight errors, none in new text). The release
  that ships this writes the entry. The text for it is in the pull request.
- `xtask sky-fmt-check` reads the fixture `.sky` files, so they are
  formatted.

### Rollback

- A revert of the pull request removes the mode. Nothing stores state.
- Order: engine and rules with unit tests, then the CLI and renderers, then
  the fixture projects, the schema test and the end-to-end test, then docs.

### Pre-mortem

- Noise makes users turn it off. Defence: a flow is reported only from a
  typed source, through values whose type can carry text (a `String`, a
  record or a container of one), to a listed sink. A value of type `Int`,
  `Bool` or `Float` is clean, so `String.toInt` and `String.length` end a
  flow. Results of effects (`Db`, `File`, `Http`, `Process`) are clean.
- Missed flows give false comfort. Defence: the docs list what the analysis
  does not follow (function values passed to project functions, flows through
  the model of a TEA app between two messages, `Dict` keys versus values,
  dependency packages).
- SARIF that GitHub refuses. Defence: a schema test against the vendored
  SARIF 2.1.0 schema, fixed caps on results (5,000) and flow steps (100),
  URIs relative to the git root with `%SRCROOT%`, `columnKind`, a category
  per project folder, and a test of each property GitHub reads. No CI job
  uploads SARIF in this change: a workflow is R2, and an upload from this
  pull request would put fixture alerts on the owner's repository. The
  example job is documented. A real upload is the owner's first use (see
  Open decisions in the pull request).
- Fake keys in fixtures turn the gitleaks scan red. Defence: the `.sky`
  fixtures sit under `rust/crates/sky/tests/security-fixtures/`, which the
  allowlist covers, and hold no key-shaped literal. The Rust tests build
  key shapes at run time. `scripts/ci/supply-chain.sh gitleaks-diff` runs
  before the push.
- Alert churn when lines move. Defence: the fingerprint uses the rule, the
  file, the enclosing definition, the sink text and the source text, not
  line numbers.
- A suppression with no reason hides a real finding. Defence: a suppression
  needs a reason. One with no reason does not suppress, and the report says
  so.

## Tests

The tests are written with the code, each rule test first.

- Logic tests, `rust/crates/project/tests/security_rules.rs`: one true
  positive and one true negative per rule, driven from `RULES`; flow cases
  (helpers in other definitions, lambdas, pipes, bind lines, the type
  filter, the shell builder, `withPublicEgress`, a Live app's page input,
  local redirects and typed views); suppression comments; the mutation
  tests (each rule's catalogue entries removed: its finding goes and the
  others stay); the catalogue coverage test; a program that does not
  type-check.
- Unit tests in the modules: the secret shapes (`secrets.rs`), the
  suppression parser and comment finder (`suppress.rs`), the flags, the
  fingerprint, the result cap and URI escaping (`sky/src/security.rs`).
- The noise test, `rust/crates/project/tests/security_corpus.rs`: every
  example and app against the reviewed list.
- Behaviour tests through the CLI, `rust/crates/sky/tests/check_security_flow.rs`:
  the text, json and sarif modes on the two fixture projects, the SARIF
  schema, the expected lines and columns, the properties GitHub reads,
  stable fingerprints, exit codes 0, 1 and 2, and a run with no Go on
  `PATH`.

## Done criteria

1. Each rule of the catalogue has a true-positive and a true-negative case
   (`every_rule_has_cases` asserts it from `RULES`), and all pass. Command:
   `cd rust && cargo test -p project --test security_rules`.
2. The SARIF of the true-positive fixture validates against the SARIF 2.1.0
   schema. Command: `cd rust && cargo test -p sky --test check_security_flow sarif_validates`.
3. End to end: `sky check --security --format sarif` on the true-positive
   fixture exits 1 and writes one result per expected finding, each on the
   expected `.sky` line. On the true-negative fixture it exits 0 with no
   result. Command: `cd rust && cargo test -p sky --test check_security_flow`.
4. Breaking each rule makes a test fail. A committed test runs the analysis
   once per rule with that rule's catalogue entries removed, and asserts that
   the rule's true positive is gone while the other rules still fire.
   Command: `cd rust && cargo test -p project --test security_rules mutation`.
5. Noise: the findings over `examples/` and `apps/` equal the reviewed
   list (one). Command: `cd rust && cargo test -p project --test security_corpus`.
6. Limits: the SARIF log caps results at 5,000 and notes the rest, and two
   equal flows in one definition get different fingerprints. Command:
   `cd rust && cargo test -p sky --bin sky security::tests`.
7. `cargo fmt --check`, `cargo clippy` and the repository gates for the
   changed paths pass, and gitleaks finds nothing new. Command:
   `scripts/gates-for-change.sh` and `scripts/ci/supply-chain.sh gitleaks-diff origin/main`.
8. `python3 -I piv.pyz validate` passes on the branch. Command: that
   command, with `piv.pyz` from the `dist/v1` branch of the PIV kit.
9. Every CI check of the pull request is green. Command:
   `gh pr checks <n> -R anzellai/sky`.

## Progress log

- 2026-12-28: discovery and a spike over a small handler program
  (`debug_dump` of the elaborated HIR with types). Facts 3, 4 and 6 come
  from it. The spike is now the committed flow tests.
- 2026-12-28: design review round 1: CHANGES (1 blocker, 7 major, 8
  minor). Fixed: fixtures moved under `tests/security-fixtures/` and no
  key-shaped literal in a tracked file; the exit code and the example job;
  URIs from the git root, `columnKind`, a category per folder; the default
  rule stated; File, Process and WebSocket sinks added, with a catalogue
  test; the secret patterns stated; the corpus noise test and the cap test;
  facts 4 and 6 bound to committed tests; `--security` before the Go
  checks; an occurrence number in the fingerprint; criterion 1 driven from
  the catalogue; the pre-mortem text.
- 2026-12-28: design review round 2: APPROVE (0 blocker, 1 major, 5
  minor). Fixed: `every_rule_has_cases` now fails on an empty case with no
  named dedicated test; a new test removes each rule from the vulnerable
  fixture and asserts the other eight still fire (criterion 4 in full); the
  folder advice of the example job; suppression comments are found outside
  string literals. Kept on purpose: the fixture folder name matches the
  gitleaks fixture allowlist, because it is planted test data of the same
  kind, and the files hold no key-shaped literal (checked by gitleaks with
  the allowlist off before the push). `xtask sky-fmt-check` reads the
  fixture `.sky` files, and they are formatted. Fact 16 was read from
  GitHub's page "SARIF support for code scanning" on 2026-12-28.
- 2026-12-28: the base branch moved to PIV 1.2, so the plan now follows its
  template (Type, Goal, Facts, Design, Risks and rollback, Tests, Done
  criteria). The content is the one approved in round 2. It needs a new
  design review under 1.2.
- 2026-12-29: design review under PIV 1.2: APPROVE (0 blocker, 5 major, 9
  minor), recorded with `piv record design`. Fixed in code: a stdlib sink
  partly applied (a `let` name, or an argument of a stdlib function); script
  interpreters and program paths for `sky/command-injection`;
  `Io.writeStdout` / `Io.writeStderr` for `sky/secret-in-log` (and `Io` in
  the catalogue test); the corpus test names its consumer and says how to
  update it; the SARIF log keeps the most severe results first and no longer
  writes the local checkout path; `Path.base` is no longer a sanitiser. Docs:
  fingerprints after a rename, the suppression record in code scanning, the
  fork guard on the upload step. Kept and left to the owner: suppressed
  results stay out of the SARIF results (M3), and the gitleaks allowlist
  pattern (an R2 change).
