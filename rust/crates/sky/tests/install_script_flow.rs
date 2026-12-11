//! `install.sh` and the `Dockerfile` install a release binary only after it
//! matches the release's published `checksums.txt` (DL, v0.27.0), and
//! `install.sh` only after `checksums.txt` carries the release workflow's
//! Sigstore signature for the tag (#408).
//!
//! `install.sh` is run for real against a local `file://` release fixture (no
//! network), through `SKY_INSTALL_BASE_URL`. The fixture
//! (`tests/fixtures/release-sig`, made by its `make-fixture.py`) is signed by a
//! TEST Fulcio and Rekor, so the tests run a copy of `install.sh` whose pinned
//! trust root is replaced by the test one, with the openssl checker
//! (`SKY_INSTALL_VERIFIER=openssl`). The real `install.sh` refuses the fixture.
//! The `Dockerfile` cannot be built here (no docker in the gate), so its
//! checks are asserted on the text: in its build stage a cosign pinned by
//! SHA-256 (the pin of `scripts/ci/supply-chain.sh`) checks the Sigstore
//! signature of `checksums.txt` against the release workflow at the tag, then
//! `sha256sum -c` runs, then the archive is unpacked. Its one exception, the
//! local release gate, is run with sh.
//!
//! The openssl checker of `install.sh` is also run on its own, with LibreSSL
//! and OpenSSL 3, on the real public-good bundles: a changed Rekor signed
//! entry timestamp, a moved log time and a certificate expired at the log time
//! are refused.

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    while !dir.join("install.sh").is_file() {
        assert!(dir.pop(), "no repo root above the sky crate");
    }
    dir
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sky-install-{tag}-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The artifact name `install.sh` derives from `uname`.
fn artifact() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("sky-{os}-{arch}")
}

fn sha256(path: &Path) -> String {
    for (tool, args) in [("sha256sum", vec![]), ("shasum", vec!["-a", "256"])] {
        if let Ok(out) = Command::new(tool).args(&args).arg(path).output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                return s.split_whitespace().next().unwrap().to_string();
            }
        }
    }
    panic!("neither sha256sum nor shasum is installed");
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/release-sig")
}

/// The signed release fixture, copied to `<base>/v<version>/`. Its archives
/// hold a `sky` that prints `fixture-sky`.
fn release(base: &Path, version: &str) -> PathBuf {
    let rel = base.join(format!("v{version}"));
    std::fs::create_dir_all(&rel).unwrap();
    for f in std::fs::read_dir(fixture_dir().join("release/v9.9.9")).unwrap() {
        let f = f.unwrap();
        std::fs::copy(f.path(), rel.join(f.file_name())).unwrap();
    }
    assert!(
        rel.join(format!("{}.tar.gz", artifact())).is_file(),
        "the fixture has no archive for this host"
    );
    rel
}

/// A copy of install.sh that trusts the fixture's TEST Fulcio and Rekor.
fn install_sh_with_test_root(base: &Path) -> PathBuf {
    let mut sh = std::fs::read_to_string(repo_root().join("install.sh")).unwrap();
    for (var, file) in [
        ("SKY_FULCIO_ROOT_PEM", "fulcio_root.pem"),
        ("SKY_FULCIO_INTERMEDIATE_PEM", "fulcio_intermediate.pem"),
        ("SKY_REKOR_PEM", "rekor.pem"),
    ] {
        let start = format!("{var}='");
        let at = sh
            .find(&start)
            .unwrap_or_else(|| panic!("install.sh has no {start}"))
            + start.len();
        let end = at + sh[at..].find('\'').unwrap();
        let pem = std::fs::read_to_string(fixture_dir().join("trust").join(file)).unwrap();
        sh.replace_range(at..end, pem.trim());
    }
    let p = base.join("install-test-root.sh");
    std::fs::write(&p, sh).unwrap();
    p
}

