# `sky.toml` — project manifest reference

> **Status**: the Rust compiler (`rust/`, `cargo build --release -p sky`)
> is the Sky compiler (the earlier compilers were removed in v0.29.0).
> Verified by the example sweep + compiler test
> suite (`cargo test` + xtask gates). See
> [`history/compiler/versions.md`](history/compiler/versions.md) for the changelog.


Every Sky project has a `sky.toml` at its root. It declares
metadata, build settings, dependencies, and runtime defaults.
Created automatically by `sky init`; hand-edited as the project
grows.

The format is TOML — sections in `[brackets]`, key-value pairs
underneath, comments with `#`. Section order does not matter.

## Minimal example

```toml
[project]
name    = "my-app"
version = "0.1.0"
```

That's enough — every other field has a sensible default.

## All sections at a glance

| Section              | Purpose                                              |
|----------------------|------------------------------------------------------|
| `[project]`          | Name, version, entry file, output binary name        |
| `[go.dependencies]`  | Go packages to auto-bind via `sky add`               |
| `[dependencies]`     | Sky-source dependencies (other Sky projects)         |
| `[live]`             | Sky.Live runtime config (port, sessions, …)          |
| `[database]`         | Std.Db default connection (the DSN selects the driver) |
| `[jobs]`             | Std.Jobs queue backend (v0.19.14+)                   |
| `[log]`              | Std.Log default format and level                     |
| `[env]`              | Env-var namespace prefix (v0.11.5+)                  |
| `[security]`         | No honoured key since v0.33.0 (CSRF is code only)   |
| `[app]`              | Persisted build `target` for a `Std.App` entry (build-time, not runtime) |
| `[i18n]`             | `Std.I18n` locales, default locale and catalogue folder (build-time, v0.31+) |
| `[tool.<name>]`      | Another tool's own settings. Sky never reads it and never warns (v0.27.2+) |

