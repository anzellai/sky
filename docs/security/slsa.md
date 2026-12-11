# SLSA build level

This page states the [SLSA v1.0](https://slsa.dev/spec/v1.0/levels) build
level that Sky releases meet, the evidence for it, and what Sky does not meet.
It covers the release assets (the `sky` archives, the SBOMs and
`checksums.txt`) and the Docker image `anzel/sky`. How to verify a release is
in [README.md](README.md#supply-chain-verification).

## Summary

| Requirement | Level | Sky |
|---|---|---|
| Provenance exists | Build L1 | Met |
| Provenance is generated and signed by a hosted build platform | Build L2 | Met |
| The build platform is hardened, and the provenance cannot be forged by the build | Build L3 | **Not met** |

**Sky meets SLSA Build Level 2.** It does not meet Build Level 3.

## Evidence for Build L1 and L2

**Provenance exists for every asset.** The `release` job of
`.github/workflows/release.yml` runs `actions/attest-build-provenance` with
`subject-path: release/*`, after `checksums.txt` is written and before the
release is published. Every archive, every SBOM and `checksums.txt` therefore
has a provenance statement of the type `https://slsa.dev/provenance/v1`. It
names the workflow, the commit, the tag and the run. The Docker image has the
same attestation for its pushed digest (the `docker` job), and BuildKit's own
provenance in the image index (`provenance: mode=max`).
`rust/crates/xtask/tests/e2e_scripts_are_gated.rs`
(`the_release_job_attests_the_published_assets`) fails the build if the step is
removed or moved after the publish step.

```bash
gh attestation verify sky-linux-x64.tar.gz -R anzellai/sky \
  --predicate-type https://slsa.dev/provenance/v1
gh attestation verify oci://index.docker.io/anzel/sky:<version> -R anzellai/sky
```

**A hosted build platform.** Every job that builds or publishes a release runs
on a GitHub-hosted runner (`ubuntu-latest`, `ubuntu-24.04-arm`,
`macos-latest`, `windows-latest`). No job in `release.yml` uses a self-hosted
runner. Each job starts on a fresh virtual machine.

**The provenance is signed with the workflow's identity.** The attestation is
signed through Sigstore with a short-lived Fulcio certificate issued for the
workflow's GitHub OIDC token, and recorded in the Rekor transparency log. No
signing key is stored. `gh attestation verify` checks the signature, the
repository and the workflow.

**The assets are signed as well.** Since the first release after v0.33.3, the
`release` job also signs every asset with cosign keyless signing and publishes
`<asset>.sigstore.json` next to it (`scripts/ci/release-signatures.sh`, #409).
The signing identity is
`https://github.com/anzellai/sky/.github/workflows/release.yml@refs/tags/<tag>`
and the issuer is `https://token.actions.githubusercontent.com`. Before
anything is published, the same job checks every signature against that
identity with `cosign verify-blob`, checks `checksums.txt` with the checkers
`sky upgrade` and `install.sh` run, and requires a tampered archive, a tampered
`checksums.txt` and the identity of another tag to be refused.
`sky upgrade` and `install.sh` check the signature of `checksums.txt` before
they install anything (#408, see
[README.md](README.md#upgrades-and-installs-check-the-signature)). The
`openssl` path of `install.sh` verifies Rekor's signed entry timestamp with the
pinned Rekor key and checks the Fulcio certificate at the time Rekor logged
the signature. The `Dockerfile` checks the same signature with a pinned cosign
in its build stage before it unpacks the archive. The one exception is the
release gate's image build (`gate-image`), which runs before the assets are
signed: it skips the signature check through a build argument that the
`Dockerfile` accepts only with a loopback base URL, and keeps the checksum
check.

**The pinned tools.** cosign 3.1.6 is pinned by version and SHA-256 in
`scripts/ci/supply-chain.sh`, like every scanner. Every action in the release
workflow is pinned to a commit SHA. The Rust toolchain is pinned in
`rust/rust-toolchain.toml`, zig by the SHA-256 of its wheel, cargo-zigbuild by
version with its lockfile, and every crate by `rust/Cargo.lock` (`--locked`).

**The full gate suite runs first.** `release: needs:` lists every gate job,
including `gate-supply-chain`, `gate-codeql` and `gate-image`
(`rust/crates/xtask/tests/workflows_parse.rs` fails the build if one drops
out). A red gate means no release.

## What Sky does not meet

**Build L3: the provenance is not isolated from the build.** SLSA Build L3
needs the signing material to be out of reach of the steps that the build
runs, so that a compromised build step cannot forge provenance. In Sky's
release workflow, the attestation and signing steps run in the same job as
other workflow steps (download of the build artifacts, the release notes
script), and that job holds the `id-token: write` permission. A compromised
step in that job could request a token and sign other bytes with the release
identity. GitHub's route to L3 is to build and attest inside a reusable
workflow that the caller cannot change. Sky does not do that today.

**Build L3: the build legs restore a shared cache.** The `build` job restores
the Rust build cache that the main branch saved (`Swatinem/rust-cache`, with
`save-if: false` on a tag, so a tag run never writes it). A cache written by a
workflow on the main branch is an input to the release build that the
provenance does not name. L3 asks for builds that a cache from another run
cannot influence.

**The build artifacts cross a job boundary.** The archives are built in the
`build` job and signed in the `release` job, passed through
`actions/upload-artifact`. The provenance and the signatures cover the files
the `release` job received, not the build steps that made them.

**The source track.** SLSA v1.0 has no source levels, and Sky makes no claim
about the source track of later SLSA versions. Branch protection and the tag
preflight (`scripts/preflight-tag.sh`) are in place, but they are not assessed
against a SLSA source level here.

**Platform code signing.** The macOS binaries are not notarised by Apple, and
the Windows binary has no Authenticode signature. Both need certificates that
Apple or a certificate authority issue after an identity check. They are not
part of SLSA, and are deferred (#409).

## Reproducible builds

SLSA v1.0 does not require a reproducible build. Sky checks the part of it
that the toolchain allows.

**What is checked: `sky-linux-x64`, two builds, the same bytes.** The release
job `gate-reproducible-build` (in `release: needs:`) checks out the same commit
at another path, builds `sky` for `x86_64-unknown-linux-gnu` with the script
the `build` job uses (`scripts/ci/build-release-sky.sh`), restores no build
cache, and requires the SHA-256 of the binary in the shipped
`sky-linux-x64.tar.gz`. A difference stops the release. What makes the bytes
equal:

- the toolchain is pinned (`rust/rust-toolchain.toml`), the crates by
  `rust/Cargo.lock` (`--locked`), zig and cargo-zigbuild by version and hash
  (`scripts/ci/install-zigbuild.sh`);
- a release build embeds no commit and no time (`SKY_GIT_REV=""`,
  `rust/crates/sky/build.rs`), and the embedded asset trees are fingerprinted
  by their content (`rust/crates/ffi/build.rs`);
- `--remap-path-prefix` maps the checkout, `CARGO_HOME` and `RUSTUP_HOME` to
  fixed names, so no path of the build machine reaches the panic messages or
  the DWARF debug information;
- the C and assembly that zig compiles while it links (the glibc start files
  and libunwind) get the same mapping through clang's `CCC_OVERRIDE_OPTIONS`:
  a fixed compilation directory (`/build/sky/rust`) and `-ffile-prefix-map`
  for the checkout, `CARGO_HOME` and zig's own directory. rustc's flag does
  not reach those files, and before this mapping their `DW_AT_comp_dir` was
  the checkout path (release run 48781804221: the rebuild was 80 bytes
  longer). Each build starts with an empty zig cache;
- lld writes the build id from the content.

**What is not checked, and why.**

- **`sky-linux-arm64`** is built the same way on an arm64 runner. The gate
  builds the x64 binary only, to keep one extra cache-cold build per release.
- **`sky-darwin-arm64`.** Measured on 2026-12-11 (macOS arm64, the pinned
  1.99.1 toolchain, two checkouts at different paths, the same
  `--remap-path-prefix` flags): the two binaries differ in 403,098 bytes and in
  size. Apple's linker writes a debug map into the binary: an `N_OSO` symbol
  with the absolute path of every object file it linked, in the target
  directory. `--remap-path-prefix` is a rustc flag and does not reach those
  linker records. The `LC_UUID` load command and the ad-hoc code signature are
  computed over the whole file, so they differ too. With the debug map
  removed (`strip -S`), only 49 bytes differ: the UUID and the code signature
  hashes that cover it. The code and the data are the same. The build is
  therefore reproducible only from the same path on macOS, and the gate does
  not check it.
- **`sky-windows-x64.exe`.** Not measured, and not checked.
- **`sky-ffi-inspect`** (Go, in each archive) is not checked.
