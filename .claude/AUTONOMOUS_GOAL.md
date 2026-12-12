# Autonomous goal: stable line, steps 1 and 2 (verbatim, set 2026-12-10)

Branch `feat/stable-line-1-2`, from `docs/cli-command-grouping` (b2d3e9be6, on `main` at 9d6f3036a).

> make those changes then implement e2e for 1+2

"Those changes": the CLI grouping rules (docs/tooling/cli.md, AGENTS.md) and the
renamed evidence commands in #398 to #405. Done in b2d3e9be6 and the issue edits.

"1+2" are steps 1 and 2 of the path to a stable line for global production apps:

Step 1, stop regressions:
- #418 release gate: no breaking change in a patch
- #422 panic class list generated from code, docs checked against it
- #373 build memory: the Go leg of the generated main package
- #206 LSP picks up library export changes without a restart
- #284 stability and semver policy
- #292 stability tiers: stable and experimental modules

Step 2, soundness and supply chain:
- #229 typed instantiation of polymorphic defs (doc 14 R12)
- #230 typed kernel entry points for kernel returns (doc 14 R5)
- #419 soundness statement, checked against coerce_floor.golden
- #399 `sky doc --evidence sbom`
- #400 `sky audit --vex` and `--licences`
- #401 `sky audit --posture` and `sky doc --evidence posture`
- #408 `sky upgrade` and install.sh verify the provenance attestation
- #409 signing, notarisation, SLSA statement
- #415 TLS to PostgreSQL and Redis
- #410 `Std.Audit`
- #411 `Std.Auth` TOTP and WebAuthn
- #412 Sky Console MFA, OIDC, roles, audit per action
- #421 a second maintainer or external reviewer

Each item is done when its issue's "Done when" holds, with a regression test or
gate and the docs, README, AGENTS.md and templates updated. No tag without the
user's OK.
