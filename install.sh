#!/bin/sh
# Sky Language Installer
# Usage: curl -fsSL https://raw.githubusercontent.com/anzellai/sky/main/install.sh | sh
#    or: curl -fsSL ... | sh -s -- --dir ~/.local/bin
#    or: curl -fsSL ... | sh -s -- --version 0.8.1
#    or: curl -fsSL ... | sh -s -- --dir ~/.local/bin --version 0.8.1
#    or: curl -fsSL ... | sh -s -- --insecure-skip-signature   (see below)
#
# Environment variables (alternative to flags):
#   SKY_VERSION       - specific version to install (default: latest)
#   SKY_INSTALL_DIR   - installation directory (default: /usr/local/bin)
#   INSTALL_DIR       - same thing; SKY_INSTALL_DIR wins if both are set
#
# Every download is checked against the release's published checksums.txt
# before anything is installed. A release asset the manifest does not list, or
# whose SHA-256 does not match, is refused.
#
# checksums.txt itself is checked first: it must carry the Sigstore signature
# that only the release workflow (anzellai/sky/.github/workflows/release.yml),
# run for the tag being installed, can make (#408). A changed release (a new
# archive and a checksums.txt that matches it) is refused. The check uses the
# first of these the host has:
#
#   cosign   cosign verify-blob on checksums.txt.sigstore.json
#   gh       gh attestation verify on checksums.txt (needs `gh auth login`)
#   openssl  the same checks as `sky upgrade`, in this script, against the
#            Sigstore trust root pinned below: the certificate chains to the
#            Fulcio root, names the workflow at the tag and GitHub Actions as
#            the issuer, the signature is over checksums.txt, and Rekor's
#            signed entry timestamp verifies (macOS and Linux ship openssl)
#
# SKY_INSTALL_VERIFIER=cosign|gh|openssl picks one; every choice checks the
# signature. --insecure-skip-signature installs with the checksum check only
# (a release from before signing, a mirror without the bundles) and says so
# loudly. It is a flag only: an environment variable cannot turn the check off.
#
# The install directory is CREATED if it does not exist — a fresh macOS, a slim
# container image and many CI runners have no /usr/local/bin — using sudo only
# when the parent is not writable. With no writable target and no sudo, the
# installer falls back to ~/.local/bin rather than failing.
set -e

# Parse arguments. The override is never read from the environment.
SKY_SKIP_SIGNATURE=0
while [ $# -gt 0 ]; do
    case "$1" in
        --dir=*)     SKY_INSTALL_DIR="${1#--dir=}" ;;
        --dir)       shift; SKY_INSTALL_DIR="$1" ;;
        --version=*) SKY_VERSION="${1#--version=}" ;;
        --version)   shift; SKY_VERSION="$1" ;;
        --insecure-skip-signature) SKY_SKIP_SIGNATURE=1 ;;
        *) printf 'error: unknown argument %s\n' "$1" >&2; exit 2 ;;
    esac
    shift
done

REPO="anzellai/sky"
# Where release assets are fetched from: `<base>/v<version>/<asset>`. Tests
# point it at a local file:// fixture; nothing else should need it.
RELEASE_BASE="${SKY_INSTALL_BASE_URL:-https://github.com/$REPO/releases/download}"
# SKY_INSTALL_DIR wins, then INSTALL_DIR, then the default.
INSTALL_DIR="${SKY_INSTALL_DIR:-${INSTALL_DIR:-/usr/local/bin}}"

