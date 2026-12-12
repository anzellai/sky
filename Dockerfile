# ─────────────────────────────────────────────────────────────
# Sky Language — Dockerfile
#
# Downloads the pre-built Sky binary from GitHub releases and ships it
# with the Go toolchain (required by `sky build` since Sky emits Go).
#
# Usage:
#   docker build -t sky .
#   docker run --rm -v $(pwd)/my-app:/app -w /app sky sky build src/Main.sky
#
# Build args:
#   SKY_VERSION   version to install (default: latest)
#   SKY_BASE_URL  where the release assets are (default: the GitHub release
#                 of SKY_VERSION). The release gate (gate-image) serves the
#                 assets the build job just made from a local address, so the
#                 image is built and scanned BEFORE the release is published.
#                 The checksum check below applies either way.
#   SKY_INSECURE_SKIP_SIGNATURE
#                 set to 1 to skip the signature check. Accepted ONLY with a
#                 loopback SKY_BASE_URL (http://127.0.0.1 or http://localhost):
#                 gate-image builds the image before the release job signs
#                 the assets, so there is no bundle yet. Any other build
#                 refuses it.
#
# The download is checked twice before it is unpacked (#408), as install.sh
# and `sky upgrade` check it:
#   1. checksums.txt carries the Sigstore signature of the release workflow
#      at the tag: `cosign verify-blob` of checksums.txt.sigstore.json with
#      the identity https://github.com/anzellai/sky/.github/workflows/release.yml@refs/tags/v<version>
#      and the issuer https://token.actions.githubusercontent.com;
#   2. the archive's SHA-256 is the one checksums.txt lists (`sha256sum -c`).
# cosign runs in the build stage only, so it is not in the image. It is pinned
# by version and SHA-256, the same pin as scripts/ci/supply-chain.sh (the one
# source; rust/crates/sky/tests/install_script_flow.rs keeps the two equal).
# ─────────────────────────────────────────────────────────────

# ── Build stage: fetch and verify ───────────────────────────────────────────
# On the build host's platform (no emulation for the checks); TARGETARCH picks
# the archive, BUILDARCH the cosign binary. golang:trixie carries curl,
# ca-certificates and sha256sum.
FROM --platform=$BUILDPLATFORM golang:1.27.5-trixie@sha256:523e75d7317f946a01ec5c2be132f9b54a7440a23c82cc1c05410652921e8001 AS fetch

ARG SKY_VERSION=""
ARG SKY_BASE_URL=""
ARG SKY_INSECURE_SKIP_SIGNATURE=""
ARG TARGETARCH
ARG BUILDARCH

ARG COSIGN_VERSION=3.1.6
ARG COSIGN_SHA256_AMD64=318a99ade4156a0c4113aa983b46c0a0830fa7896a096c63121ee47b610a94c6
ARG COSIGN_SHA256_ARM64=bbb2ebc765f483cf9fac42da8763dddc2b55b350ee12ea0c44a520a6d6d52334

