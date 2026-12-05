//! v0.33.0: cloud metadata and link-local addresses are ALWAYS refused for
//! application code. There is no `Http.allowMetadata`, no request field that
//! opens them, and the stdlib's own metadata path (`Egress_requestMetadata`,
//! bound by `Std.Ai.Cloud.Google` and `Std.Ai.Store`) has no name a program
//! can reach: `Sky.Ffi` is stdlib-only (`[E1011]`). Each way a program could
//! try is refused at `sky check`, before any Go is emitted.

use project::{build_example, BuildOptions};
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        if dir.join("sky-stdlib").is_dir() {
            return dir;
        }
        assert!(
            dir.pop(),
            "could not locate repo root (no sky-stdlib ancestor)"
        );
    }
}

/// Materialise a throwaway single-module project under a unique temp dir and
/// return its path. The caller owns cleanup.
fn scratch_project(tag: &str, main_src: &str) -> PathBuf {
    let uniq = format!(
        "sky-metadata-egress-{tag}-{}-{}",
        (u64::from(std::process::id()) << 32) | {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(uniq);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "name = \"typecheck-gate\"\nversion = \"0.1.0\"\nentry = \"src/Main.sky\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src").join("Main.sky"), main_src).unwrap();
    dir
}

fn opts_for(repo: &Path, project: &Path, out: &Path) -> BuildOptions {
    BuildOptions {
        repo_root: repo.to_path_buf(),
        example_dir: project.to_path_buf(),
        out_dir_name: "sky-out-test".to_string(),
        out_dir_abs: Some(out.to_path_buf()),
        run: false,
        stdin: None,
        entry_module: None,
        progress: false,
        embed_bundle: None,
        wasm: false,
    }
}

const HEAD: &str = "module Main exposing (main)\n\n\
                    import Sky.Core.Prelude exposing (..)\n\
                    import Sky.Core.Http as Http\n\
                    import Sky.Core.Task as Task\n";

fn check(tag: &str, src: &str) -> String {
    let repo = repo_root();
    let project = scratch_project(tag, src);
    let out = project.join("sky-out-test");
    let report = build_example(&opts_for(&repo, &project, &out));
    let _ = std::fs::remove_dir_all(&project);
    report.note
}

#[test]
fn http_allow_metadata_is_gone_and_names_the_guide() {
    let note = check(
        "allow",
        &format!(
            "{HEAD}\nmain =\n    Http.defaultRequest \"http://169.254.169.254/\" |> Http.allowMetadata |> Http.request |> Task.run\n"
        ),
    );
    assert!(note.contains("[E1001]"), "{note}");
    assert!(note.contains("always refused"), "{note}");
    assert!(
        note.contains("docs/migration/v0.33.md#metadata-always-refused"),
        "{note}"
    );
}

#[test]
fn the_stdlib_metadata_kernel_has_no_http_name() {
    let note = check(
        "member",
        &format!(
            "{HEAD}\nmain =\n    Http.defaultRequest \"http://169.254.169.254/\" |> Http.requestMetadata |> Task.run\n"
        ),
    );
    assert!(note.contains("[E1001]"), "{note}");
    // Through the bare kernel qualifier too (no import).
    let note = check(
        "bare",
        "module Main exposing (main)\n\n\
         import Sky.Core.Prelude exposing (..)\n\
         import Sky.Core.Task as Task\n\n\
         main =\n    Http.requestMetadata (Http.defaultRequest \"http://169.254.169.254/\") |> Task.run\n",
    );
    assert!(note.contains("[E1001]"), "{note}");
}

#[test]
fn the_stdlib_metadata_kernel_cannot_be_bound_with_ffi() {
    let note = check(
        "ffi",
        &format!(
            "{HEAD}import Sky.Ffi as Ffi\n\n\
             meta : Http.HttpRequest -> Task Error Http.HttpResponse\n\
             meta =\n    Ffi.kernel \"Egress_requestMetadata\"\n\n\
             main =\n    Http.defaultRequest \"http://169.254.169.254/\" |> meta |> Task.run\n"
        ),
    );
    assert!(note.contains("[E1011]"), "{note}");
}

#[test]
fn the_egress_record_has_no_metadata_field() {
    let note = check(
        "field",
        &format!(
            "{HEAD}\nopen : Http.HttpRequest -> Http.HttpRequest\n\
             open req =\n    let\n        e = req.egress\n    in\n        \
             {{ req | egress = {{ e | allowMetadata = True }} }}\n\n\
             main =\n    Http.defaultRequest \"http://169.254.169.254/\" |> open |> Http.request |> Task.run\n"
        ),
    );
    assert!(note.contains("[E2001]"), "{note}");
    assert!(note.contains("allowMetadata"), "{note}");
}