# The Sigstore public-good trust root the signature check uses (openssl path),
# from targets/trusted_root.json of github.com/sigstore/root-signing: the
# Fulcio CA valid from 2022-04-13 and the Rekor v1 log key. `sky upgrade` pins
# the same three (rust/crates/sky/src/sigstore/; a test keeps them equal).
SKY_FULCIO_ROOT_PEM='-----BEGIN CERTIFICATE-----
MIIB9zCCAXygAwIBAgIUALZNAPFdxHPwjeDloDwyYChAO/4wCgYIKoZIzj0EAwMw
KjEVMBMGA1UEChMMc2lnc3RvcmUuZGV2MREwDwYDVQQDEwhzaWdzdG9yZTAeFw0y
MTEwMDcxMzU2NTlaFw0zMTEwMDUxMzU2NThaMCoxFTATBgNVBAoTDHNpZ3N0b3Jl
LmRldjERMA8GA1UEAxMIc2lnc3RvcmUwdjAQBgcqhkjOPQIBBgUrgQQAIgNiAAT7
XeFT4rb3PQGwS4IajtLk3/OlnpgangaBclYpsYBr5i+4ynB07ceb3LP0OIOZdxex
X69c5iVuyJRQ+Hz05yi+UF3uBWAlHpiS5sh0+H2GHE7SXrk1EC5m1Tr19L9gg92j
YzBhMA4GA1UdDwEB/wQEAwIBBjAPBgNVHRMBAf8EBTADAQH/MB0GA1UdDgQWBBRY
wB5fkUWlZql6zJChkyLQKsXF+jAfBgNVHSMEGDAWgBRYwB5fkUWlZql6zJChkyLQ
KsXF+jAKBggqhkjOPQQDAwNpADBmAjEAj1nHeXZp+13NWBNa+EDsDP8G1WWg1tCM
WP/WHPqpaVo0jhsweNFZgSs0eE7wYI4qAjEA2WB9ot98sIkoF3vZYdd3/VtWB5b9
TNMea7Ix/stJ5TfcLLeABLE4BNJOsQ4vnBHJ
-----END CERTIFICATE-----'
SKY_FULCIO_INTERMEDIATE_PEM='-----BEGIN CERTIFICATE-----
MIICGjCCAaGgAwIBAgIUALnViVfnU0brJasmRkHrn/UnfaQwCgYIKoZIzj0EAwMw
KjEVMBMGA1UEChMMc2lnc3RvcmUuZGV2MREwDwYDVQQDEwhzaWdzdG9yZTAeFw0y
MjA0MTMyMDA2MTVaFw0zMTEwMDUxMzU2NThaMDcxFTATBgNVBAoTDHNpZ3N0b3Jl
LmRldjEeMBwGA1UEAxMVc2lnc3RvcmUtaW50ZXJtZWRpYXRlMHYwEAYHKoZIzj0C
AQYFK4EEACIDYgAE8RVS/ysH+NOvuDZyPIZtilgUF9NlarYpAd9HP1vBBH1U5CV7
7LSS7s0ZiH4nE7Hv7ptS6LvvR/STk798LVgMzLlJ4HeIfF3tHSaexLcYpSASr1kS
0N/RgBJz/9jWCiXno3sweTAOBgNVHQ8BAf8EBAMCAQYwEwYDVR0lBAwwCgYIKwYB
BQUHAwMwEgYDVR0TAQH/BAgwBgEB/wIBADAdBgNVHQ4EFgQU39Ppz1YkEZb5qNjp
KFWixi4YZD8wHwYDVR0jBBgwFoAUWMAeX5FFpWapesyQoZMi0CrFxfowCgYIKoZI
zj0EAwMDZwAwZAIwPCsQK4DYiZYDPIaDi5HFKnfxXx6ASSVmERfsynYBiX2X6SJR
nZU84/9DZdnFvvxmAjBOt6QpBlc4J/0DxvkTCqpclvziL6BCCPnjdlIB3Pu3BxsP
mygUY7Ii2zbdCdliiow=
-----END CERTIFICATE-----'
SKY_REKOR_PEM='-----BEGIN PUBLIC KEY-----
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE2G2Y+2tabdTV5BcGiBIx0a9fAFwr
kBbmLSGtks4L3qX6yYY0zufBnhC8Ur/iy55GhWP/9A/bY2LhC30M9+RYtw==
-----END PUBLIC KEY-----'
SIGSTORE_ISSUER="https://token.actions.githubusercontent.com"

RED='\033[0;31m'
GREEN='\033[0;32m'
CYAN='\033[0;36m'
BOLD='\033[1m'
NC='\033[0m'

