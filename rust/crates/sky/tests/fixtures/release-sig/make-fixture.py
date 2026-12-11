#!/usr/bin/env python3
"""Make the signed release fixture of the release signature tests (#408).

    OPENSSL=/path/to/openssl-3.4-or-newer python3 -I make-fixture.py

It writes, next to this file:

  trust/         a TEST Fulcio root and intermediate (ECDSA P-384) and a TEST
                 Rekor key (ECDSA P-256). Their private keys are thrown away.
  release/v9.9.9/
                 sky-<platform>.tar.gz archives, checksums.txt, and
                 checksums.txt.sigstore.json: a Sigstore bundle v0.3 made the
                 way cosign makes one for the release workflow (a leaf
                 certificate for the identity
                 https://github.com/anzellai/sky/.github/workflows/release.yml@refs/tags/v9.9.9,
                 a hashedrekord entry with a signed entry timestamp, an
                 inclusion proof and a signed checkpoint).
  expired.sigstore.json
                 the same signature, logged after the certificate expired.

The tests check the Rust verifier (release_sig.rs) and the openssl verifier of
install.sh against it. Nothing here is trusted by a released `sky`: the real
trust root is pinned in src/sigstore/. The `real/` directory holds real
public-good bundles (goreleaser v2.20.6, cosign v3.1.6), copied from their
GitHub releases, and is not written by this script.
"""
import base64
import hashlib
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
OPENSSL = os.environ.get("OPENSSL", "openssl")
TAG = "v9.9.9"
IDENTITY = f"https://github.com/anzellai/sky/.github/workflows/release.yml@refs/tags/{TAG}"
ISSUER = "https://token.actions.githubusercontent.com"
ARTIFACTS = ["sky-test-arch", "sky-darwin-arm64", "sky-linux-x64", "sky-linux-arm64"]
NOT_BEFORE = "20261201100000Z"
NOT_AFTER = "20261201101000Z"
LOGGED = 1796119260  # 2026-12-01T10:01:00Z, inside the 10-minute window
LOGGED_LATE = 1796120000  # after NOT_AFTER


def run(*args, data=None):
    return subprocess.run([OPENSSL, *args], input=data, check=True, capture_output=True).stdout


def b64(b):
    return base64.b64encode(b).decode()


def der_utf8(s):
    b = s.encode()
    assert len(b) < 128
    return bytes([0x0C, len(b)]) + b


