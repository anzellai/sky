//! A whole-model answer that carries extra fields embeds the Model once
//! (issue #350).
//!
//! A server branch that writes the whole Model answers the Model. With the
//! returned-scroll wire on (any reachable `Std.Nav` scroll), the answer also
//! carries `spaScroll_`, so it is not the Model itself. Before v0.32.2 the
//! split then wrote that answer as a flat record: every handler built it with
//! one `field = m2.field` per Model field, and every client `Applied` arm
//! folded it back with one `field = resp.field` per field. The generated
//! source grew as branches x Model fields. A large production app (330 Model
//! fields, about 430 such branches) generated 5 MB of these literals on each
//! leg, its wasm client's `update` became one 6.5 MB Go function, and its Go
//! compiles peaked near 5 GB on a 7 GB CI runner.
//!
//! This test generates a synthetic app at N and 2N (Model fields and server
//! branches both) and bounds how the generated legs grow. Linear output
//! doubles; the flat literals grow about four times. It also pins the shape:
//! the backend answers `spaWholeModel_ = m2`, the client takes
//! `resp.spaWholeModel_`, and the JSON stays flat (`Codec.inline`).
//!
//! `rust/crates/sky/tests/spa_whole_model_compile_peak.rs` measures what this
//! costs the Go compile of the generated backend.

use project::spa_split;

#[path = "support/whole_model_app.rs"]
mod whole_model_app;
use std::path::{Path, PathBuf};
use whole_model_app::source;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
        .to_path_buf()
}

/// Allowed growth of the generated legs from N to 2N. Linear output doubles
/// (measured 1.98x from N=80 to N=160); the per-branch field literals grew
/// 3.09x over the same step before v0.32.2.
const BOUND: f64 = 2.5;
const N: usize = 80;

struct Legs {
    backend: String,
    frontend: String,
    shared: String,
}

impl Legs {
    fn bytes(&self) -> usize {
        self.backend.len() + self.frontend.len() + self.shared.len()
    }
}

fn split(tag: &str, fields: usize, branches: usize) -> Legs {
    let dir =
        std::env::temp_dir().join(format!("sky-whole-model-resp-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("sky.toml"),
        "[project]\nname=\"whole-model-resp\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src/Main.sky"), source(fields, branches, "")).unwrap();
    let out = dir.join("generated");
    spa_split::generate(&root(), &dir, None, &out, None, None)
        .unwrap_or_else(|e| panic!("split of the synthetic app failed: {e}"));
    let read = |p: &str| std::fs::read_to_string(out.join(p)).unwrap();
    let legs = Legs {
        backend: read("backend/src/Main.sky"),
        frontend: read("frontend/src/Main.sky"),
        shared: read("shared/Shared.sky"),
    };
    std::fs::remove_dir_all(&dir).unwrap();
    legs
}

#[test]
fn a_whole_model_answer_with_a_scroll_embeds_the_model_once() {
    let small = split("n", N, N);
    // The premise: the branches write the whole Model, and the scroll wire is on.
    assert!(
        small.shared.contains("spaScroll_ : String"),
        "the scroll wire is off"
    );
    assert!(
        small.backend.contains("spaWholeModel_ = m2"),
        "the backend does not embed the Model in its answer:\n{}",
        small.backend
    );
    assert!(
        small
            .frontend
            .contains("( resp.spaWholeModel_, SpaCmd_.none )"),
        "the client does not take the embedded Model:\n{}",
        small.frontend
    );
    // The JSON stays flat: the Model fields, then `spaScroll_`.
    assert!(small
        .shared
        .contains("|> SpaCodec_.inline .spaWholeModel_ spaModelWireFields_"));
    assert!(
        !small.backend.contains("f1 = m2.f1"),
        "the backend still copies the Model field by field"
    );
    assert!(
        !small.frontend.contains("f1 = resp.f1"),
        "the client still folds the answer back field by field"
    );

    let large = split("2n", 2 * N, 2 * N);
    let ratio = large.bytes() as f64 / small.bytes() as f64;
    eprintln!(
        "generated legs: N={N}: {} bytes, N={}: {} bytes ({ratio:.2}x)",
        small.bytes(),
        2 * N,
        large.bytes()
    );
    assert!(
        ratio < BOUND,
        "the generated legs grew more than linearly from N={N} to N={}: {} -> {} bytes \
         ({ratio:.2}x, bound {BOUND}x)",
        2 * N,
        small.bytes(),
        large.bytes()
    );
}
