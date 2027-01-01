# `sky check --security`: the source security check

`sky check --security` reads the type-checked program of a project and
reports security faults in the `.sky` source. It writes text, NDJSON or
SARIF 2.1.0. GitHub code scanning reads the SARIF file, so each finding shows
as an alert on its `.sky` line.

```bash
sky check --security                                  # text, in a project
sky check --security --format json                    # NDJSON, as `sky check --format json`
sky check --security --format sarif --out sky.sarif   # SARIF 2.1.0
sky check --security apps/shop                        # a project in a folder
```

The check type-checks the program as `sky check` does. It runs no Go build,
so a CI job needs only the `sky` binary. A program that does not type-check
is refused.

Exit codes:

| Code | Meaning |
| ---- | ------- |
| 0 | No finding. |
| 1 | One or more findings. The report is complete. |
| 2 | A usage error, or a program that does not type-check. No report. |

## What it finds

The check follows untrusted data from where it enters the program to a call
that is dangerous with it. This is a taint analysis. It also finds secrets in
the source.

| Rule id | What | CWE | security-severity | Level |
| ------- | ---- | --- | ----------------- | ----- |
| [`sky/sql-injection`](#sky-sql-injection) | Untrusted data in SQL text | 89 | 8.8 | error |
| [`sky/command-injection`](#sky-command-injection) | Untrusted data in a command | 78 | 9.8 | error |
| [`sky/path-traversal`](#sky-path-traversal) | Untrusted data in a file path | 22 | 7.5 | error |
| [`sky/ssrf`](#sky-ssrf) | Untrusted URL in an outbound request | 918 | 9.1 | error |
| [`sky/xss`](#sky-xss) | Untrusted data in raw HTML | 79 | 6.1 | warning |
| [`sky/open-redirect`](#sky-open-redirect) | Untrusted redirect target | 601 | 6.1 | warning |
| [`sky/ffi-untrusted-input`](#sky-ffi-untrusted-input) | Untrusted data to a dangerous Go package | 20 | 8.1 | error |
| [`sky/secret-in-log`](#sky-secret-in-log) | A revealed secret is logged | 532 | 7.5 | error |
| [`sky/hardcoded-secret`](#sky-hardcoded-secret) | A secret is written in the source | 798 | 7.5 | error |

### Sources: where untrusted data enters

- **The HTTP request.** A parameter whose type is `Sky.Http.Server.Request`:
  a handler of `Server.get`, `Server.post`, `App.api` and the others, a
  lambda handler, `App.withRequest`, and any function annotated `Request`
  or `Handler`. Every field and accessor of it is untrusted: `req.body`,
  `Server.param`, `queryParam`, `header`, `getCookie`, `formValue`,
  `uploads` and the rest. The `path` of an upload is the server's own
  temporary file, so it is not untrusted.
- **A value the page sends.** In a Sky.Live or Sky.Spa app, the payload of a
  message the page fills in. That is a constructor of a message type of the
  page (the `msg` of an `Html msg`, an `Element msg` or an `Attribute msg`
  the program builds, or the `msg` of a `Cmd msg` or a `Sub msg`; any
  constructor of the project only when no such type is known and a view
  leaves `msg` open), given unapplied to a `Std.Ui`, `Std.Html`,
  `Std.Live` or `Std.App` call or to a view helper of the project
  (`Ui.onInput SetName`, `Ui.onSubmit SignIn`), or applied in a lambda there
  to the lambda's own parameter (`\s -> SetName s`). A message the server
  builds (`Ui.onClick (Delete id)`, the result of a task) is not a source.
  A stdlib constructor (`Just`, `Ok`, `Err`) is never one, wherever it is
  passed. A program with no page has no such values: a CLI, a `Task`
  program, and an app built for a terminal (`[app] target = "terminal:…"`).
- **The text of a secret.** The result of `Secret.reveal`. Only
  `sky/secret-in-log` reads it.

The environment is not a source. The operator sets it.

### How data moves

- Through `let`, `case`, `if`, records, lists, tuples, pipes (`|>`, `<|`),
  bind lines (`p <- e`), lambdas and local functions.
- **Part by part** for tuples and records. Each part of a tuple and each
  field of a record keeps its own taint, through a destructuring `let` or
  `case`, a record update, `Tuple.first` / `Tuple.second`, and the results
  and parameters of the project's functions. So `( sql, params ) = search
  q`, where only the parameter list holds `q`, does not taint `sql`, and
  logging `config.name` does not report the revealed `config.token` next to
  it. A list, a `Maybe` and a custom type keep one taint for all their
  values. Once a tuple or a record is kept as one taint (in a list, nested
  deeper than four levels, or more than eight parts of one parameter in
  one value), a field read of it does not pick a part of a parameter out of
  it again: the data stays in the value whole.
- Part by part through a `Task`, `Maybe`, `Result`, `List`, `Array`,
  `Dict`, `Set` or `Tuple` call only when each function given to it is a
  lambda or a project function that takes every argument the call gives
  it. A field accessor, a curried function or a function value
  (`Maybe.map .inner`, `List.foldl (\x -> \acc -> ...)`) can return any
  part of a record, so after one the parts are no longer kept apart. Any
  other stdlib call gives its function arguments, and returns, its data
  with no parts.
- Through a fold (`List.foldl`, `List.foldr`, `Dict.foldl`, `Array.foldl`,
  `Array.foldr`) with a lambda or a project function of the fold's arity:
  the element parameters get the collection's data and the last parameter
  gets the accumulator's. The result is the start value and what the
  function returns, so a mask folded over a list of secrets is clean.
- A function given to a stdlib call gets the data of the other arguments,
  except at a parameter of type `Request` when no other argument can hold
  a request: only the HTTP runtime makes one (`App.withRequest onRequest
  app` does not give the app's data to the request of `onRequest`). A
  partly applied stdlib function given as an argument gets the data of the
  call that runs it. No stdlib opaque value holds a request today; the check
  relies on that.
- Through a stdlib function partly applied or passed as a value: a `let`
  name or a top-level value bound to one (`run = Db.execRaw db`, then
  `run sql`; `readCsv = Csv.parseStreamFromFile`), or one given to a stdlib
  function (`List.map (Db.execRaw db) queries`, `Task.andThen File.readFile`).
- Through the project's own functions, in any module. Each function is
  summarised once: which parts of which parameters reach its result and
  which sinks. A call applies the summary to its own arguments, so a helper
  is analysed like inline code: a redirect to a literal local path stays
  local through `go to = Server.redirect to` (and through a helper of a
  helper), and the report shows each call as a step. The summaries are
  computed callees first, and a definition is analysed again only when a
  summary it uses grows, so the time grows close to linearly with the
  program.
- Through a stdlib call the check does not name: its result carries the data
  of its arguments. One exception: the text of a secret that `String.replace`
  removes (its first argument, a mask) is not in the result. Request or page
  data there still is: it chooses what is removed.

What stops a flow:

- **A type that cannot carry text.** A value of type `Int`, `Float`, `Bool`,
  `Char` or `()`, a custom type of the project whose constructors hold none
  of the types that carry text (`type Role = Viewer | Admin`), or a `Maybe`,
  `List`, `Result`, `Dict`, `Set` or `Task` of those, is clean. So
  `String.toInt`, `String.length`, a comparison and a lookup of a fixed role
  end a flow. A stdlib type that hides its data (`Secret`, `Decoder a`)
  still carries it.
- **A typed view.** An `Html msg`, an `Element msg` or an `Attribute msg`
  escapes every text it holds. Raw HTML enters a view only through
  `Html.raw`, which is a sink.
- **An effect.** The result of a stdlib call that returns a `Task`, a `Cmd`
  or a `Sub` (outside `Sky.Core.Task`) comes from the system, not from the
  input. So does the result of a Go FFI call.
- **A sanitiser:** `Path.safeJoin`, `File.resolveWithin`,
  `String.htmlEscape`, `Html.escapeHtml`, `Html.escapeAttr`.
- **A one-way digest, for a secret only:** `Crypto.sha256`, `sha512`, and
  the legacy `sha1`, `md5`, `legacySha1`, `legacyMd5`, and the key of
  `hmacSha256` and `hmacSha512`. A digest of a revealed secret in a log is
  not `sky/secret-in-log`. The message of an HMAC is not dropped: a MAC
  under a known key tests the message, so a revealed secret there is still
  reported. Request and page data stay untrusted through a
  digest. A slice (`String.left`), an encoding or an encryption of a secret
  is still the secret.

### The rules

<a id="sky-sql-injection"></a>
#### `sky/sql-injection`

Untrusted data reaches the SQL text of `Db.exec`, `Db.execRaw`, `Db.query`,
`Db.queryDecode`, or the `WHERE` text of `Db.unsafeFindWhere`. The parameter
lists of these calls are bound, not spliced, so a value there is safe.

Fix: keep the SQL text constant and put each value in the parameter list:
`Db.query db "SELECT * FROM users WHERE name = ?" [ name ]`. Choose a table
or column name from a fixed list with `case`.

<a id="sky-command-injection"></a>
#### `sky/command-injection`

Untrusted data names the program of `Process.run` or `Process.command`, or
reaches the arguments of a shell or a script interpreter (`sh`, `bash`,
`cmd`, `powershell`, `python3`, `node`, `perl`, `ruby`, `php` and the others,
by the base name of the program, through `Process.run` or
`Process.command … |> Process.withArgs`). An argument of a fixed program that
is not a shell or an interpreter is not reported. Nor is argv to a fixed
script: when the first argument of `sh`, `bash`, `python3`, `node`, `perl`,
`ruby`, `php`, `lua` or another shell is a literal or a constant that is not
a flag (`Process.run "node" [ "tools/convert.js", name ]`), the rest is data
for that script. A flag first (`-c`, `-e`) is code. `env`, `cmd`,
`powershell`, `pwsh`, `deno`, `bun` and `osascript` have no such exemption:
their first argument can be a program, a command or a subcommand.

Fix: use a fixed program, do not run a shell, and give each value as its own
argument.

<a id="sky-path-traversal"></a>
#### `sky/path-traversal`

Untrusted data reaches the path of a `Sky.Core.File` call: a read, a write,
an append, a remove, a copy, a rename, `mkdirAll`, `readDir`, `chmod`,
`stat` and the others, and of `Csv.parseStreamFromFile` and
`Config.loadFromFile`.

Fix: `File.resolveWithin root name |> Task.andThen File.readFile`, or
`Path.safeJoin root name`. `Path.base` is not enough: `Path.base ".."` is
`..`.

<a id="sky-ssrf"></a>
#### `sky/ssrf`

Untrusted data chooses where an outbound request goes:

- the URL of `Http.get`, `Http.post`, `Http.defaultRequest`, `Http.withUrl`,
  `WebSocket.defaultCfg` or `WebSocket.connect`;
- the `url` field of a record literal or a record update of an
  `HttpRequest` or a `WebSocketCfg` (`{ req | url = x }`), also in a helper
  whose record type is open (`setUrl u r = { r | url = u }`);
- the variable name of `Origin.fromEnv` / `Origin.fromEnvOr` (which
  variable gives the host).

It does not fire for the URL or the record when the same definition applies
`Http.publicOnly`, or when the program references `App.withPublicEgress`,
`Live.withPublicEgress` or `Server.withPublicEgress` (private addresses are
then refused for every request). It always fires for the variable name of
`Origin.fromEnv`: a public host in another variable is still the wrong
host. Metadata addresses are always refused by the runtime.

A request built with `Http.atOrigin origin segments` is not reported: the
host comes from the `Origin` (`Sky.Core.Http.Origin`, made only from a
variable or a string literal, `[E2023]`), and each path segment and query
value is encoded. The runtime refuses such a request when its URL leaves
the origin, when a path segment is `.`, `..` or empty, when it carries a
routing header (`l5d-dst-override`, `X-Forwarded-Host`, `Forwarded`) and
when a redirect goes to another origin.

Fix: build the request with `Http.atOrigin` from an `Origin` (config or
literal); for URLs that users supply, `Http.publicOnly`. `App.withOriginsOnly`
(strict mode, v0.35.8; also `Live.` and `Server.`) refuses every request not
built with `Http.atOrigin`, so a program that references it gets no
`sky/ssrf` finding for a plain URL (`App.withPublicEgress` clears it the same
way). `Origin.fromEnv` with a variable name from request data is still a
finding.

```elm
payments : Origin
payments =
    Origin.fromEnv "PAYMENTS_URL"

refund : String -> Task Error HttpResponse
refund paymentId =
    Http.atOrigin payments [ "v1", "payments", paymentId, "refunds" ]
        |> Http.withMethod "POST"
        |> Http.request
```

WebSocket has no origin form yet: for a WebSocket URL from data, choose the
host from a fixed list.

What the origin does not bound: a service mesh route or an API gateway can
route on any header or on the first path segment. The runtime refuses the
known routing headers (`l5d-dst-override`, `X-Envoy-Original-Dst-Host`,
`X-Forwarded-Host`, `Forwarded`, `Host` and others), but not a custom header
that a route matches (`x-tenant`). Do not match a mesh route on a header that
carries request data, and keep the leading segments of an `Http.atOrigin`
call to a gateway literal (`Http.atOrigin gateway [ "payments", "v1", id ]`).

<a id="sky-xss"></a>
#### `sky/xss`

Untrusted data reaches `Html.raw` or `Server.html`.

Fix: build the view with `Std.Ui` or `Std.Html` elements, which escape every
text. To build HTML text, escape each value with `String.htmlEscape`.

<a id="sky-open-redirect"></a>
#### `sky/open-redirect`

Untrusted data is the target of `Server.redirect`. A target that starts with
a literal path on this site (`"/notes?id=" ++ id`) is not reported.
This holds through the project's helpers: with `go to = Server.redirect
to`, the call `go ("/files/" ++ name)` is not reported, and `go next` with
request data is reported at the redirect in `go`.

Fix: `Server.redirectLocal`, which sends a target that is not a path on this
site to `/`.

<a id="sky-ffi-untrusted-input"></a>
#### `sky/ffi-untrusted-input`

Untrusted data is an argument of a Go FFI call (`sky add`) into a package
that runs commands, opens files, runs SQL, renders templates or makes HTTP
requests: `os`, `os/exec`, `syscall`, `database/sql`, `html/template`,
`text/template`, `net/http`, `plugin`, `unsafe`. Calls into other Go
packages are not reported. The checks of this page stop at the FFI boundary.

Fix: use the Sky stdlib for the job, or check the value against a fixed list
before the call.

<a id="sky-secret-in-log"></a>
#### `sky/secret-in-log`

The text of a secret (`Secret.reveal`) reaches a `Std.Log` call, or
`Io.writeStdout` / `Io.writeStderr` (the log of a container). A `Secret`
value itself prints as `<redacted>`, so logging it is safe.

Fix: log the `Secret` or a fact about it (its length, a key id). Call
`Secret.reveal` only where the secret is used.

<a id="sky-hardcoded-secret"></a>
#### `sky/hardcoded-secret`

Two exact patterns:

- a non-empty string literal made into a `Secret` with `Secret.fromString`,
  directly or through a top-level constant of the project;
- a literal with the shape of an AWS access key id, a GitHub token, a Slack
  token, a Stripe live key, a Google API key or a PEM private key.

The finding points at the literal and never prints it. `[E2021]` is a
different check: a credential held as a `String`.

Fix: read the secret at run time with `Secret.fromEnv "NAME"`, remove it from
the history of the repository, and rotate it.

### Safe by construction, so not checked

- Values in the parameter list of `Db.exec` and `Db.query` are bound.
  `Db.insertRow`, `Db.updateById` and the other row helpers check table and
  column names at run time.
- `Std.Ui` and `Std.Html` escape all text. `Ui.html` takes a typed
  `Html msg`, so it is not raw HTML.
- Decoders (`Json.Decode`, `Codec`, `Xml.Decode`) are typed. There is no
  deserialisation of code, so there is no deserialisation rule.
- Go's `net/http` refuses a line break in a header, so a header value is not
  a sink.
- `Http.atOrigin` and `Http.withQuery` encode each segment and query value,
  and the runtime keeps the request on its origin, so data there is not a
  sink.

## What it does not find

The first version is precise. It reports a flow only when it can see the
whole path. It does not follow:

- a function value that a project function receives and calls (a callback);
- data stored in the model of a Sky.Live or Sky.Spa app in one message and
  read in a later one;
- data stored in the database, a file or a cache and read back later
  (stored XSS);
- the code of a Sky package dependency, or the Go side of an FFI call;
- a stdlib function that reads a file it is given and is not in the list
  above (for example `Audit.verifyFile`);
- implicit flows (a branch on untrusted data that picks a constant);
- a URL in an attribute (`Attr.href`) with a `javascript:` scheme.
- a function inside a container value (`Maybe (a -> b)`, a list of
  functions) given to a container call: the parts of the data stay apart;
- a page whose message type is never concrete in the program, when the
  program has a `Cmd` or a `Sub` of another message type of the project.

For outbound requests, it does not follow:

- a project's own record alias with the shape of `HttpRequest`, built with
  its positional constructor: write requests with `Http.defaultRequest` or
  `Http.atOrigin`;
- a header value: a routing header (`l5d-dst-override`) from request data on
  a request that is not built with `Http.atOrigin` is not reported (the
  runtime refuses routing headers only on an `Http.atOrigin` request);
- a record constructor applied inside a decoder pipeline
  (`Decode.succeed Http.HttpRequest |> required "url" …`): decode the fields
  you need and build the request with `Http.atOrigin` or
  `Http.defaultRequest url |> Http.publicOnly`;
- `System.setenv` with request data before the first read of a computed
  `Origin.fromEnv` name (a literal name is read and kept at start-up).

A check of the input before a sink (`if isSafe name then … else …`) does not
clear a flow. Use a sanitiser, a `case` on fixed values, or a suppression
comment with the reason.

## Suppress one finding

Write a comment on the line of the finding, or on its own line above it:

```elm
fixed db req =
    -- sky-security: ignore[sky/sql-injection] the clause comes from a fixed list in Config
    Db.execRaw db ("DELETE FROM notes WHERE " ++ Config.clause req)
```

- Name each rule (comma separated). There is no "ignore all".
- The reason is required. A comment with no reason, with an unknown rule id,
  or that hides nothing does not count, and the report lists it.
- A hidden finding is counted (`1 suppressed`) and left out of the SARIF
  results. The SARIF run's `properties.suppressed` holds the count. So an
  alert closes in code scanning when a comment hides it: review each new
  suppression comment in the pull request, as you review the code.

## GitHub code scanning

The SARIF file follows SARIF 2.1.0 and GitHub's rules:

- URIs are relative to the root of the git checkout (`%SRCROOT%`), so a
  project in a folder of the repository resolves.
- Columns count UTF-16 code units (`columnKind`).
- Each rule has `security-severity`, `precision`, `problem.severity`, the
  tags `security` and `external/cwe/cwe-NNN`, and help text.
- Each result has the fingerprint `partialFingerprints["skySecurity/v1"]`. It
  hashes the rule, the file, the definition, the text of the sink and of the
  source, and an occurrence number. It has no line number, so an alert keeps
  its identity when lines move. A rename of the definition, or an equal flow
  added before it in the same definition, gives a new alert, and a
  dismissal in GitHub does not carry over to it.
- The category (`automationDetails.id`) is `sky-check-security/<project
  folder>/`, so two Sky projects in one repository do not replace each
  other's alerts.
- A log holds at most 5,000 results, the most severe first. A larger count
  is noted in the run.
  A flow holds at most 100 steps.

An example job, `.github/workflows/sky-security.yml`:

```yaml
name: sky-security
on:
  push:
    branches: [main]
  pull_request:
permissions: {}
jobs:
  sky-security:
    runs-on: ubuntu-latest
    permissions:
      contents: read
      security-events: write
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
      - name: Install Sky
        run: |
          curl -fsSL https://raw.githubusercontent.com/anzellai/sky/main/install.sh | sh -s -- --dir "$HOME/.local/bin"
          echo "$HOME/.local/bin" >> "$GITHUB_PATH"
      # Only for a project with `sky add` packages.
      - name: Fetch packages
        run: sky install
      # Exit 1 (findings) still uploads. Exit 2 (no report) fails the job.
      - name: Security check
        run: sky check --security --format sarif --out sky-security.sarif || [ $? -eq 1 ]
      # A pull request from a fork has a read-only token, so it cannot upload.
      - if: github.event_name == 'push' || github.event.pull_request.head.repo.full_name == github.repository
        uses: github/codeql-action/upload-sarif@536ab0cf61cdc964bbc218ac93b5274e7c297b2c # v4.39.7
        with:
          sarif_file: sky-security.sarif
```

Code scanning then shows each finding on its `.sky` line, and the pull
request check "Code scanning results" reports new alerts. For a project in a
folder, pass the folder and keep the report at the root:
`sky check --security <folder> --format sarif --out sky-security.sarif`. The
URIs stay relative to the repository root. Private repositories need GitHub
Advanced Security for code scanning.