def main():
    work = tempfile.mkdtemp()
    w = lambda n: os.path.join(work, n)
    for d in ("trust", "release"):
        shutil.rmtree(os.path.join(HERE, d), ignore_errors=True)
    rel = os.path.join(HERE, "release", TAG)
    os.makedirs(rel)
    os.makedirs(os.path.join(HERE, "trust"))

    for k, curve in (("root", "secp384r1"), ("inter", "secp384r1"), ("leaf", "prime256v1"), ("rekor", "prime256v1")):
        run("ecparam", "-name", curve, "-genkey", "-noout", "-out", w(k + ".key"))
    with open(w("ca.ext"), "w") as f:
        f.write("basicConstraints=critical,CA:true\nkeyUsage=critical,keyCertSign,cRLSign\n")
    run("req", "-new", "-x509", "-key", w("root.key"), "-sha384", "-subj", "/O=sky-test/CN=sky-test-root",
        "-not_before", "20200101000000Z", "-not_after", "20400101000000Z",
        "-addext", "basicConstraints=critical,CA:true", "-addext", "keyUsage=critical,keyCertSign,cRLSign",
        "-out", os.path.join(HERE, "trust", "fulcio_root.pem"))
    run("req", "-new", "-key", w("inter.key"), "-subj", "/O=sky-test/CN=sky-test-intermediate", "-out", w("inter.csr"))
    run("x509", "-req", "-in", w("inter.csr"), "-CA", os.path.join(HERE, "trust", "fulcio_root.pem"),
        "-CAkey", w("root.key"), "-sha384", "-not_before", "20200101000000Z", "-not_after", "20400101000000Z",
        "-set_serial", "2", "-extfile", w("ca.ext"), "-out", os.path.join(HERE, "trust", "fulcio_intermediate.pem"))
    run("ec", "-in", w("rekor.key"), "-pubout", "-out", os.path.join(HERE, "trust", "rekor.pem"))

    hexs = lambda b: b.hex().upper()
    with open(w("leaf.ext"), "w") as f:
        f.write("\n".join([
            "basicConstraints=critical,CA:false",
            "keyUsage=critical,digitalSignature",
            "extendedKeyUsage=codeSigning",
            f"subjectAltName=critical,URI:{IDENTITY}",
            f"1.3.6.1.4.1.57264.1.1=DER:{hexs(ISSUER.encode())}",
            f"1.3.6.1.4.1.57264.1.8=DER:{hexs(der_utf8(ISSUER))}",
            f"1.3.6.1.4.1.57264.1.12=DER:{hexs(der_utf8('https://github.com/anzellai/sky'))}",
            f"1.3.6.1.4.1.57264.1.14=DER:{hexs(der_utf8('refs/tags/' + TAG))}",
        ]) + "\n")
    run("req", "-new", "-key", w("leaf.key"), "-subj", "/O=sky-test", "-out", w("leaf.csr"))
    run("x509", "-req", "-in", w("leaf.csr"), "-CA", os.path.join(HERE, "trust", "fulcio_intermediate.pem"),
        "-CAkey", w("inter.key"), "-sha384", "-not_before", NOT_BEFORE, "-not_after", NOT_AFTER,
        "-set_serial", "3", "-extfile", w("leaf.ext"), "-out", w("leaf.pem"))
    leaf_der = run("x509", "-in", w("leaf.pem"), "-outform", "der")
    leaf_pem = open(w("leaf.pem"), "rb").read()

    # The archives and checksums.txt (deterministic bytes).
    lines = []
    for a in ARTIFACTS:
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w:gz", format=tarfile.USTAR_FORMAT) as t:
            data = b"#!/bin/sh\necho fixture-sky\n"
            info = tarfile.TarInfo(a)
            info.size, info.mode, info.mtime = len(data), 0o755, 1796119200
            t.addfile(info, io.BytesIO(data))
        raw = buf.getvalue()
        # gzip header mtime: zero it so the bytes do not depend on today.
        raw = raw[:4] + b"\x00\x00\x00\x00" + raw[8:]
        name = a + ".tar.gz"
        open(os.path.join(rel, name), "wb").write(raw)
        lines.append(f"{hashlib.sha256(raw).hexdigest()}  {name}\n")
    sums = "".join(lines).encode()
    open(os.path.join(rel, "checksums.txt"), "wb").write(sums)

    open(w("sums"), "wb").write(sums)
    sig = run("dgst", "-sha256", "-sign", w("leaf.key"), w("sums"))
    digest = hashlib.sha256(sums).digest()
    body = json.dumps({
        "apiVersion": "0.0.1", "kind": "hashedrekord",
        "spec": {"data": {"hash": {"algorithm": "sha256", "value": digest.hex()}},
                 "signature": {"content": b64(sig), "publicKey": {"content": b64(leaf_pem)}}},
    }, separators=(",", ":")).encode()
    body_b64 = b64(body)
    rekor_der = run("pkey", "-pubin", "-in", os.path.join(HERE, "trust", "rekor.pem"), "-outform", "der")
    log_id = hashlib.sha256(rekor_der).digest()

    # A tree of five leaves, ours at index 2.
    H = lambda *p: hashlib.sha256(b"".join(p)).digest()
    leaves = [H(b"\x00", bytes([i])) for i in range(5)]
    leaves[2] = H(b"\x00", body)
    a, b_ = H(b"\x01", leaves[0], leaves[1]), H(b"\x01", leaves[2], leaves[3])
    root = H(b"\x01", H(b"\x01", a, b_), leaves[4])
    proof = [leaves[3], a, leaves[4]]
    note = f"sky-test-log - 1\n5\n{b64(root)}\n".encode()
    open(w("note"), "wb").write(note)
    note_sig = run("dgst", "-sha256", "-sign", w("rekor.key"), w("note"))
    envelope = note.decode() + "\n— sky-test-log " + b64(log_id[:4] + note_sig) + "\n"

    def bundle(t):
        payload = (f'{{"body":"{body_b64}","integratedTime":{t},'
                   f'"logID":"{log_id.hex()}","logIndex":4242}}').encode()
        open(w("set"), "wb").write(payload)
        set_sig = run("dgst", "-sha256", "-sign", w("rekor.key"), w("set"))
        return json.dumps({
            "mediaType": "application/vnd.dev.sigstore.bundle.v0.3+json",
            "verificationMaterial": {
                "certificate": {"rawBytes": b64(leaf_der)},
                "tlogEntries": [{
                    "logIndex": "4242",
                    "logId": {"keyId": b64(log_id)},
                    "kindVersion": {"kind": "hashedrekord", "version": "0.0.1"},
                    "integratedTime": str(t),
                    "inclusionPromise": {"signedEntryTimestamp": b64(set_sig)},
                    "inclusionProof": {
                        "logIndex": "2", "rootHash": b64(root), "treeSize": "5",
                        "hashes": [b64(h) for h in proof],
                        "checkpoint": {"envelope": envelope},
                    },
                    "canonicalizedBody": body_b64,
                }],
            },
            "messageSignature": {
                "messageDigest": {"algorithm": "SHA2_256", "digest": b64(digest)},
                "signature": b64(sig),
            },
        }, indent=2) + "\n"

    open(os.path.join(rel, "checksums.txt.sigstore.json"), "w").write(bundle(LOGGED))
    open(os.path.join(HERE, "expired.sigstore.json"), "w").write(bundle(LOGGED_LATE))
    shutil.rmtree(work)
    print("fixture written under", HERE)


if __name__ == "__main__":
    sys.exit(main())
