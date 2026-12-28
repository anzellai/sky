# Sky

**Elm's safety. Go's reach. One binary for the whole stack.**

[Website](https://sky-lang.org) · [Tour](https://anzellai.github.io/sky/learn/index.html) · [Docs](https://anzellai.github.io/sky/) · [API](https://anzellai.github.io/sky/reference.html) · [Examples](examples/) · [Changelog](CHANGELOG.md)

- **If it compiles, it works.** No nulls, no exceptions, exhaustive `case`, and every effect is a typed `Task`. `sky check` runs `go build` on the output, so a shape mismatch fails at check time, not in production.
- **One language, every shape.** The same `init / update / view` runs as a server-driven web app, a wasm client, a terminal UI, a CLI, or a desktop and mobile app. You pick with `--target`.
- **Secure by default.** Every web app ships a strict CSP, HSTS, cross-site and CSRF checks, body and stream limits, and a Sky.Spa build that fails until each server call says who may make it. A weaker setting is a builder in code, never an environment switch. [Security](docs/security/README.md)
- **Batteries, not dependencies.** Database, auth, durable workflows, AI agents, Excel and Word files, and any Go package through `sky add`. It all compiles to one binary.

## Install

You need [Go 1.27.5 or later, or Go 1.26.12 or later on the 1.26 line](https://go.dev/dl/) on your `PATH`, because Sky compiles to Go. Sky refuses an older Go, which has known security flaws in its HTTP server (GO-2026-6859, GO-2026-7051 and others).

```bash
curl -fsSL https://raw.githubusercontent.com/anzellai/sky/main/install.sh | sh
sky init hello && cd hello
sky run src/Main.sky
```

macOS and Linux. Windows through WSL. `sky upgrade` keeps it current and shows the migration notes for each release. The installer and `sky upgrade` check that the release was signed by Sky's release workflow before they install it ([how](docs/security/README.md#upgrades-and-installs-check-the-signature)).

**Showing Sky to your team?** [`examples/77-demo-expenses`](examples/77-demo-expenses) has a 15-minute talk, slides and a live demo script.

**Using an AI coding agent?** Every `sky init` project ships `AGENTS.md` and `CLAUDE.md`. Point your agent at them and ask for the app you want. `sky doc <Module>` gives it exact signatures, and `sky check --format json` gives it machine-readable errors.

## Where are you coming from?

| | Why Sky | Start here |
|---|---|---|
| **Elm or Haskell** | Elm syntax and The Elm Architecture, now on the server, in the terminal and on the desktop. Effects are typed Tasks, not ports. | [Coming from another language](docs/learn/18-coming-from-other-languages.md) |
| **Go** | Typed Go comes out. `sky add` turns any Go module into typed Sky bindings, with no glue code to write. A Go error, nil or panic arrives as an `Err`. | [Go interop](docs/ffi/go-interop.md) |
| **Node, Python or Java** | No `node_modules`, no virtualenv, no JVM. One binary to copy to a server. Errors are values, so a case you forgot fails the build, not a request. | [Your first web app](docs/learn/11-first-web-app.md) |
| **AI-assisted coding** | Strict types catch what the model gets wrong. The stdlib has providers, durable agents, a policy firewall, evals, training and serving. | [AI tooling](docs/learn/19-ai-tooling.md) · [Std.Ai](docs/ai/) |

## Show me

### A full-stack todo app with a database, in one file

No JavaScript, no ORM, no SQL. One `Codec` drives the table, the reads and the writes. `update` runs on the server, and the page updates over one SSE connection.

```elm
todos : Store Todo
todos =
    Store.fromCodec "todos" (Codec.auto { id = 0, title = "" })
        |> Store.serial "id"


addTodo : Db -> String -> Task Error (List Todo)
addTodo db title =
    Store.insert db todos { id = 0, title = title }
        |> Task.andThen (\_ -> Store.all db todos)


update : Db -> Msg -> Model -> ( Model, Cmd Msg )
update db msg model =
    case msg of

        Draft text ->
            ( { model | draft = text }, Cmd.none )

        Add ->
            ( { model | draft = "" }
            , Cmd.perform (addTodo db model.draft) Loaded
            )

        Loaded (Ok rows) ->
            ( { model | todos = rows, problem = "" }, Cmd.none )

        Loaded (Err e) ->
            ( { model | problem = errorToString e }, Cmd.none )
```

The whole program, with its view and `main`, is in [docs/showcase.md](docs/showcase.md). It runs on SQLite. Change one line and it runs on PostgreSQL.

### Any Go package, typed

```bash
sky add github.com/google/uuid
```

```elm
module Main exposing (main)

import Sky.Core.Prelude exposing (..)
import Sky.Core.Result as Result
import Std.Log exposing (println)
import Github.Com.Google.Uuid as Uuid


main =
    case Uuid.newString () of

        Ok uuid ->
            println ("Generated UUID: " ++ uuid)

        Err e ->
            println ("Failed to generate UUID: " ++ errorToString e)
```

This is [`examples/03-tea-external`](examples/03-tea-external). Sky reads the Go package and writes the bindings. A Go `(T, error)` becomes `Result Error T`, and a nil or a panic becomes an `Err`, never a crash. The Stripe SDK (about 76,000 symbols) builds this way in [`examples/13-skyshop`](examples/13-skyshop).

### A durable AI agent that the model cannot overrule

```elm
firewall : Policy.Action -> Policy.Decision
firewall act =
    Policy.requireApprovalAbove Policy.Low act


replyBody : Ctx -> Ticket -> Task Error String
replyBody ctx ticket =
    let
        draft <-
            Durable.step
                ctx
                chatCodec
                "draft"
                (Provider.chat
                    provider
                    [ Provider.system "Draft a short, kind reply."
                    , Provider.user ticket.text
                    ])
    in
        Durable.step ctx Codec.string "send" (send ticket draft.content)


send : Ticket -> String -> Task Error String
send ticket reply =
    Policy.gate
        firewall
        (Policy.action "email.send" ticket.customer Policy.Low)
        (deliver ticket reply)
        |> Task.map outcome
```

`draft <- …` is a bind line: the rest of the `let` block runs with the step's result, so an effect chain reads top to bottom with no nested lambdas ([syntax](docs/language/syntax.md#bind-lines)). The model only proposes an action. Your pure `firewall` decides, and an action above `Low` risk waits for a human. Each `Durable.step` is journalled, so a crash resumes the run and never pays for the same model call twice. The whole program is in [docs/showcase.md](docs/showcase.md), and a full Slack bot is [`examples/66-slack-agent`](examples/66-slack-agent).

### One source, many targets

```bash
sky build src/Main.sky                          # web app, server-driven (Sky.Live)
sky build --target web:app src/Main.sky         # client-side wasm (Sky.Spa)
sky build --target terminal:tui src/Main.sky    # full-screen terminal UI
sky build --target desktop src/Main.sky         # native desktop window (macOS)
sky build --target mobile:ios src/Main.sky      # iOS app (needs Xcode)
```

The same `view : Model -> Element Msg` paints to the DOM, to terminal cells and to a native web view.

## What you get

- **Safety.** Hindley-Milner inference, exhaustive pattern matching, `Result` and `Maybe` instead of null, and typed `Secret` values that redact themselves in every log.
- **App shapes.** One `Std.App` entry point for a server-driven web UI, a wasm client for web, desktop, iOS and Android (with no server at all when the client is bundled inside the app, `App.withBundledClient`), a terminal UI (it learns the terminal size from `Sub.terminalSize`) and a CLI. `Sky.Http.Server` for HTTP and JSON APIs. `Std.Session` keeps server-only data for each session out of the browser. [Std.App](docs/skyapp/overview.md) · [Session state](docs/skyspa/session-state.md)
- **UI updates.** SPA updates reuse unchanged immutable data. Typed navigation commands scroll after rendering, including server answers. `Sub.viewport`, `Sub.onBreakpoint` and `Sub.onQuery` give a view the viewport width, its breakpoint and the URL query. [Post-render scrolling](docs/skyapp/overview.md)
- **Data.** `Std.Db` on SQLite or PostgreSQL with the same code, one `Std.Codec` for JSON, XML and tables, and file-based migrations. `sky build --embed` puts PostgreSQL inside your binary, and an app plus its database fits in 1 GB. [Std.Db](docs/skydb/overview.md) · [Sizing](docs/perf/sizing.md)
- **Files and documents.** `Std.Office.Xlsx` and `Std.Office.Docx` read and write Excel and Word files. `Std.Xml` and `Std.Zip` read hostile input safely. `Std.Image` and `Std.Image.Canvas` resize, re-encode and draw images on the server. [Stdlib](docs/stdlib.md)
- **Auth, audit, money and crypto.** `Std.Auth` (Argon2id, strict JWT, sign-in limits, roles, TOTP and passkey second factors), `Std.Audit` (a hash-chained audit trail that never drops an event), `Std.Money` on exact decimals, and XChaCha20, Ed25519, X25519, the post-quantum hybrid X-Wing KEM and Noise sessions for encryption and signatures.
- **Languages.** `Std.I18n` and `Std.I18n.Format`: locales, CLDR plural rules, MessageFormat 2.0 messages in JSON catalogues that `sky check` validates, and CLDR number, money, date, list and relative-time formatting. The binary carries the data of the locales you list only. `App.withDocument` sets the page `lang` and `dir` on `<html>`. `Std.Time` has the full IANA zone database, with explicit handling of clock changes. [Internationalisation](docs/i18n.md)
- **Durable workflows.** `Std.Durable` runs multi-step processes that survive a restart. [Design](docs/design/durable-execution.md)
- **AI.** `Std.Ai`: swappable providers (OpenAI, any compatible endpoint, or a managed local model), durable agents, a policy firewall, cost tracing in `Std.Money`, datasets, evals, a model registry, LoRA training, GPU serving and on-device models. [Guides](docs/ai/)
- **Tooling.** `sky fmt`, `sky audit` (known vulnerabilities in your app's Go, also a `sky verify` step; `--vex` writes VEX statements, `--licences` checks licences against a policy, `--posture` checks the production security settings, and `sky doc --evidence posture` writes that report as a file; [audit guide](docs/tooling/audit.md)), `sky check --security` (a source security check: flows of request data to SQL, commands, files, URLs and raw HTML, and secrets in the source, as SARIF for GitHub code scanning; [guide](docs/security/check-security.md)), `sky test` (with function and `case`-arm coverage: `sky test --coverage`, `sky coverage report`), `sky fuzz`, `sky watch`, an LSP, `sky doc` for the live API, an OpenAPI spec from your source with `sky doc --api openapi`, and an SBOM of your build with `sky doc --evidence sbom` (CycloneDX or SPDX). [CLI](docs/tooling/cli.md)
- **Operations.** Structured logs, Prometheus metrics, health checks, OpenTelemetry and a built-in console at `/_sky/console` (OpenID Connect, or a token with an optional TOTP second factor, read-only and operator roles, an audit event for every action). The connection URL decides TLS to PostgreSQL and Redis, and in production a remote connection that is not verified TLS shows in the start-up report ([migration note](docs/migration/v0.34.md)). `Std.Admission` bounds the requests a server runs at once and answers a burst with 503 and `Retry-After`. [Observability](docs/observability.md)

## Real examples

There are 75 projects in [`examples/`](examples/). Start with these:

| Example | What it shows |
|---|---|
| [`77-demo-expenses`](examples/77-demo-expenses) | A 10-minute demo: a full-stack app with live updates, exact money and a JSON API |
| [`19-skyforum`](examples/19-skyforum) | A multi-module forum on Sky.Live |
| [`13-skyshop`](examples/13-skyshop) | A shop with Stripe and Firebase through `sky add` |
| [`60-spa-todos`](examples/60-spa-todos) | One app on web, desktop, iOS and Android |
| [`26-ui-showcase`](examples/26-ui-showcase) | Every `Std.Ui` element |
| [`78-i18n-booking`](examples/78-i18n-booking) | One page in English, Chinese, Arabic and a pseudo-locale, with checked catalogues |
| [`23-tui-todo`](examples/23-tui-todo) | A terminal todo app |
| [`65-metadata-service`](examples/65-metadata-service) | A stateless JSON API |
| [`66-slack-agent`](examples/66-slack-agent) | A durable Slack bot behind a policy firewall |
| [`72-ai-support-desk`](examples/72-ai-support-desk) | A support desk with the full AI lifecycle |

## Status

> **Status: v0.35.x, pre-1.0.** A minor version can include breaking changes.
> Each one is listed in the [CHANGELOG](CHANGELOG.md) with a migration guide
> under [`docs/migration/`](docs/migration/), and `sky upgrade` shows it. A
> patch release never carries a breaking change. See
> [VERSIONING.md](VERSIONING.md), the
> [stability and semver policy](docs/policy/stability.md) (stable and
> experimental modules) and the [known limitations](docs/KNOWN_LIMITATIONS.md).

The compiler is a single Rust binary that embeds the Go runtime, the stdlib and the Sky Console. The earlier compilers are in [docs/history/legacy-compilers.md](docs/history/legacy-compilers.md).

## Learn more

- [Learn Sky](https://anzellai.github.io/sky/learn/index.html): from your first app to a deployed web app.
- [Guides](https://anzellai.github.io/sky/guide/index.html) and the [API reference](https://anzellai.github.io/sky/reference.html). Offline: `sky doc --serve`.
- [Deploying](docs/learn/17-deploying.md): Docker, VMs, embedded PostgreSQL and the production settings.

## Contributing

Issues and pull requests are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md) and the [compiler architecture](docs/rust-rewrite/). To build from source: `cd rust && cargo build --release -p sky`.

## Licence

[Apache 2.0](LICENSE). © 2025 to 2026 Anzel Lai. See [NOTICE.md](NOTICE.md) for prior-art attribution. Releases up to v0.10.0 remain available under their original MIT terms.
