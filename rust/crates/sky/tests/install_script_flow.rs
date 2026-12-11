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
//! The `Dockerfile` cannot be built here (no docker in the gate), so its check
//! is asserted on the text: the manifest is fetched and `sha256sum -c` runs
//! before the archive is unpacked.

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

#[test]
fn the_dockerfile_checks_the_archive_before_unpacking_it() {
    let text = std::fs::read_to_string(repo_root().join("Dockerfile")).unwrap();
    let sums = text
        .find("$BASE/checksums.txt")
        .expect("the Dockerfile fetches checksums.txt");
    let check = text
        .find("sha256sum -c want.sha256")
        .expect("the Dockerfile runs sha256sum -c");
    let unpack = text
        .find("tar xzf")
        .expect("the Dockerfile unpacks the archive");
    assert!(
        sums < check && check < unpack,
        "manifest, then sha256sum -c, then tar"
    );
}