info() { printf "${CYAN}==>${NC} %s\n" "$1"; }
success() { printf "${GREEN}==>${NC} %s\n" "$1"; }
error() { printf "${RED}error:${NC} %s\n" "$1" >&2; exit 1; }

detect_platform() {
    OS="$(uname -s)"
    ARCH="$(uname -m)"

    case "$OS" in
        Linux)  PLATFORM="linux" ;;
        Darwin) PLATFORM="darwin" ;;
        MINGW*|MSYS*|CYGWIN*) PLATFORM="windows" ;;
        *) error "Unsupported OS: $OS" ;;
    esac

    case "$ARCH" in
        x86_64|amd64)  ARCH="x64" ;;
        arm64|aarch64) ARCH="arm64" ;;
        *) error "Unsupported architecture: $ARCH" ;;
    esac
}

get_latest_version() {
    if ! command -v curl >/dev/null 2>&1; then
        error "curl is required but not installed"
    fi
    AUTH_HEADER=""
    if [ -n "$GITHUB_TOKEN" ]; then
        AUTH_HEADER="-H \"Authorization: token $GITHUB_TOKEN\""
    fi
    VERSION=$(eval curl -fsSL $AUTH_HEADER "https://api.github.com/repos/$REPO/releases/latest" 2>/dev/null | grep '"tag_name"' | sed 's/.*"v\(.*\)".*/\1/')
    if [ -z "$VERSION" ]; then
        error "Could not determine latest version. Check https://github.com/$REPO/releases"
    fi
}

# sha256 of a file, with whichever tool the host has (sha256sum on Linux,
# shasum on macOS).
sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d' ' -f1
    else
        error "sha256sum or shasum is required to verify the download"
    fi
}

# Refuse `$TMPDIR/$1` unless checksums.txt lists it with a matching SHA-256.
verify_asset() {
    WANT=$(awk -v n="$1" '{ f = $2; sub(/^\*/, "", f); if (f == n) { print $1; exit } }' "$TMPDIR/checksums.txt")
    if [ -z "$WANT" ]; then
        error "checksums.txt for v${VERSION} does not list $1; refusing to install it (see https://github.com/anzellai/sky/blob/main/docs/migration/v0.27.md#upgrades-and-installs-verify-checksums)"
    fi
    GOT=$(sha256_of "$TMPDIR/$1")
    if [ "$WANT" != "$GOT" ]; then
        error "$1 does not match its published checksum (expected $WANT, got $GOT); refusing to install it (see https://github.com/anzellai/sky/blob/main/docs/migration/v0.27.md#upgrades-and-installs-verify-checksums)"
    fi
}

# The identity that must have signed checksums.txt of v$VERSION.
signer_identity() {
    printf 'https://github.com/%s/.github/workflows/release.yml@refs/tags/v%s' "$REPO" "$VERSION"
}

# Print the value of the JSON string field "$1" in the compact JSON "$2".
json_str() {
    printf '%s' "$2" | sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p"
}

b64dec() {
    printf '%s' "$1" | openssl base64 -d -A
}

