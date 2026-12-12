# Stability and semver policy

This page says what a Sky version number promises, which parts of Sky are
public, how a public part changes, and which modules the promise does not
cover yet. It is the policy the v1 lock (#227) enforces. Until v1.0.0,
[`VERSIONING.md`](../../VERSIONING.md) states the 0.x rules that apply today,
and the 1.x promises on this page apply from v1.0.0.

**Status: adopted (2026-12-11).** This is the project's stability and semver
policy (#284). One rule is enforced by a gate today because `VERSIONING.md`
already stated it for the 0.x line: a patch release carries no breaking change
(see [Patch](#2-semver-policy)). The v1 lock (#227) adds gates for the rest.

## 1. No public change without a deprecation path and a migration note

The **public surface** is:

- every exported stdlib name and type (`sky doc --list`, `sky doc <Module>`),
- every CLI verb and flag (`docs/tooling/cli.md`),
- every `sky.toml` key and every `SKY_*` environment variable
  (`docs/sky-toml.md`),
- every diagnostic code (`docs/errors/`).

A change to a public item needs all three of these:

- a deprecation that the compiler or the CLI reports as a warning, and that
  names the replacement,
- at least one minor release in which the old form and the new form both work,
- an entry in `docs/migration/vX.Y.md` that says what to change and why.

A public item is removed only in a major release.

## 2. Semver policy

- **Major** (`X.0.0`) removes or changes a public item, changes the meaning of
  a program that compiled before, or raises the floor of a supported platform.
- **Minor** (`X.Y.0`) adds public items, adds deprecations, and adds
  diagnostics for code that was already wrong at run time.
- **Patch** (`X.Y.Z`) holds bug fixes, security fixes, performance work and
  docs. A patch never needs a change to user code. The one exception is a fix
  where the old behaviour was a soundness bug (a silent wrong answer, an
  unclassified panic). Then the CHANGELOG section puts the change under a
  `Migration` heading that says why the old behaviour was a bug.

**Enforced.** The release workflow runs `xtask patch-semver` before it builds
anything. It refuses a patch tag whose `CHANGELOG.md` section has a heading
that says "Breaking" (`rust/crates/xtask/src/patch_semver.rs`, #418). A
breaking change goes in the next minor (before v1) or the next major (from
v1).

**Cadence until v1.** At most one minor release a month. Patches carry fixes
only. This lets a production team stay on one minor line and take every patch
without a code change. The cadence is a release rule, not a gate.

## 3. What is stable in the emitted program and the runtime

**Stable:**

- the behaviour of a well-typed program, and of the binary `sky build` makes,
- `sky check` ≡ `sky build` (both run `go build` on the emitted Go),
- the same Go, byte for byte, for the same input and compiler version (the
  `repro` gate),
- the Go FFI binding rule: a `sky add` binding returns `Result Error a`,
- the minimum Go toolchain for a 1.x line.

**Stable on the wire and on disk.** A 1.x release reads what any earlier 1.x
release wrote:

- the Sky.Live client and server protocol, across a rolling deploy,
- the Sky.Spa RPC protocol,
- session store records,
- `Std.Durable` journal rows,
- `Std.Db` migration tables,
- `Std.Ai` registry records.

**Not stable.** These are build artefacts, not an API, and can change in any
release: the text of the emitted Go, the Go API of the `rt` runtime package,
and the generated `sky-ffi/` files.

Where well-typed code can still fail at run time, and how an app guards each
case, is in [`docs/security/soundness.md`](../security/soundness.md).

## 4. Every gate green on the release suite

A release (and a merge to `main`) waits for the release workflow
(`.github/workflows/release.yml`). It runs every tier: the T1 to T4 harness
gates, `--verify-falsifiers --all`, the coverage census, the full example
sweep, conformance, the web and e2e tiers, the doc examples and `go test
-race`. No gate job is disabled, and
`rust/crates/xtask/tests/workflows_parse.rs` proves it. `xtask coerce-floor`
shows no increase.

## 5. The docs are complete

Every stdlib module and exported name has a doc comment that `sky doc`
renders. Every diagnostic code has a page. Every `sky.toml` key and `SKY_*`
variable is in `docs/sky-toml.md`. `docs/KNOWN_LIMITATIONS.md` matches the
code at the release.

## 6. Support and patch policy

- The latest 1.x minor gets bug fixes and security fixes.
- The previous minor gets security fixes for six months after the next minor
  ships.
- A Go toolchain or dependency security update ships as a patch.
- Supported platforms: Linux (glibc 2.35 or newer: Debian 12, Ubuntu 22.04,
  RHEL 9) on amd64 and arm64, and macOS on arm64, for the compiler and the
  built app. Windows on amd64 gets the compiler binary. Embedded PostgreSQL
  needs a glibc Linux or macOS host (`docs/skydb/embedded-postgres.md`).

## Stability tiers

Not every module is ready to freeze at the same time. Each stdlib module has
one of two tiers:

- **stable**: covered by everything above.
- **experimental**: not covered by the semver policy. It can change or go in
  any release, a patch included. Use it where you can follow its changes, and
  not to protect production data unless its notes say otherwise.

Each module states its tier in its own source, on the line above its `module`
header:

```elm
-- @stability experimental
module Std.Crypto.Cpace exposing (...)
```

`sky doc <Module>` prints the tier under the module name, and `sky doc --list`
puts the experimental modules in their own group. In an editor, hover the
module name of an `import` to see its tier. A build of an app that imports an
experimental module prints a one-line note at that import. A test
(`every_stdlib_module_declares_a_stability_tier` in
`rust/crates/project/src/doc.rs`) fails when a stdlib module has no tier, and
`the_policy_lists_every_experimental_module` fails when the table below and
the sources disagree.

A module moves from experimental to stable in a minor release, with a
CHANGELOG entry. A stable module never moves back.

## Experimental modules

Every stdlib module not in this table is stable.

| Module | Why it is experimental |
|---|---|
| `Std.Crypto.Cpace` | An implementation of an Internet-Draft (CPace, draft-irtf-cfrg-cpace-21), not an RFC, with no independent security review yet. |
| `Std.Auth.Passkey` | WebAuthn passkeys (v0.34.0). The server half is tested with a software authenticator and the browser half with a virtual authenticator in Chromium, not yet with hardware authenticators on every platform. |