RUN set -e; \
    ARCH=$(echo "${TARGETARCH:-amd64}" | sed 's/amd64/x64/'); \
    if [ -z "$SKY_VERSION" ]; then \
        SKY_VERSION=$(curl -fsSL https://api.github.com/repos/anzellai/sky/releases/latest \
            | grep '"tag_name"' | sed 's/.*"v\(.*\)".*/\1/'); \
    fi; \
    echo "Installing sky v${SKY_VERSION} for linux-${ARCH}"; \
    BASE="${SKY_BASE_URL:-https://github.com/anzellai/sky/releases/download/v${SKY_VERSION}}"; \
    ASSET="sky-linux-${ARCH}.tar.gz"; \
    verify_sig=1; \
    if [ -n "$SKY_INSECURE_SKIP_SIGNATURE" ]; then \
        case "$SKY_BASE_URL" in \
            *@*) echo "SKY_BASE_URL must not carry a userinfo part" && exit 1 ;; \
            http://127.0.0.1:*|http://127.0.0.1/*|http://localhost:*|http://localhost/*) verify_sig="" ;; \
            *) echo "SKY_INSECURE_SKIP_SIGNATURE is accepted only with a loopback SKY_BASE_URL (the release gate's local server)" && exit 1 ;; \
        esac; \
        echo "WARNING: the signature of checksums.txt is NOT checked (SKY_INSECURE_SKIP_SIGNATURE, local release gate); the checksum check still runs"; \
    fi; \
    mkdir -p /tmp/sky-dl /out && cd /tmp/sky-dl; \
    # cosign, pinned by version and SHA-256 for the build host's architecture.
    if [ -n "$verify_sig" ]; then \
        case "${BUILDARCH:-amd64}" in \
            amd64) COSIGN_SHA256="$COSIGN_SHA256_AMD64" ;; \
            arm64) COSIGN_SHA256="$COSIGN_SHA256_ARM64" ;; \
            *) echo "no pinned cosign for ${BUILDARCH}" && exit 1 ;; \
        esac; \
        curl -fsSL --retry 4 --retry-delay 3 -o cosign \
            "https://github.com/sigstore/cosign/releases/download/v${COSIGN_VERSION}/cosign-linux-${BUILDARCH:-amd64}"; \
        echo "${COSIGN_SHA256}  cosign" | sha256sum -c -; \
        chmod +x cosign; \
    fi; \
    # Retry with backoff: this image builds in the SAME release run that just
    # published the assets (docker `needs: release`), so a fresh tag's asset can
    # 404 for a minute while GitHub's release-asset CDN propagates. Retry the
    # download (7 attempts, ~2m total) instead of failing the build on a race.
    ok=""; \
    for attempt in 1 2 3 4 5 6 7; do \
        if curl -fsSL "$BASE/checksums.txt" -o checksums.txt 2>/dev/null \
           && { [ -z "$verify_sig" ] || curl -fsSL "$BASE/checksums.txt.sigstore.json" -o checksums.txt.sigstore.json 2>/dev/null; } \
           && curl -fsSL "$BASE/$ASSET" -o "$ASSET" 2>/dev/null; then \
            ok=1; break; \
        fi; \
        echo "download attempt ${attempt} failed (asset may still be propagating) — retrying in 20s"; \
        sleep 20; \
    done; \
    [ -n "$ok" ] || { echo "Failed to download sky v${SKY_VERSION} (and its checksums.txt and signature) after retries" && exit 1; }; \
    # 1. The signature of checksums.txt: the release workflow at this tag.
    if [ -n "$verify_sig" ]; then \
        ./cosign verify-blob checksums.txt \
            --bundle checksums.txt.sigstore.json \
            --certificate-identity "https://github.com/anzellai/sky/.github/workflows/release.yml@refs/tags/v${SKY_VERSION}" \
            --certificate-oidc-issuer https://token.actions.githubusercontent.com \
            || { echo "checksums.txt of v${SKY_VERSION} does not carry the release workflow's signature; refusing it" && exit 1; }; \
    fi; \
    # 2. The archive is the one checksums.txt lists.
    grep -E "^[0-9a-f]{64} [ *]${ASSET}\$" checksums.txt > want.sha256 \
        || { echo "checksums.txt does not list ${ASSET}" && exit 1; }; \
    sha256sum -c want.sha256; \
    tar xzf "$ASSET"; \
    mv "sky-linux-${ARCH}" /out/sky; \
    if [ -f "sky-ffi-inspect-sky-linux-${ARCH}" ]; then mv "sky-ffi-inspect-sky-linux-${ARCH}" /out/sky-ffi-inspect; fi; \
    chmod +x /out/*; \
    cd / && rm -rf /tmp/sky-dl

# ── The image ───────────────────────────────────────────────────────────────
# Debian Trixie (glibc 2.41), NOT Bookworm (glibc 2.36): the downloaded release
# binary links against the build host's glibc, and the v0.18.1 linux binaries
# were built on Ubuntu 24.04 (glibc 2.39), which Bookworm cannot run ("version
# GLIBC_2.39 not found"). Trixie runs them. Since v0.18.2 the release binaries
# need at most glibc 2.35 (release.yml SKY_GLIBC_FLOOR, checked per build),
# which Trixie also runs.
#
# The base is pinned by digest (the multi-arch index of golang:1.27.5-trixie,
# 2026-12-12; Go 1.27.5 is the newest entry of Sky's secure Go floor,
# rust/crates/project/src/go_floor.rs), so a rebuild cannot silently take a different image. Dependabot
# (docker, /) proposes each new digest. gate-image in release.yml builds this
# file and scans the result with Trivy before a release is published.
FROM golang:1.27.5-trixie@sha256:0927a69e8e51ee2a7c8a9eebd81faf0dc9b363f3192a7e84f8c9b41635565f3c

# Debian's default locale is POSIX/C (ASCII). Set a UTF-8 locale so the Go
# toolchain and any locale-sensitive IO handle .sky source files containing
# UTF-8 (currency symbols, non-Latin strings, multiline string content)
# without "invalid byte sequence" errors or silent corruption. C.UTF-8 ships
# with Debian ≥ buster so no `locales` package install is needed — zero
# image-size cost.
ENV LANG=C.UTF-8 \
    LC_ALL=C.UTF-8

# `upgrade` takes the Debian security fixes published since the base image was
# built (a pinned digest otherwise keeps every package as it was that day).
RUN apt-get update \
 && apt-get upgrade -y --no-install-recommends \
 && apt-get install -y --no-install-recommends curl ca-certificates git \
 && rm -rf /var/lib/apt/lists/*

# The verified binaries from the build stage.
COPY --from=fetch /out/ /usr/local/bin/
RUN sky --version

WORKDIR /app
ENTRYPOINT ["sky"]
