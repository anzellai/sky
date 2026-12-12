#!/usr/bin/env bash
#
# Sigstore keyless signing of the release assets (#409), and the check of
# every signature before the release is published (#408).
#
#   release-signatures.sh sign <dir>
#       Sign every file in <dir> with cosign keyless signing and write
#       <file>.sigstore.json (a Sigstore bundle v0.3) next to it. Runs in the
#       release job: cosign takes the job's GitHub OIDC token (`id-token:
#       write`), Fulcio issues a 10-minute certificate for the workflow
#       identity, and Rekor logs the signature. No key is stored anywhere.
#       The signing config is pinned (.github/sigstore/signing-config.json, the
#       public-good config with the Rekor v1 log), so the bundle format does
#       not change under the release when the public-good default moves.
#
#   release-signatures.sh verify <dir> <tag> <sky-binary>
#       Check every signature before anything is published:
#       1. every asset has a bundle, and every bundle an asset;
#       2. cosign verify-blob of each asset against the expected identity
#          (release.yml of anzellai/sky at refs/tags/<tag>) and issuer
#          (token.actions.githubusercontent.com);
#       3. the check `sky upgrade` makes (`sky __verify-release-signature`,
#          from the archive just built) and the openssl check of install.sh,
#          both on checksums.txt, so a bundle the user's tools would refuse
#          fails the release instead of every install;
#       4. falsifiers: a tampered archive, a tampered checksums.txt and the
#          identity of another tag must each be refused by every checker.
#
# cosign is pinned by version and SHA-256 in scripts/ci/supply-chain.sh.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ISSUER="https://token.actions.githubusercontent.com"
REPO_URL="https://github.com/anzellai/sky"

die() { echo "::error::release-signatures: $*" >&2; exit 1; }

cosign_bin() {
  local tools
  tools="$(bash "$ROOT/scripts/ci/supply-chain.sh" tools cosign | tail -1)"
  [ -x "$tools/cosign" ] || die "cosign was not installed"
  echo "$tools/cosign"
}

identity() { echo "$REPO_URL/.github/workflows/release.yml@refs/tags/$1"; }