/// Run `script` for `version` into `dir`, with the openssl checker.
fn run_install(
    script: &Path,
    base: &Path,
    dir: &Path,
    version: &str,
    extra: &[&str],
) -> (bool, String) {
    let out = Command::new("sh")
        .arg(script)
        .args(["--version", version, "--dir"])
        .arg(dir)
        .args(extra)
        .env("SKY_INSTALL_BASE_URL", format!("file://{}", base.display()))
        .env("SKY_INSTALL_VERIFIER", "openssl")
        .env_remove("SKY_VERSION")
        .env_remove("SKY_INSTALL_DIR")
        .env_remove("INSTALL_DIR")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run install.sh");
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.success(), s)
}

fn install(base: &Path, dir: &Path) -> (bool, String) {
    run_install(&install_sh_with_test_root(base), base, dir, "9.9.9", &[])
}

fn bin_dir(base: &Path) -> PathBuf {
    let bin = base.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    bin
}

#[test]
fn install_sh_installs_a_signed_and_verified_release() {
    let base = scratch("ok");
    release(&base, "9.9.9");
    let bin = bin_dir(&base);
    let (ok, log) = install(&base, &bin);
    assert!(ok, "{log}");
    assert!(
        log.contains("Checking the signature of checksums.txt (openssl)"),
        "{log}"
    );
    let out = Command::new(bin.join("sky")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "fixture-sky\n");
    let _ = std::fs::remove_dir_all(&base);
}