> **Cross-platform packaging (app name, bundle id, icon) is NOT in `sky.toml`.**
> It lives in code, as an optional `bundle` binding built with `Std.Bundle`'s
> `withX` API, so `sky.toml` stays lean — see [`## Packaging identity`](#packaging-identity--stdbundle-v021) below.

> **There is no `[auth]` section.** `Std.Auth` is a library, not a framework
> layer — it takes the JWT secret and TTL as Sky arguments — so there is nothing
> to seed. The block was parsed, seeded and read by nothing for four minor
> versions; it was deleted, and a residual `[auth]` key now raises the standard
> inert-key build warning. See [Std.Auth configuration](#stdauth-configuration-no-auth-section).

Every key seeded into the runtime is **only applied when the
corresponding env var is unset**. So shell env / `.env` always wins
over `sky.toml`. Production deployments override config without
editing files.

> **Security settings are the exception (v0.33.0).** For a limit or a security
> control, the builder in code comes first. An environment variable may only
> lower a limit or turn a security control on. Only code can weaken one. There
> are no `sky.toml` keys for these. See
> [Security settings: code first](#security-settings-code-first-v0330).

### Tool sections — `[tool.<name>]` *(v0.27.2+)*

A tool that keeps its settings in the project's `sky.toml` (a code
generator, a linter, a deploy script) puts them under `[tool.<name>]`.
Sky never reads a `[tool.*]` section, its sub-tables (`[tool.sqlgen.queries]`)
or arrays of tables (`[[tool.lint.rules]]`), and never warns about them:

```toml
[tool.sqlgen]
schema = "db/schema.sql"
out = "src/Db"
```

Any other section Sky does not read gets ONE build warning (not one per
key). A near miss of a Sky section names the section it meant
(`[liv]` → "Did you mean `[live]`?"). Any other unknown section is told to
move under `[tool.<name>]`. An unknown key in a section Sky does read
(`[live] prot`) still warns per key, with the accepted keys.

---

## `[project]`

Project metadata. Top-level keys are also accepted (no
`[project]` header required) for compatibility with older
manifests.

```toml
[project]
name    = "my-app"        # used in error messages and the binary
version = "0.1.0"         # informational only
entry   = "src/Main.sky"  # default source file passed to sky build
root    = "src"           # source root for module resolution
bin     = "app"           # output binary name → sky-out/app
```

| Key       | Type   | Default          | Meaning                                |
|-----------|--------|------------------|----------------------------------------|
| `name`    | string | `"sky-project"`  | Project name (informational)           |
| `version` | string | `"0.1.0"`        | Semver (informational)                 |
| `entry`   | string | `"src/Main.sky"` | Default file for `sky build` / `run`   |
| `root`    | string | `"src"`          | Source-root prefix for module imports  |
| `bin`     | string | `"app"`          | Output binary name in `sky-out/`       |

`bin` and `root` are single names, not paths. A value with `/`, `\` or `..`
(e.g. `bin = "dist/fence"`) fails `sky check` and `sky build` with an error
naming the key *(v0.27.2+; it used to be replaced by the default without a
word)*. To put the binary in another directory, keep `bin` a name and pass
`sky build --out <dir>`: `bin = "fence"` with `--out dist` writes `dist/fence`.

---

## `[app]`

The persisted build **target** for a `Std.App` entry — the backend a bare
`sky build` / `sky run` / `sky check` picks when no `--target` is on the command
line. It exists mainly for the terminal String-view shapes (`App.cli` /
`App.tui`): their `view : model -> String` cannot render on `web`, so the `web`
default would fail — pinning `terminal:cli` / `terminal:tui` here lets a bare
build target the terminal instead.

```toml
[app]
target = "terminal:cli"   # or terminal:tui · desktop · web:app · mobile:ios · …
```

| Key      | Type   | Default | Meaning                                             |
|----------|--------|---------|-----------------------------------------------------|
| `target` | string | `web`   | Default `--target family[:variant]` for this entry  |

This is a **build-time** marker (like `[spa]`), not runtime config — it is read
by the CLI when resolving the target, never by the running app. An explicit
`--target` on the command line always overrides it, and it only applies to a
dispatched `Std.App` entry (one that imports `Std.App` and runs `App.run`).

---

## `[i18n]` *(v0.31+)*

The locales of a `Std.I18n` app and the folder of its message catalogues.

```toml
[i18n]
locales = ["en-GB", "zh-Hans", "ar"]
default = "en-GB"
catalogues = "i18n"
```

| Key          | Type             | Default  | Meaning |
|--------------|------------------|----------|---------|
| `locales`    | array of strings | required | The app's locales, as canonical BCP 47 tags. `en-XA` adds the pseudo-locale. |
| `default`    | string           | required | The locale every lookup chain ends in. It must be in `locales`. |
| `catalogues` | string           | `"i18n"` | The folder that holds one folder per locale of `*.json` catalogues, relative to the project. |

This is **build-time** config, not runtime config. `sky check` and `sky build`
read it, check every catalogue (errors E5001 to E5008,
[errors/i18n-catalogues.md](errors/i18n-catalogues.md)), embed the catalogues
in the binary and the Sky.Spa wasm, and compile in the CLDR data of the
listed locales and their CLDR parents only. No environment variable changes
it. An unknown key in the section is error E5001. Without the section, a
program that uses `Std.I18n` has the locale `en` only and no catalogue. See
[i18n.md](i18n.md).

---

## `[go.dependencies]`

Go modules to auto-bind into Sky. Each entry maps the Go module
path to a version pin (or `"latest"`). `sky add` writes here for
you; `sky install` regenerates bindings to match.

```toml
[go.dependencies]
"github.com/google/uuid"        = "v1.6.0"
"github.com/joho/godotenv"      = "v1.5.1"
"github.com/stripe/stripe-go/v76" = "v76.20.0"
```

Generated bindings land under `.skycache/ffi/` (Sky-side `.skyi`
files) and `.skycache/go/` (Go wrappers). Don't commit those —
they're reproducible from `sky.toml` + the imported source.

Use `sky remove <pkg>` to drop a dependency cleanly. See
[ffi/go-interop.md](ffi/go-interop.md) for the FFI model.

A **local** Go module is an inline table with a `path` instead of a version.
`sky add ../greet` writes it:

```toml
["go.dependencies"]
"example.com/greet" = { path = "../greet" }
```

The key is the module path its `go.mod` declares. A relative `path` is relative
to the project root (the directory holding this `sky.toml`), never the working
directory. Every build adds `require` + `replace` for it to the generated
`go.mod`. See [`sky add ./dir`](tooling/cli.md#sky-add---go--sky-pkgversion).

---

## `[dependencies]`

Sky-source dependencies — other Sky projects you want to import.
Path or git URL → version. Resolved into `.skydeps/` on
`sky install`.

```toml
[dependencies]
"github.com/anzellai/sky-stripe" = "v0.2.1"
```

A **local** Sky package takes a `path` instead of a version (`sky add
./libs/widgets` writes it). It is loaded from its source root on every build;
nothing is copied into `.skydeps/`:

```toml
[dependencies]
"widgets" = { path = "./libs/widgets" }
```

Less commonly used than Go deps; most reusable code in the
ecosystem ships as Go modules so existing `go.mod` projects can
consume them too.

---

## `[live]`

Sky.Live (server-driven UI) runtime config. Every key seeds an
env-var default at startup, namespaced by `[env] prefix`
(default `SKY_`). These seeds sit BELOW an explicit builder call in code
(`App.withConfig` on a `Std.App` entry, or the low-level `Live.withX`),
which in turn sits below the operator's
environment (shell or `.env`) — see [Precedence](#precedence).
See the [Sky.Live overview](skylive/overview.md) for the full
picture.

```toml
[live]
port         = 8000              # HTTP listener port
store        = "sqlite"          # session store: memory / sqlite / redis / postgres
storePath    = "./sessions.db"   # file path or connection URL
ttl          = 1800              # session TTL in seconds (30 min)
static       = "public"          # static asset directory served at /static
maxBodyBytes = 5242880           # cap for /_sky/event POST body (5 MiB)
```

| Key            | Env var                       | Default     | Meaning                                                    |
|----------------|-------------------------------|-------------|------------------------------------------------------------|
| `port`         | `<PREFIX>_LIVE_PORT`          | `8000`      | HTTP listener port                                         |
| `store`        | `<PREFIX>_LIVE_STORE`         | `memory`    | `memory` / `sqlite` / `redis` / `postgres`   |
| `storePath`    | `<PREFIX>_LIVE_STORE_PATH`    | (empty)     | sqlite file path, or `host:port` / `redis://…` / `postgres://…` URL |
| `ttl`          | `<PREFIX>_LIVE_TTL` (may only shorten) | `1800`      | Session TTL in seconds. `Live.withTtl` or the `WebConfig` `ttl` field sets it in code |
| `static`       | `<PREFIX>_LIVE_STATIC_DIR`    | (empty)     | Static asset directory served at `/static`                 |
| `maxBodyBytes` | `<PREFIX>_LIVE_MAX_BODY_BYTES` (may only lower) | `5242880`   | Max `/_sky/event` POST body. Legacy key: prefer `Live.withMaxBodyBytes` |

Postgres falls back to `DATABASE_URL` and Redis to `REDIS_URL`
when `storePath` is unset (Redis defaults further to
`localhost:6379`).

Connection-status banner config is env-only (not in sky.toml):
`<PREFIX>_LIVE_BANNER` (default `on`), `<PREFIX>_LIVE_RETRY_BASE_MS`
(default `500`), `<PREFIX>_LIVE_RETRY_MAX_MS` (default `16000`),
`<PREFIX>_LIVE_RETRY_MAX_ATTEMPTS` (default `10`),
`<PREFIX>_LIVE_QUEUE_MAX` (default `50`).

**Admission limits.** The code sets them with `App.withAdmission` /
`Admission.install` (`Std.Admission`): the requests that run at the same
time, for the Sky.Spa `/_rpc/<Msg>` calls (`Rpc`) and the `App.api` /
`Server.api` routes (`Api`). A request over the limit gets `503` with
`Retry-After` at once, before its body is read. The operator's
`<PREFIX>_ADMISSION_RPC_LIMIT` and `<PREFIX>_ADMISSION_API_LIMIT` may only
lower the code's limit, or set one where the code sets none (v0.33.0): `0`,
`off`, a value above the code's limit and a value that is not a whole number
are ignored and logged once.

**Request body limits (v0.33.0).** Each route kind has its own limit, set in
code: `App.withMaxBody` / `Server.withMaxBody` (1 MiB by default for
`App.api` and `Server` routes, 3,000,000 bytes for a Sky.Spa RPC),
`App.withMaxUpload` / `Server.withMaxUpload` (25 MiB for a Sky.Spa upload
Msg), and `Live.withMaxBodyBytes` for `/_sky/event` (5 MiB). The operator's
`<PREFIX>_MAX_BODY_BYTES`, `<PREFIX>_MAX_UPLOAD_BYTES` and
`<PREFIX>_LIVE_MAX_BODY_BYTES` may only lower them. A larger body gets `413`
naming the route and the builder. The `[live] maxBodyBytes` key above is a
legacy key: it still seeds the event limit, but write `Live.withMaxBodyBytes`
in code instead, and note that `<PREFIX>_LIVE_MAX_BODY_BYTES` can no longer
raise it.

**Recursion limit (v0.33.0).** A recursion may use min(448 MiB, GOMEMLIMIT /
4) of stack (112 MiB on wasm); past that it is the classified `RecursionLimit` (a 500 in a
server, exit 1 in a CLI), not a fatal Go stack overflow.
`App.withRecursionLimit n` raises the budget in code (n levels of 792 bytes,
up to 448 MiB). The operator's `<PREFIX>_RECURSION_LIMIT` may only lower the
depth limit: a higher value, `0` and a value
that is not a whole number are ignored and logged once
(`docs/KNOWN_LIMITATIONS.md` #11).

**Server timeouts (v0.33.0).** The code sets them:
`App.withServerTimeouts { readHeader = 10000, read = 30000, write = 600000, idle = 120000 }`
(milliseconds, each 1000 or more; `Live.withServerTimeouts` and
`Server.withServerTimeouts` are the same setting). The defaults are 10 s,
30 s, 30 s and 120 s. `Server.listen` (and a `web:app` backend) uses all four;
the Sky.Live listener (`web`, `tablet`, `desktop`, with its `App.api` routes)
uses the header and idle timeouts, and has no read or write timeout because
its event stream stays open as long as the page. `SKY_HTTP_READ_HEADER_TIMEOUT`,
`SKY_HTTP_READ_TIMEOUT`, `SKY_HTTP_WRITE_TIMEOUT` and `SKY_HTTP_IDLE_TIMEOUT`
(Go durations) may only shorten the code-or-default value: a longer value is
refused (logged once, the value kept). `0`, a negative value and a value that
does not parse are refused the same way, and a value under 1 s is raised to
1 s. A request body must also arrive at 8 KiB/s on
average after a 10 s grace, else `408`.

**Cross-instance pub/sub broker.** `<PREFIX>_LIVE_BROKER_URL` (unset →
in-process) points `Cmd.publish` at a shared **Redis** broker so a publish on
replica A reaches subscribers on replica B — required for multi-replica
`Cmd.publish` / cross-device fan-out. The broker is app-scoped, not
store-scoped, so it works even with a non-Redis session store (e.g. Postgres
sessions + Redis pub/sub). Set it in code with the builder
`Sky.Config.withLiveBroker "redis://host:6379"` (operator env still wins); for
the Sky.Spa auto-split backend, bake it with `sky spa-split --broker <url>`
(env still overrides). `<PREFIX>_LIVE_BROKER=inprocess` forces the local
registry back for a single-instance Redis deploy.

**Session transport.** The session transport is `cookie` (the default: the
`sky_sid` cookie) or `header` (the session token travels in the
`X-Sky-Session` header, for hosts that cannot keep cookies; see
[Sessions without cookies](skylive/architecture.md#sessions-without-cookies-the-header-transport)).
It is set in code only, with `App.withSessionTransport HeaderToken` or
`Live.withSessionTransport "header"`. Since v0.33.0 the operator variable
`<PREFIX>_LIVE_SESSION_TRANSPORT` is ignored, and a set value is logged once.
An unknown value keeps cookies and prints a warning. A server with `Server.rpc`
routes (a Sky.Spa backend) refuses to start with `header` set, because those
routes authenticate with the session cookie.

---

## Std.Auth configuration (no `[auth]` section)

**`[auth]` is not a sky.toml section.** `Std.Auth` is a library, not a framework
layer: `signToken secret claims expirySeconds` takes the secret + TTL as
**arguments**, and the session cookie is set by your handler
(`Server.withCookie name value attrs resp`, or `Server.addCookie`). There is nothing for the runtime to reconfigure, so there
is nothing to seed. The block (`driver` / `cookieName` / `tokenTtl`) was parsed,
seeded into `SKY_AUTH_*` env vars and read by nothing for four minor versions;
it was **deleted**. A residual `[auth]` key now falls through to the standard
inert-key build warning — it does nothing.

Configure `Std.Auth` from your code, reading whatever environment variables you
choose at the call site:

```elm
secret = Secret.fromEnv "SKY_AUTH_TOKEN_SECRET"   -- opaque Secret; redacts in logs
ttl    = System.getenvOr "SKY_AUTH_TOKEN_TTL" "86400" |> String.toInt |> Result.withDefault 86400
cookie = System.getenvOr "SKY_AUTH_COOKIE" "sky_auth"

token  = Auth.signToken secret claims ttl
```

These `SKY_AUTH_*` reads are a **convention in your own code**, not runtime
settings — nothing in `runtime-go/` reads them (the one exception is
`<PREFIX>_AUTH_LOGIN_MAX_ATTEMPTS`, below), and the compiler no longer seeds
any of them from `sky.toml`. Set them in the environment (shell, `.env`, secret
manager). Because your code reads them with `System.getenv` / `System.getenvOr`,
the name is passed through **raw** — `[env] prefix` does not rewrite it (see
[`[env]`](#env-v0115)); choose whatever variable names you like.

> **The signing secret is never a config file value.** `SKY_AUTH_TOKEN_SECRET`
> lives in the environment (shell, `.env`, secret manager), never in a committed
> file. It must be at least 32 bytes: `Auth.signToken` and `verifyToken` take it
> as an argument and refuse a shorter one. No runtime check reads the name.
> `sky init` writes it into the generated `.env`, and `sky doctor` checks its
> length in a project that imports `Std.Auth`. Nothing reads `SKY_AUTH_SECRET`
> (prefixed or not).

**What `Std.Auth` does with no configuration (v0.33.0).** All of it is set in
code. See [Std.Auth](skyauth/overview.md) for the details. Since v0.33.0 every
credential argument (a password, a token to verify, a signing key) is a
`Secret`. Read one from the environment with `Secret.fromEnv "NAME"`.

- `Auth.hashPassword` writes Argon2id (RFC 9106: `m=19456` KiB, `t=2`, `p=1`,
  a PHC string). `Auth.hashPasswordWith` can only raise the parameters.
  `verifyPassword` and `login` still accept a bcrypt hash, and `login`
  replaces it with an Argon2id hash on the next successful sign-in.
  `Auth.hashPasswordCost` (bcrypt) refuses a cost below 10 outside test mode.
- `Auth.verifyToken` and `Auth.verifyTokenWith` accept only HS256, require
  `exp`, and allow 30 s of clock skew. `verifyTokenWith` also checks `aud`
  and `iss`. `Jwt.hs256` refuses a secret under 32 bytes, `Jwt.rs256` /
  `Jwt.rs256Verify` an RSA key under 2048 bits. `Jwt.eddsa` signs with
  Ed25519.
- `Auth.loginWith (Auth.loginOptions |> Auth.fromClient (Server.clientIp req)
  |> Auth.withAttemptLimit n windowSeconds)` allows `n` failed sign-ins per
  (email, address) pair, `20 × n` per address and `10 × n` per email, in the
  window. The defaults are 5 in 15 minutes. Plain `Auth.login` applies only
  the per-email limit (50 by default).
  `<PREFIX>_AUTH_LOGIN_MAX_ATTEMPTS` may only lower the default `n`, and is
  not read when the code calls `withAttemptLimit`. It follows the `[env]`
  prefix.

Any key in a runtime config section that Sky does not read produces a build
warning naming the accepted keys — including any leftover `[auth]` key from an
older project.

---

## Std.Ai configuration (no `[ai]` section)

**AI settings are not sky.toml keys.** A model slot's settings are `withX`
builders on `Std.Ai.Endpoint` / `Std.Ai.Local` in code, and each falls back to
`<PREFIX>_AI_<SLOT>_<KEY>` from the environment, with the precedence every
runtime setting has (operator env > code > default). The machine-wide
variables are:

| Variable | Meaning |
|---|---|
| `SKY_AI_HOME` | the engine and model cache, one per user (default `$SKY_HOME/ai`, else the user cache directory) |
| `SKY_AI_LLAMA_BIN` | the directory of your own `llama-server` build, instead of the pinned one |
| `SKY_AI_TRAINER_BIN` | your own `sky-trainer` (the executable, or the directory that holds it), for example one built with `scripts/ai/trainer/build.sh`, instead of the pinned bundle. The `Mlx` backend trains with it. Set to anything that is not a `sky-trainer` is `NotProvisioned`, never a fallback |
| `SKY_AI_FETCH` | `on` / `off`: may a missing engine or model be downloaded at run time (default on in development, off otherwise) |
| `SKY_AI_ACCEL` | force the accelerator the fit plan assumes: `cpu`, `metal`, `cuda`, `rocm`, `vulkan` |
| `SKY_AI_REGISTRY` | where the model registry's artefacts live: `file://<dir>`, `gs://<bucket>/<prefix>` or `s3://<bucket>/<prefix>` (default: the location in code, else `file://.sky/ai/registry`); the registry's records are rows in the app's own database |
| `SKY_AI_TRAIN_BACKEND` | the `Std.Ai.Train` backend: `mlx`, `unsloth` or `fake`. It wins over `Train.withBackend` in code, which wins over detection (`mlx` on Apple silicon, `unsloth` on Linux with an NVIDIA GPU). `vertex` trains on Google Cloud Vertex AI. Any other value is an error, and `sagemaker` says that it arrives in a later release |
| `SKY_AI_TRAIN_PROJECT`, `SKY_AI_TRAIN_REGION`, `SKY_AI_TRAIN_MACHINE`, `SKY_AI_TRAIN_STAGING` | where a `Vertex` job runs: the Google Cloud project, the region (default `us-central1`), the machine type (default `g2-standard-4`, one L4) and the `gs://` staging prefix. Each wins over `Train.withCloud` |
| `SKY_AI_TRAIN_SEQUENCE_LENGTH`, `SKY_AI_TRAIN_BATCH`, `SKY_AI_TRAIN_RANK`, `SKY_AI_TRAIN_QUANT_BITS`, `SKY_AI_TRAIN_MEMORY_CAP` | a training job's sequence length, batch (`4` or `1x4`), LoRA rank, base bits (`4`, `8`, `16`) and memory cap (bytes, or `2.5GB`). Each wins over its `Train.withX` builder; the first four make a different run. A value that does not parse is an error naming the variable |
| `SKY_AI_TRAIN_BUDGET` | the run's budget, `"USD 2.00"`. It wins over `Train.withBudget`. A cloud job with no budget does not launch |
| `SKY_AI_TRAIN_IMAGE`, `SKY_AI_TRAIN_SERVICE_ACCOUNT`, `SKY_AI_TRAIN_LABELS` | the trainer image (pinned by digest), the service account the job runs as, and extra labels (`k=v,k=v`) |
| `SKY_AI_SERVE_BIND`, `SKY_AI_SERVE_TOKEN`, `SKY_AI_SERVE_ADAPTERS`, `SKY_AI_SERVE_MAX_ADAPTERS`, `SKY_AI_SERVE_POLL_S`, `SKY_AI_SERVE_ENGINE_URL`, `SKY_AI_SERVE_MODELS`, `SKY_AI_SERVE_ENGINE` | the `Std.Ai.Serve` tier's settings; each wins over its builder (see [`ai/serve.md`](ai/serve.md)) |
| `SKY_AI_SERVE_PROJECT`, `SKY_AI_SERVE_REGION`, `SKY_AI_SERVE_IMAGE` | where `Serve.deploy` puts the tier, and the tier's image (pinned by digest) |
| `SKY_AI_GCP_ENDPOINT` | the base URL every Google Cloud call goes to instead of Google: `http://sky-gcp.invalid` is the runtime's emulator under `sky test`; a loopback URL is the same emulator served by another process |
| `GOOGLE_APPLICATION_CREDENTIALS` | a service-account key file or a workload identity federation file. With none, the metadata server of GCE, GKE, Cloud Run or Vertex AI. A user's own login is refused |

The per-slot variables (`SKY_AI_<SLOT>_MODE`, `_URL`, `_KEY`, `_MODEL`,
`_ADAPTER`, `_TIMEOUT_MS`, `_MAX_INFLIGHT`, `_QUEUE`, `_QUEUE_WAIT_MS`,
`_RETRIES`, `_CONTEXT`, `_GPU`, `_PARALLEL`, `_IDLE_UNLOAD_S`, `_PORT`,
`_ADAPTER_REFRESH_S`, `_AUTH`) and their defaults are in [`ai/local.md`](ai/local.md).
The registry is [`ai/registry.md`](ai/registry.md). Training, its toolchains
under `SKY_AI_HOME` and `SKY_AI_FETCH` for them are
[`ai/train.md`](ai/train.md). The GPU tier and Google Cloud are
[`ai/serve.md`](ai/serve.md) and [`ai/deploy-gcp.md`](ai/deploy-gcp.md).

## `[database]`

Std.Db default connection. `Db.connect ()` (unit form) reads
`<PREFIX>_DB_PATH` to find the database — set this here once and
all calls pick it up automatically.

**The driver is derived from the connection string, not configured.** A
`postgres://` / `postgresql://` URL (or a libpq `host=… user=…` DSN) opens
Postgres; anything else is a SQLite file path. That single rule is what the
runtime applies, and every dialect-specific behaviour downstream follows from it.

```toml
[database]
path   = "./app.db"        # sqlite file path or postgres URL → the driver
# url  = "postgres://…"    # alias for `path` (same DB_PATH)
driver = "sqlite"          # OPTIONAL assertion — must agree with the DSN above
```

| Key      | Env var                  | Default   | Meaning                                          |
|----------|--------------------------|-----------|--------------------------------------------------|
| `path`   | `<PREFIX>_DB_PATH`       | (empty)   | File path or connection URL — **selects the driver** |
| `url`    | `<PREFIX>_DB_PATH`       | (empty)   | Alias for `path` (postgres DSN)                  |
| `driver` | *(none)*                 | (unset)   | Optional consistency assertion; see below        |
| `embedded` | *(none)*               | `false`   | `sky run` supervises a local cluster and provisions the DSN — see [below](#embedded-postgresql) |
| `postgresVersion` | *(none)*        | (unset)   | The PostgreSQL `sky db provision --embed` fetched and `sky db start` prefers |

`driver` does **not** select anything. It is checked against `path`/`url` at
build time and a contradiction is reported — `driver = "postgres"` beside
`path = "./app.db"` warns that the app will open SQLite. To choose the engine at
run time, set the DSN (`SKY_DB_PATH` / `DATABASE_URL`), not a driver name.

> Before v0.19.9 this key emitted a `<PREFIX>_DB_DRIVER` env var that **nothing
> in the runtime ever read**, so a mismatched `driver` was silently ignored and
> the app quietly opened the other engine. The variable is no longer emitted.

### Connection pool (PostgreSQL)

**You should not need these.** The runtime sizes the pool from the deployment it
detects, and the defaults are chosen rather than inherited. Reach for them when
you know your server's `max_connections` budget and how many app instances share
it — that is a fact about your deployment which the app cannot see.

```toml
[database]
url             = "postgres://…"
maxOpenConns    = 12        # ceiling on simultaneous backends
maxIdleConns    = 12        # keep them; below open causes reconnect churn
connMaxLifetime = "30m"     # retire a connection so a failover heals
connMaxIdleTime = "5m"      # reap one that has gone quiet
```

| Key | Env var | Default (VM) | Default (serverless) |
|---|---|---|---|
| `maxOpenConns` | `<PREFIX>_DB_MAX_OPEN_CONNS` | 4 × CPU, clamped 4–32 | 2 × CPU, clamped 2–8 |
| `maxIdleConns` | `<PREFIX>_DB_MAX_IDLE_CONNS` | = `maxOpenConns` | = `maxOpenConns` |
| `connMaxLifetime` | `<PREFIX>_DB_CONN_MAX_LIFETIME` | `30m` | `30m` |
| `connMaxIdleTime` | `<PREFIX>_DB_CONN_MAX_IDLE_TIME` | `5m` | `60s` |

Durations accept Go syntax (`"30m"`, `"90s"`, `"1h30m"`) or a bare integer read
as seconds. `0` disables a limit.

**The sizing is deployment-aware because the right number is not a property of
the app — it is a property of how many copies of it there are.** On a VM the app
is one process. On request-billed serverless the platform runs many small
instances and each holds its own pool, so the per-instance number that is
conservative on a VM is a connection storm across fifty of them. The runtime
reuses the same `K_SERVICE` / `AWS_LAMBDA_FUNCTION_NAME` detection the telemetry
exporter uses to vary its flush cadence. Force it either way with
`SKY_RUNTIME_MODE=serverless` / `=vm`.

Two things follow from the serverless defaults that are worth knowing: the pool
is small, so an operator running high per-instance request concurrency (Cloud Run
defaults to 80) may genuinely need to raise `maxOpenConns` — and raising it is a
decision about the server's connection budget, which is why it is explicit rather
than automatic. And `connMaxIdleTime` is short, because a frozen instance keeps
its TCP connections and therefore the PostgreSQL backend *processes* behind them
alive while doing no work at all.

**These keys are PostgreSQL-only.** SQLite is pinned to a single connection by
its global writer lock — raising it reintroduces the `SQLITE_BUSY` class — so
setting them alongside a SQLite DSN logs a warning and changes nothing.

> Before v0.20.3 none of this existed: the runtime clamped SQLite and let
> PostgreSQL fall through on Go's `database/sql` defaults, under a comment
> asserting those defaults were "already sane". They are `MaxOpenConns = 0`
> (**unlimited**), `MaxIdleConns = 2`, and no connection lifetime — so a burst
> opened backends until PostgreSQL answered `FATAL: sorry, too many clients
> already`, and below that threshold the pool churned connections because only
> two stayed idle.

### Transaction isolation

```toml
[database]
isolation = "serializable"   # default: the driver's own level
txRetry   = 3                # default: 0 — read the warning below first
```

| Key | Env var | Default | Meaning |
|---|---|---|---|
| `isolation` | `<PREFIX>_DB_ISOLATION` | (unset) | Level `Std.Db.transaction` begins at |
| `txRetry` | `<PREFIX>_DB_TX_RETRY` | `0` | Retry budget for a `40001` / `40P01` conflict |

`isolation` accepts `read uncommitted`, `read committed`, `repeatable read` and
`serializable`, in any case and with spaces, hyphens or underscores. Unset means
the driver's own default, which on PostgreSQL is READ COMMITTED — **that is the
shipped behaviour and adding this key does not change it.** Raising the default
silently would start surfacing serialization failures to apps that have never
seen one.

> **`txRetry` requires a replayable transaction body — the runtime cannot check
> this for you.** Retrying a serialization failure means running the body AGAIN.
> A `Task` body may already have sent an email, charged a card or called a
> third-party API before the conflicting write was detected, and `ROLLBACK` undoes
> none of that: the database's half of the work is atomic, the outside world's
> half is not. Enable it only when every effect inside the body is either a write
> on the same transaction or genuinely idempotent. It is off by default for this
> reason.

Both keys are PostgreSQL-only. SQLite transactions already serialise on the
single pooled connection, so there is no weaker level to ask for and no `40001`
to retry; setting either alongside a SQLite DSN warns and changes nothing.

### Embedded PostgreSQL

```toml
[database]
embedded = true             # sky supervises a local cluster and provisions the DSN
postgresVersion = "18.6"    # written by `sky db provision --embed`
```

| Key | Env var | Default | Meaning |
|---|---|---|---|
| `embedded` | *(none — a toolchain key)* | `false` | `sky run` / `sky watch` start a per-project PostgreSQL and inject its DSN |
| `postgresVersion` | *(none — a toolchain key)* | (unset) | The PostgreSQL major/minor this project is developed against |

With `embedded = true`, `sky run` starts this project's cluster (`.skydata/pg/`,
a unix socket outside the project — see
[embedded PostgreSQL](skydb/embedded-postgres.md)) and hands the app
`<PREFIX>_DB_PATH`. The app is unchanged: it calls `Db.connect ()` and reads a
DSN, exactly as it does against a managed server. That is the point — the binary
never learns which tier provisioned its database.

The lifetime follows the verb. `sky run` is **ephemeral** and stops the cluster
when it exits, ref-counted so two concurrent runs do not stop each other's
database. `sky db start` is **persistent** and stays up until `sky db stop`,
including across a `sky run` that used it — that is the mode for running
`./sky-out/app` repeatedly.

Unlike every other key here, `embedded` and `postgresVersion` set no environment
variable. They are read by the `sky` toolchain, not by the app.

`postgresVersion` is written by `sky db provision --embed`, which fetches Sky's
own PostgreSQL build into `~/.sky/postgres/<version>/` (checksum-verified,
installed atomically) so the project needs no system PostgreSQL. The pin is not
decoration: binary discovery prefers the pinned version over a newer cached one,
so a checkout on another machine gets the PostgreSQL the project states rather
than whichever that machine provisioned last. `SKY_POSTGRES_BIN` still outranks
it, and a pin with nothing provisioned for it is skipped — pin, then run
`sky db provision --embed` (or `sky doctor --fix`) to fetch it.

> **`embedded = true` alongside `path` / `url` / `SKY_DB_PATH` / `DATABASE_URL`
> is an error, not a precedence rule.** There is no safe answer: preferring the
> cluster means the app writes to a throwaway local directory while you believe
> it is talking to the server you named, and preferring the DSN means the opt-in
> is a line of configuration that does nothing. `sky run` names the offending
> source and both ways out, and refuses before it builds.

The cluster's `postgresql.conf` is generated from the machine it is starting on
and **re-rendered on every start**, immediately before the postmaster spawns.
That matters because `max_connections` and `shared_buffers` need a restart
rather than a reload, and a restart is exactly what is about to happen — so
resizing the host from 2 vCPU to 8, or restoring a data directory onto a
different machine, retunes the cluster on the next boot instead of leaving it
sized for the machine it was created on while the app's pools track the new one.

Only resource and planner-cost knobs are set; nothing that changes what a query
means or how durable it is. Settings you add **outside** the managed block are
preserved, and since PostgreSQL takes the last occurrence of a setting, anything
after the block's end marker wins.

`max_connections` is sized from what one app process can actually demand — the
app's own pool *and* the runtime's pools for analytics, Sky.Live sessions and
telemetry — doubled to cover the window where a restarting process overlaps the
one it replaces, plus PostgreSQL's reserved superuser slots and headroom for a
psql session. You should not need to set it; `--max-connections` on
`sky db provision` is there when you do.

**`maxOpenConns` moves that number.** The app's pool is the term every other one
is a share of, so raising it raises the whole process's demand and the cluster
follows: `maxOpenConns = 64` on a 1-core host takes the process from 20 backends
to 92, and the generated `max_connections` grows to cover it. The clamps above
(a dev cluster's 100, a shared cluster's 500) bound what Sky *derives* from the
machine; they do not overrule a number you stated, because a cluster smaller
than the pool it was told about is an app strangling itself on its own
configuration. The generated conf names the app-pool term it was sized for, so
the arithmetic can be checked from the file. Setting `maxOpenConns = 0`
(UNLIMITED) is the one case no `max_connections` can cover — the cluster is
sized for the default pool instead and the conf says so.

For this to work the knob has to be visible to the command that provisions the
cluster, not only to the app: `sky db start` and `sky run` read `sky.toml`, the
project's `.env` and their own environment, in the runtime's own precedence
(environment, then `.env`, then `sky.toml`). A knob exported for the app's
service unit alone is invisible to a `sky db provision --shared` run on the same
host — state the cluster's size with `--max-connections` there.

A **shared** cluster (`sky db provision --shared`) is sized the same way with
one extra factor: it serves every app on the host rather than one, so the
per-process demand is multiplied by the apps a machine that size is expected to
carry — one per four cores, capped at four, because a Sky process asks for four
connections per core and expects to use several of them. Passing
`--max-connections` overrides the derivation entirely; the flag is how an
operator who genuinely runs a fleet states the number.

### Analytics and telemetry writes

These sinks are batched behind a single buffered writer and trade a bounded
crash-loss window for throughput. The full behaviour — the bounded queue, the
drop policy and its counter, the shutdown flush, and connection sharing — is in
[observability](observability.md#how-analytics-and-telemetry-reach-the-database).

| Env var | Default | Meaning |
|---|---|---|
| `SKY_ANALYTICS_SYNCHRONOUS_COMMIT` | `off` | `on` makes analytics writes wait for the WAL fsync at commit. The default trades a few hundred ms of server-crash loss for throughput. Per-transaction (`SET LOCAL`) — never cluster-wide, and never applied to the app's own pool. |
| `SKY_TELEMETRY_SYNCHRONOUS_COMMIT` | `off` | The same, for the console's log / metric / span writes. Builder: `Sky.Config.withTelemetrySynchronousCommit True`. |
| `SKY_TELEMETRY_AGGREGATION_WINDOW` | `0` (off) | A Go duration (`10s`). When `> 0`, **counter** metric rows are coalesced to one per `(name,labels)` per window — a busy app writes one row per counter per window instead of one per interaction. Lossless for rate/delta; only sub-window resolution is lost. Builder: `Sky.Config.withTelemetryAggregationWindow 10` (seconds). |
| `SKY_TELEMETRY_HISTOGRAM_AGGREGATION_WINDOW` | `0` (off) | A Go duration. When `> 0`, a histogram is persisted once per window as cumulative OpenMetrics `_bucket`/`_sum`/`_count` rows instead of one raw row per observation. **Lossy (bucket-resolution) and breaking for a raw-row reader** — enable only with a bucket-aware reader. Builder: `Sky.Config.withTelemetryHistogramWindow 10`. |
| `SKY_TELEMETRY_DB_CAPACITY` | (unset) | Operator-declared DB capacity in human units (`100GB`, `1.5TB`, `512MB`). The hourly size report warns when the whole database exceeds 90% of it — the only "near full" signal for a **remote** DB whose host disk the app cannot see. Unset → size + growth, no capacity flag. Builder: `Sky.Config.withTelemetryDbCapacity (Gigabytes 100)`. |
| `SKY_TELEMETRY_URL` | `redacted` | Builder: `Sky.Config.withTelemetryUrl` (`UrlRedacted` / `UrlPath` / `UrlFull`). Code only since v0.33.0: the operator env value may narrow the code value and is logged and ignored when it asks for more. How spans, the access log, panic reports and page views record a request path: the route template, else each data segment as `:redacted`, no query. See [observability](observability.md#request-paths-query-strings-and-client-addresses). |
| `SKY_TELEMETRY_QUERY_KEYS` | (unset) | Builder: `Sky.Config.withTelemetryQueryKeys [ "page", "sort" ]` (query keys kept with their values). Code only since v0.33.0: the env value narrows the code list to the keys both name, and is logged and ignored when the code names none. |
| `SKY_TELEMETRY_CLIENT_IP` | `anonymised` | Builder: `Sky.Config.withTelemetryClientIp` (`IpAnonymised` / `IpFull`). Code only since v0.33.0: `anonymised` narrows the code's `IpFull`, `full` is logged and ignored. The client IP in `net.peer.ip` / `client.address` has its last IPv4 octet and the last 80 bits of an IPv6 address zeroed. |
| `SKY_ANALYTICS_DB_PATH` | `.sky/analytics.db` | Where analytics persists. A `postgres://` value puts it in that database; anything else is a local SQLite file. Falls back to `SKY_CONSOLE_DB_PATH`, then `DATABASE_URL` when that is a PostgreSQL DSN. |
| `SKY_READ_ONLY_DB` | (unset) | `1` (or `check` / `status`, the command that set it, which names it in a refusal) opens every app database read-only: a SQLite file with `mode=ro` and `query_only` (any `mode` in a `file:` DSN is replaced; a plain path keeps its own `?` parameters; a missing file is an `Err`, not created; a WAL database with no `-wal` file is read with `immutable=1`, so no `-wal` or `-shm` file is created and a read-only directory works; one with a `-wal` file but no `-shm` file is refused with the fix, since reading it would create the `-shm`), a PostgreSQL session with `default_transaction_read_only`, and no telemetry persisted. `sky db check` (`check`) and `sky db status` (`status`) set it for their helper. |
| `SKY_ANALYTICS_RETENTION` | (unset — keep everything) | Delete events older than this. Go duration (`720h`) or a day form (`90d`). |
| `SKY_LIVE_REVOCATION_CACHE_TTL` | `0` (fresh read every gate eval) | Per-replica cache window, in whole seconds, for the `Live.withRevocation` gate's `revoked_at` / `disabled_at` lookup. `0` reads fresh every time (instant cross-replica revocation). Since v0.33.0 the variable may only LOWER the window: a longer window would let a revoked session act on another replica, and the default is already the lowest, so a positive value is logged once and ignored. Prefix-affected. |

### Garbage collection

There is **no `sky.toml` knob for the collector, and that is deliberate.** At
startup the runtime derives `GOMEMLIMIT` from detected machine memory — the
cgroup limit before `/proc/meminfo`, so a container is sized to itself and not
to its host — after subtracting the OS and, under `--embed`, the cluster's own
`shared_buffers`, and sets `GOGC=400` under that bound. Measured at **+19%
throughput and 759 MB peak RSS** at 500 concurrent sessions on the PostgreSQL
store (`docs/perf/runs/gogc-postgres-20260816/`).

The escape hatch is Go's own, because that is the one that already exists and
already works from a container image or a systemd unit that never reads
`sky.toml`:

| Env var | Default | Meaning |
|---|---|---|
| `GOGC` | (derived — `400`; Go's `100` on serverless and on machines too small for the bound) | Go's own heap-growth multiplier. **Set it and sky derives nothing for it.** |
| `GOMEMLIMIT` | (derived — three quarters of RAM after the OS and any embedded cluster) | Go's own soft memory limit. **Set it and sky derives nothing for it.** Setting one of these does not suppress the other. |
| `SKY_GC_QUIET` | (unset) | Suppresses the one-line `[sky.gc]` startup banner on stderr. For a one-shot CLI whose stderr is somebody else's input; it does not change what is derived. |
| `SKY_RT_MEMSTATS_ON_EXIT` | (unset) | `1` prints one JSON line to stderr when `main` returns normally: `{"skyMemStats":{"mallocs":…,"totalAlloc":…,"erasedTypedCons":…}}`. `xtask perf-gate` reads it to count allocations per element. It does not change behaviour. |

A value written into `sky.toml` would travel to machines it was not sized for,
which is the whole reason the figure is derived at runtime rather than
configured. Sizing detail, including the floor below which the runtime declines
to tune at all: [embedded PostgreSQL](skydb/embedded-postgres.md).

### Build tool variables (read by `sky build` / `check` / `run`)

These are read by the `sky` command while it builds, never by the app. Each
has a command-line flag, which sets the variable for the build and for every
child build it starts (a Sky.Spa or `Std.App` build runs several).

| Variable | Flag | Default | Meaning |
|---|---|---|---|
| `SKY_GO_BUILD_TIMEOUT` | `--go-build-timeout <value>` | `600` (10 minutes) | The longest one `go build` may run before `sky` stops it. Whole seconds (`900`), or a whole number with a unit (`900s`, `15m`, `1h`). A value that does not parse stops the build with an error that names the variable. Raise it on a slow runner (a small CI machine, a cold cache, an emulated architecture). *(v0.29.0+)* |
| `SKY_GO_BUILD_JOBS` | `--go-jobs <n\|auto>` | `auto` | How many packages `go build` compiles at once (its `-p`); see [the CLI reference](tooling/cli.md). |

---

## `[jobs]` *(v0.19.14+)*

`Std.Jobs` queue backend. Same shape as `[live] store` — the keys seed env
defaults the runtime reads, and shell env still wins without a rebuild.

```toml
[jobs]
store     = "postgres"          # memory (default) / sqlite / postgres
storePath = "postgres://…"      # sqlite: file path · postgres: DSN
```

| Key         | Env var                     | Default          | Meaning                          |
|-------------|-----------------------------|------------------|----------------------------------|
| `store`     | `<PREFIX>_JOBS_STORE`       | `memory`         | `memory` / `sqlite` / `postgres` |
| `storePath` | `<PREFIX>_JOBS_STORE_PATH`  | `./_sky/jobs.db` | sqlite path, or the Postgres DSN |

`store_path` is accepted as a spelling of `storePath`, because that is the name
the runtime's own error message used.

**`memory` is single-instance and volatile** — enqueued jobs are lost on restart
and are never shared between replicas. That is fine for development and is a
deliberate opt-in; it is not a default to deploy on. With `ENV=production` set,
a `sqlite`/`postgres` store that cannot be opened is a **hard startup failure**
rather than a silent fall back to the memory queue.

> This section was referenced by the runtime's error messages and parsed by
> nothing until v0.19.14: setting `[jobs] store` did exactly nothing, while in
> production the app refused to start and told the operator to set the key they
> had just set.

---

## `[log]`

Std.Log default format and threshold. Both seed env-var
defaults; runtime env still overrides without recompile.

```toml
[log]
format = "json"            # plain (default) / json
level  = "info"            # debug / info / warn / error
```

| Key      | Env var                | Default     | Values                          |
|----------|------------------------|-------------|---------------------------------|
| `format` | `<PREFIX>_LOG_FORMAT`  | `plain`     | `plain` / `json`                |
| `level`  | `<PREFIX>_LOG_LEVEL`   | `info`      | `debug` / `info` / `warn` / `error` |

Switch to JSON in production by setting
`<PREFIX>_LOG_FORMAT=json` in the deployment env — no rebuild
required.

---

## `[env]` *(v0.11.5+)*

Namespace prefix for Sky's internal runtime env-var reads. The
default prefix is `SKY`, so the runtime reads `SKY_LIVE_PORT`,
`SKY_LOG_FORMAT`, `SKY_CSRF`, etc.

Projects running multiple Sky binaries on the same host can
declare a private namespace to avoid collision:

```toml
[env]
prefix = "FENCE"
```

The compiler emits `rt.SetEnvPrefix("FENCE")` at the top of the
generated `init()`. From there, the runtime reads
`FENCE_LIVE_PORT`, `FENCE_LOG_FORMAT`, `FENCE_CSRF`,
etc. The user's shell / `.env` / docker env supplies the
prefixed names too.

| Key      | Default | Meaning                                                   |
|----------|---------|-----------------------------------------------------------|
| `prefix` | `SKY`   | Namespace for runtime env-var reads. Trims trailing `_`.  |

What's affected by the prefix:

- All Sky-internal namespaces: `LIVE_*`, `LOG_*`,
  `DB_*`, `ENV`, `HOST`, `STATIC_DIR` (and the legacy alias), and the
  security variables in [Security settings: code first](#security-settings-code-first-v0330)
  that this page writes as `<PREFIX>_…`. The runtime reads one `AUTH_*`
  variable, `AUTH_LOGIN_MAX_ATTEMPTS`. The other `SKY_AUTH_*` names are a
  convention in your own code (read via `System.getenv`), unaffected by the
  prefix.
- All sky.toml-derived defaults — the generated init() emits
  `rt.SetSkyDefault("LIVE_TTL", "1800")`, which under prefix
  `FENCE` becomes `FENCE_LIVE_TTL=1800`.

This list is enforced, not aspirational:
`rust/crates/xtask/tests/sky_env_reads_honour_the_prefix.rs` classifies
every `os.Getenv("SKY_…")` in the runtime and fails the build on a read
in a prefix-affected namespace that bypasses `skyGetenv`. Before that
gate, `SKY_LIVE_FRAME_ANCESTORS` — the switch that puts
`SameSite=None; Secure` on the session and CSRF cookies — was read raw,
so a project with a custom prefix could not enable cross-origin
embedding at all, and nothing said why. (Since v0.33.0 that switch is code
only, `App.withFrameAncestors`, and the variable is ignored.)

What's NOT affected:

- User code calling `System.getenv "DATABASE_URL"` — those names
  are passed through raw.
- Names set from OUTSIDE the app, which cannot know a prefix declared
  inside the app's own `sky.toml`: `SKY_CONSOLE_*` (set by the deploy or
  the console hub), `SKY_ADMIN_TOKEN` / `SKY_METRICS_TOKEN`,
  `SKY_INGEST_TOKEN`, `SKY_PARENT_URL`, `SKY_RUNTIME_MODE`,
  `SKY_PROFILE_*`, `SKY_OBSERVABILITY_*`, `SKY_SERVICE_NAME`,
  `SKY_SPA_SESSION_SECRET` (the shared secret that signs the Sky.Spa
  session cookie under `--target web:app`; set one, ≥ 32 bytes, on
  every replica of a multi-replica deployment, or a lone node
  auto-generates and persists one under `SKY_DATA_DIR`; such a
  deployment also needs a shared `[live] store`, where the backend
  records sign-outs — docs/skyspa/auto-split.md §25),
  `SKY_SPA_SESSION_LIFETIME` (v0.29.0: how long a Sky.Spa sign-in lasts, the
  token's lifetime and the `sky_spa` cookie's `Max-Age`; a Go duration such as
  `336h` or whole seconds; default 30 days; since v0.33.0 it may only shorten
  `App.withSessionLifetime` or the default, a longer value is logged and
  ignored),
  `SKY_DATA_DIR` (the durable data directory — the embedded-Postgres
  cluster, the Sky.Spa session-secret file and, with no store
  configured, the Sky.Spa sign-out records `spa-sessions.db`), and the developer
  trace switches (`SKY_STREAM_DEBUG`, `SKY_TUI_*`, `SKY_WEBVIEW_DEBUG` (the
  desktop web inspector, on only when `1` and not in production),
  `SKY_DEV_BANNER`, `SKY_EMAIL_DRY_RUN` (a test seam: a production process
  with it set refuses to start)). Each is listed with its reason in the
  gate's `FIXED_NAME_READS` table. `SKY_CSRF` is not in this list: it is
  prefix-affected (`FENCE_CSRF`), and since v0.33.0 it may only turn CSRF on.
- Standard non-Sky fallbacks: `DATABASE_URL`, `REDIS_URL`,
  `PORT` (consulted by Sky.Live's session-store config when the
  prefixed override is unset).
- `SKY_SOLVER_BUDGET`, a compile-time knob of the retired Haskell
  compiler. The current compiler does not read it.

Backwards-compatible: omit `[env] prefix` and behaviour matches
every prior Sky version exactly.

For values not known until runtime (derived from a startup flag,
computed from another secret), use `System.setenv name value`
from your code — it's a `Task Error ()` returning helper that
mutates the process env without Go FFI.

---

## `[security]`

Since v0.33.0 `[security]` has no key that Sky honours. `csrf = false` is
ignored: the build does not seed it, and `sky check` / `sky build` warn and
name the builder.

| Key    | Builder | Env var | Default | Meaning |
|--------|---------|---------|---------|---------|
| `csrf` (ignored) | `Sky.Config.withCsrf False` | `SKY_CSRF` (may only turn it on) | on | Global CSRF middleware on/off |

**`Sky.Config.withCsrf False`** turns off Sky's global CSRF middleware. Leave it on for
anything a browser talks to. The one case that justifies `false` is a
purely-stateless API where every endpoint authenticates from a `Bearer`
token in the `Authorization` header — a cross-origin page cannot add
that header without a preflight, so the header itself is the CSRF
defence. If any endpoint authenticates from a **cookie**, turning this
off is a vulnerability.

Turn it off in code: `Sky.Config.withCsrf False` (or `csrf = False` in a
`Std.App` base config). Since v0.33.0 this is code only: `SKY_CSRF=off` (or
`false` / `0`) from the environment, and this `sky.toml` key, are ignored.
The code value counts even when the environment also says `off`. The
environment may only turn CSRF on: `SKY_CSRF=on` wins over
`withCsrf False`.

### There is no `[security] env`

Which environment a binary is running in is **not** a sky.toml key, and
never has been. Set the `ENV` environment variable on the deployment:

```bash
ENV=production ./sky-out/app
```

`ENV` (or the namespaced `<PREFIX>_ENV`, e.g. `SKY_ENV`) is what gates
the dev console, metrics auth, and the `Secure` attribute on session
cookies. Anything other than `dev` / `development` / `local` counts as
production.

The reason it is not a build-time key is that one binary gets promoted
dev → staging → prod; a value baked in at compile time could not be
right for all three. Writing `[security] env` into sky.toml now
produces a build warning naming this variable.

### Bind interface — `SKY_HOST` *(v0.20.3+)*

Which network interface the HTTP listener binds to (both Sky.Live and
`Sky.Http.Server`). Like `ENV`, it is an environment variable, not a
sky.toml key — the same binary binds differently across dev / staging /
prod without a rebuild.

| Env var             | Default (dev)   | Default (prod)         | Meaning |
|---------------------|-----------------|------------------------|---------|
| `<PREFIX>_HOST`     | `127.0.0.1`     | all interfaces (`:PORT`) | Interface to bind the listener to |

The default is **derived from `ENV`, not fixed**:

- **Dev** (`ENV` / `<PREFIX>_ENV` unset or a dev marker) binds
  **`127.0.0.1`** — loopback only. In dev the `/_sky/console` and
  `/_sky/metrics` surfaces are unauthenticated, and binding them to
  every interface exposed them to the whole LAN. Loopback matches the
  console's own "localhost" assumption.
- **Production** (`ENV` set to anything that is not `dev` /
  `development` / `local`) binds **all interfaces** — exactly the
  historical `:PORT` behaviour that containers, Cloud Run, k8s and VMs
  need.
- **`SKY_HOST` overrides both.** Set `SKY_HOST=0.0.0.0` to bind wide in
  dev (e.g. to reach the app from another device on your network — the
  startup banner then flags that an open console is reachable off-box),
  or `SKY_HOST=127.0.0.1` to force loopback in production. Any concrete
  address works: `SKY_HOST=10.0.0.5`.

```bash
# dev, reachable from your phone on the LAN:
SKY_HOST=0.0.0.0 sky run src/Main.sky
```

`SKY_HOST` is prefix-affected: under `[env] prefix = "FENCE"` the runtime
reads `FENCE_HOST`.

The listening line keeps its old shape (`Sky.Live listening on :8000`,
`Sky server listening on http://localhost:8000`) because tools parse it, so
it does not say where the listener is reachable. The line under it does,
in every mode *(v0.27+)*:

```
  bind         127.0.0.1:8000  loopback (dev default; other Host names need SKY_ALLOWED_HOSTS)
  bind         0.0.0.0:8000  all interfaces (production default; SKY_HOST narrows)
  bind         10.0.0.5:8000  from SKY_HOST
```

When an open dev console is bound off loopback, the bind line adds
`console exposed off-host: set SKY_CONSOLE_AUTH`.

### Dev Host guard — `SKY_ALLOWED_HOSTS` *(v0.27+)*

Binding loopback keeps other machines out. It does not keep other
websites out: a page on `evil.example` can point its own DNS name at
`127.0.0.1` (DNS rebinding) and then read every response the local server
sends, the open dev console included. The browser cannot hide the name it
used, so the loopback listener checks the `Host` header.

When the listener is bound to a loopback address (the dev default, or
`SKY_HOST=127.0.0.1` / `localhost` / `::1`), every request whose `Host` is
not an allowed name gets **403**, on every route: Sky.Live pages, SSE,
`Sky.Http.Server` routes, the console, the Sky.Spa backend. Allowed
without configuration:

- `localhost`, `*.localhost`, and loopback IP literals (`127.0.0.1`,
  `[::1]`);
- the bind address;
- `10.0.2.2` (the Android emulator's name for the host);
- the host of `SKY_APP_URL`.

| Env var                   | Default | Meaning |
|---------------------------|---------|---------|
| `<PREFIX>_ALLOWED_HOSTS`  | unset   | Comma list of extra Host names the loopback listener answers. `*.example.test` matches every subdomain. A port in an entry is ignored. `*` (turn the check off) is refused since v0.33.0: it is logged once and the guard stays on. |

```bash
# a dev proxy that forwards app.test to the local server:
SKY_ALLOWED_HOSTS=app.test sky run src/Main.sky
# GitHub Codespaces port forwarding:
SKY_ALLOWED_HOSTS='*.app.github.dev' sky run src/Main.sky
```

A phone on the LAN needs `SKY_HOST=0.0.0.0` (to reach the listener at all),
and then the guard does not apply. The guard does not apply to any
non-loopback bind (production, containers, `SKY_HOST=0.0.0.0`), because a
reverse proxy may rewrite `Host` there.

`SKY_ALLOWED_HOSTS` also feeds the default WebSocket origin list: outside
production, a `Sky.Http.Server.WebSocket` upgrade with no
`Ws.withOriginPatterns` accepts a client with no `Origin`, a page on the
same host, a loopback page on any port (`localhost:5173`), and a page on a
host listed here (`*` is not turned into "any origin"). Every other origin
gets 403. In production an upgrade with no `withOriginPatterns` is refused.

`SKY_ALLOWED_HOSTS` is prefix-affected (`FENCE_ALLOWED_HOSTS`).

### Native shell backend address — `SKY_APP_URL` *(v0.25.19+)*

The native shells that `sky build --target mobile:ios`, `mobile:android` and
`desktop:<os>` generate are thin web views over the Sky.Spa client, which the
backend serves. `SKY_APP_URL` tells the build which backend address the shell
loads. It is read by `sky build`, not by the app, and it is not
prefix-affected.

The build resolves the address in this order. The first one that is set wins:

1. `SKY_APP_URL` in the build environment.
2. `App.withAppUrl "<url>"` on the entry's `App` value (see
   `docs/skyapp/overview.md`).
3. The default: `http://localhost:<PORT>/` for iOS (the simulator shares the
   host network), `http://10.0.2.2:<PORT>/` for Android (the emulator's alias
   for the host), and `http://127.0.0.1:<PORT>/` for desktop. `PORT` is read
   at build time and is 8951 when it is unset.

```bash
SKY_APP_URL=https://app.example.test/ sky build --target mobile:ios src/Main.sky
```

The value must be an absolute `http://` or `https://` URL with a host. The
build refuses anything else (`ftp://x`, `not a url`, an empty value) and names
where the value came from. It adds a missing trailing `/`. The build summary
prints the result, for example `loads https://app.example.test/
(SKY_APP_URL)`.

A phone cannot read the build machine's environment, so the iOS and Android
shells bake the address in at build time. The desktop shell also reads
`SKY_APP_URL` at run time, and that value wins over the built-in one.

Plain `http://` to a host that is not local works, but the build prints a
warning: a production device build should use `https://`. The iOS shell gets
an App Transport Security exception (`NSExceptionDomains`) for exactly that
host, and the Android shell gets a network security config that permits
cleartext for exactly that host.

### Native release signing — `sky package --release` *(v0.27.0+)*

`sky package --release --target <t>` reads its signing configuration from the
environment only, because a keystore password never belongs in a tracked file.
None of these is read by the app, and none is prefix-affected.

| Variable | Target | Meaning |
|---|---|---|
| `SKY_IOS_SIGN_IDENTITY` | `mobile:ios` | The signing identity (`security find-identity -v -p codesigning`), e.g. `Apple Distribution: Acme Ltd (TEAMID)`. Without it (and without the profile) the build makes an unsigned `-unsigned.ipa`. |
| `SKY_IOS_PROVISIONING_PROFILE` | `mobile:ios` | Path to the `.mobileprovision` file. Required with the identity; its identity keys go into the entitlements, and every entitlement the app requests must be one it grants. |
| `SKY_ANDROID_KEYSTORE` | `mobile:android` | Path to the upload keystore. Required: a release is never signed with the debug key. |
| `SKY_ANDROID_KEYSTORE_PASSWORD` | `mobile:android` | The keystore password, passed to `apksigner` / `jarsigner` by variable name. Required. |
| `SKY_ANDROID_KEY_ALIAS` | `mobile:android` | The key alias. Required. |
| `SKY_ANDROID_KEY_PASSWORD` | `mobile:android` | The key password, when it differs from the keystore password. |
| `SKY_MACOS_SIGN_IDENTITY` | `desktop:mac` | A `Developer ID Application` identity; signs the `.app` and `.dmg` with the hardened runtime. Without it the `.app` is signed ad hoc, and a restricted entitlement (a keychain access group, an associated domain, push, iCloud) is left out of the signature with a note, because macOS does not launch an ad hoc signed app that asks for one. |
| `SKY_MACOS_PROVISIONING_PROFILE` | `desktop:mac` | Path to the app's `.provisionprofile`. Required with the identity when the app asks for a restricted entitlement; it is embedded in the `.app`, and every entitlement the app requests must be one it grants. |

`sky package --release --target mobile:ios --upload testflight` (also
`tablet:ipad`) uploads the signed `.ipa` to App Store Connect with `xcrun
altool` and reads its API key from the environment too:

| Variable | Target | Meaning |
|---|---|---|
| `SKY_ASC_KEY_ID` | `--upload testflight` | The App Store Connect API key id (10 characters). Passed to `altool` as `--apiKey`. Required. |
| `SKY_ASC_ISSUER_ID` | `--upload testflight` | The issuer id (a UUID) from the API keys page. Passed as `--apiIssuer`. Required. |
| `SKY_ASC_KEY_PATH` | `--upload testflight` | Path to the downloaded `AuthKey_<KEY_ID>.p8`. Required. The file never goes on a command line: `altool` reads it from the directory in `API_PRIVATE_KEYS_DIR`, and Sky never prints it. |
| `SKY_XCRUN` | `--upload testflight` | **Test only.** An executable run in place of `xcrun`, so the flow tests can prove the upload with a fake. Leave it unset. |

`SKY_PACKAGE_RELEASE` is internal: `sky package` sets it to the release
directory (`<project>/sky-out/release`) so that the child build legs build the
release artefacts. Do not set it yourself.

A release also refuses the development backend address: `SKY_APP_URL` (or
`App.withAppUrl`) must name a deployed `https://` host. See
[`docs/skyapp/native.md`](skyapp/native.md).

### Content-Security-Policy — `App.withCsp` *(strict by default since v0.33.0)*

Every page that Sky serves (Sky.Live, the Sky Console, Sky.Spa, `Std.Ui`
forms) runs under `script-src 'self' 'wasm-unsafe-eval'` with no hashes, no
nonces, no `'unsafe-inline'` and no `'unsafe-eval'`: the scripts are
same-origin files and per-page data is in `<script type="application/json">`
blocks. Since v0.33.0 the runtime sends this policy on every response (a
Sky.Live page or event, a `Sky.Http.Server` route, `Server.api` /
`Server.rpc`, a static file, a refusal), in every mode:

```
default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline';
img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; object-src 'none';
base-uri 'self'; form-action 'self'; frame-ancestors 'self'
```

| Setting | Builder (code) | Env var | Default |
|---|---|---|---|
| The policy | `App.withCsp (Csp.policy \|> Csp.allowImages [ … ])` (`Std.Csp`; also `Server.withCsp` in `Server.listenWith`, `Live.withCsp`). `Csp.off` sends none, code only | `<PREFIX>_CSP=strict` is accepted (it is the default). `off`, `none`, `false`, `0` are logged once and ignored | the strict policy |
| Who may frame the app | `App.withFrameAncestors [ "'self'", "https://portal.example.com" ]` (`[]` is `'none'`). Code only | none: `<PREFIX>_LIVE_FRAME_ANCESTORS` is logged once and ignored | `'self'` |

With the other security headers (`security_headers.go`), every response also
carries `X-Content-Type-Options: nosniff`, `Referrer-Policy:
strict-origin-when-cross-origin`, and `X-Frame-Options: SAMEORIGIN` when the
framing rule is `'self'`. Rules:

- **Never overwrites.** A header that the app set (for example with
  `Server.withHeader`), or a proxied child set, wins. An app that sets its own
  `X-Frame-Options` gets the policy without `frame-ancestors`, so its `DENY` is
  not loosened.
- **Sources are code.** A third-party script, image, font, frame or API host
  is added with the `Csp.allow…` builders. An app behind a proxy that sends
  its own policy uses `App.withCsp Csp.off`.
- **Framing another origin.** A source other than `'self'` / `'none'` in
  `App.withFrameAncestors` also makes the session and CSRF cookies
  `SameSite=None; Secure`, so the framed app keeps its session.

### Public origin for RPC requests — `SKY_PUBLIC_URL` *(v0.27+)*

A `Server.rpc` route (every Sky.Spa `/_rpc/<Msg>` endpoint) accepts a
browser request only when it comes from the app's own origin: the request
carries `Sec-Fetch-Site: same-origin`, or an `Origin` header equal to the
app's public origin. `SKY_PUBLIC_URL` names that origin.

| Env var               | Default | Meaning |
|-----------------------|---------|---------|
| `<PREFIX>_PUBLIC_URL` | (unset) | The origin the browser uses to reach the app, for example `https://app.example.com`. Since v0.33.0 it must be ONE exact `https` origin: a list, an `http://` origin, a path, a query, user info or a wildcard is refused (logged, and named in the start-up report as `origin REFUSED`). The accepted origin is printed at start. |

- **Unset (the default).** The public origin is the request's own scheme
  and `Host` header. The scheme is `https` when the request arrived over
  TLS or carries `X-Forwarded-Proto: https`. A proxy that keeps the `Host`
  header (Caddy's default, nginx with `proxy_set_header Host $host`) needs
  no setting.
- **Set.** Only the listed origins pass. Set it when a proxy rewrites the
  `Host` header, or behind a tunnel, where the browser's origin and the
  `Host` the app sees differ. One trailing `/` is allowed, and `:443` is
  the same as none.
- `X-Forwarded-Host` is not read. `SKY_PUBLIC_URL` is the explicit way to
  name the host. (`App.withTrustedProxies` names who may say the client's
  address, not the host; see below.)
- A refused request gets a 403 whose JSON body names this variable. It is
  an environment variable, not a `sky.toml` key, and it is prefix-affected
  (`FENCE_PUBLIC_URL` under `[env] prefix = "FENCE"`).

### Trusted proxies and the client address — `App.withTrustedProxies` *(v0.33.0+)*

With no setting the client is the peer that connected: `X-Forwarded-For` and
`X-Real-Ip` are ignored, so a client cannot choose its own address. Behind a
proxy, name it in code first:

| Builder | Env fallback | Default |
|---|---|---|
| `App.withTrustedProxies [ "10.0.0.0/8" ]` (`Live.` / `Server.withTrustedProxies`): addresses or CIDR ranges | `<PREFIX>_TRUSTED_PROXIES` (comma list) | none |
| `App.withTrustedProxyHops 1` (`Live.` / `Server.`): how many proxies stand in front, for a platform whose proxy addresses change | `<PREFIX>_TRUSTED_PROXY_HOPS` | 0 |

The env may only narrow what the code opens; alone it opens nothing. The code opens trust only with a non-empty list or a hop count above 0
(`withTrustedProxies []` and `withTrustedProxyHops 0` open nothing). When the code opens nothing,
both variables are refused (logged, and printed under `proxies` in the
start-up report) and no peer is trusted. When it opens trust, an env entry
outside the code's list is refused (under a code hop count with no list, an
env list narrows "every peer" to the listed peers), and env hops must be
a whole number from 1 to a code hop count above 0 (with no such count they
are refused; `0` is refused because it means "no limit"). An env
list whose every entry is refused trusts nothing. A range wider than /8
(IPv4) or /16 (IPv6) is refused in code and env: `0.0.0.0/0`, `::/0`,
`::ffff:0.0.0.0/96` and a split into halves (`0.0.0.0/1` + `128.0.0.0/1`)
all trust addresses no proxy holds. An IPv4-mapped range is read as its IPv4
range. The start-up report prints the resolved set
on the `proxies` line.

From a trusted proxy the client is the rightmost `X-Forwarded-For` address
that is not a trusted proxy, over every header line joined (with hops `N` and
no address list: the entry `N` places from the right). `Server.clientIp req`,
the rate limiters, telemetry, Std.Analytics and the Std.Ai device fallback
all use this one rule. `X-Forwarded-Proto` / `X-Forwarded-Ssl` stay trusted
from any peer (they can only turn `Secure` cookies and HSTS on).

Behind a private proxy the app does not trust, every client has the proxy's
address: the rate limiters then count all clients together and log one
warning naming this setting.

### HSTS — `App.withHsts` / `SKY_HSTS` *(v0.33.0+)*

A production response over HTTPS (TLS, or `X-Forwarded-Proto: https`) carries
`Strict-Transport-Security: max-age=31536000`, with no `includeSubDomains`.

| Builder | Env fallback | Default |
|---|---|---|
| `App.withHsts (Hsts.on 31536000 \|> Hsts.subdomains)`, `App.withHsts Hsts.off` (code only) | `<PREFIX>_HSTS=subdomains` adds `includeSubDomains`; any other value (`off` included) is logged and ignored | `max-age=31536000` in production |

### Console and metrics off this machine *(v0.33.0+)*

The open dev console and an open `/_sky/metrics` are served only on a loopback
bind outside production. A listener bound elsewhere (`SKY_HOST=0.0.0.0`, a
LAN address, a container with no `ENV`) locks both whatever `ENV` says: send
`SKY_ADMIN_TOKEN` as a bearer, or sign in to the console with the token in
`.sky/console-token`. `App.withConsoleEmbedOrigin` is the only way to let
another origin frame the console (`SKY_CONSOLE_EMBED_ORIGIN` is no longer
read). A Sky.Spa backend with no `ENV` on such a bind refuses its development
session key: set `SKY_SPA_SESSION_SECRET` and `ENV`.

### Outbound egress — `App.withPublicEgress` / `Http.publicOnly` / `SKY_HTTP_EGRESS` *(v0.33.0+)*

Every outbound connection (`Sky.Core.Http`, `Http.Stream`, `WebSocket.connect`,
`Std.Email`, `Std.Ai`) is checked on the address it really connects to, after
DNS, at connect time. Cloud metadata and link-local addresses are always
refused. There is no builder and no variable that opens them.

| Setting | Builder (first) | Environment | Default |
|---|---|---|---|
| Refuse private, loopback and reserved addresses | `App.withPublicEgress` for every request of the process (`Live.withPublicEgress`, `Server.withPublicEgress` in `listenWith` settings); `Http.publicOnly` per request | `SKY_HTTP_EGRESS=public` for every request (it can only turn the check on, never off what the builder set; any value other than `public` or `default` also turns it on) | off |
| Keep private addresses open under `App.withPublicEgress` or `SKY_HTTP_EGRESS=public` | `Http.allowPrivate` per request | none (code only) | — |
| Strict mode: refuse every request not built with `Http.atOrigin` (v0.35.8) | `App.withOriginsOnly` (`Live.withOriginsOnly`, `Server.withOriginsOnly`); a socket uses `WebSocket.connectAtOrigin` | `SKY_HTTP_EGRESS=origins` (it can only turn the check on). Words combine: `SKY_HTTP_EGRESS=public,origins` turns on both | off |
| Reach a metadata address | none | none | always refused |

The variable is not moved by `[env] prefix`. Operator-set targets (the console
hub, the OTLP collector, a `Std.Ai.Store` endpoint, a serving engine) keep
private addresses open, and the managed local AI engine client connects only to
loopback.

### TLS to PostgreSQL and Redis: the connection URL decides *(v0.34.0+)*

There is no builder and no environment switch. The URL of each connection
(`DATABASE_URL`, `<PREFIX>_DB_PATH`, `<PREFIX>_LIVE_STORE_PATH`,
`SKY_LIVE_BROKER_URL`, `<PREFIX>_JOBS_STORE_PATH`) says what transport to use,
as libpq does, and the runtime never refuses a connection because of TLS. In
production, for a host that is not loopback, it reports a connection that is
not verified TLS:

| URL says | Report |
|---|---|
| PostgreSQL with no `sslmode` (libpq's `prefer`) | One WARN at start and a warning line in the start-up report, when the connection is plaintext or TLS with no certificate check |
| `sslmode=disable`, `allow`, `prefer` or `require` | One INFO line and a note: "declared: sslmode=…" |
| `sslmode=verify-ca` or `verify-full` | None. A failed check fails the connection and names the `sslrootcert=` fix |
| Redis `rediss://` | None. The certificate and the host name are checked |
| `rediss://…?skip_verify=true`, `redis://`, a bare `host:port` | One INFO line and a note: a declared choice |

`sslrootcert=/path/to/ca.pem` in the URL names a private CA, for PostgreSQL
and for Redis. Without it the system trust roots are used. A unix socket, a
loopback host and every host outside production get no report. See
[TLS to PostgreSQL](skydb/overview.md#tls-to-postgresql).

### Bundle precompression — `SKY_PRECOMPRESS`

`sky build` of a client target (`web:app`, `--target web`) writes `.br` and
`.gz` variants of the wasm, `wasm_exec.js` and the boot script into `dist/`.
`SKY_PRECOMPRESS` sets how much work goes into them when the command line does
not say (`--precompress=<level>` wins):

```bash
SKY_PRECOMPRESS=max    # the default: brotli quality 11 (parallel), gzip -9
SKY_PRECOMPRESS=fast   # brotli quality 9, gzip -6: seconds, ~18% larger .br
SKY_PRECOMPRESS=off    # no .br / .gz (same as --no-precompress)
```

- It is read by the `sky` CLI at build time, not by the app, so it is never
  prefix-affected and is not a `sky.toml` key.
- An unknown value fails the build, naming the accepted levels.
- `max` falls back to `fast`, with a warning, when the available memory does
  not hold its parallel brotli (see `docs/tooling/cli.md`).
- The Sky backend sends a `.br` / `.gz` to a request that accepts it only when
  the build's `dist/sky-precompress.json` lists it and the source and the
  variant still have the size and SHA-256 it records. The manifest itself is
  not served. With `off` the build
  removes the variants and the manifest, and the backend gzips each response on
  the fly. See `docs/tooling/cli.md` (`--precompress`).

---

## Packaging identity — `Std.Bundle` *(v0.21+)*

The cross-platform app identity used by `sky build --target ios|android|desktop`
— display name, reverse-DNS id, icon, version — **is not a `sky.toml` section**.
It lives in code, so `sky.toml` stays lean and packaging sits next to the app.
Declare an optional top-level `bundle` binding with the `Std.Bundle` `withX`
builder:

```elm
-- doc-example: skip  (illustrative — init/update/view/subscriptions elided)
module Main exposing (main, bundle)

import Std.App as App
import Std.Bundle as Bundle exposing (Bundle)

bundle : Bundle
bundle =
    Bundle.default                          -- name = project dir, platform icon
        |> Bundle.withId "com.acme.notes"   -- YOUR reverse-DNS id (a domain you own)
        |> Bundle.withIcon "assets/icon.png"
        |> Bundle.withVersion "2.3.0"

appDef =
    App.app { init = init, update = update, view = view, subscriptions = subscriptions }
        |> App.withNotFound ()

main =
    App.run appDef
```

`sky build --target …` reads those `withX` values *from the source* (no runtime
eval, no `sky.toml`) to fill the generated iOS `Info.plist`, the Android manifest
(`package` + `versionName` + `versionCode`), and the desktop window title.

| `withX`       | Default (when unset)              | Maps to |
|---------------|-----------------------------------|---------|
| `withName`    | project directory name            | CFBundleDisplayName · `android:label` · desktop title |
| `withId`      | `sky.spa.<sanitised-dir-name>` (dev) | CFBundleIdentifier · Android `package` |
| `withVersion` | `1.0`                             | CFBundleShortVersionString · `android:versionName` |
| `withBuild`   | `1`                               | CFBundleVersion · `android:versionCode` (raise it for each store upload) |
| `withIcon`    | platform default icon             | app icon — a source PNG, relative to the app's directory, rendered into the iOS AppIcon set + Android mipmaps (needs macOS `sips`); an iOS release also compiles it into `Assets.car`; a missing file stops the build |
| `withEncryption` | left out (App Store Connect asks each build) | `ITSAppUsesNonExemptEncryption` (iOS only) |

Rules:

- **A `bundle` binding is optional.** With none, a `--target` build still
  packages, under the dev-default id and the directory name.
- **`withId` must be reverse-DNS** — two or more dot-separated segments, each
  starting with a letter (e.g. `com.example.myapp`). A malformed id fails the
  build rather than shipping under a wrong identifier. The dev default works for
  local / simulator / sideload, and every `--target` build prints a note that a
  real id (tied to a domain you own) is required before a store submission.
- **The executable / `.app` basename** is the capitalised last `id` segment
  (`com.acme.notes` → `Notes`), because the display name may contain spaces or
  emoji the filesystem and Swift/Java toolchains reject.
- `--target` **composes with the auto-split**: `sky build --target ios
  src/Main.sky` on a `Std.App` entry (or a low-level `Spa.app`) splits and builds
  the frontend for that shell (the backend native alongside). For a
  **client-only** app it runs on the project directly. (The explicit
  `sky spa-split … --target` form still works if you keep the split trees at a
  chosen path.)

Full API: `sky doc Std.Bundle`.

Permissions, entitlements and store builds are in `docs/skyapp/native.md`:
`--target ios` builds for the simulator and `--target android` signs with the
debug keystore, and `sky package --release --target mobile:ios|mobile:android|desktop:mac`
makes the signed store artefact (`--upload testflight` sends an iOS build to
App Store Connect).

> Roadmap: per-platform overrides and a `Bundle.assetBytes` reader (bytes, not
> just a URL).

---

## Precedence

Configuration values resolve in this order (highest priority
first):

1. **System environment variables** (`export VAR=…`, Docker
   `ENV`, k8s, CI vars).
2. **`.env` file** in the working directory (auto-loaded at
   startup; never overrides existing env vars).
3. **Explicit builder calls in code** — on a `Std.App` entry,
   `App.withConfig (App.WebConfig { App.webDefaults | port = 8000, … })`
   and `App.withBase …`; on the low-level runtimes, the underlying
   `Live.withPort` / `Live.withStore` / `Live.withStorePath` /
   `Live.withIdleEvict`.
   A `WebOpts` field left at its `webDefaults` value is NOT a builder
   call: `port = -1` (the default) means "not set", and `csrf = True` (the
   default) leaves the switch to the layers below. So `[live] port` applies
   to a `Std.App` web app that does not set a port.
4. **`sky.toml`** defaults (compiled into the binary's
   `init()`; only set when the corresponding env var is unset).
5. **Hardcoded runtime fallbacks** (e.g. port `8080`, TTL `30m`).

Standard godotenv / Docker convention: production deployments
always win over `.env` and `sky.toml` so you can override
settings without editing files.

Layers 1, 2 and 4 share an environment-variable NAME, but only
layer 1 lives in the process environment. The `sky.toml` defaults
the generated `init()` seeds, the `withX` values of a `config`
binding and the values the runtime derives for itself (the
`--embed` DSN, the embedded console's settings) go into an
in-process table (`runtime-go/rt/procenv`). Every read inside the
program sees the operator's value first, else the program's own,
so a `sky.toml`-derived default never counts as "the operator set
this". The one rule, spelled out:

> **operator env (shell or `.env`) → `withX` builder call →
> seeded default (`sky.toml` / compiler) → hardcoded fallback**

So an operator can always override the binary without a rebuild,
and an explicit `withX` call in code always beats the `sky.toml`
seed while still losing to the operator.

### Security settings: code first *(v0.33.0)*

The rule above has one exception. For a limit or a security control, the
builder in code is the authority. An environment variable may only lower a
limit or turn a security control on. A value that asks for more is ignored and
logged once, and the code value or the default stays. Weakening is code only.
There are no `sky.toml` keys for these settings.

| Variable | Since v0.33.0 |
|---|---|
| `<PREFIX>_CSP` | `strict` is accepted. `off`, `none`, `false`, `0` are ignored. `App.withCsp Csp.off` is the code way. |
| `<PREFIX>_CSRF` | `on` turns CSRF on. `off` is ignored, and so is `[security] csrf` (with a build warning). `Sky.Config.withCsrf False` is the code way. |
| `<PREFIX>_LIVE_FRAME_ANCESTORS` | Ignored. Use `App.withFrameAncestors`. |
| `<PREFIX>_LIVE_SESSION_TRANSPORT` | Ignored. Use `App.withSessionTransport`. |
| `SKY_CONSOLE_EMBED_ORIGIN` | Not read. Use `App.withConsoleEmbedOrigin`. |
| `SKY_CONSOLE_TOTP_SECRET` | The base32 TOTP secret of the console's token sign-in (v0.34.0). Optional: when set, the token sign-in asks for an authenticator code too. Without it the token alone signs in, and in production the startup report and `sky audit --posture` recommend it or `SKY_CONSOLE_AUTH=oidc`. |
| `SKY_CONSOLE_OIDC_ISSUER`, `SKY_CONSOLE_OIDC_CLIENT_ID` | The console's OpenID Connect provider when the code has no `App.withConsoleOidc` (the hub). |
| `SKY_CONSOLE_OIDC_CLIENT_SECRET` | The client secret of a confidential OIDC client. Optional. |
| `SKY_CONSOLE_OPERATORS` | Comma list of OIDC subjects or emails with the operator role, when the code has no `App.withConsoleOperators`. |
| `SKY_CONSOLE_IDLE_TIMEOUT` | May only shorten the console's 15-minute idle timeout (whole minutes). |
| `SKY_AUDIT_PATH` | Unset (the default, v0.34.2): the runtime's own audit events (the Sky Console, Std.Auth) go to stdout as JSON lines (`"event":"audit"`) when no `Audit.install` names a log, and no file or table is written. Set: they go to this JSON Lines file instead, rotated at `SKY_AUDIT_MAX_MB` and keeping `SKY_AUDIT_KEEP` older files. A path the process cannot write fails each audited action, naming the fix. |
| `SKY_AUDIT_MAX_MB` | The size in MB at which an audit JSON Lines file rotates, when the code sets no `Audit.withRotation` (default 64; 1 to 1048576, else `InvalidSetting` naming the variable). |
| `SKY_AUDIT_KEEP` | The number of rotated audit files kept (`path.1` is the newest), when the code sets no `Audit.withRotation` (default 5; 1 to 1000, else `InvalidSetting` naming the variable). |
| `SKY_AUDIT_RETENTION_DAYS` | The days of events an `Audit.store` table keeps, when the code sets no `Audit.withRetention` / `Audit.keepForever` (default 400; 1 to 36500, else `InvalidSetting` naming the variable). Older rows are deleted in batches in the background, after a signed checkpoint that `Audit.verify` starts from. |
| `SKY_CONSOLE_HUB_TLS_INSECURE` | Deleted. A set value is named in the start-up report. |
| `<PREFIX>_ALLOWED_HOSTS` | `*` is refused. Names and `*.domain` patterns still add hosts. |
| `<PREFIX>_PUBLIC_URL` | One exact `https` origin. A list, `http://`, a path or a wildcard is refused. |
| `<PREFIX>_HSTS` | `subdomains` adds `includeSubDomains`. Any other value, `off` included, is ignored. |
| `<PREFIX>_TRUSTED_PROXIES`, `<PREFIX>_TRUSTED_PROXY_HOPS` | May only narrow the code value. Refused when the code opens no trust (no non-empty `App.withTrustedProxies` and no `withTrustedProxyHops` above 0). Env hops must be 1 to the code's hop count (above 0); `0` is refused. A range wider than /8 (IPv4) or /16 (IPv6) is refused (`0.0.0.0/0`, `::ffff:0.0.0.0/96`, `0.0.0.0/1`). |
| `<PREFIX>_LIVE_TTL` | May only shorten the session TTL (`Live.withTtl` or the `WebConfig` `ttl` field, else `[live] ttl`, else 30 min). A longer value, `0` and a value that does not parse are refused and logged. |
| `<PREFIX>_LIVE_IDLE_EVICT` | May only shorten the idle window (`Live.withIdleEvict`, else 5 min). `0` / `off` and a longer window are refused; turning it off is code only. |
| `SKY_HTTP_CLIENT_TIMEOUT` | May only shorten the outbound timeout (`Http.withTimeout`, else 30 s). A longer value, `0` and a negative value are refused. |
| `SKY_CONSOLE_HUB_MAX_PAYLOAD` | May only lower the hub's payload cap (`sky console-serve --max-payload BYTES`, else 4 MiB). A larger value is refused and logged. |
| `SKY_CONSOLE_TOKEN`, `SKY_ADMIN_TOKEN` (`SKY_METRICS_TOKEN`, `SKY_CONSOLE_TOKEN_SECRET`), `SKY_CONSOLE_HUB_TOKEN`, `SKY_INGEST_TOKEN`, `SKY_CONSOLE_INTERNAL_TOKEN`, `SKY_AI_SERVE_TOKEN` | A value under 32 bytes stops a production process at start (the message names the variable, never the value; a custom `[env]` prefix is checked too). The `sky console-serve` hub refuses a short hub token. Unset, the ingest and internal tokens are minted per boot. Make one with `openssl rand -hex 32`. |
| `SKY_EMAIL_ENDPOINT_RESEND`, `_SENDGRID`, `_SES` | Test overrides. A production process refuses to start with one set, and ignores them. |
| `SKY_HTTP_STREAM_HEADER_TIMEOUT` | May only shorten the first-header wait of `Http.Stream.open`, which is the request's `Http.withTimeout` (30 s from `defaultRequest`). A longer value, `0` and a negative value are refused. |
| `<PREFIX>_MAX_BODY_BYTES`, `<PREFIX>_MAX_UPLOAD_BYTES`, `<PREFIX>_LIVE_MAX_BODY_BYTES` | May only lower the limit. |
| `<PREFIX>_ADMISSION_RPC_LIMIT`, `<PREFIX>_ADMISSION_API_LIMIT` | May only lower the code limit, or set one where the code sets none. |
| `SKY_HTTP_READ_HEADER_TIMEOUT`, `_READ_TIMEOUT`, `_WRITE_TIMEOUT`, `_IDLE_TIMEOUT` | May only shorten the timeout. A longer value, `0` and a negative value are refused. A value under 1 s is raised to 1 s. `App.withServerTimeouts` sets a longer one. |
| `<PREFIX>_RECURSION_LIMIT` | May only lower the depth limit. `App.withRecursionLimit` raises the stack budget. |
| `SKY_HTTP_EGRESS` | `public` turns the outbound address check on, `origins` turns strict mode on (`App.withOriginsOnly`), and `public,origins` both. Nothing turns either off. |
| `<PREFIX>_TELEMETRY_URL`, `<PREFIX>_TELEMETRY_CLIENT_IP`, `<PREFIX>_TELEMETRY_QUERY_KEYS` | May only narrow the code value. |
| `<PREFIX>_LIVE_REVOCATION_CACHE_TTL` | May only lower the window. |
| `<PREFIX>_AUTH_LOGIN_MAX_ATTEMPTS` | May only lower the default sign-in limit. |
| `<PREFIX>_SESSION_STATE_MAX_BYTES` | May only lower the size limit of one `Std.Session` record (`Session.withMaxBytes`, default 16384 bytes of JSON). A larger value is logged once and ignored. See `docs/skyspa/session-state.md`. |
| `SKY_WEBVIEW_DEBUG` | `1` opens the web inspector only outside production. |
| `SKY_TEST_MODE`, `SKY_TEST_CLOCK_MS`, `SKY_TEST_SEED`, `SKY_TEST_MOCKS_DIR`, `SKY_TEST_LOG_CAPTURE`, `SKY_EMAIL_DRY_RUN`, `SKY_LEAK_PROBE_TOKEN`, `SKY_SPA_FORGE_EFFECTS` | Test seams. A production process with one of them set refuses to start (exit 1) and names it. |

**Child processes inherit only the operator's layer.** A process
started with `Process.spawn` / `Process.run` (or by any Go
library) inherits the process environment, which holds only what
the operator set (and what the program set with `System.setenv`).
So a Sky program started by another Sky program uses its OWN
`sky.toml` and builder settings, and an operator's
`SKY_LIVE_PORT` still reaches it as an operator override. Before
v0.27.7 the parent's seeded `SKY_LIVE_PORT=8000` leaked into the
child, ranked there as the operator's choice, and the child bound
the parent's port. A Go FFI dependency that reads `os.Getenv`
itself sees only the operator's layer too; pass it a value from
Sky (`System.getenvOr "DATABASE_URL" ""`) when it needs one.

---

## Typed config in code — `Sky.Config`

The cross-cutting settings above (`[log]`, `[database]`, `[live] store`,
`[jobs]`, `[security] csrf`, telemetry) can also be declared **in Sky**, as a
top-level `config` binding the compiler discovers the way it discovers `main`:

```elm
-- doc-example: skip  (illustrative fragment; `main` is elided)
module Main exposing (main, config)

import Sky.Config as Config exposing (LogFormat(..), LogLevel(..), Database(..))

config : Config.Config
config =
    Config.default
        |> Config.withLog Json Warn
        |> Config.withDatabase (Postgres "postgres://localhost/app")
        |> Config.withSessions Config.SharedWithDatabase

main =
    ...
```

Each `withX` value is an ADT, so `store = "postgress"` becomes a compile error
rather than a runtime fallback to memory. A `withX` value beats the legacy
`sky.toml` seed and still loses to the operator's environment — the **same one
precedence rule** as everything else (operator env → `withX` → `sky.toml` seed →
fallback). Where a setting has both a `Sky.Config.withX` and a more-specific
`Live.withX` (only the session store — `withSessions` vs
`Live.withStore`/`withStorePath`), the app-shape `Live.withX` wins.

`LogLevel` has a constructor named `Error`, which is also the name of the
Prelude's `Error`. After `exposing (LogLevel(..))`, a bare `Error` is a
compile error, `[E1017]` (see
[E1017-constructor-clash.md](errors/E1017-constructor-clash.md)). Write
`Config.Error` for the log level. For the Prelude's `Error`, import
`Sky.Core.Error as E` and write `E.Error`. The import alone is fine: a module
that uses only `Info` or `Warn` needs no change.

The full surface — `default`, `withLog`, `withDatabase`, `withSessions`,
`withJobs`, `withCsrf`, `withTelemetry`, `withLiveBroker`, and the strategy
ADTs — is the live API: **`sky doc Sky.Config`** (generated from source, never
drifts). The design
of record is [config-architecture.md](tooling/config-architecture.md).

> Console / telemetry **tokens** are deliberately NOT builders — a secret
> belongs to the deployment, not the source — so `withTelemetry` carries only
> the OTLP endpoint; the tokens stay operator-owned environment.

### Migrating a legacy `sky.toml` — `sky config migrate`

When a build or run finds legacy runtime keys in `sky.toml`, the compiler prints
a migration LIST (moved / removed / changed), self-extinguishing once the keys
are gone. `sky config migrate` rewrites them into a typed `config` binding:

```bash
sky config migrate            # rewrite sky.toml → typed config, in place
sky config migrate --dry-run  # show the diff, write nothing
sky config migrate --check    # exit non-zero if legacy runtime keys remain (CI gate)
```

`--check` and `--dry-run` are mutually exclusive. Both the build-time hint and
the verb derive from the same migration table, so what the hint names is exactly
what the verb rewrites. See [CLI reference](tooling/cli.md#sky-config-migrate).

---

## Tooling

- `sky init [name]` — scaffolds `sky.toml` with sensible defaults.
- `sky add github.com/foo/bar` — adds a Go dep + version pin.
- `sky remove <pkg>` — removes a Go dep cleanly.
- `sky install` — re-resolves deps and regenerates missing bindings.
- `sky update` — bumps deps to latest within their semver constraints.

`sky.toml` is hand-editable any time — the compiler re-reads it on
every build.