cmd_sign() {
  local dir="$1" cosign f n=0
  cosign="$(cosign_bin)"
  for f in "$dir"/*; do
    case "$f" in *.sigstore.json) continue ;; esac
    [ -f "$f" ] || continue
    "$cosign" sign-blob --yes \
      --signing-config "$ROOT/.github/sigstore/signing-config.json" \
      --bundle "$f.sigstore.json" "$f" >/dev/null
    echo "signed $(basename "$f")"
    n=$((n + 1))
  done
  [ "$n" -gt 0 ] || die "nothing to sign in $dir"
}

# cosign_verify <cosign> <file> <bundle> <identity>
cosign_verify() {
  "$1" verify-blob --bundle "$3" --certificate-identity "$4" \
    --certificate-oidc-issuer "$ISSUER" "$2" >/dev/null 2>&1
}

# install_sh_verify <file> <bundle> <tag>: the openssl checker of install.sh.
install_sh_verify() {
  local lib work file="$1" bundle="$2" version="${3#v}"
  work="$(mktemp -d)"
  # Everything above `main "$@"`: install.sh's definitions, nothing run.
  lib="$(sed '$d' "$ROOT/install.sh" | sed 's/^set -e$//')"
  local rc=0
  (
    # install.sh is POSIX sh run without -u or pipefail; its argument loop
    # must see no arguments.
    set +euo pipefail
    set --
    TMPDIR="$work"
    eval "$lib"
    # shellcheck disable=SC2034 # read by install.sh's functions
    REPO=anzellai/sky
    # shellcheck disable=SC2034
    VERSION="$version"
    verify_bundle_openssl "$file" "$bundle"
  ) || rc=$?
  rm -r "$work"
  return "$rc"
}

cmd_verify() {
  local dir="$1" tag="$2" sky="$3" cosign f id bad=0 work
  cosign="$(cosign_bin)"
  id="$(identity "$tag")"
  [ -x "$sky" ] || die "no sky binary at $sky"
  [ "$(tail -1 "$ROOT/install.sh")" = 'main "$@"' ] || die "install.sh no longer ends with main \"\$@\""

  # 1. Pairs.
  for f in "$dir"/*; do
    case "$f" in
      *.sigstore.json) [ -f "${f%.sigstore.json}" ] || { echo "::error::$f has no asset"; bad=1; } ;;
      *) [ -f "$f.sigstore.json" ] || { echo "::error::$f has no bundle"; bad=1; } ;;
    esac
  done
  [ -f "$dir/checksums.txt.sigstore.json" ] || { echo "::error::checksums.txt has no bundle"; bad=1; }
  [ "$bad" = 0 ] || die "the asset and bundle set do not pair up"

  # 2. cosign, every asset, the expected identity and issuer.
  for f in "$dir"/*; do
    case "$f" in *.sigstore.json) continue ;; esac
    if cosign_verify "$cosign" "$f" "$f.sigstore.json" "$id"; then
      echo "verified $(basename "$f") ($id)"
    else
      echo "::error::$(basename "$f"): the signature does not verify for $id"
      bad=1
    fi
  done
  [ "$bad" = 0 ] || die "a release signature does not verify"

  # 3. The checkers users run.
  "$sky" __verify-release-signature "$tag" "$dir/checksums.txt" "$dir/checksums.txt.sigstore.json" \
    || die "sky upgrade's checker refuses checksums.txt"
  install_sh_verify "$dir/checksums.txt" "$dir/checksums.txt.sigstore.json" "$tag" \
    || die "install.sh's openssl checker refuses checksums.txt"
  echo "sky upgrade and install.sh accept checksums.txt"

  # 4. Falsifiers: each checker must refuse a tampered file and another tag.
  work="$(mktemp -d)"
  local archive
  archive="$(find "$dir" -maxdepth 1 -name 'sky-linux-x64.tar.gz' | head -1)"
  [ -n "$archive" ] || die "no sky-linux-x64.tar.gz to tamper with"
  cp -f "$archive" "$work/tampered.tar.gz"
  printf '\0' >> "$work/tampered.tar.gz"
  cp -f "$dir/checksums.txt" "$work/checksums.txt"
  printf '%064d  evil.tar.gz\n' 0 >> "$work/checksums.txt"
  local other
  other="$(identity v0.0.0)"
  if cosign_verify "$cosign" "$work/tampered.tar.gz" "$archive.sigstore.json" "$id"; then
    die "falsifier: cosign accepted a tampered archive"
  fi
  if cosign_verify "$cosign" "$archive" "$archive.sigstore.json" "$other"; then
    die "falsifier: cosign accepted the identity of another tag"
  fi
  if "$sky" __verify-release-signature "$tag" "$work/checksums.txt" "$dir/checksums.txt.sigstore.json" 2>/dev/null; then
    die "falsifier: sky accepted a tampered checksums.txt"
  fi
  if "$sky" __verify-release-signature v0.0.0 "$dir/checksums.txt" "$dir/checksums.txt.sigstore.json" 2>/dev/null; then
    die "falsifier: sky accepted the identity of another tag"
  fi
  if install_sh_verify "$work/checksums.txt" "$dir/checksums.txt.sigstore.json" "$tag" >/dev/null; then
    die "falsifier: install.sh accepted a tampered checksums.txt"
  fi
  if install_sh_verify "$dir/checksums.txt" "$dir/checksums.txt.sigstore.json" v0.0.0 >/dev/null; then
    die "falsifier: install.sh accepted the identity of another tag"
  fi
  rm -r "$work"
  echo "falsifiers: a tampered archive, a tampered checksums.txt and another tag are refused"
}

case "${1:-}" in
  sign) [ $# -eq 2 ] || die "usage: sign <dir>"; cmd_sign "$2" ;;
  verify) [ $# -eq 4 ] || die "usage: verify <dir> <tag> <sky-binary>"; cmd_verify "$2" "$3" "$4" ;;
  *) die "usage: release-signatures.sh sign <dir> | verify <dir> <tag> <sky-binary>" ;;
esac