/// THE CASE OF #408: a changed archive and a checksums.txt changed to match
/// it. The checksum check alone would pass; the signature does not cover the
/// new checksums.txt, so nothing is installed.
#[test]
fn install_sh_refuses_a_tampered_archive_with_a_valid_checksum_file() {
    let base = scratch("tampered");
    let rel = release(&base, "9.9.9");
    let a = artifact();
    let stage = base.join("stage");
    std::fs::create_dir_all(&stage).unwrap();
    std::fs::write(stage.join(&a), "#!/bin/sh\necho evil\n").unwrap();
    let archive = rel.join(format!("{a}.tar.gz"));
    assert!(Command::new("tar")
        .arg("czf")
        .arg(&archive)
        .arg("-C")
        .arg(&stage)
        .arg(&a)
        .status()
        .unwrap()
        .success());
    std::fs::write(
        rel.join("checksums.txt"),
        format!("{}  {a}.tar.gz\n", sha256(&archive)),
    )
    .unwrap();
    let bin = bin_dir(&base);
    let (ok, log) = install(&base, &bin);
    assert!(!ok, "a re-signed manifest must be refused:\n{log}");
    assert!(
        log.contains("signature of checksums.txt for v9.9.9 does not verify")
            && log.contains("refusing to install")
            && log.contains("#upgrades-and-installs-check-the-signature"),
        "{log}"
    );
    assert!(!bin.join("sky").exists(), "nothing is installed:\n{log}");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn install_sh_refuses_a_checksum_mismatch() {
    let base = scratch("bad");
    let rel = release(&base, "9.9.9");
    // The signed checksums.txt, a changed archive.
    let archive = rel.join(format!("{}.tar.gz", artifact()));
    let mut bytes = std::fs::read(&archive).unwrap();
    bytes.push(0);
    std::fs::write(&archive, bytes).unwrap();
    let bin = bin_dir(&base);
    let (ok, log) = install(&base, &bin);
    assert!(!ok, "a mismatched archive must be refused:\n{log}");
    assert!(
        log.contains("does not match its published checksum")
            && log.contains("docs/migration/v0.27.md#upgrades-and-installs-verify-checksums"),
        "{log}"
    );
    assert!(!bin.join("sky").exists(), "nothing is installed:\n{log}");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn install_sh_refuses_a_release_without_checksums() {
    let base = scratch("none");
    release(&base, "9.9.9");
    std::fs::remove_file(base.join("v9.9.9/checksums.txt")).unwrap();
    let bin = bin_dir(&base);
    let (ok, log) = install(&base, &bin);
    assert!(!ok, "no manifest must be refused:\n{log}");
    assert!(!bin.join("sky").exists(), "nothing is installed:\n{log}");
    let _ = std::fs::remove_dir_all(&base);
}

/// A release from before signing has no bundle: refused by default; the
/// explicit flag installs it on its checksum and warns loudly.
#[test]
fn install_sh_refuses_an_unsigned_release_unless_told_to() {
    let base = scratch("unsigned");
    release(&base, "9.9.9");
    std::fs::remove_file(base.join("v9.9.9/checksums.txt.sigstore.json")).unwrap();
    let bin = bin_dir(&base);
    let (ok, log) = install(&base, &bin);
    assert!(!ok, "an unsigned release must be refused:\n{log}");
    assert!(
        log.contains("has no checksums.txt.sigstore.json")
            && log.contains("--insecure-skip-signature"),
        "{log}"
    );
    assert!(!bin.join("sky").exists(), "nothing is installed:\n{log}");
    // An environment variable cannot turn the check off.
    let script = install_sh_with_test_root(&base);
    let out = Command::new("sh")
        .arg(&script)
        .args(["--version", "9.9.9", "--dir"])
        .arg(&bin)
        .env("SKY_INSTALL_BASE_URL", format!("file://{}", base.display()))
        .env("SKY_INSTALL_VERIFIER", "openssl")
        .env("SKY_SKIP_SIGNATURE", "1")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "SKY_SKIP_SIGNATURE in the environment is ignored"
    );
    // The flag.
    let (ok, log) = run_install(
        &script,
        &base,
        &bin,
        "9.9.9",
        &["--insecure-skip-signature"],
    );
    assert!(ok, "{log}");
    assert!(
        log.contains("WARNING: --insecure-skip-signature") && log.contains("NOT checked"),
        "{log}"
    );
    assert!(bin.join("sky").is_file(), "{log}");
    let _ = std::fs::remove_dir_all(&base);
}

/// The genuine v9.9.9 files served as v9.9.8 (a replayed release): the
/// signature names the workflow at v9.9.9, not v9.9.8.
#[test]
fn install_sh_refuses_another_tags_signature() {
    let base = scratch("replay");
    release(&base, "9.9.8");
    let bin = bin_dir(&base);
    let (ok, log) = run_install(&install_sh_with_test_root(&base), &base, &bin, "9.9.8", &[]);
    assert!(!ok, "{log}");
    assert!(
        log.contains("is not from https://github.com/anzellai/sky/.github/workflows/release.yml@refs/tags/v9.9.8"),
        "{log}"
    );
    assert!(!bin.join("sky").exists(), "nothing is installed:\n{log}");
    let _ = std::fs::remove_dir_all(&base);
}

/// The real install.sh trusts only the pinned public-good root: the
/// fixture's test signature is refused.
#[test]
fn the_real_install_sh_refuses_the_test_root() {
    let base = scratch("realroot");
    release(&base, "9.9.9");
    let bin = bin_dir(&base);
    let (ok, log) = run_install(&repo_root().join("install.sh"), &base, &bin, "9.9.9", &[]);
    assert!(!ok, "{log}");
    assert!(log.contains("from a log that is not pinned"), "{log}");
    assert!(!bin.join("sky").exists(), "nothing is installed:\n{log}");
    let _ = std::fs::remove_dir_all(&base);
}

/// The openssl checker of install.sh accepts a real cosign bundle made in
/// GitHub Actions on the public-good instance (goreleaser v2.20.6), so the
/// real pinned root and the real bundle format are exercised, not only the
/// test PKI. Its function is run on its own (the script defines it; the
/// identity is goreleaser's).
#[test]
fn install_sh_openssl_checker_accepts_a_real_public_good_bundle() {
    let base = scratch("realbundle");
    let real = fixture_dir().join("real");
    let sh = std::fs::read_to_string(repo_root().join("install.sh")).unwrap();
    // Everything above `main "$@"`: the definitions only.
    let lib = &sh[..sh.rfind("main \"$@\"").unwrap()];
    let lib = lib.replace("\nset -e\n", "\n");
    let run = |file: &str, repo: &str, version: &str| {
        let script = format!(
            "{lib}\nREPO={repo}\nVERSION={version}\nTMPDIR=\"{}\"\n\
             verify_bundle_openssl \"{}\" \"{}\"\n",
            base.display(),
            real.join(file).display(),
            real.join("goreleaser-checksums.txt.sigstore.json")
                .display()
        );
        let out = Command::new("sh")
            .args(["-c", &script, "sh"])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };
    // GitHub's workflow path for goreleaser: REPO=goreleaser/goreleaser, tag v2.20.6.
    let (ok, why) = run(
        "goreleaser-checksums.txt",
        "goreleaser/goreleaser",
        "2.20.6",
    );
    assert!(ok, "{why}");
    let (ok, why) = run("goreleaser-checksums.txt", "anzellai/sky", "2.20.6");
    assert!(!ok && why.contains("is not from"), "{why}");
    let (ok, why) = run("cosign-checksums.txt", "goreleaser/goreleaser", "2.20.6");
    assert!(!ok && why.contains("does not match the file"), "{why}");
    let _ = std::fs::remove_dir_all(&base);
}

/// The openssl programs to run install.sh's checker with: OpenSSL 3 always
/// (the one on Linux, `brew install openssl@3` on macOS), and on macOS also
/// the system LibreSSL (`/usr/bin/openssl`), which a plain macOS install.sh
/// run uses. Each comes back as a directory holding an `openssl` link to it,
/// for the front of PATH. A missing one fails, naming what to install.
fn openssl_variants(base: &Path) -> Vec<(String, PathBuf)> {
    let candidates = [
        "/usr/bin/openssl",
        "/opt/homebrew/opt/openssl@3/bin/openssl",
        "/usr/local/opt/openssl@3/bin/openssl",
        "/usr/local/bin/openssl",
        "/opt/homebrew/bin/openssl",
    ];
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for c in candidates {
        let Ok(out) = Command::new(c).arg("version").output() else {
            continue;
        };
        let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let kind = if v.starts_with("LibreSSL") {
            "LibreSSL"
        } else if v.starts_with("OpenSSL 3") {
            "OpenSSL 3"
        } else {
            continue;
        };
        if found.iter().any(|(k, _)| k.starts_with(kind)) {
            continue;
        }
        let dir = base.join(format!("openssl-{}", found.len()));
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(c, dir.join("openssl")).unwrap();
        found.push((format!("{kind} ({v}, {c})"), dir));
    }
    assert!(
        found.iter().any(|(k, _)| k.starts_with("OpenSSL 3")),
        "OpenSSL 3 is needed for this test: install it (macOS: `brew install openssl@3`; \
         Debian/Ubuntu: `apt-get install openssl`). Found: {found:?}"
    );
    if cfg!(target_os = "macos") {
        assert!(
            found.iter().any(|(k, _)| k.starts_with("LibreSSL")),
            "macOS ships LibreSSL at /usr/bin/openssl; it was not found: {found:?}"
        );
    }
    found
}

/// Run install.sh's `verify_bundle_openssl` on its own (the script's
/// definitions, then the call) for `file` and `bundle`, as `repo` at
/// `version`, with the openssl in `openssl_dir` first on PATH. Returns
/// whether it accepted, and its reason.
fn run_openssl_checker(
    work: &Path,
    openssl_dir: &Path,
    file: &Path,
    bundle: &Path,
    repo: &str,
    version: &str,
) -> (bool, String) {
    let sh = std::fs::read_to_string(repo_root().join("install.sh")).unwrap();
    let lib = &sh[..sh.rfind("main \"$@\"").unwrap()];
    let lib = lib.replace("\nset -e\n", "\n");
    let tmp = work.join(format!(
        "t-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    let script = format!(
        "{lib}\nREPO={repo}\nVERSION={version}\nTMPDIR=\"{}\"\n\
         verify_bundle_openssl \"{}\" \"{}\"\n",
        tmp.display(),
        file.display(),
        bundle.display()
    );
    let path = format!(
        "{}:{}",
        openssl_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = Command::new("sh")
        .args(["-c", &script, "sh"])
        .env("PATH", path)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

/// `bundle` with its Rekor signed entry timestamp (the SET) changed by
/// `edit`, written to `out`.
fn with_set(bundle: &Path, out: &Path, edit: impl Fn(&mut Vec<u8>)) -> PathBuf {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD;
    let text = std::fs::read_to_string(bundle).unwrap();
    let key = "\"signedEntryTimestamp\":\"";
    let at = text.find(key).expect("the bundle has a SET") + key.len();
    let end = at + text[at..].find('"').unwrap();
    let mut set = b64.decode(&text[at..end]).unwrap();
    edit(&mut set);
    let mut t = text.clone();
    t.replace_range(at..end, &b64.encode(&set));
    assert_ne!(t, text, "the SET is unchanged");
    std::fs::write(out, t).unwrap();
    out.to_path_buf()
}

/// `bundle` with its Rekor `integratedTime` moved by `delta` seconds.
fn with_integrated_time(bundle: &Path, out: &Path, delta: i64) -> PathBuf {
    let text = std::fs::read_to_string(bundle).unwrap();
    let key = "\"integratedTime\":\"";
    let at = text.find(key).expect("the bundle has an integratedTime") + key.len();
    let end = at + text[at..].find('"').unwrap();
    let t0: i64 = text[at..end].parse().unwrap();
    let mut t = text.clone();
    t.replace_range(at..end, &(t0 + delta).to_string());
    std::fs::write(out, t).unwrap();
    out.to_path_buf()
}

/// install.sh's openssl checker verifies the Rekor log's signed entry
/// timestamp (SET) with the pinned Rekor key and checks the Fulcio
/// certificate at the logged time, with LibreSSL and with OpenSSL 3, on the
/// real public-good bundles the Rust verifier's tests use (goreleaser and
/// cosign, both made in GitHub Actions):
///
/// * the genuine bundle verifies (goreleaser), or passes every check before
///   the identity check (cosign, whose identity is not a workflow);
/// * a SET with one byte changed, or with its signature replaced by another
///   valid-looking DER signature, is refused;
/// * an `integratedTime` moved by one second is refused: the SET covers it,
///   so the time the certificate is checked at cannot be chosen;
/// * a time moved to after the certificate expired is refused as well.
#[test]
fn install_sh_openssl_checker_verifies_the_rekor_set_and_the_logged_time() {
    let base = scratch("rekorset");
    let real = fixture_dir().join("real");
    for (label, dir) in openssl_variants(&base) {
        for (name, repo, version, identity_ok) in [
            ("goreleaser", "goreleaser/goreleaser", "2.20.6", true),
            ("cosign", "sigstore/cosign", "3.0.0", false),
        ] {
            let file = real.join(format!("{name}-checksums.txt"));
            let bundle = real.join(format!("{name}-checksums.txt.sigstore.json"));
            let (ok, why) = run_openssl_checker(&base, &dir, &file, &bundle, repo, version);
            if identity_ok {
                assert!(ok, "{label}: {name}: the genuine bundle: {why}");
            } else {
                assert!(
                    !ok && why.contains("is not from"),
                    "{label}: {name}: the SET and the chain pass, the identity is not a workflow: {why}"
                );
            }
            let refused = |b: PathBuf, want: &str, what: &str| {
                let (ok, why) = run_openssl_checker(&base, &dir, &file, &b, repo, version);
                assert!(!ok, "{label}: {name}: {what} was accepted");
                assert!(why.contains(want), "{label}: {name}: {what}: {why}");
            };
            let set_fails = "signed timestamp does not verify with the pinned Rekor key";
            // One byte of the ECDSA signature's s value (the last byte).
            refused(
                with_set(&bundle, &base.join("flip.json"), |s| {
                    let n = s.len() - 1;
                    s[n] ^= 0x01;
                }),
                set_fails,
                "a SET with a changed byte",
            );
            // The SET of the OTHER real bundle: a valid Rekor signature, over
            // another entry.
            let other = if name == "cosign" {
                "goreleaser"
            } else {
                "cosign"
            };
            let other_text =
                std::fs::read_to_string(real.join(format!("{other}-checksums.txt.sigstore.json")))
                    .unwrap();
            let key = "\"signedEntryTimestamp\":\"";
            let at = other_text.find(key).unwrap() + key.len();
            let other_set = other_text[at..at + other_text[at..].find('"').unwrap()].to_string();
            {
                use base64::Engine as _;
                let b64 = base64::engine::general_purpose::STANDARD;
                let other_der = b64.decode(&other_set).unwrap();
                refused(
                    with_set(&bundle, &base.join("swap.json"), |s| {
                        *s = other_der.clone();
                    }),
                    set_fails,
                    "another entry's SET",
                );
            }
            refused(
                with_integrated_time(&bundle, &base.join("time.json"), 1),
                set_fails,
                "an integratedTime moved by one second",
            );
            refused(
                with_integrated_time(&bundle, &base.join("late.json"), 3600),
                set_fails,
                "an integratedTime after the certificate expired",
            );
        }
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// The certificate must be valid at the time Rekor logged the signature: the
/// fixture's `expired.sigstore.json` carries a genuine SET (signed by the
/// test Rekor) for a time after its certificate expired. The checker refuses
/// it with LibreSSL and OpenSSL 3, and accepts the same file's genuine bundle.
#[test]
fn install_sh_openssl_checker_refuses_a_certificate_expired_at_the_logged_time() {
    let base = scratch("expired");
    let sh = install_sh_with_test_root(&base);
    let file = fixture_dir().join("release/v9.9.9/checksums.txt");
    let good = fixture_dir().join("release/v9.9.9/checksums.txt.sigstore.json");
    let expired = fixture_dir().join("expired.sigstore.json");
    let text = std::fs::read_to_string(&sh).unwrap();
    let lib = &text[..text.rfind("main \"$@\"").unwrap()];
    let lib = lib.replace("\nset -e\n", "\n");
    for (label, dir) in openssl_variants(&base) {
        for (bundle, accept) in [(&good, true), (&expired, false)] {
            let tmp = base.join(format!("t-{accept}"));
            std::fs::create_dir_all(&tmp).unwrap();
            let script = format!(
                "{lib}\nREPO=anzellai/sky\nVERSION=9.9.9\nTMPDIR=\"{}\"\n\
                 verify_bundle_openssl \"{}\" \"{}\"\n",
                tmp.display(),
                file.display(),
                bundle.display()
            );
            let out = Command::new("sh")
                .args(["-c", &script, "sh"])
                .env(
                    "PATH",
                    format!(
                        "{}:{}",
                        dir.display(),
                        std::env::var("PATH").unwrap_or_default()
                    ),
                )
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            let why = String::from_utf8_lossy(&out.stdout).into_owned();
            if accept {
                assert!(out.status.success(), "{label}: the genuine bundle: {why}");
            } else {
                assert!(
                    !out.status.success(),
                    "{label}: an expired certificate was accepted"
                );
                assert!(
                    why.contains("at the logged time"),
                    "{label}: the refusal names the logged time: {why}"
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn install_sh_refuses_an_unknown_argument() {
    let base = scratch("arg");
    let bin = bin_dir(&base);
    let (ok, log) = run_install(
        &repo_root().join("install.sh"),
        &base,
        &bin,
        "9.9.9",
        &["--insecure-skip-signatures"],
    );
    assert!(
        !ok && log.contains("unknown argument --insecure-skip-signatures"),
        "{log}"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// The Dockerfile's build stage (`AS fetch`) and the image stage after it.
fn dockerfile_stages() -> (String, String) {
    let text = std::fs::read_to_string(repo_root().join("Dockerfile")).unwrap();
    let fetch = text
        .find(" AS fetch\n")
        .expect("the Dockerfile has a build stage named fetch");
    let image = fetch
        + text[fetch..]
            .find("\nFROM ")
            .expect("an image stage follows the build stage");
    (text[fetch..image].to_string(), text[image..].to_string())
}

#[test]
fn the_dockerfile_checks_the_archive_before_unpacking_it() {
    let (fetch, image) = dockerfile_stages();
    let at = |needle: &str| {
        fetch
            .find(needle)
            .unwrap_or_else(|| panic!("the build stage has no `{needle}`"))
    };
    let sums = at("$BASE/checksums.txt\"");
    let check = at("sha256sum -c want.sha256");
    let unpack = at("tar xzf");
    assert!(
        sums < check && check < unpack,
        "manifest, then sha256sum -c, then tar"
    );
    // Only the build stage downloads; the image copies what it checked.
    assert!(
        image.contains("COPY --from=fetch /out/ /usr/local/bin/"),
        "{image}"
    );
    assert!(!image.contains("curl -fsSL \"$BASE"), "{image}");
}

/// The Dockerfile checks the Sigstore signature of checksums.txt as
/// install.sh does (#408): cosign, pinned by SHA-256 and checked before it
/// runs, verifies checksums.txt.sigstore.json against the release workflow
/// at the tag and the GitHub Actions issuer, before the checksum check and
/// before anything is unpacked. cosign stays in the build stage.
#[test]
fn the_dockerfile_checks_the_release_signature_with_a_pinned_cosign() {
    let (fetch, image) = dockerfile_stages();
    let at = |needle: &str| {
        fetch
            .find(needle)
            .unwrap_or_else(|| panic!("the build stage has no `{needle}`"))
    };
    let pin_check = at("echo \"${COSIGN_SHA256}  cosign\" | sha256sum -c -");
    let bundle = at("$BASE/checksums.txt.sigstore.json\"");
    let verify = at("./cosign verify-blob checksums.txt");
    let sums = at("sha256sum -c want.sha256");
    let unpack = at("tar xzf");
    assert!(
        pin_check < verify && bundle < verify && verify < sums && sums < unpack,
        "the cosign pin, the bundle, cosign verify-blob, sha256sum -c, then tar"
    );
    let call = &fetch[verify..fetch[verify..].find("|| {").unwrap() + verify];
    for arg in [
        "--bundle checksums.txt.sigstore.json",
        "--certificate-identity \"https://github.com/anzellai/sky/.github/workflows/release.yml@refs/tags/v${SKY_VERSION}\"",
        "--certificate-oidc-issuer https://token.actions.githubusercontent.com",
    ] {
        assert!(call.contains(arg), "cosign verify-blob lacks {arg}: {call}");
    }
    assert!(
        !call.contains("regexp"),
        "the identity is exact, not a pattern: {call}"
    );
    assert!(
        !image.contains("cosign"),
        "cosign is not in the image: {image}"
    );
}

/// The Dockerfile's cosign is the one scripts/ci/supply-chain.sh pins (the
/// one source): the same version, URL and SHA-256 for linux amd64 and arm64.
#[test]
fn the_dockerfile_pins_the_same_cosign_as_the_supply_chain_script() {
    let (fetch, _) = dockerfile_stages();
    let sc = std::fs::read_to_string(repo_root().join("scripts/ci/supply-chain.sh")).unwrap();
    let arg = |name: &str| -> String {
        let key = format!("ARG {name}=");
        let at = fetch
            .find(&key)
            .unwrap_or_else(|| panic!("the build stage has no {key}"))
            + key.len();
        fetch[at..].lines().next().unwrap().trim().to_string()
    };
    let version = arg("COSIGN_VERSION");
    for (plat, goarch, sha_arg) in [
        ("linux-x64", "amd64", "COSIGN_SHA256_AMD64"),
        ("linux-arm64", "arm64", "COSIGN_SHA256_ARM64"),
    ] {
        let row: Vec<&str> = sc
            .lines()
            .find(|l| l.starts_with("cosign ") && l.split_whitespace().nth(2) == Some(plat))
            .unwrap_or_else(|| panic!("supply-chain.sh pins no cosign for {plat}"))
            .split_whitespace()
            .collect();
        assert_eq!(row[1], version, "cosign version ({plat})");
        assert_eq!(row[4], arg(sha_arg), "cosign SHA-256 ({plat})");
        let url = format!(
            "https://github.com/sigstore/cosign/releases/download/v{version}/cosign-linux-{goarch}"
        );
        assert_eq!(row[3], url, "cosign URL ({plat})");
    }
    assert!(fetch.contains(
        "\"https://github.com/sigstore/cosign/releases/download/v${COSIGN_VERSION}/cosign-linux-${BUILDARCH:-amd64}\""
    ));
}

/// `SKY_INSECURE_SKIP_SIGNATURE` turns the signature check off only for a
/// loopback base URL (the release gate's local server, which builds the image
/// before the assets are signed). The guard is run with sh: any other base
/// URL, or none, fails the build. Only gate-image passes it; the published
/// image's jobs never do.
#[test]
fn the_dockerfile_skips_the_signature_only_for_the_local_release_gate() {
    let (fetch, _) = dockerfile_stages();
    let start = fetch
        .find("    verify_sig=1; \\\n")
        .expect("the guard starts");
    let end = start
        + fetch[start..]
            .find("    mkdir -p /tmp/sky-dl")
            .expect("the guard ends");
    let guard: String = fetch[start..end]
        .lines()
        .map(|l| l.trim_end().trim_end_matches('\\'))
        .collect::<Vec<_>>()
        .join("\n");
    let run = |skip: &str, base: &str| -> (bool, String) {
        let script = format!(
            "set -e\nSKY_INSECURE_SKIP_SIGNATURE='{skip}'\nSKY_BASE_URL='{base}'\n{guard}\n\
             echo \"verify=$verify_sig\"\n"
        );
        let out = Command::new("sh")
            .args(["-c", &script])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };
    assert_eq!(run("", ""), (true, "verify=1\n".into()));
    assert_eq!(
        run("", "http://127.0.0.1:8765"),
        (true, "verify=1\n".into())
    );
    let (ok, out) = run("1", "http://127.0.0.1:8765");
    assert!(ok && out.ends_with("verify=\n"), "{out}");
    let (ok, out) = run("1", "http://localhost:9000/assets");
    assert!(ok && out.ends_with("verify=\n"), "{out}");
    for base in [
        "",
        "https://github.com/anzellai/sky/releases/download/v1.0.0",
        "http://mirror.example/sky",
        "http://127.0.0.1:8765@mirror.example/sky",
        "http://127.0.0.1.mirror.example/sky",
        "https://127.0.0.1:8765",
    ] {
        let (ok, out) = run("1", base);
        assert!(
            !ok,
            "the skip was accepted with SKY_BASE_URL={base:?}: {out}"
        );
    }

    let release =
        std::fs::read_to_string(repo_root().join(".github/workflows/release.yml")).unwrap();
    // A job of release.yml: its header line `  <name>:` up to the next one.
    let job = |name: &str| -> String {
        let header = format!("  {name}:");
        let is_header = |l: &str| {
            l.len() > 3
                && l.starts_with("  ")
                && !l.starts_with("   ")
                && l.ends_with(':')
                && !l[2..].contains(' ')
        };
        let mut out = String::new();
        let mut inside = false;
        for l in release.lines() {
            if inside && is_header(l) {
                break;
            }
            if l == header {
                inside = true;
            }
            if inside {
                out.push_str(l);
                out.push('\n');
            }
        }
        assert!(!out.is_empty(), "release.yml has no job {name}");
        out
    };
    let gate = job("gate-image");
    assert!(
        gate.contains("--build-arg SKY_BASE_URL=http://127.0.0.1:8765")
            && gate.contains("--build-arg SKY_INSECURE_SKIP_SIGNATURE=1"),
        "{gate}"
    );
    let docker = job("docker");
    assert!(docker.contains("file: Dockerfile"), "{docker}");
    assert!(!docker.contains("SKY_INSECURE_SKIP_SIGNATURE"), "{docker}");
    assert!(!docker.contains("SKY_BASE_URL"), "{docker}");
    let publish =
        std::fs::read_to_string(repo_root().join(".github/workflows/docker-publish.yml")).unwrap();
    assert!(publish.contains("file: Dockerfile"));
    assert!(!publish.contains("SKY_INSECURE_SKIP_SIGNATURE"));
    assert!(!publish.contains("SKY_BASE_URL"));
}