# Check the cosign bundle "$2" of the file "$1" with openssl, against the
# pinned trust root. Mirrors rust/crates/sky/src/release_sig.rs. Fails with
# the reason; prints nothing on success.
verify_bundle_openssl() {
    _f="$1"; _w="$TMPDIR/sig"
    mkdir -p "$_w"
    printf '%s\n' "$SKY_FULCIO_ROOT_PEM" > "$_w/root.pem"
    printf '%s\n' "$SKY_FULCIO_INTERMEDIATE_PEM" > "$_w/inter.pem"
    printf '%s\n' "$SKY_REKOR_PEM" > "$_w/rekor.pem"
    # Whitespace never occurs in the fields read here (base64, digits).
    _j=$(tr -d '\n\r\t ' < "$2")
    case "$_j" in
        *'"dsseEnvelope"'*) echo "the bundle holds an attestation, not a signature"; return 1 ;;
        *'"mediaType":"application/vnd.dev.sigstore.bundle'*) ;;
        *) echo "not a Sigstore bundle"; return 1 ;;
    esac
    _cert=$(json_str rawBytes "$_j")
    _sig=$(json_str signature "$_j")
    _digest=$(json_str digest "$_j")
    _body=$(json_str canonicalizedBody "$_j")
    _time=$(json_str integratedTime "$_j")
    _keyid=$(json_str keyId "$_j")
    _set=$(json_str signedEntryTimestamp "$_j")
    # The entry's logIndex, not the inclusion proof's (which follows it).
    _pre=${_j%%\"inclusionProof\"*}
    _index=$(printf '%s' "$_pre" | sed -n 's/.*"logIndex":"\{0,1\}\([0-9][0-9]*\)"\{0,1\}.*/\1/p')
    for _v in "$_cert" "$_sig" "$_digest" "$_body" "$_time" "$_keyid" "$_set" "$_index"; do
        [ -n "$_v" ] || { echo "the bundle lacks a field this check needs"; return 1; }
    done
    case "$_time$_index" in *[!0-9]*) echo "malformed log entry"; return 1 ;; esac
    b64dec "$_cert" > "$_w/leaf.der" && b64dec "$_sig" > "$_w/sig.der" \
        && b64dec "$_set" > "$_w/set.der" && b64dec "$_body" > "$_w/body.json" \
        || { echo "the bundle is not valid base64"; return 1; }
    openssl x509 -inform der -in "$_w/leaf.der" -out "$_w/leaf.pem" 2>/dev/null \
        || { echo "the signing certificate does not parse"; return 1; }
    openssl x509 -in "$_w/leaf.pem" -noout -pubkey > "$_w/leafkey.pem"

    # 1. The signature is over this file, and the bundle digest is its SHA-256.
    openssl dgst -sha256 -verify "$_w/leafkey.pem" -signature "$_w/sig.der" "$_f" >/dev/null 2>&1 \
        || { echo "the signature does not match the file"; return 1; }
    _want=$(sha256_of "$_f")
    [ "$(b64dec "$_digest" | od -An -tx1 | tr -d ' \n')" = "$_want" ] \
        || { echo "the bundle is for another file"; return 1; }

    # 2. The Rekor entry records this file, this signature and this certificate.
    _bj=$(tr -d '\n\r\t ' < "$_w/body.json")
    case "$_bj" in *'"kind":"hashedrekord"'*) ;; *) echo "the log entry is not a hashedrekord"; return 1 ;; esac
    [ "$(json_str value "$_bj")" = "$_want" ] || { echo "the log entry records another file"; return 1; }
    [ "$(printf '%s' "$_bj" | sed -n 's/.*"signature":{"content":"\([^"]*\)".*/\1/p')" = "$_sig" ] \
        || { echo "the log entry records another signature"; return 1; }
    b64dec "$(printf '%s' "$_bj" | sed -n 's/.*"publicKey":{"content":"\([^"]*\)".*/\1/p')" > "$_w/logged.pem"
    openssl x509 -in "$_w/logged.pem" -outform der -out "$_w/logged.der" 2>/dev/null \
        && cmp -s "$_w/logged.der" "$_w/leaf.der" \
        || { echo "the log entry records another certificate"; return 1; }

    # 3. The entry is from the pinned Rekor log and its signed entry timestamp verifies.
    _logid=$(openssl pkey -pubin -in "$_w/rekor.pem" -outform der | openssl dgst -sha256 -binary | od -An -tx1 | tr -d ' \n')
    [ "$(b64dec "$_keyid" | od -An -tx1 | tr -d ' \n')" = "$_logid" ] \
        || { echo "the log entry is from a log that is not pinned"; return 1; }
    printf '{"body":"%s","integratedTime":%s,"logID":"%s","logIndex":%s}' "$_body" "$_time" "$_logid" "$_index" > "$_w/set.json"
    openssl dgst -sha256 -verify "$_w/rekor.pem" -signature "$_w/set.der" "$_w/set.json" >/dev/null 2>&1 \
        || { echo "the log entry's signed timestamp does not verify with the pinned Rekor key"; return 1; }

    # 4. The certificate chains to the pinned Fulcio root at the logged time
    #    (-trusted: the system trust store is not consulted).
    openssl verify -attime "$_time" -trusted "$_w/root.pem" -untrusted "$_w/inter.pem" "$_w/leaf.pem" 2>&1 \
        | grep -q ': OK$' \
        || { echo "the signing certificate does not chain to the pinned Fulcio root at the logged time"; return 1; }

    # 5. The certificate names the release workflow at this tag, issued for a
    #    GitHub Actions token, for code signing.
    openssl x509 -in "$_w/leaf.pem" -noout -text > "$_w/leaf.txt"
    _id=$(signer_identity)
    awk -v want="URI:$_id" '{ sub(/^ */, ""); n = split($0, a, /, */); for (i = 1; i <= n; i++) if (a[i] == want) f = 1 } END { exit !f }' "$_w/leaf.txt" \
        || { echo "the signature is not from $_id"; return 1; }
    _iss=$(awk '/1\.3\.6\.1\.4\.1\.57264\.1\.1:/ { getline; sub(/^ */, ""); print; exit }' "$_w/leaf.txt")
    [ "$_iss" = "$SIGSTORE_ISSUER" ] || { echo "the signature's OIDC issuer is not GitHub Actions"; return 1; }
    grep -q 'Code Signing' "$_w/leaf.txt" || { echo "the signing certificate is not for code signing"; return 1; }
    return 0
}

# Pick the signature checker: SKY_INSTALL_VERIFIER, else the first present.
pick_verifier() {
    case "${SKY_INSTALL_VERIFIER:-auto}" in
        cosign|gh|openssl)
            command -v "$SKY_INSTALL_VERIFIER" >/dev/null 2>&1 \
                || error "SKY_INSTALL_VERIFIER=$SKY_INSTALL_VERIFIER, but $SKY_INSTALL_VERIFIER is not installed"
            VERIFIER="$SKY_INSTALL_VERIFIER" ;;
        auto)
            if command -v cosign >/dev/null 2>&1; then VERIFIER=cosign
            elif command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then VERIFIER=gh
            elif command -v openssl >/dev/null 2>&1; then VERIFIER=openssl
            else
                error "Nothing here can check the release signature: install openssl (or cosign, or gh), or re-run with --insecure-skip-signature to install with the checksum check only"
            fi ;;
        *) error "SKY_INSTALL_VERIFIER must be cosign, gh or openssl" ;;
    esac
}

# Refuse unless $TMPDIR/checksums.txt carries the release workflow's signature.
verify_signature() {
    SIG_SEE="see https://github.com/anzellai/sky/blob/main/docs/security/README.md#upgrades-and-installs-check-the-signature"
    if [ "$SKY_SKIP_SIGNATURE" = "1" ]; then
        printf "${RED}${BOLD}!!!! WARNING: --insecure-skip-signature !!!!${NC}\n" >&2
        printf "The signature of v%s is NOT checked. checksums.txt is still checked, but it\n" "$VERSION" >&2
        printf "comes from the same place as the archive: a changed release can change both.\n" >&2
        printf "${RED}${BOLD}!!!!${NC}\n" >&2
        return 0
    fi
    pick_verifier
    _id=$(signer_identity)
    info "Checking the signature of checksums.txt ($VERIFIER)..."
    if [ "$VERIFIER" = "gh" ]; then
        gh attestation verify "$TMPDIR/checksums.txt" --repo "$REPO" \
            --cert-identity "$_id" --cert-oidc-issuer "$SIGSTORE_ISSUER" \
            --deny-self-hosted-runners >/dev/null 2>&1 \
            || error "checksums.txt of v${VERSION} has no valid attestation from $_id; refusing to install (${SIG_SEE})"
        return 0
    fi
    if ! curl -fsSL "${RELEASE_BASE}/v${VERSION}/checksums.txt.sigstore.json" -o "$TMPDIR/checksums.txt.sigstore.json" 2>/dev/null; then
        error "v${VERSION} has no checksums.txt.sigstore.json, so its signature cannot be checked; refusing to install it. A release published before releases were signed has none: install a later version, or re-run with --insecure-skip-signature to install it with the checksum check only (${SIG_SEE})"
    fi
    if [ "$VERIFIER" = "cosign" ]; then
        cosign verify-blob --bundle "$TMPDIR/checksums.txt.sigstore.json" \
            --certificate-identity "$_id" --certificate-oidc-issuer "$SIGSTORE_ISSUER" \
            "$TMPDIR/checksums.txt" >/dev/null 2>&1 \
            || error "the signature of checksums.txt for v${VERSION} does not verify (cosign); refusing to install it. The release may have been changed after it was published (${SIG_SEE})"
        return 0
    fi
    if ! WHY=$(verify_bundle_openssl "$TMPDIR/checksums.txt" "$TMPDIR/checksums.txt.sigstore.json"); then
        error "the signature of checksums.txt for v${VERSION} does not verify: ${WHY}; refusing to install it. The release may have been changed after it was published (${SIG_SEE})"
    fi
}

install_sky() {
    ARTIFACT="sky-${PLATFORM}-${ARCH}"
    EXT=""
    if [ "$PLATFORM" = "windows" ]; then
        EXT=".exe"
    fi

    TMPDIR=$(mktemp -d)
    trap 'rm -rf "$TMPDIR"' EXIT

    info "Downloading sky v${VERSION}..."

    # Try archive format first (v0.8.1+), fall back to raw binary (v0.8.0 and earlier)
    DOWNLOADED=0
    if [ "$PLATFORM" = "windows" ]; then
        ARCHIVE="${ARTIFACT}.zip"
    else
        ARCHIVE="${ARTIFACT}.tar.gz"
    fi
    ARCHIVE_URL="${RELEASE_BASE}/v${VERSION}/${ARCHIVE}"
    RAW_URL="${RELEASE_BASE}/v${VERSION}/${ARTIFACT}${EXT}"

    # The checksum manifest first: nothing is installed without something to
    # check it against.
    if ! curl -fsSL "${RELEASE_BASE}/v${VERSION}/checksums.txt" -o "$TMPDIR/checksums.txt" 2>/dev/null; then
        error "Could not download checksums.txt for v${VERSION}; refusing to install an unverified binary (see https://github.com/anzellai/sky/blob/main/docs/migration/v0.27.md#upgrades-and-installs-verify-checksums)"
    fi
    # Its signature, before a line of it is believed.
    verify_signature

    if curl -fsSL "$ARCHIVE_URL" -o "$TMPDIR/$ARCHIVE" 2>/dev/null; then
        verify_asset "$ARCHIVE"
        cd "$TMPDIR"
        if [ "$PLATFORM" = "windows" ]; then
            unzip -q "$ARCHIVE"
        else
            # --no-same-owner: never try to restore the archive's UID/GID. An
            # unprivileged container (no CAP_CHOWN) can't chown to the builder's
            # uid and tar would fail the whole extraction. We only need the files.
            tar --no-same-owner -xzf "$ARCHIVE"
        fi
        DOWNLOADED=1
    elif curl -fsSL "$RAW_URL" -o "$TMPDIR/${ARTIFACT}${EXT}" 2>/dev/null; then
        verify_asset "${ARTIFACT}${EXT}"
        cd "$TMPDIR"
        DOWNLOADED=1
    fi

    if [ "$DOWNLOADED" = "0" ]; then
        error "Failed to download sky v${VERSION}\nCheck https://github.com/$REPO/releases"
    fi

    # Make sure the target directory exists and decide ONCE how to write to it.
    # A fresh macOS, a slim container image and many CI runners have no
    # /usr/local/bin at all — without this the -w test is false, we fall through
    # to `sudo mv` into a directory that does not exist, and the install dies
    # with a bare "No such file or directory".
    SUDO=""
    if [ ! -d "$INSTALL_DIR" ]; then
        if mkdir -p "$INSTALL_DIR" 2>/dev/null; then
            info "Created $INSTALL_DIR"
        elif command -v sudo >/dev/null 2>&1 && sudo mkdir -p "$INSTALL_DIR" 2>/dev/null; then
            info "Created $INSTALL_DIR (sudo)"
            SUDO="sudo"
        else
            INSTALL_DIR="$HOME/.local/bin"
            mkdir -p "$INSTALL_DIR"
            info "No writable system directory — installing to $INSTALL_DIR"
        fi
    fi

    # Existing directory we cannot write to: use sudo when it is available,
    # otherwise fall back rather than dying part-way through.
    if [ ! -w "$INSTALL_DIR" ]; then
        if command -v sudo >/dev/null 2>&1; then
            info "Requires sudo to install to $INSTALL_DIR"
            SUDO="sudo"
        else
            INSTALL_DIR="$HOME/.local/bin"
            mkdir -p "$INSTALL_DIR"
            info "Target not writable and sudo unavailable — installing to $INSTALL_DIR"
        fi
    fi

    # Install sky binary. chmod runs through the SAME privilege path as the mv:
    # a root-owned binary cannot be chmod'ed by the invoking user, so `set -e`
    # aborted AFTER the file had already landed — leaving a non-executable sky.
    $SUDO mv "${ARTIFACT}${EXT}" "$INSTALL_DIR/sky${EXT}"
    $SUDO chmod +x "$INSTALL_DIR/sky${EXT}"
    success "Installed sky -> ${INSTALL_DIR}/sky${EXT}"

    # Install sky-ffi-inspect if present in the archive
    FFI_BIN="sky-ffi-inspect-${ARTIFACT}${EXT}"
    if [ -f "$FFI_BIN" ]; then
        $SUDO mv "$FFI_BIN" "$INSTALL_DIR/sky-ffi-inspect${EXT}"
        $SUDO chmod +x "$INSTALL_DIR/sky-ffi-inspect${EXT}"
        success "Installed sky-ffi-inspect -> ${INSTALL_DIR}/sky-ffi-inspect${EXT}"
    fi

    # A binary that is not on PATH is not installed as far as the user is
    # concerned — the usual outcome for ~/.local/bin.
    case ":${PATH}:" in
        *":${INSTALL_DIR}:"*) ;;
        *)
            echo ""
            printf "${BOLD}Note:${NC} %s is not on your PATH.\n" "$INSTALL_DIR"
            printf "Add it, then restart your shell:\n\n"
            printf "  ${CYAN}echo 'export PATH=\"%s:\$PATH\"' >> ~/.zshrc${NC}\n" "$INSTALL_DIR"
            printf "  (or ~/.bashrc / ~/.profile for bash)\n"
            ;;
    esac
}

check_go() {
    if command -v go >/dev/null 2>&1; then
        success "Go found: $(go version | head -1)"
    else
        echo ""
        printf "${RED}${BOLD}Go is required but not installed.${NC}\n"
        printf "Sky compiles to Go, so you need the Go toolchain.\n"
        echo ""
        printf "Install Go: ${CYAN}https://go.dev/dl/${NC}\n"
        echo ""
    fi
}

main() {
    printf "\n${BOLD}Sky Language Installer${NC}\n\n"

    detect_platform

    if [ -n "$SKY_VERSION" ]; then
        VERSION="$SKY_VERSION"
    else
        get_latest_version
    fi

    info "Platform: ${PLATFORM}/${ARCH}"
    info "Version:  v${VERSION}"
    echo ""

    install_sky

    echo ""
    check_go

    printf "\n${GREEN}${BOLD}Sky v${VERSION} installed successfully!${NC}\n\n"
    echo "  Get started:"
    echo "    sky init my-app"
    echo "    cd my-app"
    echo "    sky run"
    echo ""
    echo "  Built-in tools: sky lsp, sky fmt, sky test"
    echo ""
}

main "$@"
